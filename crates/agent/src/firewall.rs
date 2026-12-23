//! Detects whether the OS firewall may block the agent's port, and opens it
//! with the system's own admin prompt (pkexec / UAC / macOS password dialog).
//!
//! Firewall rules usually can't be read without admin rights, so detection
//! is best effort: "the firewall is on and we haven't opened the port".

use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FwState {
    /// No active firewall detected.
    Off,
    /// The port (or this app) is allowed.
    Allowed,
    /// A firewall is on and the port is probably blocked.
    MaybeBlocked { firewall: &'static str },
}

/// `opened_port` = the port the user already opened through this app.
pub fn status(port: u16, opened_port: Option<u16>) -> FwState {
    imp::status(port, opened_port)
}

/// Opens the port; shows the OS password / UAC prompt.
pub fn open_port(port: u16) -> Result<(), String> {
    imp::open_port(port)
}

#[cfg(target_os = "macos")]
pub use imp::run_as_admin;

/// A command the user can run by hand if the automatic fix fails.
pub fn manual_command(port: u16) -> String {
    imp::manual_command(port)
}

fn run(cmd: &mut Command) -> Option<std::process::Output> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.output().ok()
}

// ---------------------------------------------------------------- Linux

#[cfg(target_os = "linux")]
mod imp {
    use super::*;

    const PRIVATE_NETS: [&str; 3] = ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"];

    fn ufw_enabled() -> bool {
        std::fs::read_to_string("/etc/ufw/ufw.conf")
            .map(|s| s.lines().any(|l| l.trim().eq_ignore_ascii_case("ENABLED=yes")))
            .unwrap_or(false)
    }

    fn firewalld_running() -> bool {
        run(Command::new("firewall-cmd").arg("--state")).is_some_and(|o| o.status.success())
    }

    pub fn status(port: u16, opened: Option<u16>) -> FwState {
        if ufw_enabled() {
            return if opened == Some(port) {
                FwState::Allowed
            } else {
                FwState::MaybeBlocked { firewall: "ufw" }
            };
        }
        if firewalld_running() {
            let allowed = run(Command::new("firewall-cmd").arg(format!("--query-port={port}/tcp")))
                .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "yes");
            return if allowed || opened == Some(port) {
                FwState::Allowed
            } else {
                FwState::MaybeBlocked { firewall: "firewalld" }
            };
        }
        FwState::Off
    }

    fn script(port: u16) -> String {
        if ufw_enabled() {
            PRIVATE_NETS
                .iter()
                .map(|net| {
                    format!("ufw allow from {net} to any port {port} proto tcp comment 'Remote Work agent'")
                })
                .collect::<Vec<_>>()
                .join(" && ")
        } else {
            format!("firewall-cmd --permanent --add-port={port}/tcp && firewall-cmd --reload")
        }
    }

    pub fn open_port(port: u16) -> Result<(), String> {
        let out = Command::new("pkexec")
            .args(["sh", "-c", &script(port)])
            .output()
            .map_err(|e| format!("Could not ask for the password (pkexec: {e})."))?;
        match out.status.code() {
            Some(0) => Ok(()),
            Some(126) => Err("Cancelled.".into()),
            Some(127) => Err("Not authorized.".into()),
            _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        }
    }

    pub fn manual_command(port: u16) -> String {
        format!("sudo sh -c \"{}\"", script(port))
    }
}

// ---------------------------------------------------------------- Windows

#[cfg(windows)]
mod imp {
    use super::*;
    use base64::Engine;

    fn rule_name(port: u16) -> String {
        format!("Remote Work agent (TCP {port})")
    }

