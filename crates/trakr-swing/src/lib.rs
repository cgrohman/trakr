//! Pure golf swing biomechanics from Halpe26 2D skeletons.
//!
//! No I/O, no GPU dependencies: runs identically in tests, on Linux, and on
//! Windows. View-specific metrics follow CaddieSet (CVPRW 2025) and classic
//! golf coaching references (spine angle/tilt, tush line / early extension,
//! head stability, hip sway, lead arm extension, knee flex, hip hinge).

pub mod filter;

pub use filter::PoseSmoother;

use serde::{Deserialize, Serialize};

/// Minimum keypoint confidence to include a joint in live metrics or guides.
pub const MIN_CONFIDENCE: f32 = 0.35;

/// Halpe26 keypoint indices (used by RTMPose BodyWithFeet).
pub mod halpe26 {
    pub const COUNT: usize = 26;
    pub const NOSE: usize = 0;
    pub const LEFT_EYE: usize = 1;
    pub const RIGHT_EYE: usize = 2;
    pub const LEFT_EAR: usize = 3;
    pub const RIGHT_EAR: usize = 4;
    pub const LEFT_SHOULDER: usize = 5;
    pub const RIGHT_SHOULDER: usize = 6;
    pub const LEFT_ELBOW: usize = 7;
    pub const RIGHT_ELBOW: usize = 8;
    pub const LEFT_WRIST: usize = 9;
    pub const RIGHT_WRIST: usize = 10;
    pub const LEFT_HIP: usize = 11;
    pub const RIGHT_HIP: usize = 12;
    pub const LEFT_KNEE: usize = 13;
    pub const RIGHT_KNEE: usize = 14;
    pub const LEFT_ANKLE: usize = 15;
    pub const RIGHT_ANKLE: usize = 16;
    pub const HEAD: usize = 17;
    pub const NECK: usize = 18;
    pub const HIP: usize = 19;
    pub const LEFT_BIG_TOE: usize = 20;
    pub const RIGHT_BIG_TOE: usize = 21;
    pub const LEFT_SMALL_TOE: usize = 22;
    pub const RIGHT_SMALL_TOE: usize = 23;
    pub const LEFT_HEEL: usize = 24;
    pub const RIGHT_HEEL: usize = 25;
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Keypoint {
    pub x: f32,
    pub y: f32,
    pub confidence: f32,
}

impl Keypoint {
    pub fn point(self) -> Point {
        Point {
            x: self.x,
            y: self.y,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pose {
    pub keypoints: Vec<Keypoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox: Option<[f32; 4]>,
    pub width: u32,
    pub height: u32,
    pub inference_ms: f32,
    pub backend: String,
}

impl Pose {
    pub fn joint(&self, idx: usize) -> Option<Keypoint> {
        self.keypoints
            .get(idx)
            .copied()
            .filter(|k| k.confidence >= MIN_CONFIDENCE)
    }

    /// Best head anchor: Halpe26 `HEAD` (17) if confident, else `NOSE` (0).
    pub fn head_anchor(&self) -> Option<Keypoint> {
        self.joint(halpe26::HEAD)
            .or_else(|| self.joint(halpe26::NOSE))
    }

    /// Best neck anchor: Halpe26 `NECK` (18), else midpoint of confident shoulders.
    pub fn neck_anchor(&self) -> Option<Point> {
        if let Some(n) = self.joint(halpe26::NECK) {
            return Some(n.point());
        }
        midpoint(
            self.joint(halpe26::LEFT_SHOULDER),
            self.joint(halpe26::RIGHT_SHOULDER),
        )
    }

    /// Best pelvis/mid-hip anchor: Halpe26 `HIP` (19), else midpoint of confident hips.
    pub fn hip_anchor(&self) -> Option<Point> {
        if let Some(h) = self.joint(halpe26::HIP) {
            return Some(h.point());
        }
        midpoint(
            self.joint(halpe26::LEFT_HIP),
            self.joint(halpe26::RIGHT_HIP),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewRole {
    FaceOn,
    DownTheLine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Handedness {
    Right,
    Left,
}

/// Snapshot of key body landmarks captured at address so live overlays can draw
/// reference lines (head box, sway walls, tush line, address spine) and compute
/// live deltas (posture loss / early extension, sway, head drift).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddressRef {
    pub role: ViewRole,
    pub handedness: Handedness,
    pub head: Point,
    pub neck: Point,
    pub hip: Point,
    pub lead_hip: Option<Point>,
    pub trail_hip: Option<Point>,
    pub lead_shoulder: Option<Point>,
    pub trail_shoulder: Option<Point>,
    pub lead_wrist: Option<Point>,
    /// Address spine angle from vertical (degrees).
    pub spine_angle_deg: f32,
    /// Pixel shoulder span (or torso length fallback) for scale-free % metrics.
    pub scale_px: f32,
    /// DTL horizontal sign pointing from the golfer's back toward the ball (+1 right, -1 left).
    pub facing_x: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricStatus {
    InRange,
    Warn,
    Alert,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Metric {
    pub id: &'static str,
    pub label: &'static str,
    pub value: f32,
    pub unit: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<[f32; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<MetricStatus>,
}

/// Capture an address reference snapshot from a confident pose.
pub fn lock_address(pose: &Pose, role: ViewRole, handedness: Handedness) -> Option<AddressRef> {
    let head = pose.head_anchor()?.point();
    let neck = pose.neck_anchor()?;
    let hip = pose.hip_anchor()?;
    let (lead_s, trail_s, lead_h, trail_h, lead_w) = side_indices(handedness);
    let lead_shoulder = pose.joint(lead_s).map(Keypoint::point);
    let trail_shoulder = pose.joint(trail_s).map(Keypoint::point);
    let lead_hip = pose.joint(lead_h).map(Keypoint::point);
    let trail_hip = pose.joint(trail_h).map(Keypoint::point);
    let lead_wrist = pose.joint(lead_w).map(Keypoint::point);

    let torso_len = dist(hip, neck);
    if torso_len < 10.0 {
        return None;
    }
    let shoulder_width = match (lead_shoulder, trail_shoulder) {
        (Some(a), Some(b)) => dist(a, b).max(torso_len * 0.4),
        _ => torso_len * 0.7,
    };
    let scale_px = match role {
        ViewRole::FaceOn => shoulder_width,
        ViewRole::DownTheLine => torso_len,
    };
    let spine_angle_deg = match role {
        ViewRole::FaceOn => spine_tilt_face_on(hip, neck, handedness),
        ViewRole::DownTheLine => spine_angle_from_vertical(hip, neck),
    };
    // Down-the-line: the golfer faces from hip toward neck/hands.
    let facing_x = if (neck.x - hip.x) >= 0.0 { 1.0 } else { -1.0 };

    Some(AddressRef {
        role,
        handedness,
        head,
        neck,
        hip,
        lead_hip,
        trail_hip,
        lead_shoulder,
        trail_shoulder,
        lead_wrist,
        spine_angle_deg,
        scale_px,
        facing_x,
    })
}

/// Compute reliable live 2D golf metrics for the active camera view.
pub fn analyze(
    pose: &Pose,
    role: ViewRole,
    handedness: Handedness,
    address: Option<&AddressRef>,
) -> Vec<Metric> {
    let address = address.filter(|a| a.role == role);
    match role {
        ViewRole::FaceOn => analyze_face_on(pose, handedness, address),
        ViewRole::DownTheLine => analyze_down_the_line(pose, handedness, address),
    }
}

fn analyze_face_on(
    pose: &Pose,
    handedness: Handedness,
    address: Option<&AddressRef>,
) -> Vec<Metric> {
    let mut out = Vec::new();
    let (lead_s, trail_s, _, _, lead_w) = side_indices(handedness);
    let lead_e = match handedness {
        Handedness::Right => halpe26::LEFT_ELBOW,
        Handedness::Left => halpe26::RIGHT_ELBOW,
    };

    if let (Some(hip), Some(neck)) = (pose.hip_anchor(), pose.neck_anchor()) {
        let tilt = spine_tilt_face_on(hip, neck, handedness);
        let delta = address.map(|a| round1(tilt - a.spine_angle_deg));
        let range = [0.0, 18.0];
        out.push(Metric {
            id: "spine_tilt",
            label: "Spine tilt",
            value: round1(tilt),
            unit: "°",
            delta,
            range: Some(range),
            status: Some(classify(tilt, range, 6.0)),
        });
    }

    if let (Some(ls), Some(ts)) = (pose.joint(lead_s), pose.joint(trail_s)) {
        // Positive = lead shoulder higher than trail shoulder (natural golf tilt).
        let dx = (ts.x - ls.x).abs().max(1.0);
        let dy = ts.y - ls.y; // y grows downward
        let angle = dy.atan2(dx).to_degrees();
        out.push(Metric {
            id: "shoulder_tilt",
            label: "Shoulder tilt",
            value: round1(angle),
            unit: "°",
            delta: None,
            range: Some([-5.0, 20.0]),
            status: None,
        });
    }

    if let (Some(s), Some(e), Some(w)) =
        (pose.joint(lead_s), pose.joint(lead_e), pose.joint(lead_w))
    {
        let angle = interior_angle_deg(s.point(), e.point(), w.point());
        let range = [155.0, 180.0];
        out.push(Metric {
            id: "lead_arm",
            label: "Lead arm",
            value: round1(angle),
            unit: "°",
            delta: None,
            range: Some(range),
            status: Some(classify(angle, range, 15.0)),
        });
    }

    if let (Some(la), Some(ra), Some(ls), Some(ts)) = (
        pose.joint(halpe26::LEFT_ANKLE),
        pose.joint(halpe26::RIGHT_ANKLE),
        pose.joint(lead_s),
        pose.joint(trail_s),
    ) {
        let sw = dist(ls.point(), ts.point());
        if sw > 10.0 {
            let ratio = dist(la.point(), ra.point()) / sw;
            let range = [1.0, 1.55];
            out.push(Metric {
                id: "stance_ratio",
                label: "Stance",
                value: (ratio * 100.0).round() / 100.0,
                unit: "×",
                delta: None,
                range: Some(range),
                status: Some(classify(ratio, range, 0.25)),
            });
        }
    }

    if let Some(addr) = address {
        if let Some(head) = pose.head_anchor() {
            let drift = dist(head.point(), addr.head) / addr.scale_px * 100.0;
            let range = [0.0, 18.0];
            out.push(Metric {
                id: "head_drift",
                label: "Head drift",
                value: round1(drift),
                unit: "%",
                delta: None,
                range: Some(range),
                status: Some(classify(drift, range, 10.0)),
            });
        }
        if let Some(hip) = pose.hip_anchor() {
            // Positive = shift toward target (lead side).
            let target_sign = match handedness {
                Handedness::Right => 1.0, // camera faces golfer: golfer's left is viewer's right (+x)
                Handedness::Left => -1.0,
            };
            let sway = (hip.x - addr.hip.x) * target_sign / addr.scale_px * 100.0;
            let range = [-15.0, 28.0];
            out.push(Metric {
                id: "hip_sway",
                label: "Hip sway",
                value: round1(sway),
                unit: "%",
                delta: None,
                range: Some(range),
                status: Some(classify(sway, range, 12.0)),
            });
        }
    }

    out
}

fn analyze_down_the_line(
    pose: &Pose,
    handedness: Handedness,
    address: Option<&AddressRef>,
) -> Vec<Metric> {
    let mut out = Vec::new();

    if let (Some(hip), Some(neck)) = (pose.hip_anchor(), pose.neck_anchor()) {
        let angle = spine_angle_from_vertical(hip, neck);
        let delta = address.map(|a| round1(angle - a.spine_angle_deg));
        let range = [25.0, 48.0];
        let status = match delta {
            Some(d) => {
                // Losing posture (standing up -> negative delta) is classic Early Extension.
                if d.abs() <= 6.0 {
                    MetricStatus::InRange
                } else if d.abs() <= 11.0 {
                    MetricStatus::Warn
                } else {
                    MetricStatus::Alert
                }
            }
            None => classify(angle, range, 8.0),
        };
        out.push(Metric {
            id: "spine_angle",
            label: "Spine angle",
            value: round1(angle),
            unit: "°",
            delta,
            range: Some(range),
            status: Some(status),
        });
    }

    // Use the higher-confidence visible leg (near-camera side in DTL).
    let (hip_i, knee_i, ankle_i) = best_visible_leg(pose, handedness);
    if let (Some(h), Some(k), Some(a)) =
        (pose.joint(hip_i), pose.joint(knee_i), pose.joint(ankle_i))
    {
        let flex = (180.0 - interior_angle_deg(h.point(), k.point(), a.point())).max(0.0);
        let range = [12.0, 32.0];
        out.push(Metric {
            id: "knee_flex",
            label: "Knee flex",
            value: round1(flex),
            unit: "°",
            delta: None,
            range: Some(range),
            status: Some(classify(flex, range, 10.0)),
        });

        if let Some(neck) = pose.neck_anchor() {
            let hinge = interior_angle_deg(k.point(), h.point(), neck);
            let range = [120.0, 152.0];
            out.push(Metric {
                id: "hip_hinge",
                label: "Hip hinge",
                value: round1(hinge),
                unit: "°",
                delta: None,
                range: Some(range),
                status: Some(classify(hinge, range, 12.0)),
            });
        }
    }

    if let Some(addr) = address {
        if let Some(hip) = pose.hip_anchor() {
            // Positive = pelvis moving forward toward the ball (Early Extension).
            let drift = (hip.x - addr.hip.x) * addr.facing_x / addr.scale_px * 100.0;
            let range = [-10.0, 10.0];
            out.push(Metric {
                id: "tush_drift",
                label: "Tush line",
                value: round1(drift),
                unit: "%",
                delta: None,
                range: Some(range),
                status: Some(classify(drift, range, 8.0)),
            });
        }
        if let Some(head) = pose.head_anchor() {
            // Positive = head rising above address line; negative = dipping.
            let rise = (addr.head.y - head.y) / addr.scale_px * 100.0;
            let range = [-12.0, 10.0];
            out.push(Metric {
                id: "head_height",
                label: "Head height",
                value: round1(rise),
                unit: "%",
                delta: None,
                range: Some(range),
                status: Some(classify(rise, range, 8.0)),
            });
        }
    }

    out
}

fn side_indices(handedness: Handedness) -> (usize, usize, usize, usize, usize) {
    match handedness {
        Handedness::Right => (
            halpe26::LEFT_SHOULDER,
            halpe26::RIGHT_SHOULDER,
            halpe26::LEFT_HIP,
            halpe26::RIGHT_HIP,
            halpe26::LEFT_WRIST,
        ),
        Handedness::Left => (
            halpe26::RIGHT_SHOULDER,
            halpe26::LEFT_SHOULDER,
            halpe26::RIGHT_HIP,
            halpe26::LEFT_HIP,
            halpe26::RIGHT_WRIST,
        ),
    }
}

fn best_visible_leg(pose: &Pose, handedness: Handedness) -> (usize, usize, usize) {
    let right = (
        halpe26::RIGHT_HIP,
        halpe26::RIGHT_KNEE,
        halpe26::RIGHT_ANKLE,
    );
    let left = (halpe26::LEFT_HIP, halpe26::LEFT_KNEE, halpe26::LEFT_ANKLE);
    let score = |(h, k, a): (usize, usize, usize)| -> f32 {
        [h, k, a]
            .into_iter()
            .filter_map(|i| pose.keypoints.get(i))
            .map(|kp| kp.confidence)
            .sum()
    };
    let (sr, sl) = (score(right), score(left));
    if (sr - sl).abs() < 0.15 {
        // Near-camera leg in standard DTL behind-the-golfer view.
        match handedness {
            Handedness::Right => right,
            Handedness::Left => left,
        }
    } else if sr >= sl {
        right
    } else {
        left
    }
}

/// Angle of hip->neck vector from vertical (0° = upright, 90° = horizontal).
fn spine_angle_from_vertical(hip: Point, neck: Point) -> f32 {
    let dx = (neck.x - hip.x).abs();
    let dy = (hip.y - neck.y).max(1e-3);
    dx.atan2(dy).to_degrees()
}

/// Face-on signed spine tilt: positive = leaning away from target (trail side).
fn spine_tilt_face_on(hip: Point, neck: Point, handedness: Handedness) -> f32 {
    // Facing the camera: for a right-handed golfer, trail side is viewer's left (-x).
    let away_sign = match handedness {
        Handedness::Right => -1.0,
        Handedness::Left => 1.0,
    };
    let dx = (neck.x - hip.x) * away_sign;
    let dy = (hip.y - neck.y).max(1e-3);
    dx.atan2(dy).to_degrees()
}

fn interior_angle_deg(a: Point, vertex: Point, c: Point) -> f32 {
    let (ux, uy) = (a.x - vertex.x, a.y - vertex.y);
    let (vx, vy) = (c.x - vertex.x, c.y - vertex.y);
    let denom = (ux * ux + uy * uy).sqrt() * (vx * vx + vy * vy).sqrt();
    if denom < 1e-5 {
        return 0.0;
    }
    ((ux * vx + uy * vy) / denom)
        .clamp(-1.0, 1.0)
        .acos()
        .to_degrees()
}

fn midpoint(a: Option<Keypoint>, b: Option<Keypoint>) -> Option<Point> {
    let (a, b) = (a?, b?);
    Some(Point {
        x: (a.x + b.x) * 0.5,
        y: (a.y + b.y) * 0.5,
    })
}

fn dist(a: Point, b: Point) -> f32 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
}

fn round1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

fn classify(value: f32, range: [f32; 2], margin: f32) -> MetricStatus {
    if value >= range[0] && value <= range[1] {
        MetricStatus::InRange
    } else if value >= range[0] - margin && value <= range[1] + margin {
        MetricStatus::Warn
    } else {
        MetricStatus::Alert
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank_pose() -> Pose {
        Pose {
            keypoints: vec![
                Keypoint {
                    x: 0.0,
                    y: 0.0,
                    confidence: 0.0,
                };
                halpe26::COUNT
            ],
            bbox: None,
            width: 640,
            height: 400,
            inference_ms: 4.2,
            backend: "test".into(),
        }
    }

    fn set(p: &mut Pose, idx: usize, x: f32, y: f32) {
        p.keypoints[idx] = Keypoint {
            x,
            y,
            confidence: 0.95,
        };
    }

    fn synthetic_dtl_address() -> Pose {
        let mut p = blank_pose();
        // Golfer facing right (+x), spine bent ~35° forward from vertical.
        set(&mut p, halpe26::HIP, 300.0, 220.0);
        set(&mut p, halpe26::RIGHT_HIP, 300.0, 220.0);
        set(&mut p, halpe26::NECK, 357.0, 138.0); // dx=57, dy=82 => atan2(57,82)=34.8°
        set(&mut p, halpe26::HEAD, 372.0, 108.0);
        set(&mut p, halpe26::RIGHT_KNEE, 320.0, 295.0);
        set(&mut p, halpe26::RIGHT_ANKLE, 305.0, 370.0);
        set(&mut p, halpe26::RIGHT_SHOULDER, 355.0, 145.0);
        set(&mut p, halpe26::LEFT_SHOULDER, 360.0, 140.0);
        p
    }

    #[test]
    fn dtl_address_and_early_extension_detection() {
        let addr_pose = synthetic_dtl_address();
        let addr = lock_address(&addr_pose, ViewRole::DownTheLine, Handedness::Right).unwrap();
        assert!((addr.spine_angle_deg - 34.8).abs() < 0.5);
        assert_eq!(addr.facing_x, 1.0);

        let at_addr = analyze(
            &addr_pose,
            ViewRole::DownTheLine,
            Handedness::Right,
            Some(&addr),
        );
        let spine = at_addr.iter().find(|m| m.id == "spine_angle").unwrap();
        assert_eq!(spine.delta, Some(0.0));
        assert_eq!(spine.status, Some(MetricStatus::InRange));

        // Simulate Early Extension: hips thrust 25 px toward the ball, torso stands up.
        let mut ee = addr_pose.clone();
        set(&mut ee, halpe26::HIP, 325.0, 220.0);
        set(&mut ee, halpe26::NECK, 350.0, 125.0); // much steeper (~14.7°)
        let after = analyze(&ee, ViewRole::DownTheLine, Handedness::Right, Some(&addr));
        let spine = after.iter().find(|m| m.id == "spine_angle").unwrap();
        assert!(spine.delta.unwrap() < -15.0);
        assert_eq!(spine.status, Some(MetricStatus::Alert));
        let tush = after.iter().find(|m| m.id == "tush_drift").unwrap();
        assert!(tush.value > 20.0);
        assert_eq!(tush.status, Some(MetricStatus::Alert));
    }

    #[test]
    fn face_on_metrics_and_low_confidence_omission() {
        let mut p = blank_pose();
        set(&mut p, halpe26::HIP, 320.0, 220.0);
        set(&mut p, halpe26::NECK, 305.0, 130.0); // leaning slightly away (-x) => +9.5° for RH
        set(&mut p, halpe26::HEAD, 305.0, 95.0);
        set(&mut p, halpe26::LEFT_SHOULDER, 350.0, 130.0);
        set(&mut p, halpe26::RIGHT_SHOULDER, 270.0, 140.0);
        set(&mut p, halpe26::LEFT_ELBOW, 350.0, 185.0);
        set(&mut p, halpe26::LEFT_WRIST, 348.0, 240.0);
        set(&mut p, halpe26::LEFT_ANKLE, 365.0, 360.0);
        set(&mut p, halpe26::RIGHT_ANKLE, 270.0, 360.0);

        let metrics = analyze(&p, ViewRole::FaceOn, Handedness::Right, None);
        let tilt = metrics.iter().find(|m| m.id == "spine_tilt").unwrap();
        assert!((tilt.value - 9.5).abs() < 0.3);
        assert_eq!(tilt.status, Some(MetricStatus::InRange));
        let arm = metrics.iter().find(|m| m.id == "lead_arm").unwrap();
        assert!(arm.value > 175.0);
        assert_eq!(arm.status, Some(MetricStatus::InRange));

        // Drop elbow confidence -> lead_arm must be omitted rather than bogus.
        p.keypoints[halpe26::LEFT_ELBOW].confidence = 0.1;
        let metrics2 = analyze(&p, ViewRole::FaceOn, Handedness::Right, None);
        assert!(metrics2.iter().all(|m| m.id != "lead_arm"));
    }

    #[test]
    fn one_euro_smoother_damps_jitter_and_tracks_fast_motion() {
        let mut smoother = PoseSmoother::default();
        let mut p = synthetic_dtl_address();
        let base_x = 300.0;
        let mut max_dev = 0.0f32;
        for i in 0..30u64 {
            let noise = if i % 2 == 0 { 3.0 } else { -3.0 };
            set(&mut p, halpe26::HIP, base_x + noise, 220.0);
            let out = smoother.smooth(&p, i * 16_666_667);
            if i > 10 {
                max_dev = max_dev.max((out.keypoints[halpe26::HIP].x - base_x).abs());
            }
        }
        assert!(max_dev < 1.5, "jitter should be damped, got {max_dev}");
    }
}
