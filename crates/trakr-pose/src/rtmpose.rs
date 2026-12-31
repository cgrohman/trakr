//! RTMPose-m (Halpe26) + optional YOLOX-tiny detector via dynamic ONNX Runtime.

use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use ort::execution_providers::CUDAExecutionProvider;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::TensorRef;
use trakr_swing::{halpe26, Keypoint, Pose};

use crate::{data_dir, PoseError, PoseEstimator, Result};

const POSE_W: usize = 192;
const POSE_H: usize = 256;
const SIMCC_SPLIT_RATIO: f32 = 2.0;
const BBOX_PADDING: f32 = 1.25;
// ImageNet normalization in RGB order. The model's own pipeline.json says
// `to_rgb: true`; rtmlib feeds it BGR, which measurably costs accuracy.
const MEAN: [f32; 3] = [123.675, 116.28, 103.53];
const STD: [f32; 3] = [58.395, 57.12, 57.375];

const DET_SIZE: usize = 416;
const DET_SCORE_THR: f32 = 0.45;

static ORT_INIT: OnceLock<std::result::Result<(), String>> = OnceLock::new();

/// Sessions are kept until the process ends, never released. With CUDA, ONNX
/// Runtime 1.22 otherwise aborts at exit in about a third of runs ("corrupted
/// double-linked list" in its own cleanup). Load this once per process.
pub struct RtmPose {
    pose: ManuallyDrop<Mutex<Session>>,
    detector: Option<ManuallyDrop<Mutex<Session>>>,
    backend: String,
    model_name: String,
}

impl RtmPose {
    pub fn load_default() -> Result<Self> {
        let base = data_dir();
        let runtime_dir = base.join("runtime");
        let models_dir = base.join("models");
        let pose_path = std::env::var("TRAKR_POSE_MODEL")
            .map(PathBuf::from)
            .unwrap_or_else(|_| models_dir.join("rtmpose-m-halpe26.onnx"));
        if !pose_path.exists() {
            return Err(PoseError::Runtime(format!(
                "pose model not found at {}. Run scripts/install-pose-runtime.sh to download RTMPose-m Halpe26",
                pose_path.display()
            )));
        }
        let det_path = models_dir.join("yolox-tiny.onnx");
        let det = det_path.exists().then_some(det_path);
        Self::load(&runtime_dir, &pose_path, det.as_deref())
    }

    pub fn load(runtime_dir: &Path, pose_model: &Path, det_model: Option<&Path>) -> Result<Self> {
        init_ort(runtime_dir)?;
        let (pose_session, backend) = build_session(pose_model)?;
        let detector = det_model.and_then(|p| match build_session(p) {
            Ok((s, _)) => Some(ManuallyDrop::new(Mutex::new(s))),
            Err(e) => {
                tracing::warn!(error = %e, path = %p.display(), "optional person detector did not load; using full-frame fallback");
                None
            }
        });
        let model_name = pose_model
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("rtmpose")
            .to_string();
        tracing::info!(backend = %backend, model = %model_name, detector = detector.is_some(), "loaded pose estimator");
        Ok(Self {
            pose: ManuallyDrop::new(Mutex::new(pose_session)),
            detector,
            backend,
            model_name,
        })
    }

