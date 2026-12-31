//! `/v1/cameras` and `/v1/pose`. Every call returns the resulting state, so a
//! caller never has to poll to find out whether something worked.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::watch;
use trakr_capture::{CaptureError, Frame};

use crate::api::{err, ApiJson};
use crate::cameras::{CameraPatch, Cameras};
use crate::pose::{PoseOverlay, PoseService};
use crate::state::AppState;

/// Frames sent but not yet acknowledged. Two keeps the pipe busy without
/// letting old frames queue up in socket buffers.
const MAX_IN_FLIGHT: u32 = 2;
/// A viewer that stops acknowledging this long is gone.
const VIEWER_TIMEOUT: Duration = Duration::from_secs(10);

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/cameras", get(list))
        .route("/v1/cameras/{id}", get(show).patch(update))
        .route("/v1/cameras/{id}/start", post(start))
        .route("/v1/cameras/{id}/stop", post(stop))
        .route("/v1/cameras/{id}/snapshot", get(snapshot))
        .route("/v1/cameras/{id}/stream", get(stream))
        .route(
            "/v1/cameras/{id}/address",
            post(lock_address).delete(clear_address),
        )
        .route("/v1/pose", get(pose_status).patch(pose_update))
}

/// Camera calls wait on hardware, so they run off the async threads.
async fn blocking<T: Send + 'static>(
    state: &AppState,
    work: impl FnOnce(&Cameras) -> Result<T, CaptureError> + Send + 'static,
) -> Result<T, CaptureError> {
    let cameras = state.0.cameras.clone();
    tokio::task::spawn_blocking(move || work(&cameras))
        .await
        .map_err(|e| CaptureError::new("camera_failed", e.to_string()))?
}

async fn blocking_pose<T: Send + 'static>(
    state: &AppState,
    work: impl FnOnce(&PoseService) -> Result<T, CaptureError> + Send + 'static,
) -> Result<T, CaptureError> {
    let pose = state.0.pose.clone();
    tokio::task::spawn_blocking(move || work(&pose))
        .await
        .map_err(|e| CaptureError::new("pose_failed", e.to_string()))?
}

fn problem(e: CaptureError) -> Response {
    let status = match e.code {
        "no_such_camera" => 404,
        "camera_busy"
        | "camera_disconnected"
        | "camera_not_streaming"
        | "camera_unplugged"
        | "needs_firmware"
        | "usb_bandwidth"
        | "pose_disabled"
        | "pose_unavailable"
        | "no_pose_yet"
        | "pose_incomplete" => 409,
        "unsupported_mode" | "unknown_control" | "control_out_of_range" | "control_rejected" => 422,
        "camera_permission" => 403,
        _ => 502,
    };
    err(status, e.code, &e.message)
}

fn respond<T: serde::Serialize>(result: Result<T, CaptureError>) -> Response {
    match result {
        Ok(v) => Json(v).into_response(),
        Err(e) => problem(e),
    }
}

async fn list(State(state): State<AppState>) -> Response {
    respond(blocking(&state, |c| Ok(json!({ "cameras": c.list() }))).await)
}

async fn show(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    respond(blocking(&state, move |c| c.get(&id)).await)
}

async fn update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    ApiJson(patch): ApiJson<CameraPatch>,
) -> Response {
    respond(blocking(&state, move |c| c.update(&id, patch)).await)
}

async fn start(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    respond(blocking(&state, move |c| c.start(&id)).await)
}

async fn stop(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    respond(blocking(&state, move |c| c.stop(&id)).await)
}

