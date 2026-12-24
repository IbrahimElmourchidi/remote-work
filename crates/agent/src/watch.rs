//! "Tell me when it's done" for programs that can't tell: looks at a window or
//! screen every few seconds and reports when it stops changing.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use crate::capture::{Camera, NoPicture, Source};
use crate::screen::Raw;
use crate::state::{AppState, NewMessage};

const LOOK_EVERY: Duration = Duration::from_millis(1500);
/// Content seen within this time is not news: a blinking cursor, or a spinner
/// that forgot to stop, goes through the same few pictures again and again.
const MEMORY: Duration = Duration::from_secs(60);
const TILE: usize = 64;

/// Runs until it reported something, or until this is dropped.
pub struct Watch {
    pub name: String,
    stop: Arc<AtomicBool>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Watch {
    /// `done` is called when it ends by itself.
    pub fn start(
        state: &Arc<AppState>,
        source: Source,
        name: String,
        quiet: Duration,
        done: impl FnOnce() + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (stopped, state, what) = (stop.clone(), Arc::downgrade(state), name.clone());
        std::thread::Builder::new()
            .name("watch".into())
            .spawn(move || {
                if let Some(end) = look(source, quiet, &stopped) {
                    report(&state, &what, quiet, end);
                    done();
                }
            })
            .expect("spawn watch thread");
        Self { name, stop }
    }
}

enum End {
    Quiet(Raw),
    Closed,
}

fn look(source: Source, quiet: Duration, stop: &AtomicBool) -> Option<End> {
    let mut camera = Camera::new();
    let mut raw = Raw::default();
    let mut news = News::default();
    let mut since = Instant::now();
    let mut hidden = false;
    loop {
        std::thread::sleep(LOOK_EVERY);
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        match camera.take(source, None, &mut raw) {
            Ok(_) => {
                if news.any(&raw, Instant::now()) || hidden {
                    since = Instant::now();
                }
                hidden = false;
                if since.elapsed() >= quiet {
                    return Some(End::Quiet(raw));
                }
            }
            Err(NoPicture::WindowClosed) => return Some(End::Closed),
            // A minimized window can't be seen: wait until it can.
            Err(NoPicture::WindowHidden) => hidden = true,
            Err(NoPicture::Failed(e)) => tracing::debug!("watching: {e}"),
        }
    }
}

fn report(state: &Weak<AppState>, name: &str, quiet: Duration, end: End) {
    let Some(state) = state.upgrade() else { return };
    let message = match end {
        End::Closed => NewMessage { title: format!("{name} was closed"), ..Default::default() },
        End::Quiet(raw) => NewMessage {
            title: format!("{name} stopped changing"),
            body: format!("Nothing moved for {} seconds.", quiet.as_secs()),
            image: crate::capture::small_jpeg(&raw),
            ..Default::default()
        },
    };
    state.send_message(message);
}

/// Remembers what every tile of the picture showed lately.
#[derive(Default)]
struct News {
    hasher: RandomState,
    size: (u32, u32),
    tiles: HashMap<usize, VecDeque<(u64, Instant)>>,
}

impl News {
    /// Whether the picture shows something that was not there before.
    fn any(&mut self, raw: &Raw, now: Instant) -> bool {
        if self.size != (raw.w, raw.h) {
            self.size = (raw.w, raw.h);
            self.tiles.clear();
        }
        let (w, h) = (raw.w as usize, raw.h as usize);
        let mut news = false;
        for (n, (y, x)) in (0..h).step_by(TILE).flat_map(|y| (0..w).step_by(TILE).map(move |x| (y, x))).enumerate() {
            let tile_w = TILE.min(w - x) * 4;
            let content = self.hasher.hash_one(
                (y..(y + TILE).min(h)).map(|row| &raw.px[(row * w + x) * 4..][..tile_w]).collect::<Vec<_>>(),
            );
            let seen = self.tiles.entry(n).or_default();
            seen.retain(|(_, at)| now.duration_since(*at) < MEMORY);
            match seen.iter().position(|(c, _)| *c == content) {
                Some(i) => seen[i].1 = now,
                None => {
                    news = true;
                    seen.push_back((content, now));
                }
            }
        }
        news
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blinking_cursor_is_not_news() {
        let picture = |color: u8, at: usize| {
            let mut px = vec![0; 200 * 150 * 4];
            px[at * 4] = color;
            Raw { px, w: 200, h: 150, bgr: true }
        };
        let mut news = News::default();
        let start = Instant::now();
        let mut look = |raw: Raw, s: u64| news.any(&raw, start + Duration::from_secs(s));
        assert!(look(picture(0, 70), 0));
        assert!(look(picture(255, 70), 2), "the cursor appears");
        for s in 2..40 {
            assert!(!look(picture(if s % 2 == 0 { 0 } else { 255 }, 70), s * 2), "blinking, {s}");
        }
        assert!(look(picture(255, 12_000), 90), "text elsewhere");
        assert!(look(picture(7, 70), 92));
        // The same content again much later is news.
        assert!(look(picture(255, 12_000), 200));
    }
}
