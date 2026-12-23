//! Wire protocol between the desktop agent and the mobile client.
//!
//! Transport: one WebSocket per session.
//! * Text frames carry JSON control messages (`ClientMsg` / `ServerMsg`),
//!   internally tagged by the `"t"` field so the Flutter side can switch on it.
//! * Binary frames carry media. The first byte is a `BinKind` tag:
//!   - `BinKind::Video` (server → client):
//!     `[0x01][u32 LE frame_id][f32 LE cursor_x][f32 LE cursor_y][image bytes…]`
//!     The image is JPEG, or WebP when asked for (`SetQuality::webp`).
//!     Cursor coordinates are normalized to the picture (0..1, may be outside
//!     that range when the cursor is elsewhere on the desktop).
//!   - `BinKind::Audio` (client → server): `[0x02][PCM s16le samples…]`,
//!     in the format announced by the preceding `ClientMsg::AudioStart`.
//!   - `BinKind::DesktopAudio` (server → client): `[0x03][PCM s16le interleaved…]`,
//!     the computer's sound, in the format of `ServerMsg::DesktopAudio`.
//!   - `BinKind::Patch` (server → client): only what changed since the last
//!     picture, for clients that asked for it (`SetQuality::patches`):
//!     `[0x04][u32 LE frame_id][f32 LE cursor_x][f32 LE cursor_y][u16 LE width][u16 LE height][u16 LE count]`
//!     then `count` × `[u16 LE x][u16 LE y][u32 LE length][image bytes…]`.
//!     `width` × `height` is the size of the whole picture; no parts at all
//!     means only the cursor moved. Acked with `FrameAck` like a full picture.
//!
//! All pointer coordinates are normalized (0..1) relative to the picture the
//! phone shows (a monitor, all of them, or one window), so the client never
//! needs to know the desktop resolution.
//!
//! Video starts with the first `SetQuality`. Choosing what to show before it
//! saves sending a picture of the whole screen first.

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;
pub const DEFAULT_PORT: u16 = 47800;
/// mDNS service type the agent advertises on the LAN.
pub const MDNS_SERVICE: &str = "_remotework._tcp.local.";

