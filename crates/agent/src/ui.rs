//! The agent's desktop window (egui).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Frame, Layout, Margin, RichText, ScrollArea, Sense, Stroke,
    TextEdit, Ui, Vec2,
};
use qrcode::QrCode;

use crate::controller::{Controller, ServerStatus};
use crate::diagnostics::{self, Fix, Level};
use crate::state::is_valid_pin;

const BG: Color32 = Color32::from_rgb(0x11, 0x13, 0x18);
const CARD: Color32 = Color32::from_rgb(0x1A, 0x1D, 0x24);
const BORDER: Color32 = Color32::from_rgb(0x27, 0x2B, 0x35);
const ACCENT: Color32 = Color32::from_rgb(0x4F, 0x7C, 0xFF);
const OK: Color32 = Color32::from_rgb(0x3D, 0xDC, 0x84);
const WARN: Color32 = Color32::from_rgb(0xF5, 0xB8, 0x41);
const BAD: Color32 = Color32::from_rgb(0xFF, 0x5C, 0x5C);
const DIM: Color32 = Color32::from_rgb(0x9A, 0xA0, 0xAC);
const TEXT: Color32 = Color32::from_rgb(0xE8, 0xEA, 0xEF);

const CHECK_INTERVAL: Duration = Duration::from_secs(6);

pub fn run(ctl: Arc<Controller>) -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Remote Work")
            .with_inner_size([500.0, 820.0])
            .with_min_inner_size([420.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Remote Work",
        options,
        Box::new(move |cc| Ok(Box::new(AgentApp::new(cc, ctl)))),
    )
    .map_err(|e| anyhow::anyhow!("could not open the window: {e}"))
}

struct Toast {
    text: String,
    ok: bool,
    at: Instant,
}

struct AgentApp {
    ctl: Arc<Controller>,
    name_edit: String,
    port_edit: String,
    pin_fixed: bool,
    pin_edit: String,
    qr: Option<(String, Vec<bool>, usize)>,

    checking: Arc<AtomicBool>,
    last_check: Option<Instant>,
    fixing: Arc<Mutex<Option<Fix>>>,
    manual_cmd: Arc<Mutex<Option<String>>>,
    toast: Arc<Mutex<Option<Toast>>>,
    confirm_forget: Option<String>,
    message_edit: String,
}

impl AgentApp {
    fn new(cc: &eframe::CreationContext<'_>, ctl: Arc<Controller>) -> Self {
        style(&cc.egui_ctx);
        let cfg = ctl.state.config.lock().unwrap().clone();
        Self {
            name_edit: cfg.name.clone(),
            port_edit: cfg.port.to_string(),
            pin_fixed: cfg.fixed_pin.is_some(),
            pin_edit: cfg.fixed_pin.clone().unwrap_or_default(),
            qr: None,
            checking: Arc::new(AtomicBool::new(false)),
            last_check: None,
            fixing: Arc::new(Mutex::new(None)),
            manual_cmd: Arc::new(Mutex::new(None)),
            toast: Arc::new(Mutex::new(None)),
            confirm_forget: None,
            message_edit: String::new(),
            ctl,
        }
    }

    fn toast(&self, text: impl Into<String>, ok: bool) {
        *self.toast.lock().unwrap() = Some(Toast { text: text.into(), ok, at: Instant::now() });
    }

    /// Runs the health checks on a background thread every few seconds.
    fn run_checks(&mut self, ctx: &egui::Context, force: bool) {
        let due = self.last_check.is_none_or(|t| t.elapsed() >= CHECK_INTERVAL);
        if !(due || force) || self.checking.swap(true, Ordering::AcqRel) {
            return;
        }
        self.last_check = Some(Instant::now());
        let (ctl, checking, ctx) = (self.ctl.clone(), self.checking.clone(), ctx.clone());
        std::thread::spawn(move || {
            let checks = diagnostics::run(&ctl);
            *ctl.checks.lock().unwrap() = checks;
            checking.store(false, Ordering::Release);
            ctx.request_repaint();
        });
    }

