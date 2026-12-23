//! Reaches this computer from outside the home network through a tunnel
//! service, by running its program and following its log:
//!
//! * ngrok (`ngrok http …`): needs a free account. Every account has one fixed
//!   domain that is used automatically, so the address the phone saves keeps
//!   working. The free plan stops at 1 GB of data a month.
//! * Cloudflare quick tunnels (`cloudflared tunnel --url …`): no account, but
//!   the address is new every time the program starts.
//!
//! A program that is missing, or too old for the service, is downloaded first
//! (see `installer`).
//!
//! The tunnel never points at the LAN port: it gets its own loopback listener
//! that serves only `/ws` (see `server::internet_router`), because everything
//! arriving through it looks like it comes from this computer.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Which service carries the connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    #[default]
    Ngrok,
    Cloudflare,
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Provider::Ngrok => "ngrok",
            Provider::Cloudflare => "cloudflared",
        }
    }

    pub fn download_url(self) -> &'static str {
        match self {
            Provider::Ngrok => "https://ngrok.com/download",
            Provider::Cloudflare => "https://developers.cloudflare.com/tunnel/downloads/",
        }
    }
}

pub const TOKEN_URL: &str = "https://dashboard.ngrok.com/get-started/your-authtoken";
pub const USAGE_URL: &str = "https://dashboard.ngrok.com/usage";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelStatus {
    Off,
    /// Downloading the service's program.
    Installing { percent: u8 },
    Starting,
    Online { host: String },
    /// Lost the connection to the service; retrying on its own.
    Reconnecting { reason: String },
    /// Needs the user to do something; not retried.
    Failed(Problem),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// The program is missing and could not be installed.
    NotInstalled(Provider, String),
    NeedsToken,
    BadToken,
    AddressInUse,
    Other(String),
}

impl Problem {
    pub fn message(&self) -> String {
        match self {
            Problem::NotInstalled(p, why) => format!("Could not install {}. {why}", p.name()),
            Problem::NeedsToken => "Paste your ngrok authtoken below (a free account is enough).".into(),
            Problem::BadToken => "ngrok did not accept this authtoken. Copy it again from your ngrok dashboard.".into(),
            Problem::AddressInUse => "Your ngrok address is already in use by another ngrok program, on this \
                                      computer or another one with the same account. Close it, then try again."
                .into(),
            Problem::Other(e) => e.clone(),
        }
    }
}

