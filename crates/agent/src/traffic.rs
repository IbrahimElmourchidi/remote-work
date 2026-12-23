//! Data usage: counts real bytes at the socket for every connection, and
//! keeps a log of finished sessions with monthly totals.
//!
//! Counting below HTTP/WebSocket means nothing is missed (video, sound, mic,
//! control messages, framing). TCP/IP headers, and TLS when going through
//! ngrok, add a few percent on top.

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::extract::connect_info::Connected;
use axum::serve::{IncomingStream, Listener};
use protocol::TrafficInfo;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};

/// The shown speed is the average over this window.
const RATE_WINDOW: Duration = Duration::from_secs(5);

/// Live byte counters of one connection.
#[derive(Debug)]
pub struct Traffic {
    sent: AtomicU64,
    received: AtomicU64,
    since: Instant,
    /// (time, sent, received), oldest first; filled by `sample`.
    samples: Mutex<VecDeque<(Instant, u64, u64)>>,
    /// (sent, received) already added to the month by `take_new`.
    logged: Mutex<(u64, u64)>,
}

impl Traffic {
    fn new() -> Arc<Self> {
        let since = Instant::now();
        Arc::new(Self {
            sent: AtomicU64::new(0),
            received: AtomicU64::new(0),
            since,
            samples: Mutex::new(VecDeque::from([(since, 0, 0)])),
            logged: Mutex::new((0, 0)),
        })
    }

    /// Bytes (sent, received) since the last call.
    pub fn take_new(&self) -> (u64, u64) {
        let now = (self.sent.load(Ordering::Relaxed), self.received.load(Ordering::Relaxed));
        let old = std::mem::replace(&mut *self.logged.lock().unwrap(), now);
        (now.0 - old.0, now.1 - old.1)
    }

    /// Records a point for the speed calculation; call about once a second.
    pub fn sample(&self) {
        self.sample_at(Instant::now());
    }

    fn sample_at(&self, now: Instant) {
        let mut s = self.samples.lock().unwrap();
        s.push_back((now, self.sent.load(Ordering::Relaxed), self.received.load(Ordering::Relaxed)));
        // Keep one point at or before the start of the window.
        while s.len() > 2 && now.duration_since(s[1].0) >= RATE_WINDOW {
            s.pop_front();
        }
    }

    pub fn info(&self) -> TrafficInfo {
        let (sent_per_sec, received_per_sec) = {
            let s = self.samples.lock().unwrap();
            let (a, b) = (s.front().unwrap(), s.back().unwrap());
            let ms = b.0.duration_since(a.0).as_millis().max(1) as u64;
            if s.len() < 2 { (0, 0) } else { ((b.1 - a.1) * 1000 / ms, (b.2 - a.2) * 1000 / ms) }
        };
        TrafficInfo {
            sent: self.sent.load(Ordering::Relaxed),
            received: self.received.load(Ordering::Relaxed),
            sent_per_sec,
            received_per_sec,
            seconds: self.since.elapsed().as_secs(),
        }
    }
}

// ---------------------------------------------------------------- counting listener

/// A TCP listener whose connections count their bytes.
pub struct CountingListener(pub TcpListener);

pub struct CountedStream {
    inner: TcpStream,
    traffic: Arc<Traffic>,
}

/// What handlers get through `ConnectInfo`.
#[derive(Clone)]
pub struct Conn {
    pub peer: SocketAddr,
    pub traffic: Arc<Traffic>,
}

impl Listener for CountingListener {
    type Io = CountedStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (inner, addr) = Listener::accept(&mut self.0).await;
        // Input, pings and sound are small messages: don't let Nagle hold them back.
        let _ = inner.set_nodelay(true);
        (CountedStream { inner, traffic: Traffic::new() }, addr)
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

impl Connected<IncomingStream<'_, CountingListener>> for Conn {
    fn connect_info(s: IncomingStream<'_, CountingListener>) -> Self {
        Conn { peer: *s.remote_addr(), traffic: s.io().traffic.clone() }
    }
}

impl AsyncRead for CountedStream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.inner).poll_read(cx, buf);
        self.traffic.received.fetch_add((buf.filled().len() - before) as u64, Ordering::Relaxed);
        r
    }
}

impl CountedStream {
    fn wrote(&self, r: Poll<io::Result<usize>>) -> Poll<io::Result<usize>> {
        if let Poll::Ready(Ok(n)) = &r {
            self.traffic.sent.fetch_add(*n as u64, Ordering::Relaxed);
        }
        r
    }
}

impl AsyncWrite for CountedStream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let r = Pin::new(&mut self.inner).poll_write(cx, buf);
        self.wrote(r)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let r = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        self.wrote(r)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

// ---------------------------------------------------------------- usage log

