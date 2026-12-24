//! Reads the pixels of the screen.
//!
//! On X11 the pixels come through memory shared with the X server and one
//! connection that stays open, several times faster than asking for them over
//! the socket. Everywhere else `xcap` does the work.

use protocol::MonitorInfo;

use crate::input::Rect;

/// Pixels as the system delivers them, 4 bytes each.
#[derive(Default, Clone, PartialEq, Eq)]
pub struct Raw {
    pub px: Vec<u8>,
    pub w: u32,
    pub h: u32,
    /// Blue first (X11) instead of red first.
    pub bgr: bool,
}

impl Raw {
    pub fn from_rgba(img: image::RgbaImage) -> Self {
        let (w, h) = img.dimensions();
        Self { px: img.into_raw(), w, h, bgr: false }
    }

    /// Keeps only a part of the picture.
    pub fn crop(&mut self, r: Rect) {
        let (w, h) = (r.w.min(self.w), r.h.min(self.h));
        let (x, y) = ((r.x.max(0) as u32).min(self.w - w), (r.y.max(0) as u32).min(self.h - h));
        if (w, h) == (self.w, self.h) {
            return;
        }
        let (stride, line) = (self.w as usize * 4, w as usize * 4);
        for row in 0..h as usize {
            let from = (y as usize + row) * stride + x as usize * 4;
            self.px.copy_within(from..from + line, row * line);
        }
        self.px.truncate(line * h as usize);
        (self.w, self.h) = (w, h);
    }

    /// At most `max_width` wide, red first and opaque.
    pub fn scaled(&self, max_width: u32) -> anyhow::Result<image::RgbaImage> {
        use fast_image_resize as fir;
        let target_w = max_width.clamp(320, 3840).min(self.w);
        let (px, w, h) = if target_w == self.w {
            (self.px.clone(), self.w, self.h)
        } else {
            let target_h = ((self.h as u64 * target_w as u64) / self.w as u64).max(1) as u32;
            let src = fir::images::ImageRef::new(self.w, self.h, &self.px, fir::PixelType::U8x4)?;
            let mut dst = fir::images::Image::new(target_w, target_h, fir::PixelType::U8x4);
            // Sharper than averaging, without the ringing of Lanczos around text.
            let how = fir::ResizeOptions::new()
                .resize_alg(fir::ResizeAlg::Convolution(fir::FilterType::Hamming))
                .use_alpha(false);
            fir::Resizer::new().resize(&src, &mut dst, &how)?;
            (dst.into_vec(), target_w, target_h)
        };
        let mut px = px;
        if self.bgr {
            for p in px.as_chunks_mut::<4>().0 {
                *p = [p[2], p[1], p[0], 255];
            }
        } else {
            for p in px.as_chunks_mut::<4>().0 {
                p[3] = 255;
            }
        }
        image::RgbaImage::from_raw(w, h, px).ok_or_else(|| anyhow::anyhow!("picture has a wrong size"))
    }
}

/// The monitors and what they show. Primary first; positions in this list are
/// what the phone calls a screen.
pub struct Screens {
    pub infos: Vec<MonitorInfo>,
    pub rects: Vec<Rect>,
    backend: Backend,
}

enum Backend {
    #[cfg(target_os = "linux")]
    X11(x11::Display),
    Xcap(Vec<xcap::Monitor>),
}

impl Screens {
    pub fn connect() -> anyhow::Result<Self> {
        let mut s = Self { infos: Vec::new(), rects: Vec::new(), backend: Self::backend() };
        s.refresh()?;
        Ok(s)
    }

    #[cfg(target_os = "linux")]
    fn backend() -> Backend {
        if !is_wayland() {
            match x11::Display::connect() {
                Ok(d) => return Backend::X11(d),
                Err(e) => tracing::warn!("slow screen capture in use: {e}"),
            }
        }
        Backend::Xcap(Vec::new())
    }

    #[cfg(not(target_os = "linux"))]
    fn backend() -> Backend {
        Backend::Xcap(Vec::new())
    }

    /// Whether asking for the list of monitors again is cheap.
    pub fn quick(&self) -> bool {
        match &self.backend {
            #[cfg(target_os = "linux")]
            Backend::X11(_) => true,
            Backend::Xcap(_) => false,
        }
    }

