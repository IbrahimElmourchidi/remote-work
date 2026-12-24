//! HTTP + WebSocket server. One WebSocket = one remote-control session.

use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::sync::{mpsc as std_mpsc, Arc};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Query, Request, State};
use axum::middleware::Next;
use axum::response::IntoResponse;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use protocol::{Ask, BinKind, ButtonAction, ClientMsg, FileRef, InputEvent, MouseButton, ServerMsg, SessionMode};
use tokio::sync::{broadcast, mpsc};

use crate::app_window::Windows;
use crate::capture::{self, Shared, Source};
use crate::input::{InputCmd, View};
use crate::recorder::{self, MicRecorder};
use crate::desktop_audio::{self, DesktopAudio};
use crate::virtual_mic::VirtualMic;
use crate::state::{AppState, Feed, MicStatus, NewMessage, PinCheck};
use crate::tools::Tools;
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
    let ctx = Ctx { state, port };
    Router::new()
        .route("/api/info", get(info))
        .route("/api/notify", post(notify))
        .route("/api/ask", post(ask))
        .route("/api/terminal", post(local_terminal))
        .route("/api/show", post(show_window))
        .route("/api/usage", get(usage))
        .route("/ws", get(ws_upgrade))
        .merge(file_routes(ctx.clone(), false))
        .with_state(ctx)
}

/// What the internet tunnel serves: only what needs a phone's token.
/// Tunnel connections come from loopback, so the "only from this computer"
/// endpoints must not exist here.
pub fn internet_router(state: Arc<AppState>) -> Router {
    let ctx = Ctx { state, port: 0 };
    Router::new()
        .route("/ws", get(ws_upgrade_internet))
        .merge(file_routes(ctx.clone(), true))
        .with_state(ctx)
}

fn file_routes(ctx: Ctx, internet: bool) -> Router<Ctx> {
    let guard = move |State(ctx): State<Ctx>, ConnectInfo(conn): ConnectInfo<Conn>, req: Request, next: Next| async move {
        let token = req
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        let known = token.is_some_and(|t| ctx.state.config.lock().unwrap().find_client(t).is_some());
        if !known {
            tokio::time::sleep(Duration::from_secs(1)).await; // slow down guessing
            return (StatusCode::UNAUTHORIZED, "This phone is not paired.").into_response();
        }
        let state = ctx.state.clone();
        conn.traffic.when_closed(move |t| {
            let (sent, received) = t.take_new();
            state.add_usage(sent, received, internet);
        });
        next.run(req).await
    };
    Router::new()
        .route("/api/files", get(crate::files::list))
        .route("/api/file", get(crate::files::download))
        .route("/api/upload", put(upload))
        .route_layer(axum::middleware::from_fn_with_state(ctx, guard))
}

async fn upload(
    State(ctx): State<Ctx>,
    query: Query<crate::files::UploadQuery>,
    body: axum::body::Body,
) -> axum::response::Response {
    match crate::files::upload(query, body).await {
        Ok((path, size)) => {
            tracing::info!("received {} ({})", path.display(), protocol::human_bytes(size));
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let file = FileRef { path: path.display().to_string(), name, size };
            *ctx.state.last_upload.lock().unwrap() = Some(path);
            Json(file).into_response()
        }
        Err(e) => e.into_response(),
    }
}

/// A request made by a program on this computer, not relayed by a proxy the
/// user may have pointed at the port.
fn from_this_computer(conn: &Conn, headers: &HeaderMap) -> bool {
    conn.peer.ip().is_loopback() && !headers.contains_key("x-forwarded-for")
}

/// Also proves that it runs as the same user, and is not a web page in a
/// browser: it could read our settings folder.
fn from_this_user(conn: &Conn, headers: &HeaderMap) -> bool {
    let Ok(key) = crate::config::local_key() else { return false };
    let given = headers.get("x-rw-key").map(|v| v.as_bytes()).unwrap_or_default();
    from_this_computer(conn, headers) && crate::config::constant_time_eq(given, key.as_bytes())
}

fn refused() -> axum::response::Response {
    (StatusCode::FORBIDDEN, "only for programs of this user on this computer").into_response()
}

