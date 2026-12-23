//! Screen capture → JPEG streaming for one session.
//!
//! Flow control is credit based: the client acks every frame it has shown,
//! and at most `MAX_IN_FLIGHT` frames are unacknowledged. On a slow mobile
//! link this keeps latency low (frames are dropped at the source rather than
//! queued in the network). Identical frames are skipped entirely, and when
//! only part of the screen changed, only that part is sent. An optional data
//! limit is kept the same way: by sending fewer frames.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use enigo::{Enigo, Mouse, Settings};
use protocol::{BinKind, MonitorInfo};
use xcap::Monitor;

use crate::app_window::{Lost, Windows};
use crate::input::{Rect, View};

const MAX_IN_FLIGHT: u32 = 2;
/// Older phone apps don't say how they want the video; start without them after this.
const START_ANYWAY: Duration = Duration::from_secs(2);
const IDLE_POLL: Duration = Duration::from_millis(40);
/// Changes are found per square of this many pixels. A multiple of 16, the
/// largest JPEG block, so the parts join without visible seams.
const TILE: usize = 64;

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
        Self { max_width: 1600, quality: 70, max_fps: 30, patches: false, webp: false, max_bytes_per_sec: 0 }
    }
}

/// State shared between the WebSocket session and its capture thread.
pub struct Shared {
    pub settings: Mutex<StreamSettings>,
    pub source: Mutex<Source>,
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
            ready: AtomicBool::new(false),
            force_frame: AtomicBool::new(true),
            paused: AtomicBool::new(false),
            view: Mutex::new(View { area, window: None }),
        })
    }
}

