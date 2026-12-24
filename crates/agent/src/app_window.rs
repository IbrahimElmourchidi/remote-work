//! Single windows: list them, capture one, bring one to the front.
//!
//! While nothing covers the window, its area of the screen is captured, so its
//! menus and dialogs (separate windows for the system) are in the picture too.
//! When another program covers it, only the window's own content is captured.

use protocol::{Region, WindowInfo};

use crate::input::Rect;
use crate::screen::Raw;

pub use imp::Windows;

/// Why a window can't be captured right now.
#[derive(Debug)]
pub enum Lost {
    /// Closed.
    Gone,
    /// Minimized, or on another workspace.
    Hidden,
    Failed(String),
}

pub fn intersects(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w as i32 && b.x < a.x + a.w as i32 && a.y < b.y + b.h as i32 && b.y < a.y + a.h as i32
}

pub fn contains(outer: Rect, r: Rect) -> bool {
    r.x >= outer.x
        && r.y >= outer.y
        && r.x + r.w as i32 <= outer.x + outer.w as i32
        && r.y + r.h as i32 <= outer.y + outer.h as i32
}

/// The pixels of an area that a part of it covers.
pub fn part_of(area: Rect, region: Option<Region>) -> Rect {
    let Some(r) = region else { return area };
    const SMALLEST: f32 = 64.0;
    let cut = |from: f32, size: f32, all: u32| {
        let all_px = all as f32;
        let start = (from.clamp(0.0, 1.0) * all_px).floor().min((all_px - SMALLEST).max(0.0));
        let end = ((from + size).clamp(0.0, 1.0) * all_px).ceil().max(start + SMALLEST).min(all_px);
        (start as i32, (end - start).max(1.0) as u32)
    };
    let ((x, w), (y, h)) = (cut(r.x, r.w, area.w), cut(r.y, r.h, area.h));
    Rect { x: area.x + x, y: area.y + y, w, h }
}

/// Too small to be worth showing (helper windows of some programs).
const MIN_SIZE: u32 = 40;

// ---------------------------------------------------------------- Linux (X11)