/// Data used by one remote-control session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionUsage {
    pub id: u64,
    pub phone: String,
    /// Unix seconds.
    pub started: u64,
    pub seconds: u64,
    pub sent: u64,
    pub received: u64,
    /// Went through the internet tunnel (counts against the ngrok quota).
    pub internet: bool,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct MonthUsage {
    pub sent: u64,
    pub received: u64,
    /// The part of `sent` / `received` that went through the internet tunnel.
    pub internet_sent: u64,
    pub internet_received: u64,
}

const MAX_SESSIONS: usize = 200;

/// Persisted next to the settings as `usage.json`.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct UsageLog {
    /// Oldest first.
    #[serde(default)]
    pub sessions: Vec<SessionUsage>,
    /// Keyed "YYYY-MM" (UTC).
    #[serde(default)]
    pub months: BTreeMap<String, MonthUsage>,
}

impl UsageLog {
    fn path() -> anyhow::Result<PathBuf> {
        Ok(crate::config::Config::path()?.with_file_name("usage.json"))
    }

    pub fn load() -> Self {
        Self::path()
            .ok()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path()?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(self)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Inserts or updates a session; the month grows by what is new.
    pub fn record(&mut self, s: SessionUsage, now_secs: u64) {
        let old = self.sessions.iter().position(|o| o.id == s.id);
        let (had_sent, had_received) = old.map(|i| (self.sessions[i].sent, self.sessions[i].received)).unwrap_or((0, 0));
        let (sent, received) = (s.sent.saturating_sub(had_sent), s.received.saturating_sub(had_received));
        self.add(sent, received, s.internet, now_secs);
        match old {
            Some(i) => self.sessions[i] = s,
            None => self.sessions.push(s),
        }
        if self.sessions.len() > MAX_SESSIONS {
            self.sessions.drain(..self.sessions.len() - MAX_SESSIONS);
        }
    }

    /// Counts data in the month only, e.g. of phones waiting for messages.
    pub fn add(&mut self, sent: u64, received: u64, internet: bool, now_secs: u64) {
        let m = self.months.entry(month_key(now_secs)).or_default();
        m.sent += sent;
        m.received += received;
        if internet {
            m.internet_sent += sent;
            m.internet_received += received;
        }
    }

    pub fn this_month(&self) -> MonthUsage {
        self.months.get(&month_key(crate::config::now_secs())).copied().unwrap_or_default()
    }
}

fn month_key(secs: u64) -> String {
    let (y, m, _) = crate::recorder::civil_date(secs as i64);
    format!("{y:04}-{m:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn counts_exactly_what_crosses_the_socket() {
        let mut l = CountingListener(TcpListener::bind("127.0.0.1:0").await.unwrap());
        let addr = Listener::local_addr(&l).unwrap();
        let client = tokio::spawn(async move {
            let mut c = TcpStream::connect(addr).await.unwrap();
            c.write_all(&[7u8; 12_345]).await.unwrap();
            let mut got = vec![0u8; 300_000];
            c.read_exact(&mut got).await.unwrap();
        });
        let (mut s, _) = l.accept().await;
        let mut buf = vec![0u8; 12_345];
        s.read_exact(&mut buf).await.unwrap();
        s.write_all(&vec![1u8; 300_000]).await.unwrap();
        client.await.unwrap();
        let i = s.traffic.info();
        assert_eq!((i.sent, i.received), (300_000, 12_345));
        assert_eq!(s.traffic.take_new(), (300_000, 12_345));
        assert_eq!(s.traffic.take_new(), (0, 0));
    }

    #[test]
    fn speed_uses_only_the_recent_window() {
        let t = Traffic::new();
        for s in 1..=20u64 {
            // 1000 B/s for ten seconds, then 4000 B/s.
            t.sent.fetch_add(if s <= 10 { 1000 } else { 4000 }, Ordering::Relaxed);
            t.sample_at(t.since + Duration::from_secs(s));
        }
        assert_eq!(t.info().sent_per_sec, 4000);
    }

    #[test]
    fn months_grow_by_the_difference() {
        let mut log = UsageLog::default();
        let mut s = SessionUsage {
            id: 1, phone: "p".into(), started: 0, seconds: 1, sent: 100, received: 10, internet: true,
        };
        let dec = 1_797_000_000; // 2026-12-11
        let jan = dec + 31 * 86_400;
        log.record(s.clone(), dec);
        s.sent = 250;
        log.record(s.clone(), dec);
        s.sent = 300;
        log.record(s.clone(), jan);
        s.id = 2;
        s.internet = false;
        log.record(s, jan);
        assert_eq!(log.sessions.len(), 2);
        assert_eq!((log.months["2026-12"].sent, log.months["2026-12"].received), (250, 10));
        assert_eq!((log.months["2027-01"].sent, log.months["2027-01"].internet_sent), (350, 50));
    }
}
