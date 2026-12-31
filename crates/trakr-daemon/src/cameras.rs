//! The cameras this machine has, what each is for, and whether it is on.
//!
//! Roles, modes and controls are remembered in `cameras.json`, next to the
//! other settings. Whether a camera is *on* is deliberately not remembered:
//! one only ever turns on because someone asked during this run.
//!
//! Methods here block on hardware. Call them from `spawn_blocking`.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::{broadcast, watch};
use trakr_capture::{
    CaptureError, Control, Detected, Frame, Kind, Mode, Runner, SimulatedCamera, State, Stats,
};
use trakr_core::{CameraEvent, Event};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Looking at the golfer's chest.
    FaceOn,
    /// Behind the golfer, looking towards the target.
    DownTheLine,
}

impl Role {
    pub fn to_view_role(self) -> trakr_swing::ViewRole {
        match self {
            Self::FaceOn => trakr_swing::ViewRole::FaceOn,
            Self::DownTheLine => trakr_swing::ViewRole::DownTheLine,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Remembered {
    name: String,
    kind: Kind,
    role: Option<Role>,
    #[serde(default)]
    mode: Option<Mode>,
    #[serde(default)]
    controls: BTreeMap<String, i64>,
}

/// Every field is optional; what is absent stays as it is.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraPatch {
    /// `null` clears the role; absent leaves it alone.
    #[serde(default, deserialize_with = "present")]
    role: Option<Option<Role>>,
    mode: Option<Mode>,
    #[serde(default)]
    controls: BTreeMap<String, ControlValue>,
}

fn present<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<Option<Role>>, D::Error> {
    Option::<Role>::deserialize(d).map(Some)
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(untagged)]
enum ControlValue {
    Bool(bool),
    Number(i64),
}

impl From<ControlValue> for i64 {
    fn from(v: ControlValue) -> i64 {
        match v {
            ControlValue::Bool(b) => b.into(),
            ControlValue::Number(n) => n,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraState {
    Stopped,
    Starting,
    Streaming,
    Failed,
    /// Connected, but something must be done before it can stream.
    Blocked,
    /// Known from before, not plugged in now.
    Disconnected,
}

impl From<State> for CameraState {
    fn from(s: State) -> Self {
        match s {
            State::Stopped => Self::Stopped,
            State::Starting => Self::Starting,
            State::Streaming => Self::Streaming,
            State::Failed => Self::Failed,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Problem {
    pub error: &'static str,
    pub help: String,
}

impl From<CaptureError> for Problem {
    fn from(e: CaptureError) -> Self {
        Self {
            error: e.code,
            help: e.message,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CameraView {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub role: Option<Role>,
    pub state: CameraState,
    /// The mode in use, or the one that will be used when started.
    pub mode: Option<Mode>,
    pub problem: Option<Problem>,
    pub stats: Option<Stats>,
    /// Only on single-camera responses, to keep the list short.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modes: Option<Vec<Mode>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub controls: Option<Vec<Control>>,
}

struct Camera {
    found: Detected,
    runner: Runner,
}

#[derive(Default)]
struct Known {
    connected: HashMap<String, Arc<Camera>>,
    remembered: BTreeMap<String, Remembered>,
}

type Detector = Box<dyn Fn() -> Vec<Detected> + Send + Sync>;
pub type ActiveStream = (String, Option<Role>, watch::Receiver<Option<Arc<Frame>>>);

pub struct Cameras {
    known: Mutex<Known>,
    /// Start, stop and reconfigure happen one at a time across all cameras,
    /// because they compete for the same USB bandwidth.
    busy: Mutex<()>,
    file: Option<PathBuf>,
    detect: Detector,
    events: broadcast::Sender<Event>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type Result<T> = std::result::Result<T, CaptureError>;

impl Cameras {
    /// `file: None` remembers nothing. With `simulated > 0`, that many test
    /// cameras replace the real ones.
    pub fn new(file: Option<PathBuf>, simulated: usize, events: broadcast::Sender<Event>) -> Self {
        let detect: Detector = match simulated {
            0 => Box::new(trakr_capture::detect),
            n => Box::new(move || simulated_cameras(n)),
        };
        Self::with_detector(file, detect, events)
    }

    fn with_detector(
        file: Option<PathBuf>,
        detect: Detector,
        events: broadcast::Sender<Event>,
    ) -> Self {
        let remembered = match file.as_ref().map(std::fs::read_to_string) {
            Some(Ok(text)) => serde_json::from_str(&text).unwrap_or_else(|e| {
                tracing::warn!(error = %e, "camera settings are unreadable, ignoring them");
                BTreeMap::new()
            }),
            _ => BTreeMap::new(),
        };
        Self {
            known: Mutex::new(Known {
                remembered,
                ..Known::default()
            }),
            busy: Mutex::new(()),
            file,
            detect,
            events,
        }
    }

    /// Notices cameras being plugged in and removed.
    fn refresh(&self) -> MutexGuard<'_, Known> {
        let found = (self.detect)();
        let mut known = lock(&self.known);
        let mut changed = false;
        known.connected.retain(|id, c| {
            found
                .iter()
                .any(|f| &f.id == id && f.identity == c.found.identity)
        });
        for camera in found {
            if known.connected.contains_key(&camera.id) {
                continue;
            }
            if !known.remembered.contains_key(&camera.id) {
                let role = default_role(camera.kind)
                    .filter(|r| known.remembered.values().all(|m| m.role != Some(*r)));
                known.remembered.insert(
                    camera.id.clone(),
                    Remembered {
                        name: camera.name.clone(),
                        kind: camera.kind,
                        role,
                        mode: None,
                        controls: BTreeMap::new(),
                    },
                );
                changed = true;
            }
            let (events, id) = (self.events.clone(), camera.id.clone());
            let runner = Runner::new(move |status| {
                let _ = events.send(Event::Camera(CameraEvent {
                    id: id.clone(),
                    state: match status.state {
                        State::Stopped => "stopped",
                        State::Starting => "starting",
                        State::Streaming => "streaming",
                        State::Failed => "failed",
                    },
                    error: status.error.as_ref().map(|e| e.code),
                    help: status.error.as_ref().map(|e| e.message.clone()),
                }));
            });
            known.connected.insert(
                camera.id.clone(),
                Arc::new(Camera {
                    found: camera,
                    runner,
                }),
            );
        }
        if changed {
            self.save(&known.remembered);
        }
        known
    }

    fn save(&self, remembered: &BTreeMap<String, Remembered>) {
        if let Some(file) = &self.file {
            crate::settings::write_json(file, remembered);
        }
    }

    fn connected(&self, id: &str) -> Result<Arc<Camera>> {
        let known = self.refresh();
        if let Some(c) = known.connected.get(id) {
            return Ok(c.clone());
        }
        if let Some(m) = known.remembered.get(id) {
            return Err(CaptureError::new(
                "camera_disconnected",
                format!("{} is not plugged in", m.name),
            ));
        }
        Err(no_such_camera(id))
    }

    pub fn list(&self) -> Vec<CameraView> {
        let known = self.refresh();
        known
            .remembered
            .iter()
            .map(|(id, m)| view(id, m, known.connected.get(id)))
            .collect()
    }

    /// One camera in full, including its modes and controls.
    pub fn get(&self, id: &str) -> Result<CameraView> {
        let (mut v, camera) = {
            let known = self.refresh();
            let m = known.remembered.get(id).ok_or_else(|| no_such_camera(id))?;
            let camera = known.connected.get(id).cloned();
            (view(id, m, camera.as_ref()), camera)
        };
        if let Some(c) = camera.filter(|c| c.found.blocked.is_none()) {
            v.modes = Some(c.found.source.modes());
            v.controls = c.found.source.controls().ok();
        }
        Ok(v)
    }

    pub fn start(&self, id: &str) -> Result<CameraView> {
        let camera = self.connected(id)?;
        if let Some(e) = &camera.found.blocked {
            return Err(e.clone());
        }
        {
            let _busy = lock(&self.busy);
            self.start_locked(id, &camera)?;
        }
        self.get(id)
    }

    fn start_locked(&self, id: &str, camera: &Camera) -> Result<()> {
        let (mode, controls) = {
            let known = lock(&self.known);
            let m = &known.remembered[id];
            (m.mode, m.controls.clone())
        };
        let source = &camera.found.source;
        let mode = mode
            .filter(|m| source.modes().contains(m))
            .or_else(|| source.default_mode())
            .ok_or_else(|| {
                CaptureError::new(
                    "unsupported_camera",
                    "this camera offers no usable video mode",
                )
            })?;
        let status = camera.runner.status();
        if status.state != State::Streaming && camera.found.kind == Kind::Webcam {
            // Webcams halve their frame rate in dim light by default.
            const SLOWDOWN: &str = "exposure_dynamic_framerate";
            if !controls.contains_key(SLOWDOWN) {
                let _ = source.set_control(SLOWDOWN, 0);
            }
        }
        for (name, value) in in_order(&controls) {
            if let Err(e) = source.set_control(name, value) {
                tracing::warn!(camera = id, error = %e, "saved camera control not applied");
            }
        }
        let already_on = status.state == State::Streaming && status.mode == Some(mode);
        if already_on {
            return Ok(());
        }
        self.switch(camera, || camera.runner.start(source.clone(), mode))
    }

    /// Turns a camera on or off without upsetting the others.
    ///
    /// While the PS4 camera streams, Linux refuses every change to a webcam's
    /// USB bandwidth. Starting one fails, and stopping one leaves it sending
    /// video to nobody until its firmware locks up. The PS4 camera has no such
    /// trouble, so it steps aside for the moment a webcam needs.
    fn switch<T>(&self, camera: &Camera, action: impl FnOnce() -> T) -> T {
        let paused: Vec<_> = if camera.found.kind == Kind::Webcam {
            self.streaming()
                .into_iter()
                .filter(|(c, _)| c.found.kind == Kind::Ps4)
                .collect()
        } else {
            Vec::new()
        };
        for (ps4, _) in &paused {
            ps4.runner.stop();
        }
        let result = action();
        for (ps4, mode) in paused {
            if let Err(e) = ps4.runner.start(ps4.found.source.clone(), mode) {
                tracing::warn!(camera = ps4.found.id, error = %e, "camera did not resume");
            }
        }
        result
    }

    fn streaming(&self) -> Vec<(Arc<Camera>, Mode)> {
        lock(&self.known)
            .connected
            .values()
            .filter_map(|c| {
                let status = c.runner.status();
                let mode = status.mode.filter(|_| status.state == State::Streaming)?;
                Some((c.clone(), mode))
            })
            .collect()
    }

    /// For when trakr exits. Leaving it to the operating system would close
    /// the cameras in any order; see [`Self::switch`] for why that matters.
    pub fn stop_all(&self) {
        let _busy = lock(&self.busy);
        let mut on = self.streaming();
        on.sort_by_key(|(c, _)| c.found.kind != Kind::Ps4);
        for (camera, _) in on {
            camera.runner.stop();
        }
    }

    pub fn stop(&self, id: &str) -> Result<CameraView> {
        let camera = self.connected(id)?;
        {
            let _busy = lock(&self.busy);
            if camera.runner.status().state == State::Streaming {
                self.switch(&camera, || camera.runner.stop());
            } else {
                camera.runner.stop();
            }
        }
        self.get(id)
    }

    /// Checks everything it can before changing anything.
    pub fn update(&self, id: &str, patch: CameraPatch) -> Result<CameraView> {
        if patch.mode.is_some() || !patch.controls.is_empty() {
            let camera = self.connected(id)?;
            if let Some(e) = &camera.found.blocked {
                return Err(e.clone());
            }
            let _busy = lock(&self.busy);
            let modes = camera.found.source.modes();
            if let Some(mode) = patch.mode.filter(|m| !modes.contains(m)) {
                let offered: Vec<String> = modes.iter().map(Mode::to_string).collect();
                return Err(CaptureError::new(
                    "unsupported_mode",
                    format!(
                        "{mode} is not available. Choose from: {}",
                        offered.join(", ")
                    ),
                ));
            }
            let controls: BTreeMap<String, i64> = patch
                .controls
                .iter()
                .map(|(k, v)| (k.clone(), i64::from(*v)))
                .collect();
            if !controls.is_empty() {
                check_controls(&camera.found.source.controls()?, &controls)?;
            }
            for (name, value) in in_order(&controls) {
                camera.found.source.set_control(name, value)?;
                self.remember(id, |m| {
                    m.controls.insert(name.to_string(), value);
                });
            }
            if let Some(mode) = patch.mode {
                self.remember(id, |m| m.mode = Some(mode));
                if camera.runner.status().state == State::Streaming {
                    self.start_locked(id, &camera)?;
                }
            }
        }
        if let Some(role) = patch.role {
            self.set_role(id, role)?;
        }
        self.get(id)
    }

    fn remember(&self, id: &str, change: impl FnOnce(&mut Remembered)) {
        let mut known = lock(&self.known);
        if let Some(m) = known.remembered.get_mut(id) {
            change(m);
        }
        self.save(&known.remembered);
    }

    /// A role belongs to one camera. Taking it hands the previous holder
    /// whatever role this camera had, so swapping two cameras is one call.
    fn set_role(&self, id: &str, role: Option<Role>) -> Result<()> {
        let mut known = self.refresh();
        let current = known
            .remembered
            .get(id)
            .ok_or_else(|| no_such_camera(id))?
            .role;
        if current == role {
            return Ok(());
        }
        if role.is_some() {
            for m in known.remembered.values_mut().filter(|m| m.role == role) {
                m.role = current;
            }
        }
        if let Some(m) = known.remembered.get_mut(id) {
            m.role = role;
        }
        self.save(&known.remembered);
        Ok(())
    }

    /// Currently streaming cameras with their role and frame receiver, without
    /// scanning sysfs. Used by the dedicated pose thread.
    pub fn active_streams(&self) -> Vec<ActiveStream> {
        let known = lock(&self.known);
        known
            .connected
            .iter()
            .filter_map(|(id, cam)| {
                if cam.runner.status().state != State::Streaming {
                    return None;
                }
                let role = known.remembered.get(id).and_then(|m| m.role);
                Some((id.clone(), role, cam.runner.frames()))
            })
            .collect()
    }

    /// Video from a camera that is already on. Never turns one on.
    pub fn frames(&self, id: &str) -> Result<watch::Receiver<Option<Arc<Frame>>>> {
        let camera = self.connected(id)?;
        if camera.runner.status().state != State::Streaming {
            return Err(CaptureError::new(
                "camera_not_streaming",
                format!("this camera is off. POST /v1/cameras/{id}/start to turn it on"),
            ));
        }
        Ok(camera.runner.frames())
    }
}

impl Drop for Cameras {
    fn drop(&mut self) {
        self.stop_all();
    }
}

fn simulated_cameras(count: usize) -> Vec<Detected> {
    (1..=count)
        .map(|n| Detected {
            id: format!("simulated-{n}"),
            name: format!("Simulated Camera {n}"),
            kind: Kind::Simulated,
            identity: String::new(),
            blocked: None,
            source: Arc::new(SimulatedCamera),
        })
        .collect()
}

fn default_role(kind: Kind) -> Option<Role> {
    Some(match kind {
        // The faster camera watches the faster movement.
        Kind::Ps4 => Role::FaceOn,
        Kind::Webcam | Kind::Simulated => Role::DownTheLine,
    })
}

fn no_such_camera(id: &str) -> CaptureError {
    CaptureError::new(
        "no_such_camera",
        format!("no camera called \"{id}\". GET /v1/cameras to list them"),
    )
}

/// Automatic modes first: manual values are refused while they are on.
fn in_order(controls: &BTreeMap<String, i64>) -> Vec<(&str, i64)> {
    let mut v: Vec<_> = controls.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    v.sort_by_key(|(name, _)| !name.contains("auto"));
    v
}

fn check_controls(offered: &[Control], wanted: &BTreeMap<String, i64>) -> Result<()> {
    for (name, value) in wanted {
        let Some(c) = offered.iter().find(|c| &c.name == name) else {
            let names: Vec<&str> = offered.iter().map(|c| c.name.as_str()).collect();
            return Err(CaptureError::new(
                "unknown_control",
                format!("no control \"{name}\". Choose from: {}", names.join(", ")),
            ));
        };
        if !(c.min..=c.max).contains(value) {
            return Err(CaptureError::new(
                "control_out_of_range",
                format!("{name} must be from {} to {}", c.min, c.max),
            ));
        }
        if !c.options.is_empty() && c.options.iter().all(|o| o.value != *value) {
            let options: Vec<String> = c
                .options
                .iter()
                .map(|o| format!("{} ({})", o.value, o.label))
                .collect();
            return Err(CaptureError::new(
                "control_out_of_range",
                format!("{name} must be one of: {}", options.join(", ")),
            ));
        }
    }
    Ok(())
}

fn view(id: &str, m: &Remembered, camera: Option<&Arc<Camera>>) -> CameraView {
    let mut v = CameraView {
        id: id.into(),
        name: m.name.clone(),
        kind: m.kind,
        role: m.role,
        state: CameraState::Disconnected,
        mode: m.mode,
        problem: None,
        stats: None,
        modes: None,
        controls: None,
    };
    let Some(camera) = camera else { return v };
    if let Some(e) = &camera.found.blocked {
        v.state = CameraState::Blocked;
        v.problem = Some(e.clone().into());
        return v;
    }
    let status = camera.runner.status();
    v.state = status.state.into();
    v.problem = status.error.map(Into::into);
    if status.state == State::Streaming {
        v.mode = status.mode;
        v.stats = Some(status.stats);
    } else {
        v.mode = v.mode.or_else(|| camera.found.source.default_mode());
    }
    v
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use trakr_capture::{CameraSource, FrameStream};

    use super::*;

    fn two() -> Cameras {
        Cameras::new(None, 2, broadcast::channel(16).0)
    }

    fn patch(json: serde_json::Value) -> CameraPatch {
        serde_json::from_value(json).unwrap()
    }

    fn roles(c: &Cameras) -> Vec<Option<Role>> {
        c.list().into_iter().map(|v| v.role).collect()
    }

    #[test]
    fn taking_a_role_swaps_with_its_holder() {
        let c = two();
        assert_eq!(roles(&c), [Some(Role::DownTheLine), None]);
        c.update("simulated-2", patch(serde_json::json!({"role": "face_on"})))
            .unwrap();
        c.update("simulated-1", patch(serde_json::json!({"role": "face_on"})))
            .unwrap();
        assert_eq!(roles(&c), [Some(Role::FaceOn), Some(Role::DownTheLine)]);
        // An unrelated change leaves the role alone; null clears it.
        c.update("simulated-1", patch(serde_json::json!({})))
            .unwrap();
        assert_eq!(roles(&c)[0], Some(Role::FaceOn));
        c.update("simulated-1", patch(serde_json::json!({"role": null})))
            .unwrap();
        assert_eq!(roles(&c), [None, Some(Role::DownTheLine)]);
    }

    #[test]
    fn listing_never_turns_a_camera_on() {
        let c = two();
        assert!(c.list().iter().all(|v| v.state == CameraState::Stopped));
        let refused = c.frames("simulated-1").err().unwrap();
        assert_eq!(refused.code, "camera_not_streaming");
    }

    #[test]
    fn changing_mode_while_on_restarts_in_the_new_mode() {
        let c = two();
        c.start("simulated-1").unwrap();
        let mode = serde_json::json!({"mode": {"width": 640, "height": 400, "fps": 120}});
        let v = c.update("simulated-1", patch(mode)).unwrap();
        assert_eq!(v.state, CameraState::Streaming);
        assert_eq!(v.mode.unwrap().fps, 120);
        let bad = serde_json::json!({"mode": {"width": 1, "height": 1, "fps": 1}});
        assert_eq!(
            c.update("simulated-1", patch(bad)).unwrap_err().code,
            "unsupported_mode"
        );
        assert_eq!(c.stop("simulated-1").unwrap().state, CameraState::Stopped);
    }

    /// Like the real pair: while the PS4 camera streams, a webcam can neither
    /// be opened nor closed cleanly.
    #[derive(Clone)]
    struct SharedUsb {
        kind: Kind,
        ps4_open: Arc<AtomicBool>,
        webcam_wedged: Arc<AtomicBool>,
    }
    struct SharedStream(Box<dyn FrameStream>, SharedUsb);
    impl FrameStream for SharedStream {
        fn next(&mut self) -> Result<Option<Frame>> {
            self.0.next()
        }
    }
    impl Drop for SharedStream {
        fn drop(&mut self) {
            if self.1.kind == Kind::Ps4 {
                self.1.ps4_open.store(false, Ordering::SeqCst);
            } else if self.1.ps4_open.load(Ordering::SeqCst) {
                self.1.webcam_wedged.store(true, Ordering::SeqCst);
            }
        }
    }
    impl CameraSource for SharedUsb {
        fn modes(&self) -> Vec<Mode> {
            SimulatedCamera.modes()
        }
        fn default_mode(&self) -> Option<Mode> {
            SimulatedCamera.default_mode()
        }
        fn controls(&self) -> Result<Vec<Control>> {
            SimulatedCamera.controls()
        }
        fn set_control(&self, name: &str, value: i64) -> Result<()> {
            SimulatedCamera.set_control(name, value)
        }
        fn open(&self, mode: Mode) -> Result<Box<dyn FrameStream>> {
            let stream = SimulatedCamera.open(mode)?;
            if self.kind == Kind::Ps4 {
                self.ps4_open.store(true, Ordering::SeqCst);
            } else if self.ps4_open.load(Ordering::SeqCst) {
                return Err(CaptureError::new("usb_bandwidth", "refused"));
            }
            Ok(Box::new(SharedStream(stream, self.clone())))
        }
    }

    #[test]
    fn a_webcam_can_start_change_and_stop_while_the_ps4_camera_is_on() {
        let ps4_open = Arc::new(AtomicBool::new(false));
        let webcam_wedged = Arc::new(AtomicBool::new(false));
        let wedged = webcam_wedged.clone();
        let detect = move || {
            [("ps4", Kind::Ps4), ("webcam", Kind::Webcam)]
                .map(|(id, kind)| Detected {
                    id: id.into(),
                    name: id.into(),
                    kind,
                    identity: String::new(),
                    blocked: None,
                    source: Arc::new(SharedUsb {
                        kind,
                        ps4_open: ps4_open.clone(),
                        webcam_wedged: webcam_wedged.clone(),
                    }),
                })
                .into()
        };
        let c = Cameras::with_detector(None, Box::new(detect), broadcast::channel(64).0);
        let all_on = |c: &Cameras| c.list().iter().all(|v| v.state == CameraState::Streaming);
        c.start("ps4").unwrap();
        c.start("webcam").unwrap();
        assert!(all_on(&c));
        let mode = serde_json::json!({"mode": {"width": 640, "height": 400, "fps": 120}});
        c.update("webcam", patch(mode)).unwrap();
        assert!(all_on(&c));
        // Starting a webcam that is already on must not interrupt anything.
        let mut ps4 = c.frames("ps4").unwrap();
        c.start("webcam").unwrap();
        assert!(ps4.borrow_and_update().is_some());
        c.stop("webcam").unwrap();
        assert_eq!(c.get("ps4").unwrap().state, CameraState::Streaming);
        c.start("webcam").unwrap();
        c.stop_all();
        assert!(c.list().iter().all(|v| v.state == CameraState::Stopped));
        assert!(!wedged.load(Ordering::SeqCst));
        // A PS4 camera that was off stays off.
        c.start("webcam").unwrap();
        assert_eq!(c.get("ps4").unwrap().state, CameraState::Stopped);
        // Dropping Cameras while both stream still stops the PS4 camera first.
        c.start("ps4").unwrap();
        drop(c);
        assert!(!wedged.load(Ordering::SeqCst));
    }

    #[test]
    fn remembers_roles_but_not_that_a_camera_was_on() {
        let dir = std::env::temp_dir().join(format!("trakr-test-{}", std::process::id()));
        let file = dir.join("cameras.json");
        let events = broadcast::channel(16).0;
        let c = Cameras::new(Some(file.clone()), 1, events.clone());
        c.update("simulated-1", patch(serde_json::json!({"role": "face_on"})))
            .unwrap();
        c.start("simulated-1").unwrap();
        drop(c);
        let again = Cameras::new(Some(file), 1, events).list();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(again[0].role, Some(Role::FaceOn));
        assert_eq!(again[0].state, CameraState::Stopped);
    }
}