#[cfg(target_os = "linux")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::time::{Duration, Instant};

    use x11rb::connection::Connection;
    use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
    use x11rb::protocol::xproto::{
        Atom, AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, MapState, Window,
    };
    use x11rb::rust_connection::{ReplyError, RustConnection};

    use super::*;
    use crate::screen::x11::Grabber;

    x11rb::atom_manager! {
        Atoms: AtomsCookie {
            UTF8_STRING,
            _GTK_FRAME_EXTENTS,
            _NET_ACTIVE_WINDOW,
            _NET_CLIENT_LIST,
            _NET_CLIENT_LIST_STACKING,
            _NET_FRAME_EXTENTS,
            _NET_WM_NAME,
            _NET_WM_PID,
            _NET_WM_STATE,
            _NET_WM_STATE_HIDDEN,
            _NET_WM_STATE_SKIP_TASKBAR,
            _NET_WM_WINDOW_TYPE,
            _NET_WM_WINDOW_TYPE_DESKTOP,
            _NET_WM_WINDOW_TYPE_DIALOG,
            _NET_WM_WINDOW_TYPE_NORMAL,
            _NET_WM_WINDOW_TYPE_UTILITY,
        }
    }

    pub struct Windows {
        conn: RustConnection,
        root: Window,
        screen: Rect,
        atoms: Atoms,
        /// Without a compositor, the content of covered windows is lost unless
        /// the server is told to keep it.
        composited: bool,
        kept: Cell<Option<Window>>,
        grabber: RefCell<Grabber>,
    }

    type XResult<T> = Result<T, ReplyError>;

    impl Windows {
        pub fn connect() -> Result<Self, String> {
            let (conn, n) = x11rb::connect(None).map_err(|e| e.to_string())?;
            let s = &conn.setup().roots[n];
            let (root, w, h) = (s.root, s.width_in_pixels, s.height_in_pixels);
            let atoms = Atoms::new(&conn).map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?;
            let composited = (|| {
                let cm = conn.intern_atom(false, format!("_NET_WM_CM_S{n}").as_bytes())?.reply()?.atom;
                XResult::Ok(conn.get_selection_owner(cm)?.reply()?.owner != x11rb::NONE)
            })()
            .unwrap_or(false);
            let screen = Rect { x: 0, y: 0, w: w.into(), h: h.into() };
            Ok(Self { conn, root, screen, atoms, composited, kept: Cell::new(None), grabber: RefCell::default() })
        }

        pub fn list(&self) -> Result<Vec<WindowInfo>, String> {
            let all = self.stacking().map_err(|e| e.to_string())?;
            // Windows can close while we look at them: skip those.
            Ok(all.into_iter().rev().filter_map(|w| self.info(w).ok().flatten()).collect())
        }

        /// Reads the window, or a part of it, into `out`. Returns where the
        /// whole window is.
        pub fn capture(&self, id: u32, part: Option<Region>, out: &mut Raw) -> Result<Rect, Lost> {
            let attrs = match self.conn.get_window_attributes(id).map(|c| c.reply()) {
                Ok(Ok(a)) => a,
                Ok(Err(ReplyError::X11Error(_))) => return Err(Lost::Gone),
                Ok(Err(e)) => return Err(Lost::Failed(e.to_string())),
                Err(e) => return Err(Lost::Failed(e.to_string())),
            };
            if attrs.map_state != MapState::VIEWABLE {
                return Err(Lost::Hidden);
            }
            self.keep_content(id);
            let r = self.rect(id).map_err(|e| Lost::Failed(e.to_string()))?;
            if r.w == 0 || r.h == 0 {
                return Err(Lost::Hidden);
            }
            self.grab(id, r, part, out).map_err(|e| Lost::Failed(e.to_string()))?;
            Ok(r)
        }

        /// Makes the window ready for input: in front, and with the keyboard.
        /// `at` is where the mouse is about to click. False = don't send the
        /// input, it would go to another program.
        pub fn bring_to_front(&self, id: u32, at: Option<(i32, i32)>) -> bool {
            let point = at.map(|(x, y)| Rect { x, y, w: 1, h: 1 });
            let ready = || {
                XResult::Ok(self.is_active(id)? && !point.map_or(Ok(false), |p| self.covered(id, p))?)
            };
            if ready().unwrap_or(false) {
                return true;
            }
            if self.activate(id).is_err() {
                return false;
            }
            let deadline = Instant::now() + Duration::from_millis(700);
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
                match ready() {
                    Ok(true) => return true,
                    Ok(false) => {}
                    Err(_) => return false, // closed meanwhile
                }
            }
            false
        }

        // ---------------------------------------------------- details

        /// Bottom to top.
        fn stacking(&self) -> XResult<Vec<Window>> {
            let a = &self.atoms;
            let mut all = self.prop32(self.root, a._NET_CLIENT_LIST_STACKING, AtomEnum::WINDOW)?;
            // Xfce only writes that one when the order changes, so a window opened
            // alone is missing from it. New windows open on top.
            for w in self.prop32(self.root, a._NET_CLIENT_LIST, AtomEnum::WINDOW)? {
                if !all.contains(&w) {
                    all.push(w);
                }
            }
            Ok(all)
        }

        fn info(&self, w: Window) -> XResult<Option<WindowInfo>> {
            let a = &self.atoms;
            let state = self.state(w)?;
            if state.contains(&a._NET_WM_STATE_SKIP_TASKBAR) {
                return Ok(None);
            }
            let types = self.types(w)?;
            let normal = [a._NET_WM_WINDOW_TYPE_NORMAL, a._NET_WM_WINDOW_TYPE_DIALOG, a._NET_WM_WINDOW_TYPE_UTILITY];
            if !types.is_empty() && !types.iter().any(|t| normal.contains(t)) {
                return Ok(None); // panels, the desktop…
            }
            let r = self.rect(w)?;
            if r.w < MIN_SIZE || r.h < MIN_SIZE {
                return Ok(None);
            }
            let mut title = self.text(w, a._NET_WM_NAME, a.UTF8_STRING)?;
            if title.is_empty() {
                title = self.text(w, AtomEnum::WM_NAME.into(), AtomEnum::ANY.into())?;
            }
            // Two strings: instance, then class. The class is the program's name.
            let class = self.text(w, AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into())?;
            let app = class.split('\0').nth(1).unwrap_or("").to_string();
            if title.is_empty() && app.is_empty() {
                return Ok(None);
            }
            Ok(Some(WindowInfo {
                id: w,
                app,
                title,
                width: r.w,
                height: r.h,
                minimized: state.contains(&a._NET_WM_STATE_HIDDEN),
            }))
        }

        fn grab(&self, id: Window, r: Rect, part: Option<Region>, out: &mut Raw) -> anyhow::Result<()> {
            let wanted = part_of(r, part);
            let mut grabber = self.grabber.borrow_mut();
            // Windows partly outside the desktop can't be read from the screen.
            if contains(self.screen, r) && !self.covered(id, r)? {
                return grabber.grab(&self.conn, self.root, wanted, out);
            }
            let client = self.client_rect(id)?;
            grabber.grab(&self.conn, id, Rect { x: wanted.x - client.x, y: wanted.y - client.y, ..wanted }, out)
        }

        fn keep_content(&self, id: Window) {
            if self.composited || self.kept.get() == Some(id) {
                return;
            }
            if let Some(old) = self.kept.replace(Some(id)) {
                let _ = self.conn.composite_unredirect_window(old, Redirect::AUTOMATIC).map(|c| c.ignore_error());
            }
            let _ = self.conn.composite_redirect_window(id, Redirect::AUTOMATIC).map(|c| c.ignore_error());
        }

        /// Whether another program's window lies over this part of the screen.
        fn covered(&self, id: Window, area: Rect) -> XResult<bool> {
            let stack = self.stacking()?;
            let Some(i) = stack.iter().position(|w| *w == id) else { return Ok(true) };
            for &w in &stack[i + 1..] {
                match self.covers(w, id, area) {
                    Ok(false) => {}
                    Ok(true) => return Ok(true),
                    Err(ReplyError::X11Error(_)) => {} // just closed
                    Err(e) => return Err(e),
                }
            }
            Ok(false)
        }

        fn covers(&self, w: Window, id: Window, area: Rect) -> XResult<bool> {
            if self.conn.get_window_attributes(w)?.reply()?.map_state != MapState::VIEWABLE {
                return Ok(false);
            }
            let mut r = self.rect(w)?;
            if let [left, right, top, bottom] = self.prop32(w, self.atoms._NET_FRAME_EXTENTS, AtomEnum::CARDINAL)?[..] {
                r.x -= left as i32;
                r.y -= top as i32;
                r.w += left + right;
                r.h += top + bottom;
            }
            Ok(intersects(r, area)
                && !self.types(w)?.contains(&self.atoms._NET_WM_WINDOW_TYPE_DESKTOP)
                && !self.belongs_to(w, id)?)
        }

        /// Whether `w` is a dialog (or a dialog's dialog…) of the window `id`.
        fn belongs_to(&self, mut w: Window, id: Window) -> XResult<bool> {
            for _ in 0..5 {
                let parent = self.prop32(w, AtomEnum::WM_TRANSIENT_FOR.into(), AtomEnum::WINDOW)?.first().copied();
                match parent {
                    Some(p) if p == id => return Ok(true),
                    Some(p) if p != self.root && p != x11rb::NONE && p != w => w = p,
                    // Dialogs that don't name their window: go by the program.
                    _ => {
                        let pid = |w| XResult::Ok(self.prop32(w, self.atoms._NET_WM_PID, AtomEnum::CARDINAL)?.first().copied());
                        return Ok(self.types(w)?.contains(&self.atoms._NET_WM_WINDOW_TYPE_DIALOG)
                            && pid(w)?.is_some()
                            && pid(w)? == pid(id)?);
                    }
                }
            }
            Ok(false)
        }

        /// The program whose window has the keyboard.
        pub fn active_app(&self) -> Result<String, String> {
            let read = || -> XResult<String> {
                let active = self.prop32(self.root, self.atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW)?;
                let Some(&w) = active.first().filter(|w| **w != x11rb::NONE) else { return Ok(String::new()) };
                let class = self.text(w, AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into())?;
                Ok(class.split('\0').nth(1).unwrap_or("").to_string())
            };
            read().map_err(|e| e.to_string())
        }

        fn is_active(&self, id: Window) -> XResult<bool> {
            // Fails when the window is closed, also while its dialog is still there.
            if self.conn.get_window_attributes(id)?.reply()?.map_state != MapState::VIEWABLE {
                return Ok(false);
            }
            let active = self.prop32(self.root, self.atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW)?.first().copied();
            match active {
                Some(a) if a == id => Ok(true),
                Some(a) if a != x11rb::NONE => Ok(self.belongs_to(a, id).unwrap_or(false)),
                _ => Ok(false),
            }
        }

        fn activate(&self, id: Window) -> XResult<()> {
            // 2 = asked for by the user, so window managers don't refuse it.
            let ev = ClientMessageEvent::new(32, id, self.atoms._NET_ACTIVE_WINDOW, [2, x11rb::CURRENT_TIME, 0, 0, 0]);
            let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
            self.conn.send_event(false, self.root, mask, ev)?.check()
        }

        /// The visible window on the desktop, without the invisible border that
        /// GTK programs draw their shadow in.
        fn rect(&self, w: Window) -> XResult<Rect> {
            let mut r = self.client_rect(w)?;
            if let [left, right, top, bottom] = self.prop32(w, self.atoms._GTK_FRAME_EXTENTS, AtomEnum::CARDINAL)?[..]
                && left + right < r.w
                && top + bottom < r.h
            {
                r = Rect { x: r.x + left as i32, y: r.y + top as i32, w: r.w - left - right, h: r.h - top - bottom };
            }
            Ok(r)
        }

        fn client_rect(&self, w: Window) -> XResult<Rect> {
            let geometry = self.conn.get_geometry(w)?;
            let origin = self.conn.translate_coordinates(w, self.root, 0, 0)?;
            let (g, o) = (geometry.reply()?, origin.reply()?);
            Ok(Rect { x: o.dst_x.into(), y: o.dst_y.into(), w: g.width.into(), h: g.height.into() })
        }

        fn state(&self, w: Window) -> XResult<Vec<Atom>> {
            self.prop32(w, self.atoms._NET_WM_STATE, AtomEnum::ATOM)
        }

        fn types(&self, w: Window) -> XResult<Vec<Atom>> {
            self.prop32(w, self.atoms._NET_WM_WINDOW_TYPE, AtomEnum::ATOM)
        }

        fn prop32(&self, w: Window, name: Atom, kind: AtomEnum) -> XResult<Vec<u32>> {
            let r = self.conn.get_property(false, w, name, kind, 0, 4096)?.reply()?;
            Ok(r.value32().map(|v| v.collect()).unwrap_or_default())
        }

        fn text(&self, w: Window, name: Atom, kind: Atom) -> XResult<String> {
            let r = self.conn.get_property(false, w, name, kind, 0, 1024)?.reply()?;
            Ok(String::from_utf8_lossy(&r.value).into_owned())
        }
    }
}

