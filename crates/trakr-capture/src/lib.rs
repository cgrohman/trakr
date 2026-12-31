//! trakr-capture: live video from the cameras that watch the golfer.
//!
//! A [`CameraSource`] knows how to talk to one camera; a [`Runner`] owns the
//! capture thread and publishes the newest [`Frame`]. Nothing here knows about
//! HTTP, roles, or launch monitors, and capture never shares a thread or a
//! channel with the simulator link.
//!
//! Real cameras are Linux-only (V4L2). On other platforms [`detect`] finds
//! nothing, so everything that depends on this crate still builds.

mod frame;
#[cfg(target_os = "linux")]
mod linux;
mod runner;
mod simulated;

use std::sync::Arc;

pub use frame::{now_ns, Frame, Pixels};
pub use runner::{Runner, State, Stats, Status};
pub use simulated::SimulatedCamera;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// PlayStation 4 Camera (CUH-ZEY1/2) with its video firmware loaded.
    Ps4,
    /// Any standard USB webcam.
    Webcam,
    Simulated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}x{}@{}", self.width, self.height, self.fps)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlKind {
    Integer,
    Boolean,
    Menu,
}

/// One adjustable camera setting, exactly as the camera describes it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Control {
    pub name: String,
    pub kind: ControlKind,
    pub value: i64,
    pub min: i64,
    pub max: i64,
    pub step: u64,
    pub default: i64,
    /// False while another control overrides this one, e.g. exposure time
    /// while auto exposure is on.
    pub active: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ControlOption>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ControlOption {
    pub value: i64,
    pub label: String,
}

/// `code` is stable and safe to match on; the message is for people.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct CaptureError {
    pub code: &'static str,
    pub message: String,
}

impl CaptureError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

pub type Result<T> = std::result::Result<T, CaptureError>;

/// An open, running video stream. Lives entirely on the capture thread.
pub trait FrameStream {
    /// Waits briefly for the next frame. `Ok(None)` means none arrived yet.
    fn next(&mut self) -> Result<Option<Frame>>;
}

pub trait CameraSource: Send + Sync {
    fn modes(&self) -> Vec<Mode>;
    fn default_mode(&self) -> Option<Mode>;
    fn controls(&self) -> Result<Vec<Control>>;
    fn set_control(&self, name: &str, value: i64) -> Result<()>;
    /// Called on the capture thread. The camera turns on here, and off when
    /// the returned stream is dropped.
    fn open(&self, mode: Mode) -> Result<Box<dyn FrameStream>>;
}

/// A camera found on this machine.
#[derive(Clone)]
pub struct Detected {
    /// Stable name for the API, e.g. `ps4` or `hd-pro-webcam-c920`.
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// Changes whenever the camera is replugged, so stale handles are noticed.
    pub identity: String,
    /// Set when the camera is present but cannot stream yet, with the reason.
    pub blocked: Option<CaptureError>,
    pub source: Arc<dyn CameraSource>,
}

/// Finds connected cameras. Does not turn any of them on.
pub fn detect() -> Vec<Detected> {
    #[cfg(target_os = "linux")]
    return linux::detect();
    #[cfg(not(target_os = "linux"))]
    Vec::new()
}
