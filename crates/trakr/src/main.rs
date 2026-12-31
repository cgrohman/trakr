//! trakr: launch monitor bridge for golf simulators.
//!
//! This CLI is a thin, AXI-conventioned client over the `trakr` daemon's HTTP
//! API (see `trakr-daemon` and `docs/api.md`). Everything it does, an agent
//! can do directly against that API — the CLI exists for humans and scripts
//! that would rather not speak HTTP.
mod camera;
mod toon;

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde_json::Value;
use tracing_subscriber::EnvFilter;

const DEFAULT_DAEMON: &str = "http://127.0.0.1:7011";

#[derive(Parser)]
#[command(
    name = "trakr",
    version,
    about = "Launch monitor bridge for golf simulators",
    disable_help_subcommand = true
)]
struct Cli {
    /// Daemon base URL.
    #[arg(long, global = true, env = "TRAKR_DAEMON", default_value = DEFAULT_DAEMON)]
    daemon: String,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the daemon in the foreground: owns the launch monitor session and
    /// serves the HTTP + SSE API that this CLI, an agent, or the Tauri UI drive.
    #[command(
        after_help = "Examples:\n  trakr serve                                    # sim on this machine, default port 921\n  trakr serve --sim-host 192.168.1.50 --sim-port 921\n  trakr serve --force-chip-distance-yd 20        # auto-switch to chipping within 20 yards of the pin\n  trakr serve --no-chip-on-lob-wedge              # only distance triggers chipping, never club selection\n  RUST_LOG=debug trakr serve                     # verbose wire-level logs on stderr"
    )]
    Serve {
        /// Address the HTTP + SSE API listens on.
        #[arg(long, default_value = "127.0.0.1:7011")]
        bind: SocketAddr,
        /// Simulator to forward shots to (Muni Golf Sim / GSPro Open Connect).
        #[arg(long, default_value = "127.0.0.1")]
        sim_host: String,
        /// Simulator's Open Connect port.
        #[arg(long, default_value_t = 921)]
        sim_port: u16,
        /// Auto-switch to Chipping mode when the sim reports the ball within
        /// this many yards of the target, overriding club selection entirely.
        /// Matches the vendor connector's ForceChipDistanceToTarget. Off by
        /// default -- see docs/skytrak-protocol/chipping-mode.md.
        #[arg(long)]
        force_chip_distance_yd: Option<f32>,
        /// Disable auto-switching to Chipping mode when the sim reports a
        /// lob wedge ("LW") selected. On by default.
        #[arg(long)]
        no_chip_on_lob_wedge: bool,
    },
    /// Discover launch monitors on the network.
    #[command(
        after_help = "Automatically scans every active local network (WiFi or wired) -- no need to know your subnet.\n\nExamples:\n  trakr devices\n  trakr devices --broadcast 192.168.7.255        # also scan a network this host isn't on\n  trakr devices --window-ms 6000                 # wait longer on a slow network"
    )]
    Devices {
        /// How long to wait for replies.
        #[arg(long, default_value_t = 3000)]
        window_ms: u64,
        /// Extra directed broadcast address to scan, beyond the ones
        /// auto-detected from this host's own network interfaces. Repeatable.
        #[arg(long = "broadcast")]
        broadcast: Vec<String>,
    },
    /// Connect to a launch monitor. With no flags, discovers and connects to
    /// the first one found.
    #[command(
        after_help = "Examples:\n  trakr connect                                        # discover and connect to the first box found\n  trakr connect --name SKYTRAK_C47F51902EE3 --address 192.168.4.61\n  trakr connect --hand left\n  trakr connect --simulate                            # fake device, no hardware -- see `trakr shot`"
    )]
    Connect {
        /// Box name from `trakr devices`. Requires --address.
        #[arg(long, requires = "address", conflicts_with = "simulate")]
        name: Option<String>,
        /// Box IPv4 address from `trakr devices`. Requires --name.
        #[arg(long, requires = "name", conflicts_with = "simulate")]
        address: Option<String>,
        /// Connect a fake device instead of real hardware, so `trakr shot`
        /// can drive test shots through a normal session (arm, events, the
        /// Tauri UI). See also `trakr test-shot`, which skips the daemon
        /// entirely for a quicker one-off link check.
        #[arg(long)]
        simulate: bool,
        /// Player handedness to configure on connect.
        #[arg(long, value_parser = ["right", "left"])]
        hand: Option<String>,
        /// Arm hardware Normal mode for Chipping instead of the default
        /// Putting mode. See docs/skytrak-protocol/chipping-mode.md.
        #[arg(long)]
        chip_via_normal: bool,
    },
    /// Show the current session's device and status.
    Status,
    /// Arm the connected launch monitor (activates lasers/cameras).
    Arm,
    /// Disarm the connected launch monitor.
    Disarm,
    /// Set shot mode. "chipping" isn't a real hardware mode on any known
    /// launch monitor -- it maps to whichever native mode reads a chip shot
    /// best (see docs/skytrak-protocol/chipping-mode.md).
    Mode {
        #[arg(value_parser = ["normal", "putting", "chipping"])]
        mode: String,
    },
    /// Set player handedness.
    Hand {
        #[arg(value_parser = ["right", "left"])]
        hand: String,
    },
    /// Disconnect the current session.
    Disconnect,
    /// View or change chipping settings. Persisted -- they survive a daemon
    /// restart. With no flags, shows the current settings.
    #[command(
        after_help = "Examples:\n  trakr settings                                        # show current settings\n  trakr settings --force-chip-distance-yd 20            # auto-chip within 20 yards\n  trakr settings --clear-force-chip-distance            # disable the distance override\n  trakr settings --chip-via-normal                      # chipping arms hardware Normal instead of Putting"
    )]
    Settings {
        /// Auto-switch to Chipping when the sim reports a lob wedge.
        #[arg(long, value_parser = ["true", "false"])]
        chip_on_lob_wedge: Option<String>,
        /// Auto-switch to Chipping within this many yards of the target,
        /// overriding club selection entirely.
        #[arg(long, conflicts_with = "clear_force_chip_distance")]
        force_chip_distance_yd: Option<f32>,
        /// Disable the distance-based override.
        #[arg(long)]
        clear_force_chip_distance: bool,
        /// Chipping arms hardware Putting mode (the default).
        #[arg(long, conflicts_with = "chip_via_normal")]
        chip_via_putting: bool,
        /// Chipping arms hardware Normal mode instead.
        #[arg(long)]
        chip_via_normal: bool,
    },
    /// Stream session events (status, shots, errors) as they happen.
    #[command(
        after_help = "Examples:\n  trakr events                                    # human-readable TOON lines\n  trakr events --json | jq .                      # pipe raw JSON to another tool"
    )]
    Events {
        /// Print raw JSON instead of TOON.
        #[arg(long)]
        json: bool,
    },
    /// Send one synthetic shot straight to a simulator, bypassing the daemon.
    /// Useful for proving a simulator link works before hardware is involved.
    #[command(allow_negative_numbers = true)]
    TestShot {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 921)]
        port: u16,
        #[arg(long, default_value_t = 150.0)]
        speed: f32,
        #[arg(long, default_value_t = 12.5)]
        vla: f32,
        #[arg(long, default_value_t = 1.0)]
        hla: f32,
        #[arg(long, default_value_t = 2800.0)]
        spin: f32,
        #[arg(long, default_value_t = -3.0)]
        axis: f32,
    },
    /// Fire a synthetic shot through the current session. Only works after
    /// `trakr connect --simulate` -- real hardware reports its own shots.
    /// Unlike `test-shot`, this goes through the daemon: the shot shows up
    /// in `trakr events`, the Tauri UI, and is forwarded to the sim exactly
    /// like a real one, so it's the way to drive several shots through a
    /// round and watch trakr's own state (armed, mode, hand) react.
    #[command(
        allow_negative_numbers = true,
        after_help = "Examples:\n  trakr connect --simulate && trakr arm\n  trakr shot                                           # default: 150mph, 12.5vla, 1hla, 2800rpm, -3 axis\n  trakr shot --speed 165 --vla 14 --spin 3200\n  trakr shot --club 7i                                 # plausible 7-iron shot, reference carry\n  trakr shot --club 7i --carry-yd 145\n  trakr shot --club 7i --player Cori                   # carry from Cori's bag (`trakr player show Cori`)\n  trakr events                                         # watch it happen"
    )]
    Shot {
        /// Generate a plausible shot for this club (see `trakr clubs`)
        /// instead of raw numbers. Conflicts with --speed/--vla/--spin;
        /// --hla/--axis still apply as shot shape.
        #[arg(long, conflicts_with_all = ["speed", "vla", "spin"])]
        club: Option<String>,
        /// Target carry in yards for --club. Defaults to --player's bag
        /// entry for that club, or the club's typical carry if neither is
        /// given.
        #[arg(long, requires = "club")]
        carry_yd: Option<f32>,
        /// Look up --club's carry distance from this player's bag (see
        /// `trakr player show <name>`).
        #[arg(long, requires = "club")]
        player: Option<String>,
        #[arg(long)]
        speed: Option<f32>,
        #[arg(long)]
        vla: Option<f32>,
        #[arg(long, default_value_t = 1.0)]
        hla: f32,
        #[arg(long)]
        spin: Option<f32>,
        #[arg(long, default_value_t = -3.0)]
        axis: f32,
    },
    /// List known clubs and their typical carry/launch/spin, used by `trakr
    /// shot --club` and player bags.
    Clubs,
    /// Manage player profiles: a name, handedness, and a bag of clubs with
    /// the carry distance (yards) that player hits each one. Reference
    /// data -- `trakr shot --club <c> --player <name>` is the one place it
    /// drives behavior.
    Player {
        #[command(subcommand)]
        action: PlayerCmd,
    },
    /// See and control the cameras that watch your swing.
    #[command(
        after_help = "Examples:\n  trakr camera list\n  trakr camera start ps4\n  trakr camera snapshot ps4 --out ps4.jpg\n  trakr camera set ps4 --role down-the-line          # swaps with the camera that had it\n  trakr camera set hd-pro-webcam-c920 --control auto_exposure=1 --control exposure_time_absolute=20"
    )]
    Camera {
        /// Print the API's JSON instead of TOON.
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        action: camera::CameraCmd,
    },
}