// ---------------------------------------------------------------- Windows, macOS

#[cfg(not(target_os = "linux"))]
mod imp {
    use std::time::{Duration, Instant};

    use xcap::{Monitor, Window};

    use super::*;

    pub struct Windows;

    fn rect(w: &Window) -> xcap::XCapResult<Rect> {
        Ok(Rect { x: w.x()?, y: w.y()?, w: w.width()?, h: w.height()? })
    }

    fn find(id: u32) -> Option<Window> {
        Window::all().ok()?.into_iter().find(|w| w.id().is_ok_and(|i| i == id))
    }

    impl Windows {
        pub fn connect() -> Result<Self, String> {
            Ok(Self)
        }

        pub fn list(&self) -> Result<Vec<WindowInfo>, String> {
            let all = Window::all().map_err(|e| e.to_string())?;
            let info = |w: &Window| {
                let title = w.title().ok()?;
                let i = WindowInfo {
                    id: w.id().ok()?,
                    app: w.app_name().unwrap_or_default(),
                    width: w.width().ok()?,
                    height: w.height().ok()?,
                    minimized: w.is_minimized().unwrap_or(false),
                    title,
                };
                let small = !i.minimized && (i.width < MIN_SIZE || i.height < MIN_SIZE);
                (!i.title.trim().is_empty() && !small).then_some(i)
            };
            Ok(all.iter().filter_map(info).collect())
        }

