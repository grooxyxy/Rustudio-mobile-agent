//! Core engine theme palette, backwards-compatible dark constants, `egui::Visuals`
//! mapping, and `egui_dock::Style` styling.
//!
//! Callers in the Studio app sync the active `ThemePalette` into this module via
//! [`set_current`] so `apply()` and `dock_style()` always reflect the active theme.

use std::sync::{OnceLock, RwLock};

use egui::{Color32, CornerRadius, Stroke};

pub const BG: Color32 = Color32::from_rgb(25, 26, 31);
pub const PANEL: Color32 = Color32::from_rgb(25, 26, 31);
pub const PANEL_ALT: Color32 = Color32::from_rgb(44, 45, 51);
pub const PANEL_DARK: Color32 = Color32::from_rgb(32, 34, 39);
/// The menu bar.
pub const MENU_BAR: Color32 = Color32::from_rgb(39, 41, 48);
/// The selected ribbon tab / toggled tool.
pub const ACTIVE_TAB: Color32 = Color32::from_rgb(51, 52, 58);
pub const DIVIDER: Color32 = Color32::from_rgb(53, 55, 65);
pub const TEXT: Color32 = Color32::from_rgb(222, 223, 226);
pub const TEXT_DIM: Color32 = Color32::from_rgb(125, 127, 132);
pub const ACCENT: Color32 = Color32::from_rgb(51, 95, 255);
pub const SELECT: Color32 = Color32::from_rgb(25, 153, 255);
pub const SELECT_BG: Color32 = Color32::from_rgb(38, 62, 120);
pub const HOVER_BG: Color32 = Color32::from_rgb(44, 45, 51);
/// 3D hover outline.
pub const HOVER_3D: Color32 = Color32::from_rgb(179, 230, 255);
pub const WARN: Color32 = Color32::from_rgb(240, 200, 90);
pub const ERROR: Color32 = Color32::from_rgb(240, 96, 86);

/// Dynamic color palette used by [`visuals`], [`apply`], and [`dock_style`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnginePalette {
    pub is_light: bool,
    pub bg: Color32,
    pub panel: Color32,
    pub panel_alt: Color32,
    pub panel_dark: Color32,
    pub popup_bg: Color32,
    pub faint_bg: Color32,
    pub code_bg: Color32,
    pub overlay_scrim: Color32,
    pub active_tab: Color32,
    pub divider: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub text_on_selection: Color32,
    pub accent: Color32,
    pub select: Color32,
    pub select_bg: Color32,
    pub hover_bg: Color32,
    pub warn: Color32,
    pub error: Color32,
}

impl EnginePalette {
    /// Default dark engine palette matching the legacy `pub const` values.
    pub const fn dark_default() -> Self {
        Self {
            is_light: false,
            bg: BG,
            panel: PANEL,
            panel_alt: PANEL_ALT,
            panel_dark: PANEL_DARK,
            popup_bg: PANEL,
            faint_bg: Color32::from_rgb(30, 31, 37),
            code_bg: PANEL_DARK,
            overlay_scrim: Color32::from_rgba_premultiplied(0, 0, 0, 130),
            active_tab: ACTIVE_TAB,
            divider: DIVIDER,
            border: DIVIDER,
            border_strong: Color32::from_rgb(76, 80, 94),
            text: TEXT,
            text_dim: TEXT_DIM,
            text_on_selection: Color32::WHITE,
            accent: ACCENT,
            select: SELECT,
            select_bg: SELECT_BG,
            hover_bg: HOVER_BG,
            warn: WARN,
            error: ERROR,
        }
    }
}

fn state() -> &'static RwLock<EnginePalette> {
    static STATE: OnceLock<RwLock<EnginePalette>> = OnceLock::new();
    STATE.get_or_init(|| RwLock::new(EnginePalette::dark_default()))
}

/// Returns the active [`EnginePalette`] (zero allocations).
pub fn current() -> EnginePalette {
    *state().read().unwrap()
}

/// Updates the active [`EnginePalette`].
pub fn set_current(palette: EnginePalette) {
    *state().write().unwrap() = palette;
}

/// Builds a complete `egui::Visuals` driven entirely by `p`.
pub fn visuals_for(p: &EnginePalette) -> egui::Visuals {
    let mut v = if p.is_light {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    v.dark_mode = !p.is_light;
    v.override_text_color = Some(p.text);
    v.hyperlink_color = p.accent;
    v.faint_bg_color = p.faint_bg;
    v.extreme_bg_color = p.panel_dark;
    v.code_bg_color = p.code_bg;
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.error;
    v.panel_fill = p.panel;
    v.window_fill = p.popup_bg;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_corner_radius = CornerRadius::same(3);
    v.menu_corner_radius = CornerRadius::same(3);
    v.popup_shadow = egui::Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: p.overlay_scrim,
    };
    v.selection.bg_fill = p.select_bg;
    v.selection.stroke = Stroke::new(1.0, p.select);

    v.widgets.noninteractive.bg_fill = p.panel;
    v.widgets.noninteractive.weak_bg_fill = p.panel;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.divider);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text);

    v.widgets.inactive.bg_fill = p.panel_alt;
    v.widgets.inactive.weak_bg_fill = p.panel_alt;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text);

    v.widgets.hovered.bg_fill = p.hover_bg;
    v.widgets.hovered.weak_bg_fill = p.hover_bg;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.border_strong);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, p.text);

    v.widgets.active.bg_fill = p.select_bg;
    v.widgets.active.weak_bg_fill = p.select_bg;
    v.widgets.active.bg_stroke = Stroke::new(1.0, p.select);
    v.widgets.active.fg_stroke = Stroke::new(1.0, p.text_on_selection);

    v.widgets.open.bg_fill = p.active_tab;
    v.widgets.open.weak_bg_fill = p.active_tab;
    v.widgets.open.bg_stroke = Stroke::new(1.0, p.border);
    v.widgets.open.fg_stroke = Stroke::new(1.0, p.text);

    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = CornerRadius::same(2);
    }
    v
}