/// Lists monitors with their global geometry, primary first.
pub fn list_monitors() -> anyhow::Result<(Vec<MonitorInfo>, Vec<Rect>)> {
    let mut mons = Monitor::all()?;
    mons.sort_by_key(|m| !m.is_primary().unwrap_or(false));
    let mut infos = Vec::with_capacity(mons.len());
    let mut rects = Vec::with_capacity(mons.len());
    for (i, m) in mons.iter().enumerate() {
        let rect = Rect { x: m.x()?, y: m.y()?, w: m.width()?, h: m.height()? };
        infos.push(MonitorInfo {
            index: i,
            name: m.friendly_name().or_else(|_| m.name()).unwrap_or_else(|_| format!("Screen {}", i + 1)),
            width: rect.w,
            height: rect.h,
            primary: m.is_primary().unwrap_or(false),
        });
        rects.push(rect);
    }
    Ok((infos, rects))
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

/// Runs until the session ends (credit channel closed or frame sink closed).
/// `window_closed` is called when the window being shown is gone and the main
/// screen takes its place.
pub fn run(
    shared: Arc<Shared>,
    credits: mpsc::Receiver<()>,
    frames: tokio::sync::mpsc::Sender<Vec<u8>>,
    window_closed: impl Fn(),
) {
    let cursor = Enigo::new(&Settings::default()).ok();
    let mut monitors = sorted_monitors();
    let mut windows: Option<Windows> = None;
    let mut window_failures = 0;
    let mut budget = Budget::new(Instant::now());
    let started = Instant::now();

    let mut credit = MAX_IN_FLIGHT;
    let mut frame_id: u32 = 0;
    let mut last_raw: Vec<u8> = Vec::new();
    // The picture the phone has now, at the size it was sent.
    let mut shown = image::RgbaImage::new(0, 0);
    let mut last_cursor = (f32::NAN, f32::NAN);
    let mut last_view = View::default();
    let mut last_sent = Instant::now() - Duration::from_secs(1);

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

        let source = *shared.source.lock().unwrap();
        if monitors.is_empty() {
            tracing::error!("no monitors found");
            std::thread::sleep(Duration::from_secs(1));
            monitors = sorted_monitors();
            continue;
        }

        let captured = match source {
            Source::Window(id) => match capture_window(&mut windows, id) {
                Ok((img, area)) => {
                    window_failures = 0;
                    Ok((img, View { area, window: Some(id) }))
                }
                Err(Lost::Hidden) => {
                    // The phone keeps the last picture; touching it brings the window back.
                    std::thread::sleep(Duration::from_millis(250));
                    continue;
                }
                Err(Lost::Failed(e)) if window_failures < 10 => {
                    tracing::debug!("window capture failed: {e}");
                    window_failures += 1;
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                Err(_) => {
                    window_failures = 0;
                    let mut s = shared.source.lock().unwrap();
                    // Unless the phone chose something else meanwhile.
                    if *s == source {
                        *s = Source::Monitor(0);
                        shared.force_frame.store(true, Ordering::Relaxed);
                        drop(s);
                        window_closed();
                    }
                    continue;
                }
            },
            Source::Monitor(i) => capture_monitors(&monitors, Some(i)),
            Source::AllMonitors => capture_monitors(&monitors, None),
        };
        let (img, view) = match captured {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("capture failed: {e}");
                std::thread::sleep(Duration::from_millis(200));
                // Monitors may have been plugged/unplugged; refresh.
                monitors = sorted_monitors();
                continue;
            }
        };

        let (cx, cy) = cursor_pos(cursor.as_ref(), view.area);
        let forced = shared.force_frame.swap(false, Ordering::Relaxed);
        let unchanged = img.as_raw() == &last_raw;
        let cursor_moved = (cx - last_cursor.0).abs() > 1e-4 || (cy - last_cursor.1).abs() > 1e-4
            || last_cursor.0.is_nan()
            // The window moved: later touches must land in its new place.
            || view != last_view;
        if unchanged && !forced && !cursor_moved {
            std::thread::sleep(IDLE_POLL);
            continue;
        }

        let mut enc_settings = settings;
        if source == Source::AllMonitors {
            // Several screens in one picture: allow more pixels so text stays readable.
            enc_settings.max_width = settings.max_width.saturating_mul(monitors.len().min(3) as u32);
        }
        let can_patch = enc_settings.patches && !forced && !shown.is_empty();
        // `None` = send the whole picture.
        let mut parts: Option<Vec<Area>> = None;
        if can_patch && unchanged {
            parts = Some(Vec::new());
        } else {
            let next = scale(&img, enc_settings.max_width);
            if can_patch && next.dimensions() == shown.dimensions() {
                let areas = changed_areas(&shown, &next);
                if areas.is_empty() && !cursor_moved {
                    // Too small to see at this size.
                    last_raw = img.into_raw();
                    std::thread::sleep(IDLE_POLL);
                    continue;
                }
                let changed: usize = areas.iter().map(|a| a.w * a.h).sum();
                if changed * 2 <= next.width() as usize * next.height() as usize {
                    parts = Some(areas);
                }
            }
            shown = next;
        }

        frame_id = frame_id.wrapping_add(1);
        let msg = match message(&shown, parts.as_deref(), frame_id, (cx, cy), &enc_settings) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("encoding failed: {e}");
                // The phone missed this change: start over with a whole picture.
                shared.force_frame.store(true, Ordering::Relaxed);
                std::thread::sleep(IDLE_POLL);
                continue;
            }
        };
        last_raw = img.into_raw();
        last_cursor = (cx, cy);
        last_view = view;
        *shared.view.lock().unwrap() = view;
        budget.spend(msg.len());

        if frames.blocking_send(msg).is_err() {
            return;
        }
        credit -= 1;
        last_sent = Instant::now();
    }
}