        pub fn capture(&self, id: u32, part: Option<Region>, out: &mut Raw) -> Result<Rect, Lost> {
            let failed = |e: xcap::XCapError| Lost::Failed(e.to_string());
            let all = Window::all().map_err(failed)?; // front to back
            let i = all.iter().position(|w| w.id().is_ok_and(|i| i == id)).ok_or(Lost::Gone)?;
            let w = &all[i];
            if w.is_minimized().unwrap_or(false) {
                return Err(Lost::Hidden);
            }
            let r = rect(w).map_err(failed)?;
            if r.w == 0 || r.h == 0 {
                return Err(Lost::Hidden);
            }
            let pid = w.pid().ok();
            let covered = all[..i].iter().any(|o| {
                o.pid().ok() != pid && !o.is_minimized().unwrap_or(false) && rect(o).is_ok_and(|o| intersects(o, r))
            });
            let img = match if covered { None } else { screen_area(r) } {
                Some(img) => img,
                None => w.capture_image().map_err(failed)?,
            };
            // The picture may have more pixels than the window has points.
            let (w, h) = img.dimensions();
            *out = Raw::from_rgba(img);
            out.crop(part_of(Rect { x: 0, y: 0, w, h }, part));
            Ok(r)
        }

        /// See the Linux version. Here the click position can't be checked.
        pub fn bring_to_front(&self, id: u32, _at: Option<(i32, i32)>) -> bool {
            if super::system::is_active(id) {
                return true;
            }
            let Some(w) = find(id) else { return false };
            super::system::activate(id, w.pid().unwrap_or(0));
            let deadline = Instant::now() + Duration::from_millis(700);
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
                if super::system::is_active(id) {
                    return true;
                }
            }
            false
        }
    }

    /// That part of the screen, when it is all on one monitor.
    fn screen_area(r: Rect) -> Option<image::RgbaImage> {
        for m in Monitor::all().ok()? {
            let mr = Rect { x: m.x().ok()?, y: m.y().ok()?, w: m.width().ok()?, h: m.height().ok()? };
            if contains(mr, r) {
                return m.capture_region((r.x - mr.x) as u32, (r.y - mr.y) as u32, r.w, r.h).ok();
            }
        }
        None
    }
}

