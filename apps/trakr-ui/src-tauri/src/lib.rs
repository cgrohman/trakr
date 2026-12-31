//! trakr-ui: the desktop shell. It embeds the trakr daemon (same one `trakr
//! serve` runs) and starts it in the background; the frontend is a plain
//! HTML/JS page that talks to it exactly the way the CLI or an agent would --
//! over the documented HTTP + SSE API at http://127.0.0.1:7011. See
//! docs/api.md. There is no Tauri IPC command surface here on purpose: the
//! UI is a thin client over the API, not a second implementation of it.

use std::net::SocketAddr;

use tracing_subscriber::EnvFilter;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let (quit, mut quitting) = tauri::async_runtime::channel::<()>(1);
    let mut daemon = Some(tauri::async_runtime::spawn(async move {
        let bind: SocketAddr = std::env::var("TRAKR_BIND")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| "127.0.0.1:7011".parse().unwrap());
        let sim_host = std::env::var("TRAKR_SIM_HOST").unwrap_or_else(|_| "127.0.0.1".into());
        let sim_port: u16 = std::env::var("TRAKR_SIM_PORT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(921);
        let sim = trakr_openconnect::Config {
            host: sim_host,
            port: sim_port,
            ..Default::default()
        };
        // Chipping isn't a real hardware mode on any known launch monitor; see
        // docs/skytrak-protocol/chipping-mode.md. These env vars only seed the
        // very first run -- after that, settings saved via the UI's gear icon
        // (POST /v1/settings) persist across restarts and take precedence.
        let initial_chip_settings = trakr_core::ChipSettings {
            chip_on_lob_wedge: std::env::var("TRAKR_CHIP_ON_LOB_WEDGE")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(true),
            force_chip_distance_yd: std::env::var("TRAKR_FORCE_CHIP_DISTANCE_YD")
                .ok()
                .and_then(|s| s.parse().ok()),
            ..Default::default()
        };
        tracing::info!(%bind, sim_host = %sim.host, sim_port = sim.port, ?initial_chip_settings, "starting embedded trakr daemon");
        if let Err(e) = trakr_daemon::serve(bind, sim, initial_chip_settings, async move {
            quitting.recv().await;
        })
        .await
        {
            tracing::error!(error = %e, "embedded daemon failed to start -- is `trakr serve` already running elsewhere on this port?");
        }
    }));

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .build(tauri::generate_context!())
        .expect("error while running tauri application");

    #[cfg(unix)]
    {
        let handle = app.handle().clone();
        tauri::async_runtime::spawn(async move {
            use tokio::signal::unix::{signal, SignalKind};
            if let Ok(mut terminate) = signal(SignalKind::terminate()) {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
            } else {
                let _ = tokio::signal::ctrl_c().await;
            }
            handle.exit(0);
        });
    }

    app.run(move |_app, event| {
        // Give the daemon the chance to turn the cameras off properly.
        if let tauri::RunEvent::Exit = event {
            let _ = quit.try_send(());
            if let Some(daemon) = daemon.take() {
                let _ = tauri::async_runtime::block_on(daemon);
            }
        }
    });
}
