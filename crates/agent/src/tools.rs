//! What a phone can ask for besides picture, sound and input: terminals, the
//! clipboard, how the computer is doing, sending it to sleep…

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::Message;
use protocol::{BinKind, ClientMsg, InputEvent, Modifier, NamedKey, ServerMsg};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::app_window::Windows;
use crate::capture::Source;
use crate::input::{InputCmd, View};
use crate::server::text;
use crate::state::AppState;
use crate::terminal::Terminal;
use crate::watch::Watch;

pub struct Tools {
    state: Arc<AppState>,
    out: mpsc::Sender<Message>,
    /// For what terminals print. Holds one message, so that on a slow link the
    /// newest output is waiting and not the oldest.
    print: mpsc::Sender<Vec<u8>>,
    internet: bool,
    /// Terminals shown on this phone.
    shown: HashMap<u32, Shown>,
}

struct Shown {
    terminal: Arc<Terminal>,
    size: (u16, u16),
    printing: JoinHandle<()>,
}

impl Drop for Shown {
    fn drop(&mut self) {
        self.printing.abort();
    }
}

impl Tools {
    pub fn new(
        state: Arc<AppState>,
        out: mpsc::Sender<Message>,
        print: mpsc::Sender<Vec<u8>>,
        internet: bool,
    ) -> Self {
        Self { state, out, print, internet, shown: HashMap::new() }
    }

    /// Without waiting: only if there is room.
    pub fn send(&self, msg: ServerMsg) {
        let _ = self.out.try_send(text(&msg));
    }

    /// Runs something slow and sends what it returns.
    fn later(&self, work: impl FnOnce(&Arc<AppState>) -> Result<ServerMsg, String> + Send + 'static) {
        let (state, out) = (self.state.clone(), self.out.clone());
        tokio::task::spawn_blocking(move || {
            let msg = work(&state).unwrap_or_else(|message| ServerMsg::Error { message });
            let _ = out.blocking_send(text(&msg));
        });
    }

    /// `source` and `view`: what the phone looks at.
    pub fn handle(&mut self, msg: ClientMsg, source: Source, view: View) {
        match msg {
            ClientMsg::Ping { ts } => self.send(ServerMsg::Pong { ts }),
            ClientMsg::Answer { id, text } => {
                if !self.state.answer(id, &text) {
                    self.send(ServerMsg::Answered { id, answer: None });
                }
            }
            ClientMsg::GetClipboard { copy } => self.later(move |state| {
                let text = if copy { copy_selected(state, view)? } else { state.clipboard.get()? };
                Ok(ServerMsg::Clipboard { text })
            }),
            ClientMsg::SetClipboard { text, paste } => self.later(move |state| {
                state.clipboard.set(text.clone())?;
                if paste {
                    // Linux: the shortcut that works in terminals too.
                    press(state, view, if cfg!(target_os = "linux") {
                        (NamedKey::Insert, Modifier::Shift)
                    } else {
                        (NamedKey::Char('v'), COMMAND)
                    });
                }
                Ok(ServerMsg::Clipboard { text: Some(text) })
            }),
            ClientMsg::GetStatus => self.later(|_| crate::system::status().map(ServerMsg::Status)),
            ClientMsg::System { action } => {
                tracing::info!("the phone asked for: {action:?}");
                self.later(move |_| {
                    // A moment for the reply: afterwards there may be no network.
                    std::thread::sleep(Duration::from_millis(500));
                    crate::system::run(action).map_err(|e| format!("That did not work. {e}"))?;
                    crate::system::status().map(ServerMsg::Status)
                });
            }
            ClientMsg::Watch { seconds } => {
                let state = self.state.clone();
                let quiet = seconds.map(|s| Duration::from_secs(s.clamp(5, 3600).into()));
                self.later(move |_| Ok(ServerMsg::Watching { name: watch(&state, source, quiet) }));
            }
            ClientMsg::ListTerminals => self.send(ServerMsg::Terminals { terminals: self.state.terminals.list() }),
            ClientMsg::OpenTerminal { id, cols, rows } => {
                let terminal = match id {
                    Some(id) => match self.state.terminals.get(id) {
                        Some(t) => Ok(t),
                        None => return self.send(ServerMsg::TerminalClosed { id }),
                    },
                    None => self.state.terminals.open(&[], None, cols, rows),
                };
                match terminal {
                    Ok(t) => self.show(t, (cols, rows)),
                    Err(message) => self.send(ServerMsg::Error { message }),
                }
            }
            ClientMsg::ResizeTerminal { id, cols, rows } => {
                if let Some(s) = self.shown.get_mut(&id) {
                    s.size = (cols, rows);
                    s.terminal.resize(cols, rows);
                }
            }
            ClientMsg::LeaveTerminal { id } => {
                self.shown.remove(&id);
            }
            ClientMsg::CloseTerminal { id } => {
                if let Some(t) = self.state.terminals.get(id) {
                    t.close();
                }
            }
            _ => {}
        }
    }

