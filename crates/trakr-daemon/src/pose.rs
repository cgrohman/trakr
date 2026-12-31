//! Live pose estimation service for streaming cameras.
//!
//! Runs on a single dedicated background thread (`trakr-pose`) so inference
//! never blocks V4L2 capture, WebSocket delivery, or the simulator link.
//! Always grabs the newest unread frame from each streaming camera, applies a
//! per-camera One-Euro smoother, and computes view-specific golf metrics.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::watch;
use trakr_capture::{CaptureError, Frame};
use trakr_pose::{bbox_from_pose, PoseEstimator, SimulatedPose};
use trakr_swing::{
    analyze, lock_address, AddressRef, Handedness, Metric, Pose, PoseSmoother, ViewRole,
};

use crate::cameras::{Cameras, Role};

#[derive(Debug, Clone, Serialize)]
pub struct PoseStatus {
    pub enabled: bool,
    /// Which side of the body leads. Follows the launch monitor when it changes.
    pub handedness: Handedness,
    pub available: bool,
    pub backend: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
}

/// Latest smoothed pose and view-specific golf metrics for one camera.
#[derive(Clone, Serialize)]
pub struct PoseOverlay {
    /// The picture this pose was measured on, so the two are shown together.
    #[serde(skip)]
    pub frame: Arc<Frame>,
    pub sequence: u32,
    pub captured_ns: u64,
    pub role: ViewRole,
    pub handedness: Handedness,
    pub pose: Pose,
    pub metrics: Vec<Metric>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<AddressRef>,
}

/// How often to look for a golfer in an empty view. Finding one costs more than
/// following one, and doing it every frame would slow the other camera's pose.
const SEARCH_EVERY: Duration = Duration::from_millis(100);

#[derive(Default)]
struct PerCamera {
    latest: Option<Arc<PoseOverlay>>,
    address: Option<AddressRef>,
    last_sequence: Option<u32>,
    tracked_bbox: Option<[f32; 4]>,
    next_search: Option<Instant>,
    smoother: PoseSmoother,
    low_conf_streak: u32,
}

struct Worker {
    stop: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

pub struct PoseService {
    cameras: Arc<Cameras>,
    simulated: bool,
    enabled: AtomicBool,
    estimator: Mutex<Option<std::result::Result<Arc<dyn PoseEstimator>, String>>>,
    per_camera: Arc<Mutex<HashMap<String, PerCamera>>>,
    handedness: Arc<Mutex<Handedness>>,
    worker: Mutex<Option<Worker>>,
    /// Signals each new result on any camera.
    updates: watch::Sender<()>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl PoseService {
    pub fn new(cameras: Arc<Cameras>, simulated: bool) -> Self {
        let initial = if simulated {
            Some(Ok(Arc::new(SimulatedPose::new()) as Arc<dyn PoseEstimator>))
        } else {
            None
        };
        Self {
            cameras,
            simulated,
            enabled: AtomicBool::new(false),
            estimator: Mutex::new(initial),
            per_camera: Arc::new(Mutex::new(HashMap::new())),
            handedness: Arc::new(Mutex::new(Handedness::Right)),
            worker: Mutex::new(None),
            updates: watch::channel(()).0,
        }
    }

    #[cfg(test)]
    pub fn use_estimator(&self, estimator: Arc<dyn PoseEstimator>) {
        *lock(&self.estimator) = Some(Ok(estimator));
    }

    fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Changes whenever any camera has a new result. Read it with `latest`.
    pub fn updates(&self) -> watch::Receiver<()> {
        self.updates.subscribe()
    }

    /// Applies from the next frame. An address locked for the other hand is dropped.
    pub fn set_handedness(&self, hand: Handedness) {
        *lock(&self.handedness) = hand;
    }

    pub fn status(&self) -> PoseStatus {
        let enabled = self.is_enabled();
        let handedness = *lock(&self.handedness);
        let guard = lock(&self.estimator);
        match guard.as_ref() {
            Some(Ok(est)) => PoseStatus {
                enabled,
                handedness,
                available: true,
                backend: est.backend().to_string(),
                model: est.model_name().to_string(),
                help: None,
            },
            Some(Err(msg)) => PoseStatus {
                enabled: false,
                handedness,
                available: false,
                backend: "unavailable".into(),
                model: "none".into(),
                help: Some(msg.clone()),
            },
            None => {
                // Cheap file check without loading ONNX Runtime until first enable.
                let base = trakr_pose::data_dir();
                let model = std::env::var("TRAKR_POSE_MODEL")
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|_| base.join("models/rtmpose-m-halpe26.onnx"));
                if model.exists() {
                    PoseStatus {
                        enabled,
                        handedness,
                        available: true,
                        backend: "ready".into(),
                        model: model
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("rtmpose-m-halpe26")
                            .into(),
                        help: None,
                    }
                } else {
                    PoseStatus {
                        enabled: false,
                        handedness,
                        available: false,
                        backend: "unavailable".into(),
                        model: "none".into(),
                        help: Some(format!(
                            "pose model not found at {}. Run scripts/install-pose-runtime.sh to set up RTMPose",
                            model.display()
                        )),
                    }
                }
            }
        }
    }

