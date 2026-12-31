use std::time::{Duration, Instant};

use crate::{
    now_ns, CameraSource, CaptureError, Control, Frame, FrameStream, Mode, Pixels, Result,
};

/// A moving test pattern, for tests and for working on the UI or an agent
/// without a camera.
pub struct SimulatedCamera;

const MODES: [Mode; 2] = [
    Mode {
        width: 640,
        height: 400,
        fps: 60,
    },
    Mode {
        width: 640,
        height: 400,
        fps: 120,
    },
];

impl CameraSource for SimulatedCamera {
    fn modes(&self) -> Vec<Mode> {
        MODES.to_vec()
    }
    fn default_mode(&self) -> Option<Mode> {
        Some(MODES[0])
    }
    fn controls(&self) -> Result<Vec<Control>> {
        Ok(Vec::new())
    }
    fn set_control(&self, name: &str, _value: i64) -> Result<()> {
        Err(CaptureError::new(
            "unknown_control",
            format!("simulated cameras have no control \"{name}\""),
        ))
    }
    fn open(&self, mode: Mode) -> Result<Box<dyn FrameStream>> {
        Ok(Box::new(Pattern {
            mode,
            sequence: 0,
            due: Instant::now(),
        }))
    }
}

struct Pattern {
    mode: Mode,
    sequence: u32,
    due: Instant,
}

impl FrameStream for Pattern {
    fn next(&mut self) -> Result<Option<Frame>> {
        std::thread::sleep(self.due.saturating_duration_since(Instant::now()));
        self.due += Duration::from_secs(1) / self.mode.fps;
        let (w, h) = (self.mode.width as usize, self.mode.height as usize);
        let bar = (self.sequence as usize * 4) % w;
        let mut row = Vec::with_capacity(w * 2);
        for x in 0..w {
            let y = if x.abs_diff(bar) < 8 { 235 } else { 40 };
            row.extend_from_slice(&[y, if x % 2 == 0 { 150 } else { 110 }]);
        }
        let data = row.repeat(h);
        let frame = Frame::new(
            self.sequence,
            now_ns(),
            self.mode.width,
            self.mode.height,
            Pixels::Yuyv(data),
        );
        self.sequence += 1;
        Ok(Some(frame))
    }
}
