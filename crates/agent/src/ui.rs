//! The agent's desktop window (egui).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Frame, Layout, Margin, RichText, ScrollArea, Sense, Stroke,
    TextEdit, Ui, Vec2, ViewportCommand,
};
use qrcode::QrCode;

use crate::claude_code;
use crate::controller::{Controller, ServerStatus};
use crate::diagnostics::{self, Fix, Level};
use crate::state::{is_valid_pin, NewMessage};
use crate::tunnel::{self, Problem, Provider, TunnelStatus};
use protocol::human_bytes as human;

const BG: Color32 = Color32::from_rgb(0x11, 0x13, 0x18);
const CARD: Color32 = Color32::from_rgb(0x1A, 0x1D, 0x24);
const BORDER: Color32 = Color32::from_rgb(0x27, 0x2B, 0x35);
const ACCENT: Color32 = Color32::from_rgb(0x4F, 0x7C, 0xFF);
const OK: Color32 = Color32::from_rgb(0x3D, 0xDC, 0x84);
const WARN: Color32 = Color32::from_rgb(0xF5, 0xB8, 0x41);
const BAD: Color32 = Color32::from_rgb(0xFF, 0x5C, 0x5C);
const DIM: Color32 = Color32::from_rgb(0x9A, 0xA0, 0xAC);
const TEXT: Color32 = Color32::from_rgb(0xE8, 0xEA, 0xEF);

/// 192×192 PNG, the same as the phone app's.
pub const ICON: &[u8] = include_bytes!("../../../mobile/android/app/src/main/res/mipmap-xxxhdpi/ic_launcher.png");

const CHECK_INTERVAL: Duration = Duration::from_secs(6);

pub fn run(ctl: Arc<Controller>) -> anyhow::Result<()> {
    let icon = eframe::icon_data::from_png_bytes(ICON).unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Remote Work")
            .with_app_id("remote-work")
            .with_icon(icon)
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
    token_edit: String,
    domain_edit: String,
    /// Asks what closing the window means.
    closing: bool,
    /// Looked up together with the checks: these read files.
    autostart: bool,
    claude: Option<bool>,
    raise: tokio::task::JoinHandle<()>,
}

impl Drop for AgentApp {
    fn drop(&mut self) {
        self.raise.abort();
    }
}

impl AgentApp {
    fn new(cc: &eframe::CreationContext<'_>, ctl: Arc<Controller>) -> Self {
        style(&cc.egui_ctx);
        let cfg = ctl.state.config.lock().unwrap().clone();
        let (mut wanted, ctx) = (ctl.state.show_window.subscribe(), cc.egui_ctx.clone());
        let raise = ctl.rt.spawn(async move {
            while wanted.changed().await.is_ok() {
                ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(ViewportCommand::Focus);
                ctx.request_repaint();
            }
        });
        Self {
            closing: false,
            autostart: false,
            claude: None,
            raise,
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
            token_edit: String::new(),
            domain_edit: cfg.ngrok_domain.clone().unwrap_or_default(),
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
        self.look_up();
        let (ctl, checking, ctx) = (self.ctl.clone(), self.checking.clone(), ctx.clone());
        std::thread::spawn(move || {
            let checks = diagnostics::run(&ctl);
            *ctl.checks.lock().unwrap() = checks;
            checking.store(false, Ordering::Release);
            ctx.request_repaint();
        });
    }

    fn look_up(&mut self) {
        self.autostart = crate::autostart::enabled();
        self.claude = claude_code::found().then(claude_code::connected);
    }

    fn change_config(&self, change: impl FnOnce(&mut crate::config::Config)) {
        let mut cfg = self.ctl.state.config.lock().unwrap();
        change(&mut cfg);
        if let Err(e) = cfg.save() {
            drop(cfg);
            self.toast(format!("Could not save: {e}"), false);
        }
    }

    fn quit(&self, ctx: &egui::Context) {
        self.ctl.quit.store(true, Ordering::Relaxed);
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    /// The first time, closing the window asks what it should mean.
    fn handle_close(&mut self, ctx: &egui::Context) {
        let background = self.ctl.state.config.lock().unwrap().background;
        if ctx.input(|i| i.viewport().close_requested()) && !self.ctl.quit.load(Ordering::Relaxed) {
            if background.is_none() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.closing = true;
            } else if cfg!(target_os = "macos") && background == Some(true) {
                // There a program can't open a window again after its last one closed.
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
            }
        }
        if !self.closing {
            return;
        }
        let mut choice = None;
        let shown = egui::Modal::new(egui::Id::unique("closing")).show(ctx, |ui| {
            ui.set_width(340.0);
            section_title(ui, "Keep running without the window?");
            let text = "Your phone can then still connect, and get messages. Open Remote Work again to see this window.";
            ui.label(RichText::new(text).color(DIM));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.add(primary_button("Keep running")).clicked() {
                    choice = Some(true);
                }
                if ui.button("Quit").clicked() {
                    choice = Some(false);
                }
            });
            ui.label(RichText::new("You can change this under Settings.").small().color(DIM));
        });
        if shown.should_close() {
            self.closing = false;
        }
        if let Some(keep) = choice {
            self.closing = false;
            self.change_config(|c| c.background = Some(keep));
            if keep { ctx.send_viewport_cmd(ViewportCommand::Close) } else { self.quit(ctx) }
        }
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
            let ip = crate::net::lan_ip().map(|i| i.to_string()).unwrap_or_else(|| "?".into());
            let uri = state.pairing_uri(&ip, port);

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

