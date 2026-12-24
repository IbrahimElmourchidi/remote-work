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
use tokio::task::JoinSet;
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;

/// The shown speed is the average over this window.
const RATE_WINDOW: Duration = Duration::from_secs(5);

/// Live byte counters of one connection.
pub struct Traffic {
    sent: AtomicU64,
    received: AtomicU64,
    since: Instant,
    /// (time, sent, received), oldest first; filled by `sample`.
    samples: Mutex<VecDeque<(Instant, u64, u64)>>,
    /// (sent, received) already added to the month by `take_new`.
    logged: Mutex<(u64, u64)>,
    /// Called when the connection is closed.
    closed: Mutex<Option<Box<dyn FnOnce(&Traffic) + Send>>>,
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
            closed: Mutex::new(None),
        })
    }

    /// For connections without a session, e.g. file transfers.
    pub fn when_closed(&self, f: impl FnOnce(&Traffic) + Send + 'static) {
        *self.closed.lock().unwrap() = Some(Box::new(f));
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

/// A TCP listener whose connections count their bytes. On the local network it
/// takes encrypted and plain connections on the same port: older phone apps
/// don't know about encryption.
pub struct CountingListener {
    tcp: TcpListener,
    tls: Option<TlsAcceptor>,
    /// Connections that are still saying hello.
    pending: JoinSet<Option<(PhoneStream, SocketAddr)>>,
}

const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PENDING: usize = 200;

impl CountingListener {
    pub fn new(tcp: TcpListener, tls: Option<TlsAcceptor>) -> Self {
        Self { tcp, tls, pending: JoinSet::new() }
    }
}

async fn hello(tcp: TcpStream, addr: SocketAddr, tls: TlsAcceptor) -> Option<(PhoneStream, SocketAddr)> {
    // Input, pings and sound are small messages: don't let Nagle hold them back.
    let _ = tcp.set_nodelay(true);
    let mut first = [0u8; 1];
    let encrypted = tcp.peek(&mut first).await.ok()? == 1 && first[0] == 0x16; // a TLS handshake
    let counted = CountedStream { inner: tcp, traffic: Traffic::new() };
    let stream = if encrypted {
        PhoneStream::Encrypted(Box::new(tls.accept(counted).await.ok()?))
    } else {
        PhoneStream::Plain(counted)
    };
    Some((stream, addr))
}

pub enum PhoneStream {
    Plain(CountedStream),
    Encrypted(Box<TlsStream<CountedStream>>),
}

impl PhoneStream {
    fn traffic(&self) -> &Arc<Traffic> {
        match self {
            Self::Plain(s) => &s.traffic,
            Self::Encrypted(s) => &s.get_ref().0.traffic,
        }
    }
}

pub struct CountedStream {
    inner: TcpStream,
    traffic: Arc<Traffic>,
}

impl Drop for CountedStream {
    fn drop(&mut self) {
        if let Some(f) = self.traffic.closed.lock().unwrap().take() {
            f(&self.traffic);
        }
    }
}

/// What handlers get through `ConnectInfo`.
#[derive(Clone)]
pub struct Conn {
    pub peer: SocketAddr,
    pub traffic: Arc<Traffic>,
    pub encrypted: bool,
}

impl Listener for CountingListener {
    type Io = PhoneStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            tokio::select! {
                (tcp, addr) = Listener::accept(&mut self.tcp) => {
                    let Some(tls) = &self.tls else {
                        let _ = tcp.set_nodelay(true);
                        return (PhoneStream::Plain(CountedStream { inner: tcp, traffic: Traffic::new() }), addr);
                    };
                    // Not one after the other: a silent connection would stop everyone.
                    if self.pending.len() < MAX_PENDING {
                        let hello = tokio::time::timeout(HELLO_TIMEOUT, hello(tcp, addr, tls.clone()));
                        self.pending.spawn(async { hello.await.ok().flatten() });
                    }
                }
                Some(done) = self.pending.join_next() => {
                    if let Ok(Some(ready)) = done {
                        return ready;
                    }
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

impl Connected<IncomingStream<'_, CountingListener>> for Conn {
    fn connect_info(s: IncomingStream<'_, CountingListener>) -> Self {
        let encrypted = matches!(s.io(), PhoneStream::Encrypted(_));
        Conn { peer: *s.remote_addr(), traffic: s.io().traffic().clone(), encrypted }
    }
}

/// Calls the same method on whichever stream it is.
macro_rules! either {
    ($self:ident, $s:ident => $call:expr) => {
        match $self.get_mut() {
            PhoneStream::Plain($s) => {
                let $s = Pin::new($s);
                $call
            }
            PhoneStream::Encrypted($s) => {
                let $s = Pin::new($s.as_mut());
                $call
            }
        }
    };
}

impl AsyncRead for PhoneStream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        either!(self, s => s.poll_read(cx, buf))
    }
}

impl AsyncWrite for PhoneStream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        either!(self, s => s.poll_write(cx, buf))
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        either!(self, s => s.poll_write_vectored(cx, bufs))
    }

    fn is_write_vectored(&self) -> bool {
        match self {
            Self::Plain(s) => s.is_write_vectored(),
            Self::Encrypted(s) => s.is_write_vectored(),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        either!(self, s => s.poll_flush(cx))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        either!(self, s => s.poll_shutdown(cx))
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
        let mut l = CountingListener::new(TcpListener::bind("127.0.0.1:0").await.unwrap(), None);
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
        let traffic = s.traffic().clone();
        let i = traffic.info();
        assert_eq!((i.sent, i.received), (300_000, 12_345));
        assert_eq!(traffic.take_new(), (300_000, 12_345));
        assert_eq!(traffic.take_new(), (0, 0));
        let (tx, rx) = std::sync::mpsc::channel();
        traffic.when_closed(move |t| tx.send(t.info().sent).unwrap());
        assert!(rx.try_recv().is_err());
        drop(s);
        assert_eq!(rx.try_recv(), Ok(300_000));
    }

    #[tokio::test]
    async fn encrypted_and_plain_on_one_port() {
        let dir = std::env::temp_dir().join(format!("rw-listen-{}", std::process::id()));
        let id = crate::tls::load_or_create(&dir).unwrap();
        let mut l = CountingListener::new(TcpListener::bind("127.0.0.1:0").await.unwrap(), Some(id.acceptor));
        let addr = Listener::local_addr(&l).unwrap();
        // Says nothing: must not keep the others waiting.
        let _silent = TcpStream::connect(addr).await.unwrap();

        let mut roots = rustls::RootCertStore::empty();
        roots.add(std::fs::read(dir.join("tls-cert.der")).unwrap().into()).unwrap();
        let config = rustls::ClientConfig::builder_with_provider(crate::tls::provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let client = tokio::spawn(async move {
            let tcp = TcpStream::connect(addr).await.unwrap();
            let name = "remote-work.local".try_into().unwrap();
            let mut c = tokio_rustls::TlsConnector::from(Arc::new(config)).connect(name, tcp).await.unwrap();
            c.write_all(b"secret").await.unwrap();
            let mut plain = TcpStream::connect(addr).await.unwrap();
            plain.write_all(b"opened").await.unwrap();
            c.read_u8().await.unwrap();
        });
        for (expect, encrypted) in [(b"secret", true), (b"opened", false)] {
            let (mut s, _) = l.accept().await;
            let mut buf = [0; 6];
            s.read_exact(&mut buf).await.unwrap();
            assert_eq!((&buf, matches!(s, PhoneStream::Encrypted(_))), (expect, encrypted));
            if encrypted {
                assert!(s.traffic().info().received > 6, "counts what is really sent");
                s.write_all(b"!").await.unwrap();
                s.flush().await.unwrap();
                tokio::spawn(async move { tokio::time::sleep(Duration::from_secs(2)).await; drop(s) });
            }
        }
        client.await.unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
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
