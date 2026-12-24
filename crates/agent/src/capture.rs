//! Screen capture → JPEG streaming for one session.
//!
//! Flow control is credit based: the client acks every frame it has shown,
//! and at most `MAX_IN_FLIGHT` frames are unacknowledged. On a slow mobile
//! link this keeps latency low (frames are dropped at the source rather than
//! queued in the network). Identical frames are skipped entirely, and when
//! only part of the screen changed, only that part is sent. Text that scrolled
//! is not sent again: the phone is told to move what it has. An optional data
//! limit is kept by sending fewer frames.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use enigo::{Enigo, Mouse, Settings};
use protocol::{BinKind, MonitorInfo, Region};
use rayon::prelude::*;

use crate::app_window::{part_of, Lost, Windows};
use crate::input::{Rect, View};
use crate::screen::{Raw, Screens};

const MAX_IN_FLIGHT: u32 = 2;
/// Older phone apps don't say how they want the video; start without them after this.
const START_ANYWAY: Duration = Duration::from_secs(2);
/// How often to look for changes, by how long nothing changed.
fn idle_poll(quiet: Duration, quick: bool) -> Duration {
    Duration::from_millis(match quiet.as_secs() {
        0..3 if quick => 12,
        0..30 => 40,
        _ => 80,
    })
}
/// How often to look for plugged and unplugged screens.
const SCREENS_CHECK: Duration = Duration::from_secs(2);
/// Changes are found per square of this many pixels. A multiple of 16, the
/// largest JPEG block, so the parts join without visible seams.
const TILE: usize = 64;
/// Larger parts are cut into strips this high, to compress them at the same time.
const STRIP: usize = 4 * TILE;

#[derive(Debug, Clone, Copy)]
pub struct StreamSettings {
    pub max_width: u32,
    pub quality: u8,
    pub max_fps: u32,
    /// Send only the changed parts of the picture.
    pub patches: bool,
    /// WebP instead of JPEG.
    pub webp: bool,
    /// 0 = no limit.
    pub max_bytes_per_sec: u32,
    /// The phone can move parts of the picture it has.
    pub moves: bool,
}

/// What to capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Monitor(usize),
    /// Side by side in one picture.
    AllMonitors,
    Window(u32),
}

impl Default for StreamSettings {
    fn default() -> Self {
        Self { max_width: 1600, quality: 70, max_fps: 30, patches: false, webp: false, max_bytes_per_sec: 0, moves: false }
    }
}

/// State shared between the WebSocket session and its capture thread.
pub struct Shared {
    pub settings: Mutex<StreamSettings>,
    pub source: Mutex<Source>,
    /// The part of the view the phone is zoomed to.
    pub region: Mutex<Option<Region>>,
    /// The phone has said how it wants the video.
    pub ready: AtomicBool,
    /// Set when the next frame must be sent even if the screen is unchanged.
    pub force_frame: AtomicBool,
    /// Video paused by the phone (app in background): capture nothing.
    pub paused: AtomicBool,
    /// What the last picture sent shows. Touches are relative to what the phone
    /// shows, so this stays right when screens or windows change.
    pub view: Mutex<View>,
}

impl Shared {
    pub fn new(area: Rect) -> Arc<Self> {
        Arc::new(Self {
            settings: Mutex::new(StreamSettings::default()),
            source: Mutex::new(Source::Monitor(0)),
            region: Mutex::new(None),
            ready: AtomicBool::new(false),
            force_frame: AtomicBool::new(true),
            paused: AtomicBool::new(false),
            view: Mutex::new(View { area, window: None }),
        })
    }
}

/// Lists monitors with their global geometry, primary first.
pub fn list_monitors() -> anyhow::Result<(Vec<MonitorInfo>, Vec<Rect>)> {
    let s = Screens::connect()?;
    Ok((s.infos, s.rects))
}

pub enum Event {
    /// The window being shown is gone and the main screen takes its place.
    WindowClosed,
    /// Screens were plugged, unplugged or changed their size.
    Monitors(Vec<MonitorInfo>),
}

/// Keeps the average data rate under a limit. Unused data adds up to a small
/// reserve, so the first pictures after a quiet moment are not held back.
struct Budget {
    left: f64,
    at: Instant,
}