/// A running tunnel; dropping it stops its program.
pub struct Tunnel {
    /// Closing this channel tells the thread to stop.
    stop: Option<mpsc::Sender<()>>,
    child: Arc<Mutex<Option<Child>>>,
    /// Using the internet, which can take a while to notice that it should stop.
    busy: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

pub struct Options {
    pub provider: Provider,
    /// Loopback port to expose.
    pub port: u16,
    /// ngrok only. `None` = use the token already saved in ngrok's own settings.
    pub authtoken: Option<String>,
    /// ngrok only. `None` = the account's own fixed domain.
    pub domain: Option<String>,
}

impl Tunnel {
    pub fn start(opts: Options, on_status: impl Fn(TunnelStatus) + Send + 'static) -> Self {
        let (stop, stopped) = mpsc::channel();
        let child = Arc::new(Mutex::new(None));
        let slot = child.clone();
        let busy = Arc::new(AtomicBool::new(false));
        let flag = busy.clone();
        let thread = std::thread::Builder::new()
            .name("tunnel".into())
            .spawn(move || supervise(opts, slot, flag, stopped, on_status))
            .expect("spawn tunnel thread");
        Self { stop: Some(stop), child, busy, thread: Some(thread) }
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(c) = self.child.lock().unwrap().as_mut() {
            let _ = c.kill();
        }
        if let Some(t) = self.thread.take()
            && !self.busy.load(Ordering::SeqCst)
        {
            let _ = t.join();
        }
    }
}

/// Keeps the program running until stopped or a problem only the user can solve.
fn supervise(
    opts: Options,
    slot: Arc<Mutex<Option<Child>>>,
    busy: Arc<AtomicBool>,
    stopped: mpsc::Receiver<()>,
    on_status: impl Fn(TunnelStatus),
) {
    let is_stopped = || !matches!(stopped.try_recv(), Err(mpsc::TryRecvError::Empty));
    let mut delay = Duration::from_secs(2);
    let mut outdated = false;
    let mut updated = false;
    loop {
        let found = find_program(opts.provider.name()).filter(|_| !outdated);
        let exe = match found {
            Some(exe) => exe,
            None => {
                busy.store(true, Ordering::SeqCst);
                let result = crate::installer::install(opts.provider, |percent| {
                    let go_on = !is_stopped();
                    if go_on {
                        on_status(TunnelStatus::Installing { percent });
                    }
                    go_on
                });
                if is_stopped() {
                    return; // nobody waits for this thread any more
                }
                busy.store(false, Ordering::SeqCst);
                updated |= outdated;
                outdated = false;
                match result {
                    Ok(exe) => exe,
                    Err(e) => {
                        on_status(TunnelStatus::Failed(Problem::NotInstalled(opts.provider, e)));
                        return;
                    }
                }
            }
        };
        on_status(TunnelStatus::Starting);
        let started = Instant::now();
        let last_error = match spawn_tied(&mut command(&exe, &opts)) {
            Ok(mut c) => {
                let log: Box<dyn std::io::Read> = match opts.provider {
                    Provider::Ngrok => Box::new(c.stdout.take().expect("piped stdout")),
                    Provider::Cloudflare => Box::new(c.stderr.take().expect("piped stderr")),
                };
                {
                    // Under the lock, so `drop` either sees the child or we see the stop.
                    let mut s = slot.lock().unwrap();
                    if is_stopped() {
                        let _ = c.kill();
                    }
                    *s = Some(c);
                }
                let error = follow_log(BufReader::new(log), opts.provider, &on_status, &|host| {
                    busy.store(true, Ordering::SeqCst);
                    let ended = || match slot.lock().unwrap().as_mut() {
                        Some(c) => !matches!(c.try_wait(), Ok(None)),
                        None => true,
                    };
                    let answers = wait_until_reachable(host, &on_status, || is_stopped() || ended());
                    if !is_stopped() {
                        busy.store(false, Ordering::SeqCst);
                    }
                    answers
                });
                if let Some(mut c) = slot.lock().unwrap().take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                error
            }
            Err(e) => Some(format!("Could not start {}: {e}", opts.provider.name())),
        };
        if is_stopped() {
            return;
        }
        let reason = last_error.unwrap_or_else(|| format!("{} stopped unexpectedly.", opts.provider.name()));
        tracing::warn!("{}: {reason}", opts.provider.name());
        if reason.contains("ERR_NGROK_121") && !updated {
            outdated = true; // get our own, current copy
            continue;
        }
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
    let local = format!("http://127.0.0.1:{}", opts.port);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    match opts.provider {
        Provider::Ngrok => {
            // `inspect` would keep copies of the traffic in ngrok's local web page.
            cmd.arg("http").arg(local).args(["--inspect=false", "--log=stdout", "--log-format=json"]);
            if let Some(d) = &opts.domain {
                cmd.arg(format!("--url=https://{d}"));
            }
            if let Some(t) = &opts.authtoken {
                // Through the environment: arguments are visible to every local user.
                cmd.env("NGROK_AUTHTOKEN", t);
            }
            cmd.stdout(Stdio::piped());
        }
        Provider::Cloudflare => {
            cmd.args(["tunnel", "--no-autoupdate", "--url"]).arg(local);
            cmd.stderr(Stdio::piped());
        }
    }
    crate::installer::hide_console(&mut cmd);
    cmd
}

/// Starts a program that ends together with this one, even when this one is killed
/// or crashes. A tunnel left behind would keep the internet address busy.
/// (macOS has nothing like it; and Linux ignores it for ngrok's snap package.)
fn spawn_tied(cmd: &mut Command) -> std::io::Result<Child> {
    #[cfg(target_os = "linux")]
    unsafe {
        use std::os::unix::process::CommandExt;
        // The signal comes when the thread that calls this ends; ours waits for the program.
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let child = cmd.spawn()?;
    #[cfg(windows)]
    if let Err(e) = tie(&child) {
        tracing::warn!("the tunnel program will not notice a crash: {e}");
    }
    Ok(child)
}

/// Puts the program in a job that Windows ends when our last handle to it closes.
#[cfg(windows)]
fn tie(child: &Child) -> windows::core::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::*;
    // Kept open until we end; as a number, because handles are not `Sync`.
    static JOB: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    unsafe {
        let job = match JOB.get() {
            Some(j) => HANDLE(*j as *mut _),
            None => {
                let job = CreateJobObjectW(None, None)?;
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let size = size_of_val(&info) as u32;
                SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as *const _, size)?;
                HANDLE(*JOB.get_or_init(|| job.0 as usize) as *mut _)
            }
        };
        AssignProcessToJobObject(job, HANDLE(child.as_raw_handle()))
    }
}

/// Cloudflare gives out a new address each time and needs a while to publish it;
/// until then phones can't find it. Saying "online" before that would be a lie
/// that is only noticed away from home.
fn wait_until_reachable(host: &str, on_status: &impl Fn(TunnelStatus), give_up: impl Fn() -> bool) -> bool {
    let web = crate::installer::web_client(Duration::from_secs(10));
    let started = Instant::now();
    while !give_up() && started.elapsed() < Duration::from_secs(300) {
        // Our server answers "not a WebSocket request" (4xx); 5xx comes from Cloudflare.
        let answer = web.get(format!("https://{host}/ws")).config().http_status_as_error(false).build().call();
        if give_up() {
            return false; // the status is not ours to change any more
        }
        if answer.is_ok_and(|r| r.status().as_u16() < 500) {
            return true;
        }
        if started.elapsed() > Duration::from_secs(20) {
            let reason = "Cloudflare has not published the address yet. This can take a few minutes.";
            on_status(TunnelStatus::Reconnecting { reason: reason.into() });
        }
        for _ in 0..25 {
            if give_up() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    false
}

/// Reads the log until the program exits; returns the last error it reported.
/// `reachable` is asked once about a new Cloudflare address.
fn follow_log(
    log: impl BufRead,
    provider: Provider,
    on_status: &impl Fn(TunnelStatus),
    reachable: &impl Fn(&str) -> bool,
) -> Option<String> {
    let mut last_error = None;
    let mut checked = false;
    let mut host: Option<String> = None;
    for line in log.lines().map_while(Result::ok) {
        let event = match provider {
            Provider::Ngrok => parse_ngrok(&line),
            Provider::Cloudflare => parse_cloudflared(&line),
        };
        match event {
            // cloudflared names the address before the tunnel is up.
            Some(Event::Address(h)) => host = Some(h),
            Some(Event::Started(h)) => {
                tracing::info!("reachable from the internet at https://{h}");
                last_error = None;
                host = Some(h.clone());
                on_status(TunnelStatus::Online { host: h });
            }
            // Back after a network change: same address as before.
            Some(Event::Connected) => {
                if let Some(h) = &host {
                    if provider == Provider::Cloudflare && !checked {
                        if !reachable(h) {
                            return Some("Cloudflare did not publish the address.".into());
                        }
                        checked = true;
                        tracing::info!("reachable from the internet at https://{h}");
                    }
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
    Address(String),
    Started(String),
    Connected,
    Error(String),
}

fn parse_ngrok(line: &str) -> Option<Event> {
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

/// Lines look like `2026-12-22T10:00:00Z INF Registered tunnel connection connIndex=0 …`;
/// the address stands alone in a box drawn with `|`.
fn parse_cloudflared(line: &str) -> Option<Event> {
    if line.contains("Registered tunnel connection") {
        return Some(Event::Connected);
    }
    let address = line
        .split(|c: char| c.is_whitespace() || c == '|')
        .filter_map(host_of)
        .find(|h| h.ends_with(".trycloudflare.com") && h != "api.trycloudflare.com");
    if let Some(h) = address {
        return Some(Event::Address(h));
    }
    if let Some((_, e)) = line.split_once(" ERR ") {
        return Some(Event::Error(e.trim().to_string()));
    }
    // Errors that end the program are printed without a level.
    line.trim_start().starts_with("failed to ").then(|| Event::Error(line.trim().to_string()))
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

/// Looks for our own copy, then in PATH, then in the usual install places: apps
/// started from the desktop (especially on macOS) don't get the shell's PATH.
fn find_program(name: &str) -> Option<PathBuf> {
    let name = crate::installer::exe_name(name);
    let mut dirs: Vec<PathBuf> = crate::installer::bin_dir().into_iter().collect();
    if let Some(p) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&p));
    }
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            dirs.push(local.join("Microsoft/WindowsApps"));
            dirs.push(local.join("Microsoft/WinGet/Links"));
        }
        dirs.push("C:/ProgramData/chocolatey/bin".into());
        dirs.push("C:/Program Files (x86)/cloudflared".into());
        dirs.push("C:/Program Files/cloudflared".into());
    } else {
        dirs.extend(["/usr/local/bin", "/opt/homebrew/bin", "/snap/bin", "/usr/bin"].map(PathBuf::from));
        if let Some(home) = dirs::home_dir() {
            dirs.push(home.join(".local/bin"));
            dirs.push(home.join("bin"));
        }
    }
    // `symlink_metadata`: Windows Store aliases can't be opened with `metadata`.
    dirs.into_iter().map(|d| d.join(&name)).find(|p| p.symlink_metadata().is_ok_and(|m| !m.is_dir()))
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

    // Captured from ngrok 3.39.
    const NO_TOKEN: &str = r#"{"t":"2026-12-22T11:25:10+0200","lvl":"eror","msg":"session closing","obj":"tunnels.session","err":"authentication failed: This ngrok session is not authenticated. ngrok requires an account and a valid credential to start a session.\n\nSign up for an account: https://dashboard.ngrok.com/signup\r\n\r\nERR_NGROK_4018\r\n"}"#;
    const STARTED: &str = r#"{"t":"2026-12-22T11:25:10+0200","lvl":"info","msg":"started tunnel","obj":"tunnels","name":"command_line","addr":{"Scheme":"http","Opaque":"","User":null,"Host":"127.0.0.1:4000","Path":""},"url":"https://my-name.ngrok-free.app"}"#;

    #[test]
    fn reads_ngrok_log_lines() {
        assert_eq!(parse_ngrok(STARTED), Some(Event::Started("my-name.ngrok-free.app".into())));
        assert_eq!(parse_ngrok("not json"), None);
        assert_eq!(parse_ngrok(r#"{"lvl":"info","msg":"no configuration paths supplied"}"#), None);
        assert_eq!(parse_ngrok(r#"{"lvl":"eror","msg":"x","obj":"join","err":"one connection failed"}"#), None);
        let Some(Event::Error(e)) = parse_ngrok(NO_TOKEN) else { panic!() };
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
        let last = follow_log(log.as_bytes(), Provider::Ngrok, &|s| seen.borrow_mut().push(s), &|_| panic!("only for Cloudflare"));
        let online = TunnelStatus::Online { host: "my-name.ngrok-free.app".into() };
        assert_eq!(last, None);
        assert_eq!(
            seen.into_inner(),
            [online.clone(), TunnelStatus::Reconnecting { reason: "read: connection reset".into() }, online]
        );
    }

    #[test]
    fn follows_cloudflared() {
        // Messages from the source of cloudflared 2026.12.2.
        let log = "\
2026-12-22T10:00:00Z INF Requesting new quick Tunnel on trycloudflare.com...
2026-12-22T10:00:01Z INF |  Your quick Tunnel has been created! Visit it at:  |
2026-12-22T10:00:01Z INF |  https://some-random-words.trycloudflare.com       |
2026-12-22T10:00:02Z INF Registered tunnel connection connIndex=0 location=cai01 protocol=quic
2026-12-22T10:05:00Z ERR Serve tunnel error error=\"timeout: no recent network activity\" connIndex=0
2026-12-22T10:05:03Z INF Registered tunnel connection connIndex=0 location=cai01 protocol=quic";
        let seen = std::cell::RefCell::new(Vec::new());
        let asked = std::cell::Cell::new(0);
        let reachable = |h: &str| {
            assert_eq!(h, "some-random-words.trycloudflare.com");
            asked.set(asked.get() + 1);
            true
        };
        let last = follow_log(log.as_bytes(), Provider::Cloudflare, &|s| seen.borrow_mut().push(s), &reachable);
        assert_eq!(asked.get(), 1);
        // Not published: never shown as online.
        let last_unpublished = follow_log(log.as_bytes(), Provider::Cloudflare, &|s| panic!("{s:?}"), &|_| false);
        assert!(last_unpublished.is_some_and(|e| e.contains("did not publish")));
        let seen = seen.into_inner();
        let online = TunnelStatus::Online { host: "some-random-words.trycloudflare.com".into() };
        assert_eq!(last, None);
        assert_eq!(seen.len(), 3);
        assert_eq!((&seen[0], &seen[2]), (&online, &online));
        assert!(matches!(&seen[1], TunnelStatus::Reconnecting { reason } if reason.starts_with("Serve tunnel error")));

        let e = "failed to request quick Tunnel: Post \"https://api.trycloudflare.com/tunnel\": no such host";
        assert!(matches!(parse_cloudflared(e), Some(Event::Error(_))));
        assert_eq!(classify(e), None);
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