/// Builds `egui::Visuals` for the currently active [`EnginePalette`].
pub fn visuals() -> egui::Visuals {
    visuals_for(&current())
}

pub fn apply(ctx: &egui::Context) {
    let p = current();
    // eframe can report the system theme after app creation. Select our
    // active polarity before customizing it so later frames keep using it.
    ctx.set_theme(if p.is_light {
        egui::Theme::Light
    } else {
        egui::Theme::Dark
    });
    let mut style = (*ctx.global_style()).clone();
    style.visuals = visuals_for(&p);
    style.spacing.item_spacing = egui::vec2(6.0, 4.0);
    // Menus and panels appear at once (no fades).
    style.animation_time = 0.0;
    style.spacing.button_padding = egui::vec2(6.0, 2.0);
    // Scroll bars take their own strip beside the content so they don't cover row controls.
    style.spacing.scroll = egui::style::ScrollStyle::solid();
    ctx.set_global_style(style);
}

pub fn dock_style(style: &egui::Style) -> egui_dock::Style {
    let p = current();
    let mut s = egui_dock::Style::from_egui(style);
    s.tab_bar.bg_fill = p.panel_dark;
    s.tab_bar.hline_color = p.divider;
    s.tab_bar.height = 24.0;
    // Panels have a full-width title bar with the name centred.
    s.tab_bar.fill_tab_bar = true;
    s.tab.active.bg_fill = p.panel_dark;
    s.tab.active.text_color = p.text;
    s.tab.focused.bg_fill = p.panel_dark;
    s.tab.focused.text_color = p.text;
    s.tab.inactive.bg_fill = p.panel_dark;
    s.tab.inactive.text_color = p.text_dim;
    s.tab.hovered.bg_fill = p.hover_bg;
    s.tab.tab_body.bg_fill = p.panel;
    s.tab.tab_body.inner_margin = egui::Margin::same(4);
    s.separator.width = 2.0;
    s.separator.extra_interact_width = if cfg!(target_os = "android") { 20.0 } else { 8.0 };
    s.separator.color_idle = p.divider;
    s.separator.color_hovered = p.accent;
    s.separator.color_dragged = p.select;
    s.overlay.selection_color = p.accent.gamma_multiply(0.4);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_style_survives_system_theme_changes() {
        let ctx = egui::Context::default();
        set_current(EnginePalette::dark_default());
        apply(&ctx);

        for system_theme in [egui::Theme::Light, egui::Theme::Dark, egui::Theme::Light] {
            let input = egui::RawInput {
                system_theme: Some(system_theme),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                assert_eq!(ctx.theme(), egui::Theme::Dark);
                assert!(ui.visuals().dark_mode);
                assert_eq!(ui.visuals().widgets.inactive.bg_fill, PANEL_ALT);
                assert_eq!(ui.visuals().override_text_color, Some(TEXT));
            });
            output.textures_delta.clear();
        }
    }

    #[test]
    fn visuals_for_drives_all_fields_from_palette() {
        let dark = EnginePalette::dark_default();
        let mut light = dark;
        light.is_light = true;
        light.panel = Color32::from_rgb(250, 250, 252);
        light.popup_bg = Color32::from_rgb(255, 255, 255);
        light.text = Color32::from_rgb(17, 24, 39);
        light.code_bg = Color32::from_rgb(244, 246, 250);
        light.warn = Color32::from_rgb(217, 119, 6);
        light.error = Color32::from_rgb(220, 38, 38);

        let vd = visuals_for(&dark);
        let vl = visuals_for(&light);

        assert!(vd.dark_mode);
        assert!(!vl.dark_mode);
        assert_eq!(vl.panel_fill, light.panel);
        assert_eq!(vl.window_fill, light.popup_bg);
        assert_eq!(vl.code_bg_color, light.code_bg);
        assert_eq!(vl.warn_fg_color, light.warn);
        assert_eq!(vl.error_fg_color, light.error);
        assert_eq!(vl.override_text_color, Some(light.text));
        assert_eq!(vl.widgets.noninteractive.weak_bg_fill, light.panel);
        assert_ne!(vd.panel_fill, vl.panel_fill);
        assert_ne!(vd.code_bg_color, vl.code_bg_color);
    }
}
