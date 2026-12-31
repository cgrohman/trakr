//! The HTTP contract, exercised through the real router.

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

use crate::{api::router, state::AppState};

fn app() -> Router {
    router(AppState::for_tests(2))
}

async fn call(app: &Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    send(app, method, path, &[], body.map(|b| b.to_string())).await
}

async fn send(
    app: &Router,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<String>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(path);
    if body.is_some() {
        req = req.header("content-type", "application/json");
    }
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let req = req.body(Body::from(body.unwrap_or_default())).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn openapi_matches_the_routes() {
    let spec: Value = serde_json::from_str(include_str!("openapi.json")).unwrap();
    let paths = spec["paths"].as_object().unwrap();
    // TRACE is never handled, so the reply says which methods are.
    for (path, methods) in paths {
        let concrete = path
            .replace("{id}", "x")
            .replace("{name}", "x")
            .replace("{club}", "x");
        let req = Request::builder().method("TRACE").uri(&concrete);
        let res = app()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), 405, "{path} is documented but does not exist");
        let mut served: Vec<String> = res.headers()["allow"]
            .to_str()
            .unwrap()
            .split(',')
            .filter(|m| *m != "HEAD")
            .map(str::to_lowercase)
            .collect();
        let mut documented: Vec<String> = methods.as_object().unwrap().keys().cloned().collect();
        documented.retain(|m| m != "parameters");
        served.sort();
        documented.sort();
        assert_eq!(served, documented, "{path}");
    }
    for source in [include_str!("api.rs"), include_str!("camera_api.rs")] {
        for path in source.split('"').filter(|s| s.starts_with("/v1/")) {
            assert!(
                paths.contains_key(path),
                "{path} is served but not documented"
            );
        }
    }
}

#[tokio::test]
async fn every_error_uses_the_documented_format() {
    let app = app();
    let bad = Some("{not json".to_string());
    for (method, path, body, status, code) in [
        ("GET", "/v1/nope", None, 404, "no_such_route"),
        ("PUT", "/v1/health", None, 405, "method_not_allowed"),
        ("POST", "/v1/session", bad.clone(), 400, "invalid_request"),
        (
            "PATCH",
            "/v1/cameras/simulated-1",
            bad,
            400,
            "invalid_request",
        ),
        (
            "PATCH",
            "/v1/cameras/simulated-1",
            Some(json!({"rolle": "face_on"}).to_string()),
            422,
            "invalid_request",
        ),
        ("GET", "/v1/cameras/nope", None, 404, "no_such_camera"),
        (
            "GET",
            "/v1/cameras/simulated-1/snapshot",
            None,
            409,
            "camera_not_streaming",
        ),
        (
            "GET",
            "/v1/cameras/simulated-1/stream",
            None,
            426,
            "websocket_required",
        ),
    ] {
        let (got, reply) = send(&app, method, path, &[], body).await;
        assert_eq!(got.as_u16(), status, "{method} {path}: {reply}");
        assert_eq!(reply["error"], code, "{method} {path}");
        assert!(reply["help"].as_str().is_some_and(|h| !h.is_empty()));
    }
}

#[tokio::test]
async fn start_look_stop() {
    let app = app();
    let (status, cam) = call(&app, "POST", "/v1/cameras/simulated-1/start", None).await;
    assert_eq!((status.as_u16(), &cam["state"]), (200, &json!("streaming")));

    let req = Request::get("/v1/cameras/simulated-1/snapshot");
    let res = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.headers()["content-type"], "image/jpeg");
    let jpeg = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    assert!(jpeg.starts_with(&[0xff, 0xd8]));

    let (_, cam) = call(&app, "POST", "/v1/cameras/simulated-1/stop", None).await;
    assert_eq!(cam["state"], "stopped");
}