impl Budget {
    const RESERVE: f64 = 600_000.0;

    fn new(now: Instant) -> Self {
        Self { left: Self::RESERVE, at: now }
    }

    fn spend(&mut self, bytes: usize) {
        self.left -= bytes as f64;
    }

    /// How long to wait before the next picture may be sent.
    fn wait(&mut self, bytes_per_sec: u32, now: Instant) -> Duration {
        let rate = bytes_per_sec as f64;
        self.left = (self.left + now.duration_since(self.at).as_secs_f64() * rate).min(Self::RESERVE);
        self.at = now;
        if bytes_per_sec == 0 {
            self.left = Self::RESERVE;
        }
        if self.left >= 0.0 { Duration::ZERO } else { Duration::from_secs_f64(-self.left / rate) }
    }
}

/// Reads the pixels of what the phone wants to see.
pub struct Camera {
    screens: Option<Screens>,
    windows: Option<Windows>,
    checked: Instant,
}

/// Why there is no picture.
pub enum NoPicture {
    WindowClosed,
    /// Minimized, or on another workspace.
    WindowHidden,
    Failed(String),
}

impl Camera {
    pub fn new() -> Self {
        Self { screens: None, windows: None, checked: Instant::now() }
    }

    fn screens(&mut self) -> anyhow::Result<&mut Screens> {
        match &mut self.screens {
            Some(s) => Ok(s),
            none => Ok(none.insert(Screens::connect()?)),
        }
    }

    fn quick(&self) -> bool {
        self.screens.as_ref().is_some_and(|s| s.quick())
    }

    /// The new list, when screens were plugged or unplugged since the last call.
    fn new_monitors(&mut self) -> Option<Vec<MonitorInfo>> {
        let s = self.screens.as_mut().filter(|s| s.quick())?;
        if self.checked.elapsed() < SCREENS_CHECK {
            return None;
        }
        self.checked = Instant::now();
        s.refresh().ok()?.then(|| s.infos.clone())
    }

    pub fn take(&mut self, source: Source, region: Option<Region>, out: &mut Raw) -> Result<View, NoPicture> {
        let index = match source {
            Source::Window(id) => {
                let windows = match &mut self.windows {
                    Some(w) => w,
                    none => none.insert(Windows::connect().map_err(NoPicture::Failed)?),
                };
                return match windows.capture(id, region, out) {
                    Ok(area) => Ok(View { area, window: Some(id) }),
                    Err(Lost::Gone) => Err(NoPicture::WindowClosed),
                    Err(Lost::Hidden) => Err(NoPicture::WindowHidden),
                    Err(Lost::Failed(e)) => Err(NoPicture::Failed(e)),
                };
            }
            Source::Monitor(i) => Some(i),
            Source::AllMonitors => None,
        };
        let grabbed = self.screens().and_then(|s| {
            let area = s.area(index);
            s.grab(part_of(area, region), out)?;
            Ok(View { area, window: None })
        });
        grabbed.map_err(|e| {
            self.screens = None; // connect again: monitors may have changed
            NoPicture::Failed(e.to_string())
        })
    }
}