async fn pose_status(State(state): State<AppState>) -> Response {
    respond(blocking_pose(&state, |p| Ok(p.status())).await)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PosePatch {
    enabled: bool,
}

async fn pose_update(
    State(state): State<AppState>,
    ApiJson(patch): ApiJson<PosePatch>,
) -> Response {
    respond(blocking_pose(&state, move |p| p.set_enabled(patch.enabled)).await)
}

async fn lock_address(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let check_id = id.clone();
    if let Err(e) = blocking(&state, move |c| c.get(&check_id).map(|_| ())).await {
        return problem(e);
    }
    let out_id = id.clone();
    respond(
        blocking_pose(&state, move |p| {
            let address = p.lock_address(&id)?;
            Ok(json!({ "id": out_id, "address": address }))
        })
        .await,
    )
}

async fn clear_address(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let check_id = id.clone();
    if let Err(e) = blocking(&state, move |c| c.get(&check_id).map(|_| ())).await {
        return problem(e);
    }
    let out_id = id.clone();
    respond(
        blocking_pose(&state, move |p| {
            p.clear_address(&id);
            Ok(json!({ "id": out_id, "address": serde_json::Value::Null }))
        })
        .await,
    )
}

async fn snapshot(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let jpeg = blocking(&state, move |c| {
        let frame = c.frames(&id)?.borrow().clone();
        frame
            .ok_or_else(|| CaptureError::new("camera_not_streaming", "the camera just stopped"))?
            .jpeg()
    });
    match jpeg.await {
        Ok(jpeg) => (
            [(CONTENT_TYPE, "image/jpeg"), (CACHE_CONTROL, "no-store")],
            jpeg.to_vec(),
        )
            .into_response(),
        Err(e) => problem(e),
    }
}

async fn stream(
    State(state): State<AppState>,
    Path(id): Path<String>,
    upgrade: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let upgrade = match upgrade {
        Ok(u) => u,
        Err(_) => {
            return err(
                426,
                "websocket_required",
                "this is a live WebSocket. For a single image use the snapshot endpoint",
            )
        }
    };
    let lookup_id = id.clone();
    let pose = state.0.pose.clone();
    match blocking(&state, move |c| c.frames(&lookup_id)).await {
        Ok(frames) => upgrade.on_upgrade(move |socket| send_frames(socket, frames, pose, id)),
        Err(e) => problem(e),
    }
}

/// Each message is a 4-byte little-endian length, that many bytes of JSON
/// about the frame (including `pose` when live pose is enabled), then the JPEG.
/// The viewer replies with any text message once it has shown a frame.
async fn send_frames(
    mut socket: WebSocket,
    mut frames: watch::Receiver<Option<Arc<Frame>>>,
    pose: Arc<PoseService>,
    camera_id: String,
) {
    let mut in_flight = 0;
    frames.mark_changed();
    loop {
        tokio::select! {
            changed = frames.changed(), if in_flight < MAX_IN_FLIGHT => {
                let frame = frames.borrow_and_update().clone();
                let (Ok(()), Some(frame)) = (changed, frame) else { break };
                let overlay = pose.latest(&camera_id);
                let Ok(Ok(message)) = tokio::task::spawn_blocking(move || encode(&frame, overlay.as_deref())).await else { break };
                if socket.send(Message::Binary(message.into())).await.is_err() {
                    return;
                }
                in_flight += 1;
            }
            reply = tokio::time::timeout(VIEWER_TIMEOUT, socket.recv()) => match reply {
                Ok(Some(Ok(Message::Text(_)))) => in_flight = in_flight.saturating_sub(1),
                Ok(Some(Ok(Message::Close(_)) | Err(_)) | None) => return,
                Ok(Some(Ok(_))) => {}
                Err(_) => break,
            },
        }
    }
    let _ = socket.send(Message::Close(None)).await;
}

fn encode(frame: &Frame, overlay: Option<&PoseOverlay>) -> Result<Vec<u8>, CaptureError> {
    let jpeg = frame.jpeg()?;
    let mut info = json!({
        "sequence": frame.sequence,
        "captured_ns": frame.captured_ns,
        "width": frame.width,
        "height": frame.height,
        "age_ms": frame.age_ms(),
    });
    if let Some(overlay) = overlay {
        info["pose"] = serde_json::to_value(overlay).unwrap_or(serde_json::Value::Null);
    }
    let header = info.to_string();
    let mut out = Vec::with_capacity(4 + header.len() + jpeg.len());
    out.extend_from_slice(&(header.len() as u32).to_le_bytes());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(&jpeg);
    Ok(out)
}
