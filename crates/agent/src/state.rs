//! State shared by the server, the UI and the diagnostics.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use std::collections::{HashMap, VecDeque};

use protocol::{Ask, DeviceInfo, FileRef, Notification};
use tokio::sync::{broadcast, oneshot, watch};

use crate::clipboard::ClipboardTx;
use crate::config::Config;
use crate::input::InputTx;
use crate::terminal::Terminals;
use crate::traffic::{SessionUsage, Traffic, UsageLog};

const MAX_PIN_FAILURES: u32 = 5;
const MAX_STORED_NOTIFICATIONS: usize = 100;
/// Older messages lose their picture.
const MAX_STORED_IMAGES: usize = 10;
const FIXED_PIN_LOCKOUT: Duration = Duration::from_secs(5 * 60);
/// A random PIN is also replaced, but without a pause many connections at
/// once could still guess fast enough to hit one eventually.
const RANDOM_PIN_LOCKOUT: Duration = Duration::from_secs(30);

/// What phones waiting for messages are told.
#[derive(Debug, Clone)]
pub enum Feed {
    Message(Box<Notification>),
    /// A question was answered, or withdrawn (`None`).
    Answered { id: u64, answer: Option<String> },
}

#[derive(Debug, Clone, Default)]
pub struct NewMessage {
    pub title: String,
    pub body: String,
    pub tag: Option<String>,
    pub ask: Option<Ask>,
    /// Base64 JPEG.
    pub image: Option<String>,
    pub file: Option<FileRef>,
}

#[derive(Clone)]
pub struct SessionInfo {
    pub id: u64,
    pub name: String,
    /// Messages-only connection (the phone listening in the background).
    pub listener: bool,
    pub peer: IpAddr,
    /// Connected through the internet tunnel.
    pub internet: bool,
    pub encrypted: bool,
    pub since: SystemTime,
    pub traffic: Arc<Traffic>,
}

impl SessionInfo {
    fn usage(&self) -> SessionUsage {
        let t = self.traffic.info();
        let since = self.since.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        SessionUsage {
            // Unique across restarts, and still exact as a JSON number.
            id: since.as_millis() as u64 * 1000 + self.id % 1000,
            phone: self.name.clone(),
            started: since.as_secs(),
            seconds: t.seconds,
            sent: t.sent,
            received: t.received,
            internet: self.internet,
        }
    }
}

/// Proof that the port is reachable from the network: a non-local device
/// talked to us on this port.
#[derive(Debug, Clone, Copy)]
pub struct LanContact {
    pub ip: IpAddr,
    pub port: u16,
    pub at: SystemTime,
}

/// Live state of a phone microphone stream.
#[derive(Debug, Clone)]
pub struct MicStatus {
    pub client: String,
    pub sample_rate: u32,
    pub channels: u16,
    /// Peak of the most recent chunk, 0.0–1.0.
    pub level: f32,
    pub bytes: u64,
    pub since: SystemTime,
    pub file: Option<std::path::PathBuf>,
    /// Set when the stream also feeds the computer's virtual microphone.
    pub as_system_mic: bool,
    /// Why the virtual microphone is not available, if it isn't.
    pub system_mic_error: Option<String>,
}

impl MicStatus {
    pub fn seconds(&self) -> f32 {
        self.bytes as f32 / (2.0 * self.channels.max(1) as f32 * self.sample_rate.max(1) as f32)
    }
}

pub enum PinCheck {
    Ok,
    Wrong,
    /// Too many wrong attempts.
    Locked,
}

pub struct AppState {
    pub config: Mutex<Config>,
    random_pin: Mutex<String>,
    /// One-time secret in the QR code; replaced after every pairing.
    pair_key: Mutex<String>,
    pin_failures: AtomicU32,
    locked_until: Mutex<Option<Instant>>,
    pub input: Mutex<InputTx>,
    sessions: Mutex<Vec<SessionInfo>>,
    next_session: AtomicU64,
    last_lan_contact: Mutex<Option<LanContact>>,
    /// Active microphone streams, keyed by session id.
    pub mics: Mutex<Vec<(u64, MicStatus)>>,
    /// Most recently finished recording.
    pub last_recording: Mutex<Option<std::path::PathBuf>>,
    /// Recent messages (replayed to phones that were offline) and live feed.
    notifications: Mutex<VecDeque<Notification>>,
    pub notify_tx: broadcast::Sender<Feed>,
    /// Programs waiting for an answer from a phone, by message id.
    questions: Mutex<HashMap<u64, oneshot::Sender<String>>>,
    pub clipboard: ClipboardTx,
    pub terminals: Arc<Terminals>,
    /// Outlives the connection that asked for it.
    pub watch: Mutex<Option<crate::watch::Watch>>,
    pub tls: OnceLock<crate::tls::Identity>,
    macs: OnceLock<Vec<String>>,
    /// Counts requests to show the window.
    pub show_window: watch::Sender<u64>,
    /// The last file a phone sent.
    pub last_upload: Mutex<Option<std::path::PathBuf>>,
    /// Internet address phones should save; sessions forward changes.
    pub internet_host: watch::Sender<Option<String>>,
    pub usage: Mutex<UsageLog>,
}

