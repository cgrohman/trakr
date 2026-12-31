//! Live human pose estimation (Halpe26) for trakr.
//!
//! Uses ONNX Runtime loaded dynamically (`ort` `load-dynamic`) so the same
//! codebase builds on Linux and Windows without bundling GPU libraries at
//! compile time. On Linux with `~/.local/share/trakr/runtime` and
//! `~/.local/share/trakr/models/rtmpose-m-halpe26.onnx`, it runs on CUDA
//! (GTX 1070+) with automatic CPU fallback.

pub mod rtmpose;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde::Serialize;
use trakr_swing::{halpe26, Keypoint, Pose};

#[derive(Debug, thiserror::Error)]
pub enum PoseError {
    #[error("{0}")]
    Runtime(String),
    #[error("{0}")]
    Inference(String),
}

pub type Result<T> = std::result::Result<T, PoseError>;

/// Status exposed via `GET /v1/pose`.
#[derive(Debug, Clone, Serialize)]
pub struct EngineInfo {
    pub available: bool,
    pub backend: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
}

pub trait PoseEstimator: Send + Sync {
    fn model_name(&self) -> &str;
    fn backend(&self) -> &str;
    /// Estimate Halpe26 keypoints from packed 8-bit RGB (`width * height * 3`).
    /// `hint_bbox` is `[x1, y1, x2, y2]` from the previous tracked frame; without
    /// it, looks for a person first. `None` means there is nobody in the picture.
    fn estimate(
        &self,
        rgb: &[u8],
        width: u32,
        height: u32,
        hint_bbox: Option<[f32; 4]>,
    ) -> Result<Option<Pose>>;
}

/// Standard trakr data directory (`~/.local/share/trakr` on Linux).
pub fn data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("TRAKR_DATA_DIR") {
        return PathBuf::from(dir);
    }
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("trakr")
}

/// Attempt to load the default RTMPose-m Halpe26 estimator from trakr's data dir.
pub fn load_default() -> std::result::Result<Arc<dyn PoseEstimator>, String> {
    let estimator = rtmpose::RtmPose::load_default().map_err(|e| e.to_string())?;
    Ok(Arc::new(estimator))
}

/// Deterministic animated golf-swing Halpe26 skeleton for simulated cameras and tests.
pub struct SimulatedPose {
    tick: AtomicU64,
}

impl Default for SimulatedPose {
    fn default() -> Self {
        Self::new()
    }
}

impl SimulatedPose {
    pub fn new() -> Self {
        Self {
            tick: AtomicU64::new(0),
        }
    }
}

impl PoseEstimator for SimulatedPose {
    fn model_name(&self) -> &str {
        "simulated-halpe26"
    }

    fn backend(&self) -> &str {
        "simulated"
    }

