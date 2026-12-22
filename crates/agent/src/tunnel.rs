//! Reaches this computer from outside the home network through ngrok.
//!
//! Runs the user's `ngrok` program (`ngrok http …`) and follows its JSON log.
//! Every ngrok account, free ones included, has one fixed domain that is used
//! automatically, so the address the phone saves keeps working.
//!
//! The tunnel never points at the LAN port: it gets its own loopback listener
//! that serves only `/ws` (see `server::internet_router`), because everything
//! arriving through ngrok looks like it comes from this computer.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const DOWNLOAD_URL: &str = "https://ngrok.com/download";
pub const TOKEN_URL: &str = "https://dashboard.ngrok.com/get-started/your-authtoken";
pub const USAGE_URL: &str = "https://dashboard.ngrok.com/usage";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelStatus {
    Off,
    Starting,
    Online { host: String },
    /// Lost the connection to ngrok; retrying on its own.
    Reconnecting { reason: String },
    /// Needs the user to do something; not retried.
    Failed(Problem),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    NotInstalled,
    NeedsToken,
    BadToken,
    AddressInUse,
    Other(String),
}

impl Problem {
    pub fn message(&self) -> String {
        match self {
            Problem::NotInstalled => "ngrok is not installed on this computer.".into(),
            Problem::NeedsToken => "Paste your ngrok authtoken below (a free account is enough).".into(),
            Problem::BadToken => "ngrok did not accept this authtoken. Copy it again from your ngrok dashboard.".into(),
            Problem::AddressInUse => "Your ngrok address is already in use by another ngrok program, on this \
                                      computer or another one with the same account. Close it, then try again."
                .into(),
            Problem::Other(e) => e.clone(),
        }
    }
}