pub const VIDEO_HEADER_LEN: usize = 1 + 4 + 4 + 4;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinKind {
    Video = 1,
    Audio = 2,
    DesktopAudio = 3,
    Patch = 4,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    /// First message on a fresh device: the PIN shown on the desktop, or the
    /// one-time key from its QR code. Over the internet only the key works,
    /// because a 6-digit PIN could be guessed.
    Pair {
        #[serde(default)]
        pin: String,
        client_name: String,
        #[serde(default)]
        key: Option<String>,
    },
    /// First message on a saved device: the token received when pairing.
    Auth {
        token: String,
        /// `remote` (screen, input, sound) or `notify` (messages only, no media).
        #[serde(default)]
        mode: SessionMode,
        /// Notify mode: replay stored messages newer than this id.
        #[serde(default)]
        after_notification: u64,
    },
    /// The client finished displaying a frame; the server may send another.
    FrameAck { frame_id: u32 },
    SelectMonitor { index: usize },
    /// Show every monitor side by side in one picture.
    ShowAllMonitors,
    /// Ask which windows are open; answered with `ServerMsg::Windows`.
    ListWindows,
    /// Show one window only. It is brought to the front, and again whenever the
    /// phone clicks or types, so input can't land in another program.
    SelectWindow { id: u32 },
    /// The phone starts streaming its microphone (binary `BinKind::Audio`).
    AudioStart { sample_rate: u32, channels: u16 },
    AudioStop,
    /// Start / stop receiving the computer's sound (binary `BinKind::DesktopAudio`).
    DesktopAudioStart,
    DesktopAudioStop,
    SetQuality {
        max_width: u32,
        quality: u8,
        max_fps: u32,
        /// The client understands `BinKind::Patch`.
        #[serde(default)]
        patches: bool,
        /// Send pictures as WebP: about half the data of JPEG, but slower to make.
        #[serde(default)]
        webp: bool,
        /// Most data the pictures may use on average, with short bursts above
        /// it. Reached by sending fewer pictures. 0 = no limit.
        #[serde(default)]
        max_bytes_per_sec: u32,
    },
    /// Pause / resume the video (e.g. app in background, to save data).
    SetStreaming { video: bool },
    Input { event: InputEvent },
    Ping { ts: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMsg {
    /// Pairing succeeded: the client should store `token` for this device.
    Paired { token: String, device: DeviceInfo },
    AuthOk { device: DeviceInfo },
    AuthError { reason: String },
    Monitors { monitors: Vec<MonitorInfo>, active: usize },
    /// Open windows, most recently used first.
    Windows { windows: Vec<WindowInfo> },
    /// The window being shown was closed; the main screen is shown instead.
    WindowClosed,
    Pong { ts: u64 },
    /// A message for the phone's notification shade (notify sessions only).
    Notification(Notification),
    /// Data used by this connection so far, sent about once a second.
    Traffic(TrafficInfo),
    /// The internet address changed; `None` = remote access was turned off.
    PublicAddress { host: Option<String> },
    /// Computer sound is about to stream in this format.
    DesktopAudio { sample_rate: u32, channels: u16 },
    /// Computer sound could not be started.
    DesktopAudioError { message: String },
    Error { message: String },
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    #[default]
    Remote,
    Notify,
}

/// A message sent to the phone, e.g. "Task 3 finished".
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Notification {
    /// Increasing; the phone remembers the last one it showed.
    pub id: u64,
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// Optional grouping key: a new message with the same tag replaces the old one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Unix time in milliseconds.
    pub ts: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub device_id: String,
    pub name: String,
    pub os: String,
    pub protocol: u32,
    /// Host name that reaches this computer from anywhere (`wss://host/ws`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_host: Option<String>,
}

/// Bytes on the wire of one connection, counted by the agent at the socket
/// (video, sound, control messages and WebSocket framing).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TrafficInfo {
    /// Agent → phone (the phone's download).
    pub sent: u64,
    /// Phone → agent (the phone's upload).
    pub received: u64,
    /// Current speed, averaged over the last few seconds.
    pub sent_per_sec: u64,
    pub received_per_sec: u64,
    /// Age of the connection.
    pub seconds: u64,
}

impl TrafficInfo {
    /// What an hour costs at this connection's average rate, both directions.
    pub fn bytes_per_hour(&self) -> u64 {
        ((self.sent + self.received) as u128 * 3600 / self.seconds.max(1) as u128) as u64
    }
}

/// "734 KB", "12.4 MB", "1.32 GB" (decimal units, like data plans).
pub fn human_bytes(bytes: u64) -> String {
    let b = bytes as f64;
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.0} KB", b / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", b / 1e6),
        _ => format!("{:.2} GB", b / 1e9),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WindowInfo {
    /// Valid until the window is closed.
    pub id: u32,
    /// Program name, e.g. "Google-chrome".
    pub app: String,
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub minimized: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ButtonAction {
    Down,
    Up,
    Click,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum InputEvent {
    /// Absolute move, normalized to the active monitor.
    MouseMove { x: f32, y: f32 },
    /// Relative move in desktop pixels (trackpad mode).
    MouseMoveRel { dx: i32, dy: i32 },
    MouseButton { button: MouseButton, action: ButtonAction },
    /// Scroll in wheel "clicks"; positive dy scrolls down, positive dx right.
    Scroll { dx: i32, dy: i32 },
    /// Literal text typed on the phone keyboard (including voice dictation).
    Text { text: String },
    /// A named key, optionally with modifiers held, e.g. ctrl+c.
    Key { key: NamedKey, modifiers: Vec<Modifier> },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Modifier {
    Ctrl,
    Alt,
    Shift,
    Meta,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NamedKey {
    Enter,
    Backspace,
    Delete,
    Tab,
    Escape,
    Space,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    F(u8),
    /// The Windows / Command / Super key on its own (opens the start menu).
    Meta,
    /// A single character key, used with modifiers (ctrl+c → Char('c')).
    Char(char),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_shape_is_flutter_friendly() {
        let m = ClientMsg::Input {
            event: InputEvent::Key { key: NamedKey::Char('c'), modifiers: vec![Modifier::Ctrl] },
        };
        let s = serde_json::to_string(&m).unwrap();
        assert_eq!(
            s,
            r#"{"t":"input","event":{"t":"key","key":{"char":"c"},"modifiers":["ctrl"]}}"#
        );
        let back: ClientMsg = serde_json::from_str(r#"{"t":"pair","pin":"123456","client_name":"phone"}"#).unwrap();
        assert!(matches!(back, ClientMsg::Pair { key: None, .. }));
        // Phones with an older app don't send the newer fields.
        let old: ClientMsg = serde_json::from_str(r#"{"t":"set_quality","max_width":1,"quality":2,"max_fps":3}"#).unwrap();
        assert!(matches!(old, ClientMsg::SetQuality { patches: false, webp: false, max_bytes_per_sec: 0, .. }));
        let pick: ClientMsg = serde_json::from_str(r#"{"t":"select_window","id":7}"#).unwrap();
        assert!(matches!(pick, ClientMsg::SelectWindow { id: 7 }));
        let t = ServerMsg::Traffic(TrafficInfo { sent: 5, received: 1, sent_per_sec: 2, received_per_sec: 0, seconds: 3 });
        assert_eq!(
            serde_json::to_string(&t).unwrap(),
            r#"{"t":"traffic","sent":5,"received":1,"sent_per_sec":2,"received_per_sec":0,"seconds":3}"#
        );
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_bytes(999), "999 B");
        assert_eq!(human_bytes(734_000), "734 KB");
        assert_eq!(human_bytes(12_400_000), "12.4 MB");
        assert_eq!(human_bytes(1_320_000_000), "1.32 GB");
    }

    #[test]
    fn hourly_estimate() {
        let t = TrafficInfo { sent: 900, received: 100, seconds: 10, ..Default::default() };
        assert_eq!(t.bytes_per_hour(), 360_000);
        assert_eq!(TrafficInfo::default().bytes_per_hour(), 0);
    }
}