    fn detect_person(
        &self,
        detector: &Mutex<Session>,
        rgb: &[u8],
        width: u32,
        height: u32,
    ) -> Result<Option<[f32; 4]>> {
        let failed = |e: ort::Error| PoseError::Inference(format!("person detector: {e}"));
        let (w, h) = (width as usize, height as usize);
        let scale = (DET_SIZE as f32 / w as f32).min(DET_SIZE as f32 / h as f32);
        let new_w = ((w as f32 * scale) as usize).clamp(1, DET_SIZE);
        let new_h = ((h as f32 * scale) as usize).clamp(1, DET_SIZE);

        // YOLOX expects BGR float32 (0..255) letterboxed with 114.0 padding, NCHW [1, 3, 416, 416].
        let plane = DET_SIZE * DET_SIZE;
        let mut input = vec![114.0f32; 3 * plane];
        for y in 0..new_h {
            let sy = ((y as f32 + 0.5) / scale - 0.5).clamp(0.0, (h - 1) as f32);
            let y0 = sy.floor() as usize;
            let y1 = (y0 + 1).min(h - 1);
            let fy = sy - y0 as f32;
            for x in 0..new_w {
                let sx = ((x as f32 + 0.5) / scale - 0.5).clamp(0.0, (w - 1) as f32);
                let x0 = sx.floor() as usize;
                let x1 = (x0 + 1).min(w - 1);
                let fx = sx - x0 as f32;
                let dst = y * DET_SIZE + x;
                let (r, g, b) = sample_rgb(rgb, w, x0, y0, x1, y1, fx, fy);
                input[dst] = b;
                input[plane + dst] = g;
                input[2 * plane + dst] = r;
            }
        }

        let mut session = detector.lock().unwrap_or_else(|e| e.into_inner());
        let tensor =
            TensorRef::from_array_view(([1usize, 3, DET_SIZE, DET_SIZE], input.as_slice()))
                .map_err(failed)?;
        let outputs = session.run(ort::inputs![tensor]).map_err(failed)?;
        // MMDeploy YOLOX end2end.onnx outputs: dets [1, N, 5] (x1,y1,x2,y2,score) + labels [1, N] (class 0 = person)
        let (dets_shape, dets) = outputs[0].try_extract_tensor::<f32>().map_err(failed)?;
        let labels = (outputs.len() > 1)
            .then(|| {
                outputs[1]
                    .try_extract_tensor::<i64>()
                    .ok()
                    .map(|(_, s)| s.to_vec())
            })
            .flatten();

        let n = if dets_shape.len() == 3 {
            dets_shape[1] as usize
        } else {
            return Err(PoseError::Inference(format!(
                "person detector: unexpected output shape {dets_shape:?}"
            )));
        };
        let mut best: Option<(f32, [f32; 4])> = None;
        for i in 0..n {
            if let Some(ref lbls) = labels {
                if lbls.get(i).copied().unwrap_or(-1) != 0 {
                    continue;
                }
            }
            let base = i * 5;
            if base + 4 >= dets.len() {
                break;
            }
            let score = dets[base + 4];
            if score < DET_SCORE_THR {
                continue;
            }
            let x1 = (dets[base] / scale).clamp(0.0, width as f32);
            let y1 = (dets[base + 1] / scale).clamp(0.0, height as f32);
            let x2 = (dets[base + 2] / scale).clamp(0.0, width as f32);
            let y2 = (dets[base + 3] / scale).clamp(0.0, height as f32);
            let area = (x2 - x1).max(0.0) * (y2 - y1).max(0.0);
            let rank = score * area.sqrt();
            if best.is_none_or(|(b, _)| rank > b) {
                best = Some((rank, [x1, y1, x2, y2]));
            }
        }
        Ok(best.map(|(_, b)| b))
    }
}

impl PoseEstimator for RtmPose {
    fn model_name(&self) -> &str {
        &self.model_name
    }

    fn backend(&self) -> &str {
        &self.backend
    }

    fn estimate(
        &self,
        rgb: &[u8],
        width: u32,
        height: u32,
        hint_bbox: Option<[f32; 4]>,
    ) -> Result<Option<Pose>> {
        let t0 = Instant::now();
        let (w, h) = (width as usize, height as usize);
        if rgb.len() < w * h * 3 {
            return Err(PoseError::Inference(format!(
                "rgb buffer too small: {} < {}",
                rgb.len(),
                w * h * 3
            )));
        }

        let bbox = match (hint_bbox, &self.detector) {
            (Some(bbox), _) => bbox,
            (None, Some(detector)) => match self.detect_person(detector, rgb, width, height)? {
                Some(bbox) => bbox,
                None => return Ok(None),
            },
            // Without a detector, assume someone fills the picture.
            (None, None) => [0.0, 0.0, width as f32, height as f32],
        };

        let (center_x, center_y, scale_w, scale_h) = bbox_to_center_scale(bbox);
        let input = warp_and_normalize(rgb, w, h, center_x, center_y, scale_w, scale_h);

        let mut session = self.pose.lock().unwrap_or_else(|e| e.into_inner());
        let tensor = TensorRef::from_array_view(([1usize, 3, POSE_H, POSE_W], input.as_slice()))
            .map_err(|e| PoseError::Inference(e.to_string()))?;
        let outputs = session
            .run(ort::inputs![tensor])
            .map_err(|e| PoseError::Inference(e.to_string()))?;

        let (sx_shape, sx) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| PoseError::Inference(e.to_string()))?;
        let (sy_shape, sy) = outputs[1]
            .try_extract_tensor::<f32>()
            .map_err(|e| PoseError::Inference(e.to_string()))?;