/// Runs until the session ends (credit channel closed or frame sink closed).
pub fn run(
    shared: Arc<Shared>,
    credits: mpsc::Receiver<()>,
    frames: tokio::sync::mpsc::Sender<Vec<u8>>,
    event: impl Fn(Event),
) {
    let cursor = Enigo::new(&Settings::default()).ok();
    let mut camera = Camera::new();
    let mut failures = 0;
    let mut budget = Budget::new(Instant::now());
    let started = Instant::now();

    let mut credit = MAX_IN_FLIGHT;
    let mut frame_id: u32 = 0;
    let (mut raw, mut last_raw) = (Raw::default(), Raw::default());
    // The picture the phone has now, at the size it was sent.
    let mut shown = image::RgbaImage::new(0, 0);
    let mut last_cursor = (f32::NAN, f32::NAN);
    let mut last_view = View::default();
    let mut last_region = None;
    let mut last_sent = Instant::now() - Duration::from_secs(1);
    let mut last_change = Instant::now();

    loop {
        // Collect acks; block when we have no credit left.
        loop {
            match credits.try_recv() {
                Ok(()) => credit = (credit + 1).min(MAX_IN_FLIGHT),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
        if credit == 0 {
            match credits.recv() {
                Ok(()) => credit = 1,
                Err(_) => return,
            }
        }

        if shared.paused.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(150));
            continue;
        }
        if !shared.ready.load(Ordering::Relaxed) && started.elapsed() < START_ANYWAY {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }

        let settings = *shared.settings.lock().unwrap();
        let min_interval = Duration::from_millis(1000 / settings.max_fps.clamp(1, 60) as u64);
        let since = last_sent.elapsed();
        if since < min_interval {
            std::thread::sleep(min_interval - since);
        }
        // A new view is shown at once; everything else waits for its share.
        let wait = budget.wait(settings.max_bytes_per_sec, Instant::now());
        if !wait.is_zero() && !shared.force_frame.load(Ordering::Relaxed) {
            std::thread::sleep(wait.min(Duration::from_millis(100)));
            continue;
        }

        if let Some(monitors) = camera.new_monitors() {
            shared.force_frame.store(true, Ordering::Relaxed);
            event(Event::Monitors(monitors));
        }
        // Before reading what to show: a choice made meanwhile sets it again.
        let forced = shared.force_frame.swap(false, Ordering::Relaxed);
        let source = *shared.source.lock().unwrap();
        let region = *shared.region.lock().unwrap();
        let view = match camera.take(source, region, &mut raw) {
            Ok(v) => {
                failures = 0;
                v
            }
            Err(why) => {
                shared.force_frame.fetch_or(forced, Ordering::Relaxed);
                failures += 1;
                match (source, why) {
                    // The phone keeps the last picture; touching it brings the window back.
                    (_, NoPicture::WindowHidden) => std::thread::sleep(Duration::from_millis(250)),
                    (Source::Window(_), NoPicture::Failed(e)) if failures < 10 => {
                        tracing::debug!("window capture failed: {e}");
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    (Source::Window(_), _) => {
                        failures = 0;
                        let mut s = shared.source.lock().unwrap();
                        // Unless the phone chose something else meanwhile.
                        if *s == source {
                            *s = Source::Monitor(0);
                            *shared.region.lock().unwrap() = None;
                            shared.force_frame.store(true, Ordering::Relaxed);
                            drop(s);
                            event(Event::WindowClosed);
                        }
                    }
                    (_, NoPicture::Failed(e)) => {
                        tracing::warn!("capture failed: {e}");
                        std::thread::sleep(Duration::from_millis(if failures < 10 { 200 } else { 2000 }));
                    }
                    (_, NoPicture::WindowClosed) => {}
                }
                continue;
            }
        };

        let (cx, cy) = cursor_pos(cursor.as_ref(), view.area);
        let forced = forced || region != last_region;
        let unchanged = raw == last_raw;
        let cursor_moved = (cx - last_cursor.0).abs() > 1e-4 || (cy - last_cursor.1).abs() > 1e-4
            || last_cursor.0.is_nan()
            // The window moved: later touches must land in its new place.
            || view != last_view;
        if unchanged && !forced && !cursor_moved {
            std::thread::sleep(idle_poll(last_change.elapsed(), camera.quick()));
            continue;
        }
        last_change = Instant::now();

        let mut enc_settings = settings;
        if source == Source::AllMonitors {
            // Several screens in one picture: allow more pixels so text stays readable.
            let screens = camera.screens.as_ref().map_or(1, |s| s.rects.len());
            enc_settings.max_width = settings.max_width.saturating_mul(screens.min(3) as u32);
        }
        let can_patch = enc_settings.patches && !forced && !shown.is_empty();
        let mut content = Content::Whole;
        if can_patch && unchanged {
            content = Content::Changes { moved: None, parts: Vec::new() };
        } else {
            let next = match raw.scaled(enc_settings.max_width) {
                Ok(n) => n,
                Err(e) => {
                    tracing::warn!("scaling failed: {e}");
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
            };
            if can_patch && next.dimensions() == shown.dimensions() {
                let (moved, parts) = changes(&mut shown, &next, enc_settings.moves);
                if moved.is_none() && parts.is_empty() && !cursor_moved {
                    // Too small to see at this size.
                    std::mem::swap(&mut raw, &mut last_raw);
                    std::thread::sleep(idle_poll(Duration::ZERO, camera.quick()));
                    continue;
                }
                content = Content::Changes { moved, parts };
            }
            shown = next;
        }

        frame_id = frame_id.wrapping_add(1);
        let msg = match message(&shown, &content, region, frame_id, (cx, cy), &enc_settings) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("encoding failed: {e}");
                // The phone missed this change: start over with a whole picture.
                shared.force_frame.store(true, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(40));
                continue;
            }
        };
        std::mem::swap(&mut raw, &mut last_raw);
        last_cursor = (cx, cy);
        last_view = view;
        last_region = region;
        *shared.view.lock().unwrap() = view;
        budget.spend(msg.len());

        if frames.blocking_send(msg).is_err() {
            return;
        }
        credit -= 1;
        last_sent = Instant::now();
    }
}