    fn apply_fix(&mut self, fix: Fix, ctx: &egui::Context) {
        {
            let mut f = self.fixing.lock().unwrap();
            if f.is_some() {
                return;
            }
            *f = Some(fix.clone());
        }
        *self.manual_cmd.lock().unwrap() = None;
        let (ctl, fixing, toast, manual, ctx) = (
            self.ctl.clone(),
            self.fixing.clone(),
            self.toast.clone(),
            self.manual_cmd.clone(),
            ctx.clone(),
        );
        std::thread::spawn(move || {
            let result = diagnostics::apply(&fix, &ctl);
            let (text, ok) = match result {
                Ok(m) => (m, true),
                Err(e) => {
                    if let Fix::OpenFirewall { port } = fix {
                        *manual.lock().unwrap() = Some(crate::firewall::manual_command(port));
                    }
                    (format!("Could not fix it: {e}"), false)
                }
            };
            *toast.lock().unwrap() = Some(Toast { text, ok, at: Instant::now() });
            *ctl.checks.lock().unwrap() = diagnostics::run(&ctl);
            *fixing.lock().unwrap() = None;
            ctx.request_repaint();
        });
    }

    // ------------------------------------------------------------------ sections

    fn header(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Remote Work").size(24.0).strong().color(TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (color, text) = match self.ctl.status() {
                    ServerStatus::Running { port } => (OK, format!("Running · port {port}")),
                    ServerStatus::Starting => (WARN, "Starting…".to_string()),
                    ServerStatus::Failed { .. } => (BAD, "Not running".to_string()),
                };
                pill(ui, color, &text);
            });
        });

        let mut toast = self.toast.lock().unwrap();
        if let Some(t) = toast.as_ref() {
            if t.at.elapsed() > Duration::from_secs(8) {
                *toast = None;
            } else {
                ui.add_space(8.0);
                Frame::new()
                    .fill(if t.ok { OK } else { BAD }.gamma_multiply(0.15))
                    .stroke(Stroke::new(1.0, if t.ok { OK } else { BAD }.gamma_multiply(0.5)))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(&t.text).color(TEXT));
                    });
            }
        }
    }

    fn pair_card(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            section_title(ui, "Pair a phone");
            let ServerStatus::Running { port } = self.ctl.status() else {
                ui.label(RichText::new("The server is not running — see Status below.").color(DIM));
                return;
            };
            let state = self.ctl.state.clone();
            let pin = state.current_pin();
            let fixed = state.is_fixed_pin();
            let (id, _name) = {
                let c = state.config.lock().unwrap();
                (c.device_id.clone(), c.name.clone())
            };
            let ip = crate::net::lan_ip().map(|i| i.to_string()).unwrap_or_else(|| "?".into());
            let uri = format!("remotework://pair?host={ip}&port={port}&pin={pin}&id={id}");

            ui.horizontal(|ui| {
                self.draw_qr(ui, &uri, 176.0);
                ui.add_space(14.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new("PIN").color(DIM));
                    ui.label(
                        RichText::new(format!("{} {}", &pin[..3], &pin[3..]))
                            .font(FontId::monospace(40.0))
                            .strong()
                            .color(TEXT),
                    );
                    ui.horizontal(|ui| {
                        if ui.button("Copy").clicked() {
                            ui.ctx().copy_text(pin.clone());
                            self.toast("PIN copied", true);
                        }
                        if !fixed && ui.button("New PIN").clicked() {
                            state.regenerate_pin();
                        }
                    });
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(if fixed { "Fixed PIN" } else { "Changes after each pairing" })
                            .small()
                            .color(DIM),
                    );
                    ui.add_space(10.0);
                    ui.label(RichText::new("Address").color(DIM));
                    ui.label(RichText::new(format!("{ip}:{port}")).monospace().color(TEXT));
                });
            });
            ui.add_space(10.0);
            ui.label(
                RichText::new(
                    "Scan the code with the Remote Work app, or tap this computer under \"Nearby\" and enter the PIN.",
                )
                .color(DIM),
            );
        });
    }

    fn checks_card(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        card(ui, |ui| {
            ui.horizontal(|ui| {
                section_title(ui, "Status");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if self.checking.load(Ordering::Acquire) {
                        ui.spinner();
                    } else if ui.small_button("Check again").clicked() {
                        self.run_checks(&ctx, true);
                    }
                });
            });

            let checks = self.ctl.checks.lock().unwrap().clone();
            if checks.is_empty() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Checking…").color(DIM));
                });
            }
            let fixing = self.fixing.lock().unwrap().clone();
            let mut clicked: Option<Fix> = None;
            for (i, c) in checks.iter().enumerate() {
                if i > 0 {
                    ui.add_space(4.0);
                    ui.separator();
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let color = match c.level {
                        Level::Ok => OK,
                        Level::Info => ACCENT,
                        Level::Warning => WARN,
                        Level::Problem => BAD,
                    };
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(14.0, 18.0), Sense::hover());
                    ui.painter().circle_filled(rect.center(), 5.0, color);
                    ui.vertical(|ui| {
                        ui.label(RichText::new(c.title).strong().color(TEXT));
                        ui.add(egui::Label::new(RichText::new(&c.detail).color(DIM)).wrap());
                        if let Some(fix) = &c.fix {
                            ui.add_space(4.0);
                            if fixing.as_ref() == Some(fix) {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(RichText::new("Working… (enter your password if asked)").color(DIM));
                                });
                            } else if ui
                                .add_enabled(fixing.is_none(), primary_button(fix.label()))
                                .clicked()
                            {
                                clicked = Some(fix.clone());
                            }
                        }
                    });
                });
            }
            if let Some(fix) = clicked {
                self.apply_fix(fix, &ctx);
            }

            let manual = self.manual_cmd.lock().unwrap().clone();
            if let Some(cmd) = manual {
                ui.add_space(10.0);
                ui.label(RichText::new("You can also run this in a terminal:").color(DIM));
                Frame::new()
                    .fill(BG)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(&cmd).monospace().color(TEXT)).wrap());
                    });
                if ui.button("Copy command").clicked() {
                    ui.ctx().copy_text(cmd);
                    self.toast("Command copied", true);
                }
            }
        });
    }

    fn devices_card(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            section_title(ui, "Phones");
            let all = self.ctl.state.sessions();
            let sessions: Vec<_> = all.iter().filter(|s| !s.listener).cloned().collect();
            if !sessions.is_empty() {
                ui.label(RichText::new("Connected now").color(DIM));
                for s in &sessions {
                    ui.horizontal(|ui| {
                        dot(ui, OK);
                        ui.label(RichText::new(&s.name).strong().color(TEXT));
                        ui.label(
                            RichText::new(format!("{} · since {}", s.peer.ip(), diagnostics::ago(s.since)))
                                .color(DIM),
                        );
                    });
                }
                ui.add_space(8.0);
            }

            let clients = self.ctl.state.config.lock().unwrap().clients.clone();
            if clients.is_empty() {
                ui.label(RichText::new("No phones paired yet.").color(DIM));
                return;
            }
            ui.label(RichText::new("Paired").color(DIM));
            let mut forget: Option<String> = None;
            for c in &clients {
                ui.horizontal(|ui| {
                    dot(ui, DIM);
                    ui.label(RichText::new(&c.name).color(TEXT));
                    let at = UNIX_EPOCH + Duration::from_secs(c.paired_at);
                    ui.label(RichText::new(format!("paired {}", diagnostics::ago(at))).color(DIM));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let confirming = self.confirm_forget.as_deref() == Some(c.token_sha256.as_str());
                        let label = if confirming { "Click again to forget" } else { "Forget" };
                        let btn = egui::Button::new(RichText::new(label).color(if confirming { BAD } else { DIM }))
                            .small();
                        if ui.add(btn).clicked() {
                            if confirming {
                                forget = Some(c.token_sha256.clone());
                            } else {
                                self.confirm_forget = Some(c.token_sha256.clone());
                            }
                        }
                    });
                });
            }
            if let Some(sha) = forget {
                self.confirm_forget = None;
                match self.ctl.forget_client(&sha) {
                    Ok(()) => self.toast("Phone removed. It will need the PIN to connect again.", true),
                    Err(e) => self.toast(format!("Could not save: {e}"), false),
                }
            }
        });
    }

    fn mic_card(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            section_title(ui, "Phone microphone");
            let mics: Vec<_> = self.ctl.state.mics.lock().unwrap().iter().map(|(_, m)| m.clone()).collect();
            if mics.is_empty() {
                ui.label(RichText::new("Not receiving. Tap the mic button in the app to start.").color(DIM));
            }
            for m in &mics {
                ui.horizontal(|ui| {
                    dot(ui, BAD);
                    ui.label(RichText::new(&m.client).strong().color(TEXT));
                    ui.label(
                        RichText::new(format!(
                            "{} Hz · {} · {:.0} s · started {}",
                            m.sample_rate,
                            if m.channels == 1 { "mono" } else { "stereo" },
                            m.seconds(),
                            diagnostics::ago(m.since)
                        ))
                        .color(DIM),
                    );
                });
                level_meter(ui, m.level);
                if m.as_system_mic {
                    ui.label(
                        RichText::new(format!(
                            "✔ Apps on this computer hear it as \"{}\" (default input)",
                            crate::virtual_mic::DESCRIPTION
                        ))
                        .color(OK),
                    );
                } else if let Some(e) = &m.system_mic_error {
                    ui.label(RichText::new(format!("Not available as a microphone: {e}")).color(WARN));
                }
                if let Some(f) = &m.file {
                    ui.label(RichText::new(format!("Recording to {}", f.display())).small().color(DIM));
                }
                ui.add_space(6.0);
            }

            let mut as_mic = self.ctl.state.config.lock().unwrap().virtual_mic;
            if ui
                .checkbox(&mut as_mic, "Use the phone as this computer's microphone")
                .on_hover_text("Applies the next time you turn the mic on in the app.")
                .changed()
            {
                let mut cfg = self.ctl.state.config.lock().unwrap();
                cfg.virtual_mic = as_mic;
                let _ = cfg.save();
            }
            let mut record = self.ctl.state.config.lock().unwrap().record_mic;
            if ui.checkbox(&mut record, "Save what the phone sends to a WAV file (for testing)").changed() {
                let mut cfg = self.ctl.state.config.lock().unwrap();
                cfg.record_mic = record;
                let _ = cfg.save();
            }
            let last = self.ctl.state.last_recording.lock().unwrap().clone();
            ui.horizontal(|ui| {
                if let Some(path) = &last {
                    if ui.add(primary_button("Play last recording")).clicked() {
                        open_path(path);
                    }
                }
                if ui.button("Open recordings folder").clicked() {
                    let dir = crate::recorder::recordings_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    open_path(&dir);
                }
            });
            if let Some(path) = &last {
                ui.label(
                    RichText::new(path.file_name().unwrap_or_default().to_string_lossy()).small().color(DIM),
                );
            }
        });
    }

    fn messages_card(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            section_title(ui, "Messages to phone");
            let listeners: Vec<_> = self.ctl.state.sessions().into_iter().filter(|s| s.listener).collect();
            if listeners.is_empty() {
                ui.horizontal(|ui| {
                    dot(ui, DIM);
                    ui.label(RichText::new("No phone is listening. Messages are kept until one connects.").color(DIM));
                });
            } else {
                for s in &listeners {
                    ui.horizontal(|ui| {
                        dot(ui, OK);
                        ui.label(RichText::new(&s.name).strong().color(TEXT));
                        ui.label(RichText::new(format!("listening · {}", s.peer.ip())).color(DIM));
                    });
                }
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let send = ui.add(
                    TextEdit::singleline(&mut self.message_edit)
                        .hint_text("Type a test message…")
                        .desired_width(ui.available_width() - 70.0),
                );
                let enter = send.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let ready = !self.message_edit.trim().is_empty();
                if (ui.add_enabled(ready, primary_button("Send")).clicked() || (enter && ready)) && ready {
                    let (_, n) = self.ctl.state.notify(self.message_edit.trim(), "", None);
                    self.message_edit.clear();
                    self.toast(if n == 0 { "Saved; will be delivered when a phone connects".to_string() } else { format!("Sent to {n} phone(s)") }, true);
                }
            });
            ui.add_space(6.0);
            ui.label(RichText::new("From a terminal or script:").small().color(DIM));
            Frame::new().fill(BG).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(8)).show(ui, |ui| {
                ui.label(RichText::new("rw notify \"Task 1 done\" \"Details here\"").monospace().color(TEXT));
            });

            let recent = self.ctl.state.recent_notifications(5);
            if !recent.is_empty() {
                ui.add_space(8.0);
                ui.label(RichText::new("Recent").color(DIM));
                for n in &recent {
                    let at = UNIX_EPOCH + Duration::from_millis(n.ts);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&n.title).color(TEXT));
                        if !n.body.is_empty() {
                            ui.label(RichText::new(n.body.lines().next().unwrap_or("")).color(DIM));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(diagnostics::ago(at)).small().color(DIM));
                        });
                    });
                }
            }
        });
    }

    fn settings_card(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        card(ui, |ui| {
            section_title(ui, "Settings");
            let cfg = self.ctl.state.config.lock().unwrap().clone();

            // Name
            ui.label(RichText::new("Computer name").color(DIM));
            ui.horizontal(|ui| {
                ui.add(TextEdit::singleline(&mut self.name_edit).desired_width(220.0).char_limit(48));
                let changed = self.name_edit.trim() != cfg.name && !self.name_edit.trim().is_empty();
                if ui.add_enabled(changed, primary_button("Save")).clicked() {
                    match self.ctl.set_name(&self.name_edit) {
                        Ok(()) => self.toast("Name saved", true),
                        Err(e) => self.toast(format!("Could not save: {e}"), false),
                    }
                }
            });
            ui.add_space(12.0);

            // Port
            ui.label(RichText::new("Port").color(DIM));
            ui.horizontal(|ui| {
                ui.add(TextEdit::singleline(&mut self.port_edit).desired_width(90.0).char_limit(5));
                self.port_edit.retain(|c| c.is_ascii_digit());
                let parsed = self.port_edit.parse::<u16>().ok().filter(|p| *p >= 1024);
                let changed = parsed.is_some_and(|p| p != cfg.port);
                if ui.add_enabled(changed, primary_button("Apply")).clicked() {
                    let port = parsed.unwrap();
                    if !crate::net::port_free(port) {
                        self.toast(format!("Port {port} is used by another program. Pick another one."), false);
                    } else {
                        match self.ctl.set_port(port) {
                            Ok(()) => self.toast(format!("Now listening on port {port}"), true),
                            Err(e) => self.toast(format!("Could not save: {e}"), false),
                        }
                        self.run_checks(&ctx, true);
                    }
                }
                if ui.button("Default").clicked() {
                    self.port_edit = protocol::DEFAULT_PORT.to_string();
                }
            });
            if !self.port_edit.is_empty() && self.port_edit.parse::<u16>().is_ok_and(|p| p < 1024) {
                ui.label(RichText::new("Use a port between 1024 and 65535.").small().color(WARN));
            }
            ui.add_space(12.0);

            // PIN
            ui.label(RichText::new("Pairing PIN").color(DIM));
            let was_fixed = cfg.fixed_pin.is_some();
            if ui.radio_value(&mut self.pin_fixed, false, "Random — new PIN after each pairing").changed()
                && was_fixed
            {
                match self.ctl.set_fixed_pin(None) {
                    Ok(()) => self.toast("Using a random PIN", true),
                    Err(e) => self.toast(format!("Could not save: {e}"), false),
                }
            }
            ui.radio_value(&mut self.pin_fixed, true, "Fixed — always the same PIN");
            if self.pin_fixed {
                ui.horizontal(|ui| {
                    ui.add_space(24.0);
                    ui.add(
                        TextEdit::singleline(&mut self.pin_edit)
                            .desired_width(110.0)
                            .char_limit(6)
                            .hint_text("6 digits")
                            .font(FontId::monospace(18.0)),
                    );
                    self.pin_edit.retain(|c| c.is_ascii_digit());
                    let valid = is_valid_pin(&self.pin_edit);
                    let changed = cfg.fixed_pin.as_deref() != Some(self.pin_edit.as_str());
                    if ui.add_enabled(valid && changed, primary_button("Save PIN")).clicked() {
                        match self.ctl.set_fixed_pin(Some(self.pin_edit.clone())) {
                            Ok(()) => self.toast("Fixed PIN saved", true),
                            Err(e) => self.toast(format!("Could not save: {e}"), false),
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.add_space(24.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Anyone on your network who knows this PIN can pair. \
                                 After 5 wrong tries, pairing is locked for 5 minutes.",
                            )
                            .small()
                            .color(DIM),
                        )
                        .wrap(),
                    );
                });
            }
        });
    }

    fn draw_qr(&mut self, ui: &mut Ui, uri: &str, size: f32) {
        if self.qr.as_ref().is_none_or(|(u, _, _)| u != uri) {
            if let Ok(code) = QrCode::new(uri.as_bytes()) {
                let w = code.width();
                let modules = code.to_colors().into_iter().map(|c| c == qrcode::Color::Dark).collect();
                self.qr = Some((uri.to_string(), modules, w));
            }
        }
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, CornerRadius::same(12), Color32::WHITE);
        let Some((_, modules, w)) = &self.qr else { return };
        let quiet = 2.0;
        let cell = size / (*w as f32 + quiet * 2.0);
        for (i, dark) in modules.iter().enumerate() {
            if *dark {
                let (x, y) = ((i % w) as f32, (i / w) as f32);
                let min = rect.min + Vec2::new((x + quiet) * cell, (y + quiet) * cell);
                painter.rect_filled(
                    egui::Rect::from_min_size(min, Vec2::splat(cell + 0.3)),
                    CornerRadius::ZERO,
                    Color32::BLACK,
                );
            }
        }
    }
}