        if sx_shape.len() != 3 || sy_shape.len() != 3 {
            return Err(PoseError::Inference(format!(
                "unexpected SimCC shapes: {sx_shape:?}, {sy_shape:?}"
            )));
        }
        let k = sx_shape[1] as usize;
        let wx = sx_shape[2] as usize;
        let wy = sy_shape[2] as usize;
        let mut keypoints = Vec::with_capacity(k.max(halpe26::COUNT));
        for i in 0..k {
            let (xi, max_x) = argmax(&sx[i * wx..(i + 1) * wx]);
            let (yi, max_y) = argmax(&sy[i * wy..(i + 1) * wy]);
            let conf = ((max_x + max_y) * 0.5).max(0.0);
            let px = (xi as f32 / SIMCC_SPLIT_RATIO) / POSE_W as f32 * scale_w + center_x
                - scale_w * 0.5;
            let py = (yi as f32 / SIMCC_SPLIT_RATIO) / POSE_H as f32 * scale_h + center_y
                - scale_h * 0.5;
            keypoints.push(Keypoint {
                x: px,
                y: py,
                confidence: conf,
            });
        }

        Ok(Some(Pose {
            keypoints,
            bbox: Some(bbox),
            width,
            height,
            inference_ms: t0.elapsed().as_secs_f32() * 1000.0,
            backend: self.backend.clone(),
        }))
    }
}

fn init_ort(runtime_dir: &Path) -> Result<()> {
    ORT_INIT
        .get_or_init(|| {
            let dylib = find_ort_dylib(runtime_dir).ok_or_else(|| {
                format!(
                    "libonnxruntime not found in {} (set TRAKR_ORT_DYLIB or run scripts/install-pose-runtime.sh)",
                    runtime_dir.display()
                )
            })?;
            ort::init_from(dylib.to_string_lossy())
                .with_name("trakr")
                .commit()
                .map_err(|e| format!("failed to load ONNX Runtime from {}: {e}", dylib.display()))?;

            #[cfg(unix)]
            preload_cuda_libs(dylib.parent().unwrap_or(runtime_dir));
            Ok(())
        })
        .clone()
        .map_err(PoseError::Runtime)
}

fn find_ort_dylib(runtime_dir: &Path) -> Option<PathBuf> {
    if let Ok(p) = std::env::var("TRAKR_ORT_DYLIB") {
        let path = PathBuf::from(p);
        if path.exists() {
            return Some(path);
        }
    }
    #[cfg(target_os = "linux")]
    let candidates = [
        runtime_dir.join("libonnxruntime.so.1.22.0"),
        runtime_dir.join("libonnxruntime.so"),
        PathBuf::from("/usr/local/lib/libonnxruntime.so"),
        PathBuf::from("/usr/lib/libonnxruntime.so"),
    ];
    #[cfg(target_os = "windows")]
    let candidates = [runtime_dir.join("onnxruntime.dll")];
    #[cfg(target_os = "macos")]
    let candidates = [runtime_dir.join("libonnxruntime.dylib")];
    candidates.into_iter().find(|p| p.exists())
}

/// Preload CUDA / cuDNN shared libraries from `dir` with RTLD_GLOBAL so ORT's
/// CUDA execution provider resolves them without requiring LD_LIBRARY_PATH.
#[cfg(unix)]
fn preload_cuda_libs(dir: &Path) {
    use std::ffi::CString;
    // Only direct CUDA/cuDNN top-level deps; libcudnn.so.9 loads its own
    // internal engine plugins via $ORIGIN, and preloading them manually causes
    // a double-free during C++ static teardown.
    let order = [
        "libnvJitLink.so.12",
        "libcudart.so.12",
        "libnvrtc.so.12",
        "libcublasLt.so.12",
        "libcublas.so.12",
        "libcufft.so.11",
        "libcurand.so.10",
        "libcudnn.so.9",
    ];
    for name in order {
        let path = dir.join(name);
        if path.exists() {
            if let Ok(c) = CString::new(path.to_string_lossy().as_bytes()) {
                // SAFETY: `c` is a valid NUL-terminated path; RTLD_GLOBAL makes symbols
                // visible to libonnxruntime_providers_cuda.so when ORT loads it.
                let ptr = unsafe {
                    libc::dlopen(
                        c.as_ptr(),
                        libc::RTLD_LAZY | libc::RTLD_GLOBAL | libc::RTLD_NODELETE,
                    )
                };
                if ptr.is_null() {
                    tracing::debug!(lib = name, "optional CUDA preload skipped");
                }
            }
        }
    }
}

fn build_session(model_path: &Path) -> Result<(Session, String)> {
    // Try CUDA first, unless TRAKR_POSE_DEVICE=cpu.
    let force_cpu = std::env::var("TRAKR_POSE_DEVICE")
        .map(|v| v.eq_ignore_ascii_case("cpu"))
        .unwrap_or(false);
    if !force_cpu {
        match Session::builder()
            .and_then(|b| b.with_optimization_level(GraphOptimizationLevel::Level3))
            .and_then(|b| {
                b.with_execution_providers([CUDAExecutionProvider::default()
                    .build()
                    .error_on_failure()])
            })
            .and_then(|b| b.commit_from_file(model_path))
        {
            Ok(session) => return Ok((session, "cuda".into())),
            Err(e) => {
                tracing::warn!(error = %e, "CUDA execution provider unavailable, falling back to CPU");
            }
        }
    }
    let session = Session::builder()
        .map_err(|e| PoseError::Runtime(e.to_string()))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| PoseError::Runtime(e.to_string()))?
        .with_intra_threads(6)
        .map_err(|e| PoseError::Runtime(e.to_string()))?
        .commit_from_file(model_path)
        .map_err(|e| PoseError::Runtime(e.to_string()))?;
    Ok((session, "cpu".into()))
}