/// What to send of a picture.
enum Content {
    Whole,
    /// The difference to the picture before; nothing = only the cursor moved.
    Changes { moved: Option<Move>, parts: Vec<Area> },
}

/// The area takes the pixels that were `from_dy` lower (negative: higher).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Move {
    to: Area,
    from_dy: isize,
}

/// How to get from the picture `old` to `new`. `old` is changed on the way.
fn changes(old: &mut image::RgbaImage, new: &image::RgbaImage, moves: bool) -> (Option<Move>, Vec<Area>) {
    let size = |parts: &[Area]| parts.iter().map(|a| a.w * a.h).sum::<usize>();
    let parts = changed_areas(old, new);
    if !moves || size(&parts) < 40 * TILE * TILE / 2 {
        return (None, parts); // too small to be worth looking for
    }
    let Some(m) = find_move(old, new, &parts) else { return (None, parts) };
    apply_move(old, m);
    let rest = changed_areas(old, new);
    if size(&rest) * 4 < size(&parts) * 3 {
        return (Some(m), rest);
    }
    // Not worth it. The parts still cover everything that is different from
    // the picture the phone has, which was not touched.
    (None, parts)
}

fn apply_move(img: &mut image::RgbaImage, m: Move) {
    let stride = img.width() as usize * 4;
    let line = m.to.w * 4;
    let px: &mut [u8] = img;
    let mut copy = |y: usize| {
        let from = (y as isize + m.from_dy) as usize * stride + m.to.x * 4;
        px.copy_within(from..from + line, y * stride + m.to.x * 4);
    };
    // Never overwrite rows that are still needed.
    let rows = m.to.y..m.to.y + m.to.h;
    if m.from_dy > 0 { rows.for_each(&mut copy) } else { rows.rev().for_each(&mut copy) }
}

/// Finds text or another surface that scrolled up or down.
fn find_move(old: &image::RgbaImage, new: &image::RgbaImage, parts: &[Area]) -> Option<Move> {
    const MIN_ROWS: usize = 40;
    let y0 = parts.iter().map(|a| a.y).min()?;
    let y1 = parts.iter().map(|a| a.y + a.h).max()?;
    let x0 = parts.iter().map(|a| a.x).min()?;
    let x1 = parts.iter().map(|a| a.x + a.w).max()?;
    if y1 - y0 < 2 * MIN_ROWS {
        return None;
    }
    let stride = new.width() as usize * 4;
    // Each column of tiles votes for how far its rows moved. Only rows that
    // look like no other count: empty lines fit everywhere.
    let columns: Vec<Votes> = (x0..x1)
        .step_by(TILE)
        .collect::<Vec<_>>()
        .into_par_iter()
        .map(|x| {
            let w = TILE.min(x1 - x);
            let row = |img: &image::RgbaImage, y: usize| hash(&img.as_raw()[y * stride + x * 4..][..w * 4]);
            let mut before = std::collections::HashMap::with_capacity(y1 - y0);
            for y in y0..y1 {
                before.entry(row(old, y)).and_modify(|e| *e = None).or_insert(Some(y));
            }
            let mut votes = Votes::new();
            for y in y0..y1 {
                if let Some(Some(was)) = before.get(&row(new, y)) {
                    let v = votes.entry(*was as isize - y as isize).or_insert((0, y, y));
                    *v = (v.0 + 1, v.1.min(y), v.2.max(y));
                }
            }
            votes
        })
        .collect();
    let mut total = std::collections::HashMap::<isize, usize>::new();
    for (dy, v) in columns.iter().flatten().filter(|(dy, _)| **dy != 0) {
        *total.entry(*dy).or_default() += v.0;
    }
    let (from_dy, _) = total.into_iter().max_by_key(|(dy, n)| (*n, -dy.abs()))?;
    let agree: Vec<(usize, (usize, usize, usize))> = columns
        .iter()
        .enumerate()
        .filter_map(|(i, v)| Some((i, *v.get(&from_dy)?)))
        .filter(|(_, v)| v.0 >= 8)
        .collect();
    let top = agree.iter().map(|(_, v)| v.1).min()?;
    let bottom = agree.iter().map(|(_, v)| v.2 + 1).max()?;
    if bottom - top < MIN_ROWS {
        return None;
    }
    let left = x0 + agree.first()?.0 * TILE;
    let right = (x0 + (agree.last()?.0 + 1) * TILE).min(x1);
    Some(Move { to: Area { x: left, y: top, w: right - left, h: bottom - top }, from_dy })
}