#[cfg(windows)]
mod system {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Input::KeyboardAndMouse::{INPUT, INPUT_MOUSE, SendInput};
    use windows::Win32::UI::WindowsAndMessaging::{
        GW_OWNER, GetForegroundWindow, GetWindow, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };

    fn hwnd(id: u32) -> HWND {
        HWND(id as i32 as isize as *mut _) // handles are 32 bits, sign extended
    }

    pub fn is_active(id: u32) -> bool {
        let target = hwnd(id);
        let mut w = unsafe { GetForegroundWindow() };
        // Or one of its dialogs.
        for _ in 0..5 {
            if w == target {
                return true;
            }
            match unsafe { GetWindow(w, GW_OWNER) } {
                Ok(owner) if !owner.is_invalid() => w = owner,
                _ => return false,
            }
        }
        false
    }

    pub fn activate(id: u32, _pid: u32) {
        let w = hwnd(id);
        unsafe {
            if IsIconic(w).as_bool() {
                let _ = ShowWindow(w, SW_RESTORE);
            }
            // Only the program that made the last input may change the front
            // window; an empty mouse event makes that us.
            let nothing = INPUT { r#type: INPUT_MOUSE, ..Default::default() };
            SendInput(&[nothing], size_of::<INPUT>() as i32);
            let _ = SetForegroundWindow(w);
        }
    }
}

#[cfg(target_os = "macos")]
mod system {
    use std::ffi::c_void;
    use std::ptr::NonNull;

