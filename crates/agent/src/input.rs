//! Injects mouse/keyboard events into the OS.
//!
//! `Enigo` is not `Send` on every platform, so it lives on one dedicated
//! thread and everything else talks to it through a channel.

use std::sync::mpsc;

use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use protocol::{ButtonAction, InputEvent, Modifier, MouseButton, NamedKey};

use crate::app_window::Windows;

/// An area of the desktop, in global coordinates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// What the phone is looking at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct View {
    pub area: Rect,
    /// Set when only this window is shown: input must not reach any other.
    pub window: Option<u32>,
}

pub enum InputCmd {
    Event { event: InputEvent, view: View },
    /// Bring a window to the front.
    Focus(u32),
}

pub type InputTx = mpsc::Sender<InputCmd>;

pub fn spawn() -> InputTx {
    let (tx, rx) = mpsc::channel::<InputCmd>();
    std::thread::Builder::new()
        .name("input".into())
        .spawn(move || {
            let mut enigo = match Enigo::new(&Settings::default()) {
                Ok(e) => e,
                Err(e) => {
                    tracing::error!("input injection unavailable: {e}");
                    // Drain so senders never block or error noisily.
                    for _ in rx {}
                    return;
                }
            };
            let windows = Windows::connect().map_err(|e| tracing::warn!("windows can't be controlled: {e}")).ok();
            let front = |id, at| windows.as_ref().is_some_and(|w| w.bring_to_front(id, at));
            for cmd in rx {
                let (event, view) = match cmd {
                    InputCmd::Event { event, view } => (event, view),
                    InputCmd::Focus(id) => {
                        front(id, None);
                        continue;
                    }
                };
                if let Some(id) = view.window {
                    let ready = match &event {
                        InputEvent::MouseMove { .. } | InputEvent::MouseMoveRel { .. } => true,
                        // Never leave a button down.
                        InputEvent::MouseButton { action: ButtonAction::Up, .. } => true,
                        InputEvent::MouseButton { .. } | InputEvent::Scroll { .. } => front(id, enigo.location().ok()),
                        InputEvent::Text { .. } | InputEvent::Key { .. } => front(id, None),
                    };
                    if !ready {
                        tracing::warn!("input ignored: the chosen window can't be brought to the front");
                        continue;
                    }
                }
                if let Err(e) = apply(&mut enigo, event, view) {
                    tracing::warn!("input event failed: {e}");
                }
            }
        })
        .expect("spawn input thread");
    tx
}

fn apply(enigo: &mut Enigo, event: InputEvent, view: View) -> enigo::InputResult<()> {
    let m = view.area;
    match event {
        InputEvent::MouseMove { x, y } => {
            let px = m.x + (x.clamp(0.0, 1.0) * (m.w.saturating_sub(1)) as f32).round() as i32;
            let py = m.y + (y.clamp(0.0, 1.0) * (m.h.saturating_sub(1)) as f32).round() as i32;
            enigo.move_mouse(px, py, Coordinate::Abs)
        }
        // The picture ends at the window's edge, so the cursor must stop there.
        InputEvent::MouseMoveRel { dx, dy } if view.window.is_some() => {
            let (x, y) = enigo.location()?;
            let px = (x + dx).clamp(m.x, m.x + m.w.max(1) as i32 - 1);
            let py = (y + dy).clamp(m.y, m.y + m.h.max(1) as i32 - 1);
            enigo.move_mouse(px, py, Coordinate::Abs)
        }
        InputEvent::MouseMoveRel { dx, dy } => enigo.move_mouse(dx, dy, Coordinate::Rel),
        InputEvent::MouseButton { button, action } => {
            let b = match button {
                MouseButton::Left => Button::Left,
                MouseButton::Right => Button::Right,
                MouseButton::Middle => Button::Middle,
            };
            enigo.button(b, direction(action))
        }
        InputEvent::Scroll { dx, dy } => {
            if dy != 0 {
                enigo.scroll(dy.clamp(-50, 50), Axis::Vertical)?;
            }
            if dx != 0 {
                enigo.scroll(dx.clamp(-50, 50), Axis::Horizontal)?;
            }
            Ok(())
        }
        InputEvent::Text { text } => {
            if text.is_empty() {
                return Ok(());
            }
            let text: String = text.chars().take(4096).collect();
            enigo.text(&text)
        }
        InputEvent::Key { key, modifiers } => {
            let mods: Vec<Key> = modifiers.iter().map(modifier_key).collect();
            let mut res = Ok(());
            for k in &mods {
                res = res.and_then(|()| enigo.key(*k, Direction::Press));
            }
            res = res.and_then(|()| enigo.key(named_key(&key), Direction::Click));
            // Always release every modifier, even if something above failed.
            for k in mods.iter().rev() {
                let released = enigo.key(*k, Direction::Release);
                res = res.and(released);
            }
            res
        }
    }
}

fn direction(a: ButtonAction) -> Direction {
    match a {
        ButtonAction::Down => Direction::Press,
        ButtonAction::Up => Direction::Release,
        ButtonAction::Click => Direction::Click,
    }
}

fn modifier_key(m: &Modifier) -> Key {
    match m {
        Modifier::Ctrl => Key::Control,
        Modifier::Alt => Key::Alt,
        Modifier::Shift => Key::Shift,
        Modifier::Meta => Key::Meta,
    }
}

fn named_key(k: &NamedKey) -> Key {
    match k {
        NamedKey::Enter => Key::Return,
        NamedKey::Backspace => Key::Backspace,
        NamedKey::Delete => Key::Delete,
        NamedKey::Tab => Key::Tab,
        NamedKey::Escape => Key::Escape,
        NamedKey::Space => Key::Space,
        NamedKey::Up => Key::UpArrow,
        NamedKey::Down => Key::DownArrow,
        NamedKey::Left => Key::LeftArrow,
        NamedKey::Right => Key::RightArrow,
        NamedKey::Home => Key::Home,
        NamedKey::End => Key::End,
        NamedKey::PageUp => Key::PageUp,
        NamedKey::PageDown => Key::PageDown,
        NamedKey::F(n) => match n {
            1 => Key::F1,
            2 => Key::F2,
            3 => Key::F3,
            4 => Key::F4,
            5 => Key::F5,
            6 => Key::F6,
            7 => Key::F7,
            8 => Key::F8,
            9 => Key::F9,
            10 => Key::F10,
            11 => Key::F11,
            _ => Key::F12,
        },
        NamedKey::Meta => Key::Meta,
        #[cfg(not(target_os = "macos"))]
        NamedKey::Insert => Key::Insert,
        #[cfg(target_os = "macos")]
        NamedKey::Insert => Key::Help, // the same place on a Mac keyboard
        #[cfg(not(target_os = "macos"))]
        NamedKey::PrintScreen => Key::PrintScr,
        #[cfg(target_os = "macos")]
        NamedKey::PrintScreen => Key::F13,
        NamedKey::VolumeUp => Key::VolumeUp,
        NamedKey::VolumeDown => Key::VolumeDown,
        NamedKey::Mute => Key::VolumeMute,
        NamedKey::PlayPause => Key::MediaPlayPause,
        NamedKey::NextTrack => Key::MediaNextTrack,
        NamedKey::PreviousTrack => Key::MediaPrevTrack,
        NamedKey::Char(c) => Key::Unicode(c.to_ascii_lowercase()),
    }
}
