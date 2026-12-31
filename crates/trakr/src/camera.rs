//! `trakr camera ...`: a thin client over `/v1/cameras`.

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Subcommand;
use reqwest::{Client, Method, Response};
use serde_json::{json, Map, Value};

use crate::toon;

#[derive(Subcommand)]
pub enum CameraCmd {
    /// List cameras with their role and state.
    List,
    /// Show one camera, including its video modes and controls.
    Show { id: String },
    /// Turn a camera on. Returns once video is flowing.
    Start { id: String },
    /// Turn a camera off.
    Stop { id: String },
    /// Change a camera's role, video mode or controls. Saved between runs.
    Set {
        id: String,
        #[arg(long, value_parser = ["face-on", "down-the-line", "none"])]
        role: Option<String>,
        /// As WIDTHxHEIGHT@FPS, e.g. 1280x720@30.
        #[arg(long, value_parser = parse_mode)]
        mode: Option<Value>,
        /// As NAME=NUMBER. Repeatable. See `trakr camera show <id>`.
        #[arg(long = "control", value_parser = parse_control)]
        controls: Vec<(String, i64)>,
    },
    /// Save the current picture as a JPEG. The camera must be on.
    Snapshot {
        id: String,
        #[arg(long)]
        out: PathBuf,
    },
    /// Show or toggle live pose estimation (`status`, `on`, or `off`).
    Pose {
        #[arg(default_value = "status", value_parser = ["status", "on", "off"])]
        state: String,
        /// Which hand the golfer plays. A launch monitor sets this by itself.
        #[arg(long, value_parser = ["right", "left"])]
        hand: Option<String>,
    },
    /// Lock (or clear) the current detected pose as the address reference.
    Address {
        id: String,
        /// Clear the locked address reference instead of locking.
        #[arg(long)]
        clear: bool,
    },
}

fn parse_mode(s: &str) -> Result<Value, String> {
    let parts: Option<Vec<u32>> = s.split(['x', '@']).map(|p| p.parse().ok()).collect();
    match parts.as_deref() {
        Some([width, height, fps]) => Ok(json!({"width": width, "height": height, "fps": fps})),
        _ => Err("expected WIDTHxHEIGHT@FPS, e.g. 1280x720@30".into()),
    }
}

fn parse_control(s: &str) -> Result<(String, i64), String> {
    s.split_once('=')
        .and_then(|(name, value)| Some((name.to_string(), value.parse().ok()?)))
        .ok_or_else(|| "expected NAME=NUMBER, e.g. gain=64".into())
}

pub async fn run(client: &Client, daemon: &str, cmd: CameraCmd, json: bool) -> Result<i32> {
    if let CameraCmd::Pose { state, hand } = &cmd {
        let mut url = reqwest::Url::parse(daemon)?;
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid daemon URL"))?
            .extend(["v1", "pose"]);
        let mut patch = Map::new();
        if state != "status" {
            patch.insert("enabled".into(), json!(state == "on"));
        }
        if let Some(hand) = hand {
            patch.insert("handedness".into(), json!(hand));
        }
        let req = if patch.is_empty() {
            client.get(url)
        } else {
            client.patch(url).json(&patch)
        };
        let resp = req
            .send()
            .await
            .context("could not reach the trakr daemon")?;
        if !resp.status().is_success() {
            return failed(resp, json).await;
        }
        let reply: Value = resp.json().await?;
        if json {
            println!("{reply}");
        } else {
            println!(
                "pose: enabled={} hand={} available={} backend={} model={}",
                reply["enabled"],
                text(&reply["handedness"]),
                reply["available"],
                text(&reply["backend"]),
                text(&reply["model"]),
            );
        }
        return Ok(0);
    }
    let (method, id, action, body) = match &cmd {
        CameraCmd::List => (Method::GET, None, None, None),
        CameraCmd::Show { id } => (Method::GET, Some(id), None, None),
        CameraCmd::Start { id } => (Method::POST, Some(id), Some("start"), None),
        CameraCmd::Stop { id } => (Method::POST, Some(id), Some("stop"), None),
        CameraCmd::Snapshot { id, .. } => (Method::GET, Some(id), Some("snapshot"), None),
        CameraCmd::Address { id, clear } => (
            if *clear { Method::DELETE } else { Method::POST },
            Some(id),
            Some("address"),
            None,
        ),
        CameraCmd::Pose { .. } => unreachable!(),
        CameraCmd::Set {
            id,
            role,
            mode,
            controls,
        } => {
            let mut patch = Map::new();
            if let Some(r) = role {
                let role = (r != "none").then(|| r.replace('-', "_"));
                patch.insert("role".into(), json!(role));
            }
            if let Some(m) = mode {
                patch.insert("mode".into(), m.clone());
            }
            if !controls.is_empty() {
                let controls: Map<String, Value> = controls
                    .iter()
                    .map(|(k, v)| (k.clone(), json!(v)))
                    .collect();
                patch.insert("controls".into(), Value::Object(controls));
            }
            (Method::PATCH, Some(id), None, Some(Value::Object(patch)))
        }
    };
    let mut url = reqwest::Url::parse(daemon)?;
    url.path_segments_mut()
        .map_err(|_| anyhow::anyhow!("invalid daemon URL"))?
        .extend(["v1", "cameras"])
        .extend(id)
        .extend(action);
    let mut req = client.request(method, url);
    if let Some(b) = &body {
        req = req.json(b);
    }
    let resp = req
        .send()
        .await
        .context("could not reach the trakr daemon")?;
    if !resp.status().is_success() {
        return failed(resp, json).await;
    }
    if let CameraCmd::Snapshot { out, .. } = &cmd {
        let jpeg = resp.bytes().await?;
        std::fs::write(out, &jpeg).with_context(|| format!("could not write {}", out.display()))?;
        if json {
            println!("{}", json!({"saved": out, "bytes": jpeg.len()}));
        } else {
            println!("snapshot: saved to {}", out.display());
        }
        return Ok(0);
    }
    let reply: Value = resp.json().await?;
    if json {
        println!("{reply}");
    } else if let Some(cameras) = reply["cameras"].as_array() {
        print_list(cameras);
    } else if matches!(cmd, CameraCmd::Address { .. }) {
        if reply["address"].is_null() {
            println!("address: cleared for {}", text(&reply["id"]));
        } else {
            println!(
                "address: locked for {} (spine {:.1}°)",
                text(&reply["id"]),
                reply["address"]["spine_angle_deg"].as_f64().unwrap_or(0.0)
            );
        }
    } else {
        print_one(&reply, matches!(cmd, CameraCmd::Show { .. }));
    }
    Ok(0)
}

