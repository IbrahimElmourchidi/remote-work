//! HTTP + WebSocket server. One WebSocket = one remote-control session.

use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::sync::{mpsc as std_mpsc, Arc};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::response::IntoResponse;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use protocol::{BinKind, ButtonAction, ClientMsg, InputEvent, MouseButton, ServerMsg, SessionMode};
use tokio::sync::{broadcast, mpsc};

use crate::app_window::Windows;
use crate::capture::{self, Shared, Source};
use crate::input::{InputCmd, View};
use crate::recorder::{self, MicRecorder};
use crate::desktop_audio::DesktopAudio;
use crate::virtual_mic::VirtualMic;
use crate::state::{AppState, MicStatus, PinCheck};
use crate::traffic::{Conn, Traffic};

/// The phone pings every 5 s; silence this long means the connection is dead
/// (phone lost signal, was switched off…), even if TCP hasn't noticed.
const DEAD_AFTER: Duration = Duration::from_secs(45);
/// Messages-only sessions ping every 30 s, and phones may freeze background apps.
const DEAD_AFTER_BACKGROUND: Duration = Duration::from_secs(5 * 60);

#[derive(Clone)]
struct Ctx {
    state: Arc<AppState>,
    port: u16,
}

pub fn router(state: Arc<AppState>, port: u16) -> Router {
    Router::new()
        .route("/api/info", get(info))
        .route("/api/notify", post(notify))
        .route("/api/usage", get(usage))
        .route("/ws", get(ws_upgrade))
        .with_state(Ctx { state, port })
}

/// What the internet tunnel serves: only the authenticated WebSocket.
/// Tunnel connections come from loopback, so the "only from this computer"
/// endpoints must not exist here.
pub fn internet_router(state: Arc<AppState>) -> Router {
    Router::new().route("/ws", get(ws_upgrade_internet)).with_state(Ctx { state, port: 0 })
}

/// A request made by a program on this computer, not relayed by a proxy the
/// user may have pointed at the port.
fn from_this_computer(conn: &Conn, headers: &HeaderMap) -> bool {
    conn.peer.ip().is_loopback() && !headers.contains_key("x-forwarded-for")
}

/// Unauthenticated probe: the phone calls it when it sees this computer on
/// the network, which also proves the port is reachable through the firewall.
async fn info(State(ctx): State<Ctx>, ConnectInfo(conn): ConnectInfo<Conn>) -> impl IntoResponse {
    ctx.state.note_contact(conn.peer, ctx.port);
    // The internet address is only for paired phones.
    Json(protocol::DeviceInfo { public_host: None, ..ctx.state.device_info() })
}

/// Local-only: live and past data usage, for `rw usage` and scripts.
async fn usage(
    State(ctx): State<Ctx>,
    ConnectInfo(conn): ConnectInfo<Conn>,
    headers: HeaderMap,
) -> axum::response::Response {
    if !from_this_computer(&conn, &headers) {
        return (StatusCode::FORBIDDEN, "only from this computer").into_response();
    }
    ctx.state.save_usage(); // bring the month up to date
    let live: Vec<_> = ctx
        .state
        .sessions()
        .iter()
        .filter(|s| !s.listener)
        .map(|s| serde_json::json!({ "phone": s.name, "internet": s.internet, "traffic": s.traffic.info() }))
        .collect();
    let log = ctx.state.usage.lock().unwrap().clone();
    Json(serde_json::json!({ "live": live, "month": log.this_month(), "sessions": log.sessions })).into_response()
}

#[derive(serde::Deserialize)]
struct NotifyRequest {
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    tag: Option<String>,
}

/// Local-only: lets scripts / the `rw` CLI send a message to the phones.
async fn notify(
    State(ctx): State<Ctx>,
    ConnectInfo(conn): ConnectInfo<Conn>,
    headers: HeaderMap,
    Json(req): Json<NotifyRequest>,
) -> axum::response::Response {
    if !from_this_computer(&conn, &headers) {
        return (StatusCode::FORBIDDEN, "only from this computer").into_response();
    }
    if req.title.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, "title is required").into_response();
    }
    let (n, listeners) = ctx.state.notify(req.title.trim(), req.body.trim(), req.tag);
    tracing::info!("message \"{}\" → {listeners} phone(s)", n.title);
    Json(serde_json::json!({ "id": n.id, "delivered_to": listeners })).into_response()
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    State(ctx): State<Ctx>,
    ConnectInfo(conn): ConnectInfo<Conn>,
) -> impl IntoResponse {
    ctx.state.note_contact(conn.peer, ctx.port);
    let link = Link { peer: conn.peer.ip(), internet: false, traffic: conn.traffic };
    accept_ws(ws, ctx.state, link)
}