#[derive(Subcommand)]
enum PlayerCmd {
    /// List all players.
    List,
    /// Create a new player with an empty bag.
    Add {
        name: String,
        #[arg(long, value_parser = ["right", "left"], default_value = "right")]
        hand: String,
    },
    /// Remove a player and their bag.
    Remove { name: String },
    /// Show one player's bag.
    Show { name: String },
    /// Set (or update) the carry distance for one club in a player's bag.
    #[command(name = "set-club")]
    SetClub {
        name: String,
        /// Club code, e.g. "DR", "7I", "PW" (see `trakr clubs`).
        club: String,
        carry_yd: f32,
    },
    /// Remove one club from a player's bag.
    #[command(name = "remove-club")]
    RemoveClub { name: String, club: String },
}

/// Ctrl-C, or being told to stop by the system.
async fn asked_to_quit() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main]
async fn main() -> Result<std::process::ExitCode> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;

    let exit_code = match cli.cmd {
        None => home(&client, &cli.daemon).await?,
        Some(Cmd::Serve {
            bind,
            sim_host,
            sim_port,
            force_chip_distance_yd,
            no_chip_on_lob_wedge,
        }) => {
            let sim = trakr_openconnect::Config {
                host: sim_host,
                port: sim_port,
                ..Default::default()
            };
            let initial_chip_settings = trakr_core::ChipSettings {
                chip_on_lob_wedge: !no_chip_on_lob_wedge,
                force_chip_distance_yd,
                ..Default::default()
            };
            trakr_daemon::serve(bind, sim, initial_chip_settings, asked_to_quit()).await?;
            0
        }
        Some(Cmd::Devices {
            window_ms,
            broadcast,
        }) => devices(&client, &cli.daemon, window_ms, broadcast).await?,
        Some(Cmd::Connect {
            name,
            address,
            simulate,
            hand,
            chip_via_normal,
        }) => {
            connect(
                &client,
                &cli.daemon,
                name,
                address,
                simulate,
                hand,
                chip_via_normal,
            )
            .await?
        }
        Some(Cmd::Status) => status(&client, &cli.daemon).await?,
        Some(Cmd::Arm) => simple_post(&client, &cli.daemon, "/v1/session/arm", None).await?,
        Some(Cmd::Disarm) => simple_post(&client, &cli.daemon, "/v1/session/disarm", None).await?,
        Some(Cmd::Mode { mode }) => {
            simple_post(
                &client,
                &cli.daemon,
                "/v1/session/mode",
                Some(serde_json::json!({ "mode": mode })),
            )
            .await?
        }
        Some(Cmd::Hand { hand }) => {
            simple_post(
                &client,
                &cli.daemon,
                "/v1/session/hand",
                Some(serde_json::json!({ "hand": hand })),
            )
            .await?
        }
        Some(Cmd::Disconnect) => disconnect(&client, &cli.daemon).await?,
        Some(Cmd::Settings {
            chip_on_lob_wedge,
            force_chip_distance_yd,
            clear_force_chip_distance,
            chip_via_putting,
            chip_via_normal,
        }) => {
            settings(
                &client,
                &cli.daemon,
                chip_on_lob_wedge,
                force_chip_distance_yd,
                clear_force_chip_distance,
                chip_via_putting,
                chip_via_normal,
            )
            .await?
        }
        Some(Cmd::Events { json }) => events(&client, &cli.daemon, json).await?,
        Some(Cmd::TestShot {
            host,
            port,
            speed,
            vla,
            hla,
            spin,
            axis,
        }) => {
            test_shot(host, port, speed, vla, hla, spin, axis).await?;
            0
        }
        Some(Cmd::Shot {
            club,
            carry_yd,
            player,
            speed,
            vla,
            hla,
            spin,
            axis,
        }) => {
            let mut body = serde_json::Map::new();
            if let Some(c) = club {
                body.insert("club".into(), Value::String(c));
            }
            if let Some(c) = carry_yd {
                body.insert("carry_yd".into(), Value::from(c));
            }
            if let Some(p) = player {
                body.insert("player".into(), Value::String(p));
            }
            if let Some(s) = speed {
                body.insert("speed_mph".into(), Value::from(s));
            }
            if let Some(v) = vla {
                body.insert("vla_deg".into(), Value::from(v));
            }
            if let Some(sp) = spin {
                body.insert("spin_rpm".into(), Value::from(sp));
            }
            body.insert("hla_deg".into(), Value::from(hla));
            body.insert("axis_deg".into(), Value::from(axis));
            simple_post(
                &client,
                &cli.daemon,
                "/v1/session/shot",
                Some(Value::Object(body)),
            )
            .await?
        }
        Some(Cmd::Clubs) => clubs(&client, &cli.daemon).await?,
        Some(Cmd::Player { action }) => player_cmd(&client, &cli.daemon, action).await?,
        Some(Cmd::Camera { json, action }) => {
            camera::run(&client, &cli.daemon, action, json).await?
        }
    };
    Ok(std::process::ExitCode::from(exit_code as u8))
}