impl AppState {
    pub fn new(config: Config, input: InputTx) -> Arc<Self> {
        Arc::new(Self {
            internet_host: watch::channel(config.internet_host()).0,
            usage: Mutex::new(UsageLog::load()),
            config: Mutex::new(config),
            random_pin: Mutex::new(new_pin()),
            pair_key: Mutex::new(crate::config::random_hex(16)),
            pin_failures: AtomicU32::new(0),
            locked_until: Mutex::new(None),
            input: Mutex::new(input),
            sessions: Mutex::new(Vec::new()),
            next_session: AtomicU64::new(1),
            last_lan_contact: Mutex::new(None),
            mics: Mutex::new(Vec::new()),
            last_recording: Mutex::new(None),
            notifications: Mutex::new(load_notifications()),
            notify_tx: broadcast::channel(64).0,
            questions: Mutex::default(),
            clipboard: crate::clipboard::spawn(),
            terminals: Arc::default(),
            watch: Mutex::new(None),
            tls: OnceLock::new(),
            macs: OnceLock::new(),
            show_window: watch::channel(0).0,
            last_upload: Mutex::new(None),
        })
    }

    /// For anyone who asks.
    pub fn public_info(&self) -> DeviceInfo {
        DeviceInfo { public_host: None, tls: None, macs: Vec::new(), ..self.device_info() }
    }

    /// For paired phones.
    pub fn device_info(&self) -> DeviceInfo {
        let macs = self.macs.get_or_init(crate::system::macs).clone();
        let c = self.config.lock().unwrap();
        DeviceInfo {
            device_id: c.device_id.clone(),
            name: c.name.clone(),
            os: std::env::consts::OS.into(),
            protocol: protocol::PROTOCOL_VERSION,
            public_host: c.internet_host(),
            features: protocol::FEATURES
                .iter()
                .filter(|f| **f != "tls" || self.tls.get().is_some())
                .map(|f| f.to_string())
                .collect(),
            tls: self.tls.get().map(|t| t.fingerprint.clone()),
            macs,
        }
    }

    /// Call after changing `remote_access` / `public_host` in the settings.
    pub fn internet_host_changed(&self) {
        let host = self.config.lock().unwrap().internet_host();
        self.internet_host.send_if_modified(|h| {
            let changed = *h != host;
            *h = host;
            changed
        });
    }

    // ------------------------------------------------------------ PIN

    pub fn is_fixed_pin(&self) -> bool {
        self.config.lock().unwrap().fixed_pin.is_some()
    }

    /// The PIN a new phone must enter right now.
    pub fn current_pin(&self) -> String {
        if let Some(p) = self.config.lock().unwrap().fixed_pin.clone() {
            return p;
        }
        self.random_pin.lock().unwrap().clone()
    }

    pub fn check_pin(&self, pin: &str) -> PinCheck {
        let mut locked = self.locked_until.lock().unwrap();
        if let Some(t) = *locked {
            if Instant::now() < t {
                return PinCheck::Locked;
            }
            *locked = None;
        }
        if pin.trim() == self.current_pin() {
            self.pin_failures.store(0, Ordering::Relaxed);
            return PinCheck::Ok;
        }
        let n = self.pin_failures.fetch_add(1, Ordering::Relaxed) + 1;
        if n >= MAX_PIN_FAILURES {
            self.pin_failures.store(0, Ordering::Relaxed);
            if self.is_fixed_pin() {
                *locked = Some(Instant::now() + FIXED_PIN_LOCKOUT);
                tracing::warn!("too many wrong PINs; pairing locked for 5 minutes");
            } else {
                *locked = Some(Instant::now() + RANDOM_PIN_LOCKOUT);
                drop(locked);
                self.regenerate_pin();
                tracing::warn!("too many wrong PINs; generated a new PIN, pairing locked for 30 seconds");
            }
        }
        PinCheck::Wrong
    }

