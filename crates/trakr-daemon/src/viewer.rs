//! Serves the desktop app's page at `/`, so the same UI opens in any browser
//! on this machine: `trakr serve`, then http://127.0.0.1:7011/.

use axum::http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;

macro_rules! ui {
    ($file:literal) => {
        include_str!(concat!("../../../apps/trakr-ui/src/", $file))
    };
}

const FILES: [(&str, &str, &str); 6] = [
    ("/", "text/html; charset=utf-8", ui!("index.html")),
    ("/styles.css", "text/css; charset=utf-8", ui!("styles.css")),
    ("/api.js", "text/javascript; charset=utf-8", ui!("api.js")),
    ("/main.js", "text/javascript; charset=utf-8", ui!("main.js")),
    (
        "/cameras.js",
        "text/javascript; charset=utf-8",
        ui!("cameras.js"),
    ),
    (
        "/overlay.js",
        "text/javascript; charset=utf-8",
        ui!("overlay.js"),
    ),
];

pub fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    FILES
        .into_iter()
        .fold(Router::new(), |router, (path, kind, body)| {
            router.route(
                path,
                get(move || async move {
                    (
                        [
                            (CONTENT_TYPE, kind),
                            (CACHE_CONTROL, "no-cache"),
                            (CONTENT_SECURITY_POLICY, "frame-ancestors 'none'"),
                        ],
                        body,
                    )
                        .into_response()
                }),
            )
        })
}