impl eframe::App for AgentApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.run_checks(&ctx, false);
        // Keep session list, PIN and checks fresh.
        let live_mic = !self.ctl.state.mics.lock().unwrap().is_empty();
        ctx.request_repaint_after(Duration::from_millis(if live_mic { 60 } else { 1000 }));

        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG).inner_margin(Margin::same(18)))
            .show(ui, |ui| {
                ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    self.header(ui);
                    ui.add_space(14.0);
                    self.pair_card(ui);
                    self.checks_card(ui);
                    self.devices_card(ui);
                    self.mic_card(ui);
                    self.messages_card(ui);
                    self.settings_card(ui);
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Remote access works while this window is open.")
                            .small()
                            .color(DIM),
                    );
                });
            });
    }
}

// ---------------------------------------------------------------------- widgets

fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
    ui.add_space(12.0);
}

fn section_title(ui: &mut Ui, title: &str) {
    ui.label(RichText::new(title).size(16.0).strong().color(TEXT));
    ui.add_space(6.0);
}

fn primary_button(label: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(label.to_string()).color(Color32::WHITE))
        .fill(ACCENT)
        .corner_radius(CornerRadius::same(8))
}

fn level_meter(ui: &mut Ui, level: f32) {
    let width = ui.available_width().min(360.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 10.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(5), BG);
    // Perceptual scale: speech peaks sit around 0.1–0.5 linear.
    let v = (level.max(1e-4).log10() / 3.0 + 1.0).clamp(0.0, 1.0);
    let mut fill = rect;
    fill.set_width(width * v);
    let color = if level > 0.95 { BAD } else if v > 0.66 { WARN } else { OK };
    p.rect_filled(fill, CornerRadius::same(5), color);
}

