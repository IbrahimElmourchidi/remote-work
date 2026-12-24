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
    Set(String, mpsc::Sender<Result<(), String>>),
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
                    Cmd::Set(text, reply) => {
                        let _ = reply.send(board.as_mut().ok_or_else(no_board).and_then(|b| set(b, text)));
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

fn set(board: &mut Clipboard, text: String) -> Result<(), String> {
    // Terminals paste what was selected last instead of what was copied.
    #[cfg(target_os = "linux")]
    {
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
    pub fn selected(&self) -> Option<String> {
        #[cfg(target_os = "linux")]
        return self.ask(Cmd::GetSelected).ok().flatten();
        #[cfg(not(target_os = "linux"))]
        None
    }

    pub fn set(&self, text: String) -> Result<(), String> {
        self.ask(|reply| Cmd::Set(text, reply))
    }
}