/// The model's `TopDownGetBboxCenterScale` (padding 1.25) + aspect-ratio fix (`192/256`).
fn bbox_to_center_scale(bbox: [f32; 4]) -> (f32, f32, f32, f32) {
    let cx = (bbox[0] + bbox[2]) * 0.5;
    let cy = (bbox[1] + bbox[3]) * 0.5;
    let mut sw = ((bbox[2] - bbox[0]) * BBOX_PADDING).max(16.0);
    let mut sh = ((bbox[3] - bbox[1]) * BBOX_PADDING).max(16.0);
    let aspect = POSE_W as f32 / POSE_H as f32;
    if sw > sh * aspect {
        sh = sw / aspect;
    } else {
        sw = sh * aspect;
    }
    (cx, cy, sw, sh)
}

/// Bilinear top-down affine crop to `192x256` in RGB NCHW ImageNet-normalized layout.
fn warp_and_normalize(
    rgb: &[u8],
    w: usize,
    h: usize,
    cx: f32,
    cy: f32,
    sw: f32,
    sh: f32,
) -> Vec<f32> {
    let plane = POSE_W * POSE_H;
    let mut out = vec![0.0f32; 3 * plane];
    let x_origin = cx - sw * 0.5;
    let y_origin = cy - sh * 0.5;
    let x_step = sw / POSE_W as f32;
    let y_step = sh / POSE_H as f32;

    for dy in 0..POSE_H {
        let sy = y_origin + (dy as f32 + 0.5) * y_step - 0.5;
        for dx in 0..POSE_W {
            let sx = x_origin + (dx as f32 + 0.5) * x_step - 0.5;
            let dst = dy * POSE_W + dx;
            let (r, g, b) = if sx < 0.0 || sy < 0.0 || sx >= w as f32 || sy >= h as f32 {
                (0.0, 0.0, 0.0)
            } else {
                let x0 = sx.floor() as usize;
                let y0 = sy.floor() as usize;
                let x1 = (x0 + 1).min(w - 1);
                let y1 = (y0 + 1).min(h - 1);
                sample_rgb(rgb, w, x0, y0, x1, y1, sx - x0 as f32, sy - y0 as f32)
            };
            out[dst] = (r - MEAN[0]) / STD[0];
            out[plane + dst] = (g - MEAN[1]) / STD[1];
            out[2 * plane + dst] = (b - MEAN[2]) / STD[2];
        }
    }
    out
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn sample_rgb(
    rgb: &[u8],
    w: usize,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    fx: f32,
    fy: f32,
) -> (f32, f32, f32) {
    let i00 = (y0 * w + x0) * 3;
    let i10 = (y0 * w + x1) * 3;
    let i01 = (y1 * w + x0) * 3;
    let i11 = (y1 * w + x1) * 3;
    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;
    let ch = |c: usize| {
        f32::from(rgb[i00 + c]) * w00
            + f32::from(rgb[i10 + c]) * w10
            + f32::from(rgb[i01 + c]) * w01
            + f32::from(rgb[i11 + c]) * w11
    };
    (ch(0), ch(1), ch(2))
}

fn argmax(slice: &[f32]) -> (usize, f32) {
    let mut best_i = 0;
    let mut best_v = f32::NEG_INFINITY;
    for (i, &v) in slice.iter().enumerate() {
        if v > best_v {
            best_v = v;
            best_i = i;
        }
    }
    (best_i, best_v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pose_model_gets_rgb_not_bgr() {
        let red = [255u8, 0, 0].repeat(64 * 64);
        let input = warp_and_normalize(&red, 64, 64, 32.0, 32.0, 48.0, 64.0);
        let plane = POSE_W * POSE_H;
        let centre = (POSE_H / 2) * POSE_W + POSE_W / 2;
        let at = |channel: usize| input[channel * plane + centre];
        assert!((at(0) - (255.0 - MEAN[0]) / STD[0]).abs() < 1e-3);
        assert!((at(1) + MEAN[1] / STD[1]).abs() < 1e-3);
        assert!((at(2) + MEAN[2] / STD[2]).abs() < 1e-3);
    }
}