    fn remote_card(&mut self, ui: &mut Ui) {
        let status = self.ctl.remote_status();
        let cfg = self.ctl.state.config.lock().unwrap().clone();
        card(ui, |ui| {
            ui.horizontal(|ui| {
                section_title(ui, "Access from anywhere");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| match &status {
                    TunnelStatus::Off => pill(ui, DIM, "Off"),
                    TunnelStatus::Installing { .. } => pill(ui, WARN, "Installing…"),
                    TunnelStatus::Starting => pill(ui, WARN, "Connecting…"),
                    TunnelStatus::Reconnecting { .. } => pill(ui, WARN, "Reconnecting…"),
                    TunnelStatus::Online { .. } => pill(ui, OK, "Online"),
                    TunnelStatus::Failed(_) => pill(ui, BAD, "Needs attention"),
                });
            });
            let note = |ui: &mut Ui, text: &str, color| {
                ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
            };

            let mut on = cfg.remote_access;
            if ui.checkbox(&mut on, "Let my phone connect from outside this network").changed()
                && let Err(e) = self.ctl.set_remote_access(on)
            {
                self.toast(format!("Could not save: {e}"), false);
            }
            if !cfg.remote_access {
                note(
                    ui,
                    "Works on mobile data and any Wi-Fi. No domain name or router setup needed; \
                     whatever is missing is installed for you.",
                    DIM,
                );
                return;
            }
            let mut provider = cfg.tunnel_provider;
            ui.radio_value(&mut provider, Provider::Ngrok, "ngrok: free account, the address never changes, 1 GB a month");
            ui.radio_value(
                &mut provider,
                Provider::Cloudflare,
                "Cloudflare: no account, new address every time this program starts",
            );
            if provider != cfg.tunnel_provider {
                if let Err(e) = self.ctl.set_tunnel_provider(provider) {
                    self.toast(format!("Could not save: {e}"), false);
                }
                return; // redrawn with the new service on the next frame
            }
            ui.add_space(4.0);

            let mut ask_token = false;
            match &status {
                TunnelStatus::Online { host } => {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(host).monospace().color(TEXT));
                        if ui.small_button("Copy").clicked() {
                            ui.ctx().copy_text(host.clone());
                            self.toast("Address copied", true);
                        }
                    });
                    note(ui, "Phones already paired learn this address the next time they connect at home.", DIM);
                    if provider == Provider::Cloudflare {
                        note(ui, "If this computer restarts while you are away, the phone can't find it until you are home again.", WARN);
                    }
                }
                TunnelStatus::Reconnecting { reason } => note(ui, reason, DIM),
                TunnelStatus::Failed(p) => {
                    note(ui, &p.message(), WARN);
                    ask_token = matches!(p, Problem::NeedsToken | Problem::BadToken);
                    ui.horizontal(|ui| {
                        if let Problem::NotInstalled(p, _) = p {
                            ui.hyperlink_to(format!("Install {} yourself", p.name()), p.download_url());
                        }
                        if ask_token {
                            ui.hyperlink_to("Get your authtoken", tunnel::TOKEN_URL);
                        } else if ui.button("Try again").clicked() {
                            self.ctl.apply_remote_access();
                        }
                    });
                }
                TunnelStatus::Installing { percent } => {
                    note(ui, &format!("Downloading {} from its official site. This happens only once.", provider.name()), DIM);
                    ui.add(egui::ProgressBar::new(*percent as f32 / 100.0).show_percentage().fill(ACCENT));
                    ui.ctx().request_repaint_after(Duration::from_millis(200));
                }
                TunnelStatus::Off | TunnelStatus::Starting => {}
            }
            if ask_token {
                self.token_row(ui, &cfg);
            }

            if provider != Provider::Ngrok {
                return;
            }
            let month = self.ctl.state.usage.lock().unwrap().this_month();
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                note(
                    ui,
                    &format!(
                        "Used through the internet this month: {}. ngrok's free plan stops at 1 GB a month.",
                        human(month.internet_sent + month.internet_received)
                    ),
                    if month.internet_sent > 800_000_000 { WARN } else { DIM },
                );
                ui.hyperlink_to("ngrok usage", tunnel::USAGE_URL);
            });

            ui.add_space(4.0);
            egui::CollapsingHeader::new(RichText::new("ngrok settings").color(DIM)).show(ui, |ui| {
                if !ask_token {
                    self.token_row(ui, &cfg);
                }
                ui.label(RichText::new("Domain (optional, paid ngrok plans)").color(DIM));
                ui.horizontal(|ui| {
                    ui.add(
                        TextEdit::singleline(&mut self.domain_edit)
                            .hint_text("the one in your ngrok account")
                            .desired_width(240.0),
                    );
                    let domain = tunnel::clean_domain(&self.domain_edit);
                    let valid = domain.is_some() || self.domain_edit.trim().is_empty();
                    if ui.add_enabled(valid && domain != cfg.ngrok_domain, primary_button("Save")).clicked() {
                        self.save_ngrok(cfg.ngrok_authtoken.clone(), domain);
                    }
                });
            });
        });
    }

    fn token_row(&mut self, ui: &mut Ui, cfg: &crate::config::Config) {
        ui.label(RichText::new("Authtoken").color(DIM));
        ui.horizontal(|ui| {
            let hint = if cfg.ngrok_authtoken.is_some() { "saved; paste a new one to replace it" } else { "paste it here" };
            ui.add(TextEdit::singleline(&mut self.token_edit).password(true).hint_text(hint).desired_width(240.0));
            let token = tunnel::clean_token(&self.token_edit);
            if ui.add_enabled(token.is_some(), primary_button("Save")).clicked() {
                self.save_ngrok(token, cfg.ngrok_domain.clone());
                self.token_edit.clear();
            }
            if cfg.ngrok_authtoken.is_some() && ui.button("Remove").clicked() {
                self.save_ngrok(None, cfg.ngrok_domain.clone());
            }
        });
    }

    fn save_ngrok(&mut self, token: Option<String>, domain: Option<String>) {
        match self.ctl.set_ngrok(token, domain) {
            Ok(()) => self.toast("ngrok settings saved", true),
            Err(e) => self.toast(format!("Could not save: {e}"), false),
        }
    }

    fn usage_card(&mut self, ui: &mut Ui) {
        card(ui, |ui| {
            section_title(ui, "Data usage");
            let log = self.ctl.state.usage.lock().unwrap().clone();
            let m = log.this_month();
            ui.label(
                RichText::new(format!(
                    "This month: {} ({} through the internet)",
                    human(m.sent + m.received),
                    human(m.internet_sent + m.internet_received)
                ))
                .color(TEXT),
            );
            if log.sessions.is_empty() {
                ui.label(RichText::new("Sessions appear here after a phone connects.").color(DIM));
                return;
            }
            ui.add_space(4.0);
            ui.label(RichText::new("Last sessions (↑ sent to the phone, ↓ received from it)").small().color(DIM));
            for s in log.sessions.iter().rev().take(8) {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&s.phone).color(TEXT));
                    ui.label(
                        RichText::new(format!(
                            "{}{}",
                            duration(s.seconds),
                            if s.internet { " · internet" } else { "" }
                        ))
                        .color(DIM),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let at = UNIX_EPOCH + Duration::from_secs(s.started);
                        ui.label(RichText::new(diagnostics::ago(at)).small().color(DIM));
                        ui.label(RichText::new(format!("↑ {}  ↓ {}", human(s.sent), human(s.received))).color(TEXT));
                    });
                });
            }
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
                            RichText::new(format!(
                                "{}{} · {}",
                                s.peer,
                                match (s.internet, s.encrypted) {
                                    (true, _) => " (internet)",
                                    (_, true) => " (encrypted)",
                                    // The app is older than this program.
                                    _ => " (not encrypted: update the app)",
                                },
                                diagnostics::ago(s.since)
                            ))
                            .color(DIM),
                        );
                    });
                    let t = s.traffic.info();
                    ui.horizontal(|ui| {
                        ui.add_space(18.0);
                        ui.label(
                            RichText::new(format!("↑ {}   ↓ {}", human(t.sent), human(t.received))).strong().color(TEXT),
                        );
                        ui.label(
                            RichText::new(format!(
                                "now {}/s · about {} per hour",
                                human(t.sent_per_sec + t.received_per_sec),
                                human(t.bytes_per_hour())
                            ))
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
                            "✔ Apps on this computer hear it as \"{}\"{}",
                            crate::virtual_mic::DESCRIPTION,
                            if crate::virtual_mic::BECOMES_DEFAULT { " (default input)" } else { "; choose it in the app" }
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
                        ui.label(RichText::new(format!("listening · {}", s.peer)).color(DIM));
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
                    let title = self.message_edit.trim().to_string();
                    let (_, n) = self.ctl.state.send_message(NewMessage { title, ..Default::default() });
                    self.message_edit.clear();
                    self.toast(if n == 0 { "Saved; will be delivered when a phone connects".to_string() } else { format!("Sent to {n} phone(s)") }, true);
                }
            });
            ui.add_space(6.0);
            ui.label(RichText::new("From a terminal, a script or an AI agent: send a message, wait for an answer, or hear when a command finishes.").small().color(DIM));
            Frame::new().fill(BG).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(8)).show(ui, |ui| {
                ui.label(RichText::new("rw notify \"Task 1 done\" \"Details here\"").monospace().color(TEXT));
                ui.label(RichText::new("rw ask \"Deploy now?\" -o Yes -o Later").monospace().color(TEXT));
                ui.label(RichText::new("rw run -- npm run build").monospace().color(TEXT));
            });
            self.claude_row(ui);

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

    fn claude_row(&mut self, ui: &mut Ui) {
        let Some(connected) = self.claude else { return };
        let Some(rw) = crate::installer::shipped_rw() else { return };
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            dot(ui, if connected { OK } else { DIM });
            ui.label(RichText::new("Claude Code").strong().color(TEXT));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let button = if connected { egui::Button::new("Disconnect") } else { primary_button("Connect") };
                if ui.add(button).clicked() {
                    match claude_code::connect((!connected).then_some(rw.as_path())) {
                        Ok(_) if connected => self.toast("Claude Code no longer asks on your phone", true),
                        Ok(_) => self.toast("Connected. Claude Code sessions that are open may need a restart.", true),
                        Err(e) => self.toast(e, false),
                    }
                    self.look_up();
                }
            });
        });
        let text = "While you are away from this computer, it asks for permission on your phone, and tells you when it is done.";
        ui.add(egui::Label::new(RichText::new(text).small().color(DIM)).wrap());
    }

    /// What phones do here besides showing the screen.
    fn activity_card(&mut self, ui: &mut Ui) {
        let state = self.ctl.state.clone();
        let terminals = state.terminals.list();
        let watching = state.watch.lock().unwrap().as_ref().map(|w| w.name.clone());
        let upload = state.last_upload.lock().unwrap().clone();
        if terminals.is_empty() && watching.is_none() && upload.is_none() {
            return;
        }
        card(ui, |ui| {
            section_title(ui, "Used by the phone");
            for t in &terminals {
                ui.horizontal(|ui| {
                    dot(ui, OK);
                    ui.label(RichText::new(format!("Terminal {}", t.id)).strong().color(TEXT));
                    ui.add(egui::Label::new(RichText::new(&t.title).color(DIM)).truncate());
                });
            }
            if !terminals.is_empty() && cfg!(unix) {
                ui.label(RichText::new("Continue here with: rw term --join").small().color(DIM));
            }
            if let Some(name) = watching {
                ui.horizontal(|ui| {
                    dot(ui, WARN);
                    ui.add(egui::Label::new(RichText::new(format!("Watching {name}")).color(TEXT)).truncate());
                    if ui.small_button("Stop").clicked() {
                        *state.watch.lock().unwrap() = None;
                    }
                });
            }
            if let Some(path) = upload {
                ui.horizontal(|ui| {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    ui.label(RichText::new("Received").color(DIM));
                    ui.add(egui::Label::new(RichText::new(name).color(TEXT)).truncate());
                    if ui.small_button("Show folder").clicked() {
                        open_path(path.parent().unwrap_or(&path));
                    }
                });
            }
        });
    }

    fn running_settings(&mut self, ui: &mut Ui, cfg: &crate::config::Config) {
        ui.label(RichText::new("Running").color(DIM));
        let mut start = self.autostart;
        if ui.checkbox(&mut start, "Start together with this computer").changed() {
            match crate::autostart::set(start) {
                Ok(()) => self.autostart = start,
                Err(e) => self.toast(format!("Could not change it: {e}"), false),
            }
        }
        let mut background = cfg.background.unwrap_or(true);
        if ui.checkbox(&mut background, "Keep running when this window is closed").changed() {
            self.change_config(|c| c.background = Some(background));
        }
        let mut awake = cfg.stay_awake;
        if ui.checkbox(&mut awake, "Never let this computer fall asleep").changed() {
            self.change_config(|c| c.stay_awake = awake);
        }
        let text = "Without this it stays awake only while a phone is connected or something is running for it.";
        ui.add(egui::Label::new(RichText::new(text).small().color(DIM)).wrap());
        ui.add_space(12.0);
    }

    fn settings_card(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        card(ui, |ui| {
            section_title(ui, "Settings");
            let cfg = self.ctl.state.config.lock().unwrap().clone();
            self.running_settings(ui, &cfg);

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
    // Quitting from the macOS menu ends the process without returning to `main`.
    fn on_exit(&mut self) {
        if cfg!(target_os = "macos") {
            self.ctl.shutdown();
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.run_checks(&ctx, false);
        self.handle_close(&ctx);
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
                    self.remote_card(ui);
                    self.checks_card(ui);
                    self.devices_card(ui);
                    self.activity_card(ui);
                    self.usage_card(ui);
                    self.mic_card(ui);
                    self.messages_card(ui);
                    self.settings_card(ui);
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let after = if self.ctl.keep_running() {
                            "Phones can connect even when this window is closed."
                        } else {
                            "Phones can connect while this window is open."
                        };
                        ui.label(RichText::new(after).small().color(DIM));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Quit").clicked() {
                                self.quit(&ctx);
                            }
                        });
                    });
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
    if let Err(e) = open_with_os(path.as_os_str()) {
        tracing::warn!("could not open {}: {e}", path.display());
    }
}

/// `target` is a path or a web address.
pub fn open_with_os(target: &std::ffi::OsStr) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    let cmd = "xdg-open";
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(windows)]
    let cmd = "explorer";
    std::process::Command::new(cmd).arg(target).spawn().map(|_| ())
}

fn duration(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min", secs / 60),
        _ => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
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
