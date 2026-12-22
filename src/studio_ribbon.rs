//! Studio's top row (run type, Play / Pause / Stop, the ribbon tabs, the
//! account) and the ribbon tabs' buttons, as in an offline Studio
//! (checks/ui/studio/ribbon-*.png).

use egui::{Color32, Rect, Sense, Vec2};

use crate::app::{Editor, Tool};
use crate::studio_ui::{run_type_key, tab_rect_key, RibbonTab, RunType};
use crate::studio_ui::theme;

/// The dragger settings drop-down's popup id (the `dragger_menu` action opens it).
pub(crate) const DRAGGER_MENU_ID: &str = "dragger_menu";
/// Model > Constraint drop-down's popup id (the `constraint_menu` action opens it).
pub(crate) const CONSTRAINT_MENU_ID: &str = "constraint_menu";

fn divider(ui: &mut egui::Ui) {
    let pal = theme::current();
    ui.add_space(4.0);
    let (r, _) = ui.allocate_exact_size(Vec2::new(1.0, 46.0), Sense::hover());
    ui.painter().rect_filled(r, 0.0, pal.divider);
    ui.add_space(4.0);
}

/// Studio's ribbon button: a 24-px icon over an 11-px label.
pub fn ribbon_button(ui: &mut egui::Ui, icon: &str, label: &str, active: bool, enabled: bool) -> egui::Response {
    let pal = theme::current();
    let font = egui::FontId::proportional(11.5);
    let col = if !enabled { pal.text_dim } else { pal.text };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, col);
    let gsz = galley.size();
    let w = (gsz.x + 10.0).max(48.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 50.0), sense);
    let p = ui.painter();
    let icon_r = Rect::from_center_size(r.center() - Vec2::new(0.0, 8.0), Vec2::splat(24.0));
    let pill_r = r.shrink(1.0);
    if active {
        p.rect_filled(pill_r, 6.0, pal.tab_active);
        p.rect_stroke(pill_r, 6.0, egui::Stroke::new(1.0, pal.border_strong), egui::StrokeKind::Inside);
    } else if enabled && resp.hovered() {
        p.rect_filled(pill_r, 6.0, pal.hover);
    }
    let icon_color = ribbon_icon_color(icon, &pal);
    let icon_color = if enabled { icon_color } else { icon_color.gamma_multiply(0.55) };
    rustudio_engine::ti::paint(p, icon_r, icon, icon_color);
    p.galley(egui::pos2(r.center().x - gsz.x * 0.5, r.max.y - 7.0 - gsz.y * 0.5), galley, col);
    resp
}

/// Palette audited against ../checks/ui/studio/ribbon-{Home,Model,Avatar,UI,Script,Plugins}.png.
/// Neutral tools follow the active theme's foreground text; disabled icons retain their hue at reduced brightness.
fn ribbon_icon_color(icon: &str, pal: &theme::ThemePalette) -> Color32 {
    let rgb = match icon {
        "cube" | "circle-dot" | "link" | "link-plus" | "sparkles" | "layers-union" | "layers-subtract" | "layers-intersect" | "layers-off" => {
            if pal.is_light { [124, 58, 237] } else { [183, 135, 242] }
        }
        "mountain" | "arrows-maximize" => {
            if pal.is_light { [13, 148, 136] } else { [89, 210, 190] }
        }
        "user-plus" | "user-cog" | "accessible" | "hanger" | "shirt" | "checklist" |
        "movie" | "chart-line" => {
            if pal.is_light { [217, 119, 6] } else { [255, 160, 35] }
        }
        "app-window" | "square" | "typography" | "click" | "forms" | "border-corner-rounded" |
        "layout-list" | "aspect-ratio" | "layout-grid" => {
            if pal.is_light { [219, 39, 119] } else { [229, 126, 174] }
        }
        "file-code" | "indent-increase" | "search" | "list-numbers" | "terminal-2" |
        "terminal" | "point" | "stack-2" | "chart-bar" | "activity" => {
            if pal.is_light { [101, 163, 13] } else { [190, 218, 86] }
        }
        _ => return pal.text,
    };
    Color32::from_rgb(rgb[0], rgb[1], rgb[2])
}

/// A top-row icon button (Play, Pause, Stop, Notifications…).
fn top_icon(ui: &mut egui::Ui, icon: &str, color: Color32, enabled: bool) -> egui::Response {
    let pal = theme::current();
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (r, resp) = ui.allocate_exact_size(Vec2::new(28.0, 24.0), sense);
    if enabled && resp.hovered() {
        ui.painter().rect_filled(r, 6.0, pal.hover);
    }
    let col = if enabled { color } else { color.gamma_multiply(0.35) };
    rustudio_engine::ti::paint(ui.painter(), r.shrink2(Vec2::new(6.0, 4.0)), icon, col);
    resp
}

fn tool_key(t: Tool) -> &'static str {
    match t {
        Tool::None => "tool.none",
        Tool::Transform => "tool.transform",
        Tool::Select => "tool.select",
        Tool::Move => "tool.move",
        Tool::Scale => "tool.scale",
        Tool::Rotate => "tool.rotate",
    }
}

/// Strictly partitions the Studio top bar into non-overlapping `[left | center | right]`
/// horizontal zones separated by `gap` so `Plugins` can never overlap `File Sync`.
pub(crate) fn top_bar_right_and_left_bounds(full: Rect, raw_right_w: f32, gap: f32) -> (Rect, Rect) {
    let narrow = full.width() < 560.0;
    let right_cap = if narrow {
        (full.width() * 0.38).max(96.0)
    } else {
        (full.width() * 0.50).max(120.0)
    };
    let right_w = raw_right_w.min(right_cap).min(full.width());
    let right_min_x = (full.max.x - right_w).max(full.min.x);
    let right_rect = Rect::from_min_max(egui::pos2(right_min_x, full.min.y), full.max);
    let min_center_reserve = if narrow { 36.0 + gap } else { 0.0 };
    let left_limit_x = (right_rect.min.x - gap - min_center_reserve).max(full.min.x);
    let left_max_rect = Rect::from_min_max(full.min, egui::pos2(left_limit_x, full.max.y));
    (left_max_rect, right_rect)
}

/// Computes the center tab-strip zone strictly between `left_end` and `right_rect`
/// with at least `gap` padding on both sides whenever non-empty.
pub(crate) fn top_bar_center_rect(full: Rect, left_end: f32, right_rect: Rect, gap: f32) -> Rect {
    let left_limit_x = (right_rect.min.x - gap).max(full.min.x);
    let clamped_left_end = left_end.clamp(full.min.x, left_limit_x);
    let center_min_x = (clamped_left_end + gap).min(right_rect.min.x);
    let center_max_x = (right_rect.min.x - gap).max(center_min_x);
    Rect::from_min_max(
        egui::pos2(center_min_x, full.min.y),
        egui::pos2(center_max_x, full.max.y),
    )
}

/// Cached static text widths for `studio_top_row` so steady-state frames avoid
/// running 9x `layout_no_wrap` calls every frame.
#[derive(Clone, Copy)]
struct TopBarWidthCache {
    ppp_bits: u32,
    tab_widths: [f32; 6],
}

/// Width of the tab-aware collapsed quick-action bar (`n` x 28x24 `top_icon` buttons + 4px spacing).
fn collapsed_zone2_width(tab: RibbonTab) -> f32 {
    let count: usize = match tab {
        RibbonTab::Home => 10,
        RibbonTab::Model => 10,
        RibbonTab::Avatar => 10,
        RibbonTab::Ui => 8,
        RibbonTab::Script => 7,
        RibbonTab::Plugins => 5,
    };
    count as f32 * 28.0 + (count.saturating_sub(1)) as f32 * 4.0
}

fn top_bar_cached_widths(ui: &mut egui::Ui, pal: &theme::ThemePalette) -> TopBarWidthCache {
    let ppp_bits = ui.ctx().pixels_per_point().to_bits();
    let cache_id = egui::Id::new("studio_top_bar_text_widths");
    if let Some(cached) = ui.ctx().data(|d| d.get_temp::<TopBarWidthCache>(cache_id)) {
        if cached.ppp_bits == ppp_bits {
            return cached;
        }
    }
    let tab_font = egui::FontId::proportional(13.0);
    let computed = ui.fonts_mut(|f| {
        let tab_widths = std::array::from_fn(|i| {
            let t = RibbonTab::ALL[i];
            let tw = f.layout_no_wrap(t.label().into(), tab_font.clone(), pal.text).size().x;
            (tw + 18.0).clamp(44.0, 76.0)
        });
        TopBarWidthCache {
            ppp_bits,
            tab_widths,
        }
    });
    ui.ctx().data_mut(|d| d.insert_temp(cache_id, computed));
    computed
}

impl Editor {
    /// Under the menus: run type, Play / Pause / Stop, the ribbon tabs in
    /// the middle, the account at the right (Studio's layout).
    ///
    /// Strictly partitioned into 3 non-overlapping horizontal zones:
    /// `[left_rect | center_rect | right_rect]`, each clipped to its own rect so
    /// tabs (including `Plugins`) can never overlap `File Sync` or left controls.
    pub fn studio_top_row(&mut self, ui: &mut egui::Ui) {
        let pal = theme::current();
        let mode = self.game.play.as_ref().map(|p| p.mode).or_else(|| self.game.starting_play_mode());
        let (row_rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width().max(1.0), 30.0), Sense::hover());
        let full = row_rect;
        let compact_right = full.width() < 980.0;

        // ── Measure Zone 3 (Right Cluster) using cached static widths ─────────
        let top_ctx = ui.ctx().clone();
        let width_cache = top_bar_cached_widths(ui, &pal);
        let right_spacing = if compact_right { 4.0 } else { 5.0 };
        let icon_count: f32 = if compact_right { 4.0 } else { 5.0 };
        let raw_right_w = 28.0 * icon_count + 24.0 + right_spacing * icon_count + 12.0;
        let (left_max_rect, right_rect) = top_bar_right_and_left_bounds(full, raw_right_w, 8.0);
        let left_limit_x = left_max_rect.max.x;

        // Cached per-tab widths for Zone 2 (or fixed ~252px quick-action bar when collapsed).
        let tab_font = egui::FontId::proportional(13.0);
        let tab_widths = width_cache.tab_widths;
        let tabs_total: f32 = if self.ui.ribbon_collapsed {
            collapsed_zone2_width(self.ui.tab)
        } else {
            // 6 tabs + "+" (24) + collapse toggle (24) + 7 inter-item gaps (4px).
            tab_widths.iter().sum::<f32>() + 24.0 + 24.0 + 4.0 * 7.0
        };

        // ── Zone 1: Left Cluster (Run type, Play/Pause/Stop, Device, Plugin Mode) ──
        let mut left_end = full.min.x;