/// Opens a file or folder with the OS default app.
fn open_path(path: &std::path::Path) {
    #[cfg(target_os = "linux")]
    let cmd = "xdg-open";
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(windows)]
    let cmd = "explorer";
    if let Err(e) = std::process::Command::new(cmd).arg(path).spawn() {
        tracing::warn!("could not open {}: {e}", path.display());
    }
}

fn dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 10.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

fn pill(ui: &mut Ui, color: Color32, text: &str) {
    Frame::new()
        .fill(color.gamma_multiply(0.15))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                dot(ui, color);
                ui.label(RichText::new(text).color(color));
            });
        });
}

fn style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.extreme_bg_color = BG;
    v.selection.bg_fill = ACCENT.gamma_multiply(0.6);
    v.hyperlink_color = ACCENT;
    v.widgets.inactive.corner_radius = CornerRadius::same(8);
    v.widgets.hovered.corner_radius = CornerRadius::same(8);
    v.widgets.active.corner_radius = CornerRadius::same(8);
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(0x2A, 0x2E, 0x38);
    ctx.set_visuals(v);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = Vec2::new(8.0, 6.0);
        s.spacing.button_padding = Vec2::new(12.0, 6.0);
        s.text_styles.insert(egui::TextStyle::Body, FontId::proportional(14.5));
        s.text_styles.insert(egui::TextStyle::Button, FontId::proportional(14.0));
    });
}
