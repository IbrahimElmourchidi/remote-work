//! State shared by the server, the UI and the diagnostics.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use std::collections::VecDeque;

use protocol::{DeviceInfo, Notification};
use tokio::sync::broadcast;

use crate::config::Config;
use crate::input::InputTx;

const MAX_PIN_FAILURES: u32 = 5;
const MAX_STORED_NOTIFICATIONS: usize = 100;
const FIXED_PIN_LOCKOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub id: u64,
    pub name: String,
    /// Messages-only connection (the phone listening in the background).
    pub listener: bool,
    pub peer: SocketAddr,
    pub since: SystemTime,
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
    /// Too many wrong attempts against a fixed PIN.
    Locked,
}

pub struct AppState {
    pub config: Mutex<Config>,
    random_pin: Mutex<String>,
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
    pub notify_tx: broadcast::Sender<Notification>,
}

impl AppState {
    pub fn new(config: Config, input: InputTx) -> Arc<Self> {
        Arc::new(Self {
            config: Mutex::new(config),
            random_pin: Mutex::new(new_pin()),
            pin_failures: AtomicU32::new(0),
            locked_until: Mutex::new(None),
            input: Mutex::new(input),
            sessions: Mutex::new(Vec::new()),
            next_session: AtomicU64::new(1),
            last_lan_contact: Mutex::new(None),
            mics: Mutex::new(Vec::new()),
            last_recording: Mutex::new(None),
            notifications: Mutex::new(VecDeque::new()),
            notify_tx: broadcast::channel(64).0,
        })
    }

    pub fn device_info(&self) -> DeviceInfo {
        let c = self.config.lock().unwrap();
        DeviceInfo {
            device_id: c.device_id.clone(),
            name: c.name.clone(),
            os: std::env::consts::OS.into(),
            protocol: protocol::PROTOCOL_VERSION,
        }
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
                drop(locked);
                self.regenerate_pin();
                tracing::warn!("too many wrong PINs; generated a new PIN");
            }
        }
        PinCheck::Wrong
    }

    /// Called after a successful pairing: a random PIN is single use.
    pub fn pin_used(&self) {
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

    pub fn add_session(self: &Arc<Self>, name: String, peer: SocketAddr, listener: bool) -> SessionGuard {
        let id = self.next_session.fetch_add(1, Ordering::Relaxed);
        self.sessions.lock().unwrap().push(SessionInfo { id, name, peer, listener, since: SystemTime::now() });
        SessionGuard { state: self.clone(), id }
    }

    // ------------------------------------------------------------ messages

    /// Stores a message and delivers it to every listening phone.
    /// Returns it and how many phones are listening right now.
    pub fn notify(&self, title: &str, body: &str, tag: Option<String>) -> (Notification, usize) {
        let mut list = self.notifications.lock().unwrap();
        let now_ms = SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        // Time-based ids stay increasing across agent restarts.
        let id = now_ms.max(list.back().map(|n| n.id + 1).unwrap_or(0));
        let n = Notification {
            id,
            title: title.chars().take(200).collect(),
            body: body.chars().take(4000).collect(),
            tag,
            ts: now_ms,
        };
        list.push_back(n.clone());
        while list.len() > MAX_STORED_NOTIFICATIONS {
            list.pop_front();
        }
        drop(list);
        let listeners = self.notify_tx.send(n.clone()).unwrap_or(0);
        (n, listeners)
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

/// Removes the session from the list when the connection ends.
pub struct SessionGuard {
    state: Arc<AppState>,
    pub id: u64,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.state.sessions.lock().unwrap().retain(|s| s.id != self.id);
        self.state.mics.lock().unwrap().retain(|(id, _)| *id != self.id);
    }
}

pub fn new_pin() -> String {
    format!("{:06}", rand::random_range(0..1_000_000u32))
}

pub fn is_valid_pin(p: &str) -> bool {
    p.len() == 6 && p.chars().all(|c| c.is_ascii_digit())
}