/// A running tunnel; dropping it stops ngrok.
pub struct Tunnel {
    /// Closing this channel tells the thread to stop.
    stop: Option<mpsc::Sender<()>>,
    child: Arc<Mutex<Option<Child>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

pub struct Options {
    /// Loopback port to expose.
    pub port: u16,
    /// `None` = use the token already saved in ngrok's own settings.
    pub authtoken: Option<String>,
    /// `None` = the account's own fixed domain.
    pub domain: Option<String>,
}

impl Tunnel {
    pub fn start(opts: Options, on_status: impl Fn(TunnelStatus) + Send + 'static) -> Self {
        let (stop, stopped) = mpsc::channel();
        let child = Arc::new(Mutex::new(None));
        let slot = child.clone();
        let thread = std::thread::Builder::new()
            .name("ngrok".into())
            .spawn(move || supervise(opts, slot, stopped, on_status))
            .expect("spawn ngrok thread");
        Self { stop: Some(stop), child, thread: Some(thread) }
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(c) = self.child.lock().unwrap().as_mut() {
            let _ = c.kill();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Keeps ngrok running until stopped or a problem only the user can solve.
fn supervise(
    opts: Options,
    slot: Arc<Mutex<Option<Child>>>,
    stopped: mpsc::Receiver<()>,
    on_status: impl Fn(TunnelStatus),
) {
    let is_stopped = || !matches!(stopped.try_recv(), Err(mpsc::TryRecvError::Empty));
    let mut delay = Duration::from_secs(2);
    loop {
        let Some(exe) = find_ngrok() else {
            on_status(TunnelStatus::Failed(Problem::NotInstalled));
            return;
        };
        on_status(TunnelStatus::Starting);
        let started = Instant::now();
        let last_error = match command(&exe, &opts).spawn() {
            Ok(mut c) => {
                let out = c.stdout.take().expect("piped stdout");
                {
                    // Under the lock, so `drop` either sees the child or we see the stop.
                    let mut s = slot.lock().unwrap();
                    if is_stopped() {
                        let _ = c.kill();
                    }
                    *s = Some(c);
                }
                let error = follow_log(BufReader::new(out), &on_status);
                if let Some(mut c) = slot.lock().unwrap().take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                error
            }
            Err(e) => Some(format!("Could not start ngrok: {e}")),
        };
        if is_stopped() {
            return;
        }
        let reason = last_error.unwrap_or_else(|| "ngrok stopped unexpectedly.".into());
        tracing::warn!("ngrok: {reason}");
        if let Some(problem) = classify(&reason) {
            on_status(TunnelStatus::Failed(problem));
            return;
        }
        if started.elapsed() > Duration::from_secs(60) {
            delay = Duration::from_secs(2);
        }
        on_status(TunnelStatus::Reconnecting { reason: first_line(&reason) });
        if !matches!(stopped.recv_timeout(delay), Err(RecvTimeoutError::Timeout)) {
            return;
        }
        delay = (delay * 2).min(Duration::from_secs(60));
    }
}

fn command(exe: &std::path::Path, opts: &Options) -> Command {
    let mut cmd = Command::new(exe);
    cmd.arg("http").arg(format!("http://127.0.0.1:{}", opts.port));
    // `inspect` would keep copies of the traffic in ngrok's local web page.
    cmd.args(["--inspect=false", "--log=stdout", "--log-format=json"]);
    if let Some(d) = &opts.domain {
        cmd.arg(format!("--url=https://{d}"));
    }
    if let Some(t) = &opts.authtoken {
        // Through the environment: arguments are visible to every local user.
        cmd.env("NGROK_AUTHTOKEN", t);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Reads the log until ngrok exits; returns the last error it reported.
fn follow_log(log: impl BufRead, on_status: &impl Fn(TunnelStatus)) -> Option<String> {
    let mut last_error = None;
    let mut host: Option<String> = None;
    for line in log.lines().map_while(Result::ok) {
        match parse_line(&line) {
            Some(Event::Started(h)) => {
                tracing::info!("reachable from the internet at https://{h}");
                last_error = None;
                host = Some(h.clone());
                on_status(TunnelStatus::Online { host: h });
            }
            // Back after a network change: same address as before.
            Some(Event::Connected) => {
                if let Some(h) = &host {
                    last_error = None;
                    on_status(TunnelStatus::Online { host: h.clone() });
                }
            }
            Some(Event::Error(e)) => {
                on_status(TunnelStatus::Reconnecting { reason: first_line(&e) });
                last_error = Some(e);
            }
            None => {}
        }
    }
    last_error
}

#[derive(Debug, PartialEq)]
enum Event {
    Started(String),
    Connected,
    Error(String),
}

fn parse_line(line: &str) -> Option<Event> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let msg = v["msg"].as_str().unwrap_or("");
    match msg {
        "started tunnel" => return Some(Event::Started(host_of(v["url"].as_str()?)?)),
        "client session established" | "tunnel session started" => return Some(Event::Connected),
        _ => {}
    }
    // Errors of a single forwarded connection don't mean the tunnel is down.
    let about_tunnel = v["obj"].as_str().is_some_and(|o| o.contains("sess"));
    let level = v["lvl"].as_str();
    if level == Some("crit") || (level == Some("eror") && about_tunnel) {
        let err = v["err"].as_str().filter(|e| !e.is_empty() && *e != "nil").unwrap_or(msg);
        return Some(Event::Error(err.trim().to_string()));
    }
    None
}

/// "https://name.ngrok-free.app/x" → "name.ngrok-free.app"
fn host_of(url: &str) -> Option<String> {
    let host = url.strip_prefix("https://")?.split('/').next()?;
    (!host.is_empty()).then(|| host.to_string())
}

/// Problems that retrying won't solve. `None` = temporary (e.g. no internet).
fn classify(error: &str) -> Option<Problem> {
    let code = error.split("ERR_NGROK_").nth(1).map(|c| c.chars().take_while(char::is_ascii_digit).collect::<String>());
    match code.as_deref() {
        Some("4018") => Some(Problem::NeedsToken),
        Some("105" | "106" | "107") => Some(Problem::BadToken),
        Some("108" | "334") => Some(Problem::AddressInUse),
        Some(c) => Some(Problem::Other(format!("{} (ngrok error {c})", first_line(error)))),
        None => None,
    }
}

fn first_line(s: &str) -> String {
    let l = s.lines().next().unwrap_or("").trim();
    l.strip_prefix("authentication failed: ").unwrap_or(l).chars().take(240).collect()
}

/// Looks in PATH, then in the usual install places: apps started from the
/// desktop (especially on macOS) don't get the shell's PATH.
pub fn find_ngrok() -> Option<PathBuf> {
    let name = if cfg!(windows) { "ngrok.exe" } else { "ngrok" };
    let mut dirs: Vec<PathBuf> =
        std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            dirs.push(local.join("Microsoft/WindowsApps"));
            dirs.push(local.join("Microsoft/WinGet/Links"));
        }
        dirs.push("C:/ProgramData/chocolatey/bin".into());
    } else {
        dirs.extend(["/usr/local/bin", "/opt/homebrew/bin", "/snap/bin", "/usr/bin"].map(PathBuf::from));
        if let Some(home) = dirs::home_dir() {
            dirs.push(home.join(".local/bin"));
            dirs.push(home.join("bin"));
        }
    }
    // `symlink_metadata`: Windows Store aliases can't be opened with `metadata`.
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.symlink_metadata().is_ok_and(|m| !m.is_dir()))
}

/// Accepts the bare token or the whole `ngrok config add-authtoken …` command.
pub fn clean_token(input: &str) -> Option<String> {
    let t = input.split_whitespace().last()?.trim_matches(['"', '\'']);
    (t.len() >= 20 && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).then(|| t.to_string())
}

/// "https://Name.ngrok.app/" → "name.ngrok.app"; empty → `None`.
pub fn clean_domain(input: &str) -> Option<String> {
    let d = input.trim().trim_start_matches("https://").split('/').next()?.to_ascii_lowercase();
    (d.contains('.') && d.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')).then_some(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Captured from ngrok 3.39 without an account.
    const NO_TOKEN: &str = r#"{"t":"2026-12-22T11:25:10+0200","lvl":"eror","msg":"session closing","obj":"tunnels.session","err":"authentication failed: This ngrok session is not authenticated. ngrok requires an account and a valid credential to start a session.\n\nSign up for an account: https://dashboard.ngrok.com/signup\r\n\r\nERR_NGROK_4018\r\n"}"#;
    const STARTED: &str = r#"{"t":"2026-12-22T11:25:10+0200","lvl":"info","msg":"started tunnel","obj":"tunnels","name":"command_line","addr":"http://127.0.0.1:4000","url":"https://my-name.ngrok-free.app"}"#;

    #[test]
    fn reads_ngrok_log_lines() {
        assert_eq!(parse_line(STARTED), Some(Event::Started("my-name.ngrok-free.app".into())));
        assert_eq!(parse_line("not json"), None);
        assert_eq!(parse_line(r#"{"lvl":"info","msg":"no configuration paths supplied"}"#), None);
        assert_eq!(parse_line(r#"{"lvl":"eror","msg":"x","obj":"join","err":"one connection failed"}"#), None);
        let Some(Event::Error(e)) = parse_line(NO_TOKEN) else { panic!() };
        assert_eq!(classify(&e), Some(Problem::NeedsToken));
        assert!(first_line(&e).starts_with("This ngrok session"));
    }

    #[test]
    fn network_errors_are_retried_and_account_errors_are_not() {
        assert_eq!(classify("failed to dial ngrok server: i/o timeout"), None);
        assert_eq!(classify("x\r\nERR_NGROK_107\r\n"), Some(Problem::BadToken));
        assert_eq!(classify("already online ERR_NGROK_334"), Some(Problem::AddressInUse));
        assert!(matches!(classify("suspended\nERR_NGROK_103"), Some(Problem::Other(m)) if m.contains("103")));
    }

    #[test]
    fn status_follows_a_reconnect() {
        let lost = r#"{"lvl":"eror","msg":"session closed, starting reconnect loop","obj":"tunnels.session","err":"read: connection reset"}"#;
        let back = r#"{"lvl":"info","msg":"client session established","obj":"tunnels.session"}"#;
        let seen = std::cell::RefCell::new(Vec::new());
        let log = [back, STARTED, lost, back].join("\n");
        let last = follow_log(log.as_bytes(), &|s| seen.borrow_mut().push(s));
        let online = TunnelStatus::Online { host: "my-name.ngrok-free.app".into() };
        assert_eq!(last, None);
        assert_eq!(
            seen.into_inner(),
            [online.clone(), TunnelStatus::Reconnecting { reason: "read: connection reset".into() }, online]
        );
    }

    #[test]
    fn cleans_pasted_input() {
        let t = "2abcDEFghiJKLmnoPQR_4tUvWxYz";
        assert_eq!(clean_token(&format!("ngrok config add-authtoken {t}\n")).as_deref(), Some(t));
        assert_eq!(clean_token("short"), None);
        assert_eq!(clean_token(""), None);
        assert_eq!(clean_domain("https://My-Name.ngrok.app/").as_deref(), Some("my-name.ngrok.app"));
        assert_eq!(clean_domain("  "), None);
        assert_eq!(clean_domain("a.b --config=x"), None);
    }
}