async fn show_window(
    State(ctx): State<Ctx>,
    ConnectInfo(conn): ConnectInfo<Conn>,
    headers: HeaderMap,
) -> axum::response::Response {
    if !from_this_user(&conn, &headers) {
        return refused();
    }
    if ctx.state.show_window.receiver_count() == 0 {
        return (StatusCode::CONFLICT, "Remote Work runs without a window (--headless)").into_response();
    }
    ctx.state.show_window.send_modify(|n| *n += 1);
    "ok".into_response()
}

/// Unauthenticated probe: the phone calls it when it sees this computer on
/// the network, which also proves the port is reachable through the firewall.
async fn info(State(ctx): State<Ctx>, ConnectInfo(conn): ConnectInfo<Conn>) -> impl IntoResponse {
    ctx.state.note_contact(conn.peer, ctx.port);
    Json(ctx.state.public_info())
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
    /// Attach a picture of the screen.
    #[serde(default)]
    screenshot: bool,
    /// Offer this file for download.
    #[serde(default)]
    file: Option<String>,
    /// Only while nobody uses the computer.
    #[serde(default)]
    away_only: bool,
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
    if (req.screenshot || req.file.is_some()) && !from_this_user(&conn, &headers) {
        return refused();
    }
    if req.title.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, "title is required").into_response();
    }
    if req.away_only && idle().await.is_none_or(|i| i < AWAY_AFTER) {
        return Json(serde_json::json!({ "delivered_to": 0, "reason": "here" })).into_response();
    }
    let file = match req.file.map(file_ref).transpose() {
        Ok(f) => f,
        Err(e) => return (StatusCode::BAD_REQUEST, e).into_response(),
    };
    let image = if req.screenshot {
        tokio::task::spawn_blocking(capture::small_screenshot).await.ok().flatten()
    } else {
        None
    };
    let message = NewMessage { title: req.title, body: req.body, tag: req.tag, file, image, ask: None };
    let (n, listeners) = ctx.state.send_message(message);
    tracing::info!("message \"{}\" → {listeners} phone(s)", n.title);
    Json(serde_json::json!({ "id": n.id, "delivered_to": listeners })).into_response()
}

fn file_ref(path: String) -> Result<FileRef, String> {
    let full = std::fs::canonicalize(&path).map_err(|e| format!("{path}: {e}"))?;
    let meta = std::fs::metadata(&full).map_err(|e| format!("{path}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{path} is not a file"));
    }
    let name = full.file_name().unwrap_or_default().to_string_lossy().into_owned();
    // Windows: \\?\C:\… means the same as C:\…
    let path = full.display().to_string();
    let path = path.strip_prefix(r"\\?\").map(String::from).unwrap_or(path);
    Ok(FileRef { path, name, size: meta.len() })
}

#[derive(serde::Deserialize)]
struct AskRequest {
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    options: Vec<String>,
    /// Accept any text, not only the options.
    #[serde(default)]
    text: bool,
    /// Give up after this many seconds.
    #[serde(default)]
    timeout: Option<u64>,
    /// Ask only while nobody uses the computer; give up when somebody does.
    #[serde(default)]
    away_only: bool,
}

async fn idle() -> Option<Duration> {
    tokio::task::spawn_blocking(crate::system::idle).await.ok().flatten()
}

/// No mouse or keyboard for this long means that nobody is there.
const AWAY_AFTER: Duration = Duration::from_secs(60);

/// Local-only: sends a question to the phones and answers when one of them does.
/// Closing the connection withdraws the question.
async fn ask(
    State(ctx): State<Ctx>,
    ConnectInfo(conn): ConnectInfo<Conn>,
    headers: HeaderMap,
    Json(req): Json<AskRequest>,
) -> axum::response::Response {
    if !from_this_user(&conn, &headers) {
        return refused();
    }
    if req.title.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, "a question is required").into_response();
    }
    let no_answer = |reason: &str| Json(serde_json::json!({ "answer": null, "reason": reason })).into_response();
    if req.away_only && idle().await.is_none_or(|i| i < AWAY_AFTER) {
        return no_answer("here");
    }
    let options: Vec<String> = req.options.iter().map(|o| o.trim().chars().take(80).collect()).take(8).collect();
    let details = Ask { text: req.text || options.is_empty(), options, ..Default::default() };
    let message = NewMessage { title: req.title, body: req.body, ask: Some(details), ..Default::default() };
    let (mut question, listeners) = ctx.state.ask(message);
    tracing::info!("question {} → {listeners} phone(s)", question.id);

    let came_back = async {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if req.away_only && idle().await.is_some_and(|i| i < Duration::from_secs(3)) {
                return;
            }
        }
    };
    let limit = Duration::from_secs(req.timeout.unwrap_or(24 * 3600).clamp(1, 7 * 24 * 3600));
    tokio::select! {
        Some(answer) = question.answer() => Json(serde_json::json!({ "answer": answer })).into_response(),
        _ = came_back => no_answer("here"),
        _ = tokio::time::sleep(limit) => no_answer("timeout"),
    }
}