fn bin_path() -> String {
    std::env::current_exe()
        .ok()
        .map(|p| p.display().to_string())
        .map(|p| {
            if let Ok(home) = std::env::var("HOME") {
                p.replacen(&home, "~", 1)
            } else {
                p
            }
        })
        .unwrap_or_else(|| "trakr".into())
}

async fn home(client: &reqwest::Client, daemon: &str) -> Result<i32> {
    println!("bin: {}", bin_path());
    println!("description: Launch monitor bridge for golf simulators");
    match client.get(format!("{daemon}/v1/session")).send().await {
        Ok(resp) if resp.status().is_success() => {
            let body: Value = resp.json().await?;
            print_session(&body);
            print!(
                "{}",
                toon::help(&[
                    "Run `trakr events` to watch shots as they happen".into(),
                    "Run `trakr disconnect` to end the session".into()
                ])
            );
        }
        Ok(resp) if resp.status() == 404 => {
            println!("session: none");
            print!(
                "{}",
                toon::help(&[
                    "Run `trakr devices` to find a launch monitor".into(),
                    "Run `trakr connect --name <name> --address <ip>` to connect".into(),
                ])
            );
        }
        _ => {
            println!("daemon: not reachable at {daemon}");
            print!(
                "{}",
                toon::help(&["Run `trakr serve` to start the daemon".into()])
            );
        }
    }
    Ok(0)
}