    fn powershell(script: &str) -> Option<std::process::Output> {
        run(Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", script]))
    }

    fn encoded(script: &str) -> String {
        let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        base64::engine::general_purpose::STANDARD.encode(utf16)
    }

    pub fn status(port: u16, _opened: Option<u16>) -> FwState {
        let enabled = powershell("(Get-NetFirewallProfile | Where-Object Enabled -eq True).Count")
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u32>().unwrap_or(1) > 0)
            .unwrap_or(true);
        if !enabled {
            return FwState::Off;
        }
        let q = format!(
            "if (Get-NetFirewallRule -DisplayName '{}' -ErrorAction SilentlyContinue) {{ 'yes' }} else {{ 'no' }}",
            rule_name(port)
        );
        let exists = powershell(&q).is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "yes");
        if exists {
            FwState::Allowed
        } else {
            FwState::MaybeBlocked { firewall: "Windows Firewall" }
        }
    }

    fn script(port: u16) -> String {
        let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
        format!(
            "Remove-NetFirewallRule -DisplayName '{name}' -ErrorAction SilentlyContinue; \
             New-NetFirewallRule -DisplayName '{name}' -Direction Inbound -Action Allow -Protocol TCP \
               -LocalPort {port} -RemoteAddress LocalSubnet -Profile Any | Out-Null; \
             Get-NetFirewallApplicationFilter -Program '{exe}' -ErrorAction SilentlyContinue | \
               Get-NetFirewallRule | Where-Object {{ $_.Action -eq 'Block' }} | Remove-NetFirewallRule",
            name = rule_name(port),
            exe = exe.replace('\'', "''"),
        )
    }

    pub fn open_port(port: u16) -> Result<(), String> {
        // Start an elevated PowerShell (UAC prompt) and wait for it.
        let outer = format!(
            "try {{ $p = Start-Process powershell -Verb RunAs -Wait -PassThru -WindowStyle Hidden \
               -ArgumentList '-NoProfile','-EncodedCommand','{}'; exit $p.ExitCode }} catch {{ exit 1223 }}",
            encoded(&script(port))
        );
        let out = powershell(&outer).ok_or("Could not start PowerShell.")?;
        match out.status.code() {
            Some(0) => Ok(()),
            Some(1223) => Err("Cancelled.".into()),
            _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        }
    }

    pub fn manual_command(port: u16) -> String {
        format!(
            "netsh advfirewall firewall add rule name=\"{}\" dir=in action=allow protocol=TCP localport={port} remoteip=localsubnet",
            rule_name(port)
        )
    }
}

// ---------------------------------------------------------------- macOS

#[cfg(target_os = "macos")]
mod imp {
    use super::*;

    const FW: &str = "/usr/libexec/ApplicationFirewall/socketfilterfw";

    fn exe() -> String {
        std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default()
    }

    pub fn status(_port: u16, _opened: Option<u16>) -> FwState {
        let on = run(Command::new(FW).arg("--getglobalstate"))
            .is_some_and(|o| String::from_utf8_lossy(&o.stdout).contains("enabled"));
        if !on {
            return FwState::Off;
        }
        let permitted = run(Command::new(FW).args(["--getappblocked", &exe()]))
            .is_some_and(|o| String::from_utf8_lossy(&o.stdout).contains("permitted"));
        if permitted {
            FwState::Allowed
        } else {
            FwState::MaybeBlocked { firewall: "macOS Firewall" }
        }
    }

    fn shell_script() -> String {
        let exe = exe().replace('\'', "'\\''");
        format!("{FW} --add '{exe}'; {FW} --unblockapp '{exe}'")
    }

    pub fn open_port(_port: u16) -> Result<(), String> {
        run_as_admin(&shell_script())
    }

    /// Runs a shell command after asking for the admin password.
    pub fn run_as_admin(script: &str) -> Result<(), String> {
        let applescript = format!(
            "do shell script \"{}\" with administrator privileges",
            script.replace('\\', "\\\\").replace('"', "\\\"")
        );
        let out = Command::new("osascript")
            .args(["-e", &applescript])
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            let err = String::from_utf8_lossy(&out.stderr);
            Err(if err.contains("-128") { "Cancelled.".into() } else { err.trim().to_string() })
        }
    }

    pub fn manual_command(_port: u16) -> String {
        format!("sudo sh -c \"{}\"", shell_script())
    }
}
