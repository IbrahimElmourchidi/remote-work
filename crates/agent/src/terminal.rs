//! Terminals that phones, and `rw term` on this computer, look at together.
//!
//! They belong to the agent, not to a connection: a lost connection ends
//! nothing, and whoever comes back sees what was printed meanwhile. Text costs a
//! tiny part of the data a picture of the same terminal would.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize};
use protocol::TerminalInfo;
use tokio::sync::watch;

/// How much of the past is kept for whoever joins later.
const HISTORY: usize = 256 * 1024;
/// Someone further behind than this gets the latest screens instead of everything.
const MAX_BEHIND: u64 = 96 * 1024;
const MAX_TERMINALS: usize = 20;
/// Pieces typed or pasted that wait for the program to read them.
const MAX_UNREAD: usize = 256;

pub struct Terminal {
    pub id: u32,
    shell: String,
    state: Mutex<State>,
    /// Typed by its own thread: writing waits while the program does not read.
    keys: SyncSender<Vec<u8>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    /// Bytes printed so far; `None` once the program ended.
    printed: watch::Sender<Option<u64>>,
}

struct State {
    history: Vec<u8>,
    /// Number of the first byte in `history`.
    start: u64,
    title: String,
    size: (u16, u16),
    last_output: Instant,
}

#[derive(Default)]
pub struct Terminals {
    all: Mutex<BTreeMap<u32, Arc<Terminal>>>,
    next: AtomicU32,
}

impl Terminals {
    pub fn list(&self) -> Vec<TerminalInfo> {
        self.all.lock().unwrap().values().map(|t| t.info()).collect()
    }

    pub fn get(&self, id: u32) -> Option<Arc<Terminal>> {
        self.all.lock().unwrap().get(&id).cloned()
    }

