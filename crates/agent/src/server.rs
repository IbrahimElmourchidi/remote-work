//! HTTP + WebSocket server. One WebSocket = one remote-control session.

use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::{mpsc as std_mpsc, Arc};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::response::IntoResponse;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use protocol::{BinKind, ClientMsg, ServerMsg, SessionMode};
use tokio::sync::{broadcast, mpsc};

use crate::capture::{self, Shared};
use crate::input::InputCmd;
use crate::recorder::{self, MicRecorder};
use crate::desktop_audio::{self, DesktopAudio};
use crate::virtual_mic::VirtualMic;
use crate::state::{AppState, MicStatus, PinCheck};

#[derive(Clone)]
struct Ctx {
    state: Arc<AppState>,
    port: u16,
}

pub fn router(state: Arc<AppState>, port: u16) -> Router {
    Router::new()
        .route("/api/info", get(info))
        .route("/api/notify", post(notify))
        .route("/ws", get(ws_upgrade))
        .with_state(Ctx { state, port })
}

/// Unauthenticated probe: the phone calls it when it sees this computer on
/// the network, which also proves the port is reachable through the firewall.
async fn info(State(ctx): State<Ctx>, ConnectInfo(peer): ConnectInfo<SocketAddr>) -> impl IntoResponse {
    ctx.state.note_contact(peer, ctx.port);
    Json(ctx.state.device_info())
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
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<NotifyRequest>,
) -> axum::response::Response {
    if !peer.ip().is_loopback() {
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
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
) -> impl IntoResponse {
    ctx.state.note_contact(peer, ctx.port);
    ws.max_message_size(1 << 20).on_upgrade(move |socket| async move {
        if let Err(e) = session(socket, ctx.state, peer).await {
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
) -> anyhow::Result<()> {
    // Subscribe before reading the backlog so nothing falls in between;
    // the phone ignores ids it has already shown.
    let mut live = state.notify_tx.subscribe();
    for n in state.notifications_after(after) {
        sink.send(text(&ServerMsg::Notification(n))).await?;
    }
    loop {
        tokio::select! {
            n = live.recv() => match n {
                Ok(n) => sink.send(text(&ServerMsg::Notification(n))).await?,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            },
            m = stream.next() => match m {
                Some(Ok(Message::Text(t))) => {
                    if let Ok(ClientMsg::Ping { ts }) = serde_json::from_str(&t) {
                        sink.send(text(&ServerMsg::Pong { ts })).await?;
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => {}
            },
        }
    }
    Ok(())
}

fn text(msg: &ServerMsg) -> Message {
    Message::Text(serde_json::to_string(msg).expect("serialize").into())
}

async fn session(socket: WebSocket, state: Arc<AppState>, peer: SocketAddr) -> anyhow::Result<()> {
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
    let client_name = match serde_json::from_str::<ClientMsg>(&first)? {
        ClientMsg::Auth { token, mode: m, after_notification } => {
            mode = m;
            replay_after = after_notification;
            let found = state.config.lock().unwrap().find_client(&token).map(|c| c.name.clone());
            match found {
                Some(name) => {
                    sink.send(text(&ServerMsg::AuthOk { device: state.device_info() })).await?;
                    name
                }
                None => {
                    sink.send(text(&ServerMsg::AuthError { reason: "unknown_token".into() })).await?;
                    anyhow::bail!("bad token");
                }
            }
        }
        ClientMsg::Pair { pin, client_name } => {
            let reason = match state.check_pin(&pin) {
                PinCheck::Ok => None,
                PinCheck::Wrong => Some("wrong_pin"),
                PinCheck::Locked => Some("locked"),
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
            state.pin_used();
            tracing::info!(%peer, "paired new device: {client_name}");
            sink.send(text(&ServerMsg::Paired { token, device: state.device_info() })).await?;
            client_name
        }
        _ => anyhow::bail!("expected auth message"),
    };
    if mode == SessionMode::Notify {
        let _guard = state.add_session(client_name.clone(), peer, true);
        tracing::info!(%peer, "listening for messages: {client_name}");
        return notify_session(sink, stream, &state, replay_after).await;
    }
    tracing::info!(%peer, "connected: {client_name}");
    let session_guard = state.add_session(client_name.clone(), peer, false);
    let session_id = session_guard.id;

    // ---- 2. Start streaming ----
    let (monitors, rects) = tokio::task::spawn_blocking(capture::list_monitors).await??;
    sink.send(text(&ServerMsg::Monitors { monitors, active: 0 })).await?;

    let shared = Shared::new();
    let (credit_tx, credit_rx) = std_mpsc::channel::<()>();
    let (frame_tx, mut frame_rx) = mpsc::channel::<Vec<u8>>(2);
    let (ctl_tx, mut ctl_rx) = mpsc::channel::<Message>(16);
    // ~200 ms of computer sound may wait; beyond that chunks are dropped.
    let (sound_tx, mut sound_rx) = mpsc::channel::<Vec<u8>>(10);
    let mut desktop_audio: Option<DesktopAudio> = None;

    {
        let shared = shared.clone();
        std::thread::Builder::new()
            .name("capture".into())
            .spawn(move || capture::run(shared, credit_rx, frame_tx))?;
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
    let all_rect = capture::union_rect(&rects);
    let mut mic = MicSession::default();
    let result = async {
        while let Some(msg) = stream.next().await {
            let msg = match msg? {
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
                    let idx = shared.active_monitor.load(Ordering::Relaxed);
                    let monitor = if idx == capture::ALL_MONITORS {
                        all_rect
                    } else {
                        rects.get(idx).copied().unwrap_or_default()
                    };
                    let _ = input.send(InputCmd { event, monitor });
                }
                ClientMsg::SelectMonitor { index } if index < rects.len() => {
                    shared.active_monitor.store(index, Ordering::Relaxed);
                    shared.force_frame.store(true, Ordering::Relaxed);
                }
                ClientMsg::ShowAllMonitors => {
                    shared.active_monitor.store(capture::ALL_MONITORS, Ordering::Relaxed);
                    shared.force_frame.store(true, Ordering::Relaxed);
                }
                ClientMsg::AudioStart { sample_rate, channels } => {
                    mic.start(&state, session_id, &client_name, sample_rate, channels);
                }
                ClientMsg::AudioStop => mic.stop(&state, session_id),
                ClientMsg::DesktopAudioStart => {
                    if desktop_audio.is_none() {
                        let reply = match DesktopAudio::start(sound_tx.clone()) {
                            Ok(a) => {
                                desktop_audio = Some(a);
                                ServerMsg::DesktopAudio {
                                    sample_rate: desktop_audio::SAMPLE_RATE,
                                    channels: desktop_audio::CHANNELS,
                                }
                            }
                            Err(message) => ServerMsg::DesktopAudioError { message },
                        };
                        let _ = ctl_tx.send(text(&reply)).await;
                    }
                }
                ClientMsg::DesktopAudioStop => desktop_audio = None,
                ClientMsg::SetStreaming { video } => {
                    shared.paused.store(!video, Ordering::Relaxed);
                    shared.force_frame.store(true, Ordering::Relaxed);
                    tracing::info!(%peer, "video {}", if video { "resumed" } else { "paused" });
                }
                ClientMsg::SetQuality { max_width, quality, max_fps } => {
                    *shared.settings.lock().unwrap() = capture::StreamSettings { max_width, quality, max_fps };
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