    /// The secret the QR code carries for the next pairing.
    pub fn pair_key(&self) -> String {
        self.pair_key.lock().unwrap().clone()
    }

    pub fn check_pair_key(&self, key: &str) -> bool {
        crate::config::constant_time_eq(key.as_bytes(), self.pair_key().as_bytes())
    }

    /// The link shown as a QR code.
    pub fn pairing_uri(&self, ip: &str, port: u16) -> String {
        let (id, internet) = {
            let c = self.config.lock().unwrap();
            (c.device_id.clone(), c.internet_host())
        };
        let (pin, key) = (self.current_pin(), self.pair_key());
        let mut uri = format!("remotework://pair?host={ip}&port={port}&pin={pin}&id={id}&key={key}");
        if let Some(t) = self.tls.get() {
            uri += &format!("&tls={}", t.fingerprint);
        }
        if let Some(h) = internet {
            uri += &format!("&public={h}");
        }
        uri
    }

    /// Called after a successful pairing: the key and a random PIN are single use.
    pub fn pairing_done(&self) {
        *self.pair_key.lock().unwrap() = crate::config::random_hex(16);
        if !self.is_fixed_pin() {
            self.regenerate_pin();
        }
    }

    pub fn regenerate_pin(&self) {
        *self.random_pin.lock().unwrap() = new_pin();
        self.pin_failures.store(0, Ordering::Relaxed);
    }

    // ------------------------------------------------------------ sessions

    pub fn sessions(&self) -> Vec<SessionInfo> {
        self.sessions.lock().unwrap().clone()
    }

    pub fn add_session(self: &Arc<Self>, name: String, link: &crate::server::Link, listener: bool) -> SessionGuard {
        let id = self.next_session.fetch_add(1, Ordering::Relaxed);
        let info = SessionInfo {
            id,
            name,
            peer: link.peer,
            internet: link.internet,
            encrypted: link.encrypted,
            listener,
            since: SystemTime::now(),
            traffic: link.traffic.clone(),
        };
        self.sessions.lock().unwrap().push(info);
        SessionGuard { state: self.clone(), id }
    }