async fn devices(
    client: &reqwest::Client,
    daemon: &str,
    window_ms: u64,
    broadcast: Vec<String>,
) -> Result<i32> {
    let mut url = reqwest::Url::parse(&format!("{daemon}/v1/devices"))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("window_ms", &window_ms.to_string());
        if !broadcast.is_empty() {
            q.append_pair("broadcast", &broadcast.join(","));
        }
    }
    let resp = client
        .get(url)
        .send()
        .await
        .context("could not reach the trakr daemon")?;
    if !resp.status().is_success() {
        return print_error_response(resp).await;
    }
    let body: Value = resp.json().await?;
    let devices = body["devices"].as_array().cloned().unwrap_or_default();
    if devices.is_empty() {
        println!("devices: 0 found in {window_ms}ms");
        print!(
            "{}",
            toon::help(&["Make sure the unit is powered on and connected to this network".into()])
        );
        return Ok(0);
    }
    let rows: Vec<Vec<String>> = devices
        .iter()
        .map(|d| {
            vec![
                d["name"].as_str().unwrap_or("").into(),
                d["address"].as_str().unwrap_or("").into(),
                d["direct_mode"].as_bool().unwrap_or(false).to_string(),
            ]
        })
        .collect();
    print!(
        "{}",
        toon::table("devices", &["name", "address", "direct_mode"], &rows)
    );
    print!(
        "{}",
        toon::help(&["Run `trakr connect --name <name> --address <address>` to connect".into()])
    );
    Ok(0)
}

