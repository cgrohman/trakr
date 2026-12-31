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
use trakr_capture::{now_ns, CaptureError, Frame};
use trakr_swing::Handedness;

use crate::api::{err, ApiJson};
use crate::cameras::{CameraPatch, Cameras};
use crate::pose::{PoseOverlay, PoseService};
use crate::state::AppState;

/// Frames sent but not yet acknowledged. Two keeps the pipe busy without
/// letting old frames queue up in socket buffers.
const MAX_IN_FLIGHT: u32 = 2;
/// With pose on, how long to wait for a picture with its pose before showing
/// plain video instead, so a stuck model never freezes the view.
const POSE_WAIT: Duration = Duration::from_millis(100);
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
    enabled: Option<bool>,
    handedness: Option<Handedness>,
}

async fn pose_update(
    State(state): State<AppState>,
    ApiJson(patch): ApiJson<PosePatch>,
) -> Response {
    respond(
        blocking_pose(&state, move |p| {
            if let Some(hand) = patch.handedness {
                p.set_handedness(hand);
            }
            match patch.enabled {
                Some(on) => p.set_enabled(on),
                None => Ok(p.status()),
            }
        })
        .await,
    )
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
        Ok(frames) => {
            upgrade.on_upgrade(move |socket| send_frames(socket, Views::new(frames, pose, id)))
        }
        Err(e) => problem(e),
    }
}

/// What to show next. With pose on, that is the newest picture the model has
/// finished, together with its own pose: drawing a pose over a newer picture
/// makes the skeleton trail the golfer. The cost is the inference time in delay.
struct Views {
    frames: watch::Receiver<Option<Arc<Frame>>>,
    pose: Arc<PoseService>,
    pose_updates: watch::Receiver<()>,
    camera_id: String,
    /// Results from before this viewer connected may be from an earlier run.
    opened_ns: u64,
    shown_ns: u64,
}

impl Views {
    fn new(
        mut frames: watch::Receiver<Option<Arc<Frame>>>,
        pose: Arc<PoseService>,
        camera_id: String,
    ) -> Self {
        frames.mark_changed();
        Self {
            frames,
            pose_updates: pose.updates(),
            pose,
            camera_id,
            opened_ns: now_ns(),
            shown_ns: 0,
        }
    }

    /// `None` once the camera is off. Cancel safe.
    async fn next(&mut self) -> Option<(Arc<Frame>, Option<Arc<PoseOverlay>>)> {
        if self.pose.is_enabled() {
            if let Ok(overlay) = tokio::time::timeout(POSE_WAIT, self.next_pose()).await {
                self.shown_ns = overlay.captured_ns;
                return Some((overlay.frame.clone(), Some(overlay)));
            }
        }
        loop {
            self.frames.changed().await.ok()?;
            let frame = self.frames.borrow_and_update().clone()?;
            // Never step back to a picture already shown with its pose.
            if frame.captured_ns > self.shown_ns {
                self.shown_ns = frame.captured_ns;
                return Some((frame, None));
            }
        }
    }

    async fn next_pose(&mut self) -> Arc<PoseOverlay> {
        loop {
            if let Some(overlay) = self.pose.latest(&self.camera_id) {
                if overlay.captured_ns > self.shown_ns.max(self.opened_ns) {
                    return overlay;
                }
            }
            if self.pose_updates.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}

/// Each message is a 4-byte little-endian length, that many bytes of JSON
/// about the frame (including `pose` when live pose is enabled), then the JPEG.
/// The viewer replies with any text message once it has shown a frame.
async fn send_frames(mut socket: WebSocket, mut views: Views) {
    let mut in_flight = 0;
    loop {
        tokio::select! {
            view = views.next(), if in_flight < MAX_IN_FLIGHT => {
                let Some((frame, overlay)) = view else { break };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_picture_is_shown_with_its_own_pose() {
        let state = AppState::for_tests(1);
        let id = "simulated-1".to_string();
        let start_id = id.clone();
        blocking(&state, move |c| c.start(&start_id)).await.unwrap();
        blocking_pose(&state, |p| p.set_enabled(true))
            .await
            .unwrap();
        let frames = state.0.cameras.frames(&id).unwrap();
        let mut views = Views::new(frames, state.0.pose.clone(), id);

        let mut shown = None;
        let mut with_pose = 0;
        for _ in 0..30 {
            let (frame, overlay) = views.next().await.unwrap();
            assert!(shown < Some(frame.sequence), "pictures only move forward");
            shown = Some(frame.sequence);
            if let Some(overlay) = overlay {
                assert_eq!(overlay.sequence, frame.sequence);
                with_pose += 1;
            }
        }
        assert!(with_pose > 20, "only {with_pose} of 30 had a pose");

        blocking_pose(&state, |p| p.set_enabled(false))
            .await
            .unwrap();
        let (frame, overlay) = views.next().await.unwrap();
        assert!(overlay.is_none() && shown < Some(frame.sequence));

        blocking(&state, |c| c.stop("simulated-1")).await.unwrap();
        while views.next().await.is_some() {}
    }
}
