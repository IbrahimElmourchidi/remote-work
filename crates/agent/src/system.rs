//! The computer itself: how it is doing, locking it, sending it to sleep, and
//! whether somebody is sitting in front of it.

use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use protocol::{Status, SystemAction};
use sysinfo::{Disks, System};

/// Processor load is measured between two looks.
static LAST: Mutex<Option<(System, Instant)>> = Mutex::new(None);

pub fn status() -> Result<Status, String> {
    let failed = |e: sysinfo::Error| format!("This system does not tell: {e}");
    let mut last = LAST.lock().unwrap();
    // An old measurement would show the average since then.
    if last.as_ref().is_none_or(|(_, at)| at.elapsed() > Duration::from_secs(30)) {
        let mut s = System::new().map_err(failed)?;
        s.refresh_cpu_usage();
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL + Duration::from_millis(50));
        *last = Some((s, Instant::now()));
    }
    let (sys, at) = last.as_mut().expect("just set");
    sys.refresh_cpu_usage();
    sys.refresh_memory();
    *at = Instant::now();

    let home = dirs::home_dir().unwrap_or_default();
    let disks = Disks::new_with_refreshed_list().ok();
    // The disk with the home folder: the longest path that leads to it.
    let disk = disks
        .iter()
        .flat_map(|d| d.iter())
        .filter(|d| home.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len());
    let (battery, charging) = battery();
    Ok(Status {
        cpu: sys.global_cpu_usage().clamp(0.0, 100.0),
        memory_used: sys.used_memory(),
        memory_total: sys.total_memory(),
        disk_free: disk.map_or(0, |d| d.available_space()),
        disk_total: disk.map_or(0, |d| d.total_space()),
        battery,
        charging,
        uptime: System::uptime().unwrap_or(0),
    })
}

fn battery() -> (Option<f32>, bool) {
    use starship_battery::{units::ratio::percent, Manager, State};
    let first = || Manager::new().ok()?.batteries().ok()?.flatten().next();
    match first() {
        Some(b) => (Some(b.state_of_charge().get::<percent>()), matches!(b.state(), State::Charging | State::Full)),
        None => (None, false),
    }
}

/// Programs to try, the first one that works wins.
fn commands(action: SystemAction) -> Vec<Vec<&'static str>> {
    if cfg!(target_os = "linux") {
        match action {
            SystemAction::Lock => vec![
                // Xfce's own: knows which screen locker is in use.
                vec!["xflock4"],
                vec!["loginctl", "lock-session"],
                vec!["xdg-screensaver", "lock"],
            ],
            SystemAction::ScreenOff => vec![vec!["xset", "dpms", "force", "off"]],
            SystemAction::Sleep => vec![vec!["systemctl", "suspend"]],
            SystemAction::Restart => vec![vec!["systemctl", "reboot"]],
            SystemAction::ShutDown => vec![vec!["systemctl", "poweroff"]],
        }
    } else if cfg!(target_os = "macos") {
        let tell = |what| vec!["osascript", "-e", what];
        match action {
            SystemAction::Lock => vec![tell(
                "tell application \"System Events\" to keystroke \"q\" using {control down, command down}",
            )],
            SystemAction::ScreenOff => vec![vec!["pmset", "displaysleepnow"]],
            SystemAction::Sleep => vec![vec!["pmset", "sleepnow"]],
            SystemAction::Restart => vec![tell("tell application \"System Events\" to restart")],
            SystemAction::ShutDown => vec![tell("tell application \"System Events\" to shut down")],
        }
    } else {
        match action {
            SystemAction::Lock => vec![vec!["rundll32.exe", "user32.dll,LockWorkStation"]],
            SystemAction::ScreenOff => vec![vec![
                "powershell",
                "-NoProfile",
                "-Command",
                "(Add-Type '[DllImport(\"user32.dll\")]public static extern int PostMessage(int h,int m,int w,int l);' \
                 -Name a -PassThru)::PostMessage(0xffff,0x0112,0xF170,2)",
            ]],
            SystemAction::Sleep => vec![vec!["rundll32.exe", "powrprof.dll,SetSuspendState", "0,1,0"]],
            SystemAction::Restart => vec![vec!["shutdown", "/r", "/t", "3"]],
            SystemAction::ShutDown => vec![vec!["shutdown", "/s", "/t", "3"]],
        }
    }
}