async fn connect(
    client: &reqwest::Client,
    daemon: &str,
    name: Option<String>,
    address: Option<String>,
    simulate: bool,
    hand: Option<String>,
    chip_via_normal: bool,
) -> Result<i32> {
    let mut body = serde_json::Map::new();
    if simulate {
        body.insert("kind".into(), Value::String("simulated".into()));
    }
    if let Some(n) = name {
        body.insert("name".into(), Value::String(n));
    }
    if let Some(a) = address {
        body.insert("address".into(), Value::String(a));
    }
    if let Some(h) = hand {
        body.insert("right_handed".into(), Value::Bool(h == "right"));
    }
    if chip_via_normal {
        body.insert("chip_via_putting".into(), Value::Bool(false));
    }
    let resp = client
        .post(format!("{daemon}/v1/session"))
        .json(&Value::Object(body))
        .send()
        .await
        .context("could not reach the trakr daemon")?;
    if !resp.status().is_success() {
        return print_error_response(resp).await;
    }
    let already: Value = resp.json().await?;
    if already["already_connected"].as_bool() == Some(true) {
        println!("session: already connected to this device (no-op)");
    } else {
        println!("session: connecting");
        print!(
            "{}",
            toon::help(&[
                "Run `trakr status` to check progress".into(),
                "Run `trakr events` to stream progress live".into()
            ])
        );
    }
    Ok(0)
}

async fn status(client: &reqwest::Client, daemon: &str) -> Result<i32> {
    let resp = client
        .get(format!("{daemon}/v1/session"))
        .send()
        .await
        .context("could not reach the trakr daemon")?;
    if !resp.status().is_success() {
        return print_error_response(resp).await;
    }
    let body: Value = resp.json().await?;
    print_session(&body);
    Ok(0)
}

fn print_session(body: &Value) {
    let device = &body["device"];
    let status = &body["status"];
    print!(
        "{}",
        toon::record(
            "session",
            &[
                ("device", device["name"].as_str().unwrap_or("-").to_string()),
                (
                    "address",
                    device["address"].as_str().unwrap_or("-").to_string()
                ),
                (
                    "firmware",
                    device["firmware"].as_str().unwrap_or("-").to_string()
                ),
                (
                    "armed",
                    status["armed"].as_bool().unwrap_or(false).to_string()
                ),
                (
                    "battery_pct",
                    status["battery_pct"]
                        .as_f64()
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "-".into())
                ),
                (
                    "mode",
                    status["shot_mode"].as_str().unwrap_or("-").to_string()
                ),
                (
                    "hand",
                    status["handedness"].as_str().unwrap_or("-").to_string()
                ),
            ],
        )
    );
    if body["last_shot"].is_object() {
        print!(
            "{}",
            toon::help(&["Run `trakr events --json` to see full shot data as it arrives".into()])
        );
    }
}

async fn disconnect(client: &reqwest::Client, daemon: &str) -> Result<i32> {
    let resp = client
        .delete(format!("{daemon}/v1/session"))
        .send()
        .await
        .context("could not reach the trakr daemon")?;
    let body: Value = resp.json().await?;
    if body["note"].as_str().is_some() {
        println!("session: already disconnected (no-op)");
    } else {
        println!("session: disconnected");
    }
    Ok(0)
}

#[allow(clippy::too_many_arguments)]
async fn settings(
    client: &reqwest::Client,
    daemon: &str,
    chip_on_lob_wedge: Option<String>,
    force_chip_distance_yd: Option<f32>,
    clear_force_chip_distance: bool,
    chip_via_putting: bool,
    chip_via_normal: bool,
) -> Result<i32> {
    let mut body = serde_json::Map::new();
    if let Some(v) = chip_on_lob_wedge {
        body.insert("chip_on_lob_wedge".into(), Value::Bool(v == "true"));
    }
    if clear_force_chip_distance {
        body.insert("force_chip_distance_yd".into(), Value::Null);
    } else if let Some(yd) = force_chip_distance_yd {
        body.insert("force_chip_distance_yd".into(), serde_json::json!(yd));
    }
    if chip_via_putting {
        body.insert("chip_via_putting".into(), Value::Bool(true));
    } else if chip_via_normal {
        body.insert("chip_via_putting".into(), Value::Bool(false));
    }

    let resp = if body.is_empty() {
        client
            .get(format!("{daemon}/v1/settings"))
            .send()
            .await
            .context("could not reach the trakr daemon")?
    } else {
        client
            .post(format!("{daemon}/v1/settings"))
            .json(&Value::Object(body))
            .send()
            .await
            .context("could not reach the trakr daemon")?
    };
    if !resp.status().is_success() {
        return print_error_response(resp).await;
    }
    let s: Value = resp.json().await?;
    print!(
        "{}",
        toon::record(
            "settings",
            &[
                (
                    "chip_on_lob_wedge",
                    s["chip_on_lob_wedge"].as_bool().unwrap_or(true).to_string()
                ),
                (
                    "force_chip_distance_yd",
                    s["force_chip_distance_yd"]
                        .as_f64()
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "off".into())
                ),
                (
                    "chip_via_putting",
                    s["chip_via_putting"].as_bool().unwrap_or(true).to_string()
                ),
            ],
        )
    );
    Ok(0)
}