    use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication, NSWorkspace};
    use objc2_core_foundation::{CFArray, CFRetained, CFString, CFType};

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXUIElementCreateApplication(pid: i32) -> *mut CFType;
        fn AXUIElementCopyAttributeValue(element: *const CFType, name: &CFString, value: *mut *mut c_void) -> i32;
        fn AXUIElementPerformAction(element: *const CFType, action: &CFString) -> i32;
        /// Not documented, but the only way from an accessibility element to a
        /// window number; window managers for macOS rely on it.
        fn _AXUIElementGetWindow(element: *const CFType, id: *mut u32) -> i32;
    }

    /// The first window of the front program. Its dialogs count too, because
    /// windows are listed front to back and belong to the same program.
    pub fn is_active(id: u32) -> bool {
        let front = NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier());
        let Ok(all) = xcap::Window::all() else { return false };
        let pid = |w: &xcap::Window| w.pid().ok().map(|p| p as i32);
        let first = all.iter().find(|w| pid(w) == front);
        front.is_some() && first.is_some_and(|w| w.id().is_ok_and(|i| i == id))
    }

    pub fn activate(id: u32, pid: u32) {
        raise(id, pid);
        if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid as i32) {
            app.activateWithOptions(NSApplicationActivationOptions::empty());
        }
    }

    /// Puts one window in front of the other windows of its program.
    fn raise(id: u32, pid: u32) {
        unsafe {
            let Some(app) = NonNull::new(AXUIElementCreateApplication(pid as i32)) else { return };
            let app = CFRetained::from_raw(app);
            let mut value: *mut c_void = std::ptr::null_mut();
            let name = CFString::from_static_str("AXWindows");
            if AXUIElementCopyAttributeValue(&*app, &name, &mut value) != 0 {
                return;
            }
            let Some(list) = NonNull::new(value.cast::<CFArray>()) else { return };
            let list = CFRetained::from_raw(list);
            for i in 0..list.count() {
                let w = list.value_at_index(i).cast::<CFType>();
                let mut number = 0;
                if _AXUIElementGetWindow(w, &mut number) == 0 && number == id {
                    AXUIElementPerformAction(w, &CFString::from_static_str("AXRaise"));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap() {
        let r = |x, y, w, h| Rect { x, y, w, h };
        let a = r(100, 100, 200, 100);
        assert!(intersects(a, r(250, 150, 500, 500)));
        assert!(!intersects(a, r(300, 100, 10, 10)), "side by side");
        assert!(contains(r(0, 0, 1920, 1080), a));
        assert!(!contains(r(0, 0, 1920, 1080), r(-5, 0, 100, 100)));
    }

    #[test]
    fn parts_stay_inside() {
        let area = Rect { x: 100, y: 50, w: 1000, h: 500 };
        let part = |x, y, w, h| part_of(area, Some(Region { x, y, w, h }));
        assert_eq!(part_of(area, None), area);
        assert_eq!(part(0.5, 0.5, 0.25, 0.5), Rect { x: 600, y: 300, w: 250, h: 250 });
        for r in [part(0.99, 0.99, 0.5, 0.5), part(-3.0, 2.0, 0.0, 0.0), part(0.0, 0.0, 9.0, 9.0)] {
            assert!(contains(area, r) && r.w >= 64 && r.h >= 64, "{r:?}");
        }
        assert_eq!(part_of(Rect { w: 40, ..area }, Some(Region { x: 0.5, y: 0.0, w: 0.1, h: 1.0 })).w, 40);
    }

    /// Reads every window of the real desktop without touching it:
    /// `cargo test --release desktop_windows -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a desktop"]
    fn desktop_windows() {
        let windows = Windows::connect().unwrap();
        for w in windows.list().unwrap() {
            let t = std::time::Instant::now();
            let mut raw = Raw::default();
            let got = windows.capture(w.id, None, &mut raw);
            let ms = t.elapsed().as_millis();
            match got {
                Ok(r) => {
                    // One flat color would mean that the content was lost.
                    let colors: std::collections::HashSet<_> = raw.px.as_chunks::<4>().0.iter().step_by(997).collect();
                    println!("{} {}x{} at {},{}: {} colors, {ms} ms", w.app, r.w, r.h, r.x, r.y, colors.len());
                }
                Err(e) => println!("{}: {e:?}, minimized: {}, {ms} ms", w.app, w.minimized),
            }
        }
    }
}
