//! The MCP button in the top bar (left of Collaborate) and its Studio IDE panel.
//!
//! The button shows the state at a glance: a grey dot when off, green when
//! listening, blue with a count when clients are connected, amber when a
//! call waits for the person, red when it couldn't listen. The panel manages
//! the local server, built-in cloud tunnel, permanent relay URL & 100-char
//! ChatGPT Connect Code, client setup guides (Claude, ChatGPT, CLI/JSON),
//! tool permissions, approval rules, and the live activity feed.

use std::time::{Duration, Instant};

use egui::{Color32, CornerRadius, Margin, RichText, Sense, Stroke, StrokeKind, Vec2};

use super::settings::{normalize_relay_url, Confirm, Group, DEFAULT_PORT, DEFAULT_RELAY_URL};
use crate::app::Editor;
use crate::studio_ui::theme::ThemePalette;

/// The panel's pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Settings,
    Connect,
    Activity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum ClientGuide {
    #[default]
    Claude,
    ChatGpt,
    CliJson,
}

const GREEN: Color32 = Color32::from_rgb(72, 199, 116);
const COPY_FEEDBACK_DURATION: Duration = Duration::from_millis(1800);

/// Where this rustudio binary is (for the stdio command).
fn exe() -> String {
    std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "rustudio".into())
}

fn shell_quote(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-:".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

pub struct Snippets {
    pub claude_http: String,
    pub claude_stdio: String,
    pub json_http: String,
    pub json_stdio: String,
}

/// The URL for a client that can't send a header: the token is its last part.
pub fn connector_url(mcp_url: &str, token: &str) -> String {
    format!("{}/{token}", mcp_url.trim_end_matches('/'))
}

/// The connect commands / configs for a URL and token.
pub fn snippets(url: &str, token: Option<&str>) -> Snippets {
    let exe = exe();
    let header = token
        .map(|t| format!(" --header \"Authorization: Bearer {t}\""))
        .unwrap_or_default();
    let headers = token.map(|t| serde_json::json!({ "Authorization": format!("Bearer {t}") }));
    let mut http = serde_json::json!({ "type": "http", "url": url });
    if let Some(h) = headers {
        http["headers"] = h;
    }
    Snippets {
        claude_http: format!("claude mcp add --scope user --transport http rustudio {url}{header}"),
        claude_stdio: format!("claude mcp add --scope user rustudio -- {} mcp", shell_quote(&exe)),
        json_http: serde_json::to_string_pretty(&serde_json::json!({ "mcpServers": { "rustudio": http } }))
            .unwrap_or_default(),
        json_stdio: serde_json::to_string_pretty(
            &serde_json::json!({ "mcpServers": { "rustudio": { "command": exe, "args": ["mcp"] } } }),
        )
        .unwrap_or_default(),
    }
}

fn mask_secret(secret: &str, keep_prefix: usize) -> String {
    let prefix: String = secret.chars().take(keep_prefix).collect();
    if secret.len() <= keep_prefix {
        prefix
    } else {
        format!("{prefix}••••••••••••••••")
    }
}

fn mask_permanent_url(relay_url: &str, connect_code: &str) -> String {
    let base = normalize_relay_url(relay_url);
    format!(
        "{}/api/mcp/{}",
        base.trim_end_matches('/'),
        mask_secret(connect_code, 5)
    )
}

fn card_frame(t: &ThemePalette) -> egui::Frame {
    egui::Frame::new()
        .fill(t.card)
        .stroke(Stroke::new(1.0, t.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 10))
}

fn sub_box_frame(t: &ThemePalette) -> egui::Frame {
    egui::Frame::new()
        .fill(t.input_bg)
        .stroke(Stroke::new(1.0, t.border_subtle))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 7))
}

fn status_pill(ui: &mut egui::Ui, label: &str, bg: Color32, fg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(label).small().strong().color(fg));
        });
}

fn alpha_tint(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

fn copy_button(
    ui: &mut egui::Ui,
    t: &ThemePalette,
    key: &'static str,
    label: &str,
    text_to_copy: &str,
    primary: bool,
) -> bool {
    let id = egui::Id::new(("mcp_copied_at", key));
    let copied_at = ui.ctx().data(|d| d.get_temp::<Instant>(id));
    let recently_copied = copied_at.is_some_and(|at| at.elapsed() < COPY_FEEDBACK_DURATION);
    if recently_copied {
        ui.ctx().request_repaint_after(Duration::from_millis(120));
    }

    let display = if recently_copied { "Copied!" } else { label };
    let (fill, fg, stroke) = if recently_copied {
        (alpha_tint(t.success, 42), t.success, Stroke::new(1.0, t.success))
    } else if primary {
        (t.accent, t.text_on_accent, Stroke::NONE)
    } else {
        (t.pill_bg, t.text, Stroke::new(1.0, t.border))
    };

    let btn = egui::Button::new(RichText::new(display).size(12.0).strong().color(fg))
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(6))
        .min_size(Vec2::new(0.0, 26.0));

    if ui.add(btn).clicked() {
        ui.ctx().copy_text(text_to_copy.to_string());
        ui.ctx().data_mut(|d| d.insert_temp(id, Instant::now()));
        true
    } else {
        false
    }
}

fn toggle_switch(ui: &mut egui::Ui, on: &mut bool, active_color: Color32, t: &ThemePalette) -> egui::Response {
    let desired = Vec2::new(36.0, 20.0);
    let (rect, mut resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let anim = ui.ctx().animate_bool_responsive(resp.id, *on);
    let bg = if *on {
        active_color
    } else if resp.hovered() {
        t.pill_hover
    } else {
        t.pill_bg
    };
    let radius = rect.height() * 0.5;
    ui.painter().rect_filled(rect, radius, bg);
    ui.painter().rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, if *on { active_color } else { t.border }),
        StrokeKind::Inside,
    );
    let knob_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), anim);
    let knob_col = if *on { t.text_on_accent } else { t.text_muted };
    ui.painter()
        .circle_filled(egui::pos2(knob_x, rect.center().y), radius - 3.0, knob_col);
    resp
}