async fn clubs(client: &reqwest::Client, daemon: &str) -> Result<i32> {
    let resp = client
        .get(format!("{daemon}/v1/clubs"))
        .send()
        .await
        .context("could not reach the trakr daemon")?;
    if !resp.status().is_success() {
        return print_error_response(resp).await;
    }
    let body: Value = resp.json().await?;
    let rows: Vec<Vec<String>> = body["clubs"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|c| {
            vec![
                c["club"].as_str().unwrap_or("").into(),
                format!("{:.0}", c["carry_yd"].as_f64().unwrap_or(0.0)),
                format!("{:.0}", c["ball_speed_mph"].as_f64().unwrap_or(0.0)),
                format!("{:.1}", c["vla_deg"].as_f64().unwrap_or(0.0)),
                format!("{:.0}", c["spin_rpm"].as_f64().unwrap_or(0.0)),
            ]
        })
        .collect();
    print!(
        "{}",
        toon::table(
            "clubs",
            &["club", "carry_yd", "ball_speed_mph", "vla_deg", "spin_rpm"],
            &rows,
        )
    );
    print!(
        "{}",
        toon::help(&["Run `trakr shot --club <code>` to fire a plausible shot for one".into()])
    );
    Ok(0)
}

/// Builds `{daemon}/v1/players/<name>[/clubs/<club>]` with proper URL
/// encoding for names/clubs that aren't plain identifiers.
fn player_url(daemon: &str, name: &str, club: Option<&str>) -> Result<String> {
    let mut url = reqwest::Url::parse(daemon)?;
    {
        let mut segs = url
            .path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid daemon URL"))?;
        segs.push("v1").push("players").push(name);
        if let Some(c) = club {
            segs.push("clubs").push(c);
        }
    }
    Ok(url.to_string())
}

async fn player_cmd(client: &reqwest::Client, daemon: &str, action: PlayerCmd) -> Result<i32> {
    match action {
        PlayerCmd::List => player_list(client, daemon).await,
        PlayerCmd::Add { name, hand } => player_add(client, daemon, name, hand).await,
        PlayerCmd::Remove { name } => player_remove(client, daemon, name).await,
        PlayerCmd::Show { name } => player_show(client, daemon, name).await,
        PlayerCmd::SetClub {
            name,
            club,
            carry_yd,
        } => player_set_club(client, daemon, name, club, carry_yd).await,
        PlayerCmd::RemoveClub { name, club } => {
            player_remove_club(client, daemon, name, club).await
        }
    }
}

async fn player_list(client: &reqwest::Client, daemon: &str) -> Result<i32> {
    let resp = client
        .get(format!("{daemon}/v1/players"))
        .send()
        .await
        .context("could not reach the trakr daemon")?;
    if !resp.status().is_success() {
        return print_error_response(resp).await;
    }
    let body: Value = resp.json().await?;
    let players = body["players"].as_array().cloned().unwrap_or_default();
    if players.is_empty() {
        println!("players: none");
        print!(
            "{}",
            toon::help(&["Run `trakr player add <name>` to create one".into()])
        );
        return Ok(0);
    }
    let rows: Vec<Vec<String>> = players
        .iter()
        .map(|p| {
            vec![
                p["name"].as_str().unwrap_or("").into(),
                if p["right_handed"].as_bool().unwrap_or(true) {
                    "right".into()
                } else {
                    "left".into()
                },
                p["bag"]
                    .as_array()
                    .map(|b| b.len())
                    .unwrap_or(0)
                    .to_string(),
            ]
        })
        .collect();
    print!(
        "{}",
        toon::table("players", &["name", "hand", "clubs"], &rows)
    );
    print!(
        "{}",
        toon::help(&["Run `trakr player show <name>` to see a bag".into()])
    );
    Ok(0)
}

