use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::{now_ns, CameraSource, CaptureError, Frame, Mode, Result};

pub(crate) const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(5);
const STALL_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Stopped,
    Starting,
    Streaming,
    Failed,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct Stats {
    /// Measured over the last second, not the nominal rate.
    pub fps: f64,
    pub frames: u64,
    /// Frames the camera produced that never reached trakr.
    pub missed: u64,
    pub last_frame_age_ms: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct Status {
    pub state: State,
    pub mode: Option<Mode>,
    pub error: Option<CaptureError>,
    pub stats: Stats,
}

type OnChange = Box<dyn Fn(&Status) + Send + Sync>;

struct Shared {
    status: Mutex<Status>,
    last_captured_ns: Mutex<Option<u64>>,
    /// Holds only the newest frame, so a slow reader skips instead of lagging.
    frames: watch::Sender<Option<Arc<Frame>>>,
    on_change: OnChange,
}

impl Shared {
    fn set_state(&self, state: State, error: Option<CaptureError>) {
        let snapshot = {
            let mut s = lock(&self.status);
            s.state = state;
            s.error = error;
            s.clone()
        };
        (self.on_change)(&snapshot);
    }
}

struct Worker {
    stop: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

/// Owns one camera's capture thread.
pub struct Runner {
    shared: Arc<Shared>,
    worker: Mutex<Option<Worker>>,
}

/// A panic elsewhere must not make the camera permanently unusable.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Runner {
    pub fn new(on_change: impl Fn(&Status) + Send + Sync + 'static) -> Self {
        Self {
            shared: Arc::new(Shared {
                status: Mutex::new(Status {
                    state: State::Stopped,
                    mode: None,
                    error: None,
                    stats: Stats::default(),
                }),
                last_captured_ns: Mutex::new(None),
                frames: watch::channel(None).0,
                on_change: Box::new(on_change),
            }),
            worker: Mutex::new(None),
        }
    }

    pub fn status(&self) -> Status {
        let mut s = lock(&self.shared.status).clone();
        s.stats.last_frame_age_ms = lock(&self.shared.last_captured_ns)
            .map(|t| now_ns().saturating_sub(t) as f64 / 1e6)
            .filter(|_| s.state == State::Streaming);
        s
    }

    /// Yields the newest frame, or `None` once the camera stops.
    pub fn frames(&self) -> watch::Receiver<Option<Arc<Frame>>> {
        self.shared.frames.subscribe()
    }

    /// Turns the camera on. Blocks until a frame has arrived or it failed, so
    /// success means video is really flowing.
    pub fn start(&self, source: Arc<dyn CameraSource>, mode: Mode) -> Result<()> {
        let mut worker = lock(&self.worker);
        {
            let s = lock(&self.shared.status);
            if s.state == State::Streaming && s.mode == Some(mode) {
                return Ok(());
            }
        }
        self.halt(&mut worker);
        {
            let mut s = lock(&self.shared.status);
            s.mode = Some(mode);
            s.stats = Stats::default();
        }
        *lock(&self.shared.last_captured_ns) = None;
        self.shared.set_state(State::Starting, None);

        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel();
        let (shared, stop_flag) = (self.shared.clone(), stop.clone());
        let handle = std::thread::Builder::new()
            .name("trakr-camera".into())
            .spawn(move || {
                let run = std::panic::AssertUnwindSafe(|| {
                    capture(&shared, source.as_ref(), mode, &stop_flag, &ready_tx)
                });
                let result = std::panic::catch_unwind(run).unwrap_or_else(|_| {
                    Err(CaptureError::new("camera_failed", "camera driver crashed"))
                });
                shared.frames.send_replace(None);
                if let Err(e) = result {
                    tracing::warn!(code = e.code, error = %e, "camera stopped");
                    shared.set_state(State::Failed, Some(e.clone()));
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| CaptureError::new("camera_failed", e.to_string()))?;
        *worker = Some(Worker { stop, handle });

        let outcome = ready_rx
            .recv_timeout(FIRST_FRAME_TIMEOUT + Duration::from_secs(1))
            .unwrap_or_else(|_| Err(no_frames()));
        if let Err(e) = &outcome {
            self.halt(&mut worker);
            if lock(&self.shared.status).state != State::Failed {
                self.shared.set_state(State::Failed, Some(e.clone()));
            }
        }
        outcome
    }

    /// Turns the camera off and waits until it is released. Safe to repeat.
    pub fn stop(&self) {
        let mut worker = lock(&self.worker);
        self.halt(&mut worker);
        if lock(&self.shared.status).state != State::Stopped {
            self.shared.set_state(State::Stopped, None);
        }
    }

    fn halt(&self, worker: &mut Option<Worker>) {
        if let Some(w) = worker.take() {
            w.stop.store(true, Ordering::Relaxed);
            let _ = w.handle.join();
        }
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        let mut worker = lock(&self.worker);
        self.halt(&mut worker);
    }
}

pub(crate) fn no_frames() -> CaptureError {
    CaptureError::new("no_frames", "the camera opened but sent no video")
}

fn capture(
    shared: &Shared,
    source: &dyn CameraSource,
    mode: Mode,
    stop: &AtomicBool,
    ready: &mpsc::Sender<Result<()>>,
) -> Result<()> {
    let mut stream = source.open(mode)?;
    let mut last_sequence: Option<u32> = None;
    let mut recent: VecDeque<u64> = VecDeque::new();
    let mut last_arrival = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        let Some(frame) = stream.next()? else {
            let limit = match last_sequence {
                None => FIRST_FRAME_TIMEOUT,
                Some(_) => STALL_TIMEOUT,
            };
            if last_arrival.elapsed() > limit {
                return Err(no_frames());
            }
            continue;
        };
        last_arrival = Instant::now();

        let missed = last_sequence.map_or(0, |prev| {
            u64::from(frame.sequence.wrapping_sub(prev).saturating_sub(1))
        });
        let first = last_sequence.is_none();
        last_sequence = Some(frame.sequence);

        recent.push_back(frame.captured_ns);
        while frame.captured_ns.saturating_sub(recent[0]) > 1_000_000_000 {
            recent.pop_front();
        }
        let span = frame.captured_ns.saturating_sub(recent[0]) as f64 / 1e9;
        {
            let mut s = lock(&shared.status);
            s.stats.frames += 1;
            s.stats.missed += missed;
            if span > 0.0 {
                s.stats.fps = (recent.len() - 1) as f64 / span;
            }
        }
        *lock(&shared.last_captured_ns) = Some(frame.captured_ns);
        shared.frames.send_replace(Some(Arc::new(frame)));
        if first {
            shared.set_state(State::Streaming, None);
            let _ = ready.send(Ok(()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Control, FrameStream, Pixels, SimulatedCamera};

    const MODE: Mode = Mode {
        width: 640,
        height: 400,
        fps: 120,
    };

    #[test]
    fn start_returns_with_video_flowing_and_stop_releases() {
        let r = Runner::new(|_| {});
        r.start(Arc::new(SimulatedCamera), MODE).unwrap();
        assert_eq!(r.status().state, State::Streaming);
        assert!(r.frames().borrow().is_some());
        r.stop();
        assert_eq!(r.status().state, State::Stopped);
        assert!(r.frames().borrow().is_none());
        r.stop();
    }

    /// Sends sequences 0, 1, 5 and then behaves like an unplugged camera.
    struct Flaky;
    struct FlakyStream(Vec<u32>);
    impl FrameStream for FlakyStream {
        fn next(&mut self) -> Result<Option<Frame>> {
            match self.0.pop() {
                Some(s) => Ok(Some(Frame::new(
                    s,
                    now_ns(),
                    2,
                    1,
                    Pixels::Yuyv(vec![0; 4]),
                ))),
                None => Err(CaptureError::new("camera_unplugged", "gone")),
            }
        }
    }
    impl CameraSource for Flaky {
        fn modes(&self) -> Vec<Mode> {
            vec![MODE]
        }
        fn default_mode(&self) -> Option<Mode> {
            Some(MODE)
        }
        fn controls(&self) -> Result<Vec<Control>> {
            Ok(vec![])
        }
        fn set_control(&self, _: &str, _: i64) -> Result<()> {
            Ok(())
        }
        fn open(&self, _: Mode) -> Result<Box<dyn FrameStream>> {
            Ok(Box::new(FlakyStream(vec![5, 1, 0])))
        }
    }

    #[test]
    fn losing_the_camera_is_reported_and_missed_frames_are_counted() {
        let r = Runner::new(|_| {});
        r.start(Arc::new(Flaky), MODE).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while r.status().state != State::Failed && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let s = r.status();
        assert_eq!(s.state, State::Failed);
        assert_eq!(s.error.unwrap().code, "camera_unplugged");
        assert_eq!((s.stats.frames, s.stats.missed), (3, 3));
        // And it can be started again afterwards.
        r.start(Arc::new(SimulatedCamera), MODE).unwrap();
        assert_eq!(r.status().state, State::Streaming);
    }
}
