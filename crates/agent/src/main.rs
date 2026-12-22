// No console window behind the app on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod capture;
mod config;
mod controller;
mod desktop_audio;
mod diagnostics;
mod discovery;
mod firewall;
mod input;
mod net;
mod recorder;
mod server;
mod state;
mod ui;
mod virtual_mic;

use qrcode::render::unicode::Dense1x2;
use qrcode::QrCode;

use crate::config::Config;
use crate::controller::{Controller, ServerStatus};
use crate::state::AppState;

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "agent=info".into()),
        )
        .init();

    let headless = std::env::args().any(|a| a == "--headless");

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let mut config = Config::load_or_create()?;
    // `--port N` overrides the saved port for this run (development).
    let args: Vec<String> = std::env::args().collect();
    if let Some(p) = args.windows(2).find(|w| w[0] == "--port").and_then(|w| w[1].parse().ok()) {
        config.port = p;
    }
    let state = AppState::new(config, input::spawn());
    virtual_mic::cleanup_stale();
    let ctl = Controller::new(rt, state);
    ctl.start();

    if headless {
        print_pairing(&ctl);
        ctl.rt.block_on(async {
            let _ = tokio::signal::ctrl_c().await;
        });
        return Ok(());
    }
    ui::run(ctl)
}

/// Terminal output for `--headless` (servers without a screen session UI).
fn print_pairing(ctl: &Controller) {
    let ServerStatus::Running { port } = ctl.status() else {
        eprintln!("server not running: {:?}", ctl.status());
        return;
    };
    let (name, id) = {
        let c = ctl.state.config.lock().unwrap();
        (c.name.clone(), c.device_id.clone())
    };
    let pin = ctl.state.current_pin();
    let ip = net::lan_ip().map(|i| i.to_string()).unwrap_or_else(|| "?".into());
    let uri = format!("remotework://pair?host={ip}&port={port}&pin={pin}&id={id}");

    println!();
    println!("  Remote Work agent — {name}");
    println!("  Address : {ip}:{port}");
    println!("  PIN     : {pin}");
    if let Ok(code) = QrCode::new(uri.as_bytes()) {
        println!("{}", code.render::<Dense1x2>().quiet_zone(true).build());
    }
    println!("  Scan the QR code with the app, or enter the PIN.");
    println!();
}