pub fn run(action: SystemAction) -> Result<(), String> {
    let mut error = String::new();
    for c in commands(action) {
        let mut cmd = Command::new(c[0]);
        cmd.args(&c[1..]).stdin(std::process::Stdio::null());
        crate::installer::hide_console(&mut cmd);
        match cmd.output() {
            Ok(o) if o.status.success() => return Ok(()),
            Ok(o) => error = String::from_utf8_lossy(&o.stderr).trim().to_string(),
            Err(e) => error = format!("{}: {e}", c[0]),
        }
    }
    Err(if error.is_empty() { "This system refused.".into() } else { error })
}

/// Network card addresses that can wake this computer, the ones in use first.
pub fn macs() -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    let main = local_ip_address::local_ip().ok();
    let mut cards = local_ip_address::list_afinet_netifas().unwrap_or_default();
    cards.sort_by_key(|(_, ip)| Some(*ip) != main);
    for (name, ip) in cards {
        // Bridges of containers and virtual machines can't wake anything.
        if ip.is_loopback() || !ip.is_ipv4() || ["docker", "veth", "br-", "virbr", "tun", "tap"].iter().any(|p| name.starts_with(p)) {
            continue;
        }
        if let Ok(Some(mac)) = mac_address::mac_address_by_name(&name) {
            let mac = mac.to_string();
            if mac != "00:00:00:00:00:00" && !all.contains(&mac) {
                all.push(mac);
            }
        }
    }
    all.truncate(4);
    all
}

/// How long nobody touched the mouse or keyboard; `None` = can't tell.
pub fn idle() -> Option<Duration> {
    #[cfg(target_os = "linux")]
    {
        use x11rb::connection::Connection;
        use x11rb::protocol::screensaver::ConnectionExt as _;
        thread_local! {
            static X: std::cell::RefCell<Option<(x11rb::rust_connection::RustConnection, usize)>> = Default::default();
        }
        X.with_borrow_mut(|x| {
            if x.is_none() {
                *x = x11rb::connect(None).ok();
            }
            let (conn, n) = x.as_ref()?;
            let ask = || conn.screensaver_query_info(conn.setup().roots[*n].root).ok()?.reply().ok();
            let ms = ask().map(|i| i.ms_since_user_input);
            if ms.is_none() {
                *x = None;
            }
            ms.map(|ms| Duration::from_millis(ms.into()))
        })
    }
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::SystemInformation::GetTickCount;
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        GetLastInputInfo(&mut info)
            .as_bool()
            .then(|| Duration::from_millis(GetTickCount().wrapping_sub(info.dwTime).into()))
    }
    #[cfg(target_os = "macos")]
    {
        #[link(name = "ApplicationServices", kind = "framework")]
        unsafe extern "C" {
            fn CGEventSourceSecondsSinceLastEventType(state: i32, event: u32) -> f64;
        }
        // 0 = the whole login session, !0 = any kind of input.
        let s = unsafe { CGEventSourceSecondsSinceLastEventType(0, !0) };
        (s.is_finite() && s >= 0.0).then(|| Duration::from_secs_f64(s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_makes_sense() {
        let s = status().unwrap();
        assert!(s.memory_used > 0 && s.memory_used <= s.memory_total, "{s:?}");
        assert!(s.disk_free <= s.disk_total && s.uptime > 0, "{s:?}");
        assert!(s.battery.is_none_or(|b| (0.0..=101.0).contains(&b)), "{s:?}");
    }

    #[test]
    fn every_action_has_a_command() {
        use SystemAction::*;
        for a in [Lock, ScreenOff, Sleep, Restart, ShutDown] {
            assert!(!commands(a).is_empty());
        }
    }
}