    /// Starts `command`, or the user's shell when it is empty.
    pub fn open(
        self: &Arc<Self>,
        command: &[String],
        dir: Option<PathBuf>,
        cols: u16,
        rows: u16,
    ) -> Result<Arc<Terminal>, String> {
        if self.all.lock().unwrap().len() >= MAX_TERMINALS {
            return Err(format!("{MAX_TERMINALS} terminals are open already. Close one first."));
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let mut cmd = match command {
            [] => CommandBuilder::new_default_prog(),
            [program, args @ ..] => {
                let mut c = CommandBuilder::new(program);
                c.args(args);
                c
            }
        };
        if let Some(dir) = dir.or_else(dirs::home_dir) {
            cmd.cwd(dir);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("RW_TERMINAL", id.to_string());
        let shell = match command {
            [] => std::path::Path::new(&cmd.get_shell()).file_stem().map(|s| s.to_string_lossy().into_owned()),
            [program, ..] => Some(program.clone()),
        }
        .unwrap_or_else(|| "Terminal".into());

        let (cols, rows) = sane(cols, rows);
        let pair = portable_pty::native_pty_system().openpty(pty_size(cols, rows)).map_err(|e| e.to_string())?;
        let mut child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
        drop(pair.slave); // or reading never ends
        let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let mut writer = pair.master.take_writer().map_err(|e| e.to_string())?;
        let (keys, typed) = mpsc::sync_channel::<Vec<u8>>(MAX_UNREAD);
        std::thread::Builder::new()
            .name("terminal-keys".into())
            .spawn(move || {
                for data in typed {
                    if let Err(e) = writer.write_all(&data).and_then(|()| writer.flush()) {
                        tracing::debug!("terminal {id}: {e}");
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let terminal = Arc::new(Terminal {
            id,
            shell,
            state: Mutex::new(State {
                history: Vec::new(),
                start: 0,
                title: String::new(),
                size: (cols, rows),
                last_output: Instant::now(),
            }),
            keys,
            master: Mutex::new(pair.master),
            killer: Mutex::new(child.clone_killer()),
            printed: watch::channel(Some(0)).0,
        });
        self.all.lock().unwrap().insert(id, terminal.clone());

        let reading = terminal.clone();
        let read = std::thread::Builder::new().name("terminal".into()).spawn(move || {
            let mut buf = vec![0u8; 16 * 1024];
            // Windows asks where the cursor is and waits for the answer before it
            // starts the program. Maybe nobody is looking yet, so answer here.
            let mut answered = !cfg!(windows);
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                match without_question(&buf[..n]).filter(|_| !answered) {
                    Some(rest) => {
                        answered = true;
                        reading.write(b"\x1b[1;1R");
                        reading.print(&rest);
                    }
                    None => reading.print(&buf[..n]),
                }
            }
        });
        let (all, ended) = (self.clone(), terminal.clone());
        std::thread::Builder::new()
            .name("terminal-end".into())
            .spawn(move || {
                let _ = child.wait();
                // On Windows reading only ends when the terminal is dropped, so
                // give the last output a moment instead of waiting for the end.
                let until = Instant::now() + Duration::from_millis(500);
                while Instant::now() < until && read.as_ref().is_ok_and(|r| !r.is_finished()) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                all.all.lock().unwrap().remove(&id);
                ended.printed.send_replace(None);
            })
            .map_err(|e| e.to_string())?;
        Ok(terminal)
    }

    /// Whether something was printed lately, i.e. a program is at work.
    pub fn busy(&self, within: Duration) -> bool {
        self.all.lock().unwrap().values().any(|t| t.state.lock().unwrap().last_output.elapsed() < within)
    }

    pub fn close_all(&self) {
        for t in self.all.lock().unwrap().values() {
            t.close();
        }
    }
}

impl Terminal {
    pub fn info(&self) -> TerminalInfo {
        let s = self.state.lock().unwrap();
        TerminalInfo {
            id: self.id,
            title: if s.title.is_empty() { self.shell.clone() } else { s.title.clone() },
            cols: s.size.0,
            rows: s.size.1,
            quiet: s.last_output.elapsed().as_secs(),
        }
    }

    fn print(&self, data: &[u8]) {
        let mut s = self.state.lock().unwrap();
        if let Some(title) = last_title(data) {
            s.title = title;
        }
        s.last_output = Instant::now();
        s.history.extend_from_slice(data);
        if s.history.len() > HISTORY + HISTORY / 4 {
            let cut = after_line_break(&s.history, s.history.len() - HISTORY);
            s.history.drain(..cut);
            s.start += cut as u64;
        }
        let end = s.start + s.history.len() as u64;
        drop(s);
        self.printed.send_replace(Some(end));
    }

    /// Never waits. What a program leaves unread for too long is dropped.
    pub fn write(&self, data: &[u8]) {
        if self.keys.try_send(data.to_vec()).is_err() {
            tracing::debug!("terminal {}: the program does not read what is typed", self.id);
        }
    }

    /// Several screens may show the same terminal: the last one used decides.
    pub fn resize(&self, cols: u16, rows: u16) {
        let size = sane(cols, rows);
        let mut s = self.state.lock().unwrap();
        if s.size != size && self.master.lock().unwrap().resize(pty_size(size.0, size.1)).is_ok() {
            s.size = size;
        }
    }

    pub fn close(&self) {
        let _ = self.killer.lock().unwrap().kill();
    }

    pub fn view(self: &Arc<Self>) -> TerminalView {
        TerminalView { terminal: self.clone(), at: None, printed: self.printed.subscribe(), reset: RESET }
    }
}

/// One place where a terminal is shown.
pub struct TerminalView {
    terminal: Arc<Terminal>,
    /// Number of the next byte to show.
    at: Option<u64>,
    printed: watch::Receiver<Option<u64>>,
    /// Sent before everything is printed again.
    reset: &'static [u8],
}

/// Clears the screen, the history and all modes.
const RESET: &[u8] = b"\x1bc\x1b[3J";

impl TerminalView {
    pub fn clearing_only_the_screen(self) -> Self {
        Self { reset: b"\x1b[0m\x1b[2J\x1b[H", ..self }
    }

    /// Waits for new output; `None` when the program ended.
    pub async fn next(&mut self) -> Option<Vec<u8>> {
        loop {
            let ended = self.printed.borrow_and_update().is_none();
            if let Some(data) = self.missed() {
                return Some(data);
            }
            if ended || self.printed.changed().await.is_err() {
                return None;
            }
        }
    }

    fn missed(&mut self) -> Option<Vec<u8>> {
        let s = self.terminal.state.lock().unwrap();
        let end = s.start + s.history.len() as u64;
        let from = match self.at {
            Some(at) if at == end => return None,
            Some(at) if at >= s.start && end - at <= MAX_BEHIND => at,
            None if end == 0 => return None,
            // Joined just now, or fell behind.
            _ => {
                let keep = s.history.len().min(MAX_BEHIND as usize);
                let from = after_line_break(&s.history, s.history.len() - keep);
                self.at = Some(end);
                return Some([self.reset, &s.history[from..]].concat());
            }
        };
        self.at = Some(end);
        Some(s.history[(from - s.start) as usize..].to_vec())
    }
}

fn sane(cols: u16, rows: u16) -> (u16, u16) {
    (cols.clamp(10, 500), rows.clamp(3, 300))
}

fn pty_size(cols: u16, rows: u16) -> PtySize {
    PtySize { cols, rows, pixel_width: 0, pixel_height: 0 }
}

/// First position at or after `from` that starts a line, so that no escape
/// sequence is cut in half.
fn after_line_break(data: &[u8], from: usize) -> usize {
    if from == 0 {
        return 0;
    }
    data[from..].iter().position(|b| *b == b'\n').map_or(from, |i| from + i + 1)
}

/// `data` without "where is the cursor?" (`ESC [ 6 n`), if that is in it.
fn without_question(data: &[u8]) -> Option<Vec<u8>> {
    const QUESTION: &[u8] = b"\x1b[6n";
    let at = data.windows(QUESTION.len()).position(|w| w == QUESTION)?;
    Some([&data[..at], &data[at + QUESTION.len()..]].concat())
}

/// Programs set the title with `ESC ] 0 ; title BEL` (or `ESC \`).
fn last_title(data: &[u8]) -> Option<String> {
    let start = (0..data.len().saturating_sub(4)).rev().find(|&i| {
        data[i..].starts_with(b"\x1b]0;") || data[i..].starts_with(b"\x1b]2;")
    })? + 4;
    let len = data[start..].iter().position(|b| *b == 0x07 || *b == 0x1b)?;
    let title = String::from_utf8_lossy(&data[start..start + len]);
    Some(title.chars().filter(|c| !c.is_control()).take(120).collect::<String>().trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn read_until(view: &mut TerminalView, what: &str) -> String {
        let mut all = String::new();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !all.contains(what) {
                match view.next().await {
                    Some(d) => all += &String::from_utf8_lossy(&d),
                    None => break,
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no {what:?} in {all:?}"));
        all
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn two_views_of_one_terminal() {
        let all = Arc::new(Terminals::default());
        let sh = ["sh".to_string()];
        let t = all.open(&sh, None, 80, 24).unwrap();
        let mut first = t.view();
        t.write(b"echo one-$((1+1)); stty size\n");
        read_until(&mut first, "24 80").await;
        // Joins later and sees what was printed before.
        let mut second = t.view();
        assert!(read_until(&mut second, "24 80").await.contains("one-2"));
        t.resize(50, 10);
        t.write(b"stty size; exit\n");
        read_until(&mut first, "10 50").await;
        read_until(&mut second, "10 50").await;
        tokio::time::timeout(Duration::from_secs(10), async { while first.next().await.is_some() {} }).await.unwrap();
        assert!(all.list().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_slow_view_skips_ahead() {
        let all = Arc::new(Terminals::default());
        let cmd = ["sh", "-c", "seq 1 200000; echo finished; sleep 5"].map(String::from);
        let t = all.open(&cmd, None, 80, 24).unwrap();
        let mut fast = t.view();
        let mut slow = t.view();
        slow.next().await;
        read_until(&mut fast, "finished").await;
        let late = slow.next().await.unwrap();
        assert!(late.starts_with(RESET) && late.len() <= MAX_BEHIND as usize + RESET.len());
        assert!(String::from_utf8(late).unwrap().contains("199999\r\n200000\r\nfinished"));
        t.close();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pasting_into_a_program_that_does_not_read() {
        let all = Arc::new(Terminals::default());
        let cmd = ["sh", "-c", "stty raw -echo; echo ready; sleep 60"].map(String::from);
        let t = all.open(&cmd, None, 80, 24).unwrap();
        let mut view = t.view();
        read_until(&mut view, "ready").await;
        let started = Instant::now();
        for _ in 0..MAX_UNREAD * 2 {
            t.write(&[b'x'; 10_000]);
        }
        assert!(started.elapsed() < Duration::from_secs(1));
        t.close();
        tokio::time::timeout(Duration::from_secs(5), async { while view.next().await.is_some() {} }).await.unwrap();
        assert!(all.list().is_empty());
    }

    #[test]
    fn titles() {
        assert_eq!(last_title(b"x\x1b]0;one\x07y\x1b]2;two \x1b\\z").as_deref(), Some("two"));
        assert_eq!(last_title(b"\x1b]0;cut off"), None);
        assert_eq!(last_title(b"\x1b"), None);
    }

    #[test]
    fn the_first_question_of_windows() {
        assert_eq!(without_question(b"\x1b[?9001h\x1b[6nC:\\>").as_deref(), Some(&b"\x1b[?9001hC:\\>"[..]));
        assert_eq!(without_question(b"\x1b[6n").as_deref(), Some(&b""[..]));
        assert_eq!(without_question(b"\x1b[6"), None);
    }
}
