//! Health checks shown in the agent window, each with an optional one-click fix.

use std::time::SystemTime;

use crate::controller::{Controller, ServerStatus};
use crate::firewall::{self, FwState};
use crate::installer::{self, RwState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Info,
    Warning,
    Problem,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fix {
    OpenFirewall { port: u16 },
    UseFreePort,
    RestartServer,
    InstallRw,
    #[allow(dead_code)] // used on macOS
    OpenSettings { label: &'static str, url: &'static str },
    OpenLink { label: &'static str, url: &'static str },
}

impl Fix {
    pub fn label(&self) -> &str {
        match self {
            Fix::OpenFirewall { .. } => "Allow in firewall",
            Fix::UseFreePort => "Use a free port",
            Fix::RestartServer => "Restart",
            Fix::InstallRw => "Install",
            Fix::OpenSettings { label, .. } | Fix::OpenLink { label, .. } => label,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Check {
    pub title: &'static str,
    pub level: Level,
    pub detail: String,
    pub fix: Option<Fix>,
}

impl Check {
    fn new(title: &'static str, level: Level, detail: impl Into<String>) -> Self {
        Self { title, level, detail: detail.into(), fix: None }
    }
    fn with_fix(mut self, fix: Fix) -> Self {
        self.fix = Some(fix);
        self
    }
}

pub fn run(ctl: &Controller) -> Vec<Check> {
    let status = ctl.status();
    let mut checks = vec![server_check(&status)];
    if let ServerStatus::Running { port } = status {
        checks.push(firewall_check(ctl, port));
        checks.push(discovery_check(ctl));
    }
    checks.push(mic_check(ctl));
    checks.push(match crate::desktop_audio::availability() {
        Ok(()) => Check::new("Computer sound", Level::Ok, "Sound playing here can be heard on the phone."),
        Err(e) => Check::new("Computer sound", Level::Warning, e),
    });
    checks.push(screen_check());
    checks.push(input_check());
    checks.extend(rw_check());
    checks
}

fn rw_check() -> Option<Check> {
    const T: &str = "Messages from the terminal";
    Some(match installer::rw_state() {
        RwState::Ready => Check::new(T, Level::Ok, "The rw command is ready for scripts and AI agents."),
        RwState::NewTerminals => Check::new(T, Level::Ok, "The rw command works in new terminals; log out and in if it doesn't."),
        RwState::Missing => Check::new(T, Level::Info, "The rw command is not installed yet.").with_fix(Fix::InstallRw),
        RwState::NotShipped => return None,
    })
}

fn server_check(status: &ServerStatus) -> Check {
    const T: &str = "Server";
    match status {
        ServerStatus::Running { port } => {
            let ip = crate::net::lan_ip().map(|i| i.to_string()).unwrap_or_else(|| "this computer".into());
            Check::new(T, Level::Ok, format!("Running at {ip}:{port}"))
        }
        ServerStatus::Starting => Check::new(T, Level::Info, "Starting…"),
        ServerStatus::Failed { port, in_use: true, .. } => Check::new(
            T,
            Level::Problem,
            format!("Port {port} is already used by another program."),
        )
        .with_fix(Fix::UseFreePort),
        ServerStatus::Failed { error, .. } => {
            Check::new(T, Level::Problem, format!("Could not start: {error}")).with_fix(Fix::RestartServer)
        }
    }
}

fn firewall_check(ctl: &Controller, port: u16) -> Check {
    const T: &str = "Network access";
    if let Some(c) = ctl.state.last_lan_contact().filter(|c| c.port == port) {
        return Check::new(T, Level::Ok, format!("Reachable — {} connected {}", c.ip, ago(c.at)));
    }
    let opened = ctl.state.config.lock().unwrap().firewall_opened_port;
    match firewall::status(port, opened) {
        FwState::Off => Check::new(
            T,
            Level::Ok,
            "No firewall is blocking. Open the app on your phone to confirm.",
        ),
        FwState::Allowed => Check::new(
            T,
            Level::Ok,
            format!("Port {port} is allowed in the firewall. Open the app on your phone to confirm."),
        ),
        FwState::MaybeBlocked { firewall } => Check::new(
            T,
            Level::Warning,
            format!("{firewall} is on and may block phones from reaching port {port}."),
        )
        .with_fix(Fix::OpenFirewall { port }),
    }
}

fn discovery_check(ctl: &Controller) -> Check {
    const T: &str = "Auto-discovery";
    if ctl.mdns_running() {
        let name = ctl.state.config.lock().unwrap().name.clone();
        Check::new(T, Level::Ok, format!("Phones on this Wi-Fi see \"{name}\" automatically"))
    } else {
        Check::new(T, Level::Warning, "Not advertising on the network; add the computer by IP instead.")
            .with_fix(Fix::RestartServer)
    }
}

fn mic_check(ctl: &Controller) -> Check {
    const T: &str = "Phone as microphone";
    if !ctl.state.config.lock().unwrap().virtual_mic {
        return Check::new(T, Level::Info, "Turned off in the Phone microphone section.");
    }
    match crate::virtual_mic::availability() {
        Ok(()) => Check::new(
            T,
            Level::Ok,
            if crate::virtual_mic::BECOMES_DEFAULT {
                format!("When you tap the mic in the app, \"{}\" becomes this computer's microphone.", crate::virtual_mic::DESCRIPTION)
            } else {
                format!("Choose \"{}\" as the microphone in your apps.", crate::virtual_mic::DESCRIPTION)
            },
        ),
        Err(e) => {
            let c = Check::new(T, Level::Info, e);
            match crate::virtual_mic::DRIVER_URL {
                Some(url) => c.with_fix(Fix::OpenLink { label: "Get the driver", url }),
                None => c,
            }
        }
    }
}

fn screen_check() -> Check {
    const T: &str = "Screen capture";
    let result = xcap::Monitor::all()
        .map_err(|e| e.to_string())
        .and_then(|mons| {
            let n = mons.len();
            let first = mons.into_iter().next().ok_or("no screens found")?;
            first.capture_image().map_err(|e| e.to_string())?;
            Ok(n)
        });
    match result {
        Ok(n) => Check::new(T, Level::Ok, if n == 1 { "1 screen".to_string() } else { format!("{n} screens") }),
        Err(e) => {
            let c = Check::new(T, Level::Problem, format!("Cannot capture the screen: {e}"));
            #[cfg(target_os = "macos")]
            let c = c.with_fix(Fix::OpenSettings {
                label: "Open Screen Recording settings",
                url: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
            });
            c
        }
    }
}

fn input_check() -> Check {
    const T: &str = "Mouse & keyboard";
    #[cfg(target_os = "linux")]
    {
        if std::env::var("XDG_SESSION_TYPE").is_ok_and(|s| s.eq_ignore_ascii_case("wayland")) {
            return Check::new(
                T,
                Level::Warning,
                "Wayland session: control may not work. Log in with an X11 (Xorg) session.",
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        #[link(name = "ApplicationServices", kind = "framework")]
        unsafe extern "C" {
            fn AXIsProcessTrusted() -> bool;
        }
        if !unsafe { AXIsProcessTrusted() } {
            return Check::new(T, Level::Problem, "Allow this app in Accessibility to control the mouse.")
                .with_fix(Fix::OpenSettings {
                    label: "Open Accessibility settings",
                    url: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
                });
        }
    }
    Check::new(T, Level::Ok, "Ready")
}

/// Applies a fix. Blocking (may wait for a password prompt): call off the UI thread.
pub fn apply(fix: &Fix, ctl: &Controller) -> Result<String, String> {
    match fix {
        Fix::OpenFirewall { port } => {
            firewall::open_port(*port)?;
            ctl.mark_firewall_opened(*port);
            Ok(format!("Port {port} is now allowed in the firewall."))
        }
        Fix::UseFreePort => {
            let port = crate::net::find_free_port(protocol::DEFAULT_PORT).ok_or("No free port found.")?;
            ctl.set_port(port).map_err(|e| e.to_string())?;
            Ok(format!("Now using port {port}. Phones find the new port automatically."))
        }
        Fix::RestartServer => {
            ctl.start();
            Ok("Restarted.".into())
        }
        Fix::InstallRw => {
            installer::install_rw(true)?;
            Ok("Installed. Open a new terminal and try: rw notify \"Hello\"".into())
        }
        Fix::OpenSettings { url, .. } => {
            std::process::Command::new("open").arg(url).spawn().map_err(|e| e.to_string())?;
            Ok("Settings opened. Enable Remote Work there, then restart the app.".into())
        }
        Fix::OpenLink { url, .. } => {
            crate::ui::open_with_os(std::ffi::OsStr::new(url)).map_err(|e| e.to_string())?;
            Ok("Opened in your browser. Restart this app after installing the driver.".into())
        }
    }
}

pub fn ago(t: SystemTime) -> String {
    let s = t.elapsed().map(|d| d.as_secs()).unwrap_or(0);
    match s {
        0..=9 => "just now".into(),
        10..=59 => format!("{s} s ago"),
        60..=3599 => format!("{} min ago", s / 60),
        _ => format!("{} h ago", s / 3600),
    }
}