    /// Looks for plugged and unplugged monitors. True when something changed.
    pub fn refresh(&mut self) -> anyhow::Result<bool> {
        let found = match &mut self.backend {
            #[cfg(target_os = "linux")]
            Backend::X11(d) => d.monitors()?,
            Backend::Xcap(monitors) => {
                let mut all = xcap::Monitor::all()?;
                all.sort_by_key(|m| !m.is_primary().unwrap_or(false));
                let found = all
                    .iter()
                    .map(|m| {
                        let name = m.friendly_name().or_else(|_| m.name()).unwrap_or_default();
                        let rect = Rect { x: m.x()?, y: m.y()?, w: m.width()?, h: m.height()? };
                        Ok((name, rect, m.is_primary().unwrap_or(false)))
                    })
                    .collect::<anyhow::Result<Vec<_>>>()?;
                *monitors = all;
                found
            }
        };
        anyhow::ensure!(!found.is_empty(), "no monitors found");
        let rects: Vec<Rect> = found.iter().map(|(_, r, _)| *r).collect();
        let changed = rects != self.rects;
        self.rects = rects;
        self.infos = found
            .into_iter()
            .enumerate()
            .map(|(index, (name, r, primary))| MonitorInfo {
                index,
                name: if name.is_empty() { format!("Screen {}", index + 1) } else { name },
                width: r.w,
                height: r.h,
                primary,
            })
            .collect();
        Ok(changed)
    }

    /// The area of one monitor, or of all of them together.
    pub fn area(&self, index: Option<usize>) -> Rect {
        match index {
            Some(i) => self.rects.get(i).or(self.rects.first()).copied().unwrap_or_default(),
            None => union_rect(&self.rects),
        }
    }

    /// Reads a part of the desktop into `out`.
    pub fn grab(&mut self, area: Rect, out: &mut Raw) -> anyhow::Result<()> {
        match &mut self.backend {
            #[cfg(target_os = "linux")]
            Backend::X11(d) => d.grab(area, out),
            Backend::Xcap(monitors) => {
                let mut canvas: Option<image::RgbaImage> = None;
                for (m, r) in monitors.iter().zip(&self.rects) {
                    if *r == area || contains(*r, area) {
                        *out = Raw::from_rgba(m.capture_image()?);
                        // Some systems count in points and deliver pixels.
                        let k = out.w as f32 / r.w.max(1) as f32;
                        let px = |v: i32| (v as f32 * k).round() as i32;
                        out.crop(Rect {
                            x: px(area.x - r.x),
                            y: px(area.y - r.y),
                            w: px(area.w as i32).max(1) as u32,
                            h: px(area.h as i32).max(1) as u32,
                        });
                        return Ok(());
                    }
                    if !crate::app_window::intersects(*r, area) {
                        continue;
                    }
                    let canvas = canvas.get_or_insert_with(|| {
                        image::RgbaImage::from_pixel(area.w, area.h, image::Rgba([0, 0, 0, 255]))
                    });
                    image::imageops::replace(canvas, &m.capture_image()?, (r.x - area.x) as i64, (r.y - area.y) as i64);
                }
                *out = Raw::from_rgba(canvas.ok_or_else(|| anyhow::anyhow!("nothing there"))?);
                Ok(())
            }
        }
    }
}

use crate::app_window::contains;

/// Bounding box of all monitors in global desktop coordinates.
fn union_rect(rects: &[Rect]) -> Rect {
    let x0 = rects.iter().map(|r| r.x).min().unwrap_or(0);
    let y0 = rects.iter().map(|r| r.y).min().unwrap_or(0);
    let x1 = rects.iter().map(|r| r.x + r.w as i32).max().unwrap_or(1);
    let y1 = rects.iter().map(|r| r.y + r.h as i32).max().unwrap_or(1);
    Rect { x: x0, y: y0, w: (x1 - x0).max(1) as u32, h: (y1 - y0).max(1) as u32 }
}

#[cfg(target_os = "linux")]
pub fn is_wayland() -> bool {
    std::env::var("XDG_SESSION_TYPE").is_ok_and(|s| s.eq_ignore_ascii_case("wayland"))
        || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|w| !w.is_empty())
}

#[cfg(target_os = "linux")]
pub mod x11 {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    use anyhow::Context;
    use x11rb::connection::Connection;
    use x11rb::protocol::randr::ConnectionExt as _;
    use x11rb::protocol::shm::{self, ConnectionExt as _};
    use x11rb::protocol::xproto::{ConnectionExt as _, Drawable, ImageFormat, ImageOrder, Window};
    use x11rb::rust_connection::RustConnection;

    use super::*;

    pub struct Display {
        conn: RustConnection,
        root: Window,
        grabber: Grabber,
    }

    impl Display {
        pub fn connect() -> anyhow::Result<Self> {
            let (conn, n) = x11rb::connect(None)?;
            let root = conn.setup().roots[n].root;
            Ok(Self { conn, root, grabber: Grabber::default() })
        }

        pub fn monitors(&self) -> anyhow::Result<Vec<(String, Rect, bool)>> {
            let list = self.conn.randr_get_monitors(self.root, true)?.reply()?.monitors;
            let mut all = Vec::new();
            for m in list {
                let name = self.conn.get_atom_name(m.name)?.reply()?.name;
                let rect = Rect { x: m.x.into(), y: m.y.into(), w: m.width.into(), h: m.height.into() };
                all.push((String::from_utf8_lossy(&name).into_owned(), rect, m.primary));
            }
            if all.is_empty() {
                let g = self.conn.get_geometry(self.root)?.reply()?;
                all.push((String::new(), Rect { x: 0, y: 0, w: g.width.into(), h: g.height.into() }, true));
            }
            all.sort_by_key(|(_, _, primary)| !primary);
            Ok(all)
        }

