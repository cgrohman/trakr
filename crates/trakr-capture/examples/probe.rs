//! Runs every connected camera at once for a few seconds and reports what
//! arrived: `cargo run --release -p trakr-capture --example probe`.

use std::time::Duration;

use trakr_capture::{detect, Kind, Runner};

fn main() {
    let mut found = detect();
    // Webcams must open before the PS4 camera and close after it; see
    // `trakr_daemon::cameras::Cameras::switch`.
    found.sort_by_key(|c| c.kind == Kind::Ps4);
    let running: Vec<_> = found
        .into_iter()
        .filter_map(|cam| {
            println!("{} ({}): {:?}", cam.id, cam.name, cam.source.modes());
            if let Some(e) = &cam.blocked {
                println!("  blocked: {e}");
                return None;
            }
            let runner = Runner::new(|_| {});
            let mode = cam.source.default_mode()?;
            match runner.start(cam.source.clone(), mode) {
                Ok(()) => Some((cam.id, runner)),
                Err(e) => {
                    println!("  failed: {} {e}", e.code);
                    None
                }
            }
        })
        .collect();
    std::thread::sleep(Duration::from_secs(8));
    for (id, runner) in &running {
        let s = runner.status();
        let frame = runner.frames().borrow().clone();
        let encode = frame.map(|f| {
            let t = std::time::Instant::now();
            let size = f.jpeg().map(|j| j.len());
            (size, t.elapsed())
        });
        println!(
            "{id}: {:?} {} {:?} jpeg {encode:?}",
            s.state,
            s.mode.map(|m| m.to_string()).unwrap_or_default(),
            s.stats
        );
    }
    for (_, runner) in running.into_iter().rev() {
        runner.stop();
    }
}
