//! Keeps web pages out of the API.
//!
//! The daemon listens on localhost with no login, which is fine for programs
//! on this machine but not for browsers: any site you visit can send requests
//! to localhost too. Browsers label those requests, so we refuse the ones that
//! did not come from trakr's own pages. curl, the CLI and agents send no such
//! labels and are unaffected.

use std::net::IpAddr;

use axum::extract::Request;
use axum::http::{header, HeaderMap};
use axum::middleware::Next;
use axum::response::Response;

use crate::api::err;

/// Where the desktop app's own page is served from, per platform.
const APP_ORIGINS: [&str; 3] = [
    "tauri://localhost",
    "http://tauri.localhost",
    "https://tauri.localhost",
];

pub async fn own_pages_only(req: Request, next: Next) -> Response {
    let refusal = refuse(req.headers(), req.uri().path());
    match refusal {
        Some((error, help)) => err(403, error, help),
        None => next.run(req).await,
    }
}

fn refuse(headers: &HeaderMap, path: &str) -> Option<(&'static str, &'static str)> {
    let get = |name: &str| header(headers, name);
    let host = get("host");
    if host.is_some_and(|h| !is_local_name(h)) {
        return Some((
            "unknown_host",
            "use an IP address or localhost to reach trakr, not a domain name",
        ));
    }
    let allowed = match (get("origin"), get("sec-fetch-site")) {
        (Some(origin), _) => origin_allowed(origin, host),
        // Following a link to the viewer is fine; loading data is not.
        (None, Some("cross-site" | "same-site")) => {
            get("sec-fetch-mode") == Some("navigate") && path == "/"
        }
        _ => true,
    };
    (!allowed).then_some((
        "origin_not_allowed",
        "only trakr's own pages may call this API from a browser",
    ))
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    // Unreadable is treated as present and wrong, not as absent.
    headers.get(name).map(|v| v.to_str().unwrap_or("invalid"))
}

/// For the CORS layer, which needs the same answer.
pub fn cors_origin_allowed(origin: &header::HeaderValue, headers: &HeaderMap) -> bool {
    origin
        .to_str()
        .is_ok_and(|o| origin_allowed(o, header(headers, "host")))
}

fn origin_allowed(origin: &str, host: Option<&str>) -> bool {
    APP_ORIGINS.contains(&origin) || host.is_some_and(|h| origin.strip_prefix("http://") == Some(h))
}

/// A hostile site can point its own domain at 127.0.0.1 and look same-origin.
/// It cannot do that with an IP address or a name that only exists locally.
fn is_local_name(host: &str) -> bool {
    if let Some(v6) = host.strip_prefix('[') {
        return v6.contains(']');
    }
    let name = host.rsplit_once(':').map_or(host, |(name, _port)| name);
    name.parse::<IpAddr>().is_ok()
        || !name.contains('.')
        || name.ends_with(".local")
        || name.ends_with(".localhost")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_names() {
        for ok in [
            "127.0.0.1:7011",
            "[::1]:7011",
            "localhost",
            "garage-pc:7011",
            "pc.local",
        ] {
            assert!(is_local_name(ok), "{ok}");
        }
        for bad in [
            "evil.example:7011",
            "127.0.0.1.evil.example",
            "invalid.host",
        ] {
            assert!(!is_local_name(bad), "{bad}");
        }
    }

    #[test]
    fn origins() {
        let host = Some("127.0.0.1:7011");
        assert!(origin_allowed("tauri://localhost", host));
        assert!(origin_allowed("http://127.0.0.1:7011", host));
        for bad in [
            "null",
            "https://evil.example",
            "http://127.0.0.1:3000",
            "http://",
        ] {
            assert!(!origin_allowed(bad, host), "{bad}");
        }
    }
}
