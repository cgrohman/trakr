//! trakr-daemon: the long-running process that owns a launch monitor session
//! and exposes it over HTTP + Server-Sent Events. This is the single source
//! of truth both the `trakr` CLI and the future Tauri UI talk to — anything
//! either of them can do, an AI agent can do with the same HTTP calls. The
//! API is documented at `GET /v1/openapi.json` (also in `docs/api.md`).

mod api;
#[cfg(test)]
mod api_tests;
mod camera_api;
mod cameras;
mod guard;
mod player_store;
mod pose;
mod settings;
mod state;
mod viewer;

pub use state::{AppState, ConnectRequest};

use std::future::Future;
use std::net::SocketAddr;

use trakr_core::ChipSettings;

/// Run the daemon until `shutdown` completes, then turn any cameras off. `sim` configures the GSPro
/// Open Connect output (host/port of the simulator, e.g. Muni Golf Sim).
/// `initial_chip_settings` only seeds the very first run on a machine --
/// after that, settings saved via `POST /v1/settings` (or the UI) persist
/// across restarts and take precedence.
pub async fn serve(
    bind: SocketAddr,
    sim: trakr_openconnect::Config,
    initial_chip_settings: ChipSettings,
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    let state = AppState::new(sim, initial_chip_settings);
    let cameras = state.0.cameras.clone();
    let pose = state.0.pose.clone();
    let app = api::router(state);
    tracing::info!(%bind, "trakr daemon listening");
    let listener = tokio::net::TcpListener::bind(bind).await?;
    // Not axum's graceful shutdown: that waits for viewers and event streams,
    // which stay connected indefinitely.
    let served = tokio::select! {
        served = async { axum::serve(listener, app).await } => served,
        () = shutdown => Ok(()),
    };
    tokio::task::spawn_blocking(move || {
        pose.stop();
        cameras.stop_all();
    })
    .await?;
    Ok(served?)
}