    fn estimate(
        &self,
        _rgb: &[u8],
        width: u32,
        height: u32,
        _hint_bbox: Option<[f32; 4]>,
    ) -> Result<Option<Pose>> {
        let n = self.tick.fetch_add(1, Ordering::Relaxed);
        let phase = (n as f32 * 0.08).sin(); // gentle backswing/downswing oscillation
        let w = width as f32;
        let h = height as f32;
        let cx = w * 0.5;
        let hip_y = h * 0.56;
        let neck_y = h * 0.34;
        let sw = w * 0.14;

        let mut kps = vec![
            Keypoint {
                x: cx,
                y: hip_y,
                confidence: 0.0,
            };
            halpe26::COUNT
        ];
        let mut set = |i: usize, x: f32, y: f32| {
            kps[i] = Keypoint {
                x,
                y,
                confidence: 0.94,
            };
        };

        let sway = phase * sw * 0.08;
        let hip_x = cx + sway;
        let neck_x = cx - sw * 0.12 + sway * 0.4;
        set(halpe26::HIP, hip_x, hip_y);
        set(halpe26::NECK, neck_x, neck_y);
        set(halpe26::HEAD, neck_x, neck_y - h * 0.11);
        set(halpe26::NOSE, neck_x, neck_y - h * 0.08);
        set(halpe26::LEFT_EYE, neck_x + sw * 0.10, neck_y - h * 0.09);
        set(halpe26::RIGHT_EYE, neck_x - sw * 0.10, neck_y - h * 0.09);
        set(halpe26::LEFT_EAR, neck_x + sw * 0.20, neck_y - h * 0.08);
        set(halpe26::RIGHT_EAR, neck_x - sw * 0.20, neck_y - h * 0.08);

        set(
            halpe26::LEFT_SHOULDER,
            neck_x + sw * 0.52,
            neck_y - h * 0.01,
        );
        set(
            halpe26::RIGHT_SHOULDER,
            neck_x - sw * 0.52,
            neck_y + h * 0.02,
        );
        set(halpe26::LEFT_HIP, hip_x + sw * 0.36, hip_y);
        set(halpe26::RIGHT_HIP, hip_x - sw * 0.36, hip_y);

        // Arms swing smoothly in front of torso
        let hand_x = cx + phase * sw * 1.1;
        let hand_y = hip_y + h * 0.02 - phase.abs() * h * 0.18;
        set(
            halpe26::LEFT_ELBOW,
            (neck_x + sw * 0.52 + hand_x) * 0.52,
            (neck_y + hand_y) * 0.5,
        );
        set(
            halpe26::RIGHT_ELBOW,
            (neck_x - sw * 0.52 + hand_x) * 0.48,
            (neck_y + hand_y) * 0.52,
        );
        set(halpe26::LEFT_WRIST, hand_x, hand_y);
        set(halpe26::RIGHT_WRIST, hand_x - sw * 0.08, hand_y + h * 0.01);

        let ankle_y = h * 0.88;
        let knee_y = h * 0.72;
        set(halpe26::LEFT_KNEE, cx + sw * 0.48, knee_y);
        set(halpe26::RIGHT_KNEE, cx - sw * 0.48, knee_y);
        set(halpe26::LEFT_ANKLE, cx + sw * 0.60, ankle_y);
        set(halpe26::RIGHT_ANKLE, cx - sw * 0.60, ankle_y);
        set(halpe26::LEFT_HEEL, cx + sw * 0.55, ankle_y + h * 0.02);
        set(halpe26::RIGHT_HEEL, cx - sw * 0.55, ankle_y + h * 0.02);
        set(halpe26::LEFT_BIG_TOE, cx + sw * 0.72, ankle_y + h * 0.03);
        set(halpe26::RIGHT_BIG_TOE, cx - sw * 0.72, ankle_y + h * 0.03);
        set(halpe26::LEFT_SMALL_TOE, cx + sw * 0.76, ankle_y + h * 0.02);
        set(halpe26::RIGHT_SMALL_TOE, cx - sw * 0.76, ankle_y + h * 0.02);

        Ok(Some(Pose {
            keypoints: kps,
            bbox: Some([cx - sw * 1.1, h * 0.16, cx + sw * 1.1, h * 0.94]),
            width,
            height,
            inference_ms: 0.4,
            backend: "simulated".into(),
        }))
    }
}

/// Joints sit just inside the body's outline, so grow their box a little to match
/// the person boxes the model was trained on. The estimator adds the model's own
/// 1.25 margin on top; a larger value here only shrinks the golfer in its input.
const OUTLINE_PADDING: f32 = 1.1;

/// Derive the `[x1, y1, x2, y2]` person box to track from confident keypoints.
pub fn bbox_from_pose(pose: &Pose) -> Option<[f32; 4]> {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut count = 0usize;
    for kp in &pose.keypoints {
        if kp.confidence >= trakr_swing::MIN_CONFIDENCE {
            min_x = min_x.min(kp.x);
            min_y = min_y.min(kp.y);
            max_x = max_x.max(kp.x);
            max_y = max_y.max(kp.y);
            count += 1;
        }
    }
    if count < 6 {
        return None;
    }
    let cx = (min_x + max_x) * 0.5;
    let cy = (min_y + max_y) * 0.5;
    let half_w = ((max_x - min_x) * 0.5 * OUTLINE_PADDING).max(40.0);
    let half_h = ((max_y - min_y) * 0.5 * OUTLINE_PADDING).max(60.0);
    let w = pose.width as f32;
    let h = pose.height as f32;
    Some([
        (cx - half_w).clamp(0.0, w),
        (cy - half_h).clamp(0.0, h),
        (cx + half_w).clamp(0.0, w),
        (cy + half_h).clamp(0.0, h),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulated_pose_returns_26_joints_and_valid_bbox() {
        let est = SimulatedPose::new();
        let p = est.estimate(&[], 640, 400, None).unwrap().unwrap();
        assert_eq!(p.keypoints.len(), halpe26::COUNT);
        let bbox = bbox_from_pose(&p).unwrap();
        assert!(bbox[2] > bbox[0] && bbox[3] > bbox[1]);
    }
}
