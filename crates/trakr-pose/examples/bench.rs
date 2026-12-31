//! Quick Rust `ort` + RTMPose-m Halpe26 benchmark on the local GPU/CPU.
//! Run with: `cargo run --release -p trakr-pose --example bench`

use trakr_pose::load_default;

fn main() {
    let est = load_default().expect("failed to load RTMPose");
    println!("Loaded {} on backend={}", est.model_name(), est.backend());
    let rgb = vec![128u8; 640 * 400 * 3];
    // Warmup
    let first = est.estimate(&rgb, 640, 400, None).expect("warmup failed");
    println!(
        "Warmup (with detector): {:.2} ms, bbox={:?}",
        first.inference_ms, first.bbox
    );
    let hint = Some([160.0, 40.0, 480.0, 380.0]);
    let mut times = Vec::new();
    for _ in 0..20 {
        let p = est.estimate(&rgb, 640, 400, hint).expect("estimate failed");
        times.push(p.inference_ms);
    }
    times.sort_by(|a, b| a.total_cmp(b));
    let avg = times.iter().sum::<f32>() / times.len() as f32;
    println!(
        "20 tracked frames (640x400): avg={:.2} ms, median={:.2} ms, min={:.2} ms",
        avg,
        times[times.len() / 2],
        times[0]
    );

    println!("dropping est...");
    drop(est);
    println!("dropped est cleanly!");
}