async fn player_add(
    client: &reqwest::Client,
    daemon: &str,
    name: String,
    hand: String,
) -> Result<i32> {
    let resp = client
        .post(format!("{daemon}/v1/players"))
        .json(&serde_json::json!({ "name": name, "right_handed": hand == "right" }))
        .send()
        .await
        .context("could not reach the trakr daemon")?;
    if !resp.status().is_success() {
        return print_error_response(resp).await;
    }
    println!("player: created");
    print!(
        "{}",
        toon::help(&[format!(
            "Run `trakr player set-club {name} <club> <carry_yd>` to add clubs"
        )])
    );
    Ok(0)
}

async fn player_remove(client: &reqwest::Client, daemon: &str, name: String) -> Result<i32> {
    let resp = client
        .delete(player_url(daemon, &name, None)?)
        .send()
        .await
        .context("could not reach the trakr daemon")?;
    if !resp.status().is_success() {
        return print_error_response(resp).await;
    }
    let body: Value = resp.json().await?;
    if body["deleted"].as_bool() == Some(true) {
        println!("player: removed");
    } else {
        println!("player: no such player (no-op)");
    }
    Ok(0)
}

async fn player_show(client: &reqwest::Client, daemon: &str, name: String) -> Result<i32> {
    let resp = client
        .get(player_url(daemon, &name, None)?)
        .send()
        .await
        .context("could not reach the trakr daemon")?;
    if !resp.status().is_success() {
        return print_error_response(resp).await;
    }
    let p: Value = resp.json().await?;
    print!(
        "{}",
        toon::record(
            "player",
            &[
                ("name", p["name"].as_str().unwrap_or("").to_string()),
                (
                    "hand",
                    if p["right_handed"].as_bool().unwrap_or(true) {
                        "right".into()
                    } else {
                        "left".into()
                    }
                ),
            ],
        )
    );
    let bag = p["bag"].as_array().cloned().unwrap_or_default();
    if bag.is_empty() {
        println!("bag: empty");
        print!(
            "{}",
            toon::help(&[format!(
                "Run `trakr player set-club {name} <club> <carry_yd>` to add one"
            )])
        );
    } else {
        let rows: Vec<Vec<String>> = bag
            .iter()
            .map(|c| {
                vec![
                    c["club"].as_str().unwrap_or("").into(),
                    format!("{:.0}", c["carry_yd"].as_f64().unwrap_or(0.0)),
                ]
            })
            .collect();
        print!("{}", toon::table("bag", &["club", "carry_yd"], &rows));
    }
    Ok(0)
}

async fn player_set_club(
    client: &reqwest::Client,
    daemon: &str,
    name: String,
    club: String,
    carry_yd: f32,
) -> Result<i32> {
    let resp = client
        .put(player_url(daemon, &name, Some(&club))?)
        .json(&serde_json::json!({ "carry_yd": carry_yd }))
        .send()
        .await
        .context("could not reach the trakr daemon")?;
    if !resp.status().is_success() {
        return print_error_response(resp).await;
    }
    println!("player: {name}'s {club} set to {carry_yd} yd");
    Ok(0)
}

async fn player_remove_club(
    client: &reqwest::Client,
    daemon: &str,
    name: String,
    club: String,
) -> Result<i32> {
    let resp = client
        .delete(player_url(daemon, &name, Some(&club))?)
        .send()
        .await
        .context("could not reach the trakr daemon")?;
    if !resp.status().is_success() {
        return print_error_response(resp).await;
    }
    println!("player: {name}'s {club} removed");
    Ok(0)
}

async fn simple_post(
    client: &reqwest::Client,
    daemon: &str,
    path: &str,
    body: Option<Value>,
) -> Result<i32> {
    let mut req = client.post(format!("{daemon}{path}"));
    if let Some(b) = body {
        req = req.json(&b);
    }
    let resp = req
        .send()
        .await
        .context("could not reach the trakr daemon")?;
    if !resp.status().is_success() {
        return print_error_response(resp).await;
    }
    println!("ok: command accepted");
    print!(
        "{}",
        toon::help(&["Run `trakr status` to see the resulting state".into()])
    );
    Ok(0)
}

async fn print_error_response(resp: reqwest::Response) -> Result<i32> {
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or_default();
    let error = body["error"].as_str().unwrap_or("request_failed");
    let help = body["help"]
        .as_str()
        .unwrap_or("check `trakr status` and the daemon logs");
    print!("{}", toon::error(&format!("{error} ({status})"), help));
    Ok(1)
}