#[derive(serde::Deserialize)]
struct TerminalRequest {
    /// Join this one instead of starting another.
    #[serde(default)]
    id: Option<u32>,
    #[serde(default)]
    command: Vec<String>,
    #[serde(default)]
    dir: Option<std::path::PathBuf>,
    /// Only tell what is open.
    #[serde(default)]
    list: bool,
    #[serde(default)]
    cols: u16,
    #[serde(default)]
    rows: u16,
}

/// Local-only: `rw term`. Starts a terminal phones can see too, and turns the
/// connection into its keyboard and screen. From `rw`: `[0][u32 LE length][keys]`
/// or `[1][u16 LE columns][u16 LE rows]`. To `rw`: what is printed.
async fn local_terminal(State(ctx): State<Ctx>, req: Request) -> axum::response::Response {
    let (mut parts, body) = req.into_parts();
    let Some(ConnectInfo(conn)) = parts.extensions.get::<ConnectInfo<Conn>>().cloned() else { return refused() };
    if !from_this_user(&conn, &parts.headers) {
        return refused();
    }
    let bad = |e: String| (StatusCode::BAD_REQUEST, e).into_response();
    let req: TerminalRequest = match axum::body::to_bytes(body, 1 << 20).await {
        Ok(b) => match serde_json::from_slice(&b) {
            Ok(r) => r,
            Err(e) => return bad(e.to_string()),
        },
        Err(e) => return bad(e.to_string()),
    };
    if req.list {
        return Json(ctx.state.terminals.list()).into_response();
    }
    let Some(upgrade) = parts.extensions.remove::<hyper::upgrade::OnUpgrade>() else {
        return bad("upgrade expected".into());
    };
    let terminal = match req.id {
        Some(id) => ctx.state.terminals.get(id).ok_or(format!("there is no terminal {id}")),
        None => ctx.state.terminals.open(&req.command, req.dir, req.cols, req.rows),
    };
    let terminal = match terminal {
        Ok(t) => t,
        Err(e) => return bad(e),
    };
    terminal.resize(req.cols, req.rows);
    let id = terminal.id;
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let Ok(io) = upgrade.await else { return };
        let (mut from, mut to) = tokio::io::split(hyper_util::rt::TokioIo::new(io));
        // The user's own terminal: keep what is above.
        let mut view = terminal.view().clearing_only_the_screen();
        let printing = async {
            while let Some(data) = view.next().await {
                if to.write_all(&data).await.is_err() || to.flush().await.is_err() {
                    break;
                }
            }
            let _ = to.shutdown().await;
        };
        let typing = async {
            let mut size = (req.cols, req.rows);
            loop {
                match from.read_u8().await? {
                    0 => {
                        let mut data = vec![0; from.read_u32_le().await?.min(1 << 20) as usize];
                        from.read_exact(&mut data).await?;
                        // Whoever types decides the size.
                        terminal.resize(size.0, size.1);
                        terminal.write(&data);
                    }
                    _ => {
                        size = (from.read_u16_le().await?, from.read_u16_le().await?);
                        terminal.resize(size.0, size.1);
                    }
                }
            }
            #[allow(unreachable_code)]
            std::io::Result::Ok(())
        };
        tokio::select! {
            _ = printing => {}
            _ = typing => {}
        }
    });
    axum::response::Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header("connection", "upgrade")
        .header("upgrade", "rw-terminal")
        .header("x-terminal", id)
        .body(axum::body::Body::empty())
        .expect("valid response")
}

