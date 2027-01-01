//! `/v1/cameras` and `/v1/pose`. Every call returns the resulting state, so a
//! caller never has to poll to find out whether something worked.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::watch;
use trakr_capture::{now_ns, CaptureError, Frame};
use trakr_swing::Handedness;

use crate::api::{err, ApiJson};
use crate::cameras::{CameraPatch, Cameras};
use crate::pose::{PoseOverlay, PoseService};
use crate::state::AppState;

/// Frames sent but not yet acknowledged. Two keeps the pipe busy without
/// letting old frames queue up in socket buffers.
const MAX_IN_FLIGHT: u32 = 2;
/// Without a new pose for this long, show plain video, so a stuck model never
/// freezes the view. Far longer than the slowest inference seen (0.2 s).
const POSE_STALLED: Duration = Duration::from_secs(1);
/// A viewer that stops acknowledging this long is gone.
const VIEWER_TIMEOUT: Duration = Duration::from_secs(10);

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/cameras", get(list))
        .route("/v1/cameras/{id}", get(show).patch(update))
        .route("/v1/cameras/{id}/start", post(start))
        .route("/v1/cameras/{id}/stop", post(stop))
        .route("/v1/cameras/{id}/snapshot", get(snapshot))
        .route("/v1/cameras/{id}/stream", get(stream))
        .route(
            "/v1/cameras/{id}/address",
            post(lock_address).delete(clear_address),
        )
        .route("/v1/pose", get(pose_status).patch(pose_update))
}

/// Camera calls wait on hardware, so they run off the async threads.
async fn blocking<T: Send + 'static>(
    state: &AppState,
    work: impl FnOnce(&Cameras) -> Result<T, CaptureError> + Send + 'static,
) -> Result<T, CaptureError> {
    let cameras = state.0.cameras.clone();
    tokio::task::spawn_blocking(move || work(&cameras))
        .await
        .map_err(|e| CaptureError::new("camera_failed", e.to_string()))?
}

async fn blocking_pose<T: Send + 'static>(
    state: &AppState,
    work: impl FnOnce(&PoseService) -> Result<T, CaptureError> + Send + 'static,
) -> Result<T, CaptureError> {
    let pose = state.0.pose.clone();
    tokio::task::spawn_blocking(move || work(&pose))
        .await
        .map_err(|e| CaptureError::new("pose_failed", e.to_string()))?
}

fn problem(e: CaptureError) -> Response {
    let status = match e.code {
        "no_such_camera" => 404,
        "camera_busy"
        | "camera_disconnected"
        | "camera_not_streaming"
        | "camera_unplugged"
        | "needs_firmware"
        | "usb_bandwidth"
        | "pose_disabled"
        | "pose_unavailable"
        | "no_pose_yet"
        | "pose_incomplete" => 409,
        "unsupported_mode" | "unknown_control" | "control_out_of_range" | "control_rejected" => 422,
        "camera_permission" => 403,
        _ => 502,
    };
    err(status, e.code, &e.message)
}

fn respond<T: serde::Serialize>(result: Result<T, CaptureError>) -> Response {
    match result {
        Ok(v) => Json(v).into_response(),
        Err(e) => problem(e),
    }
}

async fn list(State(state): State<AppState>) -> Response {
    respond(blocking(&state, |c| Ok(json!({ "cameras": c.list() }))).await)
}

async fn show(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    respond(blocking(&state, move |c| c.get(&id)).await)
}

async fn update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    ApiJson(patch): ApiJson<CameraPatch>,
) -> Response {
    respond(blocking(&state, move |c| c.update(&id, patch)).await)
}

async fn start(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    respond(blocking(&state, move |c| c.start(&id)).await)
}

async fn stop(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    respond(blocking(&state, move |c| c.stop(&id)).await)
}