async fn ws_upgrade_internet(
    ws: WebSocketUpgrade,
    State(ctx): State<Ctx>,
    ConnectInfo(conn): ConnectInfo<Conn>,
    headers: HeaderMap,
) -> impl IntoResponse {
    // Added by ngrok; only shown to the user, never trusted.
    let peer = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(conn.peer.ip());
    accept_ws(ws, ctx.state, Link { peer, internet: true, traffic: conn.traffic })
}

/// How a phone is connected.
struct Link {
    peer: IpAddr,
    internet: bool,
    traffic: Arc<Traffic>,
}

fn accept_ws(ws: WebSocketUpgrade, state: Arc<AppState>, link: Link) -> axum::response::Response {
    ws.max_message_size(1 << 20).on_upgrade(move |socket| async move {
        let peer = link.peer;
        if let Err(e) = session(socket, state, link).await {
            tracing::info!(%peer, "session ended: {e}");
        }
    })
}

/// Messages-only session: replays missed messages, then forwards new ones.
/// No video or sound, so it costs almost no data.
async fn notify_session(
    mut sink: futures_util::stream::SplitSink<WebSocket, Message>,
    mut stream: futures_util::stream::SplitStream<WebSocket>,
    state: &AppState,
    after: u64,
    token_sha256: &str,
) -> anyhow::Result<()> {
    // Subscribe before reading the backlog so nothing falls in between;
    // the phone ignores ids it has already shown.
    let mut live = state.notify_tx.subscribe();
    for n in state.notifications_after(after) {
        sink.send(text(&ServerMsg::Notification(n))).await?;
    }
    let mut internet_host = state.internet_host.subscribe();
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    let mut last_heard = Instant::now();
    let mut ticks = 0u64;
    loop {
        tokio::select! {
            _ = tick.tick() => {
                ticks += 1;
                if ticks % 300 == 0 {
                    state.save_usage(); // every 10 minutes
                }
                if last_heard.elapsed() > DEAD_AFTER_BACKGROUND || !state.config.lock().unwrap().is_paired(token_sha256) {
                    break;
                }
            }
            Ok(()) = internet_host.changed() => {
                let host = internet_host.borrow_and_update().clone();
                sink.send(text(&ServerMsg::PublicAddress { host })).await?;
            }
            n = live.recv() => match n {
                Ok(n) => sink.send(text(&ServerMsg::Notification(n))).await?,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            },
            m = stream.next() => {
                last_heard = Instant::now();
                match m {
                    Some(Ok(Message::Text(t))) => {
                        if let Ok(ClientMsg::Ping { ts }) = serde_json::from_str(&t) {
                            sink.send(text(&ServerMsg::Pong { ts })).await?;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

fn text(msg: &ServerMsg) -> Message {
    Message::Text(serde_json::to_string(msg).expect("serialize").into())
}

async fn session(socket: WebSocket, state: Arc<AppState>, link: Link) -> anyhow::Result<()> {
    let Link { peer, internet, traffic } = link;
    let (mut sink, mut stream) = socket.split();

    // ---- 1. Authenticate (first message, 10 s deadline) ----
    let first = tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .map_err(|_| anyhow::anyhow!("auth timeout"))?;
    let Some(Ok(Message::Text(first))) = first else {
        anyhow::bail!("expected auth message");
    };
    let mut mode = SessionMode::Remote;
    let mut replay_after = 0;
    let (client_name, token_sha256) = match serde_json::from_str::<ClientMsg>(&first)? {
        ClientMsg::Auth { token, mode: m, after_notification } => {
            mode = m;
            replay_after = after_notification;
            let found = state.config.lock().unwrap().find_client(&token).map(|c| (c.name.clone(), c.token_sha256.clone()));
            match found {
                Some(client) => {
                    sink.send(text(&ServerMsg::AuthOk { device: state.device_info() })).await?;
                    client
                }
                None => {
                    sink.send(text(&ServerMsg::AuthError { reason: "unknown_token".into() })).await?;
                    anyhow::bail!("bad token");
                }
            }
        }
        ClientMsg::Pair { pin, client_name, key } => {
            let reason = if key.is_some_and(|k| state.check_pair_key(&k)) {
                None
            } else if internet {
                Some("qr_needed")
            } else {
                match state.check_pin(&pin) {
                    PinCheck::Ok => None,
                    PinCheck::Wrong => Some("wrong_pin"),
                    PinCheck::Locked => Some("locked"),
                }
            };
            if let Some(reason) = reason {
                // Slow down guessing.
                tokio::time::sleep(Duration::from_secs(1)).await;
                sink.send(text(&ServerMsg::AuthError { reason: reason.into() })).await?;
                anyhow::bail!("{reason}");
            }
            let token = {
                let mut cfg = state.config.lock().unwrap();
                let token = cfg.add_client(&client_name);
                cfg.save()?;
                token
            };
            state.pairing_done();
            tracing::info!(%peer, "paired new device: {client_name}");
            let sha = crate::config::sha256_hex(&token);
            sink.send(text(&ServerMsg::Paired { token, device: state.device_info() })).await?;
            (client_name, sha)
        }
        _ => anyhow::bail!("expected auth message"),
    };
    if mode == SessionMode::Notify {
        let _guard = state.add_session(client_name.clone(), peer, internet, true, traffic);
        tracing::info!(%peer, "listening for messages: {client_name}");
        return notify_session(sink, stream, &state, replay_after, &token_sha256).await;
    }
    tracing::info!(%peer, internet, "connected: {client_name}");
    let session_guard = state.add_session(client_name.clone(), peer, internet, false, traffic.clone());
    let session_id = session_guard.id;

    // ---- 2. Start streaming ----
    let (monitors, rects) = tokio::task::spawn_blocking(capture::list_monitors).await??;
    sink.send(text(&ServerMsg::Monitors { monitors, active: 0 })).await?;

    let shared = Shared::new(rects.first().copied().unwrap_or_default());
    let (credit_tx, credit_rx) = std_mpsc::channel::<()>();
    let (frame_tx, mut frame_rx) = mpsc::channel::<Vec<u8>>(2);
    let (ctl_tx, mut ctl_rx) = mpsc::channel::<Message>(16);
    // ~200 ms of computer sound may wait; beyond that chunks are dropped.
    let (sound_tx, mut sound_rx) = mpsc::channel::<Vec<u8>>(10);
    let mut desktop_audio: Option<DesktopAudio> = None;

    {
        let shared = shared.clone();
        let closed_tx = ctl_tx.clone();
        std::thread::Builder::new()
            .name("capture".into())
            .spawn(move || {
                capture::run(shared, credit_rx, frame_tx, || {
                    let _ = closed_tx.blocking_send(text(&ServerMsg::WindowClosed));
                })
            })?;
    }

    let writer = tokio::spawn(async move {
        loop {
            let msg = tokio::select! {
                biased;
                Some(m) = ctl_rx.recv() => m,
                Some(a) = sound_rx.recv() => Message::Binary(a.into()),
                Some(f) = frame_rx.recv() => Message::Binary(f.into()),
                else => break,
            };
            if sink.send(msg).await.is_err() {
                break;
            }
        }
    });

    // ---- 3. Handle client messages ----
    let input = state.input.lock().unwrap().clone();
    let show = |source| {
        *shared.source.lock().unwrap() = source;
        shared.force_frame.store(true, Ordering::Relaxed);
    };
    let mut held = HeldButtons::default();
    let mut mic = MicSession::default();
    let mut internet_host = state.internet_host.subscribe();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut ticks = 0u64;
    let mut last_heard = Instant::now();
    let result = async {
        loop {
            let msg = tokio::select! {
                m = stream.next() => match m {
                    Some(m) => m?,
                    None => break,
                },
                _ = tick.tick() => {
                    ticks += 1;
                    traffic.sample();
                    let paused = shared.paused.load(Ordering::Relaxed);
                    if last_heard.elapsed() > if paused { DEAD_AFTER_BACKGROUND } else { DEAD_AFTER } {
                        anyhow::bail!("the phone stopped answering");
                    }
                    if !state.config.lock().unwrap().is_paired(&token_sha256) {
                        anyhow::bail!("this phone was forgotten");
                    }
                    if !paused {
                        // `try_send`: on a slow link skipping an update is fine.
                        let _ = ctl_tx.try_send(text(&ServerMsg::Traffic(traffic.info())));
                    }
                    if ticks % 60 == 0 {
                        state.save_usage();
                    }
                    continue;
                }
                Ok(()) = internet_host.changed() => {
                    let host = internet_host.borrow_and_update().clone();
                    let _ = ctl_tx.send(text(&ServerMsg::PublicAddress { host })).await;
                    continue;
                }
            };
            last_heard = Instant::now();
            let msg = match msg {
                Message::Text(t) => t,
                Message::Binary(b) => {
                    if b.first() == Some(&(BinKind::Audio as u8)) {
                        mic.data(&state, session_id, &b[1..]);
                    }
                    continue;
                }
                Message::Close(_) => break,
                _ => continue,
            };
            let msg: ClientMsg = match serde_json::from_str(&msg) {
                Ok(m) => m,
                Err(e) => {
                    tracing::debug!("bad message: {e}");
                    continue;
                }
            };
            match msg {
                ClientMsg::FrameAck { .. } => {
                    let _ = credit_tx.send(());
                }
                ClientMsg::Input { event } => {
                    held.track(&event);
                    let view = *shared.view.lock().unwrap();
                    let _ = input.send(InputCmd::Event { event, view });
                }
                ClientMsg::SelectMonitor { index } if index < rects.len() => {
                    show(Source::Monitor(index));
                }
                ClientMsg::ShowAllMonitors => show(Source::AllMonitors),
                ClientMsg::ListWindows => {
                    let ctl_tx = ctl_tx.clone();
                    tokio::task::spawn_blocking(move || {
                        let windows = Windows::connect().and_then(|w| w.list()).unwrap_or_else(|e| {
                            tracing::warn!("cannot list windows: {e}");
                            Vec::new()
                        });
                        let _ = ctl_tx.blocking_send(text(&ServerMsg::Windows { windows }));
                    });
                }
                ClientMsg::SelectWindow { id } => {
                    let _ = input.send(InputCmd::Focus(id));
                    show(Source::Window(id));
                }
                ClientMsg::AudioStart { sample_rate, channels } => {
                    mic.start(&state, session_id, &client_name, sample_rate, channels);
                }
                ClientMsg::AudioStop => mic.stop(&state, session_id),
                ClientMsg::DesktopAudioStart => {
                    if desktop_audio.is_none() {
                        let reply = match DesktopAudio::start(sound_tx.clone()) {
                            Ok(a) => {
                                let (sample_rate, channels) = a.format();
                                desktop_audio = Some(a);
                                ServerMsg::DesktopAudio { sample_rate, channels }
                            }
                            Err(message) => ServerMsg::DesktopAudioError { message },
                        };
                        let _ = ctl_tx.send(text(&reply)).await;
                    }
                }
                ClientMsg::DesktopAudioStop => desktop_audio = None,
                ClientMsg::SetStreaming { video } => {
                    // The phone still has the last picture, so only what changed
                    // since then is sent when it resumes.
                    shared.paused.store(!video, Ordering::Relaxed);
                    tracing::info!(%peer, "video {}", if video { "resumed" } else { "paused" });
                }
                ClientMsg::SetQuality { max_width, quality, max_fps, patches, webp, max_bytes_per_sec } => {
                    *shared.settings.lock().unwrap() =
                        capture::StreamSettings { max_width, quality, max_fps, patches, webp, max_bytes_per_sec };
                    shared.ready.store(true, Ordering::Relaxed);
                    shared.force_frame.store(true, Ordering::Relaxed);
                }
                ClientMsg::Ping { ts } => {
                    let _ = ctl_tx.send(text(&ServerMsg::Pong { ts })).await;
                }
                _ => {}
            }
        }
        anyhow::Ok(())
    }
    .await;

    // A connection lost in the middle of a drag must not leave the button down.
    for button in held.0 {
        let event = InputEvent::MouseButton { button, action: ButtonAction::Up };
        let _ = input.send(InputCmd::Event { event, view: View::default() });
    }
    mic.stop(&state, session_id);
    drop(desktop_audio);
    drop(sound_tx);
    drop(session_guard);
    // Dropping credit_tx stops the capture thread; dropping ctl_tx ends the writer.
    drop(credit_tx);
    drop(ctl_tx);
    writer.abort();
    tracing::info!(%peer, "disconnected: {client_name}");
    result
}

/// Mouse buttons this session pressed and has not released yet.
#[derive(Default)]
struct HeldButtons(Vec<MouseButton>);

impl HeldButtons {
    fn track(&mut self, event: &InputEvent) {
        if let InputEvent::MouseButton { button, action } = event {
            self.0.retain(|b| b != button);
            if *action == ButtonAction::Down {
                self.0.push(*button);
            }
        }
    }
}

/// Microphone stream of one session: optional WAV recording + live level.
#[derive(Default)]
struct MicSession {
    recorder: Option<MicRecorder>,
    system_mic: Option<VirtualMic>,
    active: bool,
    /// Odd trailing byte of the previous chunk (a sample split across messages).
    carry: Option<u8>,
}

impl MicSession {
    fn start(&mut self, state: &AppState, id: u64, client: &str, sample_rate: u32, channels: u16) {
        self.stop(state, id);
        self.carry = None;
        let sample_rate = sample_rate.clamp(8_000, 96_000);
        let channels = channels.clamp(1, 2);
        if state.config.lock().unwrap().record_mic {
            match MicRecorder::start(client, sample_rate, channels) {
                Ok(r) => {
                    tracing::info!("recording phone mic to {}", r.path.display());
                    self.recorder = Some(r);
                }
                Err(e) => tracing::warn!("cannot record mic: {e}"),
            }
        }
        let mut system_mic_error = None;
        if state.config.lock().unwrap().virtual_mic {
            // pactl calls block briefly; keep the async worker free.
            match tokio::task::block_in_place(|| VirtualMic::create(id, sample_rate, channels)) {
                Ok(m) => self.system_mic = Some(m),
                Err(e) => {
                    tracing::warn!("virtual microphone unavailable: {e}");
                    system_mic_error = Some(e);
                }
            }
        }
        let status = MicStatus {
            client: client.to_string(),
            sample_rate,
            channels,
            level: 0.0,
            bytes: 0,
            since: std::time::SystemTime::now(),
            file: self.recorder.as_ref().map(|r| r.path.clone()),
            as_system_mic: self.system_mic.is_some(),
            system_mic_error,
        };
        state.mics.lock().unwrap().push((id, status));
        self.active = true;
    }

    fn data(&mut self, state: &AppState, id: u64, pcm: &[u8]) {
        if !self.active {
            return;
        }
        let mut buf;
        let mut pcm = pcm;
        if let Some(b) = self.carry.take() {
            buf = Vec::with_capacity(pcm.len() + 1);
            buf.push(b);
            buf.extend_from_slice(pcm);
            pcm = &buf;
        }
        if pcm.len() % 2 == 1 {
            self.carry = Some(pcm[pcm.len() - 1]);
            pcm = &pcm[..pcm.len() - 1];
        }
        if let Some(m) = &mut self.system_mic {
            m.write(pcm);
        }
        if let Some(r) = &mut self.recorder {
            if let Err(e) = r.write(pcm) {
                tracing::warn!("mic recording failed: {e}");
                self.recorder = None;
            }
        }
        let level = recorder::peak(pcm);
        if let Some((_, m)) = state.mics.lock().unwrap().iter_mut().find(|(i, _)| *i == id) {
            m.level = level;
            m.bytes += pcm.len() as u64;
        }
    }

    fn stop(&mut self, state: &AppState, id: u64) {
        if !self.active {
            return;
        }
        self.active = false;
        state.mics.lock().unwrap().retain(|(i, _)| *i != id);
        if let Some(m) = self.system_mic.take() {
            tokio::task::block_in_place(|| drop(m));
        }
        if let Some(r) = self.recorder.take() {
            match r.finish() {
                Ok(path) => {
                    tracing::info!("saved mic recording {}", path.display());
                    *state.last_recording.lock().unwrap() = Some(path);
                }
                Err(e) => tracing::warn!("could not finish recording: {e}"),
            }
        }
    }
}