        ui.scope_builder(egui::UiBuilder::new().max_rect(left_max_rect), |ui| {
            ui.set_clip_rect(left_max_rect.intersect(ui.clip_rect()));
            let resp = ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 0.0);
                let mut picked = None;
                let combo_w = if compact_right { 68.0 } else { 80.0 };
                let resp = ui
                    .scope(|ui| {
                        ui.spacing_mut().interact_size.y = 26.0;
                        ui.spacing_mut().button_padding = egui::vec2(8.0, 5.0);
                        egui::ComboBox::from_id_salt("run_type")
                            .width(combo_w)
                            .selected_text(self.ui.run_type.label())
                            .show_ui(ui, |ui| {
                                for t in RunType::ALL {
                                    let b = egui::Button::selectable(self.ui.run_type == t, t.label());
                                    let r = ui.add_enabled(t.available(), b);
                                    self.ui_rects.insert(run_type_key(t), r.rect);
                                    if r.clicked() {
                                        picked = Some(t);
                                    }
                                }
                            })
                            .response
                    })
                    .inner;
                self.ui_rects.insert("test.type", resp.rect);
                if let Some(t) = picked {
                    self.ui.run_type = t;
                }
                if mode.is_none() && self.ui.run_type == RunType::ServerClients {
                    let cur_n = self.ui.server_client_count.clamp(1, 4);
                    let count_label = |n: u8| {
                        if n == 1 {
                            "1 Player".to_string()
                        } else {
                            format!("{n} Players")
                        }
                    };
                    let selected_label = if compact_right {
                        format!("{cur_n}P")
                    } else {
                        count_label(cur_n)
                    };
                    let mut picked_count = None;
                    let count_w = if compact_right { 38.0 } else { 78.0 };
                    ui.scope(|ui| {
                        ui.spacing_mut().interact_size.y = 26.0;
                        ui.spacing_mut().button_padding = egui::vec2(6.0, 5.0);
                        egui::ComboBox::from_id_salt("server_client_count")
                            .width(count_w)
                            .selected_text(selected_label)
                            .show_ui(ui, |ui| {
                                for n in 1u8..=4 {
                                    if ui.selectable_label(cur_n == n, count_label(n)).clicked() {
                                        picked_count = Some(n);
                                    }
                                }
                            })
                            .response
                    })
                    .inner
                    .on_hover_text("Number of simulated clients for Server & Clients");
                    if let Some(n) = picked_count {
                        self.ui.server_client_count = n;
                    }
                }
                let key = match self.ui.run_type {
                    RunType::Test => " (F5)",
                    RunType::Run => " (F8)",
                    RunType::ServerClients => " (F7)",
                    _ => "",
                };
                let tip = format!("{}{key}", self.ui.run_type.label());
                let resp = top_icon(ui, "player-play-filled", pal.accent, mode.is_none()).on_hover_text(tip);
                self.ui_rects.insert("test.play", resp.rect);
                if mode.is_none() && resp.clicked() {
                    self.start_run(self.ui.run_type);
                }
                let resp = top_icon(ui, "player-pause-filled", pal.text, false).on_hover_text("Pause: not in rustudio yet");
                self.ui_rects.insert("test.pause", resp.rect);
                let resp = top_icon(ui, "player-stop-filled", pal.danger, mode.is_some())
                    .on_hover_text("Stop (Shift+F5)");
                self.ui_rects.insert("test.stop", resp.rect);
                if mode.is_some() && resp.clicked() {
                    self.stop_play();
                }
                if mode == Some(rustudio_engine::runtime::RunMode::Play) {
                    use rustudio_player::PlayViewTarget;
                    let active_target = self.game.pending_play_view_target().or_else(|| self.game.play_view_target()).unwrap_or(PlayViewTarget::Client(0));
                    let client_count = self.game.play_client_count().max(1);
                    let server_auth = self.game.play_server_authority();
                    let compact_sw = compact_right || cfg!(target_os = "android");
                    let mut picked_target: Option<PlayViewTarget> = None;

                    ui.add_space(2.0);
                    let (dr, _) = ui.allocate_exact_size(Vec2::new(1.0, 16.0), Sense::hover());
                    ui.painter().rect_filled(dr, 0.0, pal.divider);
                    ui.add_space(2.0);

                    let draw_target_pill = |ui: &mut egui::Ui, label: &str, tip: &str, selected: bool| -> egui::Response {
                        let font = egui::FontId::proportional(if compact_sw { 11.0 } else { 11.5 });
                        let fg = if selected { pal.text_on_accent } else { pal.text };
                        let galley = ui.painter().layout_no_wrap(label.to_owned(), font, fg);
                        let pad_x = if compact_sw { 5.0 } else { 7.0 };
                        let min_w = if cfg!(target_os = "android") { 34.0_f32 } else { 0.0 };
                        let pill_h = if cfg!(target_os = "android") { 28.0_f32 } else { 22.0 };
                        let size = Vec2::new((galley.size().x + pad_x * 2.0).max(min_w), pill_h);
                        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
                        let bg = if selected {
                            pal.accent
                        } else if resp.hovered() {
                            pal.pill_hover
                        } else {
                            pal.pill_bg
                        };
                        let stroke_col = if selected { pal.accent } else { pal.border };
                        ui.painter().rect_filled(rect, 4.0, bg);
                        ui.painter().rect_stroke(
                            rect,
                            4.0,
                            egui::Stroke::new(1.0, stroke_col),
                            egui::StrokeKind::Inside,
                        );
                        ui.painter().galley(
                            egui::pos2(
                                rect.center().x - galley.size().x * 0.5,
                                rect.center().y - galley.size().y * 0.5,
                            ),
                            galley,
                            fg,
                        );
                        resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip)
                    };

                    let srv_label = if client_count > 1 && compact_sw { "Srv" } else { "Server" };
                    let srv_resp = draw_target_pill(
                        ui,
                        srv_label,
                        "Switch viewport and Explorer to Server",
                        active_target == PlayViewTarget::Server,
                    );
                    if srv_resp.clicked() && active_target != PlayViewTarget::Server {
                        picked_target = Some(PlayViewTarget::Server);
                    }

                    for idx in 0..client_count {
                        let target = PlayViewTarget::Client(idx);
                        let label = if client_count <= 1 {
                            if compact_sw { "C1".to_string() } else { "Client".to_string() }
                        } else if compact_sw {
                            format!("C{}", idx + 1)
                        } else {
                            format!("Client {}", idx + 1)
                        };
                        let tip = if client_count <= 1 {
                            "Switch viewport and Explorer to Client".to_string()
                        } else {
                            format!("Switch viewport and Explorer to Client {}", idx + 1)
                        };
                        let resp = draw_target_pill(ui, &label, &tip, active_target == target);
                        if resp.clicked() && active_target != target {
                            picked_target = Some(target);
                        }
                    }

                    if server_auth {
                        let badge_text = if compact_sw { "Auth" } else { "Server Auth" };
                        let font = egui::FontId::proportional(10.5);
                        let galley = ui.painter().layout_no_wrap(badge_text.to_owned(), font, pal.success);
                        let size = Vec2::new(galley.size().x + 10.0, 20.0);
                        let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
                        ui.painter().rect_filled(rect, 4.0, pal.success.gamma_multiply(0.14));
                        ui.painter().rect_stroke(
                            rect,
                            4.0,
                            egui::Stroke::new(1.0, pal.success.gamma_multiply(0.45)),
                            egui::StrokeKind::Inside,
                        );
                        ui.painter().galley(
                            egui::pos2(
                                rect.center().x - galley.size().x * 0.5,
                                rect.center().y - galley.size().y * 0.5,
                            ),
                            galley,
                            pal.success,
                        );
                        resp.on_hover_text("Server Authority is active for this playtest");
                    }

                    let can_add = self.game.can_add_play_client();
                    let add_label = if compact_sw { "+" } else { "+ Client" };
                    let add_tip = if can_add {
                        "Spawn an additional simulated local client (up to 4)"
                    } else {
                        "Maximum of 4 simulated local clients reached"
                    };
                    let add_resp = ui.add_enabled_ui(can_add, |ui| {
                        draw_target_pill(ui, add_label, add_tip, false)
                    }).inner;
                    if can_add && add_resp.clicked() {
                        let _ = self.add_play_client();
                    }

                    let split_label = if compact_sw { "Split" } else { "Split View" };
                    let split_resp = draw_target_pill(
                        ui,
                        split_label,
                        "Toggle Multi-Client Split View selector bar over the viewport",
                        self.ui.multi_client_split_view,
                    );
                    if split_resp.clicked() {
                        self.ui.multi_client_split_view = !self.ui.multi_client_split_view;
                    }

                    if let Some(target) = picked_target {
                        self.show_play_target(target);
                    }
                }
                let dev_emul = rustudio_engine::gui::Gui::device_emulator_enabled();
                let dev_enabled = true;
                let dev_color = if dev_emul && dev_enabled { pal.accent } else { pal.text };
                let dev_resp = top_icon(ui, "device-mobile", dev_color, dev_enabled).on_hover_text(
                    if dev_emul {
                        "Device Emulator: On (click to disable)"
                    } else {
                        "Device Emulator: Preview mobile & desktop screen sizes"
                    },
                );
                if dev_emul && dev_enabled {
                    ui.painter().rect_stroke(
                        dev_resp.rect,
                        4.0,
                        egui::Stroke::new(1.5, pal.accent),
                        egui::StrokeKind::Inside,
                    );
                }
                self.ui_rects.insert("test.device_simulator", dev_resp.rect);
                if dev_enabled && dev_resp.clicked() {
                    rustudio_engine::gui::Gui::toggle_device_emulator();
                }
                let pm_enabled = mode.is_none();
                let pm_color = if self.plugin_mode && pm_enabled { pal.accent } else { pal.text };
                let pm_resp = top_icon(ui, "arrows-maximize", pm_color, pm_enabled).on_hover_text(
                    if self.plugin_mode {
                        "Plugin Mode: On (click to return to Studio GUI)"
                    } else {
                        "Plugin Mode: Fullscreen viewport & plugins (hides Studio GUI)"
                    },
                );
                if self.plugin_mode && pm_enabled {
                    ui.painter().rect_stroke(
                        pm_resp.rect,
                        4.0,
                        egui::Stroke::new(1.5, pal.accent),
                        egui::StrokeKind::Inside,
                    );
                }
                self.ui_rects.insert("test.plugin_mode", pm_resp.rect);
                if pm_enabled && pm_resp.clicked() {
                    self.plugin_mode = !self.plugin_mode;
                }