async fn pose_status(State(state): State<AppState>) -> Response {
    respond(blocking_pose(&state, |p| Ok(p.status())).await)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PosePatch {
    enabled: Option<bool>,
    handedness: Option<Handedness>,
}

async fn pose_update(
    State(state): State<AppState>,
    ApiJson(patch): ApiJson<PosePatch>,
) -> Response {
    respond(
        blocking_pose(&state, move |p| {
            if let Some(hand) = patch.handedness {
                p.set_handedness(hand);
            }
            match patch.enabled {
                Some(on) => p.set_enabled(on),
                None => Ok(p.status()),
            }
        })
        .await,
    )
}

async fn lock_address(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let check_id = id.clone();
    if let Err(e) = blocking(&state, move |c| c.get(&check_id).map(|_| ())).await {
        return problem(e);
    }
    let out_id = id.clone();
    respond(
        blocking_pose(&state, move |p| {
            let address = p.lock_address(&id)?;
            Ok(json!({ "id": out_id, "address": address }))
        })
        .await,
    )
}

async fn clear_address(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let check_id = id.clone();
    if let Err(e) = blocking(&state, move |c| c.get(&check_id).map(|_| ())).await {
        return problem(e);
    }
    let out_id = id.clone();
    respond(
        blocking_pose(&state, move |p| {
            p.clear_address(&id);
            Ok(json!({ "id": out_id, "address": serde_json::Value::Null }))
        })
        .await,
    )
}

async fn snapshot(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let jpeg = blocking(&state, move |c| {
        let frame = c.frames(&id)?.borrow().clone();
        frame
            .ok_or_else(|| CaptureError::new("camera_not_streaming", "the camera just stopped"))?
            .jpeg()
    });
    match jpeg.await {
        Ok(jpeg) => (
            [(CONTENT_TYPE, "image/jpeg"), (CACHE_CONTROL, "no-store")],
            jpeg.to_vec(),
        )
            .into_response(),
        Err(e) => problem(e),
    }
}

async fn stream(
    State(state): State<AppState>,
    Path(id): Path<String>,
    upgrade: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let upgrade = match upgrade {
        Ok(u) => u,
        Err(_) => {
            return err(
                426,
                "websocket_required",
                "this is a live WebSocket. For a single image use the snapshot endpoint",
            )
        }
    };
    let lookup_id = id.clone();
    let pose = state.0.pose.clone();
    match blocking(&state, move |c| c.frames(&lookup_id)).await {
        Ok(frames) => {
            upgrade.on_upgrade(move |socket| send_frames(socket, Views::new(frames, pose, id)))
        }
        Err(e) => problem(e),
    }
}

/// What to show next. With pose on, that is the newest picture the model has
/// finished, together with its own pose: drawing a pose over a newer picture
/// makes the skeleton trail the golfer. The cost is the inference time in delay.
///
/// Plain video plays while nobody is in view, and if poses stop arriving.
struct Views {
    frames: watch::Receiver<Option<Arc<Frame>>>,
    pose: Arc<PoseService>,
    pose_updates: watch::Receiver<()>,
    camera_id: String,
    shown_ns: u64,
    /// The newest result seen, shown or not. Starts at the time this viewer
    /// connected: anything older may be from an earlier run.
    pose_ns: u64,
    /// Until when to hold plain video back because poses are arriving.
    pose_until: Option<Instant>,
}

impl Views {
    fn new(
        mut frames: watch::Receiver<Option<Arc<Frame>>>,
        pose: Arc<PoseService>,
        camera_id: String,
    ) -> Self {
        frames.mark_changed();
        Self {
            frames,
            pose_updates: pose.updates(),
            pose,
            camera_id,
            shown_ns: 0,
            pose_ns: now_ns(),
            pose_until: None,
        }
    }

    /// `None` once the camera is off. Cancel safe: progress is kept in `self`.
    async fn next(&mut self) -> Option<(Arc<Frame>, Option<Arc<PoseOverlay>>)> {
        loop {
            let result = self.pose.latest(&self.camera_id);
            // Nothing while pose is off or nobody is in view.
            let expect_pose = result.is_some();
            if let Some(overlay) = result.filter(|o| o.captured_ns > self.pose_ns) {
                // Even one too old to show, because plain video got ahead of it,
                // means the next is on its way: hold plain video back for that.
                self.pose_ns = overlay.captured_ns;
                self.pose_until = Some(Instant::now() + POSE_STALLED);
                if overlay.captured_ns > self.shown_ns {
                    self.shown_ns = overlay.captured_ns;
                    return Some((overlay.frame.clone(), Some(overlay)));
                }
            }
            if !expect_pose || self.pose_until.is_some_and(|t| Instant::now() >= t) {
                self.pose_until = None;
            }
            tokio::select! {
                Ok(()) = self.pose_updates.changed() => {}
                changed = self.frames.changed() => {
                    changed.ok()?;
                    let frame = self.frames.borrow_and_update().clone()?;
                    if self.pose_until.is_none() && frame.captured_ns > self.shown_ns {
                        self.shown_ns = frame.captured_ns;
                        return Some((frame, None));
                    }
                }
            }
        }
    }
}

/// Each message is a 4-byte little-endian length, that many bytes of JSON
/// about the frame (including `pose` when live pose is enabled), then the JPEG.
/// The viewer replies with any text message once it has shown a frame.
async fn send_frames(mut socket: WebSocket, mut views: Views) {
    let mut in_flight = 0;
    loop {
        tokio::select! {
            view = views.next(), if in_flight < MAX_IN_FLIGHT => {
                let Some((frame, overlay)) = view else { break };
                let Ok(Ok(message)) = tokio::task::spawn_blocking(move || encode(&frame, overlay.as_deref())).await else { break };
                if socket.send(Message::Binary(message.into())).await.is_err() {
                    return;
                }
                in_flight += 1;
            }
            reply = tokio::time::timeout(VIEWER_TIMEOUT, socket.recv()) => match reply {
                Ok(Some(Ok(Message::Text(_)))) => in_flight = in_flight.saturating_sub(1),
                Ok(Some(Ok(Message::Close(_)) | Err(_)) | None) => return,
                Ok(Some(Ok(_))) => {}
                Err(_) => break,
            },
        }
    }
    let _ = socket.send(Message::Close(None)).await;
}

fn encode(frame: &Frame, overlay: Option<&PoseOverlay>) -> Result<Vec<u8>, CaptureError> {
    let jpeg = frame.jpeg()?;
    let mut info = json!({
        "sequence": frame.sequence,
        "captured_ns": frame.captured_ns,
        "width": frame.width,
        "height": frame.height,
        "age_ms": frame.age_ms(),
    });
    if let Some(overlay) = overlay {
        info["pose"] = serde_json::to_value(overlay).unwrap_or(serde_json::Value::Null);
    }
    let header = info.to_string();
    let mut out = Vec::with_capacity(4 + header.len() + jpeg.len());
    out.extend_from_slice(&(header.len() as u32).to_le_bytes());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(&jpeg);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use trakr_pose::{PoseError, PoseEstimator, SimulatedPose};
    use trakr_swing::Pose;

    use super::*;

    /// Only waiting for a pose takes this long. The tests measure single waits,
    /// not totals, because a busy CI machine is several times slower.
    const LONG_WAIT: Duration = Duration::from_millis(750);

    /// Takes `delay` per picture. After `works_for` of them it fails, or if
    /// `then_leaves`, finds nobody in view.
    struct Slow {
        delay: Duration,
        works_for: u32,
        then_leaves: bool,
        done: AtomicU32,
        pose: SimulatedPose,
    }

    impl PoseEstimator for Slow {
        fn model_name(&self) -> &str {
            "slow"
        }
        fn backend(&self) -> &str {
            "test"
        }
        fn estimate(
            &self,
            rgb: &[u8],
            width: u32,
            height: u32,
            hint: Option<[f32; 4]>,
        ) -> trakr_pose::Result<Option<Pose>> {
            std::thread::sleep(self.delay);
            if self.done.fetch_add(1, Ordering::Relaxed) >= self.works_for {
                if self.then_leaves {
                    return Ok(None);
                }
                return Err(PoseError::Inference("broken".into()));
            }
            self.pose.estimate(rgb, width, height, hint)
        }
    }

    async fn streaming(estimator: Option<Slow>) -> (AppState, Views) {
        let state = AppState::for_tests(1);
        if let Some(estimator) = estimator {
            state.0.pose.use_estimator(Arc::new(estimator));
        }
        blocking(&state, |c| c.start("simulated-1")).await.unwrap();
        let frames = state.0.cameras.frames("simulated-1").unwrap();
        let views = Views::new(frames, state.0.pose.clone(), "simulated-1".into());
        (state, views)
    }

    async fn pose(state: &AppState, on: bool) {
        blocking_pose(state, move |p| p.set_enabled(on))
            .await
            .unwrap();
    }

    /// Shows `count` pictures, checks they move forward and match their poses,
    /// and returns which had one.
    async fn show(views: &mut Views, count: usize) -> Vec<bool> {
        let mut posed = Vec::new();
        for _ in 0..count {
            let before = views.shown_ns;
            let (frame, overlay) = views.next().await.unwrap();
            assert!(frame.captured_ns > before, "video must not step back");
            if let Some(o) = &overlay {
                assert_eq!(o.sequence, frame.sequence, "pose from another picture");
            }
            posed.push(overlay.is_some());
        }
        posed
    }

    async fn first_pose(views: &mut Views) {
        for _ in 0..200 {
            if show(views, 1).await[0] {
                return;
            }
        }
        panic!("no pose was ever shown");
    }

    #[tokio::test]
    async fn every_picture_is_shown_with_its_own_pose() {
        let (state, mut views) = streaming(None).await;
        assert_eq!(show(&mut views, 5).await, [false; 5]);

        pose(&state, true).await;
        let posed = show(&mut views, 40).await;
        let first = posed.iter().position(|p| *p).expect("no pose was shown");
        assert!(posed[first..].iter().all(|p| *p), "{posed:?}");

        pose(&state, false).await;
        assert!(!show(&mut views, 5).await[4]);

        blocking(&state, |c| c.stop("simulated-1")).await.unwrap();
        while views.next().await.is_some() {}
    }

    #[tokio::test]
    async fn a_slow_model_does_not_make_the_skeleton_flicker() {
        let (state, mut views) = streaming(Some(Slow {
            delay: Duration::from_millis(150),
            works_for: u32::MAX,
            then_leaves: false,
            done: AtomicU32::new(0),
            pose: SimulatedPose::new(),
        }))
        .await;
        pose(&state, true).await;
        // Plain video plays until the first pose, then every picture has one.
        first_pose(&mut views).await;
        assert_eq!(show(&mut views, 8).await, [true; 8]);
    }

    #[tokio::test]
    async fn video_carries_on_when_the_model_breaks() {
        let (state, mut views) = streaming(Some(Slow {
            delay: Duration::from_millis(5),
            works_for: 20,
            then_leaves: false,
            done: AtomicU32::new(0),
            pose: SimulatedPose::new(),
        }))
        .await;
        pose(&state, true).await;
        first_pose(&mut views).await;
        let mut posed = Vec::new();
        let mut pauses = 0;
        for _ in 0..60 {
            let started = Instant::now();
            posed.extend(show(&mut views, 1).await);
            pauses += u32::from(started.elapsed() > LONG_WAIT);
        }
        assert!(posed.ends_with(&[false; 30]), "{posed:?}");
        // Once, to find out that no more poses are coming.
        assert!(pauses <= 1, "video paused {pauses} times");
    }

    #[tokio::test]
    async fn an_empty_view_plays_at_full_speed() {
        let (state, mut views) = streaming(Some(Slow {
            delay: Duration::from_millis(30),
            works_for: 10,
            then_leaves: true,
            done: AtomicU32::new(0),
            pose: SimulatedPose::new(),
        }))
        .await;
        pose(&state, true).await;
        first_pose(&mut views).await;
        // The golfer walks off. The skeleton goes, and video does not wait for it.
        let mut longest = Duration::ZERO;
        let mut plain = 0;
        for _ in 0..100 {
            let started = Instant::now();
            if show(&mut views, 1).await[0] {
                plain = 0;
            } else {
                plain += 1;
            }
            longest = longest.max(started.elapsed());
        }
        assert!(plain > 60, "only the last {plain} of 100 were plain");
        assert!(longest < LONG_WAIT, "video stopped for {longest:?}");
        let gone = blocking_pose(&state, |p| p.lock_address("simulated-1")).await;
        assert_eq!(gone.unwrap_err().code, "no_pose_yet");
    }
}
