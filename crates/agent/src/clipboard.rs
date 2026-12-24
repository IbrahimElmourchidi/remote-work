//! The computer's clipboard. It lives on its own thread: on Linux whoever
//! copied something must stay around to hand it out.

use std::sync::mpsc;
use std::time::Duration;

use arboard::Clipboard;

/// More than this is not worth sending to a phone.
const MAX_TEXT: usize = 200_000;

enum Cmd {
    Get(mpsc::Sender<Result<Option<String>, String>>),
    #[cfg(target_os = "linux")]
    GetSelected(mpsc::Sender<Result<Option<String>, String>>),
    /// The text, and whether it is also what the middle mouse button pastes.
    Set(String, bool, mpsc::Sender<Result<(), String>>),
}

#[derive(Clone)]
pub struct ClipboardTx(mpsc::Sender<Cmd>);

pub fn spawn() -> ClipboardTx {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("clipboard".into())
        .spawn(move || {
            let mut board: Option<Clipboard> = None;
            for cmd in rx {
                // Not at startup: there may be no desktop, or not yet.
                if board.is_none() {
                    board = Clipboard::new().map_err(|e| tracing::warn!("no clipboard: {e}")).ok();
                }
                let no_board = || "The clipboard is not available.".to_string();
                match cmd {
                    Cmd::Get(reply) => {
                        let _ = reply.send(board.as_mut().ok_or_else(no_board).and_then(|b| text(b.get().text())));
                    }
                    #[cfg(target_os = "linux")]
                    Cmd::GetSelected(reply) => {
                        use arboard::{GetExtLinux, LinuxClipboardKind};
                        let get = |b: &mut Clipboard| text(b.get().clipboard(LinuxClipboardKind::Primary).text());
                        let _ = reply.send(board.as_mut().ok_or_else(no_board).and_then(get));
                    }
                    Cmd::Set(text, selected, reply) => {
                        let _ = reply.send(board.as_mut().ok_or_else(no_board).and_then(|b| set(b, text, selected)));
                    }
                }
            }
        })
        .expect("spawn clipboard thread");
    ClipboardTx(tx)
}

fn text(got: Result<String, arboard::Error>) -> Result<Option<String>, String> {
    match got {
        Ok(t) => Ok(Some(t.chars().take(MAX_TEXT).collect::<String>()).filter(|t| !t.is_empty())),
        // An image, or nothing at all.
        Err(arboard::Error::ContentNotAvailable) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn set(board: &mut Clipboard, text: String, selected: bool) -> Result<(), String> {
    #[cfg(not(target_os = "linux"))]
    let _ = selected;
    #[cfg(target_os = "linux")]
    if selected {
        use arboard::{LinuxClipboardKind, SetExtLinux};
        let _ = board.set().clipboard(LinuxClipboardKind::Primary).text(text.clone());
    }
    board.set().text(text).map_err(|e| e.to_string())
}

/// The program that has the clipboard may hang: don't hang with it.
const PATIENCE: Duration = Duration::from_secs(5);

impl ClipboardTx {
    fn ask<T>(&self, cmd: impl FnOnce(mpsc::Sender<Result<T, String>>) -> Cmd) -> Result<T, String> {
        let (tx, rx) = mpsc::channel();
        self.0.send(cmd(tx)).map_err(|e| e.to_string())?;
        rx.recv_timeout(PATIENCE).map_err(|_| "The clipboard did not answer.".to_string())?
    }

    pub fn get(&self) -> Result<Option<String>, String> {
        self.ask(Cmd::Get)
    }

    /// The text marked with the mouse, which X11 offers without copying it.
    #[cfg(target_os = "linux")]
    pub fn selected(&self) -> Option<String> {
        self.ask(Cmd::GetSelected).ok().flatten()
    }

    /// For pasting. Terminals paste what was selected last instead of what was
    /// copied, so it takes that place too.
    pub fn set(&self, text: String) -> Result<(), String> {
        self.ask(|reply| Cmd::Set(text, true, reply))
    }

    /// Like copying: what is selected stays selected.
    #[cfg(target_os = "linux")]
    pub fn copy(&self, text: String) -> Result<(), String> {
        self.ask(|reply| Cmd::Set(text, false, reply))
    }
}

/// What the user did last: selected something, or copied something?
#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Latest {
    Selected,
    Copied,
    /// Nothing was selected in a program that tells X11 about it.
    Unknown,
}

/// X11 knows when both happened, so there is no need to press a shortcut that
/// the program in front may take for something else.
#[cfg(target_os = "linux")]
pub fn latest() -> Latest {
    let times = x11::taken_at(["PRIMARY", "CLIPBOARD"]).unwrap_or_else(|e| {
        tracing::debug!("selection times: {e}");
        [None, None]
    });
    newer(times)
}

#[cfg(target_os = "linux")]
fn newer(times: [Option<u32>; 2]) -> Latest {
    match times {
        // Counts milliseconds and starts over after 49 days.
        [Some(selected), Some(copied)] if (selected.wrapping_sub(copied) as i32) < 0 => Latest::Copied,
        // This program does not tell when it took the clipboard: that was
        // something from the phone, and a selection by another one came later.
        [Some(_), _] => Latest::Selected,
        [None, _] => Latest::Unknown,
    }
}

#[cfg(target_os = "linux")]
mod x11 {
    use std::time::{Duration, Instant};

    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, CreateWindowAux, WindowClass};
    use x11rb::protocol::Event;
    use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME};

    /// When each selection got its present owner; `None` if there is none or
    /// it does not say.
    pub fn taken_at(names: [&str; 2]) -> Result<[Option<u32>; 2], Box<dyn std::error::Error>> {
        let (conn, n) = x11rb::connect(None)?;
        let root = conn.setup().roots[n].root;
        let window = conn.generate_id()?;
        conn.create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            root,
            -10,
            -10,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )?;
        let timestamp = conn.intern_atom(false, b"TIMESTAMP")?.reply()?.atom;
        let mut times = [None, None];
        for (name, time) in names.iter().zip(&mut times) {
            let selection = conn.intern_atom(false, name.as_bytes())?.reply()?.atom;
            conn.convert_selection(window, selection, timestamp, timestamp, CURRENT_TIME)?;
            conn.flush()?;
            let until = Instant::now() + Duration::from_millis(400);
            while Instant::now() < until {
                match conn.poll_for_event()? {
                    Some(Event::SelectionNotify(e)) if e.selection == selection => {
                        if e.property == timestamp {
                            let p = conn.get_property(true, window, timestamp, AtomEnum::ANY, 0, 1)?.reply()?;
                            *time = p.value32().and_then(|mut v| v.next());
                        }
                        break;
                    }
                    Some(_) => {}
                    None => std::thread::sleep(Duration::from_millis(3)),
                }
            }
        }
        Ok(times)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn what_was_done_last() {
        assert_eq!(newer([Some(200), Some(100)]), Latest::Selected);
        assert_eq!(newer([Some(100), Some(200)]), Latest::Copied);
        assert_eq!(newer([Some(100), None]), Latest::Selected);
        assert_eq!(newer([None, Some(200)]), Latest::Unknown);
        assert_eq!(newer([None, None]), Latest::Unknown);
        // The counter started over in between.
        assert_eq!(newer([Some(5), Some(u32::MAX - 5)]), Latest::Selected);
    }
}
