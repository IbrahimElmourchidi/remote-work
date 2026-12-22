//! Wire protocol between the desktop agent and the mobile client.
//!
//! Transport: one WebSocket per session.
//! * Text frames carry JSON control messages (`ClientMsg` / `ServerMsg`),
//!   internally tagged by the `"t"` field so the Flutter side can switch on it.
//! * Binary frames carry media. The first byte is a `BinKind` tag:
//!   - `BinKind::Video` (server → client):
//!     `[0x01][u32 LE frame_id][f32 LE cursor_x][f32 LE cursor_y][JPEG bytes…]`
//!     Cursor coordinates are normalized to the active monitor (0..1, may be
//!     outside that range when the cursor is on another monitor).
//!   - `BinKind::Audio` (client → server): `[0x02][PCM s16le samples…]`,
//!     in the format announced by the preceding `ClientMsg::AudioStart`.
//!   - `BinKind::DesktopAudio` (server → client): `[0x03][PCM s16le interleaved…]`,
//!     the computer's sound, in the format of `ServerMsg::DesktopAudio`.
//!
//! All pointer coordinates are normalized (0..1) relative to the active
//! monitor, so the client never needs to know the desktop resolution.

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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    /// First message on a fresh device: the PIN shown on the desktop.
    Pair { pin: String, client_name: String },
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
    /// The phone starts streaming its microphone (binary `BinKind::Audio`).
    AudioStart { sample_rate: u32, channels: u16 },
    AudioStop,
    /// Start / stop receiving the computer's sound (binary `BinKind::DesktopAudio`).
    DesktopAudioStart,
    DesktopAudioStop,
    SetQuality { max_width: u32, quality: u8, max_fps: u32 },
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
    Pong { ts: u64 },
    /// A message for the phone's notification shade (notify sessions only).
    Notification(Notification),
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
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
        assert!(matches!(back, ClientMsg::Pair { .. }));
    }
}