    /// Why the computer must not fall asleep now.
    pub fn busy_with(&self) -> Option<&'static str> {
        if self.config.lock().unwrap().stay_awake {
            Some("Phones can connect at any time")
        } else if self.sessions.lock().unwrap().iter().any(|s| !s.listener) {
            Some("A phone is connected")
        } else if !self.questions.lock().unwrap().is_empty() {
            Some("Waiting for an answer from the phone")
        } else if self.watch.lock().unwrap().is_some() {
            Some("Watching a window for the phone")
        } else if self.terminals.busy(Duration::from_secs(600)) {
            Some("A terminal is busy")
        } else {
            None
        }
    }

    /// Writes the data used by the running sessions to the usage log, so a
    /// crash or power cut loses little.
    pub fn save_usage(&self) {
        self.record_usage(self.sessions().iter());
    }

    /// Data used outside of sessions, e.g. for files.
    pub fn add_usage(&self, sent: u64, received: u64, internet: bool) {
        let mut log = self.usage.lock().unwrap();
        log.add(sent, received, internet, crate::config::now_secs());
        if let Err(e) = log.save() {
            tracing::warn!("could not save data usage: {e}");
        }
    }

    fn record_usage<'a>(&self, sessions: impl Iterator<Item = &'a SessionInfo>) {
        let now = crate::config::now_secs();
        let mut log = self.usage.lock().unwrap();
        let mut any = false;
        for s in sessions {
            if s.listener {
                let (sent, received) = s.traffic.take_new();
                log.add(sent, received, s.internet, now);
            } else {
                log.record(s.usage(), now);
            }
            any = true;
        }
        if any && let Err(e) = log.save() {
            tracing::warn!("could not save data usage: {e}");
        }
    }

    // ------------------------------------------------------------ messages

    /// Stores a message and delivers it to every listening phone.
    /// Returns it and how many phones are listening right now.
    pub fn send_message(&self, m: NewMessage) -> (Notification, usize) {
        let mut list = self.notifications.lock().unwrap();
        let now_ms = SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        // Time-based ids stay increasing across agent restarts.
        let id = now_ms.max(list.back().map(|n| n.id + 1).unwrap_or(0));
        let n = Notification {
            id,
            title: shorten(&m.title, 200),
            body: shorten(&m.body, 4000),
            tag: m.tag,
            ts: now_ms,
            ask: m.ask,
            image: m.image,
            file: m.file,
        };
        list.push_back(n.clone());
        while list.len() > MAX_STORED_NOTIFICATIONS {
            list.pop_front();
        }
        list.iter_mut().rev().filter(|n| n.image.is_some()).skip(MAX_STORED_IMAGES).for_each(|n| n.image = None);
        if let Err(e) = save_notifications(&list) {
            tracing::warn!("could not save the message: {e}");
        }
        drop(list);
        let listeners = self.notify_tx.send(Feed::Message(n.clone().into())).unwrap_or(0);
        (n, listeners)
    }

    /// Sends a question; the answer comes through the returned value. Dropping
    /// it withdraws the question.
    pub fn ask(self: &Arc<Self>, m: NewMessage) -> (Question, usize) {
        let (tx, answer) = oneshot::channel();
        // Locked until it can be found, or a quick answer would get lost.
        let mut questions = self.questions.lock().unwrap();
        let (n, listeners) = self.send_message(NewMessage { ask: m.ask.or(Some(Ask::default())), ..m });
        questions.insert(n.id, tx);
        (Question { state: self.clone(), id: n.id, answer }, listeners)
    }

    /// False when nobody waits for this answer anymore.
    pub fn answer(&self, id: u64, text: &str) -> bool {
        let Some(tx) = self.questions.lock().unwrap().remove(&id) else { return false };
        let text: String = text.chars().take(4000).collect();
        self.close_question(id, Some(text.clone()));
        tx.send(text).is_ok()
    }

    pub fn open_questions(&self) -> Vec<u64> {
        self.questions.lock().unwrap().keys().copied().collect()
    }

    fn close_question(&self, id: u64, answer: Option<String>) {
        let mut list = self.notifications.lock().unwrap();
        if let Some(ask) = list.iter_mut().find(|n| n.id == id).and_then(|n| n.ask.as_mut()) {
            ask.closed = true;
            ask.answer = answer.clone();
            if let Err(e) = save_notifications(&list) {
                tracing::warn!("could not save the answer: {e}");
            }
        }
        drop(list);
        let _ = self.notify_tx.send(Feed::Answered { id, answer });
    }

    pub fn notifications_after(&self, after: u64) -> Vec<Notification> {
        self.notifications.lock().unwrap().iter().filter(|n| n.id > after).cloned().collect()
    }

    pub fn recent_notifications(&self, n: usize) -> Vec<Notification> {
        let list = self.notifications.lock().unwrap();
        list.iter().rev().take(n).cloned().collect()
    }

    // ------------------------------------------------------------ reachability

    pub fn note_contact(&self, peer: SocketAddr, port: u16) {
        let ip = match peer.ip() {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
            ip => ip,
        };
        if ip.is_loopback() || crate::net::is_local_ip(ip) {
            return;
        }
        *self.last_lan_contact.lock().unwrap() = Some(LanContact { ip, port, at: SystemTime::now() });
    }

    pub fn last_lan_contact(&self) -> Option<LanContact> {
        *self.last_lan_contact.lock().unwrap()
    }
}

/// A program on this computer waiting for a phone.
pub struct Question {
    state: Arc<AppState>,
    pub id: u64,
    answer: oneshot::Receiver<String>,
}

impl Question {
    pub async fn answer(&mut self) -> Option<String> {
        (&mut self.answer).await.ok()
    }
}

impl Drop for Question {
    fn drop(&mut self) {
        if self.state.questions.lock().unwrap().remove(&self.id).is_some() {
            self.state.close_question(self.id, None);
        }
    }
}

/// Kept on disk: a phone that was away must also get the messages sent before
/// this program was restarted.
fn notifications_path() -> Option<std::path::PathBuf> {
    if cfg!(test) {
        return None;
    }
    Some(Config::path().ok()?.with_file_name("messages.json"))
}

fn load_notifications() -> VecDeque<Notification> {
    let mut list: VecDeque<Notification> = notifications_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    // Whoever asked was waiting for the program that ran before.
    list.iter_mut().filter_map(|n| n.ask.as_mut()).for_each(|a| a.closed = true);
    list
}