                // Android quick-action strip (Undo, Redo, Duplicate, Delete, Focus):
                // only shown when expanded so controls are never duplicated with the collapsed Zone 2 bar.
                if cfg!(target_os = "android") && !self.ui.ribbon_collapsed {
                    let cur_x = ui.cursor().min.x;
                    let spare = (right_rect.min.x - 16.0 - tabs_total - cur_x).max(0.0);
                    let avail = spare.min(168.0);
                    if avail >= 36.0 {
                        let has_sel = !self.game.doc.selection.is_empty();
                        let can_undo = mode.is_none() && self.game.doc.can_undo().is_some();
                        let can_redo = mode.is_none() && self.game.doc.can_redo().is_some();
                        let can_edit_sel = mode.is_none() && has_sel;
                        let mut do_undo = false;
                        let mut do_redo = false;
                        let mut do_dup = false;
                        let mut do_del = false;
                        let mut do_focus = false;

                        ui.allocate_ui_with_layout(
                            Vec2::new(avail, 24.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.set_clip_rect(ui.max_rect().intersect(ui.clip_rect()));
                                egui::ScrollArea::horizontal()
                                    .id_salt("android_top_quick_actions")
                                    .max_width(avail)
                                    .max_height(24.0)
                                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing = egui::vec2(2.0, 0.0);
                                            let (dr, _) = ui.allocate_exact_size(Vec2::new(1.0, 16.0), Sense::hover());
                                            ui.painter().rect_filled(dr, 0.0, pal.divider);
                                            ui.add_space(4.0);

                                            if top_icon(ui, "arrow-back-up", pal.text, can_undo)
                                                .on_hover_text("Undo (Ctrl+Z)")
                                                .clicked()
                                                && can_undo
                                            {
                                                do_undo = true;
                                            }
                                            if top_icon(ui, "arrow-forward-up", pal.text, can_redo)
                                                .on_hover_text("Redo (Ctrl+Y)")
                                                .clicked()
                                                && can_redo
                                            {
                                                do_redo = true;
                                            }
                                            if top_icon(ui, "copy", pal.text, can_edit_sel)
                                                .on_hover_text("Duplicate (Ctrl+D)")
                                                .clicked()
                                                && can_edit_sel
                                            {
                                                do_dup = true;
                                            }
                                            if top_icon(ui, "trash", pal.danger, can_edit_sel)
                                                .on_hover_text("Delete (Del)")
                                                .clicked()
                                                && can_edit_sel
                                            {
                                                do_del = true;
                                            }
                                            if top_icon(ui, "focus-2", pal.accent, has_sel)
                                                .on_hover_text("Teleport Camera to Selection (F)")
                                                .clicked()
                                                && has_sel
                                            {
                                                do_focus = true;
                                            }
                                        });
                                    });
                            },
                        );

                        if do_undo {
                            self.undo();
                        }
                        if do_redo {
                            self.redo();
                        }
                        if do_dup {
                            self.duplicate();
                        }
                        if do_del {
                            self.delete();
                        }
                        if do_focus {
                            self.focus_selection();
                        }
                    }
                }
            });
            left_end = resp.response.rect.max.x.min(left_limit_x);
        });

        // ── Zone 2: Center Cluster (Ribbon Tabs or Collapsed Quick-Action Bar) ─
        let center_rect = top_bar_center_rect(full, left_end, right_rect, 8.0);

        if center_rect.width() >= 24.0 {
            ui.scope_builder(egui::UiBuilder::new().max_rect(center_rect), |ui| {
                ui.set_clip_rect(center_rect.intersect(ui.clip_rect()));
                let fits = tabs_total <= center_rect.width() + 0.5;
                let paint_zone2 = |ui: &mut egui::Ui, ed: &mut Editor| {
                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 0.0);
                    if ed.ui.ribbon_collapsed {
                        // Tab-aware Collapsed Top Bar Zone 2: key creation/tab actions up top
                        // while Left Rail holds gizmos, Right Rail holds styling/panels, and
                        // Bottom Pill holds quick selection actions (zero duplication).
                        let can_edit = mode.is_none();
                        let can_undo = can_edit && ed.game.doc.can_undo().is_some();
                        let can_redo = can_edit && ed.game.doc.can_redo().is_some();

                        let top_act = |ui: &mut egui::Ui, ed: &mut Editor, icon: &str, tip: &str, action: &str| {
                            let (enabled, active) = ed.action_state(action);
                            let col = if active == Some(true) {
                                pal.accent
                            } else {
                                ribbon_icon_color(icon, &pal)
                            };
                            if top_icon(ui, icon, col, enabled).on_hover_text(tip).clicked() && enabled {
                                ed.ui_action(&top_ctx, action);
                            }
                        };

                        match ed.ui.tab {
                            RibbonTab::Home => {
                                top_act(ui, ed, "cube", "Insert Part", "part");
                                top_act(ui, ed, "mountain", "Terrain Editor", "terrain_editor");
                                top_act(ui, ed, "user-plus", "Character", "character");
                                top_act(ui, ed, "app-window", "Insert GUI", "gui");
                                top_act(ui, ed, "file-code", "Insert Script", "script");
                                top_act(ui, ed, "file-import", "Import 3D (Ctrl+M)", "import_3d");
                                top_act(ui, ed, "box-multiple", "Group (Ctrl+G)", "group");
                            }
                            RibbonTab::Model => {
                                top_act(ui, ed, "cube", "Insert Part", "part");
                                top_act(ui, ed, "focus-centered", "Edit Pivot", "pivot");
                                top_act(ui, ed, "restore", "Reset Pivot", "pivot_reset");
                                top_act(ui, ed, "sparkles", "Insert Effect", "effect");
                                top_act(ui, ed, "circle-dot", "Attachment", "attachment");
                                top_act(ui, ed, "link", "Constraint", "constraint");
                                top_act(ui, ed, "link-plus", "Weld", "weld");
                            }
                            RibbonTab::Avatar => {
                                top_act(ui, ed, "user-cog", "Avatar Settings", "avatar_settings");
                                top_act(ui, ed, "user-plus", "Character", "character");
                                top_act(ui, ed, "accessible", "Avatar Setup", "avatar_setup");
                                top_act(ui, ed, "hanger", "Accessory", "accessory_editor");
                                top_act(ui, ed, "link-plus", "Attach Part", "attach_part");
                                top_act(ui, ed, "shirt", "Adaptive", "adaptive");
                                top_act(ui, ed, "checklist", "UGC Validation", "ugc_validation");
                                top_act(ui, ed, "link", "Smart Bones", "smart_bones");
                            }
                            RibbonTab::Ui => {
                                top_act(ui, ed, "app-window", "Insert ScreenGui", "gui");
                                top_act(ui, ed, "square", "Insert Frame", "ui_frame");
                                top_act(ui, ed, "typography", "Insert Label", "ui_label");
                                top_act(ui, ed, "click", "Insert Button", "ui_button");
                                top_act(ui, ed, "forms", "Insert Input", "ui_input");
                            }
                            RibbonTab::Script => {
                                top_act(ui, ed, "file-code", "New Script", "script");
                                top_act(ui, ed, "indent-increase", "Format Document", "format_document");
                                top_act(ui, ed, "search", "Find in Place", "find_in_place");
                                top_act(ui, ed, "list-numbers", "Go to Line", "goto_line");
                            }
                            RibbonTab::Plugins => {
                                top_act(ui, ed, "file-import", "Import Plugin", "import_local_plugin");
                                let pm_col = if ed.plugin_mode { pal.accent } else { pal.text };
                                if top_icon(ui, "arrows-maximize", pm_col, can_edit)
                                    .on_hover_text("Plugin Mode")
                                    .clicked()
                                    && can_edit
                                {
                                    ed.plugin_mode = !ed.plugin_mode;
                                }
                                top_act(ui, ed, "link", "Smart Bones", "smart_bones");
                                top_act(ui, ed, "settings", "Manage Plugins", "manage_plugins");
                            }
                        }

                        if top_icon(ui, "arrow-back-up", pal.text, can_undo)
                            .on_hover_text("Undo (Ctrl+Z)")
                            .clicked()
                            && can_undo
                        {
                            ed.undo();
                        }
                        if ed.ui.tab != RibbonTab::Plugins {
                            if top_icon(ui, "arrow-forward-up", pal.text, can_redo)
                                .on_hover_text("Redo (Ctrl+Y)")
                                .clicked()
                                && can_redo
                            {
                                ed.redo();
                            }
                        }
                        let cresp = top_icon(ui, "chevron-down", pal.accent, true);
                        ed.ui_rects.insert("ribbon.collapse", cresp.rect);
                        if cresp.on_hover_text("Expand Toolbar").clicked() {
                            ed.ui.ribbon_collapsed = false;
                        }
                    } else {
                        for (i, t) in RibbonTab::ALL.into_iter().enumerate() {
                            let w = tab_widths[i];
                            let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 24.0), Sense::click());
                            let active = ed.ui.tab == t;
                            let bg = if active {
                                pal.tab_active
                            } else if resp.hovered() {
                                pal.tab_hover
                            } else {
                                Color32::TRANSPARENT
                            };
                            ui.painter().rect_filled(r, 6.0, bg);
                            if active {
                                ui.painter().rect_stroke(
                                    r,
                                    6.0,
                                    egui::Stroke::new(1.0, pal.border_strong),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let col = if active { pal.text } else { pal.text_muted };
                            ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, t.label(), tab_font.clone(), col);
                            ed.ui_rects.insert(tab_rect_key(t), r);
                            if resp.clicked() {
                                ed.ui.tab = t;
                            }
                        }
                        let (plus, plus_resp) = ui.allocate_exact_size(Vec2::new(24.0, 24.0), Sense::hover());
                        rustudio_engine::ti::paint(
                            ui.painter(),
                            plus.shrink(5.0),
                            "plus",
                            pal.text_muted,
                        );
                        plus_resp.on_hover_text("Custom tabs: not in rustudio yet");

                        // Collapse ribbon toolbar toggle.
                        let (cr, cresp) = ui.allocate_exact_size(Vec2::new(24.0, 24.0), Sense::click());
                        if cresp.hovered() {
                            ui.painter().rect_filled(cr, 6.0, pal.hover);
                        }
                        rustudio_engine::ti::paint(
                            ui.painter(),
                            cr.shrink(4.0),
                            "chevron-up",
                            pal.text_muted,
                        );
                        ed.ui_rects.insert("ribbon.collapse", cr);
                        if cresp
                            .on_hover_text("Collapse Toolbar into Floating Viewport Palette")
                            .clicked()
                        {
                            ed.ui.ribbon_collapsed = true;
                        }
                    }
                };

                if fits {
                    // Center symmetrically using leftover space when available, clamped to center_rect.
                    let ideal_start = full.center().x - tabs_total * 0.5;
                    let start_x = ideal_start.clamp(
                        center_rect.min.x,
                        (center_rect.max.x - tabs_total).max(center_rect.min.x),
                    );
                    let lead = (start_x - center_rect.min.x).max(0.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                        if lead > 0.5 {
                            ui.add_space(lead);
                        }
                        paint_zone2(ui, self);
                    });
                } else {
                    egui::ScrollArea::horizontal()
                        .id_salt("studio_top_tabs_scroll")
                        .max_width(center_rect.width())
                        .max_height(24.0)
                        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                paint_zone2(ui, self);
                            });
                        });
                }
            });
        }

        ui.scope_builder(egui::UiBuilder::new().max_rect(right_rect), |ui| {
            ui.set_clip_rect(right_rect.intersect(ui.clip_rect()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(right_spacing, 0.0);
                ui.add_space(6.0);
                let (r, resp) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
                self.paint_account_avatar(ui, r);
                self.ui_rects.insert("account", r);
                let resp = resp.on_hover_text(self.game.account.status_short());
                if resp.clicked() {
                    self.game.account.open = !self.game.account.open;
                    self.game.account.adding = false;
                }
                if !compact_right {
                    top_icon(ui, "bell", pal.text, false).on_hover_text("Notifications: not in rustudio yet");
                }
                let tc_live = matches!(
                    (&self.game.doc.cloud, &self.cloud.status),
                    (Some(o), Some((u, _))) if *u == o.universe_id
                );
                let tc = match (&self.game.doc.cloud, &self.cloud.status) {
                    (Some(o), Some((u, s))) if *u == o.universe_id => {
                        self.describe_team_create_status(*u, s)
                    }
                    _ => "Collaborate / Live Team Create".into(),
                };
                let collab_col = if tc_live { pal.accent } else { pal.text };
                if top_icon(ui, "users-group", collab_col, true).on_hover_text(tc).clicked() {
                    self.cloud.live_collaborators_open = true;
                }
                let share_tip = if self.game.doc.cloud.is_some() {
                    "Copy Roblox Experience link"
                } else {
                    "Share / Collaborate"
                };
                if top_icon(ui, "share", pal.text, true).on_hover_text(share_tip).clicked() {
                    if let Some(cloud) = &self.game.doc.cloud {
                        let url = format!("https://www.roblox.com/games/{}", cloud.place_id);
                        ui.ctx().copy_text(url.clone());
                        self.info(format!("Copied place link: {url}"));
                    } else {
                        self.cloud.live_collaborators_open = true;
                    }
                }
                self.mcp_top_button(ui);
                self.ai_agent_top_button(ui);
                self.file_sync_top_button(ui);
            });
        });
    }

    fn ribbon_tools(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        let roblox_draggers = self
            .builtin_tools
            .use_roblox(rustudio_core::rustudio_settings::BuiltinTool::Draggers);
        for (icon, label, a, tool) in [
            ("pointer", "Select", "tool_select", Tool::Select),
            ("arrows-move", "Move", "tool_move", Tool::Move),
            ("resize", "Scale", "tool_scale", Tool::Scale),
            ("rotate-clockwise-2", "Rotate", "tool_rotate", Tool::Rotate),
        ] {
            let on = if roblox_draggers {
                self.action_state(a).1 == Some(true)
            } else {
                self.tool == tool
            };
            let r = self.rb(ui, icon, label, a, on, act);
            self.ui_rects.insert(tool_key(tool), r);
            self.hud.toolbar_buttons += 1;
        }
        self.rb(ui, "transform", "Transform", "transform", self.tool == Tool::Transform, act);
        divider(ui);
        self.movement_mode_button(ui);
        self.snap_widget(ui);
        divider(ui);
    }

    /// The selected ribbon tab's buttons, grouped with dividers like Studio's.
    pub fn studio_ribbon(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut act: Option<String> = None;
        if self.ui.tab != RibbonTab::Plugins {
            self.plugins_tab_hidden();
        }
        let a = &mut act;
        egui::ScrollArea::horizontal()
            .id_salt(("studio_ribbon_scroll", self.ui.tab as u8))
            .auto_shrink([false, true])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
            .show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(2.0, 0.0);
            match self.ui.tab {
                RibbonTab::Home => {
                    self.ribbon_tools(ui, a);
                    self.part_button(ui, a);
                    let terrain_on = self.action_state("terrain_editor").1 == Some(true);
                    self.rb(ui, "mountain", "Terrain", "terrain_editor", terrain_on, a);
                    let char_on = self.action_state("character").1 == Some(true);
                    let r = self.rb(ui, "user-plus", "Character", "character", char_on, a);
                    self.ui_rects.insert("home.character", r);
                    self.rb(ui, "app-window", "GUI", "gui", false, a);
                    self.rb(ui, "file-code", "Script", "script", false, a);
                    self.import_button(ui, a);
                    divider(ui);
                    self.material_quick_button(ui, a);
                    self.color_quick_button(ui);
                    self.rb(ui, "box-multiple", "Group", "group", false, a);
                    let lock = self.action_state("lock").1 == Some(true);
                    self.rb(ui, "lock", "Lock", "lock", lock, a);
                    let anchored = self.action_state("anchor").1 == Some(true);
                    let r = self.rb(ui, "anchor", "Anchor", "anchor", anchored, a);
                    self.ui_rects.insert("home.anchor", r);
                    divider(ui);
                    let e = self.ui.panels_open.contains("Explorer");
                    self.rb(ui, "list-tree", "Explorer", "panel_explorer", e, a);
                    let p = self.ui.panels_open.contains("Properties");
                    self.rb(ui, "list-details", "Properties", "panel_properties", p, a);
                    let tb_on = self.action_state("toolbox").1 == Some(true);
                    self.rb(ui, "tools", "Toolbox", "toolbox", tb_on, a);
                    self.rb(ui, "folders", "Assets", "asset_manager", false, a);
                }
                RibbonTab::Model => {
                    self.ribbon_tools(ui, a);
                    let pivot_on = self.action_state("pivot").1 == Some(true);
                    self.rb(ui, "focus-centered", "Pivot", "pivot", pivot_on, a);
                    self.rb(ui, "restore", "Reset", "pivot_reset", false, a);
                    divider(ui);
                    self.part_button(ui, a);
                    let fx = [
                        "ParticleEmitter", "Beam", "Trail", "Fire", "Smoke", "Sparkles", "Highlight",
                        "PointLight", "SpotLight", "SurfaceLight",
                    ];
                    self.class_menu_button(ui, "sparkles", "Effect", "effect", &fx, a);
                    divider(ui);
                    self.attachment_button(ui, a);
                    self.constraint_button(ui, a);
                    let weld_on = self.action_state("weld").1 == Some(true);
                    self.rb(ui, "link-plus", "Weld", "weld", weld_on, a);
                    divider(ui);
                    self.material_quick_button(ui, a);
                    self.color_quick_button(ui);
                    let tex = ["Texture", "Decal", "SurfaceAppearance"];
                    self.class_menu_button(ui, "photo", "Texture", "texture_tool", &tex, a);
                    self.rb(ui, "box-multiple", "Group", "group", false, a);
                    let lock = self.action_state("lock").1 == Some(true);
                    self.rb(ui, "lock", "Lock", "lock", lock, a);
                    let anchored = self.action_state("anchor").1 == Some(true);
                    self.rb(ui, "anchor", "Anchor", "anchor", anchored, a);
                    divider(ui);
                    self.rb(ui, "layers-union", "Union", "csg_union", false, a);
                    self.rb(ui, "layers-subtract", "Negate", "csg_negate", false, a);
                    self.rb(ui, "layers-intersect", "Intersect", "csg_intersect", false, a);
                    self.rb(ui, "layers-off", "Separate", "csg_separate", false, a);
                    divider(ui);
                    let align_on = self.action_state("align").1 == Some(true);
                    self.rb(ui, "layout-align-center", "Align", "align", align_on, a);
                }
                RibbonTab::Avatar => {
                    self.ribbon_tools(ui, a);
                    let open = self.ui.panels_open.contains("Avatar Settings");
                    let r = self.rb(ui, "user-cog", "Settings", "avatar_settings", open, a);
                    self.ui_rects.insert("avatar.settings", r);
                    divider(ui);
                    let char_on = self.action_state("character").1 == Some(true);
                    let r = self.rb(ui, "user-plus", "Character", "character", char_on, a);
                    self.ui_rects.insert("avatar.character", r);
                    let setup_on = self.action_state("avatar_setup").1 == Some(true);
                    self.rb(ui, "accessible", "Setup", "avatar_setup", setup_on, a);
                    let acc_on = self.action_state("accessory_editor").1 == Some(true);
                    self.rb(ui, "hanger", "Accessory", "accessory_editor", acc_on, a);
                    let att_on = self.action_state("attach_part").1 == Some(true);
                    self.rb(ui, "link-plus", "Attach Part", "attach_part", att_on, a);
                    let adap_on = self.action_state("adaptive").1 == Some(true);
                    self.rb(ui, "shirt", "Adaptive…", "adaptive", adap_on, a);
                    let ugc_on = self.action_state("ugc_validation").1 == Some(true);
                    self.rb(ui, "checklist", "UGC Validati…", "ugc_validation", ugc_on, a);
                    let sb_on = self.action_state("smart_bones").1 == Some(true);
                    self.rb(ui, "link", "Smart Bones", "smart_bones", sb_on, a);
                    divider(ui);
                    let clip_on = self.action_state("clip_editor").1 == Some(true);
                    self.rb(ui, "movie", "Clip Editor", "clip_editor", clip_on, a);
                    let graph_on = self.action_state("graph_editor").1 == Some(true);
                    self.rb(ui, "chart-line", "Graph Editor", "graph_editor", graph_on, a);
                    let ruanim_on = self.action_state("ru_animator").1 == Some(true);
                    self.rb(ui, "sparkles", "RuANIMATOR", "ru_animator", ruanim_on, a);
                }
                RibbonTab::Ui => {
                    let guis = ["ScreenGui", "BillboardGui", "SurfaceGui"];
                    self.class_split_button(ui, "app-window", "GUI", "gui", "ScreenGui", &guis, a);
                    let frames = ["Frame", "ScrollingFrame", "CanvasGroup", "ViewportFrame", "VideoFrame"];
                    self.class_split_button(ui, "square", "Frame", "ui_frame", "Frame", &frames, a);
                    let labels = ["TextLabel", "ImageLabel"];
                    self.class_split_button(ui, "typography", "Label", "ui_label", "TextLabel", &labels, a);
                    let buttons = ["TextButton", "ImageButton"];
                    self.class_split_button(ui, "click", "Button", "ui_button", "TextButton", &buttons, a);
                    let inputs = ["TextBox", "UIDragDetector", "Path2D"];
                    self.class_split_button(ui, "forms", "Input", "ui_input", "TextBox", &inputs, a);
                    divider(ui);
                    let ap = ["UICorner", "UIStroke", "UIShadow", "UIGradient", "UIPadding", "UIScale", "UIBlur"];
                    self.class_menu_button(ui, "border-corner-rounded", "Appearance", "ui_appearance", &ap, a);
                    let la = ["UIListLayout", "UIGridLayout", "UIPageLayout", "UITableLayout", "UIFlexItem"];
                    self.class_menu_button(ui, "layout-list", "Layout", "ui_layout", &la, a);
                    let co = ["UIAspectRatioConstraint", "UISizeConstraint", "UITextSizeConstraint"];
                    self.class_menu_button(ui, "aspect-ratio", "Constraint", "ui_constraint", &co, a);
                    let st = ["StyleSheet", "StyleRule", "StyleLink", "StyleDerive", "StyleQuery"];
                    self.class_menu_button(ui, "palette", "Styling", "ui_styling", &st, a);
                    divider(ui);
                    self.ui_anchor_button(ui);
                    divider(ui);
                    let style_on = self.action_state("style_editor").1 == Some(true);
                    self.rb(ui, "brush", "Style Editor", "style_editor", style_on, a);
                }
                RibbonTab::Script => {
                    self.rb(ui, "chevron-left", "Back", "script_back", false, a);
                    self.rb(ui, "chevron-right", "Fwd", "script_fwd", false, a);
                    divider(ui);
                    self.rb(ui, "file-code", "Script", "script", false, a);
                    divider(ui);
                    self.rb(ui, "indent-increase", "Format", "format_document", false, a);
                    self.rb(ui, "search", "Find", "find_in_place", false, a);
                    self.rb(ui, "list-numbers", "Go to Line", "goto_line", false, a);
                    divider(ui);
                    self.rb(ui, "terminal-2", "Command", "command_bar", false, a);
                    let o = self.ui.panels_open.contains("Output");
                    self.rb(ui, "terminal", "Output", "panel_output", o, a);
                    divider(ui);
                    let bp_on = self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::Breakpoints);
                    self.rb(ui, "point", "Breakpoints", "breakpoints", bp_on, a);
                    let cs_on = self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::CallStack);
                    self.rb(ui, "stack-2", "Call Stack", "call_stack", cs_on, a);
                    let w_on = self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::Watch);
                    self.rb(ui, "eye", "Watch", "watch", w_on, a);
                    divider(ui);
                    self.rb(ui, "chart-bar", "Analysis", "script_analysis", false, a);
                    self.rb(ui, "activity", "Script Activity", "script_activity", false, a);
                }
                // Only plugin toolbars, as Studio's (Manage Plugins and
                // Plugins Folder are in the Plugins menu): src/plugin_host/ui_ribbon.rs.
                RibbonTab::Plugins => {
                    self.rb(ui, "file-import", "Import Plugin", "import_local_plugin", false, a);
                    let pm_enabled = self.game.play.is_none();
                    let pm_resp = ribbon_button(ui, "arrows-maximize", "Plugin Mode", self.plugin_mode, pm_enabled)
                        .on_hover_text("Fullscreen viewport & plugins (hides Studio GUI)");
                    self.ui_rects.insert("plugins.plugin_mode", pm_resp.rect);
                    if pm_enabled && pm_resp.clicked() {
                        self.plugin_mode = !self.plugin_mode;
                    }
                    let sb_on = self.action_state("smart_bones").1 == Some(true);
                    self.rb(ui, "link", "Smart Bones", "smart_bones", sb_on, a);
                    divider(ui);
                    self.plugins_ribbon(ui);
                }
            }
        });
        });
        self.ribbon_color_popup(&ctx);
        if let Some(a) = act {
            self.ui_action(&ctx, &a);
            if let Some(class) = a.strip_prefix("class:") {
                if let Some(&r) = self.game.doc.selection.first() {
                    if self.game.doc.class_of(r).as_deref() == Some(class) {
                        apply_gui_visible_defaults(&mut self.game.doc, r, class);
                    }
                }
            }
        }
    }

    /// Studio PNG icon URI when `action` is currently backed by a Roblox
    /// built-in plugin (so Home/Model/Avatar/UI draw Studio's real PNG icon
    /// with the Tabler icon as fallback, never a diamond placeholder).
    fn action_plugin_icon(&self, action: &str) -> Option<String> {
        use rustudio_core::rustudio_settings::BuiltinTool;
        if !self.builtin_tools.plugins_enabled {
            return None;
        }
        let btn = match action {
            "toolbox" if self.builtin_tools.use_roblox(BuiltinTool::Toolbox) => {
                self.builtin_plugin_button("Toolbox", None, None)
            }
            "terrain_editor" if self.builtin_tools.use_roblox(BuiltinTool::TerrainEditor) => {
                self.builtin_plugin_button("TerrainEditor", None, None)
            }
            "character" if self.builtin_tools.use_roblox(BuiltinTool::RigBuilder) => {
                self.builtin_plugin_button("RigGenerator", None, None)
            }
            "material" if self.builtin_tools.use_roblox(BuiltinTool::MaterialPicker) => {
                self.builtin_plugin_button("MaterialPicker", None, None)
            }
            "tool_select" if self.builtin_tools.use_roblox(BuiltinTool::Draggers) => {
                self.builtin_plugin_button("SelectDragger", None, None)
            }
            "tool_move" if self.builtin_tools.use_roblox(BuiltinTool::Draggers) => {
                self.builtin_plugin_button("MoveDragger", None, None)
            }
            "tool_scale" if self.builtin_tools.use_roblox(BuiltinTool::Draggers) => {
                self.builtin_plugin_button("ScaleDragger", None, None)
            }
            "tool_rotate" if self.builtin_tools.use_roblox(BuiltinTool::Draggers) => {
                self.builtin_plugin_button("RotateDragger", None, None)
            }
            "import_3d" => self.builtin_plugin_button("AssetImporter", Some("Mesh Importer"), Some("Import")),
            "pivot" => self.builtin_plugin_button("PivotEditor", Some("Pivot"), Some("EditPivot")),
            "pivot_reset" => self.builtin_plugin_button("PivotEditor", Some("Pivot"), Some("ClearPivot")),
            "attachment" => self.builtin_plugin_button("ConstraintTool", Some("Attachment"), Some("Place")),
            "weld" => self.builtin_plugin_button("ConstraintTool", Some("WeldConstraint"), Some("Place")),
            "align" => self.builtin_plugin_button("AlignmentTool", Some("Alignment"), Some("AlignTool")),
            "avatar_setup" => self.builtin_plugin_button("AvatarCompatibilityPreviewer", Some("AvatarPreviewer"), Some("previewAvatar")),
            "clip_editor" => self.builtin_plugin_button("AnimationClipEditor", Some("Animations"), Some("Animation Editor")),
            "style_editor" => self.builtin_plugin_button("StyleEditor", Some("StyleEditor"), Some("StyleEditorToolbarButton")),
            _ => None,
        }?;
        (!btn.icon.trim().is_empty()).then(|| btn.icon.clone())
    }

    /// Ribbon button that paints a Studio PNG icon (when available) over the
    /// standard ribbon cell, falling back to the Tabler icon while loading or
    /// when Studio textures aren't present.
    fn rb_icon(
        &mut self,
        ui: &mut egui::Ui,
        fallback_icon: &str,
        plugin_icon: Option<&str>,
        label: &str,
        active: bool,
        enabled: bool,
    ) -> egui::Response {
        let pal = theme::current();
        let font = egui::FontId::proportional(11.5);
        let tw = ui.fonts_mut(|f| f.layout_no_wrap(label.into(), font.clone(), pal.text).size().x);
        let w = (tw + 10.0).max(48.0);
        let sense = if enabled { Sense::click() } else { Sense::hover() };
        let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 50.0), sense);
        let ctx = ui.ctx().clone();
        let p = ui.painter().clone();
        let icon_r = Rect::from_center_size(r.center() - Vec2::new(0.0, 8.0), Vec2::splat(24.0));
        let pill_r = r.shrink(1.0);
        if active {
            p.rect_filled(pill_r, 6.0, pal.tab_active);
            p.rect_stroke(pill_r, 6.0, egui::Stroke::new(1.0, pal.border_strong), egui::StrokeKind::Inside);
        } else if enabled && resp.hovered() {
            p.rect_filled(pill_r, 6.0, pal.hover);
        }
        let col = if !enabled {
            pal.text_dim
        } else {
            pal.text
        };
        let tint = if enabled { Color32::WHITE } else { Color32::WHITE.gamma_multiply(0.45) };
        let painted = plugin_icon.is_some_and(|uri| self.paint_builtin_icon(&ctx, &p, icon_r, uri, tint));
        if !painted {
            let icon_color = ribbon_icon_color(fallback_icon, &pal);
            let icon_color = if enabled { icon_color } else { icon_color.gamma_multiply(0.55) };
            rustudio_engine::ti::paint(&p, icon_r, fallback_icon, icon_color);
        }
        p.text(egui::pos2(r.center().x, r.max.y - 7.0), egui::Align2::CENTER_CENTER, label, font, col);
        resp
    }

    /// A ribbon button for an action; disabled ones say so. Returns its rect.
    pub(crate) fn rb(&mut self, ui: &mut egui::Ui, icon: &str, label: &str, action: &str, active: bool, act: &mut Option<String>) -> Rect {
        let (enabled, _) = self.action_state(action);
        let plugin_icon = self.action_plugin_icon(action);
        let resp = self.rb_icon(ui, icon, plugin_icon.as_deref(), label, active, enabled);
        let rect = resp.rect;
        if enabled {
            if resp.clicked() {
                *act = Some(action.to_string());
            }
        } else {
            let tip = match action {
                "toolbox" | "terrain_editor" | "character" | "material" | "tool_select" | "tool_move" | "tool_scale" | "tool_rotate"
                    if self.builtin_tools.plugins_enabled =>
                {
                    format!("{label}: Roblox's built-in plugin is unavailable")
                }
                _ => format!("{label}: not in rustudio yet"),
            };
            resp.on_hover_text(tip);
        }
        rect
    }

    /// Home > Import: unified split button for Import 3D, Roblox Model, Animation,
    /// Image, Audio, and Script (always available on desktop & Android).
    fn import_button(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        let active = self.builtin_tools.plugins_enabled && self.action_state("import_3d").1 == Some(true);
        let icon_uri = if self.builtin_tools.plugins_enabled {
            self.action_plugin_icon("import_3d")
        } else {
            None
        };
        let resp = self.rb_icon(ui, "file-import", icon_uri.as_deref(), "Import", active, true);
        self.ui_rects.insert("home.import", resp.rect);
        let arrow = Rect::from_min_size(resp.rect.right_top() + Vec2::new(-13.0, 18.0), Vec2::splat(12.0));
        rustudio_engine::ti::paint(ui.painter(), arrow, "chevron-down", theme::current().text_muted);
        let ar = ui.interact(arrow, egui::Id::new("import_arrow"), Sense::click());
        if resp.clicked() && !ar.hovered() {
            *act = Some("import_3d".into());
        }
        egui::Popup::menu(&ar).show(|ui| {
            if ui.button("Import 3D… (Ctrl+M)").clicked() {
                *act = Some("import_3d".into());
                ui.close();
            }
            if ui.button("Import Roblox Model…").clicked() {
                *act = Some("import_model".into());
                ui.close();
            }
            ui.separator();
            if ui.button("Import Animation…").clicked() {
                *act = Some("import_animation".into());
                ui.close();
            }
            if ui.button("Import Image…").clicked() {
                *act = Some("import_image".into());
                ui.close();
            }
            if ui.button("Import Audio…").clicked() {
                *act = Some("import_audio".into());
                ui.close();
            }
            if ui.button("Import Script…").clicked() {
                *act = Some("import_script".into());
                ui.close();
            }
        });
    }

    /// Model > Attachment: native Attachment inserter when built-in plugins are
    /// OFF; Studio's ConstraintTool Attachment / Bone placer when ON.
    fn attachment_button(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        if !self.builtin_tools.plugins_enabled
            || self.builtin_plugin_button("ConstraintTool", Some("Attachment"), Some("Place")).is_none()
        {
            self.rb(ui, "circle-dot", "Attachment", "attachment", false, act);
            return;
        }
        let (enabled, active) = self.action_state("attachment");
        let bone_active = self.action_state("constraint:Bone").1 == Some(true);
        let active = active == Some(true) || bone_active;
        let icon_uri = if bone_active {
            self.builtin_plugin_button("ConstraintTool", Some("Bone"), Some("Place"))
                .map(|b| b.icon.clone())
        } else {
            self.action_plugin_icon("attachment")
        };
        let resp = self.rb_icon(ui, "circle-dot", icon_uri.as_deref(), "Attachment", active, enabled);
        self.ui_rects.insert("model.attachment", resp.rect);
        let arrow = Rect::from_min_size(resp.rect.right_top() + Vec2::new(-13.0, 18.0), Vec2::splat(12.0));
        rustudio_engine::ti::paint(ui.painter(), arrow, "chevron-down", theme::current().text_muted);
        let ar = ui.interact(arrow, egui::Id::new("attachment_arrow"), Sense::click());
        if enabled && resp.clicked() && !ar.hovered() {
            *act = Some("attachment".into());
        }
        let ctx = ui.ctx().clone();
        egui::Popup::menu(&ar).show(|ui| {
            for &(tb, label) in crate::plugin_host::builtin_lazy::ATTACHMENT_MENU_ITEMS {
                let icon = self
                    .builtin_plugin_button("ConstraintTool", Some(tb), Some("Place"))
                    .map(|b| b.icon.clone())
                    .unwrap_or_default();
                let item_on = self.action_state(&format!("constraint:{tb}")).1 == Some(true);
                ui.horizontal(|ui| {
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                    let p = ui.painter().clone();
                    if !self.paint_builtin_icon(&ctx, &p, ir, &icon, Color32::WHITE) {
                        rustudio_engine::ti::paint(&p, ir, "circle-dot", ribbon_icon_color("circle-dot", &theme::current()));
                    }
                    if ui.selectable_label(item_on, label).clicked() {
                        *act = Some(format!("constraint:{tb}"));
                        ui.close();
                    }
                });
            }
        });
    }

    /// Model > Constraint: Studio 0.748's ConstraintTool dropdown listing all
    /// mechanical & mover constraints with their Studio PNG icons.
    fn constraint_button(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        let (enabled, active) = self.action_state("constraint");
        let use_builtin = self.builtin_tools.plugins_enabled
            && self.builtin_plugin_button("ConstraintTool", None, None).is_some();
        if !use_builtin {
            let resp = self.rb_icon(ui, "link", None, "Constraint", false, enabled);
            self.ui_rects.insert("model.constraint", resp.rect);
            let arrow = Rect::from_min_size(resp.rect.right_top() + Vec2::new(-13.0, 18.0), Vec2::splat(12.0));
            rustudio_engine::ti::paint(ui.painter(), arrow, "chevron-down", theme::current().text_muted);
            if !enabled {
                resp.on_hover_text("Constraint: select one or more parts first");
                return;
            }
            const NATIVE_CONSTRAINTS: &[(&str, &str)] = &[
                ("WeldConstraint", "Weld"),
                ("HingeConstraint", "Hinge"),
                ("SpringConstraint", "Spring"),
                ("RopeConstraint", "Rope"),
                ("RodConstraint", "Rod"),
                ("BallSocketConstraint", "Ball in Socket"),
                ("PrismaticConstraint", "Prismatic"),
                ("CylindricalConstraint", "Cylindrical"),
                ("RigidConstraint", "Rigid"),
                ("AlignPosition", "Align Position"),
                ("AlignOrientation", "Align Orientation"),
                ("LinearVelocity", "Linear Velocity"),
                ("AngularVelocity", "Angular Velocity"),
                ("VectorForce", "Vector Force"),
                ("NoCollisionConstraint", "No Collision"),
            ];
            egui::Popup::menu(&resp)
                .id(egui::Id::new(CONSTRAINT_MENU_ID))
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    ui.set_min_width(168.0);
                    for &(cls, label) in NATIVE_CONSTRAINTS {
                        if ui.selectable_label(false, label).clicked() {
                            *act = Some(format!("constraint:{cls}"));
                            ui.close();
                        }
                    }
                });
            return;
        }
        let active_icon = crate::plugin_host::builtin_lazy::CONSTRAINT_MENU_ITEMS
            .iter()
            .flatten()
            .find_map(|(tb, _)| {
                let b = self.builtin_plugin_button("ConstraintTool", Some(tb), Some("Place"))?;
                b.active.then(|| b.icon.clone())
            })
            .or_else(|| {
                self.builtin_plugin_button("ConstraintTool", Some("HingeConstraint"), Some("Place"))
                    .map(|b| b.icon.clone())
            });
        let resp = self.rb_icon(ui, "link", active_icon.as_deref(), "Constraint", active == Some(true), true);
        self.ui_rects.insert("model.constraint", resp.rect);
        let arrow = Rect::from_min_size(resp.rect.right_top() + Vec2::new(-13.0, 18.0), Vec2::splat(12.0));
        rustudio_engine::ti::paint(ui.painter(), arrow, "chevron-down", theme::current().text_muted);
        let ctx = ui.ctx().clone();
        egui::Popup::menu(&resp)
            .id(egui::Id::new(CONSTRAINT_MENU_ID))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(168.0);
                for entry in crate::plugin_host::builtin_lazy::CONSTRAINT_MENU_ITEMS {
                    let Some((tb, label)) = *entry else {
                        ui.separator();
                        continue;
                    };
                    let Some(btn) = self.builtin_plugin_button("ConstraintTool", Some(tb), Some("Place")).cloned() else {
                        continue;
                    };
                    ui.horizontal(|ui| {
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                        let p = ui.painter().clone();
                        if !self.paint_builtin_icon(&ctx, &p, ir, &btn.icon, Color32::WHITE) {
                            rustudio_engine::ti::paint(&p, ir, "link", ribbon_icon_color("link", &theme::current()));
                        }
                        if ui.selectable_label(btn.active, label).clicked() {
                            *act = Some(format!("constraint:{tb}"));
                            ui.close();
                        }
                    });
                }
            });
    }

    /// UI > Anchor: 9-point `AnchorPoint` preset grid plus one-tap
    /// Center in Parent and Fill Parent helpers for selected `GuiObject`s.
    fn ui_anchor_button(&mut self, ui: &mut egui::Ui) {
        enum AnchorAction {
            SetAnchor(f32, f32),
            CenterInParent,
            FillParent,
        }

        const PRESETS: [[(&str, &str, f32, f32); 3]; 3] = [
            [
                ("TL", "(0, 0)", 0.0, 0.0),
                ("TC", "(0.5, 0)", 0.5, 0.0),
                ("TR", "(1, 0)", 1.0, 0.0),
            ],
            [
                ("ML", "(0, 0.5)", 0.0, 0.5),
                ("C", "(0.5, 0.5)", 0.5, 0.5),
                ("MR", "(1, 0.5)", 1.0, 0.5),
            ],
            [
                ("BL", "(0, 1)", 0.0, 1.0),
                ("BC", "(0.5, 1)", 0.5, 1.0),
                ("BR", "(1, 1)", 1.0, 1.0),
            ],
        ];

        let edit = self.game.play.is_none();
        let selected = self.selected_gui_objects();
        let has_gui = edit && !selected.is_empty();
        let current_anchor = selected.first().map(|&r| {
            match self.game.doc.prop(r, "AnchorPoint") {
                Some(rbx_dom_weak::types::Variant::Vector2(v)) => (v.x, v.y),
                _ => (0.0, 0.0),
            }
        });

        let resp = ribbon_button(ui, "layout-grid", "Anchor", false, edit);
        let arrow = Rect::from_min_size(resp.rect.right_top() + Vec2::new(-13.0, 18.0), Vec2::splat(12.0));
        rustudio_engine::ti::paint(ui.painter(), arrow, "chevron-down", theme::current().text_muted);
        let resp = resp.on_hover_text(if has_gui {
            "AnchorPoint & Alignment presets for selected GuiObjects"
        } else {
            "Select a GuiObject to set AnchorPoint or align to parent"
        });
        if !edit {
            return;
        }

        let pal = theme::current();
        let mut chosen: Option<AnchorAction> = None;
        egui::Popup::menu(&resp)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_width(188.0);
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                ui.label(egui::RichText::new("AnchorPoint").size(12.5).strong().color(pal.text));
                if !has_gui {
                    ui.label(
                        egui::RichText::new("Select a GuiObject to apply presets.")
                            .size(11.0)
                            .color(pal.text_muted),
                    );
                }
                ui.add_enabled_ui(has_gui, |ui| {
                    for row in PRESETS {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                            for (code, coords, ax, ay) in row {
                                let active = current_anchor.is_some_and(|(cx, cy)| {
                                    (cx - ax).abs() < 0.01 && (cy - ay).abs() < 0.01
                                });
                                let sense = if has_gui { Sense::click() } else { Sense::hover() };
                                let (r, cell) = ui.allocate_exact_size(Vec2::new(58.0, 38.0), sense);
                                let bg = if active {
                                    pal.selection
                                } else if has_gui && cell.hovered() {
                                    pal.hover
                                } else {
                                    pal.pill_bg
                                };
                                let stroke_col = if active {
                                    pal.accent
                                } else {
                                    pal.border
                                };
                                ui.painter().rect_filled(r, 6.0, bg);
                                ui.painter().rect_stroke(
                                    r,
                                    6.0,
                                    egui::Stroke::new(1.0, stroke_col),
                                    egui::StrokeKind::Inside,
                                );
                                let text_col = if !has_gui {
                                    pal.text_dim
                                } else if active {
                                    pal.selection_text
                                } else {
                                    pal.text
                                };
                                ui.painter().text(
                                    egui::pos2(r.center().x, r.min.y + 13.0),
                                    egui::Align2::CENTER_CENTER,
                                    code,
                                    egui::FontId::proportional(12.0),
                                    text_col,
                                );
                                ui.painter().text(
                                    egui::pos2(r.center().x, r.max.y - 10.0),
                                    egui::Align2::CENTER_CENTER,
                                    coords,
                                    egui::FontId::proportional(9.5),
                                    if active { pal.selection_text } else { pal.text_muted },
                                );
                                if cell
                                    .on_hover_text(format!("{code} {coords}"))
                                    .clicked()
                                    && has_gui
                                {
                                    chosen = Some(AnchorAction::SetAnchor(ax, ay));
                                    ui.close();
                                }
                            }
                        });
                    }
                    ui.separator();
                    if ui
                        .add_sized(Vec2::new(186.0, 30.0), egui::Button::new("Center in Parent"))
                        .on_hover_text("AnchorPoint = (0.5, 0.5), Position = (0.5, 0, 0.5, 0)")
                        .clicked()
                    {
                        chosen = Some(AnchorAction::CenterInParent);
                        ui.close();
                    }
                    if ui
                        .add_sized(Vec2::new(186.0, 30.0), egui::Button::new("Fill Parent"))
                        .on_hover_text("AnchorPoint = (0, 0), Position = (0, 0, 0, 0), Size = (1, 0, 1, 0)")
                        .clicked()
                    {
                        chosen = Some(AnchorAction::FillParent);
                        ui.close();
                    }
                });
            });

        match chosen {
            Some(AnchorAction::SetAnchor(ax, ay)) => self.set_gui_anchor_point(ax, ay),
            Some(AnchorAction::CenterInParent) => self.center_gui_in_parent(),
            Some(AnchorAction::FillParent) => self.fill_gui_parent(),
            None => {}
        }
    }

    /// A 1-tap split ribbon button: tapping the main icon+label area immediately
    /// inserts `primary_class`, while tapping the `▾` chevron beside it opens
    /// the popup menu listing all `variants`.
    #[allow(clippy::too_many_arguments)]
    fn class_split_button(
        &mut self,
        ui: &mut egui::Ui,
        icon: &str,
        label: &str,
        id: &str,
        primary_class: &str,
        variants: &[&str],
        act: &mut Option<String>,
    ) {
        let pal = theme::current();
        let (enabled, _) = self.action_state(id);
        let resp = ribbon_button(ui, icon, label, false, enabled);
        let arrow_sense = if enabled { Sense::click() } else { Sense::hover() };
        let (arrow_rect, ar) = ui.allocate_exact_size(Vec2::new(18.0, resp.rect.height()), arrow_sense);
        if enabled && ar.hovered() {
            ui.painter().rect_filled(arrow_rect, 4.0, pal.hover);
        }
        let chevron_r = Rect::from_center_size(
            arrow_rect.center() - Vec2::new(0.0, 4.0),
            Vec2::splat(12.0),
        );
        let chevron_col = if enabled {
            pal.text_muted
        } else {
            pal.text_dim
        };
        rustudio_engine::ti::paint(ui.painter(), chevron_r, "chevron-down", chevron_col);
        ui.add_space(2.0);

        if !enabled {
            let tip = format!("{label}: select where it goes first");
            resp.on_hover_text(tip.as_str());
            ar.on_hover_text(tip);
            return;
        }

        if resp
            .on_hover_text(format!("Insert {primary_class}"))
            .clicked()
        {
            *act = Some(format!("class:{primary_class}"));
        }

        let ar = ar.on_hover_text(format!("More {label} classes…"));
        egui::Popup::menu(&ar)
            .id(egui::Id::new(("class_split_menu", id)))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(156.0);
                for c in variants {
                    let (row_r, row_resp) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width().max(156.0), 28.0),
                        Sense::click(),
                    );
                    if row_resp.hovered() {
                        ui.painter().rect_filled(row_r, 4.0, pal.hover);
                    }
                    let icon_r = Rect::from_center_size(
                        egui::Pos2::new(row_r.left() + 14.0, row_r.center().y),
                        Vec2::splat(16.0),
                    );
                    ui.scope_builder(egui::UiBuilder::new().max_rect(icon_r), |ui| {
                        crate::icons::class_icon(ui, c, 16.0);
                    });
                    ui.painter().text(
                        egui::Pos2::new(row_r.left() + 28.0, row_r.center().y),
                        egui::Align2::LEFT_CENTER,
                        *c,
                        egui::FontId::proportional(13.0),
                        pal.text,
                    );
                    if row_resp.clicked() {
                        *act = Some(format!("class:{c}"));
                        ui.close();
                    }
                }
            });
    }

    /// A ribbon button whose drop-down inserts one of `classes` into the selection.
    fn class_menu_button(&mut self, ui: &mut egui::Ui, icon: &str, label: &str, action: &str, classes: &[&str], act: &mut Option<String>) {
        let pal = theme::current();
        let (enabled, _) = self.action_state(action);
        let font = egui::FontId::proportional(11.5);
        let tw = ui.fonts_mut(|f| f.layout_no_wrap(label.into(), font.clone(), pal.text).size().x);
        let chev_w = 14.0;
        let w = (tw + 10.0 + chev_w).max(58.0);
        let sense = if enabled { Sense::click() } else { Sense::hover() };
        let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 50.0), sense);
        let p = ui.painter();
        if enabled && resp.hovered() {
            p.rect_filled(r, 6.0, pal.hover);
        }
        let content_cx = r.left() + (r.width() - chev_w) * 0.5;
        let icon_r = Rect::from_center_size(egui::pos2(content_cx, r.center().y - 8.0), Vec2::splat(24.0));
        let icon_color = ribbon_icon_color(icon, &pal);
        let icon_color = if enabled { icon_color } else { icon_color.gamma_multiply(0.55) };
        rustudio_engine::ti::paint(p, icon_r, icon, icon_color);
        let text_col = if enabled { pal.text } else { pal.text_dim };
        p.text(egui::pos2(content_cx, r.max.y - 7.0), egui::Align2::CENTER_CENTER, label, font, text_col);
        let chev_col = if enabled { pal.text_muted } else { pal.text_dim };
        let chev = Rect::from_center_size(egui::pos2(r.right() - chev_w * 0.5, r.center().y - 4.0), Vec2::splat(11.0));
        rustudio_engine::ti::paint(p, chev, "chevron-down", chev_col);
        if !enabled {
            resp.on_hover_text(format!("{label}: select where it goes first"));
            return;
        }
        egui::Popup::menu(&resp)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(156.0);
                for c in classes {
                    let (row_r, row_resp) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width().max(156.0), 28.0),
                        Sense::click(),
                    );
                    if row_resp.hovered() {
                        ui.painter().rect_filled(row_r, 4.0, pal.hover);
                    }
                    let icon_r = Rect::from_center_size(
                        egui::Pos2::new(row_r.left() + 14.0, row_r.center().y),
                        Vec2::splat(16.0),
                    );
                    ui.scope_builder(egui::UiBuilder::new().max_rect(icon_r), |ui| {
                        crate::icons::class_icon(ui, c, 16.0);
                    });
                    ui.painter().text(
                        egui::Pos2::new(row_r.left() + 28.0, row_r.center().y),
                        egui::Align2::LEFT_CENTER,
                        *c,
                        egui::FontId::proportional(13.0),
                        pal.text,
                    );
                    if row_resp.clicked() {
                        *act = Some(format!("class:{c}"));
                        ui.close();
                    }
                }
            });
    }

    /// Part: inserts a block; the arrow beside it lists the shapes (Studio).
    fn part_button(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        let enabled = self.action_state("part").0;
        let resp = ribbon_button(ui, "cube", "Part", false, enabled);
        self.ui_rects.insert("insert.part", resp.rect);
        self.hud.toolbar_buttons += 1;
        let arrow = Rect::from_min_size(resp.rect.right_top() + Vec2::new(-13.0, 18.0), Vec2::splat(12.0));
        rustudio_engine::ti::paint(ui.painter(), arrow, "chevron-down", theme::current().text_muted);
        let ar = ui.interact(arrow, egui::Id::new("part_arrow"), Sense::click());
        if enabled && resp.clicked() && !ar.hovered() {
            *act = Some("part".into());
        }
        egui::Popup::menu(&ar).show(|ui| {
            for (label, a) in [
                ("Block", "part_block"),
                ("Sphere", "part_sphere"),
                ("Wedge", "part_wedge"),
                ("Corner Wedge", "part_corner"),
                ("Cylinder", "part_cylinder"),
            ] {
                if ui.button(label).clicked() {
                    *act = Some(a.into());
                    ui.close();
                }
            }
        });
    }

    /// The dragger settings drop-down, labelled with the movement mode
    /// (Studio's "Geometric ▾"): Dragger modes Geometric | Physical
    /// (DraggerService.DraggerMovementMode), Collisions (plugin.CollisionEnabled),
    /// Join Surfaces (plugin:GetJoinMode()), then Snap: Use Bounding Boxes
    /// (DraggerService.UseBoundingBoxes) and Snap to Parts (PartSnapEnabled).
    fn movement_mode_button(&mut self, ui: &mut egui::Ui) {
        let mode = if self.physical_drag { "Physical" } else { "Geometric" };
        let resp = ribbon_button(ui, if self.physical_drag { "atom-2" } else { "geometry" }, mode, false, true);
        self.ui_rects.insert("model.geometric", resp.rect);
        let arrow = Rect::from_min_size(resp.rect.right_top() + Vec2::new(-13.0, 18.0), Vec2::splat(12.0));
        rustudio_engine::ti::paint(ui.painter(), arrow, "chevron-down", theme::current().text_muted);
        let resp = resp.on_hover_text("Dragger settings: movement mode, collisions, joins and snapping");
        egui::Popup::menu(&resp)
            .id(egui::Id::new(DRAGGER_MENU_ID))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| self.dragger_menu(ui));
    }

    fn dragger_menu(&mut self, ui: &mut egui::Ui) {
        let pal = theme::current();
        ui.set_width(186.0);
        ui.spacing_mut().item_spacing.y = 6.0;
        let head = |ui: &mut egui::Ui, t: &str| {
            ui.label(egui::RichText::new(t).size(12.5).color(pal.text));
        };
        ui.add_space(2.0);
        head(ui, "Dragger modes");
        // Segmented Geometric | Physical toggle.
        let (r, _) = ui.allocate_exact_size(Vec2::new(186.0, 26.0), Sense::hover());
        ui.painter().rect_filled(r, 6.0, pal.input_bg);
        ui.painter().rect_stroke(r, 6.0, egui::Stroke::new(1.0, pal.border), egui::StrokeKind::Inside);
        for (i, (label, physical)) in [("Geometric", false), ("Physical", true)].into_iter().enumerate() {
            let half = Rect::from_min_size(r.min + Vec2::new(i as f32 * r.width() / 2.0, 0.0), Vec2::new(r.width() / 2.0, r.height()));
            let resp = ui.interact(half, egui::Id::new(("dragger_mode", i)), Sense::click());
            self.ui_rects.insert(if physical { "dragger.physical" } else { "dragger.geometric" }, half);
            let on = self.physical_drag == physical;
            if on {
                ui.painter().rect_filled(half.shrink(2.0), 4.0, pal.tab_active);
                ui.painter().rect_stroke(half.shrink(2.0), 4.0, egui::Stroke::new(1.0, pal.border), egui::StrokeKind::Inside);
            } else if resp.hovered() {
                ui.painter().rect_filled(half.shrink(2.0), 4.0, pal.hover);
            }
            ui.painter().text(half.center(), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(13.0),
                if on { pal.text } else { pal.text_muted });
            if resp.clicked() {
                self.physical_drag = physical;
            }
        }
        ui.add_space(2.0);
        let r = ui.checkbox(&mut self.collisions, "Collisions")
            .on_hover_text("Physical drags and handle moves / scales stop where parts would overlap");
        self.ui_rects.insert("dragger.collisions", r.rect);
        let r = ui.checkbox(&mut self.join_surfaces, "Join Surfaces")
            .on_hover_text("Dropped parts are welded to the parts they touch");
        self.ui_rects.insert("dragger.join", r.rect);
        ui.add_space(2.0);
        head(ui, "Snap");
        let r = ui.checkbox(&mut self.use_bounding_boxes, "Use Bounding Boxes")
            .on_hover_text("Drop onto the bounding box of the part under the mouse instead of its shape");
        self.ui_rects.insert("dragger.bbox", r.rect);
        let r = ui.checkbox(&mut self.part_snap, "Snap to Parts")
            .on_hover_text("Snap the dragged selection's edges and centre to the target's (Shift+C)");
        self.ui_rects.insert("dragger.part_snap", r.rect);
        ui.add_space(2.0);
    }

    /// Studio's snap controls: a check box and an increment for moves, then
    /// for rotations. Studio turns a snap on when its increment is changed to
    /// more than zero.
    fn snap_widget(&mut self, ui: &mut egui::Ui) {
        ui.vertical(|ui| {
            ui.add_space(6.0);
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.game.snap_move, "").on_hover_text("Snap moves to the grid");
                let (r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                rustudio_engine::ti::paint(ui.painter(), r, "arrows-move", theme::current().text_muted);
                let dv = egui::DragValue::new(&mut self.game.move_inc).range(0.01..=512.0).speed(0.1).suffix(" studs");
                if ui.add(dv).changed() && self.game.move_inc > 0.0 {
                    self.game.snap_move = true;
                }
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.game.snap_rotate, "").on_hover_text("Snap rotation");
                let (r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                rustudio_engine::ti::paint(ui.painter(), r, "rotate", theme::current().text_muted);
                let dv = egui::DragValue::new(&mut self.game.rotate_inc).range(0.1..=180.0).speed(0.5).suffix("°");
                if ui.add(dv).changed() && self.game.rotate_inc > 0.0 {
                    self.game.snap_rotate = true;
                }
            });
        });
    }

    // ── Collapsible Floating Viewport Toolbar Palette ─────────────────────────

    fn rail_divider(ui: &mut egui::Ui) {
        let pal = theme::current();
        let (r, _) = ui.allocate_exact_size(Vec2::new(34.0, 5.0), Sense::hover());
        ui.painter().hline(
            (r.min.x + 4.0)..=(r.max.x - 4.0),
            r.center().y,
            egui::Stroke::new(1.0, pal.divider),
        );
    }

    fn rail_content_height(icons: usize, dividers: usize) -> f32 {
        let total = icons + dividers;
        icons as f32 * 34.0 + dividers as f32 * 5.0 + total.saturating_sub(1) as f32 * 4.0
    }

    fn snap_rail_max_height(avail_inner_h: f32) -> f32 {
        const ROW_STEP: f32 = 34.0 + 4.0;
        let full_rows = ((avail_inner_h + 4.0) / ROW_STEP).floor().max(1.0);
        (full_rows * ROW_STEP - 4.0).max(34.0)
    }

    fn rail_icon_btn(
        &mut self,
        ui: &mut egui::Ui,
        fallback_icon: &str,
        plugin_icon: Option<&str>,
        label: &str,
        active: bool,
        enabled: bool,
        tint_override: Option<Color32>,
    ) -> egui::Response {
        let pal = theme::current();
        let sense = if enabled { Sense::click() } else { Sense::hover() };
        let (r, resp) = ui.allocate_exact_size(Vec2::splat(34.0), sense);
        let ctx = ui.ctx().clone();
        let p = ui.painter().clone();
        let pill_r = r.shrink(1.0);
        if active {
            p.rect_filled(pill_r, 6.0, pal.tab_active);
            p.rect_stroke(pill_r, 6.0, egui::Stroke::new(1.2, pal.accent), egui::StrokeKind::Inside);
        } else if enabled && resp.hovered() {
            p.rect_filled(pill_r, 6.0, pal.hover);
        }
        let icon_r = Rect::from_center_size(r.center(), Vec2::splat(20.0));
        let tint = if enabled { Color32::WHITE } else { Color32::WHITE.gamma_multiply(0.45) };
        let painted = plugin_icon.is_some_and(|uri| self.paint_builtin_icon(&ctx, &p, icon_r, uri, tint));
        if !painted {
            let base_col = tint_override.unwrap_or_else(|| ribbon_icon_color(fallback_icon, &pal));
            let col = if enabled { base_col } else { base_col.gamma_multiply(0.45) };
            rustudio_engine::ti::paint(&p, icon_r, fallback_icon, col);
        }
        if enabled {
            resp.on_hover_text(label)
        } else {
            resp.on_hover_text(format!("{label}: unavailable"))
        }
    }

    fn rail_action(
        &mut self,
        ui: &mut egui::Ui,
        icon: &str,
        label: &str,
        action: &str,
        active: bool,
        act: &mut Option<String>,
    ) -> egui::Response {
        let (enabled, _) = self.action_state(action);
        let plugin_icon = self.action_plugin_icon(action);
        let resp = self.rail_icon_btn(ui, icon, plugin_icon.as_deref(), label, active, enabled, None);
        if enabled && resp.clicked() {
            *act = Some(action.to_string());
        }
        resp
    }

    fn rail_class_menu(
        &mut self,
        ui: &mut egui::Ui,
        icon: &str,
        label: &str,
        action: &str,
        classes: &[&str],
        act: &mut Option<String>,
    ) {
        let pal = theme::current();
        let (enabled, _) = self.action_state(action);
        let resp = self.rail_icon_btn(ui, icon, None, label, false, enabled, None);
        let dot = Rect::from_min_size(resp.rect.right_bottom() - Vec2::new(8.0, 8.0), Vec2::splat(7.0));
        rustudio_engine::ti::paint(
            ui.painter(),
            dot,
            "chevron-down",
            if enabled { pal.text_muted } else { pal.text_dim },
        );
        if !enabled {
            return;
        }
        egui::Popup::menu(&resp)
            .id(egui::Id::new(("collapsed_class_menu", action)))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(156.0);
                for c in classes {
                    let (row_r, row_resp) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width().max(156.0), 28.0),
                        Sense::click(),
                    );
                    if row_resp.hovered() {
                        ui.painter().rect_filled(row_r, 4.0, pal.hover);
                    }
                    let icon_r = Rect::from_center_size(
                        egui::Pos2::new(row_r.left() + 14.0, row_r.center().y),
                        Vec2::splat(16.0),
                    );
                    ui.scope_builder(egui::UiBuilder::new().max_rect(icon_r), |ui| {
                        crate::icons::class_icon(ui, c, 16.0);
                    });
                    ui.painter().text(
                        egui::Pos2::new(row_r.left() + 28.0, row_r.center().y),
                        egui::Align2::LEFT_CENTER,
                        *c,
                        egui::FontId::proportional(13.0),
                        pal.text,
                    );
                    if row_resp.clicked() {
                        *act = Some(format!("class:{c}"));
                        ui.close();
                    }
                }
            });
    }

    fn rail_transform_tools(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        let roblox_draggers = self
            .builtin_tools
            .use_roblox(rustudio_core::rustudio_settings::BuiltinTool::Draggers);
        for (icon, label, a, tool) in [
            ("pointer", "Select", "tool_select", Tool::Select),
            ("arrows-move", "Move", "tool_move", Tool::Move),
            ("resize", "Scale", "tool_scale", Tool::Scale),
            ("rotate-clockwise-2", "Rotate", "tool_rotate", Tool::Rotate),
        ] {
            let on = if roblox_draggers {
                self.action_state(a).1 == Some(true)
            } else {
                self.tool == tool
            };
            let resp = self.rail_action(ui, icon, label, a, on, act);
            self.ui_rects.insert(tool_key(tool), resp.rect);
        }
        self.rail_action(ui, "transform", "Transform", "transform", self.tool == Tool::Transform, act);

        // Movement mode popup (Geometric / Physical + Collisions / Join / Snap).
        let mode_icon = if self.physical_drag { "atom-2" } else { "geometry" };
        let mode_label = if self.physical_drag { "Physical Dragger" } else { "Geometric Dragger" };
        let mode_resp = self.rail_icon_btn(ui, mode_icon, None, mode_label, self.physical_drag, true, None);
        egui::Popup::menu(&mode_resp)
            .id(egui::Id::new("collapsed_dragger_menu"))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| self.dragger_menu(ui));

        // Snap increments popup.
        let snap_on = self.game.snap_move || self.game.snap_rotate;
        let snap_resp = self.rail_icon_btn(ui, "magnet", None, "Grid & Rotation Snap", snap_on, true, None);
        egui::Popup::menu(&snap_resp)
            .id(egui::Id::new("collapsed_snap_menu"))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(172.0);
                self.snap_widget(ui);
            });
    }

    fn rail_import_button(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        let active = self.builtin_tools.plugins_enabled && self.action_state("import_3d").1 == Some(true);
        let plugin_icon = if self.builtin_tools.plugins_enabled {
            self.action_plugin_icon("import_3d")
        } else {
            None
        };
        let resp = self.rail_icon_btn(ui, "file-import", plugin_icon.as_deref(), "Import", active, true, None);
        egui::Popup::menu(&resp)
            .id(egui::Id::new("collapsed_import_menu"))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                for (label, a) in [
                    ("Import 3D… (Ctrl+M)", "import_3d"),
                    ("Import Roblox Model…", "import_model"),
                ] {
                    if ui.button(label).clicked() {
                        *act = Some(a.into());
                        ui.close();
                    }
                }
                ui.separator();
                for (label, a) in [
                    ("Import Animation…", "import_animation"),
                    ("Import Image…", "import_image"),
                    ("Import Audio…", "import_audio"),
                    ("Import Script…", "import_script"),
                ] {
                    if ui.button(label).clicked() {
                        *act = Some(a.into());
                        ui.close();
                    }
                }
            });
    }

    fn rail_part_button(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        let enabled = self.action_state("part").0;
        let resp = self.rail_icon_btn(ui, "cube", None, "Insert Part", false, enabled, None);
        if !enabled {
            return;
        }
        egui::Popup::menu(&resp)
            .id(egui::Id::new("collapsed_part_menu"))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                for (label, a) in [
                    ("Block", "part_block"),
                    ("Sphere", "part_sphere"),
                    ("Wedge", "part_wedge"),
                    ("Corner Wedge", "part_corner"),
                    ("Cylinder", "part_cylinder"),
                ] {
                    if ui.button(label).clicked() {
                        *act = Some(a.into());
                        ui.close();
                    }
                }
            });
    }

    fn rail_color_button(&mut self, ui: &mut egui::Ui, vp_rect: Rect) {
        let (enabled, _) = self.action_state("color");
        let resp = self.rail_icon_btn(
            ui,
            "color-swatch",
            None,
            "Color",
            self.props.ribbon_brick.is_some(),
            enabled,
            None,
        );
        if enabled && resp.clicked() && self.props.ribbon_brick.is_none() {
            self.props.ribbon_brick = Some(crate::color_editors::BrickPopup {
                prop: "BrickColor".into(),
                origin: egui::pos2((resp.rect.left() - 220.0).max(vp_rect.min.x + 8.0), resp.rect.top()),
                opened_frame: self.game.frame_no,
                hovered: None,
            });
        }
    }

    fn rail_constraint_button(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        let (enabled, active) = self.action_state("constraint");
        let resp = self.rail_icon_btn(ui, "link", None, "Constraint", active == Some(true), enabled, None);
        if !enabled {
            return;
        }
        const CONSTRAINTS: &[(&str, &str)] = &[
            ("WeldConstraint", "Weld"),
            ("HingeConstraint", "Hinge"),
            ("SpringConstraint", "Spring"),
            ("RopeConstraint", "Rope"),
            ("RodConstraint", "Rod"),
            ("BallSocketConstraint", "Ball in Socket"),
            ("PrismaticConstraint", "Prismatic"),
            ("CylindricalConstraint", "Cylindrical"),
            ("RigidConstraint", "Rigid"),
            ("AlignPosition", "Align Position"),
            ("AlignOrientation", "Align Orientation"),
            ("LinearVelocity", "Linear Velocity"),
            ("AngularVelocity", "Angular Velocity"),
            ("VectorForce", "Vector Force"),
            ("NoCollisionConstraint", "No Collision"),
        ];
        egui::Popup::menu(&resp)
            .id(egui::Id::new("collapsed_constraint_menu"))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(164.0);
                for &(cls, label) in CONSTRAINTS {
                    if ui.selectable_label(false, label).clicked() {
                        *act = Some(format!("constraint:{cls}"));
                        ui.close();
                    }
                }
            });
    }

    fn rail_ui_anchor_button(&mut self, ui: &mut egui::Ui) {
        let edit = self.game.play.is_none();
        let selected = self.selected_gui_objects();
        let has_gui = edit && !selected.is_empty();
        let resp = self.rail_icon_btn(ui, "layout-grid", None, "UI Anchor & Alignment", false, edit, None);
        if !edit {
            return;
        }
        let mut chosen: Option<(Option<(f32, f32)>, bool, bool)> = None;
        egui::Popup::menu(&resp)
            .id(egui::Id::new("collapsed_ui_anchor_menu"))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_width(168.0);
                ui.add_enabled_ui(has_gui, |ui| {
                    for (label, ax, ay) in [
                        ("Top-Left (0, 0)", 0.0, 0.0),
                        ("Center (0.5, 0.5)", 0.5, 0.5),
                        ("Bottom-Right (1, 1)", 1.0, 1.0),
                    ] {
                        if ui.button(label).clicked() {
                            chosen = Some((Some((ax, ay)), false, false));
                            ui.close();
                        }
                    }
                    ui.separator();
                    if ui.button("Center in Parent").clicked() {
                        chosen = Some((None, true, false));
                        ui.close();
                    }
                    if ui.button("Fill Parent").clicked() {
                        chosen = Some((None, false, true));
                        ui.close();
                    }
                });
            });
        if let Some((anchor, center, fill)) = chosen {
            if let Some((ax, ay)) = anchor {
                self.set_gui_anchor_point(ax, ay);
            } else if center {
                self.center_gui_in_parent();
            } else if fill {
                self.fill_gui_parent();
            }
        }
    }

    /// Floating viewport icon palette rendered when `self.ui.ribbon_collapsed` is true:
    /// - Top-left `[Icon] <ActiveTab> ▾` dropdown + Expand, Undo, Redo bar
    /// - Left Vertical Icon Rail (clamped above `joystick_zone`)
    /// - Right Vertical Icon Rail (below ViewCube when `has_view_selector`)
    /// - Bottom-Center Quick Pill (`Duplicate`, `Delete`, `Focus`, `Anchor`, `Lock`)
    ///
    /// Returns all painted overlay rects for hit-testing and touch-zone protection.
    pub fn collapsed_viewport_toolbar(
        &mut self,
        ctx: &egui::Context,
        rect: egui::Rect,
        joystick_zone: Option<egui::Rect>,
        has_view_selector: bool,
    ) -> Vec<egui::Rect> {
        let mut rects = Vec::with_capacity(5);
        if rect.width() < 120.0 || rect.height() < 90.0 {
            return rects;
        }
        let pal = theme::current();
        let bg = Color32::from_rgba_unmultiplied(
            pal.panel.r(),
            pal.panel.g(),
            pal.panel.b(),
            if pal.is_light { 232 } else { 218 },
        );
        let pill_frame = egui::Frame::new()
            .fill(bg)
            .stroke(egui::Stroke::new(1.0, pal.border))
            .corner_radius(egui::CornerRadius::same(7))
            .inner_margin(egui::Margin::same(4));

        if self.ui.tab != RibbonTab::Plugins {
            self.plugins_tab_hidden();
        }

        let mut act: Option<String> = None;
        let mut do_focus = false;

        // ── 1. Top-Left `[Icon] <ActiveTab> ▾` Mode-Switcher Pill ─────────────
        let top_bar_pos = egui::pos2(rect.min.x + 8.0, rect.min.y + 8.0);
        let top_bar_resp = egui::Area::new(egui::Id::new("collapsed_vp_top_bar"))
            .order(egui::Order::Background)
            .fixed_pos(top_bar_pos)
            .show(ctx, |ui| {
                pill_frame
                    .inner_margin(egui::Margin::symmetric(6, 4))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(4.0, 0.0);

                            // Mode/Tab dropdown pill: `[Icon] <ActiveTab> ▾`
                            let cur_tab = self.ui.tab;
                            let font = egui::FontId::proportional(13.0);
                            let label_w = ui.fonts_mut(|f| {
                                f.layout_no_wrap(cur_tab.label().into(), font.clone(), pal.text).size().x
                            });
                            let dd_w = (18.0 + 6.0 + label_w + 6.0 + 14.0 + 12.0).max(96.0);
                            let (dd_r, dd_resp) = ui.allocate_exact_size(Vec2::new(dd_w, 30.0), Sense::click());
                            let dd_bg = if dd_resp.hovered() { pal.hover } else { pal.pill_bg };
                            ui.painter().rect_filled(dd_r, 6.0, dd_bg);
                            ui.painter().rect_stroke(
                                dd_r,
                                6.0,
                                egui::Stroke::new(1.0, pal.border_strong),
                                egui::StrokeKind::Inside,
                            );
                            let icon_r = Rect::from_center_size(
                                egui::pos2(dd_r.left() + 15.0, dd_r.center().y),
                                Vec2::splat(16.0),
                            );
                            rustudio_engine::ti::paint(
                                ui.painter(),
                                icon_r,
                                cur_tab.icon(),
                                ribbon_icon_color(cur_tab.icon(), &pal),
                            );
                            ui.painter().text(
                                egui::pos2(dd_r.left() + 28.0, dd_r.center().y),
                                egui::Align2::LEFT_CENTER,
                                cur_tab.label(),
                                font.clone(),
                                pal.text,
                            );
                            let chev_r = Rect::from_center_size(
                                egui::pos2(dd_r.right() - 12.0, dd_r.center().y),
                                Vec2::splat(12.0),
                            );
                            rustudio_engine::ti::paint(ui.painter(), chev_r, "chevron-down", pal.text_muted);

                            egui::Popup::menu(&dd_resp)
                                .id(egui::Id::new("collapsed_vp_tab_menu"))
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                .show(|ui| {
                                    ui.set_min_width(142.0);
                                    for t in RibbonTab::ALL {
                                        let active = self.ui.tab == t;
                                        let (row_r, row_resp) = ui.allocate_exact_size(
                                            Vec2::new(ui.available_width().max(142.0), 30.0),
                                            Sense::click(),
                                        );
                                        if active {
                                            ui.painter().rect_filled(row_r, 5.0, pal.tab_active);
                                            ui.painter().rect_stroke(
                                                row_r,
                                                5.0,
                                                egui::Stroke::new(1.0, pal.accent),
                                                egui::StrokeKind::Inside,
                                            );
                                        } else if row_resp.hovered() {
                                            ui.painter().rect_filled(row_r, 5.0, pal.hover);
                                        }
                                        let ir = Rect::from_center_size(
                                            egui::pos2(row_r.left() + 15.0, row_r.center().y),
                                            Vec2::splat(16.0),
                                        );
                                        rustudio_engine::ti::paint(
                                            ui.painter(),
                                            ir,
                                            t.icon(),
                                            ribbon_icon_color(t.icon(), &pal),
                                        );
                                        ui.painter().text(
                                            egui::pos2(row_r.left() + 30.0, row_r.center().y),
                                            egui::Align2::LEFT_CENTER,
                                            t.label(),
                                            egui::FontId::proportional(13.0),
                                            if active { pal.text } else { pal.text_muted },
                                        );
                                        if row_resp.clicked() {
                                            self.ui.tab = t;
                                            ui.close();
                                        }
                                    }
                                });

                        });
                    });
            });
        let top_bar_rect = top_bar_resp.response.rect;
        rects.push(top_bar_rect);

        // ── 2. Left Vertical Icon Rail (clamped above joystick_zone) ──────────
        let left_top = top_bar_rect.max.y + 8.0;
        let left_bottom_limit = joystick_zone
            .map(|jr| jr.min.y - 8.0)
            .unwrap_or(rect.max.y - 8.0)
            .min(rect.max.y - 8.0);
        let left_max_h = (left_bottom_limit - left_top).max(0.0);
        if left_max_h >= 44.0 {
            let (left_icons, left_dividers) = match self.ui.tab {
                RibbonTab::Home | RibbonTab::Model | RibbonTab::Avatar | RibbonTab::Plugins => (7, 0),
                RibbonTab::Ui => (4, 0),
                RibbonTab::Script => (2, 0),
            };
            let left_avail_inner = (left_max_h - 8.0).max(34.0);
            let left_needs_scroll =
                Self::rail_content_height(left_icons, left_dividers) > left_avail_inner + 0.5;
            let left_resp = egui::Area::new(egui::Id::new("collapsed_vp_left_rail"))
                .order(egui::Order::Background)
                .fixed_pos(egui::pos2(rect.min.x + 8.0, left_top))
                .show(ctx, |ui| {
                    pill_frame.show(ui, |ui| {
                        let paint_left = |ui: &mut egui::Ui, ed: &mut Editor, a: &mut Option<String>| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(0.0, 4.0);
                                match ed.ui.tab {
                                        RibbonTab::Home
                                        | RibbonTab::Model
                                        | RibbonTab::Avatar
                                        | RibbonTab::Plugins => {
                                            ed.rail_transform_tools(ui, a);
                                        }
                                        RibbonTab::Ui => {
                                            let ap = ["UICorner", "UIStroke", "UIShadow", "UIGradient", "UIPadding", "UIScale", "UIBlur"];
                                            ed.rail_class_menu(ui, "border-corner-rounded", "Appearance", "ui_appearance", &ap, a);
                                            let la = ["UIListLayout", "UIGridLayout", "UIPageLayout", "UITableLayout", "UIFlexItem"];
                                            ed.rail_class_menu(ui, "layout-list", "Layout", "ui_layout", &la, a);
                                            let co = ["UIAspectRatioConstraint", "UISizeConstraint", "UITextSizeConstraint"];
                                            ed.rail_class_menu(ui, "aspect-ratio", "Constraint", "ui_constraint", &co, a);
                                            let st = ["StyleSheet", "StyleRule", "StyleLink", "StyleDerive", "StyleQuery"];
                                            ed.rail_class_menu(ui, "palette", "Styling", "ui_styling", &st, a);
                                        }
                                        RibbonTab::Script => {
                                            ed.rail_action(ui, "chevron-left", "Back", "script_back", false, a);
                                            ed.rail_action(ui, "chevron-right", "Forward", "script_fwd", false, a);
                                        }
                                }
                            });
                        };
                        if left_needs_scroll {
                            egui::ScrollArea::vertical()
                                .id_salt(("collapsed_left_rail_scroll", self.ui.tab as u8))
                                .max_height(Self::snap_rail_max_height(left_avail_inner))
                                .auto_shrink([true, false])
                                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                                .show(ui, |ui| {
                                    paint_left(ui, self, &mut act);
                                });
                        } else {
                            paint_left(ui, self, &mut act);
                        }
                    });
                });
            rects.push(left_resp.response.rect);
        }

        // ── 2b. Floating Plugins Strip when `Plugins` tab is selected ─────────
        if self.ui.tab == RibbonTab::Plugins {
            let strip_left = top_bar_rect.max.x + 8.0;
            let strip_right = if has_view_selector {
                rect.max.x - 108.0
            } else {
                rect.max.x - 56.0
            };
            let strip_w = (strip_right - strip_left).max(0.0);
            if strip_w >= 80.0 {
                let p_resp = egui::Area::new(egui::Id::new("collapsed_vp_plugins_strip"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(egui::pos2(strip_left, rect.min.y + 8.0))
                    .show(ctx, |ui| {
                        pill_frame.show(ui, |ui| {
                            ui.set_max_width(strip_w.min(520.0));
                            self.plugins_ribbon(ui);
                        });
                    });
                rects.push(p_resp.response.rect);
            }
        }

        // ── 3. Right Vertical Icon Rail (below ViewCube if present) ───────────
        let right_top = if has_view_selector {
            rect.min.y + 108.0
        } else {
            rect.min.y + 8.0
        };
        let right_max_h = (rect.max.y - 8.0 - right_top).max(0.0);
        if right_max_h >= 44.0 {
            let (right_icons, right_dividers) = match self.ui.tab {
                RibbonTab::Home => (8, 1),
                RibbonTab::Model => (11, 2),
                RibbonTab::Avatar => (5, 0),
                RibbonTab::Ui => (4, 1),
                RibbonTab::Script => (7, 1),
                RibbonTab::Plugins => (3, 0),
            };
            let right_avail_inner = (right_max_h - 8.0).max(34.0);
            let right_needs_scroll =
                Self::rail_content_height(right_icons, right_dividers) > right_avail_inner + 0.5;
            let right_resp = egui::Area::new(egui::Id::new("collapsed_vp_right_rail"))
                .order(egui::Order::Background)
                .pivot(egui::Align2::RIGHT_TOP)
                .fixed_pos(egui::pos2(rect.max.x - 8.0, right_top))
                .show(ctx, |ui| {
                    pill_frame.show(ui, |ui| {
                        let paint_right = |ui: &mut egui::Ui, ed: &mut Editor, a: &mut Option<String>| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(0.0, 4.0);
                                match ed.ui.tab {
                                        RibbonTab::Home => {
                                            let mat_on = ed.action_state("material").1 == Some(true);
                                            ed.rail_action(ui, "palette", "Material", "material", mat_on, a);
                                            ed.rail_color_button(ui, rect);
                                            let lock = ed.action_state("lock").1 == Some(true);
                                            ed.rail_action(ui, "lock", "Lock", "lock", lock, a);
                                            let anchored = ed.action_state("anchor").1 == Some(true);
                                            ed.rail_action(ui, "anchor", "Anchor", "anchor", anchored, a);
                                            Self::rail_divider(ui);
                                            let e = ed.ui.panels_open.contains("Explorer");
                                            ed.rail_action(ui, "list-tree", "Explorer", "panel_explorer", e, a);
                                            let p = ed.ui.panels_open.contains("Properties");
                                            ed.rail_action(ui, "list-details", "Properties", "panel_properties", p, a);
                                            let tb_on = ed.action_state("toolbox").1 == Some(true);
                                            ed.rail_action(ui, "tools", "Toolbox", "toolbox", tb_on, a);
                                            ed.rail_action(ui, "folders", "Assets", "asset_manager", false, a);
                                        }
                                        RibbonTab::Model => {
                                            let mat_on = ed.action_state("material").1 == Some(true);
                                            ed.rail_action(ui, "palette", "Material", "material", mat_on, a);
                                            ed.rail_color_button(ui, rect);
                                            let tex = ["Texture", "Decal", "SurfaceAppearance"];
                                            ed.rail_class_menu(ui, "photo", "Texture", "texture_tool", &tex, a);
                                            ed.rail_action(ui, "box-multiple", "Group", "group", false, a);
                                            let lock = ed.action_state("lock").1 == Some(true);
                                            ed.rail_action(ui, "lock", "Lock", "lock", lock, a);
                                            let anchored = ed.action_state("anchor").1 == Some(true);
                                            ed.rail_action(ui, "anchor", "Anchor", "anchor", anchored, a);
                                            Self::rail_divider(ui);
                                            ed.rail_action(ui, "layers-union", "Union", "csg_union", false, a);
                                            ed.rail_action(ui, "layers-subtract", "Negate", "csg_negate", false, a);
                                            ed.rail_action(ui, "layers-intersect", "Intersect", "csg_intersect", false, a);
                                            ed.rail_action(ui, "layers-off", "Separate", "csg_separate", false, a);
                                            Self::rail_divider(ui);
                                            let align_on = ed.action_state("align").1 == Some(true);
                                            ed.rail_action(ui, "layout-align-center", "Align", "align", align_on, a);
                                        }
                                        RibbonTab::Avatar => {
                                            let clip_on = ed.action_state("clip_editor").1 == Some(true);
                                            ed.rail_action(ui, "movie", "Clip Editor", "clip_editor", clip_on, a);
                                            let graph_on = ed.action_state("graph_editor").1 == Some(true);
                                            ed.rail_action(ui, "chart-line", "Graph Editor", "graph_editor", graph_on, a);
                                            let ruanim_on = ed.action_state("ru_animator").1 == Some(true);
                                            ed.rail_action(ui, "sparkles", "RuANIMATOR", "ru_animator", ruanim_on, a);
                                            let sb_on = ed.action_state("smart_bones").1 == Some(true);
                                            ed.rail_action(ui, "link", "Smart Bones", "smart_bones", sb_on, a);
                                            let att_on = ed.action_state("attach_part").1 == Some(true);
                                            ed.rail_action(ui, "link-plus", "Attach Part", "attach_part", att_on, a);
                                        }
                                        RibbonTab::Ui => {
                                            ed.rail_ui_anchor_button(ui);
                                            let style_on = ed.action_state("style_editor").1 == Some(true);
                                            ed.rail_action(ui, "brush", "Style Editor", "style_editor", style_on, a);
                                            Self::rail_divider(ui);
                                            let e = ed.ui.panels_open.contains("Explorer");
                                            ed.rail_action(ui, "list-tree", "Explorer", "panel_explorer", e, a);
                                            let p = ed.ui.panels_open.contains("Properties");
                                            ed.rail_action(ui, "list-details", "Properties", "panel_properties", p, a);
                                        }
                                        RibbonTab::Script => {
                                            ed.rail_action(ui, "terminal-2", "Command Bar", "command_bar", false, a);
                                            let o = ed.ui.panels_open.contains("Output");
                                            ed.rail_action(ui, "terminal", "Output", "panel_output", o, a);
                                            Self::rail_divider(ui);
                                            let bp_on = ed.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::Breakpoints);
                                            ed.rail_action(ui, "point", "Breakpoints", "breakpoints", bp_on, a);
                                            let cs_on = ed.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::CallStack);
                                            ed.rail_action(ui, "stack-2", "Call Stack", "call_stack", cs_on, a);
                                            let w_on = ed.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::Watch);
                                            ed.rail_action(ui, "eye", "Watch", "watch", w_on, a);
                                            ed.rail_action(ui, "chart-bar", "Analysis", "script_analysis", false, a);
                                            ed.rail_action(ui, "activity", "Script Activity", "script_activity", false, a);
                                        }
                                        RibbonTab::Plugins => {
                                            let e = ed.ui.panels_open.contains("Explorer");
                                            ed.rail_action(ui, "list-tree", "Explorer", "panel_explorer", e, a);
                                            let p = ed.ui.panels_open.contains("Properties");
                                            ed.rail_action(ui, "list-details", "Properties", "panel_properties", p, a);
                                            let o = ed.ui.panels_open.contains("Output");
                                            ed.rail_action(ui, "terminal", "Output", "panel_output", o, a);
                                        }
                                }
                            });
                        };
                        if right_needs_scroll {
                            egui::ScrollArea::vertical()
                                .id_salt(("collapsed_right_rail_scroll", self.ui.tab as u8))
                                .max_height(Self::snap_rail_max_height(right_avail_inner))
                                .auto_shrink([true, false])
                                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                                .show(ui, |ui| {
                                    paint_right(ui, self, &mut act);
                                });
                        } else {
                            paint_right(ui, self, &mut act);
                        }
                    });
                });
            rects.push(right_resp.response.rect);
        }

        // ── 4. Bottom-Center Quick Pill (when selection is non-empty) ─────────
        if !self.game.doc.selection.is_empty() {
            let est_pill_w = 3.0 * 34.0 + 2.0 * 4.0 + 12.0;
            let right_margin = if right_max_h >= 44.0 { 58.0 } else { 8.0 };
            let max_cx = (rect.max.x - right_margin - est_pill_w * 0.5).max(rect.center().x);
            let mut cx = rect.center().x.min(max_cx);
            if let Some(jr) = joystick_zone {
                let min_cx = jr.max.x + 10.0 + est_pill_w * 0.5;
                if cx < min_cx {
                    cx = min_cx.min(max_cx);
                }
            }
            let pill_resp = egui::Area::new(egui::Id::new("collapsed_vp_quick_pill"))
                .order(egui::Order::Foreground)
                .pivot(egui::Align2::CENTER_BOTTOM)
                .fixed_pos(egui::pos2(cx, rect.max.y - 8.0))
                .show(ctx, |ui| {
                    pill_frame.show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(4.0, 0.0);
                            let a = &mut act;
                            self.rail_action(ui, "copy", "Duplicate (Ctrl+D)", "duplicate", false, a);
                            let del_en = self.action_state("delete").0;
                            if self
                                .rail_icon_btn(ui, "trash", None, "Delete (Del)", false, del_en, Some(pal.danger))
                                .clicked()
                                && del_en
                            {
                                *a = Some("delete".into());
                            }
                            if self
                                .rail_icon_btn(ui, "focus-2", None, "Focus Selection (F)", false, true, Some(pal.accent))
                                .clicked()
                            {
                                do_focus = true;
                            }
                        });
                    });
                });
            rects.push(pill_resp.response.rect);
        }

        self.ribbon_color_popup(ctx);
        if do_focus {
            self.focus_selection();
        }
        if let Some(a) = act {
            self.ui_action(ctx, &a);
            if let Some(class) = a.strip_prefix("class:") {
                if let Some(&r) = self.game.doc.selection.first() {
                    if self.game.doc.class_of(r).as_deref() == Some(class) {
                        apply_gui_visible_defaults(&mut self.game.doc, r, class);
                    }
                }
            }
        }
        rects
    }
}