    fn ensure_estimator(&self) -> std::result::Result<Arc<dyn PoseEstimator>, CaptureError> {
        let mut guard = lock(&self.estimator);
        if guard.is_none() {
            let loaded = if self.simulated {
                Ok(Arc::new(SimulatedPose::new()) as Arc<dyn PoseEstimator>)
            } else {
                trakr_pose::load_default()
            };
            *guard = Some(loaded);
        }
        match guard.as_ref().unwrap() {
            Ok(est) => Ok(est.clone()),
            Err(msg) => Err(CaptureError::new("pose_unavailable", msg.clone())),
        }
    }

    pub fn set_enabled(&self, on: bool) -> std::result::Result<PoseStatus, CaptureError> {
        let mut worker = lock(&self.worker);
        if on {
            let est = self.ensure_estimator()?;
            if worker.is_none() {
                let stop = Arc::new(AtomicBool::new(false));
                let stop_flag = stop.clone();
                let cameras = self.cameras.clone();
                let per_camera = self.per_camera.clone();
                let updates = self.updates.clone();
                let handedness = self.handedness.clone();
                let handle = std::thread::Builder::new()
                    .name("trakr-pose".into())
                    .spawn(move || {
                        run_loop(est, cameras, per_camera, handedness, updates, stop_flag)
                    })
                    .map_err(|e| CaptureError::new("pose_failed", e.to_string()))?;
                *worker = Some(Worker { stop, handle });
            }
            self.enabled.store(true, Ordering::Relaxed);
        } else {
            self.enabled.store(false, Ordering::Relaxed);
            if let Some(w) = worker.take() {
                w.stop.store(true, Ordering::Relaxed);
                let _ = w.handle.join();
            }
            for state in lock(&self.per_camera).values_mut() {
                state.latest = None;
                state.last_sequence = None;
                state.tracked_bbox = None;
                state.smoother.reset();
            }
        }
        drop(worker);
        Ok(self.status())
    }

    /// Latest overlay for `camera_id`, or `None` when pose is off, there has been
    /// no frame yet, or nobody is in view.
    pub fn latest(&self, camera_id: &str) -> Option<Arc<PoseOverlay>> {
        if !self.enabled.load(Ordering::Relaxed) {
            return None;
        }
        lock(&self.per_camera)
            .get(camera_id)
            .and_then(|c| c.latest.clone())
    }

    /// Lock the current detected pose on `camera_id` as the address reference.
    pub fn lock_address(&self, camera_id: &str) -> std::result::Result<AddressRef, CaptureError> {
        if !self.enabled.load(Ordering::Relaxed) {
            return Err(CaptureError::new(
                "pose_disabled",
                "turn live pose on (PATCH /v1/pose) before locking address",
            ));
        }
        let hand = *lock(&self.handedness);
        let mut map = lock(&self.per_camera);
        let entry = map.get_mut(camera_id).ok_or_else(|| {
            CaptureError::new(
                "no_pose_yet",
                "no pose detected on this camera yet. Start the camera and step into view",
            )
        })?;
        let latest = entry.latest.as_ref().ok_or_else(|| {
            CaptureError::new(
                "no_pose_yet",
                "no pose detected on this camera yet. Start the camera and step into view",
            )
        })?;
        let addr = lock_address(&latest.pose, latest.role, hand).ok_or_else(|| {
            CaptureError::new(
                "pose_incomplete",
                "could not see head, neck, and hips clearly enough to lock address",
            )
        })?;
        entry.address = Some(addr.clone());
        // Refresh cached overlay immediately so the next WebSocket frame has the locked guides.
        let metrics = analyze(&latest.pose, latest.role, hand, Some(&addr));
        entry.latest = Some(Arc::new(PoseOverlay {
            metrics,
            handedness: hand,
            address: Some(addr.clone()),
            ..PoseOverlay::clone(latest)
        }));
        Ok(addr)
    }