    /// Something typed into a terminal: `[7][u32 LE id][bytes…]`.
    pub fn binary(&mut self, b: &[u8]) {
        let Some((&[kind, a, b_, c, d], data)) = b.split_first_chunk::<5>() else { return };
        if kind != BinKind::Terminal as u8 {
            return;
        }
        if let Some(s) = self.shown.get(&u32::from_le_bytes([a, b_, c, d])) {
            // Whoever types decides the size.
            s.terminal.resize(s.size.0, s.size.1);
            s.terminal.write(data);
        }
    }

    fn show(&mut self, terminal: Arc<Terminal>, size: (u16, u16)) {
        terminal.resize(size.0, size.1);
        let info = terminal.info();
        self.send(ServerMsg::TerminalOpened { terminal: info });
        let (id, mut view) = (terminal.id, terminal.view());
        let (print, out, internet) = (self.print.clone(), self.out.clone(), self.internet);
        let printing = tokio::spawn(async move {
            while let Some(data) = view.next().await {
                let size = data.len() as u64;
                let msg = [&[BinKind::Terminal as u8][..], &id.to_le_bytes(), &data].concat();
                if print.send(msg).await.is_err() {
                    return;
                }
                // What is printed in the next moment goes out together, and a
                // program that never stops printing can't eat a data plan.
                let pause = if internet { 30 + size / 60 } else { 8 };
                tokio::time::sleep(Duration::from_millis(pause)).await;
            }
            let _ = out.send(text(&ServerMsg::TerminalClosed { id })).await;
        });
        self.shown.insert(id, Shown { terminal, size, printing });
    }
}

const COMMAND: Modifier = if cfg!(target_os = "macos") { Modifier::Meta } else { Modifier::Ctrl };

fn press(state: &AppState, view: View, (key, modifier): (NamedKey, Modifier)) {
    let event = InputEvent::Key { key, modifiers: vec![modifier] };
    let _ = state.input.lock().unwrap().send(InputCmd::Event { event, view });
}

/// Copies what is selected on the computer and returns it.
fn copy_selected(state: &AppState, view: View) -> Result<Option<String>, String> {
    let before = state.clipboard.get()?;
    #[cfg(target_os = "linux")]
    match crate::clipboard::latest() {
        crate::clipboard::Latest::Selected => {
            if let Some(selected) = state.clipboard.selected() {
                state.clipboard.copy(selected.clone())?;
                return Ok(Some(selected));
            }
        }
        crate::clipboard::Latest::Copied => return Ok(before),
        // A terminal would have told; it takes the shortcut for typing.
        crate::clipboard::Latest::Unknown if terminal_in_front() => return Ok(before),
        crate::clipboard::Latest::Unknown => {}
    }
    // Linux: Ctrl+C would stop the program in a terminal.
    press(state, view, if cfg!(target_os = "linux") {
        (NamedKey::Insert, Modifier::Ctrl)
    } else {
        (NamedKey::Char('c'), COMMAND)
    });
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(60));
        let now = state.clipboard.get()?;
        if now != before {
            return Ok(now);
        }
    }
    Ok(before)
}

#[cfg(target_os = "linux")]
fn terminal_in_front() -> bool {
    const TERMINALS: [&str; 12] = [
        "term", "konsole", "kitty", "alacritty", "tilix", "urxvt", "rxvt", "foot", "ghostty", "guake", "tilda", "ptyxis",
    ];
    let app = Windows::connect().and_then(|w| w.active_app()).unwrap_or_default().to_lowercase();
    app == "st" || TERMINALS.iter().any(|t| app.contains(t))
}

/// Returns the name of what is watched now.
fn watch(state: &Arc<AppState>, source: Source, quiet: Option<Duration>) -> Option<String> {
    *state.watch.lock().unwrap() = None; // stops the one before
    let quiet = quiet?;
    let name = match source {
        Source::Window(id) => {
            let all = Windows::connect().and_then(|w| w.list()).unwrap_or_default();
            all.into_iter().find(|w| w.id == id).map(|w| if w.title.is_empty() { w.app } else { w.title })
        }
        _ => None,
    };
    let name: String = name.unwrap_or_else(|| "The screen".into()).chars().take(60).collect();
    let ended = Arc::downgrade(state);
    let done = move || {
        if let Some(s) = ended.upgrade() {
            *s.watch.lock().unwrap() = None;
        }
    };
    *state.watch.lock().unwrap() = Some(Watch::start(state, source, name.clone(), quiet, done));
    Some(name)
}