#[cfg(test)]
mod tests {
    /// Every icon the top row and the ribbon name exists in the bundled set.
    #[test]
    fn icons_exist() {
        let all = include_str!("studio_ribbon.rs");
        // (the code above this test module, not the test's own strings)
        let src = &all[..all.find("#[cfg(test)]").unwrap_or(all.len())];
        let quoted: Vec<&str> = src.split('"').collect();
        let mut missing = Vec::new();
        for w in quoted.windows(2) {
            let calls = ["rb(ui, ", "top_icon(ui, ", "class_menu_button(ui, ", "class_split_button(ui, ", "rb_class(ui, ", "ribbon_button(ui, ", "rail_action(ui, ", "rail_class_menu(ui, ", "rail_icon_btn(ui, "];
            if calls.iter().any(|p| w[0].ends_with(p)) && !rustudio_engine::ti::has(w[1]) {
                missing.push(w[1]);
            }
        }
        for i in ["pointer", "arrows-move", "resize", "rotate-clockwise-2", "user", "chevron-down", "rotate", "check"] {
            if !rustudio_engine::ti::has(i) {
                missing.push(i);
            }
        }
        assert!(missing.is_empty(), "icons not in Tabler: {missing:?}");
    }

    #[test]
    fn ribbon_tab_dropdown_icons_exist() {
        assert_eq!(super::RibbonTab::ALL.len(), 6);
        for tab in super::RibbonTab::ALL {
            assert!(
                rustudio_engine::ti::has(tab.icon()),
                "RibbonTab::{tab:?} icon {:?} missing from Tabler",
                tab.icon()
            );
        }
    }