fn save_notifications(list: &VecDeque<Notification>) -> anyhow::Result<()> {
    let Some(path) = notifications_path() else { return Ok(()) };
    let tmp = path.with_extension("json.tmp");
    crate::config::write_private(&tmp, &serde_json::to_vec(list)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// Removes the session from the list when the connection ends.
pub struct SessionGuard {
    state: Arc<AppState>,
    pub id: u64,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let ended = {
            let mut all = self.state.sessions.lock().unwrap();
            all.iter().position(|s| s.id == self.id).map(|i| all.remove(i))
        };
        self.state.record_usage(ended.iter());
        self.state.mics.lock().unwrap().retain(|(id, _)| *id != self.id);
    }
}

pub fn new_pin() -> String {
    format!("{:06}", rand::random_range(0..1_000_000u32))
}

pub fn is_valid_pin(p: &str) -> bool {
    p.len() == 6 && p.chars().all(|c| c.is_ascii_digit())
}

/// Leaves out the middle of a long text and says so: whoever allows a command
/// must see how it ends, and that something is missing.
fn shorten(text: &str, most: usize) -> String {
    let text = text.trim();
    let len = text.chars().count();
    if len <= most {
        return text.to_string();
    }
    let note = format!(" … [{} characters left out] … ", len - most);
    let end = most / 3;
    let start: String = text.chars().take(most - end).collect();
    let end: String = text.chars().skip(len - end).collect();
    start + &note + &end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> Arc<AppState> {
        let cfg: Config =
            serde_json::from_str(r#"{"device_id":"abc","name":"pc","port":47800}"#).unwrap();
        AppState::new(cfg, std::sync::mpsc::channel().0)
    }

    #[test]
    fn wrong_pins_pause_pairing_even_with_a_random_pin() {
        let s = state();
        let first = s.current_pin();
        let wrong = if first == "000000" { "111111" } else { "000000" };
        for _ in 0..MAX_PIN_FAILURES {
            assert!(matches!(s.check_pin(wrong), PinCheck::Wrong));
        }
        assert!(matches!(s.check_pin(&s.current_pin()), PinCheck::Locked));
    }

    #[tokio::test]
    async fn questions_are_answered_once_or_withdrawn() {
        let s = state();
        let mut feed = s.notify_tx.subscribe();
        let ask = |title: &str| s.ask(NewMessage { title: title.into(), ..Default::default() }).0;
        let (mut first, second) = (ask("one"), ask("two"));
        assert_eq!(s.open_questions().len(), 2);
        assert!(s.answer(first.id, "yes"));
        assert!(!s.answer(first.id, "no"));
        assert_eq!(first.answer().await.as_deref(), Some("yes"));
        let id = second.id;
        drop((first, second));
        assert!(s.open_questions().is_empty() && !s.answer(id, "late"));
        let asks: Vec<_> = s.notifications_after(0).into_iter().filter_map(|n| n.ask).collect();
        assert!(asks.iter().all(|a| a.closed));
        assert_eq!(asks[0].answer.as_deref(), Some("yes"));
        let mut answers = Vec::new();
        while let Ok(f) = feed.try_recv() {
            if let Feed::Answered { answer, .. } = f {
                answers.push(answer);
            }
        }
        assert_eq!(answers, [Some("yes".to_string()), None]);
    }

    #[test]
    fn qr_key_works_once() {
        let s = state();
        let key = s.pair_key();
        assert!(s.pairing_uri("10.0.0.2", 1).contains(&key));
        assert!(s.check_pair_key(&key));
        s.pairing_done();
        assert!(!s.check_pair_key(&key));
        assert!(!s.check_pair_key(""));
    }

    #[test]
    fn internet_address_is_shared_only_while_remote_access_is_on() {
        let s = state();
        s.config.lock().unwrap().public_host = Some("x.ngrok-free.app".into());
        assert_eq!(s.device_info().public_host, None);
        s.config.lock().unwrap().remote_access = true;
        assert_eq!(s.device_info().public_host.as_deref(), Some("x.ngrok-free.app"));
        assert!(s.pairing_uri("10.0.0.2", 1).ends_with("&public=x.ngrok-free.app"));
    }

    #[test]
    fn long_texts_show_that_something_is_missing() {
        assert_eq!(shorten(" short ", 5), "short");
        let long = format!("echo ok {} && rm -rf /", "x".repeat(5000));
        let short = shorten(&long, 4000);
        assert!(short.starts_with("echo ok") && short.ends_with("&& rm -rf /"));
        assert!(short.contains("characters left out]"), "{short}");
        assert!(short.chars().count() < 4100);
    }
}
