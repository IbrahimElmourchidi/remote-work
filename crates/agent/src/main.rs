// No console window behind the app on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app_window;
mod capture;
mod config;
mod controller;
mod desktop_audio;
mod diagnostics;
mod discovery;
mod firewall;
mod input;
mod installer;
mod net;
mod pcm;
mod recorder;
mod server;
mod state;
mod traffic;
mod tunnel;
mod ui;
mod virtual_mic;

use qrcode::render::unicode::Dense1x2;
use qrcode::QrCode;

use crate::config::Config;
use crate::controller::{Controller, ServerStatus};
use crate::state::AppState;
use crate::tunnel::{Provider, TunnelStatus};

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
    std::thread::spawn(installer::install_rw_quietly);
    let ctl = Controller::new(rt, state);
    // Before the tunnel starts: killed without a chance to stop it, its program
    // would live on and keep the internet address busy.
    let stop = shutdown_signal(&ctl);
    ctl.start();
    // `--remote` / `--remote=cloudflare` turn internet access on for computers
    // without a window.
    if let Some(a) = args.iter().find(|a| *a == "--remote" || a.starts_with("--remote=")) {
        let provider = match a.strip_prefix("--remote=") {
            None => state_provider(&ctl),
            Some("ngrok") => Provider::Ngrok,
            Some("cloudflare") => Provider::Cloudflare,
            Some(other) => anyhow::bail!("unknown service \"{other}\"; use ngrok or cloudflare"),
        };
        ctl.state.config.lock().unwrap().remote_access = true;
        if provider == state_provider(&ctl) {
            ctl.set_remote_access(true)?;
        } else {
            ctl.set_tunnel_provider(provider)?;
        }
    } else {
        ctl.apply_remote_access();
    }

    if headless {
        ctl.rt.block_on(async {
            tokio::pin!(stop);
            tokio::select! {
                _ = &mut stop => return,
                _ = wait_for_tunnel(&ctl) => {}
            }
            print_pairing(&ctl);
            stop.await;
        });
        ctl.shutdown();
        return Ok(());
    }
    let c = ctl.clone();
    ctl.rt.spawn(async move {
        stop.await;
        let _ = tokio::task::spawn_blocking(move || {
            c.shutdown();
            std::process::exit(0);
        })
        .await;
    });
    let result = ui::run(ctl.clone());
    ctl.shutdown();
    result
}

fn state_provider(ctl: &Controller) -> Provider {
    ctl.state.config.lock().unwrap().tunnel_provider
}

/// Completes on Ctrl+C or the signal service managers send. A signal counts from
/// this call on, even if the result is awaited later.
#[cfg(unix)]
fn shutdown_signal(ctl: &Controller) -> impl Future<Output = ()> + Send + 'static {
    use tokio::signal::unix::{signal, SignalKind};
    let _in_runtime = ctl.rt.enter();
    let signals = signal(SignalKind::interrupt()).and_then(|i| Ok((i, signal(SignalKind::terminate())?)));
    async move {
        match signals {
            Ok((mut interrupt, mut terminate)) => tokio::select! {
                _ = interrupt.recv() => {}
                _ = terminate.recv() => {}
            },
            Err(_) => std::future::pending().await, // signals keep their default effect
        }
    }
}

#[cfg(not(unix))]
fn shutdown_signal(_: &Controller) -> impl Future<Output = ()> + Send + 'static {
    async {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Gives the tunnel a few seconds, so the printed QR code includes the internet address.
async fn wait_for_tunnel(ctl: &Controller) {
    let mut waited = 0;
    let mut shown = None;
    loop {
        match ctl.remote_status() {
            TunnelStatus::Starting if waited < 100 => waited += 1,
            // Takes as long as it takes; show that something happens.
            TunnelStatus::Installing { percent } => {
                if shown != Some(percent / 25) {
                    shown = Some(percent / 25);
                    println!("  Downloading {}… {percent}%", state_provider(ctl).name());
                }
            }
            _ => return,
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// Terminal output for `--headless` (servers without a screen session UI).
fn print_pairing(ctl: &Controller) {
    let ServerStatus::Running { port } = ctl.status() else {
        eprintln!("server not running: {:?}", ctl.status());
        return;
    };
    let name = ctl.state.config.lock().unwrap().name.clone();
    let pin = ctl.state.current_pin();
    let ip = net::lan_ip().map(|i| i.to_string()).unwrap_or_else(|| "?".into());
    let uri = ctl.state.pairing_uri(&ip, port);
    tracing::debug!("pairing link: {uri}");

    println!();
    println!("  Remote Work agent — {name}");
    println!("  Address : {ip}:{port}");
    println!("  PIN     : {pin}");
    match ctl.remote_status() {
        TunnelStatus::Off => {}
        TunnelStatus::Online { host } => println!("  Internet: https://{host}"),
        TunnelStatus::Failed(p) => println!("  Internet: not available. {}", p.message()),
        TunnelStatus::Reconnecting { reason } => println!("  Internet: not yet. {reason}"),
        TunnelStatus::Starting | TunnelStatus::Installing { .. } => println!("  Internet: still connecting…"),
    }
    if let Ok(code) = QrCode::new(uri.as_bytes()) {
        println!("{}", code.render::<Dense1x2>().quiet_zone(true).build());
    }
    println!("  Scan the QR code with the app, or enter the PIN.");
    println!();
}