/// Distance → (rows, first row, last row).
type Votes = std::collections::HashMap<isize, (usize, usize, usize)>;

/// Quick, and good enough to tell rows of pixels apart; a wrong guess only
/// means that a part is sent which could have been moved.
fn hash(bytes: &[u8]) -> u64 {
    let (words, rest) = bytes.as_chunks::<8>();
    let mix = |h: u64, w: u64| (h.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
    let h = words.iter().fold(0, |h, w| mix(h, u64::from_le_bytes(*w)));
    rest.iter().fold(h, |h, b| mix(h, *b as u64))
}

/// A rectangle of a picture, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Area {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

/// Rectangles (made of whole tiles) that cover every difference between two
/// pictures of the same size.
fn changed_areas(old: &image::RgbaImage, new: &image::RgbaImage) -> Vec<Area> {
    let (w, h) = (new.width() as usize, new.height() as usize);
    let (old, new) = (old.as_raw(), new.as_raw());
    let mut done: Vec<Area> = Vec::new();
    // Areas that reach the previous row of tiles and may still grow down.
    let mut open: Vec<Area> = Vec::new();
    let mut dirty = vec![false; w.div_ceil(TILE)];
    for y in (0..h).step_by(TILE) {
        let tile_h = TILE.min(h - y);
        dirty.fill(false);
        for row in y..y + tile_h {
            let line = row * w * 4..(row + 1) * w * 4;
            let (a, b) = (&old[line.clone()], &new[line]);
            if a == b {
                continue; // the common case, and a fast comparison
            }
            for (d, (a, b)) in dirty.iter_mut().zip(a.chunks(TILE * 4).zip(b.chunks(TILE * 4))) {
                *d = *d || a != b;
            }
        }
        let mut row_areas: Vec<Area> = Vec::new();
        let mut col = 0;
        while col < dirty.len() {
            if !dirty[col] {
                col += 1;
                continue;
            }
            let start = col;
            while col < dirty.len() && dirty[col] {
                col += 1;
            }
            let x = start * TILE;
            row_areas.push(Area { x, y, w: (col * TILE).min(w) - x, h: tile_h });
        }
        // Continue the area above when it is exactly as wide.
        for a in &mut row_areas {
            if let Some(i) = open.iter().position(|o| o.x == a.x && o.w == a.w) {
                let above = open.swap_remove(i);
                *a = Area { y: above.y, h: above.h + a.h, ..above };
            }
        }
        done.append(&mut open);
        open = row_areas;
    }
    done.append(&mut open);
    done
}

/// Builds the binary message (layout in the `protocol` crate).
fn message(
    img: &image::RgbaImage,
    content: &Content,
    region: Option<Region>,
    frame_id: u32,
    cursor: (f32, f32),
    settings: &StreamSettings,
) -> anyhow::Result<Vec<u8>> {
    let mut msg = Vec::with_capacity(64 * 1024);
    let kind = match content {
        Content::Whole if region.is_some() => BinKind::Region,
        Content::Whole => BinKind::Video,
        Content::Changes { moved: Some(_), .. } => BinKind::Moved,
        Content::Changes { .. } => BinKind::Patch,
    };
    msg.push(kind as u8);
    msg.extend_from_slice(&frame_id.to_le_bytes());
    msg.extend_from_slice(&cursor.0.to_le_bytes());
    msg.extend_from_slice(&cursor.1.to_le_bytes());
    let (w, h) = (img.width() as usize, img.height() as usize);
    let Content::Changes { moved, parts } = content else {
        if let Some(r) = region {
            for n in [r.x, r.y, r.w, r.h] {
                msg.extend_from_slice(&n.to_le_bytes());
            }
        }
        encode(&mut msg, img.as_raw(), w, h, settings)?;
        return Ok(msg);
    };
    let mut number = |n: usize| msg.extend_from_slice(&(n as u16).to_le_bytes());
    number(w);
    number(h);
    if let Some(Move { to, from_dy }) = moved {
        number(1);
        [to.x, to.y, to.w, to.h].into_iter().for_each(&mut number);
        number(*from_dy as i16 as u16 as usize);
    }
    let strips: Vec<Area> = parts
        .iter()
        .flat_map(|a| {
            (0..a.h).step_by(STRIP).map(|dy| Area { y: a.y + dy, h: STRIP.min(a.h - dy), ..*a })
        })
        .collect();
    number(strips.len());
    let encoded: Vec<Vec<u8>> = strips
        .par_iter()
        .map(|a| {
            let mut pixels = Vec::with_capacity(a.w * a.h * 4);
            for row in a.y..a.y + a.h {
                let start = (row * w + a.x) * 4;
                pixels.extend_from_slice(&img.as_raw()[start..start + a.w * 4]);
            }
            let mut out = Vec::new();
            encode(&mut out, &pixels, a.w, a.h, settings)?;
            Ok(out)
        })
        .collect::<anyhow::Result<_>>()?;
    for (a, data) in strips.iter().zip(encoded) {
        msg.extend_from_slice(&(a.x as u16).to_le_bytes());
        msg.extend_from_slice(&(a.y as u16).to_le_bytes());
        msg.extend_from_slice(&(data.len() as u32).to_le_bytes());
        msg.extend_from_slice(&data);
    }
    Ok(msg)
}

fn encode(out: &mut Vec<u8>, rgba: &[u8], w: usize, h: usize, settings: &StreamSettings) -> anyhow::Result<()> {
    if settings.webp {
        let mut config = webp::WebPConfig::new().map_err(|_| anyhow::anyhow!("WebP is not available"))?;
        config.quality = settings.quality.clamp(5, 95) as f32;
        // Slower methods make the picture 3% smaller for twice the time.
        config.method = 2;
        let picture = webp::Encoder::from_rgba(rgba, w as u32, h as u32)
            .encode_advanced(&config)
            .map_err(|e| anyhow::anyhow!("WebP: {e:?}"))?;
        out.extend_from_slice(&picture);
        return Ok(());
    }
    let enc = jpeg_encoder::Encoder::new(out, settings.quality.clamp(20, 95));
    enc.encode(rgba, w as u16, h as u16, jpeg_encoder::ColorType::Rgba)?;
    Ok(())
}

/// A picture for a notification: 640 pixels wide, base64.
pub fn small_jpeg(raw: &Raw) -> Option<String> {
    use base64::Engine;
    let img = raw.scaled(640).ok()?;
    let mut jpeg = Vec::new();
    let settings = StreamSettings { quality: 60, webp: false, ..Default::default() };
    encode(&mut jpeg, img.as_raw(), img.width() as usize, img.height() as usize, &settings).ok()?;
    Some(base64::engine::general_purpose::STANDARD.encode(jpeg))
}

pub fn small_screenshot() -> Option<String> {
    let mut raw = Raw::default();
    Camera::new().take(Source::Monitor(0), None, &mut raw).ok()?;
    small_jpeg(&raw)
}

fn cursor_pos(enigo: Option<&Enigo>, view: Rect) -> (f32, f32) {
    match enigo.map(|e| e.location()) {
        Some(Ok((x, y))) => ((x - view.x) as f32 / view.w as f32, (y - view.y) as f32 / view.h as f32),
        _ => (-1.0, -1.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: u32 = 300; // not a multiple of the tile size, on purpose
    const H: u32 = 200;

    fn changed(points: &[(u32, u32)]) -> Vec<Area> {
        let old = image::RgbaImage::from_pixel(W, H, image::Rgba([9, 9, 9, 255]));
        let mut new = old.clone();
        for (x, y) in points {
            new.put_pixel(*x, *y, image::Rgba([200, 0, 0, 255]));
        }
        let areas = changed_areas(&old, &new);
        for (x, y) in points {
            let inside = |a: &&Area| (a.x..a.x + a.w).contains(&(*x as usize)) && (a.y..a.y + a.h).contains(&(*y as usize));
            assert_eq!(areas.iter().filter(inside).count(), 1, "({x},{y}) in exactly one of {areas:?}");
        }
        for a in &areas {
            assert!(a.x + a.w <= W as usize && a.y + a.h <= H as usize, "{a:?} fits the picture");
        }
        areas
    }

    #[test]
    fn finds_only_what_changed() {
        assert_eq!(changed(&[]), []);
        assert_eq!(changed(&[(70, 10)]), [Area { x: 64, y: 0, w: 64, h: 64 }]);
        // The last tiles are cut at the picture's edge.
        assert_eq!(changed(&[(299, 199)]), [Area { x: 256, y: 192, w: 44, h: 8 }]);
    }

    #[test]
    fn joins_neighbouring_tiles() {
        assert_eq!(changed(&[(10, 10), (70, 10), (10, 70), (70, 70)]), [Area { x: 0, y: 0, w: 128, h: 128 }]);
        // Same column with a gap between: two parts.
        assert_eq!(changed(&[(10, 10), (10, 150)]).len(), 2);
        // Different widths don't join, and nothing is lost.
        assert_eq!(changed(&[(10, 10), (70, 10), (10, 70)]).len(), 2);
    }

    #[test]
    fn a_moved_cursor_costs_a_few_bytes() {
        let img = image::RgbaImage::from_pixel(W, H, image::Rgba([40, 80, 120, 255]));
        let jpeg = StreamSettings::default();
        let tile = [Area { x: 64, y: 0, w: 64, h: 64 }];
        let changes = |parts: &[Area]| Content::Changes { moved: None, parts: parts.to_vec() };
        let msg = message(&img, &changes(&[]), None, 7, (0.5, 0.25), &jpeg).unwrap();
        assert_eq!(msg.len(), protocol::VIDEO_HEADER_LEN + 6);
        assert_eq!(msg[0], BinKind::Patch as u8);
        let part = message(&img, &changes(&tile), None, 7, (0.5, 0.25), &jpeg).unwrap();
        let len = u32::from_le_bytes(part[23..27].try_into().unwrap()) as usize;
        assert_eq!(part.len(), 27 + len);
        assert_eq!(part[27..29], [0xFF, 0xD8]);
        let webp = StreamSettings { webp: true, ..jpeg };
        let small = message(&img, &changes(&tile), None, 7, (0.5, 0.25), &webp).unwrap();
        assert_eq!((&small[27..31], &small[35..39]), (&b"RIFF"[..], &b"WEBP"[..]));
        assert!(small.len() < part.len(), "{} < {}", small.len(), part.len());
    }

    /// Something like text: every row different, with empty lines between.
    fn text(w: u32, h: u32, scrolled: u32) -> image::RgbaImage {
        image::RgbaImage::from_fn(w, h, |x, y| {
            let line = (y + scrolled) as u64;
            let ink = line % 20 < 14 && hash(&[line.to_le_bytes(), (x as u64 / 3).to_le_bytes()].concat()) >> 40 & 3 == 0;
            image::Rgba(if ink { [230, 230, 230, 255] } else { [20, 20, 30, 255] })
        })
    }

    #[test]
    fn scrolled_text_is_moved_not_sent() {
        for (before, after) in [(0, 57), (300, 243)] {
            let mut old = text(1000, 700, before);
            let mut new = text(1000, 700, after);
            // A title bar that stays, and a scroll bar that moves its own way.
            for (img, bar) in [(&mut old, 100), (&mut new, 150)] {
                for (x, y, p) in img.enumerate_pixels_mut() {
                    if y < 40 {
                        *p = image::Rgba([90, 90, 90, 255]);
                    } else if x > 990 {
                        p.0 = if (bar..bar + 80).contains(&y) { [200; 4] } else { [50; 4] };
                    }
                }
            }
            let phone = old.clone();
            let (moved, parts) = changes(&mut old, &new, true);
            let m = moved.expect("a move");
            assert_eq!(m.from_dy, after as isize - before as isize);
            let sent: usize = parts.iter().map(|a| a.w * a.h).sum();
            assert!(sent < 1000 * 700 / 3, "{sent} pixels sent again");
            // The phone gets the same picture.
            let mut phone = phone;
            apply_move(&mut phone, m);
            for a in &parts {
                for (x, y) in (a.y..a.y + a.h).flat_map(|y| (a.x..a.x + a.w).map(move |x| (x as u32, y as u32))) {
                    phone.put_pixel(x, y, *new.get_pixel(x, y));
                }
            }
            assert!(phone == new);
        }
    }

    #[test]
    fn a_different_picture_is_not_a_move() {
        let (mut old, new) = (text(600, 400, 0), text(600, 400, 5000));
        let phone = old.clone();
        let (moved, parts) = changes(&mut old, &new, true);
        assert_eq!(moved, None);
        assert_eq!(parts, changed_areas(&phone, &new));
    }

    #[test]
    fn the_data_limit_holds_over_an_hour() {
        let start = Instant::now();
        let mut budget = Budget::new(start);
        let (rate, picture) = (27_000, 60_000);
        let (mut now, mut sent, mut in_first_second) = (start, 0usize, 0);
        while now < start + Duration::from_secs(3600) {
            let wait = budget.wait(rate, now);
            if wait.is_zero() {
                budget.spend(picture);
                sent += picture;
                in_first_second += (now < start + Duration::from_secs(1)) as u32;
            }
            now += wait.max(Duration::from_millis(33)); // a screen that never rests
        }
        let limit = rate as usize * 3600 + Budget::RESERVE as usize + picture;
        assert!(sent <= limit, "{sent} <= {limit}");
        assert!(sent > limit * 9 / 10, "and is used: {sent}");
        assert!(in_first_second >= 10, "short bursts stay smooth: {in_first_second}");
        assert!(budget.wait(0, now).is_zero(), "0 = no limit");
    }
}

#[cfg(test)]
mod bench {
    use super::*;

    /// Where the time of one picture goes:
    /// `cargo test --release picture_time -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a desktop"]
    fn picture_time() {
        let ms = |name: &str, f: &mut dyn FnMut() -> usize| {
            let t = Instant::now();
            let mut bytes = 0;
            for _ in 0..20 {
                bytes = f();
            }
            println!("{name}: {:.1} ms, {} KB", t.elapsed().as_secs_f64() * 50.0, bytes / 1000);
        };
        let mut camera = Camera::new();
        let mut raw = Raw::default();
        let mut grab = |raw: &mut Raw| assert!(camera.take(Source::Monitor(0), None, raw).is_ok());
        grab(&mut raw);
        let other = raw.clone();
        ms("capture", &mut || {
            grab(&mut raw);
            0
        });
        ms("compare", &mut || (raw == other) as usize);
        for width in [1600, 1920] {
            let small = raw.scaled(width).unwrap();
            let jpeg = StreamSettings::default();
            let webp = StreamSettings { webp: true, quality: 30, ..jpeg };
            let all = Area { x: 0, y: 0, w: small.width() as usize, h: small.height() as usize };
            ms(&format!("scale to {width}"), &mut || raw.scaled(width).unwrap().len());
            ms("changed areas", &mut || changed_areas(&small, &small).len());
            for (name, s) in [("jpeg", jpeg), ("webp", webp)] {
                let send = |c: Content| message(&small, &c, None, 1, (0.0, 0.0), &s).unwrap().len();
                ms(name, &mut || send(Content::Whole));
                ms(&format!("{name}, strips"), &mut || send(Content::Changes { moved: None, parts: vec![all] }));
            }
        }
    }
}