impl Editor {
    /// One line of state for the button's tooltip and the panel's header.
    pub fn mcp_status_text(&self) -> (Color32, String) {
        if let Some(e) = &self.mcp.error {
            return (crate::studio_ui::theme::current().danger, format!("Couldn't start: {e}"));
        }
        let Some(port) = self.mcp.port() else {
            return (crate::studio_ui::theme::current().text_dim, "Off".into());
        };
        if !self.mcp.confirm.is_empty() {
            return (
                crate::studio_ui::theme::current().warning,
                format!("{} call(s) waiting for your OK", self.mcp.confirm.len()),
            );
        }
        let clients = self.mcp.clients();
        if clients.is_empty() {
            (GREEN, format!("Listening on 127.0.0.1:{port} · no clients yet"))
        } else {
            let names: Vec<String> = clients.iter().map(|c| c.name.clone()).collect();
            (
                crate::studio_ui::theme::current().selection,
                format!(
                    "Listening on 127.0.0.1:{port} · {} client(s): {}",
                    clients.len(),
                    names.join(", ")
                ),
            )
        }
    }

    /// The top bar's MCP button (drawn right to left, so it lands left of
    /// Collaborate).
    pub fn mcp_top_button(&mut self, ui: &mut egui::Ui) {
        let t = crate::studio_ui::theme::current();
        let (col, text) = self.mcp_status_text();
        let clients = self.mcp.clients().len();
        let (r, resp) = ui.allocate_exact_size(Vec2::new(28.0, 24.0), Sense::click());
        let bg = if self.mcp.panel_open {
            t.tab_active
        } else if resp.hovered() {
            t.hover
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(r, 6.0, bg);
        let icon_r = egui::Rect::from_center_size(r.center(), Vec2::splat(16.0));
        rustudio_engine::ti::paint(ui.painter(), icon_r, "mcp", t.text);
        let dot_pos = egui::pos2(r.max.x - 5.5, r.min.y + 5.5);
        ui.painter().circle_filled(dot_pos, 3.5, col);
        if clients > 0 {
            let badge = if clients > 9 { "9+".to_string() } else { clients.to_string() };
            let bg_pos = egui::pos2(r.max.x - 5.5, r.max.y - 5.5);
            ui.painter().circle_filled(bg_pos, 5.5, t.accent);
            ui.painter().text(bg_pos, egui::Align2::CENTER_CENTER, badge, egui::FontId::proportional(8.5), t.text_on_accent);
        }
        self.ui_rects.insert("mcp.button", r);
        if resp.on_hover_text(format!("MCP server: {text}")).clicked() {
            self.mcp.panel_open = !self.mcp.panel_open;
        }
    }

    /// The panel and the confirmation dialog.
    pub fn mcp_windows(&mut self, ctx: &egui::Context) {
        self.ai_agent_windows(ctx);
        self.mcp_confirm_ui(ctx);
        if !self.mcp.panel_open {
            return;
        }
        let mut open = true;
        let at = self
            .ui_rects
            .get("mcp.button")
            .map(|r| egui::pos2(r.max.x + 120.0, r.max.y + 6.0))
            .unwrap_or(egui::pos2(ctx.content_rect().right() - 12.0, 60.0));
        let at = egui::pos2(at.x.min(ctx.content_rect().right() - 8.0), at.y);
        let max_w = (ctx.content_rect().width() - 16.0).clamp(300.0, 600.0);
        let max_h = (ctx.content_rect().height() - 68.0).clamp(260.0, 780.0);
        egui::Window::new("MCP Studio Bridge")
            .id(egui::Id::new("mcp_panel"))
            .order(egui::Order::Foreground)
            .open(&mut open)
            .pivot(egui::Align2::RIGHT_TOP)
            .default_pos(at)
            .default_width(max_w)
            .default_height(max_h)
            .max_width(max_w)
            .max_height(max_h)
            .resizable(true)
            .collapsible(false)
            .show(ctx, |ui| self.mcp_panel(ui));
        self.mcp.panel_open = open;
        if let Some(r) = ctx.memory(|m| m.area_rect(egui::Id::new("mcp_panel"))) {
            self.ui_rects.insert("mcp.panel", r);
        }
    }

    fn mcp_panel(&mut self, ui: &mut egui::Ui) {
        let t = crate::studio_ui::theme::current();
        self.mcp_status_banner_ui(ui, &t);
        ui.add_space(8.0);

        // Modern segmented navigation bar.
        egui::Frame::new()
            .fill(t.panel_alt)
            .stroke(Stroke::new(1.0, t.border_subtle))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(3))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let tabs = [
                        (Tab::Connect, "Connect".to_string()),
                        (Tab::Settings, "Settings".to_string()),
                        (Tab::Activity, format!("Activity ({})", self.mcp.activity.len())),
                    ];
                    let w = ((ui.available_width() - 8.0) / 3.0).max(70.0);
                    for (tab, label) in tabs {
                        let active = self.mcp.tab == tab;
                        let fill = if active { t.tab_active } else { Color32::TRANSPARENT };
                        let fg = if active { t.text } else { t.text_muted };
                        let stroke = if active {
                            Stroke::new(1.0, t.border)
                        } else {
                            Stroke::NONE
                        };
                        let btn = egui::Button::new(RichText::new(label).size(12.5).strong().color(fg))
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(w, 28.0));
                        if ui.add(btn).clicked() {
                            self.mcp.tab = tab;
                        }
                    }
                });
            });

        ui.add_space(8.0);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| match self.mcp.tab {
                Tab::Connect => self.mcp_connect_ui(ui, &t),
                Tab::Settings => self.mcp_settings_ui(ui, &t),
                Tab::Activity => self.mcp_activity_ui(ui, &t),
            });
    }

    fn mcp_status_banner_ui(&mut self, ui: &mut egui::Ui, t: &ThemePalette) {
        let ts = self.mcp.tunnel_state();
        let clients = self.mcp.clients();
        let port = self.mcp.port();

        let (dot_col, pill_label, pill_bg, pill_fg) = if self.mcp.error.is_some() {
            (t.danger, "ERROR", alpha_tint(t.danger, 36), t.danger)
        } else if port.is_some() {
            if ts.connecting {
                (t.warning, "CONNECTING", alpha_tint(t.warning, 36), t.warning)
            } else if !self.mcp.confirm.is_empty() {
                (t.warning, "APPROVAL NEEDED", alpha_tint(t.warning, 36), t.warning)
            } else {
                (GREEN, "ONLINE", alpha_tint(GREEN, 36), GREEN)
            }
        } else {
            (t.text_dim, "OFFLINE", t.pill_bg, t.text_dim)
        };

        card_frame(t).show(ui, |ui| {
            ui.horizontal(|ui| {
                // Live status dot + status pill.
                let (dot_r, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
                ui.painter().circle_filled(dot_r.center(), 5.0, dot_col);
                status_pill(ui, pill_label, pill_bg, pill_fg);

                // Relay status badge.
                if ts.running {
                    if ts.connecting {
                        status_pill(ui, "Tunnel Connecting…", alpha_tint(t.warning, 30), t.warning);
                    } else if ts.relay_registered {
                        status_pill(ui, "Relay Live", alpha_tint(GREEN, 30), GREEN);
                    } else if ts.relay_error.is_some() {
                        status_pill(ui, "Direct Tunnel Only", alpha_tint(t.warning, 30), t.warning);
                    } else {
                        status_pill(ui, "Relay Syncing…", alpha_tint(t.info, 30), t.info);
                    }
                } else if port.is_some() {
                    status_pill(ui, "Local Only", t.pill_bg, t.text_muted);
                }

                // Right-aligned primary On/Off toggle + Retry.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let on = self.mcp.settings.enabled;
                    let (btn_text, btn_fill, btn_fg) = if on {
                        ("Turn Off", t.pill_bg, t.text)
                    } else {
                        ("Turn On", t.accent, t.text_on_accent)
                    };
                    let toggle_btn = egui::Button::new(RichText::new(btn_text).size(12.0).strong().color(btn_fg))
                        .fill(btn_fill)
                        .stroke(if on { Stroke::new(1.0, t.border) } else { Stroke::NONE })
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(72.0, 28.0));
                    if ui.add(toggle_btn).clicked() {
                        self.mcp.settings.enabled = !on;
                        self.mcp.save_settings();
                    }
                    if self.mcp.error.is_some() {
                        let retry_btn = egui::Button::new(RichText::new("Retry").size(12.0).strong().color(t.warning))
                            .fill(alpha_tint(t.warning, 30))
                            .stroke(Stroke::new(1.0, t.warning))
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(56.0, 28.0));
                        if ui.add(retry_btn).clicked() {
                            self.mcp.retry();
                        }
                    }
                });
            });

            if let Some(err) = &self.mcp.error {
                ui.add_space(4.0);
                ui.label(RichText::new(err).small().color(t.danger));
            }

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                let port_text = match port {
                    Some(p) => format!("127.0.0.1:{p}"),
                    None => format!("Port {} (idle)", self.mcp.settings.port),
                };
                status_pill(ui, &port_text, t.input_bg, t.text_muted);

                let count_label = match clients.len() {
                    0 => "0 clients".to_string(),
                    1 => "1 client".to_string(),
                    n => format!("{n} clients"),
                };
                let (c_bg, c_fg) = if clients.is_empty() {
                    (t.input_bg, t.text_dim)
                } else {
                    (alpha_tint(t.accent, 34), t.accent)
                };
                status_pill(ui, &count_label, c_bg, c_fg);

                for client in clients.iter().take(3) {
                    status_pill(ui, &client.name, t.pill_bg, t.text);
                }
                if clients.len() > 3 {
                    status_pill(ui, &format!("+{}", clients.len() - 3), t.pill_bg, t.text_dim);
                }
            });
        });
    }

    fn mcp_permanent_link_hero_card(&mut self, ui: &mut egui::Ui, t: &ThemePalette) {
        let ts = self.mcp.tunnel_state();
        let perm_url = self.mcp.settings.permanent_mcp_url();
        let masked_url = mask_permanent_url(&self.mcp.settings.relay_url, &self.mcp.settings.connect_code);
        let code = self.mcp.settings.connect_code.clone();
        let masked_code = format!("{} ({} chars)", mask_secret(&code, 5), code.len());

        let show_url_id = egui::Id::new("mcp_show_perm_url");
        let show_url = ui.ctx().data(|d| d.get_temp::<bool>(show_url_id)).unwrap_or(false);
        let show_code_id = egui::Id::new("mcp_show_connect_code");
        let show_code = ui.ctx().data(|d| d.get_temp::<bool>(show_code_id)).unwrap_or(false);
        let regen_confirm_id = egui::Id::new("mcp_regen_confirm");
        let regen_confirm = ui
            .ctx()
            .data(|d| d.get_temp::<bool>(regen_confirm_id))
            .unwrap_or(false);

        card_frame(t).show(ui, |ui| {
            // Card Header + Tunnel Start/Stop button.
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new("Permanent Cloud Link").size(14.0).strong().color(t.text));
                    ui.label(
                        RichText::new("Stable HTTPS endpoint & 100-char Connect Code for Claude and ChatGPT.")
                            .small()
                            .color(t.text_dim),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.mcp.port().is_some() {
                        let (lbl, fill, fg) = if ts.running {
                            ("Stop Tunnel", alpha_tint(t.danger, 30), t.danger)
                        } else {
                            ("Start Tunnel", t.accent, t.text_on_accent)
                        };
                        let btn = egui::Button::new(RichText::new(lbl).size(12.0).strong().color(fg))
                            .fill(fill)
                            .stroke(if ts.running { Stroke::new(1.0, t.danger) } else { Stroke::NONE })
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(92.0, 28.0));
                        if ui.add(btn).clicked() {
                            self.mcp.toggle_public_tunnel();
                        }
                    } else {
                        let btn = egui::Button::new(RichText::new("Enable MCP").size(12.0).strong().color(t.text_on_accent))
                            .fill(t.accent)
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(88.0, 28.0));
                        if ui.add(btn).clicked() {
                            self.mcp.settings.enabled = true;
                            self.mcp.save_settings();
                        }
                    }
                });
            });

            if ts.connecting {
                ui.add_space(6.0);
                ui.label(RichText::new("Opening public tunnel and registering with relay…").small().color(t.warning));
            } else if let Some(err) = &ts.error {
                ui.add_space(6.0);
                ui.label(RichText::new(err).small().color(t.danger));
            } else if let Some(r_err) = &ts.relay_error {
                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(alpha_tint(t.warning, 24))
                    .stroke(Stroke::new(1.0, alpha_tint(t.warning, 90)))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!(
                                    "Relay not registered: {r_err}"
                                ))
                                .small()
                                .color(t.warning),
                            )
                            .wrap(),
                        );
                    });
            }

            ui.add_space(10.0);

            // 1. Permanent Claude / ChatGPT MCP URL row.
            ui.horizontal(|ui| {
                ui.label(RichText::new("Permanent MCP URL").size(12.5).strong().color(t.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    copy_button(ui, t, "perm_url", "Copy Permanent URL", &perm_url, true);
                    let toggle_lbl = if show_url { "Hide" } else { "Show" };
                    let show_btn = egui::Button::new(RichText::new(toggle_lbl).size(11.5).color(t.text_muted))
                        .fill(t.pill_bg)
                        .stroke(Stroke::new(1.0, t.border))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(48.0, 26.0));
                    if ui.add(show_btn).clicked() {
                        ui.ctx().data_mut(|d| d.insert_temp(show_url_id, !show_url));
                    }
                });
            });
            ui.add_space(4.0);
            sub_box_frame(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let shown_text = if show_url { &perm_url } else { &masked_url };
                ui.add(
                    egui::Label::new(RichText::new(shown_text).monospace().size(11.5).color(t.text))
                        .wrap(),
                );
            });

            ui.add_space(10.0);

            // 2. 100-char Connect Code row.
            ui.horizontal(|ui| {
                ui.label(RichText::new("100-Char Connect Code").size(12.5).strong().color(t.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if regen_confirm {
                        let cancel_btn = egui::Button::new(RichText::new("Cancel").size(11.5).color(t.text_muted))
                            .fill(t.pill_bg)
                            .stroke(Stroke::new(1.0, t.border))
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(0.0, 26.0));
                        if ui.add(cancel_btn).clicked() {
                            ui.ctx().data_mut(|d| d.insert_temp(regen_confirm_id, false));
                        }
                        let confirm_btn = egui::Button::new(RichText::new("Confirm?").size(11.5).strong().color(t.danger))
                            .fill(alpha_tint(t.danger, 34))
                            .stroke(Stroke::new(1.0, t.danger))
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(0.0, 26.0));
                        if ui.add(confirm_btn).clicked() {
                            self.mcp.regenerate_connect_code();
                            ui.ctx().data_mut(|d| d.insert_temp(regen_confirm_id, false));
                        }
                    } else {
                        let regen_btn = egui::Button::new(RichText::new("Regenerate").size(11.5).color(t.text_muted))
                            .fill(t.pill_bg)
                            .stroke(Stroke::new(1.0, t.border))
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(0.0, 26.0));
                        if ui
                            .add(regen_btn)
                            .on_hover_text("Creates a new 100-character secret and invalidates existing Claude & ChatGPT links")
                            .clicked()
                        {
                            ui.ctx().data_mut(|d| d.insert_temp(regen_confirm_id, true));
                        }
                    }

                    copy_button(ui, t, "connect_code", "Copy Code", &code, false);

                    let toggle_lbl = if show_code { "Hide" } else { "Show" };
                    let show_btn = egui::Button::new(RichText::new(toggle_lbl).size(11.5).color(t.text_muted))
                        .fill(t.pill_bg)
                        .stroke(Stroke::new(1.0, t.border))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(48.0, 26.0));
                    if ui.add(show_btn).clicked() {
                        ui.ctx().data_mut(|d| d.insert_temp(show_code_id, !show_code));
                    }
                });
            });
            ui.add_space(4.0);
            sub_box_frame(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let shown_code = if show_code { &code } else { &masked_code };
                ui.add(
                    egui::Label::new(RichText::new(shown_code).monospace().size(11.5).color(t.text))
                        .wrap(),
                );
            });

            // Optional direct tunnel fallback when tunnel is running.
            if let Some(pub_url) = &ts.public_url {
                ui.add_space(8.0);
                let relay_down = ts.relay_error.is_some();
                egui::CollapsingHeader::new(
                    RichText::new(if relay_down {
                        "Direct Tunnel URL (Active Fallback)"
                    } else {
                        "Direct Tunnel URL (Fallback)"
                    })
                    .small()
                    .color(if relay_down { t.warning } else { t.text_muted }),
                )
                .id_salt(if relay_down {
                    "mcp_direct_tunnel_fallback_active"
                } else {
                    "mcp_direct_tunnel_fallback"
                })
                .default_open(relay_down)
                .show(ui, |ui| {
                    let tok = self.mcp.settings.token.as_str();
                    let combined = format!("URL: {pub_url}\nToken: {tok}");
                    let claude_url = connector_url(pub_url, tok);
                    ui.horizontal_wrapped(|ui| {
                        copy_button(ui, t, "direct_url", "Copy Direct URL", pub_url, false);
                        copy_button(ui, t, "direct_tok", "Copy Token", tok, false);
                        copy_button(ui, t, "direct_both", "Copy URL + Token", &combined, false);
                        copy_button(ui, t, "direct_claude_connector", "Copy Claude connector URL", &claude_url, false);
                    });
                    ui.add_space(4.0);
                    let mut preview = combined;
                    ui.add(
                        egui::TextEdit::multiline(&mut preview)
                            .font(egui::TextStyle::Monospace)
                            .desired_rows(2)
                            .desired_width(f32::INFINITY),
                    );
                });
            }
        });
    }

    fn mcp_compact_permanent_summary(&mut self, ui: &mut egui::Ui, t: &ThemePalette) {
        let ts = self.mcp.tunnel_state();
        let perm_url = self.mcp.settings.permanent_mcp_url();
        let masked_url = mask_permanent_url(&self.mcp.settings.relay_url, &self.mcp.settings.connect_code);
        let code = self.mcp.settings.connect_code.clone();

        card_frame(t).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Permanent Cloud Link").size(13.0).strong().color(t.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let open_btn = egui::Button::new(RichText::new("Setup Guide ->").size(11.5).color(t.accent))
                        .fill(alpha_tint(t.accent, 24))
                        .stroke(Stroke::new(1.0, alpha_tint(t.accent, 80)))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(0.0, 24.0));
                    if ui.add(open_btn).clicked() {
                        self.mcp.tab = Tab::Connect;
                    }
                    if self.mcp.port().is_some() {
                        let lbl = if ts.running { "Stop Tunnel" } else { "Start Tunnel" };
                        let btn = egui::Button::new(RichText::new(lbl).size(11.5).color(t.text))
                            .fill(t.pill_bg)
                            .stroke(Stroke::new(1.0, t.border))
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(0.0, 24.0));
                        if ui.add(btn).clicked() {
                            self.mcp.toggle_public_tunnel();
                        }
                    }
                });
            });
            ui.add_space(5.0);
            sub_box_frame(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(
                    egui::Label::new(RichText::new(&masked_url).monospace().size(11.0).color(t.text_muted))
                        .wrap(),
                );
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                copy_button(ui, t, "summary_perm_url", "Copy Permanent URL", &perm_url, true);
                copy_button(ui, t, "summary_code", "Copy Connect Code", &code, false);
            });
        });
    }

    fn mcp_connect_ui(&mut self, ui: &mut egui::Ui, t: &ThemePalette) {
        self.mcp_permanent_link_hero_card(ui, t);
        ui.add_space(10.0);

        // Client Quick-Setup Selector card.
        let guide_id = egui::Id::new("mcp_client_guide");
        let mut guide = ui
            .ctx()
            .data(|d| d.get_temp::<ClientGuide>(guide_id))
            .unwrap_or_default();

        card_frame(t).show(ui, |ui| {
            ui.label(RichText::new("Client Quick-Setup").size(13.5).strong().color(t.text));
            ui.add_space(6.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                for (g, label) in [
                    (ClientGuide::Claude, "Claude (Mobile / Web)"),
                    (ClientGuide::ChatGpt, "ChatGPT"),
                    (ClientGuide::CliJson, "CLI / Cursor / JSON"),
                ] {
                    let active = guide == g;
                    let fill = if active { alpha_tint(t.accent, 34) } else { t.pill_bg };
                    let fg = if active { t.accent } else { t.text_muted };
                    let stroke = Stroke::new(1.0, if active { t.accent } else { t.border });
                    let btn = egui::Button::new(RichText::new(label).size(12.0).strong().color(fg))
                        .fill(fill)
                        .stroke(stroke)
                        .corner_radius(CornerRadius::same(14))
                        .min_size(Vec2::new(0.0, 28.0));
                    if ui.add(btn).clicked() {
                        guide = g;
                        ui.ctx().data_mut(|d| d.insert_temp(guide_id, guide));
                    }
                }
            });

            ui.add_space(10.0);
            let perm_url = self.mcp.settings.permanent_mcp_url();
            let masked_url = mask_permanent_url(&self.mcp.settings.relay_url, &self.mcp.settings.connect_code);
            let code = self.mcp.settings.connect_code.clone();

            match guide {
                ClientGuide::Claude => {
                    ui.label(
                        RichText::new("In Claude (iOS, Android, or claude.ai), open Settings -> Connectors -> Add custom connector and enter:")
                            .small()
                            .color(t.text_muted),
                    );
                    ui.add_space(8.0);

                    // Step 1: Name
                    sub_box_frame(t).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            status_pill(ui, "1", alpha_tint(t.accent, 36), t.accent);
                            ui.vertical(|ui| {
                                ui.label(RichText::new("Name").small().color(t.text_dim));
                                ui.label(RichText::new("Rustudio").monospace().strong().color(t.text));
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                copy_button(ui, t, "claude_name", "Copy", "Rustudio", false);
                            });
                        });
                    });

                    ui.add_space(6.0);

                    // Step 2: MCP server URL
                    sub_box_frame(t).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            status_pill(ui, "2", alpha_tint(t.accent, 36), t.accent);
                            ui.label(RichText::new("MCP server URL").small().color(t.text_dim));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                copy_button(ui, t, "claude_url", "Copy Permanent URL", &perm_url, true);
                            });
                        });
                        ui.add_space(4.0);
                        ui.add(
                            egui::Label::new(RichText::new(&masked_url).monospace().size(11.0).color(t.text))
                                .wrap(),
                        );
                    });
                }
                ClientGuide::ChatGpt => {
                    ui.label(
                        RichText::new("Connect Rustudio to ChatGPT using a native MCP Connector (or the Rustudio Custom GPT):")
                            .small()
                            .color(t.text_muted),
                    );
                    ui.add_space(8.0);

                    sub_box_frame(t).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            status_pill(ui, "1", alpha_tint(t.accent, 36), t.accent);
                            ui.vertical(|ui| {
                                ui.label(RichText::new("Enable Developer Mode").size(12.0).strong().color(t.text));
                                ui.label(
                                    RichText::new("In ChatGPT, open Settings -> Apps & Connectors -> Advanced settings and turn on Developer Mode.")
                                        .small()
                                        .color(t.text_dim),
                                );
                            });
                        });
                    });

                    ui.add_space(6.0);

                    sub_box_frame(t).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            status_pill(ui, "2", alpha_tint(t.accent, 36), t.accent);
                            ui.label(RichText::new("Create Connector & Paste Permanent URL").size(12.0).strong().color(t.text));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                copy_button(ui, t, "chatgpt_url", "Copy Permanent URL", &perm_url, true);
                            });
                        });
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Open Settings -> Connectors -> Create, paste the Permanent URL, and select Authentication: No authentication.")
                                .small()
                                .color(t.text_dim),
                        );
                        ui.add_space(3.0);
                        ui.add(
                            egui::Label::new(RichText::new(&masked_url).monospace().size(11.0).color(t.text))
                                .wrap(),
                        );
                    });

                    ui.add_space(6.0);

                    sub_box_frame(t).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            status_pill(ui, "3", alpha_tint(t.accent, 36), t.accent);
                            ui.vertical(|ui| {
                                ui.label(RichText::new("Keep the Tunnel Running").size(12.0).strong().color(t.text));
                                ui.label(
                                    RichText::new("Start the tunnel above before sending commands. On Android, Rustudio runs a background Foreground Service so MCP stays alive while switching apps.")
                                        .small()
                                        .color(t.text_dim),
                                );
                            });
                        });
                    });

                    ui.add_space(6.0);

                    sub_box_frame(t).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(RichText::new("Rustudio Custom GPT (Optional)").size(12.0).strong().color(t.text));
                                ui.label(
                                    RichText::new("Paste your 100-character Connect Code directly into the chat.")
                                        .small()
                                        .color(t.text_dim),
                                );
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                copy_button(ui, t, "chatgpt_code", "Copy Connect Code", &code, false);
                            });
                        });
                    });
                }
                ClientGuide::CliJson => {
                    self.mcp_cli_json_snippets_ui(ui, t);
                }
            }
        });
    }

    fn mcp_cli_json_snippets_ui(&mut self, ui: &mut egui::Ui, t: &ThemePalette) {
        let port = self.mcp.port().unwrap_or(self.mcp.settings.port);
        let local_url = format!("http://127.0.0.1:{port}/mcp");
        let ts = self.mcp.tunnel_state();
        let active_url = if ts.relay_registered {
            self.mcp.settings.permanent_mcp_url()
        } else {
            ts.public_url.clone().unwrap_or_else(|| local_url.clone())
        };
        let token = if ts.relay_registered {
            None
        } else {
            self.mcp.settings.require_token.then_some(self.mcp.settings.token.as_str())
        };
        let sn = snippets(&active_url, token);

        let snippet_section = |ui: &mut egui::Ui, id: &'static str, title: &str, hint: &str, text: &str| {
            egui::CollapsingHeader::new(RichText::new(title).size(12.5).strong().color(t.text))
                .id_salt(("mcp_snip", id))
                .show(ui, |ui| {
                    if !hint.is_empty() {
                        ui.label(RichText::new(hint).small().color(t.text_dim));
                        ui.add_space(4.0);
                    }
                    ui.horizontal(|ui| {
                        copy_button(ui, t, id, "Copy Snippet", text, false);
                    });
                    ui.add_space(4.0);
                    let mut buf = text.to_string();
                    let rows = buf.lines().count().clamp(1, 8);
                    ui.add(
                        egui::TextEdit::multiline(&mut buf)
                            .font(egui::TextStyle::Monospace)
                            .desired_rows(rows)
                            .desired_width(f32::INFINITY),
                    );
                });
        };

        snippet_section(
            ui,
            "snip_claude_http",
            "claude mcp add (HTTP)",
            "Connects Claude Code CLI directly over Streamable HTTP.",
            &sn.claude_http,
        );
        ui.add_space(4.0);
        snippet_section(
            ui,
            "snip_json_http",
            "mcpServers JSON (HTTP)",
            "For Cursor, Windsurf, or any MCP client supporting Streamable HTTP.",
            &sn.json_http,
        );

        #[cfg(target_os = "android")]
        {
            ui.add_space(4.0);
            let adb_cmd = format!("adb forward tcp:{port} tcp:{port}");
            snippet_section(
                ui,
                "snip_adb",
                "USB / ADB Port Forward",
                "Optional USB bridge: run on PC, then connect to http://127.0.0.1.",
                &adb_cmd,
            );
        }

        #[cfg(not(target_os = "android"))]
        {
            ui.add_space(4.0);
            egui::CollapsingHeader::new(
                RichText::new("claude mcp add (Local stdio bridge)")
                    .size(12.5)
                    .strong()
                    .color(t.text),
            )
            .id_salt("mcp_snip_claude_stdio")
            .show(ui, |ui| {
                ui.label(
                    RichText::new("Finds any open Rustudio window automatically (recommended on desktop).")
                        .small()
                        .color(t.text_dim),
                );
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    copy_button(ui, t, "snip_claude_stdio", "Copy Command", &sn.claude_stdio, false);
                    let add_btn = egui::Button::new(RichText::new("Run claude mcp add").size(12.0).color(t.text))
                        .fill(t.pill_bg)
                        .stroke(Stroke::new(1.0, t.border))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(0.0, 26.0));
                    if ui.add(add_btn).on_hover_text(&sn.claude_stdio).clicked() {
                        let r = std::process::Command::new("claude")
                            .args(["mcp", "add", "--scope", "user", "rustudio", "--", &exe(), "mcp"])
                            .output();
                        let msg = match r {
                            Ok(o) if o.status.success() => {
                                format!("Added: {}", String::from_utf8_lossy(&o.stdout).trim())
                            }
                            Ok(o) => format!(
                                "claude said: {}{}",
                                String::from_utf8_lossy(&o.stdout).trim(),
                                String::from_utf8_lossy(&o.stderr).trim()
                            ),
                            Err(e) => format!("Couldn't run claude ({e}); copy the command instead"),
                        };
                        ui.ctx()
                            .data_mut(|d| d.insert_temp(egui::Id::new("mcp_add_result"), msg));
                    }
                });
                if let Some(m) = ui
                    .ctx()
                    .data(|d| d.get_temp::<String>(egui::Id::new("mcp_add_result")))
                {
                    ui.add_space(4.0);
                    ui.label(RichText::new(m).small().color(t.text_muted));
                }
                ui.add_space(4.0);
                let mut buf = sn.claude_stdio.clone();
                ui.add(
                    egui::TextEdit::multiline(&mut buf)
                        .font(egui::TextStyle::Monospace)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY),
                );
            });

            ui.add_space(4.0);
            snippet_section(
                ui,
                "snip_json_stdio",
                "mcpServers JSON (Desktop stdio)",
                "For Claude Desktop, Cursor, or other local MCP hosts.",
                &sn.json_stdio,
            );
        }
    }

    fn mcp_settings_ui(&mut self, ui: &mut egui::Ui, t: &ThemePalette) {
        let mut changed = false;
        let mut relay_changed = false;

        // Compact Permanent Link summary on the main view.
        self.mcp_compact_permanent_summary(ui, t);
        ui.add_space(10.0);

        // 1. Relay & Server Card.
        card_frame(t).show(ui, |ui| {
            ui.label(RichText::new("Relay & Server").size(13.5).strong().color(t.text));
            ui.add_space(6.0);

            // Relay URL
            ui.label(RichText::new("Relay URL").small().strong().color(t.text_muted));
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                let mut relay_edit = self.mcp.settings.relay_url.clone();
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut relay_edit)
                        .hint_text(DEFAULT_RELAY_URL)
                        .desired_width((ui.available_width() - 68.0).max(140.0)),
                );
                if resp.changed() {
                    self.mcp.settings.relay_url = relay_edit;
                    changed = true;
                }
                if resp.lost_focus() {
                    let normalized = normalize_relay_url(&self.mcp.settings.relay_url);
                    if normalized != self.mcp.settings.relay_url {
                        self.mcp.settings.relay_url = normalized;
                        changed = true;
                    }
                    relay_changed = true;
                }
                let is_default = normalize_relay_url(&self.mcp.settings.relay_url) == DEFAULT_RELAY_URL;
                if !is_default {
                    let reset_btn = egui::Button::new(RichText::new("Reset").size(11.5).color(t.text_muted))
                        .fill(t.pill_bg)
                        .stroke(Stroke::new(1.0, t.border))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(56.0, 24.0));
                    if ui.add(reset_btn).clicked() {
                        self.mcp.settings.relay_url = DEFAULT_RELAY_URL.to_string();
                        changed = true;
                        relay_changed = true;
                    }
                }
            });

            ui.add_space(8.0);

            // Port
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Local Port").small().strong().color(t.text_muted));
                let mut port = self.mcp.settings.port;
                if ui.add(egui::DragValue::new(&mut port).range(1024..=65535)).changed() {
                    self.mcp.settings.port = port;
                    changed = true;
                    self.mcp.retry();
                }
                if port != DEFAULT_PORT && ui.small_button("Default").clicked() {
                    self.mcp.settings.port = DEFAULT_PORT;
                    changed = true;
                    self.mcp.retry();
                }
                if let Some(p) = self.mcp.port() {
                    if self.mcp.env_port.is_some() {
                        ui.label(
                            RichText::new(format!("using {p} (RUSTUDIO_MCP)"))
                                .small()
                                .color(t.text_dim),
                        );
                    } else if p != self.mcp.settings.port {
                        ui.label(
                            RichText::new(format!("using {p} (port busy)"))
                                .small()
                                .color(t.text_dim),
                        );
                    }
                }
            });

            ui.add_space(8.0);

            // Bearer Token
            ui.horizontal(|ui| {
                ui.label(RichText::new("Bearer Token").small().strong().color(t.text_muted));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if toggle_switch(ui, &mut self.mcp.settings.require_token, t.accent, t).changed() {
                        changed = true;
                    }
                    ui.label(RichText::new("Required").small().color(t.text_dim));
                });
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let show_tok_id = egui::Id::new("mcp_show_token");
                let shown = ui.ctx().data(|d| d.get_temp::<bool>(show_tok_id)).unwrap_or(false);
                let tok = self.mcp.settings.token.clone();
                let preview = if shown { tok.clone() } else { mask_secret(&tok, 4) };
                ui.monospace(preview);
                let show_btn = egui::Button::new(RichText::new(if shown { "Hide" } else { "Show" }).size(11.5).color(t.text_muted))
                    .fill(t.pill_bg)
                    .stroke(Stroke::new(1.0, t.border))
                    .corner_radius(CornerRadius::same(6))
                    .min_size(Vec2::new(46.0, 24.0));
                if ui.add(show_btn).clicked() {
                    ui.ctx().data_mut(|d| d.insert_temp(show_tok_id, !shown));
                }
                copy_button(ui, t, "bearer_token", "Copy", &tok, false);
                let new_btn = egui::Button::new(RichText::new("New Token").size(11.5).color(t.text_muted))
                    .fill(t.pill_bg)
                    .stroke(Stroke::new(1.0, t.border))
                    .corner_radius(CornerRadius::same(6))
                    .min_size(Vec2::new(0.0, 24.0));
                if ui
                    .add(new_btn)
                    .on_hover_text("Rotates the local Bearer token and re-syncs the active relay")
                    .clicked()
                {
                    self.mcp.settings.token = super::settings::new_token();
                    changed = true;
                    relay_changed = true;
                }
            });
            if !self.mcp.settings.require_token {
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Without a token, any program on this device can control Rustudio.")
                        .small()
                        .color(t.warning),
                );
            }
        });

        ui.add_space(10.0);

        // 2. Tool Permissions Card.
        card_frame(t).show(ui, |ui| {
            ui.label(RichText::new("Tool Permissions").size(13.5).strong().color(t.text));
            ui.add_space(6.0);
            for (idx, g) in Group::ALL.iter().copied().enumerate() {
                if idx > 0 {
                    ui.add_space(4.0);
                    ui.separator();
                    ui.add_space(4.0);
                }
                let is_live = g == Group::Live;
                let active_col = if is_live { t.warning } else { t.accent };
                let title_col = if is_live { t.warning } else { t.text };
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new(g.label()).size(12.5).strong().color(title_col));
                        ui.add(
                            egui::Label::new(RichText::new(g.hint()).small().color(t.text_dim))
                                .wrap(),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let on = self.mcp.settings.groups.get_mut(g);
                        if toggle_switch(ui, on, active_col, t).changed() {
                            changed = true;
                        }
                    });
                });
            }
        });

        ui.add_space(10.0);

        // 3. Approval Mode Card.
        card_frame(t).show(ui, |ui| {
            ui.label(RichText::new("Approval Mode").size(13.5).strong().color(t.text));
            ui.label(
                RichText::new("Choose which tool calls pause for your confirmation in the editor.")
                    .small()
                    .color(t.text_dim),
            );
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                for c in [Confirm::Never, Confirm::Live, Confirm::Writes] {
                    let active = self.mcp.settings.confirm == c;
                    let fill = if active { alpha_tint(t.accent, 34) } else { t.pill_bg };
                    let fg = if active { t.accent } else { t.text_muted };
                    let stroke = Stroke::new(1.0, if active { t.accent } else { t.border });
                    let btn = egui::Button::new(RichText::new(c.label()).size(12.0).strong().color(fg))
                        .fill(fill)
                        .stroke(stroke)
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(0.0, 28.0));
                    if ui.add(btn).clicked() {
                        self.mcp.settings.confirm = c;
                        changed = true;
                    }
                }
            });
            if self.mcp.allow_all {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("All calls are currently allowed until Rustudio closes.")
                            .small()
                            .color(t.warning),
                    );
                    if ui.small_button("Ask again").clicked() {
                        self.mcp.allow_all = false;
                    }
                });
            }
        });

        if changed {
            self.mcp.save_settings();
        }
        if relay_changed {
            self.mcp.sync_tunnel_relay();
        }
    }

    fn mcp_activity_ui(&mut self, ui: &mut egui::Ui, t: &ThemePalette) {
        if self.mcp.activity.is_empty() {
            card_frame(t).show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(12.0);
                    ui.label(RichText::new("No MCP activity yet").size(13.5).strong().color(t.text_muted));
                    ui.label(
                        RichText::new("Tool calls from Claude, ChatGPT, or CLI clients will appear here in real time.")
                            .small()
                            .color(t.text_dim),
                    );
                    ui.add_space(12.0);
                });
            });
            return;
        }

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("{} recent call(s)", self.mcp.activity.len()))
                    .small()
                    .color(t.text_dim),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let clear_btn = egui::Button::new(RichText::new("Clear Completed").size(11.5).color(t.text_muted))
                    .fill(t.pill_bg)
                    .stroke(Stroke::new(1.0, t.border))
                    .corner_radius(CornerRadius::same(6))
                    .min_size(Vec2::new(0.0, 24.0));
                if ui.add(clear_btn).clicked() {
                    self.mcp.activity.retain(|a| a.ok.is_none());
                }
            });
        });
        ui.add_space(6.0);

        let mut answer = None;
        for a in self.mcp.activity.iter() {
            let waiting = a.ok.is_none() && self.mcp.confirm.iter().any(|(_, id, _)| *id == a.id);
            let (badge, badge_col) = match a.ok {
                Some(true) => ("OK", GREEN),
                Some(false) => ("ERR", t.danger),
                None if waiting => ("WAIT", t.warning),
                None => ("RUN", t.info),
            };
            let ms = a
                .ms
                .map(|m| format!("{m} ms"))
                .unwrap_or_else(|| format!("{:.0} s", a.started.elapsed().as_secs_f32()));

            card_frame(t).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    status_pill(ui, badge, alpha_tint(badge_col, 32), badge_col);
                    ui.label(RichText::new(&a.tool).monospace().strong().size(12.0).color(t.text));
                    status_pill(ui, &a.client, t.input_bg, t.text_muted);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(&a.at).monospace().small().color(t.text_dim));
                        ui.label(RichText::new(&ms).monospace().small().color(t.text_muted));
                    });
                });

                egui::CollapsingHeader::new(RichText::new("Details").small().color(t.text_dim))
                    .id_salt(("mcp_act", a.id))
                    .default_open(waiting)
                    .show(ui, |ui| {
                        ui.label(RichText::new("Arguments").small().strong().color(t.text_muted));
                        sub_box_frame(t).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(
                                egui::Label::new(RichText::new(&a.args).monospace().small().color(t.text))
                                    .wrap(),
                            );
                        });
                        if a.ok.is_some() {
                            ui.add_space(4.0);
                            ui.label(RichText::new("Result").small().strong().color(t.text_muted));
                            let mut r = a.result.clone();
                            if r.len() > 1500 {
                                r.truncate(r.floor_char_boundary(1500));
                                r.push('…');
                            }
                            sub_box_frame(t).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.add(
                                    egui::Label::new(RichText::new(r).monospace().small().color(t.text))
                                        .wrap(),
                                );
                            });
                        } else if waiting {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                let allow_btn = egui::Button::new(RichText::new("Allow").size(12.0).strong().color(t.text_on_accent))
                                    .fill(t.accent)
                                    .corner_radius(CornerRadius::same(6))
                                    .min_size(Vec2::new(68.0, 26.0));
                                if ui.add(allow_btn).clicked() {
                                    answer = Some((a.id, true));
                                }
                                let deny_btn = egui::Button::new(RichText::new("Deny").size(12.0).color(t.danger))
                                    .fill(alpha_tint(t.danger, 28))
                                    .stroke(Stroke::new(1.0, t.danger))
                                    .corner_radius(CornerRadius::same(6))
                                    .min_size(Vec2::new(68.0, 26.0));
                                if ui.add(deny_btn).clicked() {
                                    answer = Some((a.id, false));
                                }
                            });
                        }
                    });
            });
            ui.add_space(6.0);
        }
        if let Some((id, allow)) = answer {
            self.mcp_answer(id, allow);
        }
    }

    /// The oldest call waiting for an OK, over the editor.
    fn mcp_confirm_ui(&mut self, ctx: &egui::Context) {
        let Some((job, act, at)) = self.mcp.confirm.front() else { return };
        let t = crate::studio_ui::theme::current();
        let (tool, client, act) = (job.tool.clone(), job.client.clone(), *act);
        let mut args = serde_json::to_string_pretty(&job.args).unwrap_or_default();
        if args.len() > 4000 {
            args.truncate(args.floor_char_boundary(4000));
            args.push('…');
        }
        let left = 120.0 - at.elapsed().as_secs_f32();
        let live = self.live_team_create_ids().is_some();
        let mut answer = None;
        egui::Window::new("Allow this MCP call?")
            .id(egui::Id::new("mcp_confirm"))
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(true)
            .default_width(460.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    status_pill(ui, &client, t.pill_bg, t.text);
                    ui.label("wants to run");
                    ui.label(RichText::new(&tool).monospace().strong().color(t.accent));
                });
                if live {
                    ui.add_space(4.0);
                    ui.colored_label(
                        t.warning,
                        "This place is a live Team Create session: the change reaches every collaborator.",
                    );
                }
                ui.add_space(6.0);
                sub_box_frame(&t).show(ui, |ui| {
                    egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                        ui.label(RichText::new(&args).monospace().small());
                    });
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!(
                        "Declined automatically in {:.0} s · {} more waiting",
                        left.max(0.0),
                        self.mcp.confirm.len() - 1
                    ))
                    .small()
                    .color(t.text_dim),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let allow_btn = egui::Button::new(RichText::new("Allow").strong().color(t.text_on_accent))
                        .fill(t.accent)
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(72.0, 28.0));
                    if ui.add(allow_btn).clicked() {
                        answer = Some(1);
                    }
                    let deny_btn = egui::Button::new(RichText::new("Deny").color(t.danger))
                        .fill(alpha_tint(t.danger, 28))
                        .stroke(Stroke::new(1.0, t.danger))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(72.0, 28.0));
                    if ui.add(deny_btn).clicked() {
                        answer = Some(0);
                    }
                    let all_btn = egui::Button::new(RichText::new("Allow all this session").color(t.text_muted))
                        .fill(t.pill_bg)
                        .stroke(Stroke::new(1.0, t.border))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(0.0, 28.0));
                    if ui.add(all_btn).clicked() {
                        answer = Some(2);
                    }
                });
            });
        match answer {
            Some(2) => {
                self.mcp.allow_all = true;
                let ids: Vec<u64> = self.mcp.confirm.iter().map(|(_, id, _)| *id).collect();
                for id in ids {
                    self.mcp_answer(id, true);
                }
            }
            Some(a) => self.mcp_answer(act, a == 1),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn connector_url_ends_with_the_token() {
        assert_eq!(super::connector_url("https://x.loca.lt/mcp", "abc"), "https://x.loca.lt/mcp/abc");
    }

    #[test]
    fn snippets_carry_the_url_and_token() {
        let s = super::snippets("http://127.0.0.1:44755/mcp", Some("abc"));
        assert!(
            s.claude_http
                .contains("--transport http rustudio http://127.0.0.1:44755/mcp --header \"Authorization: Bearer abc\""),
            "{}",
            s.claude_http
        );
        assert!(s.claude_stdio.ends_with(" mcp") && s.claude_stdio.contains("-- "));
        let j: serde_json::Value = serde_json::from_str(&s.json_http).unwrap();
        assert_eq!(j["mcpServers"]["rustudio"]["headers"]["Authorization"], "Bearer abc");
        let n = super::snippets("http://x/mcp", None);
        assert!(!n.claude_http.contains("--header"));
        assert_eq!(super::shell_quote("/a b/c"), "'/a b/c'");
    }
}