async fn events(client: &reqwest::Client, daemon: &str, raw_json: bool) -> Result<i32> {
    use futures_util::StreamExt;
    let resp = client
        .get(format!("{daemon}/v1/events"))
        .send()
        .await
        .context("could not reach the trakr daemon")?;
    if !resp.status().is_success() {
        return print_error_response(resp).await;
    }
    eprintln!("streaming events, Ctrl-C to stop...");
    let mut stream = resp.bytes_stream();
    let mut buf = String::new();
    while let Some(chunk) = stream.next().await {
        buf.push_str(&String::from_utf8_lossy(&chunk?));
        while let Some(pos) = buf.find("\n\n") {
            let block: String = buf.drain(..pos + 2).collect();
            let mut event_type = "message".to_string();
            let mut data = String::new();
            for line in block.lines() {
                if let Some(v) = line.strip_prefix("event:") {
                    event_type = v.trim().to_string();
                } else if let Some(v) = line.strip_prefix("data:") {
                    data.push_str(v.trim());
                }
            }
            if data.is_empty() || event_type == "keep-alive" {
                continue;
            }
            if raw_json {
                println!("{data}");
            } else if let Ok(v) = serde_json::from_str::<Value>(&data) {
                print_event_toon(&event_type, &v);
            }
        }
    }
    Ok(0)
}

fn print_event_toon(kind: &str, v: &Value) {
    match kind {
        "status" => print!(
            "{}",
            toon::record(
                "event.status",
                &[
                    (
                        "battery_pct",
                        v["battery_pct"]
                            .as_f64()
                            .map(|x| x.to_string())
                            .unwrap_or_else(|| "-".into())
                    ),
                    ("armed", v["armed"].as_bool().unwrap_or(false).to_string()),
                    (
                        "rssi",
                        v["rssi"]
                            .as_i64()
                            .map(|x| x.to_string())
                            .unwrap_or_else(|| "-".into())
                    ),
                ],
            )
        ),
        "shot" => println!(
            "event.shot: {}",
            serde_json::to_string(v).unwrap_or_default()
        ),
        "connected" => println!("event.connected: {}", v["name"].as_str().unwrap_or("-")),
        "disconnected" => println!(
            "event.disconnected: {}",
            v["reason"].as_str().unwrap_or("-")
        ),
        "error" => println!("event.error: {v}"),
        "misread" => println!("event.misread: {}", v["reason"].as_str().unwrap_or("-")),
        other => println!("event.{other}: {v}"),
    }
}

async fn test_shot(
    host: String,
    port: u16,
    speed: f32,
    vla: f32,
    hla: f32,
    spin: f32,
    axis: f32,
) -> Result<()> {
    use tokio::sync::{broadcast, mpsc};
    use trakr_core::{BallData, Confidence, Event, Shot, EVENT_BUS_CAPACITY};

    let cfg = trakr_openconnect::Config {
        host,
        port,
        heartbeat: Duration::from_millis(500),
        ..Default::default()
    };
    let (tx, rx) = broadcast::channel::<Event>(EVENT_BUS_CAPACITY);
    let (cmd_tx, mut cmd_rx) = mpsc::channel(16);
    let (_chip_tx, chip_rx) = tokio::sync::watch::channel(trakr_core::ChipSettings::default());
    let out = tokio::spawn(trakr_openconnect::run(cfg, chip_rx, rx, cmd_tx));
    let log_cmds = tokio::spawn(async move {
        while let Some(c) = cmd_rx.recv().await {
            tracing::info!(?c, "sim asked for");
        }
    });
    tokio::time::sleep(Duration::from_millis(1500)).await;
    tx.send(Event::Ready)?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let shot = Shot {
        sequence: 1,
        ball: BallData {
            speed_mps: speed / 2.236_936,
            speed_conf: Confidence::CERTAIN,
            launch_angle_deg: vla,
            launch_angle_conf: Confidence::CERTAIN,
            horizontal_angle_deg: hla,
            horizontal_angle_conf: Confidence::CERTAIN,
            total_spin_rpm: Some(spin),
            spin_axis_deg: Some(axis),
            back_spin_rpm: None,
            side_spin_rpm: None,
            spin_conf: Confidence::CERTAIN,
        },
        club: None,
        flight: None,
        valid: true,
    };
    println!("sending test shot: {speed}mph vla={vla} hla={hla} spin={spin}rpm axis={axis}");
    tx.send(Event::Shot(shot))?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(2), out).await;
    log_cmds.abort();
    Ok(())
}
