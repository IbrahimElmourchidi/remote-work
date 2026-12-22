//! Screen capture → JPEG streaming for one session.
//!
//! Flow control is credit based: the client acks every frame it has shown,
//! and at most `MAX_IN_FLIGHT` frames are unacknowledged. On a slow mobile
//! link this keeps latency low (frames are dropped at the source rather than
//! queued in the network). Identical frames are skipped entirely.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use enigo::{Enigo, Mouse, Settings};
use protocol::{BinKind, MonitorInfo};
use xcap::Monitor;

use crate::input::Rect;

const MAX_IN_FLIGHT: u32 = 2;
/// `Shared::active_monitor` value meaning "all monitors side by side".
pub const ALL_MONITORS: usize = usize::MAX;
const IDLE_POLL: Duration = Duration::from_millis(40);

#[derive(Debug, Clone, Copy)]
pub struct StreamSettings {
    pub max_width: u32,
    pub quality: u8,
    pub max_fps: u32,
}

impl Default for StreamSettings {
    fn default() -> Self {
        Self { max_width: 1600, quality: 70, max_fps: 30 }
    }
}

/// State shared between the WebSocket session and its capture thread.
pub struct Shared {
    pub settings: Mutex<StreamSettings>,
    pub active_monitor: AtomicUsize,
    /// Set when the next frame must be sent even if the screen is unchanged.
    pub force_frame: AtomicBool,
    /// Video paused by the phone (app in background): capture nothing.
    pub paused: AtomicBool,
    /// Desktop area of the last picture sent. Touches are relative to what the
    /// phone shows, so this stays right when screens or resolutions change.
    pub view: Mutex<Rect>,
}

impl Shared {
    pub fn new(view: Rect) -> Arc<Self> {
        Arc::new(Self {
            settings: Mutex::new(StreamSettings::default()),
            active_monitor: AtomicUsize::new(0),
            force_frame: AtomicBool::new(true),
            paused: AtomicBool::new(false),
            view: Mutex::new(view),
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

/// Runs until the session ends (credit channel closed or frame sink closed).
pub fn run(
    shared: Arc<Shared>,
    credits: mpsc::Receiver<()>,
    frames: tokio::sync::mpsc::Sender<Vec<u8>>,
) {
    let cursor = Enigo::new(&Settings::default()).ok();
    let mut monitors = sorted_monitors();

    let mut credit = MAX_IN_FLIGHT;
    let mut frame_id: u32 = 0;
    let mut last_raw: Vec<u8> = Vec::new();
    let mut last_cursor = (f32::NAN, f32::NAN);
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

        let settings = *shared.settings.lock().unwrap();
        let min_interval = Duration::from_millis(1000 / settings.max_fps.clamp(1, 60) as u64);
        let since = last_sent.elapsed();
        if since < min_interval {
            std::thread::sleep(min_interval - since);
        }

        let idx = shared.active_monitor.load(Ordering::Relaxed);
        if monitors.is_empty() {
            tracing::error!("no monitors found");
            std::thread::sleep(Duration::from_secs(1));
            monitors = sorted_monitors();
            continue;
        }

        let (img, view) = match capture_view(&monitors, idx) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("capture failed: {e}");
                std::thread::sleep(Duration::from_millis(200));
                // Monitors may have been plugged/unplugged; refresh.
                monitors = sorted_monitors();
                continue;
            }
        };

        let (cx, cy) = cursor_pos(cursor.as_ref(), view);
        let forced = shared.force_frame.swap(false, Ordering::Relaxed);
        let unchanged = img.as_raw() == &last_raw;
        let cursor_moved = (cx - last_cursor.0).abs() > 1e-4 || (cy - last_cursor.1).abs() > 1e-4
            || last_cursor.0.is_nan();
        if unchanged && !forced && !cursor_moved {
            std::thread::sleep(IDLE_POLL);
            continue;
        }

        let mut enc_settings = settings;
        if idx == ALL_MONITORS {
            // Several screens in one picture: allow more pixels so text stays readable.
            enc_settings.max_width = settings.max_width.saturating_mul(monitors.len().min(3) as u32);
        }
        let jpeg = match encode(&img, enc_settings) {
            Ok(j) => j,
            Err(e) => {
                tracing::warn!("jpeg encode failed: {e}");
                continue;
            }
        };
        last_raw = img.into_raw();
        last_cursor = (cx, cy);
        *shared.view.lock().unwrap() = view;

        frame_id = frame_id.wrapping_add(1);
        let mut msg = Vec::with_capacity(protocol::VIDEO_HEADER_LEN + jpeg.len());
        msg.push(BinKind::Video as u8);
        msg.extend_from_slice(&frame_id.to_le_bytes());
        msg.extend_from_slice(&cx.to_le_bytes());
        msg.extend_from_slice(&cy.to_le_bytes());
        msg.extend_from_slice(&jpeg);

        if frames.blocking_send(msg).is_err() {
            return;
        }
        credit -= 1;
        last_sent = Instant::now();
    }
}

fn encode(img: &image::RgbaImage, s: StreamSettings) -> anyhow::Result<Vec<u8>> {
    let (w, h) = img.dimensions();
    let target_w = s.max_width.clamp(320, 3840).min(w);
    let scaled;
    let src = if target_w < w {
        let target_h = ((h as u64 * target_w as u64) / w as u64).max(1) as u32;
        // `thumbnail` is a fast area-averaging downscale: crisp enough for text.
        scaled = image::imageops::thumbnail(img, target_w, target_h);
        &scaled
    } else {
        img
    };
    let mut out = Vec::with_capacity(256 * 1024);
    let enc = jpeg_encoder::Encoder::new(&mut out, s.quality.clamp(20, 95));
    enc.encode(src.as_raw(), src.width() as u16, src.height() as u16, jpeg_encoder::ColorType::Rgba)?;
    Ok(out)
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

/// Captures one monitor, or all of them laid out as on the desktop.
/// Returns the picture and the desktop area it covers.
fn capture_view(monitors: &[Monitor], idx: usize) -> anyhow::Result<(image::RgbaImage, Rect)> {
    if idx != ALL_MONITORS || monitors.len() == 1 {
        let m = monitors.get(idx).unwrap_or(&monitors[0]);
        return Ok((m.capture_image()?, rect_of(m)?));
    }
    let rects = monitors.iter().map(rect_of).collect::<anyhow::Result<Vec<_>>>()?;
    let bbox = union_rect(&rects);
    let mut canvas = image::RgbaImage::from_pixel(bbox.w, bbox.h, image::Rgba([0, 0, 0, 255]));
    for (m, r) in monitors.iter().zip(&rects) {
        let img = m.capture_image()?;
        image::imageops::replace(&mut canvas, &img, (r.x - bbox.x) as i64, (r.y - bbox.y) as i64);
    }
    Ok((canvas, bbox))
}