        pub fn grab(&mut self, area: Rect, out: &mut Raw) -> anyhow::Result<()> {
            self.grabber.grab(&self.conn, self.root, area, out)
        }
    }

    /// Reads pixels of windows through shared memory, or over the socket when
    /// the server is on another machine.
    #[derive(Default)]
    pub struct Grabber {
        shared: Option<Shared>,
        no_sharing: bool,
    }

    struct Shared {
        seg: shm::Seg,
        ptr: *const u8,
        len: usize,
    }

    // The memory is only read through `&mut Grabber`.
    unsafe impl Send for Shared {}

    impl Drop for Shared {
        fn drop(&mut self) {
            unsafe { libc::munmap(self.ptr as *mut _, self.len) };
        }
    }

    impl Grabber {
        pub fn grab(&mut self, conn: &RustConnection, from: Drawable, r: Rect, out: &mut Raw) -> anyhow::Result<()> {
            let len = r.w as usize * r.h as usize * 4;
            anyhow::ensure!(len > 0, "nothing to read");
            anyhow::ensure!(conn.setup().image_byte_order == ImageOrder::LSB_FIRST, "unsupported byte order");
            (out.w, out.h, out.bgr) = (r.w, r.h, true);

            if !self.no_sharing && self.shared.as_ref().is_none_or(|s| s.len < len) {
                if let Some(old) = self.shared.take() {
                    let _ = conn.shm_detach(old.seg).map(|c| c.ignore_error());
                }
                match share(conn, len) {
                    Ok(s) => self.shared = Some(s),
                    Err(e) => {
                        tracing::info!("no shared memory with the X server: {e}");
                        self.no_sharing = true;
                    }
                }
            }
            let zpixmap = ImageFormat::Z_PIXMAP;
            if let Some(s) = &self.shared {
                let reply = conn
                    .shm_get_image(from, r.x as i16, r.y as i16, r.w as u16, r.h as u16, !0, zpixmap.into(), s.seg, 0)?
                    .reply()?;
                anyhow::ensure!(reply.size as usize == len, "not 32 bits per pixel");
                out.px.clear();
                out.px.extend_from_slice(unsafe { std::slice::from_raw_parts(s.ptr, len) });
                return Ok(());
            }
            let reply = conn.get_image(zpixmap, from, r.x as i16, r.y as i16, r.w as u16, r.h as u16, !0)?.reply()?;
            anyhow::ensure!(reply.data.len() == len, "not 32 bits per pixel");
            out.px = reply.data;
            Ok(())
        }
    }

    fn share(conn: &RustConnection, len: usize) -> anyhow::Result<Shared> {
        let version = conn.shm_query_version()?.reply()?;
        anyhow::ensure!((version.major_version, version.minor_version) >= (1, 2), "the X server is too old");
        let last = || std::io::Error::last_os_error();
        let fd = unsafe { libc::memfd_create(c"remote-work".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(last()).context("memfd");
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        if unsafe { libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) } != 0 {
            return Err(last()).context("ftruncate");
        }
        let ptr = unsafe {
            libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0)
        };
        if ptr == libc::MAP_FAILED {
            return Err(last()).context("mmap");
        }
        let shared = Shared { seg: conn.generate_id()?, ptr: ptr as *const u8, len };
        conn.shm_attach_fd(shared.seg, fd, false)?.check()?;
        Ok(shared)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbered(w: u32, h: u32) -> Raw {
        let px = (0..w * h).flat_map(|i| [i as u8, 1, 2, 0]).collect();
        Raw { px, w, h, bgr: true }
    }

    #[test]
    fn crops_inside_the_picture() {
        let mut raw = numbered(10, 6);
        raw.crop(Rect { x: 7, y: 4, w: 2, h: 2 });
        assert_eq!((raw.w, raw.h), (2, 2));
        assert_eq!(raw.px.iter().step_by(4).copied().collect::<Vec<_>>(), [47, 48, 57, 58]);
        // Larger than what is there: moved and cut to fit.
        let mut raw = numbered(4, 4);
        raw.crop(Rect { x: 3, y: 3, w: 2, h: 9 });
        assert_eq!((raw.w, raw.h, raw.px[0]), (2, 4, 2));
    }

    #[test]
    fn colors_survive_scaling() {
        let raw = Raw { px: [10, 20, 200, 0].repeat(800 * 400), w: 800, h: 400, bgr: true };
        for (max, size) in [(4000, (800, 400)), (400, (400, 200))] {
            let img = raw.scaled(max).unwrap();
            assert_eq!(img.dimensions(), size);
            assert!(img.pixels().all(|p| p.0 == [200, 20, 10, 255]));
        }
    }
}