    #[test]
    fn top_bar_three_zone_partitioning_never_overlaps() {
        use super::{top_bar_center_rect, top_bar_right_and_left_bounds};
        use egui::{Rect, Vec2};

        let gap = 8.0;
        let widths = [320.0_f32, 640.0, 800.0, 915.0, 980.0, 1280.0, 1920.0];
        let left_scenarios = [180.0_f32, 244.0, 260.0, 424.0];
        let right_scenarios = [240.0_f32, 270.0, 310.0, 385.0];
        let tabs_total = 410.0_f32;

        for w in widths {
            let full = Rect::from_min_size(egui::pos2(0.0, 0.0), Vec2::new(w, 24.0));
            for raw_right_w in right_scenarios {
                let (left_max_rect, right_rect) = top_bar_right_and_left_bounds(full, raw_right_w, gap);
                assert!(left_max_rect.min.x >= full.min.x);
                assert!(right_rect.min.x >= full.min.x);
                assert!((right_rect.max.x - full.max.x).abs() < 1e-3);
                assert!(
                    left_max_rect.max.x <= right_rect.min.x,
                    "w={w}: left_max_rect {:?} overlapped right_rect {:?}",
                    left_max_rect,
                    right_rect
                );

                for left_content_w in left_scenarios {
                    let left_end = (full.min.x + left_content_w).min(left_max_rect.max.x);
                    let left_actual = Rect::from_min_max(full.min, egui::pos2(left_end, full.max.y));
                    let center_rect = top_bar_center_rect(full, left_end, right_rect, gap);

                    assert!(
                        center_rect.min.x >= left_actual.max.x,
                        "w={w}: center_rect {:?} overlapped left_actual {:?}",
                        center_rect,
                        left_actual
                    );
                    assert!(
                        center_rect.max.x <= right_rect.min.x,
                        "w={w}: center_rect {:?} overlapped right_rect {:?}",
                        center_rect,
                        right_rect
                    );
                    if center_rect.width() > 0.0 {
                        assert!(
                            center_rect.min.x >= left_actual.max.x + gap - 1e-3,
                            "w={w}: left-center gap < {gap}"
                        );
                        assert!(
                            right_rect.min.x >= center_rect.max.x + gap - 1e-3,
                            "w={w}: center-right gap < {gap}"
                        );
                    }
                    // When tabs fit without scrolling, the centered tab strip (including Plugins)
                    // must remain strictly inside center_rect and never touch File Sync in right_rect.
                    if tabs_total <= center_rect.width() + 0.5 {
                        let ideal_start = full.center().x - tabs_total * 0.5;
                        let start_x = ideal_start.clamp(
                            center_rect.min.x,
                            (center_rect.max.x - tabs_total).max(center_rect.min.x),
                        );
                        let plugins_max_x = start_x + tabs_total;
                        assert!(start_x >= center_rect.min.x - 1e-3);
                        assert!(
                            plugins_max_x <= right_rect.min.x - gap + 0.5,
                            "w={w}: Plugins end {plugins_max_x} collided with File Sync at {}",
                            right_rect.min.x
                        );
                    }
                }
            }
        }
    }
}