    pub fn clear_address(&self, camera_id: &str) {
        let hand = *lock(&self.handedness);
        let mut map = lock(&self.per_camera);
        if let Some(entry) = map.get_mut(camera_id) {
            entry.address = None;
            if let Some(latest) = &entry.latest {
                let metrics = analyze(&latest.pose, latest.role, hand, None);
                entry.latest = Some(Arc::new(PoseOverlay {
                    metrics,
                    handedness: hand,
                    address: None,
                    ..PoseOverlay::clone(latest)
                }));
            }
        }
    }

    pub fn stop(&self) {
        let _ = self.set_enabled(false);
        *lock(&self.estimator) = None;
    }
}

impl Drop for PoseService {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_loop(
    estimator: Arc<dyn PoseEstimator>,
    cameras: Arc<Cameras>,
    per_camera: Arc<Mutex<HashMap<String, PerCamera>>>,
    handedness: Arc<Mutex<Handedness>>,
    updates: watch::Sender<()>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Relaxed) {
        let active = cameras.active_streams();
        let mut processed_any = false;

        for (id, role, rx) in active {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let Some(frame) = rx.borrow().clone() else {
                continue;
            };
            let (already_seen, hint_bbox) = {
                // Marked before the work, so a frame that fails is not retried.
                let mut map = lock(&per_camera);
                let c = map.entry(id.clone()).or_default();
                if c.tracked_bbox.is_none() && c.next_search.is_some_and(|t| Instant::now() < t) {
                    continue;
                }
                let previous = c.last_sequence.replace(frame.sequence);
                (previous == Some(frame.sequence), c.tracked_bbox)
            };
            if already_seen {
                continue;
            }
            processed_any = true;
            let rgb = match frame.rgb() {
                Ok(rgb) => rgb,
                Err(e) => {
                    tracing::debug!(camera = %id, error = %e, "skipping undecodable frame for pose");
                    continue;
                }
            };
            let raw = match estimator.estimate(&rgb, frame.width, frame.height, hint_bbox) {
                Ok(Some(p)) => p,
                Ok(None) => {
                    let mut map = lock(&per_camera);
                    let state = map.entry(id).or_default();
                    state.latest = None;
                    state.smoother.reset();
                    state.next_search = Some(Instant::now() + SEARCH_EVERY);
                    drop(map);
                    updates.send_replace(());
                    continue;
                }
                Err(e) => {
                    tracing::warn!(camera = %id, error = %e, "pose inference failed");
                    continue;
                }
            };

            let view_role = role.unwrap_or(Role::FaceOn).to_view_role();
            let hand = *lock(&handedness);

            let mut map = lock(&per_camera);
            let state = map.entry(id).or_default();
            match bbox_from_pose(&raw) {
                Some(b) => {
                    state.tracked_bbox = Some(b);
                    state.low_conf_streak = 0;
                }
                None => {
                    state.low_conf_streak += 1;
                    if state.low_conf_streak >= 5 {
                        // Force person re-detection next frame.
                        state.tracked_bbox = None;
                        state.smoother.reset();
                    }
                }
            }
            let smoothed = state.smoother.smooth(&raw, frame.captured_ns);
            // An address only makes sense for the view and hand it was locked with.
            if state
                .address
                .as_ref()
                .is_some_and(|a| a.role != view_role || a.handedness != hand)
            {
                state.address = None;
            }
            let metrics = analyze(&smoothed, view_role, hand, state.address.as_ref());
            state.latest = Some(Arc::new(PoseOverlay {
                sequence: frame.sequence,
                captured_ns: frame.captured_ns,
                frame,
                role: view_role,
                handedness: hand,
                pose: smoothed,
                metrics,
                address: state.address.clone(),
            }));
            drop(map);
            updates.send_replace(());
        }

        if !processed_any {
            std::thread::sleep(Duration::from_millis(4));
        }
    }
}