#[tokio::test]
async fn other_websites_are_refused_and_everyone_else_is_not() {
    let app = app();
    let local = ("host", "127.0.0.1:7011");
    let cases: [(&[(&str, &str)], u16); 8] = [
        (&[local], 200),
        (&[local, ("origin", "http://127.0.0.1:7011")], 200),
        (
            &[
                local,
                ("origin", "tauri://localhost"),
                ("sec-fetch-site", "cross-site"),
            ],
            200,
        ),
        (&[local, ("sec-fetch-site", "same-origin")], 200),
        (&[local, ("origin", "https://evil.example")], 403),
        (&[local, ("origin", "null")], 403),
        (
            &[
                local,
                ("sec-fetch-site", "cross-site"),
                ("sec-fetch-mode", "no-cors"),
            ],
            403,
        ),
        (
            &[
                ("host", "evil.example:7011"),
                ("origin", "http://evil.example:7011"),
            ],
            403,
        ),
    ];
    for (headers, status) in cases {
        let (got, _) = send(&app, "GET", "/v1/cameras", headers, None).await;
        assert_eq!(got.as_u16(), status, "{headers:?}");
        // A bodyless POST needs no CORS preflight, so it must be refused too.
        if status == 403 {
            let path = "/v1/cameras/simulated-1/start";
            let (got, _) = send(&app, "POST", path, headers, None).await;
            assert_eq!(got, 403, "{headers:?}");
        }
    }
    let (_, cams) = call(&app, "GET", "/v1/cameras", None).await;
    assert_eq!(cams["cameras"][0]["state"], "stopped");
}

#[tokio::test]
async fn the_viewer_page_is_served() {
    for path in ["/", "/styles.css", "/api.js", "/main.js", "/cameras.js"] {
        let req = Request::get(path).body(Body::empty()).unwrap();
        assert_eq!(app().oneshot(req).await.unwrap().status(), 200, "{path}");
    }
}

#[tokio::test]
async fn pose_enable_and_lock_address() {
    let app = app();
    let (status, body) = call(&app, "GET", "/v1/pose", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["enabled"], false);
    assert_eq!(body["available"], true);

    let (status, _) = call(&app, "POST", "/v1/cameras/simulated-1/start", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(&app, "PATCH", "/v1/pose", Some(json!({"enabled": true}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["enabled"], true);

    // Wait briefly for the dedicated pose worker to process a simulated frame.
    let mut locked = false;
    for _ in 0..40 {
        let (st, b) = call(&app, "POST", "/v1/cameras/simulated-1/address", None).await;
        if st == StatusCode::OK && b["address"].is_object() {
            locked = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(
        locked,
        "address lock should succeed once simulated pose runs"
    );

    let (status, body) = call(&app, "DELETE", "/v1/cameras/simulated-1/address", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["address"].is_null());

    let (status, body) = call(&app, "PATCH", "/v1/pose", Some(json!({"enabled": false}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["enabled"], false);
}

#[tokio::test]
async fn pose_uses_the_golfers_hand() {
    let app = app();
    let (_, body) = call(&app, "GET", "/v1/pose", None).await;
    assert_eq!(body["handedness"], "right");

    // Without a launch monitor.
    let left = Some(json!({"handedness": "left"}));
    let (status, body) = call(&app, "PATCH", "/v1/pose", left).await;
    assert_eq!(
        (status.as_u16(), &body["handedness"]),
        (200, &json!("left"))
    );
    assert_eq!(
        body["enabled"], false,
        "changing hand must not turn pose on"
    );

    // From the launch monitor: on connect, then when changed.
    let connect = Some(json!({"kind": "simulated", "right_handed": true}));
    call(&app, "POST", "/v1/session", connect).await;
    wait_for_hand(&app, "right").await;
    call(
        &app,
        "POST",
        "/v1/session/hand",
        Some(json!({"hand": "left"})),
    )
    .await;
    wait_for_hand(&app, "left").await;

    // A routine status with an unchanged hand leaves pose's own setting alone.
    let right = Some(json!({"handedness": "right"}));
    call(&app, "PATCH", "/v1/pose", right).await;
    call(&app, "POST", "/v1/session/arm", None).await;
    for _ in 0..100 {
        let (_, session) = call(&app, "GET", "/v1/session", None).await;
        if session["status"]["armed"] == true {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        call(&app, "GET", "/v1/pose", None).await.1["handedness"],
        "right"
    );
}

async fn wait_for_hand(app: &Router, hand: &str) {
    for _ in 0..100 {
        if call(app, "GET", "/v1/pose", None).await.1["handedness"] == hand {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("pose never switched to {hand}");
}
