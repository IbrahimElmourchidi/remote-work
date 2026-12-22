//! Injects mouse/keyboard events into the OS.
//!
//! `Enigo` is not `Send` on every platform, so it lives on one dedicated
//! thread and everything else talks to it through a channel.

use std::sync::mpsc;

use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use protocol::{ButtonAction, InputEvent, Modifier, MouseButton, NamedKey};

/// Geometry of a monitor in global desktop coordinates.
#[derive(Debug, Clone, Copy, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

pub struct InputCmd {
    pub event: InputEvent,
    pub monitor: Rect,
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
            for cmd in rx {
                if let Err(e) = apply(&mut enigo, cmd) {
                    tracing::warn!("input event failed: {e}");
                }
            }
        })
        .expect("spawn input thread");
    tx
}

fn apply(enigo: &mut Enigo, cmd: InputCmd) -> enigo::InputResult<()> {
    let m = cmd.monitor;
    match cmd.event {
        InputEvent::MouseMove { x, y } => {
            let px = m.x + (x.clamp(0.0, 1.0) * (m.w.saturating_sub(1)) as f32).round() as i32;
            let py = m.y + (y.clamp(0.0, 1.0) * (m.h.saturating_sub(1)) as f32).round() as i32;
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
        NamedKey::Char(c) => Key::Unicode(c.to_ascii_lowercase()),
    }
}