/// Applies Roblox Studio visible defaults to newly inserted GUI objects
/// (200x50 for text objects, 100x100 for frames/images/containers).
fn apply_gui_visible_defaults(doc: &mut rustudio_core::doc::Document, r: rbx_dom_weak::types::Ref, class: &str) {
    use rbx_dom_weak::types::{Color3, UDim, UDim2, Variant};
    use rbx_dom_weak::ustr;
    let size = match class {
        "TextLabel" | "TextButton" | "TextBox" => Some((200, 50)),
        "Frame" | "ImageLabel" | "ImageButton" | "ScrollingFrame" | "CanvasGroup" | "ViewportFrame" | "VideoFrame" => Some((100, 100)),
        _ => None,
    };
    let Some((w, h)) = size else { return };
    if let Some(inst) = doc.dom.get_by_ref_mut(r) {
        if !inst.properties.contains_key(&ustr("Size")) {
            inst.properties.insert(ustr("Size"), Variant::UDim2(UDim2::new(UDim::new(0.0, w), UDim::new(0.0, h))));
        }
        if !inst.properties.contains_key(&ustr("BackgroundColor3")) {
            inst.properties.insert(ustr("BackgroundColor3"), Variant::Color3(Color3::new(1.0, 1.0, 1.0)));
        }
    }
}
