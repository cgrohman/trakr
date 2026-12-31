//! Adaptive One-Euro low-pass filter for live 2D keypoints.
//!
//! Raw 2D pose outputs jitter by 1-3 px frame to frame even when the golfer is
//! still at address, which makes live angle readouts flicker. A One-Euro filter
//! uses a low cutoff while still and opens up automatically as joint speed
//! increases during the downswing, keeping latency negligible.

use crate::{Keypoint, Pose, MIN_CONFIDENCE};

#[derive(Debug, Clone)]
struct AxisFilter {
    x_prev: f32,
    dx_prev: f32,
    t_prev: f64,
    initialized: bool,
}

impl AxisFilter {
    fn new() -> Self {
        Self {
            x_prev: 0.0,
            dx_prev: 0.0,
            t_prev: 0.0,
            initialized: false,
        }
    }

    fn reset(&mut self) {
        self.initialized = false;
    }

    fn filter(&mut self, x: f32, t_sec: f64, min_cutoff: f32, beta: f32, d_cutoff: f32) -> f32 {
        if !self.initialized {
            self.x_prev = x;
            self.dx_prev = 0.0;
            self.t_prev = t_sec;
            self.initialized = true;
            return x;
        }
        let dt = (t_sec - self.t_prev) as f32;
        if dt <= 1e-5 || dt > 0.5 {
            self.x_prev = x;
            self.dx_prev = 0.0;
            self.t_prev = t_sec;
            return x;
        }
        self.t_prev = t_sec;
        let dx = (x - self.x_prev) / dt;
        let a_d = alpha(d_cutoff, dt);
        let dx_hat = a_d * dx + (1.0 - a_d) * self.dx_prev;
        let cutoff = min_cutoff + beta * dx_hat.abs();
        let a = alpha(cutoff, dt);
        let x_hat = a * x + (1.0 - a) * self.x_prev;
        self.x_prev = x_hat;
        self.dx_prev = dx_hat;
        x_hat
    }
}

fn alpha(cutoff: f32, dt: f32) -> f32 {
    let tau = 1.0 / (2.0 * std::f32::consts::PI * cutoff.max(1e-3));
    1.0 / (1.0 + tau / dt)
}

/// Per-keypoint One-Euro smoother for a single camera stream.
#[derive(Debug, Clone)]
pub struct PoseSmoother {
    min_cutoff: f32,
    beta: f32,
    d_cutoff: f32,
    axes: Vec<(AxisFilter, AxisFilter)>,
}

impl Default for PoseSmoother {
    fn default() -> Self {
        Self::new(1.8, 0.04, 1.0)
    }
}

impl PoseSmoother {
    pub fn new(min_cutoff: f32, beta: f32, d_cutoff: f32) -> Self {
        Self {
            min_cutoff,
            beta,
            d_cutoff,
            axes: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        for (fx, fy) in &mut self.axes {
            fx.reset();
            fy.reset();
        }
    }

    pub fn smooth(&mut self, pose: &Pose, captured_ns: u64) -> Pose {
        let t_sec = captured_ns as f64 / 1e9;
        if self.axes.len() != pose.keypoints.len() {
            self.axes = (0..pose.keypoints.len())
                .map(|_| (AxisFilter::new(), AxisFilter::new()))
                .collect();
        }
        let keypoints = pose
            .keypoints
            .iter()
            .zip(self.axes.iter_mut())
            .map(|(kp, (fx, fy))| {
                if kp.confidence < MIN_CONFIDENCE {
                    fx.reset();
                    fy.reset();
                    return *kp;
                }
                Keypoint {
                    x: fx.filter(kp.x, t_sec, self.min_cutoff, self.beta, self.d_cutoff),
                    y: fy.filter(kp.y, t_sec, self.min_cutoff, self.beta, self.d_cutoff),
                    confidence: kp.confidence,
                }
            })
            .collect();
        Pose {
            keypoints,
            bbox: pose.bbox,
            width: pose.width,
            height: pose.height,
            inference_ms: pose.inference_ms,
            backend: pose.backend.clone(),
        }
    }
}