async fn ws_upgrade(
    ws: WebSocketUpgrade,
    State(ctx): State<Ctx>,
    ConnectInfo(conn): ConnectInfo<Conn>,
) -> impl IntoResponse {
    ctx.state.note_contact(conn.peer, ctx.port);
    let link = Link { peer: conn.peer.ip(), internet: false, encrypted: conn.encrypted, traffic: conn.traffic };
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
    accept_ws(ws, ctx.state, Link { peer, internet: true, encrypted: true, traffic: conn.traffic })
}

/// How a phone is connected.
pub struct Link {
    pub peer: IpAddr,
    pub internet: bool,
    pub encrypted: bool,
    pub traffic: Arc<Traffic>,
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
    let open = state.open_questions();
    sink.send(text(&ServerMsg::OpenQuestions { ids: open.clone() })).await?;
    // What was sent before a phone was paired is no news for it.
    let since = match after {
        0 => state.config.lock().unwrap().paired_at(token_sha256).unwrap_or(0) * 1000,
        _ => 0,
    };
    for n in state.notifications_after(after) {
        if n.ts < since && !open.contains(&n.id) {
            continue;
        }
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
                Ok(Feed::Message(n)) => sink.send(text(&ServerMsg::Notification(*n))).await?,
                Ok(Feed::Answered { id, answer }) => sink.send(text(&ServerMsg::Answered { id, answer })).await?,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            },
            m = stream.next() => {
                last_heard = Instant::now();
                match m {
                    Some(Ok(Message::Text(t))) => match serde_json::from_str(&t) {
                        Ok(ClientMsg::Ping { ts }) => sink.send(text(&ServerMsg::Pong { ts })).await?,
                        Ok(ClientMsg::Answer { id, text: answer }) => {
                            if !state.answer(id, &answer) {
                                // Too late: let the phone know.
                                sink.send(text(&ServerMsg::Answered { id, answer: None })).await?;
                            }
                        }
                        _ => {}
                    },
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

pub fn text(msg: &ServerMsg) -> Message {
    Message::Text(serde_json::to_string(msg).expect("serialize").into())
}

async fn session(socket: WebSocket, state: Arc<AppState>, link: Link) -> anyhow::Result<()> {
    let Link { peer, internet, .. } = link;
    let traffic = link.traffic.clone();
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
        let _guard = state.add_session(client_name.clone(), &link, true);
        tracing::info!(%peer, "listening for messages: {client_name}");
        return notify_session(sink, stream, &state, replay_after, &token_sha256).await;
    }
    tracing::info!(%peer, internet, encrypted = link.encrypted, "connected: {client_name}");
    let session_guard = state.add_session(client_name.clone(), &link, false);
    if mode == SessionMode::Tools {
        let result = tools_session(sink, stream, &state, &link, &token_sha256).await;
        tracing::info!(%peer, "disconnected: {client_name}");
        return result;
    }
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
    let (print_tx, mut print_rx) = mpsc::channel::<Vec<u8>>(1);
    let mut desktop_audio: Option<DesktopAudio> = None;
    let mut audio_starting: Option<std::pin::Pin<Box<dyn Future<Output = Result<DesktopAudio, String>> + Send>>> = None;

    {
        let shared = shared.clone();
        let closed_tx = ctl_tx.clone();
        std::thread::Builder::new()
            .name("capture".into())
            .spawn(move || {
                capture::run(shared, credit_rx, frame_tx, |event| {
                    let msg = match event {
                        capture::Event::WindowClosed => ServerMsg::WindowClosed,
                        capture::Event::Monitors(monitors) => ServerMsg::Monitors { monitors, active: 0 },
                    };
                    let _ = closed_tx.blocking_send(text(&msg));
                })
            })?;
    }

    let writer = tokio::spawn(async move {
        loop {
            let msg = tokio::select! {
                biased;
                Some(m) = ctl_rx.recv() => m,
                Some(a) = sound_rx.recv() => Message::Binary(a.into()),
                Some(t) = print_rx.recv() => Message::Binary(t.into()),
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
        *shared.region.lock().unwrap() = None;
        shared.force_frame.store(true, Ordering::Relaxed);
    };
    let mut tools = Tools::new(state.clone(), ctl_tx.clone(), print_tx, internet);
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
                started = async { audio_starting.as_mut().expect("checked").await }, if audio_starting.is_some() => {
                    audio_starting = None;
                    let reply = match started {
                        Ok(a) => {
                            let (sample_rate, channels) = a.format();
                            desktop_audio = Some(a);
                            ServerMsg::DesktopAudio { sample_rate, channels }
                        }
                        Err(message) => ServerMsg::DesktopAudioError { message },
                    };
                    let _ = ctl_tx.send(text(&reply)).await;
                    continue;
                }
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
                    } else {
                        tools.binary(&b);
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
                ClientMsg::SelectMonitor { index } => show(Source::Monitor(index)),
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
                    if desktop_audio.is_none() && audio_starting.is_none() {
                        audio_starting = Some(Box::pin(desktop_audio::start(sound_tx.clone())));
                    }
                }
                ClientMsg::DesktopAudioStop => {
                    audio_starting = None;
                    desktop_audio = None;
                }
                ClientMsg::SetStreaming { video } => {
                    // The phone still has the last picture, so only what changed
                    // since then is sent when it resumes.
                    shared.paused.store(!video, Ordering::Relaxed);
                    tracing::info!(%peer, "video {}", if video { "resumed" } else { "paused" });
                }
                ClientMsg::SetRegion { region } => *shared.region.lock().unwrap() = region,
                ClientMsg::SetQuality { max_width, quality, max_fps, patches, webp, max_bytes_per_sec, moves } => {
                    *shared.settings.lock().unwrap() =
                        capture::StreamSettings { max_width, quality, max_fps, patches, webp, max_bytes_per_sec, moves };
                    shared.ready.store(true, Ordering::Relaxed);
                    shared.force_frame.store(true, Ordering::Relaxed);
                }
                ClientMsg::Ping { ts } => {
                    let _ = ctl_tx.send(text(&ServerMsg::Pong { ts })).await;
                }
                other => {
                    let source = *shared.source.lock().unwrap();
                    let view = *shared.view.lock().unwrap();
                    tools.handle(other, source, view);
                }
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
    drop(tools);
    drop(audio_starting);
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

/// Terminals, clipboard and status without a picture.
async fn tools_session(
    mut sink: futures_util::stream::SplitSink<WebSocket, Message>,
    mut stream: futures_util::stream::SplitStream<WebSocket>,
    state: &Arc<AppState>,
    link: &Link,
    token_sha256: &str,
) -> anyhow::Result<()> {
    let (ctl_tx, mut ctl_rx) = mpsc::channel::<Message>(16);
    let (print_tx, mut print_rx) = mpsc::channel::<Vec<u8>>(1);
    let mut tools = Tools::new(state.clone(), ctl_tx, print_tx, link.internet);
    // Written by its own task: a slow link must not stop us from reading.
    let mut writer = tokio::spawn(async move {
        loop {
            let msg = tokio::select! {
                biased;
                Some(m) = ctl_rx.recv() => m,
                Some(t) = print_rx.recv() => Message::Binary(t.into()),
                else => break,
            };
            if sink.send(msg).await.is_err() {
                break;
            }
        }
    });
    let mut tick = tokio::time::interval(Duration::from_secs(if link.internet { 5 } else { 1 }));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_heard = Instant::now();
    let result = loop {
        tokio::select! {
            m = stream.next() => {
                last_heard = Instant::now();
                match m {
                    Some(Ok(Message::Text(t))) => match serde_json::from_str(&t) {
                        Ok(m) => tools.handle(m, Source::Monitor(0), View::default()),
                        Err(e) => tracing::debug!("bad message: {e}"),
                    },
                    Some(Ok(Message::Binary(b))) => tools.binary(&b),
                    Some(Ok(Message::Close(_))) | None => break Ok(()),
                    Some(Ok(_)) => {}
                    Some(Err(e)) => break Err(e.into()),
                }
            }
            _ = tick.tick() => {
                link.traffic.sample();
                if last_heard.elapsed() > DEAD_AFTER_BACKGROUND {
                    break Err(anyhow::anyhow!("the phone stopped answering"));
                }
                if !state.config.lock().unwrap().is_paired(token_sha256) {
                    break Err(anyhow::anyhow!("this phone was forgotten"));
                }
                tools.send(ServerMsg::Traffic(link.traffic.info()));
            }
            _ = &mut writer => break Ok(()),
        }
    };
    writer.abort();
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