/// The picture at the size it will be sent.
fn scale(img: &image::RgbaImage, max_width: u32) -> image::RgbaImage {
    let (w, h) = img.dimensions();
    let target_w = max_width.clamp(320, 3840).min(w);
    if target_w == w {
        return img.clone();
    }
    let target_h = ((h as u64 * target_w as u64) / w as u64).max(1) as u32;
    // `thumbnail` is a fast area-averaging downscale: crisp enough for text.
    image::imageops::thumbnail(img, target_w, target_h)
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
    parts: Option<&[Area]>,
    frame_id: u32,
    cursor: (f32, f32),
    settings: &StreamSettings,
) -> anyhow::Result<Vec<u8>> {
    let mut msg = Vec::with_capacity(64 * 1024);
    msg.push(if parts.is_some() { BinKind::Patch } else { BinKind::Video } as u8);
    msg.extend_from_slice(&frame_id.to_le_bytes());
    msg.extend_from_slice(&cursor.0.to_le_bytes());
    msg.extend_from_slice(&cursor.1.to_le_bytes());
    let (w, h) = (img.width() as usize, img.height() as usize);
    let Some(parts) = parts else {
        encode(&mut msg, img.as_raw(), w, h, settings)?;
        return Ok(msg);
    };
    for n in [w, h, parts.len()] {
        msg.extend_from_slice(&(n as u16).to_le_bytes());
    }
    let mut pixels = Vec::new();
    for a in parts {
        pixels.clear();
        for row in a.y..a.y + a.h {
            let start = (row * w + a.x) * 4;
            pixels.extend_from_slice(&img.as_raw()[start..start + a.w * 4]);
        }
        msg.extend_from_slice(&(a.x as u16).to_le_bytes());
        msg.extend_from_slice(&(a.y as u16).to_le_bytes());
        let length_at = msg.len();
        msg.extend_from_slice(&[0; 4]);
        encode(&mut msg, &pixels, a.w, a.h, settings)?;
        let length = (msg.len() - length_at - 4) as u32;
        msg[length_at..length_at + 4].copy_from_slice(&length.to_le_bytes());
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

fn cursor_pos(enigo: Option<&Enigo>, view: Rect) -> (f32, f32) {
    match enigo.map(|e| e.location()) {
        Some(Ok((x, y))) => ((x - view.x) as f32 / view.w as f32, (y - view.y) as f32 / view.h as f32),
        _ => (-1.0, -1.0),
    }
}

fn sorted_monitors() -> Vec<Monitor> {
    let mut m = Monitor::all().unwrap_or_default();
    m.sort_by_key(|m| !m.is_primary().unwrap_or(false));
    m
}

fn rect_of(m: &Monitor) -> anyhow::Result<Rect> {
    Ok(Rect { x: m.x()?, y: m.y()?, w: m.width()?, h: m.height()? })
}

/// Bounding box of all monitors in global desktop coordinates.
fn union_rect(rects: &[Rect]) -> Rect {
    let x0 = rects.iter().map(|r| r.x).min().unwrap_or(0);
    let y0 = rects.iter().map(|r| r.y).min().unwrap_or(0);
    let x1 = rects.iter().map(|r| r.x + r.w as i32).max().unwrap_or(1);
    let y1 = rects.iter().map(|r| r.y + r.h as i32).max().unwrap_or(1);
    Rect { x: x0, y: y0, w: (x1 - x0).max(1) as u32, h: (y1 - y0).max(1) as u32 }
}

fn capture_window(windows: &mut Option<Windows>, id: u32) -> Result<(image::RgbaImage, Rect), Lost> {
    let w = match windows {
        Some(w) => w,
        None => windows.insert(Windows::connect().map_err(Lost::Failed)?),
    };
    w.capture(id)
}

/// Captures one monitor, or all of them (`None`) laid out as on the desktop.
fn capture_monitors(monitors: &[Monitor], index: Option<usize>) -> anyhow::Result<(image::RgbaImage, View)> {
    let view = |area| View { area, window: None };
    if index.is_some() || monitors.len() == 1 {
        let m = monitors.get(index.unwrap_or(0)).unwrap_or(&monitors[0]);
        return Ok((m.capture_image()?, view(rect_of(m)?)));
    }
    let rects = monitors.iter().map(rect_of).collect::<anyhow::Result<Vec<_>>>()?;
    let bbox = union_rect(&rects);
    let mut canvas = image::RgbaImage::from_pixel(bbox.w, bbox.h, image::Rgba([0, 0, 0, 255]));
    for (m, r) in monitors.iter().zip(&rects) {
        let img = m.capture_image()?;
        image::imageops::replace(&mut canvas, &img, (r.x - bbox.x) as i64, (r.y - bbox.y) as i64);
    }
    Ok((canvas, view(bbox)))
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
        let msg = message(&img, Some(&[]), 7, (0.5, 0.25), &jpeg).unwrap();
        assert_eq!(msg.len(), protocol::VIDEO_HEADER_LEN + 6);
        assert_eq!(msg[0], BinKind::Patch as u8);
        let part = message(&img, Some(&tile), 7, (0.5, 0.25), &jpeg).unwrap();
        let len = u32::from_le_bytes(part[23..27].try_into().unwrap()) as usize;
        assert_eq!(part.len(), 27 + len);
        assert_eq!(part[27..29], [0xFF, 0xD8]);
        let webp = StreamSettings { webp: true, ..jpeg };
        let small = message(&img, Some(&tile), 7, (0.5, 0.25), &webp).unwrap();
        assert_eq!((&small[27..31], &small[35..39]), (&b"RIFF"[..], &b"WEBP"[..]));
        assert!(small.len() < part.len(), "{} < {}", small.len(), part.len());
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