async fn failed(resp: Response, json: bool) -> Result<i32> {
    if !json {
        return crate::print_error_response(resp).await;
    }
    println!("{}", resp.json::<Value>().await.unwrap_or_default());
    Ok(1)
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("-").to_string()
}

fn mode(m: &Value) -> String {
    match m["width"].as_u64() {
        Some(w) => format!("{w}x{}@{}", m["height"], m["fps"]),
        None => "-".into(),
    }
}

fn print_list(cameras: &[Value]) {
    if cameras.is_empty() {
        println!("cameras: none found");
        return;
    }
    let rows: Vec<Vec<String>> = cameras
        .iter()
        .map(|c| {
            vec![
                text(&c["id"]),
                text(&c["role"]),
                text(&c["state"]),
                mode(&c["mode"]),
            ]
        })
        .collect();
    print!(
        "{}",
        toon::table("cameras", &["id", "role", "state", "mode"], &rows)
    );
    print!(
        "{}",
        toon::help(&["Run `trakr camera start <id>` to turn one on".into()])
    );
}

fn print_one(c: &Value, full: bool) {
    let mut pairs = vec![
        ("id", text(&c["id"])),
        ("name", text(&c["name"])),
        ("role", text(&c["role"])),
        ("state", text(&c["state"])),
        ("mode", mode(&c["mode"])),
    ];
    if let Some(fps) = c["stats"]["fps"].as_f64() {
        pairs.push(("fps", format!("{fps:.1}")));
        pairs.push(("missed", c["stats"]["missed"].to_string()));
    }
    if c["problem"].is_object() {
        pairs.push(("problem", text(&c["problem"]["help"])));
    }
    print!("{}", toon::record("camera", &pairs));
    if !full {
        return;
    }
    let modes: Vec<Vec<String>> = c["modes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| vec![mode(m)])
        .collect();
    print!("{}", toon::table("modes", &["mode"], &modes));
    let controls: Vec<Vec<String>> = c["controls"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let options: Vec<String> = c["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|o| format!("{}={}", o["value"], text(&o["label"])))
                .collect();
            vec![
                text(&c["name"]),
                c["value"].to_string(),
                c["min"].to_string(),
                c["max"].to_string(),
                c["active"].to_string(),
                options.join(" / "),
            ]
        })
        .collect();
    let fields = ["name", "value", "min", "max", "active", "options"];
    print!("{}", toon::table("controls", &fields, &controls));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modes_and_controls() {
        assert_eq!(parse_mode("1280x720@30").unwrap()["fps"], 30);
        assert!(parse_mode("1280x720").is_err());
        assert_eq!(parse_control("gain=64").unwrap(), ("gain".into(), 64));
        assert!(parse_control("gain").is_err());
    }
}
