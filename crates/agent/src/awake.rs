//! Keeps the computer from falling asleep while something is going on. Shared
//! by the agent and the `rw` command.

use std::process::{Child, Command, Stdio};

/// The computer stays awake until this is dropped (or this program ends).
pub struct Awake {
    helper: Option<Child>,
}

impl Awake {
    pub fn start(why: &str) -> Self {
        let me = std::process::id().to_string();
        let helper = if cfg!(target_os = "linux") {
            // The helper ends with this program, however that ends.
            let args = ["--what=idle:sleep", "--who=Remote Work", &format!("--why={why}"), "--mode=block"];
            spawn(Command::new("systemd-inhibit").args(args).args(["tail", "--follow", "/dev/null", "--pid", &me]))
        } else if cfg!(target_os = "macos") {
            spawn(Command::new("caffeinate").args(["-i", "-w", &me]))
        } else {
            set_windows(true);
            None
        };
        Self { helper }
    }
}

fn spawn(cmd: &mut Command) -> Option<Child> {
    let quiet = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    quiet.spawn().map_err(|e| eprintln!("the computer may fall asleep: {e}")).ok()
}

impl Drop for Awake {
    fn drop(&mut self) {
        set_windows(false);
        if let Some(mut h) = self.helper.take() {
            // systemd-inhibit passes the signal on to its `tail`.
            #[cfg(unix)]
            unsafe {
                libc::kill(h.id() as libc::pid_t, libc::SIGTERM);
            }
            #[cfg(not(unix))]
            let _ = h.kill();
            let _ = h.wait();
        }
    }
}

/// Belongs to the thread that calls it, so always use the same one.
fn set_windows(_awake: bool) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
        SetThreadExecutionState(if _awake { ES_CONTINUOUS | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS });
    }
}
