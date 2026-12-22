//! Dynamic Studio theme engine: thread-safe, zero-allocation-per-frame `ThemePalette`,
//! built-in Dark / Light / Christmas themes, XML custom theme import/persistence/docs,
//! egui visuals, and dock chrome styling.
//!
//! Backwards-compatible `pub const` dark colors remain exported for legacy callers
//! until all UI panels migrate to `theme::current()`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

use chrono::Datelike;
use egui::{Color32, CornerRadius, Stroke};

// ------------------------------------------------------------------ Backwards-compatible dark constants

/// Deep canvas / dock backdrop (#0F1117).
pub const BG: Color32 = Color32::from_rgb(15, 17, 23);
/// Panel body surface (#181C26).
pub const PANEL: Color32 = Color32::from_rgb(24, 28, 38);
/// Elevated inputs, dropdowns, and pills (#1F2432).
pub const PANEL_ALT: Color32 = Color32::from_rgb(31, 36, 50);
/// Chrome, ribbon, and panel header surface (#161A23).
pub const PANEL_DARK: Color32 = Color32::from_rgb(22, 26, 35);
/// Top menu bar and status bar surface (#12151E).
pub const MENU_BAR: Color32 = Color32::from_rgb(18, 21, 30);
/// Selected ribbon tab / toggled tool pill (#2C3345).
pub const ACTIVE_TAB: Color32 = Color32::from_rgb(44, 51, 69);
/// Crisp subtle 1px borders and dividers (#2A303E).
pub const DIVIDER: Color32 = Color32::from_rgb(42, 48, 62);
/// Primary readable text (#E9ECF5).
pub const TEXT: Color32 = Color32::from_rgb(233, 236, 245);
/// Muted secondary text (#8E96A8).
pub const TEXT_DIM: Color32 = Color32::from_rgb(142, 150, 168);
/// Vibrant Studio accent blue (#1D63FF).
pub const ACCENT: Color32 = Color32::from_rgb(29, 99, 255);
/// Accent hover blue (#2563EB).
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(37, 99, 235);
/// Selection highlight blue (#2563EB).
pub const SELECT: Color32 = Color32::from_rgb(37, 99, 235);
/// Selection background fill (#1D3566).
pub const SELECT_BG: Color32 = Color32::from_rgb(29, 53, 102);
/// Clean slate hover fill (#272E3E).
pub const HOVER_BG: Color32 = Color32::from_rgb(39, 46, 62);
/// 3D hover outline (Studio's "Hover Over Color").
pub const HOVER_3D: Color32 = Color32::from_rgb(179, 230, 255);
pub const WARN: Color32 = Color32::from_rgb(245, 194, 84);
pub const ERROR: Color32 = Color32::from_rgb(239, 83, 80);

/// Hero card background for update / modal cards (#191C24).
pub const CARD_BG: Color32 = Color32::from_rgb(25, 28, 36);
/// Hero card subtle 1px border (#2A2F3D).
pub const CARD_BORDER: Color32 = Color32::from_rgb(42, 47, 61);
/// Dark pill button background (#1A1F2B).
pub const PILL_BG: Color32 = Color32::from_rgb(26, 31, 43);
/// Dark pill button hover background (#252C3C).
pub const PILL_HOVER: Color32 = Color32::from_rgb(37, 44, 60);

// ------------------------------------------------------------------ ThemePalette

/// Complete semantic color palette for every UI surface, control, and specialized panel.
/// `Copy` so reading `theme::current()` is zero-allocation per frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemePalette {
    /// True when the theme uses a light surface polarity (`egui::Visuals::light()` base).
    pub is_light: bool,

    // Core Surfaces
    pub canvas: Color32,
    pub bar: Color32,
    pub chrome: Color32,
    pub panel: Color32,
    pub panel_alt: Color32,
    pub card: Color32,
    pub card_hover: Color32,
    pub input_bg: Color32,
    pub pill_bg: Color32,
    pub pill_hover: Color32,
    pub popup_bg: Color32,
    pub overlay_scrim: Color32,

    // Borders & Dividers
    pub border: Color32,
    pub border_subtle: Color32,
    pub border_strong: Color32,
    pub divider: Color32,

    // Text
    pub text: Color32,
    pub text_muted: Color32,
    pub text_dim: Color32,
    pub text_on_accent: Color32,

    // Accents & Semantic
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_soft: Color32,
    pub accent_secondary: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
    pub info: Color32,

    // Selection & Tabs
    pub selection: Color32,
    pub selection_text: Color32,
    pub tab_active: Color32,
    pub tab_inactive: Color32,
    pub tab_hover: Color32,
    pub hover: Color32,

    // Scrollbars & Controls
    pub scrollbar_bg: Color32,
    pub scrollbar_thumb: Color32,
    pub checkbox_bg: Color32,
    pub slider_track: Color32,
    pub slider_fill: Color32,

    // Specialized Panels
    pub start_sidebar: Color32,
    pub start_canvas: Color32,
    pub start_card: Color32,
    pub start_card_hover: Color32,

    pub explorer_row_alt: Color32,
    pub explorer_selected: Color32,

    pub output_info: Color32,
    pub output_warn: Color32,
    pub output_error: Color32,
    pub output_print: Color32,

    pub anim_bg: Color32,
    pub anim_header: Color32,
    pub anim_track_even: Color32,
    pub anim_track_odd: Color32,
    pub anim_playhead: Color32,
    pub anim_keyframe: Color32,
    pub anim_keyframe_selected: Color32,
    pub anim_accent: Color32,
    pub anim_event: Color32,

    pub script_bg: Color32,
    pub script_gutter: Color32,
    pub script_line_highlight: Color32,

    pub status_bar: Color32,
    pub status_playing: Color32,

    pub joystick_bg: Color32,
    pub joystick_ring: Color32,
    pub joystick_knob: Color32,
    pub joystick_accent: Color32,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

/// Built-in refined deep navy-slate Dark theme (`dark`).
pub fn dark_palette() -> ThemePalette {
    ThemePalette {
        is_light: false,

        // Core Surfaces
        canvas: rgb(0x0F, 0x11, 0x17),
        bar: rgb(0x12, 0x15, 0x1E),
        chrome: rgb(0x14, 0x17, 0x20),
        panel: rgb(0x18, 0x1C, 0x26),
        panel_alt: rgb(0x1F, 0x24, 0x32),
        card: rgb(0x19, 0x1C, 0x24),
        card_hover: rgb(0x22, 0x28, 0x36),
        input_bg: rgb(0x1F, 0x24, 0x32),
        pill_bg: rgb(0x1F, 0x24, 0x32),
        pill_hover: rgb(0x2A, 0x31, 0x44),
        popup_bg: rgb(0x16, 0x1A, 0x24),
        overlay_scrim: rgba(0x07, 0x09, 0x0E, 0xB4),

        // Borders & Dividers
        border: rgb(0x2A, 0x30, 0x3E),
        border_subtle: rgb(0x21, 0x26, 0x34),
        border_strong: rgb(0x3D, 0x46, 0x5C),
        divider: rgb(0x2A, 0x30, 0x3E),

        // Text
        text: rgb(0xE9, 0xEC, 0xF5),
        text_muted: rgb(0x9A, 0xA3, 0xB8),
        text_dim: rgb(0x6E, 0x77, 0x8C),
        text_on_accent: rgb(0xFF, 0xFF, 0xFF),

        // Accents & Semantic
        accent: rgb(0x1D, 0x63, 0xFF),
        accent_hover: rgb(0x33, 0x74, 0xFF),
        accent_soft: rgba(0x1D, 0x63, 0xFF, 0x33),
        accent_secondary: rgb(0x60, 0xA5, 0xFA),
        success: rgb(0x34, 0xD3, 0x99),
        warning: rgb(0xF5, 0xC2, 0x54),
        danger: rgb(0xEF, 0x53, 0x50),
        info: rgb(0x38, 0xBD, 0xF8),

        // Selection & Tabs
        selection: rgb(0x1D, 0x35, 0x66),
        selection_text: rgb(0xFF, 0xFF, 0xFF),
        tab_active: rgb(0x2C, 0x33, 0x45),
        tab_inactive: rgb(0x14, 0x17, 0x20),
        tab_hover: rgb(0x27, 0x2E, 0x3E),
        hover: rgb(0x27, 0x2E, 0x3E),

        // Scrollbars & Controls
        scrollbar_bg: rgb(0x12, 0x15, 0x1E),
        scrollbar_thumb: rgb(0x38, 0x41, 0x55),
        checkbox_bg: rgb(0x1F, 0x24, 0x32),
        slider_track: rgb(0x27, 0x2E, 0x3E),
        slider_fill: rgb(0x1D, 0x63, 0xFF),

        // Specialized Panels
        start_sidebar: rgb(0x14, 0x17, 0x20),
        start_canvas: rgb(0x0F, 0x11, 0x17),
        start_card: rgb(0x19, 0x1C, 0x24),
        start_card_hover: rgb(0x22, 0x28, 0x36),

        explorer_row_alt: rgb(0x1B, 0x20, 0x2C),
        explorer_selected: rgb(0x1D, 0x35, 0x66),

        output_info: rgb(0x60, 0xA5, 0xFA),
        output_warn: rgb(0xF5, 0xC2, 0x54),
        output_error: rgb(0xEF, 0x53, 0x50),
        output_print: rgb(0xE9, 0xEC, 0xF5),

        anim_bg: rgb(0x12, 0x15, 0x1E),
        anim_header: rgb(0x16, 0x1A, 0x24),
        anim_track_even: rgb(0x18, 0x1C, 0x26),
        anim_track_odd: rgb(0x15, 0x19, 0x22),
        anim_playhead: rgb(0x3B, 0x82, 0xF6),
        anim_keyframe: rgb(0x93, 0xC5, 0xFD),
        anim_keyframe_selected: rgb(0xF5, 0xC2, 0x54),
        anim_accent: rgb(0x1D, 0x63, 0xFF),
        anim_event: rgb(0xA7, 0x8B, 0xFA),

        script_bg: rgb(0x12, 0x15, 0x1D),
        script_gutter: rgb(0x16, 0x1A, 0x24),
        script_line_highlight: rgba(0x2A, 0x34, 0x4D, 0x80),

        status_bar: rgb(0x12, 0x15, 0x1E),
        status_playing: rgb(0x16, 0x65, 0x34),

        joystick_bg: rgb(0x12, 0x16, 0x1E),
        joystick_ring: rgb(0xEB, 0xF2, 0xFF),
        joystick_knob: rgb(0xE6, 0xEE, 0xFA),
        joystick_accent: rgb(0x6E, 0xBE, 0xFF),
    }
}

/// Built-in Rosé Pine (Dark) theme (`rose-pine`, ported from upstream #108).
pub fn rose_pine_palette() -> ThemePalette {
    ThemePalette {
        is_light: false,

        // Core Surfaces
        canvas: rgb(0x19, 0x17, 0x24),
        bar: rgb(0x19, 0x17, 0x24),
        chrome: rgb(0x19, 0x17, 0x24),
        panel: rgb(0x1F, 0x1D, 0x2F),
        panel_alt: rgb(0x26, 0x23, 0x3A),
        card: rgb(0x1F, 0x1D, 0x2F),
        card_hover: rgb(0x2E, 0x2B, 0x47),
        input_bg: rgb(0x26, 0x23, 0x3A),
        pill_bg: rgb(0x26, 0x23, 0x3A),
        pill_hover: rgb(0x2E, 0x2B, 0x47),
        popup_bg: rgb(0x1F, 0x1D, 0x2F),
        overlay_scrim: rgba(0x11, 0x10, 0x19, 0xB8),

        // Borders & Dividers
        border: rgb(0x40, 0x3D, 0x52),
        border_subtle: rgb(0x26, 0x23, 0x3A),
        border_strong: rgb(0x52, 0x4F, 0x67),
        divider: rgb(0x40, 0x3D, 0x52),

        // Text
        text: rgb(0xE0, 0xDE, 0xF4),
        text_muted: rgb(0x90, 0x8C, 0xAA),
        text_dim: rgb(0x6E, 0x6A, 0x86),
        text_on_accent: rgb(0x19, 0x17, 0x24),

        // Accents & Semantic
        accent: rgb(0xEB, 0xBC, 0xBA),
        accent_hover: rgb(0xF2, 0xCD, 0xCB),
        accent_soft: rgba(0xEB, 0xBC, 0xBA, 0x33),
        accent_secondary: rgb(0xC4, 0xA7, 0xE7),
        success: rgb(0x9C, 0xCF, 0xD8),
        warning: rgb(0xF6, 0xC1, 0x77),
        danger: rgb(0xEB, 0x6F, 0x92),
        info: rgb(0x9C, 0xCF, 0xD8),

        // Selection & Tabs
        selection: rgb(0x40, 0x3D, 0x52),
        selection_text: rgb(0xE0, 0xDE, 0xF4),
        tab_active: rgb(0x26, 0x23, 0x3A),
        tab_inactive: rgb(0x19, 0x17, 0x24),
        tab_hover: rgb(0x2E, 0x2B, 0x47),
        hover: rgb(0x2E, 0x2B, 0x47),

        // Scrollbars & Controls
        scrollbar_bg: rgb(0x19, 0x17, 0x24),
        scrollbar_thumb: rgb(0x40, 0x3D, 0x52),
        checkbox_bg: rgb(0x26, 0x23, 0x3A),
        slider_track: rgb(0x40, 0x3D, 0x52),
        slider_fill: rgb(0xC4, 0xA7, 0xE7),

        // Specialized Panels
        start_sidebar: rgb(0x19, 0x17, 0x24),
        start_canvas: rgb(0x19, 0x17, 0x24),
        start_card: rgb(0x1F, 0x1D, 0x2F),
        start_card_hover: rgb(0x2E, 0x2B, 0x47),

        explorer_row_alt: rgb(0x21, 0x20, 0x2E),
        explorer_selected: rgb(0x40, 0x3D, 0x52),

        output_info: rgb(0x9C, 0xCF, 0xD8),
        output_warn: rgb(0xF6, 0xC1, 0x77),
        output_error: rgb(0xEB, 0x6F, 0x92),
        output_print: rgb(0xE0, 0xDE, 0xF4),

        anim_bg: rgb(0x19, 0x17, 0x24),
        anim_header: rgb(0x1F, 0x1D, 0x2F),
        anim_track_even: rgb(0x1F, 0x1D, 0x2F),
        anim_track_odd: rgb(0x1C, 0x1A, 0x2A),
        anim_playhead: rgb(0xEB, 0xBC, 0xBA),
        anim_keyframe: rgb(0x9C, 0xCF, 0xD8),
        anim_keyframe_selected: rgb(0xF6, 0xC1, 0x77),
        anim_accent: rgb(0xC4, 0xA7, 0xE7),
        anim_event: rgb(0xEB, 0x6F, 0x92),

        script_bg: rgb(0x19, 0x17, 0x24),
        script_gutter: rgb(0x1F, 0x1D, 0x2F),
        script_line_highlight: rgba(0x40, 0x3D, 0x52, 0x80),

        status_bar: rgb(0x19, 0x17, 0x24),
        status_playing: rgb(0x31, 0x74, 0x8F),

        joystick_bg: rgb(0x19, 0x17, 0x24),
        joystick_ring: rgb(0xE0, 0xDE, 0xF4),
        joystick_knob: rgb(0xEB, 0xBC, 0xBA),
        joystick_accent: rgb(0xC4, 0xA7, 0xE7),
    }
}

/// Built-in crisp modern studio Light theme (`light`).
pub fn light_palette() -> ThemePalette {
    ThemePalette {
        is_light: true,

        // Core Surfaces
        canvas: rgb(0xEA, 0xEE, 0xF5),
        bar: rgb(0xF4, 0xF6, 0xFA),
        chrome: rgb(0xF4, 0xF6, 0xFA),
        panel: rgb(0xFF, 0xFF, 0xFF),
        panel_alt: rgb(0xF0, 0xF3, 0xF8),
        card: rgb(0xFF, 0xFF, 0xFF),
        card_hover: rgb(0xF4, 0xF7, 0xFC),
        input_bg: rgb(0xF0, 0xF3, 0xF8),
        pill_bg: rgb(0xF0, 0xF3, 0xF8),
        pill_hover: rgb(0xE2, 0xE8, 0xF2),
        popup_bg: rgb(0xFF, 0xFF, 0xFF),
        overlay_scrim: rgba(0x0F, 0x17, 0x2A, 0x66),

        // Borders & Dividers
        border: rgb(0xD0, 0xD7, 0xE2),
        border_subtle: rgb(0xE2, 0xE8, 0xF0),
        border_strong: rgb(0x94, 0xA3, 0xB8),
        divider: rgb(0xD0, 0xD7, 0xE2),

        // Text
        text: rgb(0x11, 0x18, 0x27),
        text_muted: rgb(0x4B, 0x55, 0x63),
        text_dim: rgb(0x6B, 0x72, 0x80),
        text_on_accent: rgb(0xFF, 0xFF, 0xFF),

        // Accents & Semantic
        accent: rgb(0x1D, 0x63, 0xFF),
        accent_hover: rgb(0x15, 0x53, 0xE0),
        accent_soft: rgba(0x1D, 0x63, 0xFF, 0x22),
        accent_secondary: rgb(0x02, 0x84, 0xC7),
        success: rgb(0x16, 0xA3, 0x4A),
        warning: rgb(0xD9, 0x77, 0x06),
        danger: rgb(0xDC, 0x26, 0x26),
        info: rgb(0x02, 0x84, 0xC7),

        // Selection & Tabs
        selection: rgb(0xDB, 0xEA, 0xFE),
        selection_text: rgb(0x1E, 0x3A, 0x8A),
        tab_active: rgb(0xFF, 0xFF, 0xFF),
        tab_inactive: rgb(0xEC, 0xF0, 0xF6),
        tab_hover: rgb(0xE2, 0xE8, 0xF2),
        hover: rgb(0xE5, 0xEB, 0xF4),

        // Scrollbars & Controls
        scrollbar_bg: rgb(0xF1, 0xF5, 0xF9),
        scrollbar_thumb: rgb(0xB8, 0xC4, 0xD6),
        checkbox_bg: rgb(0xF0, 0xF3, 0xF8),
        slider_track: rgb(0xD8, 0xE0, 0xEC),
        slider_fill: rgb(0x1D, 0x63, 0xFF),

        // Specialized Panels
        start_sidebar: rgb(0xF4, 0xF6, 0xFA),
        start_canvas: rgb(0xEA, 0xEE, 0xF5),
        start_card: rgb(0xFF, 0xFF, 0xFF),
        start_card_hover: rgb(0xF4, 0xF7, 0xFC),

        explorer_row_alt: rgb(0xF8, 0xFA, 0xFC),
        explorer_selected: rgb(0xDB, 0xEA, 0xFE),

        output_info: rgb(0x03, 0x69, 0xA1),
        output_warn: rgb(0xB4, 0x53, 0x09),
        output_error: rgb(0xDC, 0x26, 0x26),
        output_print: rgb(0x11, 0x18, 0x27),

        anim_bg: rgb(0xF4, 0xF6, 0xFA),
        anim_header: rgb(0xE8, 0xED, 0xF5),
        anim_track_even: rgb(0xFF, 0xFF, 0xFF),
        anim_track_odd: rgb(0xF6, 0xF8, 0xFC),
        anim_playhead: rgb(0x1D, 0x63, 0xFF),
        anim_keyframe: rgb(0x25, 0x63, 0xEB),
        anim_keyframe_selected: rgb(0xD9, 0x77, 0x06),
        anim_accent: rgb(0x1D, 0x63, 0xFF),
        anim_event: rgb(0x7C, 0x3A, 0xED),

        script_bg: rgb(0xFA, 0xFB, 0xFD),
        script_gutter: rgb(0xF0, 0xF3, 0xF8),
        script_line_highlight: rgba(0xDB, 0xEA, 0xFE, 0xA0),

        status_bar: rgb(0xF4, 0xF6, 0xFA),
        status_playing: rgb(0x15, 0x80, 0x3D),

        joystick_bg: rgb(0xF4, 0xF7, 0xFC),
        joystick_ring: rgb(0x33, 0x41, 0x55),
        joystick_knob: rgb(0x47, 0x55, 0x69),
        joystick_accent: rgb(0x1D, 0x63, 0xFF),
    }
}

/// Built-in cozy, refined winter pine-night Christmas theme (`christmas`).
pub fn christmas_palette() -> ThemePalette {
    ThemePalette {
        is_light: false,

        // Core Surfaces — rich deep pine-night & tasteful evergreen layers
        canvas: rgb(0x0B, 0x15, 0x12),
        bar: rgb(0x0F, 0x1C, 0x18),
        chrome: rgb(0x13, 0x23, 0x1E),
        panel: rgb(0x16, 0x29, 0x23),
        panel_alt: rgb(0x1E, 0x35, 0x2E),
        card: rgb(0x1A, 0x30, 0x29),
        card_hover: rgb(0x23, 0x3E, 0x35),
        input_bg: rgb(0x1D, 0x33, 0x2C),
        pill_bg: rgb(0x1E, 0x35, 0x2E),
        pill_hover: rgb(0x29, 0x46, 0x3D),
        popup_bg: rgb(0x13, 0x24, 0x1F),
        overlay_scrim: rgba(0x05, 0x0C, 0x0A, 0xBA),

        // Borders & Dividers
        border: rgb(0x2C, 0x49, 0x3F),
        border_subtle: rgb(0x21, 0x39, 0x31),
        border_strong: rgb(0x47, 0x6E, 0x61),
        divider: rgb(0x2B, 0x46, 0x3D),

        // Text — crisp snow-white with frosty sage muted hierarchy
        text: rgb(0xF5, 0xF9, 0xF7),
        text_muted: rgb(0xAF, 0xC7, 0xBF),
        text_dim: rgb(0x7B, 0x98, 0x8E),
        text_on_accent: rgb(0xFF, 0xFD, 0xF9),

        // Accents & Semantic — refined berry-red & warm holiday gold
        accent: rgb(0xC8, 0x37, 0x46),
        accent_hover: rgb(0xDC, 0x48, 0x58),
        accent_soft: rgba(0xC8, 0x37, 0x46, 0x38),
        accent_secondary: rgb(0xE6, 0xBA, 0x5E),
        success: rgb(0x3F, 0xA8, 0x70),
        warning: rgb(0xE6, 0xBA, 0x5E),
        danger: rgb(0xE0, 0x52, 0x5E),
        info: rgb(0x76, 0xC9, 0xC0),

        // Selection & Tabs
        selection: rgb(0x54, 0x21, 0x29),
        selection_text: rgb(0xFF, 0xFD, 0xF9),
        tab_active: rgb(0x24, 0x3F, 0x37),
        tab_inactive: rgb(0x0F, 0x1C, 0x18),
        tab_hover: rgb(0x1F, 0x37, 0x30),
        hover: rgb(0x21, 0x3A, 0x32),

        // Scrollbars & Controls
        scrollbar_bg: rgb(0x0F, 0x1C, 0x18),
        scrollbar_thumb: rgb(0x37, 0x59, 0x4E),
        checkbox_bg: rgb(0x1D, 0x33, 0x2C),
        slider_track: rgb(0x27, 0x42, 0x39),
        slider_fill: rgb(0xC8, 0x37, 0x46),

        // Specialized Panels
        start_sidebar: rgb(0x0F, 0x1C, 0x18),
        start_canvas: rgb(0x0B, 0x15, 0x12),
        start_card: rgb(0x1A, 0x30, 0x29),
        start_card_hover: rgb(0x23, 0x3E, 0x35),

        explorer_row_alt: rgb(0x19, 0x2E, 0x27),
        explorer_selected: rgb(0x54, 0x21, 0x29),

        output_info: rgb(0x76, 0xC9, 0xC0),
        output_warn: rgb(0xE6, 0xBA, 0x5E),
        output_error: rgb(0xE0, 0x52, 0x5E),
        output_print: rgb(0xF5, 0xF9, 0xF7),

        anim_bg: rgb(0x0F, 0x1C, 0x18),
        anim_header: rgb(0x13, 0x23, 0x1E),
        anim_track_even: rgb(0x16, 0x29, 0x23),
        anim_track_odd: rgb(0x13, 0x23, 0x1E),
        anim_playhead: rgb(0xE6, 0xBA, 0x5E),
        anim_keyframe: rgb(0xB7, 0xCF, 0xC7),
        anim_keyframe_selected: rgb(0xE6, 0xBA, 0x5E),
        anim_accent: rgb(0xC8, 0x37, 0x46),
        anim_event: rgb(0xE6, 0xBA, 0x5E),

        script_bg: rgb(0x0D, 0x19, 0x15),
        script_gutter: rgb(0x13, 0x23, 0x1E),
        script_line_highlight: rgba(0x2C, 0x49, 0x3F, 0x80),

        status_bar: rgb(0x0F, 0x1C, 0x18),
        status_playing: rgb(0x27, 0x6B, 0x4A),

        joystick_bg: rgb(0x10, 0x20, 0x1C),
        joystick_ring: rgb(0xE6, 0xBA, 0x5E),
        joystick_knob: rgb(0xF5, 0xF9, 0xF7),
        joystick_accent: rgb(0xC8, 0x37, 0x46),
    }
}

// ------------------------------------------------------------------ Seasonal Visibility

/// Returns true during December (Dec 1–31) and New Year's Day (Jan 1).
pub fn is_christmas_season_for_date(month: u32, day: u32) -> bool {
    month == 12 || (month == 1 && day == 1)
}

/// Returns true when the local system date is in the Christmas season (Dec 1 – Jan 1).
pub fn is_christmas_season() -> bool {
    let now = chrono::Local::now();
    is_christmas_season_for_date(now.month(), now.day())
}

// ------------------------------------------------------------------ Custom XML Theme Metadata

/// A user-imported custom XML theme.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomTheme {
    pub id: String,
    pub name: String,
    pub author: String,
    pub base: String,
    pub version: String,
    pub palette: ThemePalette,
    pub file_path: Option<PathBuf>,
}

// ------------------------------------------------------------------ Global Thread-Safe Theme State

struct ThemeState {
    active_id: String,
    palette: ThemePalette,
    imported: Vec<CustomTheme>,
    loaded_dir: bool,
}

static GENERATION: AtomicU64 = AtomicU64::new(1);

fn state() -> &'static RwLock<ThemeState> {
    static STATE: OnceLock<RwLock<ThemeState>> = OnceLock::new();
    STATE.get_or_init(|| {
        RwLock::new(ThemeState {
            active_id: "dark".to_string(),
            palette: dark_palette(),
            imported: Vec::new(),
            loaded_dir: false,
        })
    })
}

/// Returns the active `ThemePalette` (zero heap allocations, lock-free thread-local cache).
pub fn current() -> ThemePalette {
    use std::cell::Cell;
    thread_local! {
        static CACHE: Cell<(u64, ThemePalette)> = Cell::new((u64::MAX, dark_palette()));
    }
    let gen = GENERATION.load(Ordering::Relaxed);
    CACHE.with(|c| {
        let (cached_gen, pal) = c.get();
        if cached_gen == gen {
            pal
        } else {
            let fresh = state().read().unwrap().palette;
            c.set((gen, fresh));
            fresh
        }
    })
}

/// Returns true if the active theme uses light polarity.
pub fn is_light() -> bool {
    current().is_light
}

/// Returns the active theme identifier (`"dark"`, `"light"`, `"christmas"`, or imported theme ID).
pub fn active_id() -> String {
    state().read().unwrap().active_id.clone()
}

/// Monotonic counter incremented every time the active theme changes.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

fn palette_for_id(id: &str, imported: &[CustomTheme]) -> Option<(String, ThemePalette)> {
    let norm = id.trim();
    if norm.eq_ignore_ascii_case("dark") {
        Some(("dark".to_string(), dark_palette()))
    } else if norm.eq_ignore_ascii_case("light") {
        Some(("light".to_string(), light_palette()))
    } else if norm.eq_ignore_ascii_case("christmas") {
        Some(("christmas".to_string(), christmas_palette()))
    } else if norm.eq_ignore_ascii_case("rose-pine") || norm.eq_ignore_ascii_case("rustudio.rose-pine") {
        Some(("rose-pine".to_string(), rose_pine_palette()))
    } else {
        imported
            .iter()
            .find(|t| t.id.eq_ignore_ascii_case(norm) || t.name.eq_ignore_ascii_case(norm))
            .map(|t| (t.id.clone(), t.palette))
    }
}

/// Activates a theme by ID (built-in or imported) and persists it to `rustudio_settings`.
/// Returns `true` if the theme was found and activated.
pub fn set_active(id: &str) -> bool {
    let ok = set_active_internal(id, true);
    ok
}

fn set_active_internal(id: &str, persist: bool) -> bool {
    let mut s = state().write().unwrap();
    if !s.loaded_dir {
        s.imported = load_themes_from_dir(&themes_dir());
        s.loaded_dir = true;
    }
    let Some((canonical_id, palette)) = palette_for_id(id, &s.imported) else {
        return false;
    };
    let changed = s.active_id != canonical_id || s.palette != palette;
    s.active_id = canonical_id.clone();
    s.palette = palette;
    drop(s);
    sync_engine_palette(&palette);
    if persist {
        rustudio_core::rustudio_settings::set_active_theme(&canonical_id);
    }
    if changed {
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }
    true
}

/// Loads imported XML themes from disk and applies the saved `active_theme` from `rustudio_settings`.
pub fn init_from_settings() {
    {
        let mut s = state().write().unwrap();
        s.imported = load_themes_from_dir(&themes_dir());
        s.loaded_dir = true;
    }
    let saved = rustudio_core::rustudio_settings::active_theme();
    if !set_active_internal(&saved, false) {
        let _ = set_active_internal("dark", false);
    }
}

// ------------------------------------------------------------------ egui & egui_dock Styling

fn sync_engine_palette(p: &ThemePalette) {
    rustudio_engine::theme::set_current(rustudio_engine::theme::EnginePalette {
        is_light: p.is_light,
        bg: p.canvas,
        panel: p.panel,
        panel_alt: p.panel_alt,
        panel_dark: p.chrome,
        popup_bg: p.popup_bg,
        faint_bg: p.chrome,
        code_bg: p.script_bg,
        overlay_scrim: p.overlay_scrim,
        active_tab: p.tab_active,
        divider: p.divider,
        border: p.border,
        border_strong: p.border_strong,
        text: p.text,
        text_dim: p.text_dim,
        text_on_selection: p.selection_text,
        accent: p.accent,
        select: p.accent,
        select_bg: p.selection,
        hover_bg: p.hover,
        warn: p.warning,
        error: p.danger,
    });
}

/// Builds a complete `egui::Visuals` driven 100% by `p` so every generic egui widget
/// (checkboxes, radio buttons, combo boxes, scrollbars, separators, tooltips, menus, text edits)
/// adapts to Dark, Light, Christmas, and Custom XML themes.
pub fn visuals_for(p: &ThemePalette) -> egui::Visuals {
    let mut v = if p.is_light {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    v.dark_mode = !p.is_light;
    v.override_text_color = Some(p.text);
    v.hyperlink_color = p.accent;
    v.faint_bg_color = p.chrome;
    v.extreme_bg_color = p.input_bg;
    v.code_bg_color = p.script_bg;
    v.warn_fg_color = p.warning;
    v.error_fg_color = p.danger;
    v.panel_fill = p.panel;
    v.window_fill = p.popup_bg;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_corner_radius = CornerRadius::same(8);
    v.menu_corner_radius = CornerRadius::same(6);
    let shadow_color = p
        .overlay_scrim
        .gamma_multiply(if p.is_light { 0.45 } else { 0.72 });
    v.popup_shadow = egui::Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: shadow_color,
    };
    v.window_shadow = egui::Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: shadow_color,
    };
    v.selection.bg_fill = p.selection;
    v.selection.stroke = Stroke::new(1.0, p.accent);
    v.text_cursor.stroke = Stroke::new(2.0, p.accent);

    v.widgets.noninteractive.bg_fill = p.panel;
    v.widgets.noninteractive.weak_bg_fill = p.panel;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.divider);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text);

    v.widgets.inactive.bg_fill = p.checkbox_bg;
    v.widgets.inactive.weak_bg_fill = p.pill_bg;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text);

    v.widgets.hovered.bg_fill = p.hover;
    v.widgets.hovered.weak_bg_fill = p.pill_hover;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.border_strong);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, p.text);

    v.widgets.active.bg_fill = p.selection;
    v.widgets.active.weak_bg_fill = p.selection;
    v.widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
    v.widgets.active.fg_stroke = Stroke::new(1.0, p.selection_text);

    v.widgets.open.bg_fill = p.tab_active;
    v.widgets.open.weak_bg_fill = p.tab_active;
    v.widgets.open.bg_stroke = Stroke::new(1.0, p.border);
    v.widgets.open.fg_stroke = Stroke::new(1.0, p.text);

    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = CornerRadius::same(5);
    }
    v
}

/// Builds `egui::Visuals` for the currently active `ThemePalette`.
pub fn visuals() -> egui::Visuals {
    visuals_for(&current())
}

/// Applies the active `ThemePalette` to an `egui::Context`.
pub fn apply_to_egui(ctx: &egui::Context) {
    let p = current();
    sync_engine_palette(&p);
    ctx.set_theme(if p.is_light { egui::Theme::Light } else { egui::Theme::Dark });
    let mut style = (*ctx.global_style()).clone();
    style.visuals = visuals_for(&p);
    style.spacing.item_spacing = egui::vec2(6.0, 4.0);
    // Studio's menus and panels appear at once (no fades).
    style.animation_time = 0.0;
    style.spacing.button_padding = egui::vec2(8.0, 3.0);
    // Studio's scroll bars take their own strip beside the content.
    style.spacing.scroll = egui::style::ScrollStyle::solid();
    ctx.set_global_style(style);
}

/// Backwards-compatible alias for [`apply_to_egui`].
pub fn apply(ctx: &egui::Context) {
    apply_to_egui(ctx);
}

/// Builds the `egui_dock::Style` for the active theme from an `egui::Context`.
pub fn dock_style(ctx: &egui::Context) -> egui_dock::Style {
    dock_style_for_style(&ctx.global_style())
}

/// Builds the `egui_dock::Style` for the active theme from an `egui::Style`.
pub fn dock_style_for_style(style: &egui::Style) -> egui_dock::Style {
    let p = current();
    let mut s = egui_dock::Style::from_egui(style);
    s.dock_area_padding = Some(egui::Margin::same(4));
    s.main_surface_border_stroke = Stroke::NONE;
    s.tab_bar.bg_fill = p.chrome;
    s.tab_bar.hline_color = p.divider;
    s.tab_bar.height = if cfg!(target_os = "android") { 28.0 } else { 26.0 };
    s.tab_bar.corner_radius = CornerRadius {
        nw: 8,
        ne: 8,
        sw: 0,
        se: 0,
    };
    // Studio's panels have a full-width title bar with the name centred.
    s.tab_bar.fill_tab_bar = true;
    s.tab.active.bg_fill = p.tab_active;
    s.tab.active.text_color = p.text;
    s.tab.active.outline_color = p.border;
    s.tab.active.corner_radius = CornerRadius {
        nw: 6,
        ne: 6,
        sw: 0,
        se: 0,
    };
    s.tab.focused.bg_fill = p.tab_active;
    s.tab.focused.text_color = p.text;
    s.tab.focused.outline_color = p.accent;
    s.tab.focused.corner_radius = CornerRadius {
        nw: 6,
        ne: 6,
        sw: 0,
        se: 0,
    };
    s.tab.inactive.bg_fill = p.tab_inactive;
    s.tab.inactive.text_color = p.text_dim;
    s.tab.inactive.outline_color = Color32::TRANSPARENT;
    s.tab.hovered.bg_fill = p.tab_hover;
    s.tab.hovered.text_color = p.text;
    s.tab.tab_body.bg_fill = p.panel;
    s.tab.tab_body.stroke = Stroke::new(1.0, p.border);
    s.tab.tab_body.corner_radius = CornerRadius {
        nw: 0,
        ne: 0,
        sw: 8,
        se: 8,
    };
    s.tab.tab_body.inner_margin = egui::Margin::same(4);
    s.separator.width = if cfg!(target_os = "android") { 6.0 } else { 4.0 };
    s.separator.extra_interact_width = if cfg!(target_os = "android") { 16.0 } else { 8.0 };
    s.separator.color_idle = p.canvas;
    s.separator.color_hovered = p.accent;
    s.separator.color_dragged = p.accent_hover;
    s.overlay.selection_color = p.accent.gamma_multiply(0.35);
    s
}

// ------------------------------------------------------------------ Canonical Color Token Registry

struct ColorTokenSpec {
    section: &'static str,
    name: &'static str,
    desc: &'static str,
    get: fn(&ThemePalette) -> Color32,
    set: fn(&mut ThemePalette, Color32),
}

macro_rules! token {
    ($section:expr, $field:ident, $desc:expr) => {
        ColorTokenSpec {
            section: $section,
            name: stringify!($field),
            desc: $desc,
            get: |p| p.$field,
            set: |p, c| p.$field = c,
        }
    };
}

const COLOR_TOKENS: &[ColorTokenSpec] = &[
    // Core Surfaces
    token!("Core Surfaces", canvas, "Outer application backdrop and dock canvas behind panels"),
    token!("Core Surfaces", bar, "Top menu bar and secondary chrome strips"),
    token!("Core Surfaces", chrome, "Ribbon, toolbars, sidebar headers, and dock tab bar backdrop"),
    token!("Core Surfaces", panel, "Primary body surface for docked panels, dialogs, and modals"),
    token!("Core Surfaces", panel_alt, "Alternate recessed or elevated sub-panel surface"),
    token!("Core Surfaces", card, "Card surface for theme cards, templates, and modal hero blocks"),
    token!("Core Surfaces", card_hover, "Hovered card surface"),
    token!("Core Surfaces", input_bg, "Text inputs, search boxes, and editable numeric fields"),
    token!("Core Surfaces", pill_bg, "Compact pill buttons, chips, and segmented controls"),
    token!("Core Surfaces", pill_hover, "Hovered pill button and chip background"),
    token!("Core Surfaces", popup_bg, "Dropdown menus, tooltips, and floating context popups"),
    token!("Core Surfaces", overlay_scrim, "Translucent backdrop behind modal dialogs (#RRGGBBAA supported)"),

    // Borders & Dividers
    token!("Borders & Dividers", border, "Standard 1px border around panels, inputs, cards, and modals"),
    token!("Borders & Dividers", border_subtle, "Soft low-emphasis border between adjacent rows or cards"),
    token!("Borders & Dividers", border_strong, "High-emphasis border for hovered or focused controls"),
    token!("Borders & Dividers", divider, "Horizontal and vertical separator rules"),

    // Text
    token!("Text", text, "Primary body and heading text"),
    token!("Text", text_muted, "Secondary descriptive text, subtitles, and metadata"),
    token!("Text", text_dim, "Low-emphasis placeholders, disabled text, and timestamps"),
    token!("Text", text_on_accent, "Foreground text and icons drawn on top of accent fills"),

    // Accents & Semantic
    token!("Accents & Semantic", accent, "Primary brand accent for active pills, CTA buttons, and focus rings"),
    token!("Accents & Semantic", accent_hover, "Hover state for primary accent buttons and links"),
    token!("Accents & Semantic", accent_soft, "Soft tinted accent background for subtle highlights (#RRGGBBAA)"),
    token!("Accents & Semantic", accent_secondary, "Secondary highlight accent for badges, playheads, and callouts"),
    token!("Accents & Semantic", success, "Positive confirmation status, connected indicators, and valid checks"),
    token!("Accents & Semantic", warning, "Caution banners, restart-required tags, and warnings"),
    token!("Accents & Semantic", danger, "Destructive actions, errors, and validation failures"),
    token!("Accents & Semantic", info, "Informational callouts and neutral status indicators"),

    // Selection & Tabs
    token!("Selection & Tabs", selection, "Selected row, text selection, and active item fill"),
    token!("Selection & Tabs", selection_text, "Text color rendered on top of selection fill"),
    token!("Selection & Tabs", tab_active, "Active dock tab and selected ribbon tab fill"),
    token!("Selection & Tabs", tab_inactive, "Inactive dock tab fill"),
    token!("Selection & Tabs", tab_hover, "Hovered dock tab fill"),
    token!("Selection & Tabs", hover, "General list row and interactive surface hover fill"),

    // Scrollbars & Controls
    token!("Scrollbars & Controls", scrollbar_bg, "Scrollbar track background"),
    token!("Scrollbars & Controls", scrollbar_thumb, "Draggable scrollbar thumb"),
    token!("Scrollbars & Controls", checkbox_bg, "Unchecked checkbox and toggle well background"),
    token!("Scrollbars & Controls", slider_track, "Unfilled slider track"),
    token!("Scrollbars & Controls", slider_fill, "Filled active portion of sliders and progress bars"),

    // Specialized Panels: Start Page
    token!("Start Page", start_sidebar, "Left navigation sidebar on the Start Page"),
    token!("Start Page", start_canvas, "Main content canvas on the Start Page"),
    token!("Start Page", start_card, "Experience and template card background on the Start Page"),
    token!("Start Page", start_card_hover, "Hovered experience and template card background"),

    // Specialized Panels: Explorer
    token!("Explorer", explorer_row_alt, "Alternating subtle row tint in the Explorer tree"),
    token!("Explorer", explorer_selected, "Selected instance row fill in the Explorer tree"),

    // Specialized Panels: Output
    token!("Output", output_info, "Informational log lines in the Output panel"),
    token!("Output", output_warn, "Warning log lines in the Output panel"),
    token!("Output", output_error, "Error log lines in the Output panel"),
    token!("Output", output_print, "Standard print() output lines in the Output panel"),

    // Specialized Panels: Animation Editor
    token!("Animation Editor", anim_bg, "Timeline canvas background in the Animation Editor"),
    token!("Animation Editor", anim_header, "Time ruler and track header bar in the Animation Editor"),
    token!("Animation Editor", anim_track_even, "Even-numbered joint track row fill"),
    token!("Animation Editor", anim_track_odd, "Odd-numbered joint track row fill"),
    token!("Animation Editor", anim_playhead, "Playhead scrubber line and handle color"),
    token!("Animation Editor", anim_keyframe, "Default keyframe diamond marker color"),
    token!("Animation Editor", anim_keyframe_selected, "Selected keyframe diamond marker color"),
    token!("Animation Editor", anim_accent, "Active tool and curve accent in the Animation Editor"),
    token!("Animation Editor", anim_event, "Animation event marker color"),

    // Specialized Panels: Script Editor
    token!("Script Editor", script_bg, "Code editor viewport background"),
    token!("Script Editor", script_gutter, "Line number gutter background"),
    token!("Script Editor", script_line_highlight, "Active cursor line highlight (#RRGGBBAA supported)"),

    // Specialized Panels: Status Bar
    token!("Status Bar", status_bar, "Bottom status bar background"),
    token!("Status Bar", status_playing, "Status bar accent tint while Play/Run simulation is active"),

    // Specialized Panels: Editor Joystick
    token!("Editor Joystick", joystick_bg, "Outer pad disc background of the Edit-mode virtual joystick"),
    token!("Editor Joystick", joystick_ring, "Outer ring border and directional tick marks of the virtual joystick"),
    token!("Editor Joystick", joystick_knob, "Resting thumb knob fill of the virtual joystick"),
    token!("Editor Joystick", joystick_accent, "Active thumb glow, pressed knob fill, and hold-to-hide progress arc"),
];

/// Formats a `Color32` as `#RRGGBB` (when opaque) or `#RRGGBBAA` (when translucent).
pub fn format_hex_color(c: Color32) -> String {
    let [r, g, b, a] = c.to_srgba_unmultiplied();
    if a == 255 {
        format!("#{:02X}{:02X}{:02X}", r, g, b)
    } else {
        format!("#{:02X}{:02X}{:02X}{:02X}", r, g, b, a)
    }
}

/// Parses `#RGB`, `#RRGGBB`, or `#RRGGBBAA` hex color strings.
pub fn parse_hex_color(raw: &str) -> Result<Color32, String> {
    let s = raw.trim();
    let hex = s
        .strip_prefix('#')
        .ok_or_else(|| format!("Color '{s}' must start with '#' (e.g. #1D63FF)"))?;
    let parse_byte = |pair: &str| -> Result<u8, String> {
        u8::from_str_radix(pair, 16).map_err(|_| format!("Invalid hex color '{s}'"))
    };
    let parse_nibble = |ch: &str| -> Result<u8, String> {
        let v = u8::from_str_radix(ch, 16).map_err(|_| format!("Invalid hex color '{s}'"))?;
        Ok((v << 4) | v)
    };
    match hex.len() {
        3 => Ok(Color32::from_rgb(
            parse_nibble(&hex[0..1])?,
            parse_nibble(&hex[1..2])?,
            parse_nibble(&hex[2..3])?,
        )),
        6 => Ok(Color32::from_rgb(
            parse_byte(&hex[0..2])?,
            parse_byte(&hex[2..4])?,
            parse_byte(&hex[4..6])?,
        )),
        8 => Ok(Color32::from_rgba_unmultiplied(
            parse_byte(&hex[0..2])?,
            parse_byte(&hex[2..4])?,
            parse_byte(&hex[4..6])?,
            parse_byte(&hex[6..8])?,
        )),
        _ => Err(format!(
            "Invalid hex color '{s}': expected #RGB, #RRGGBB, or #RRGGBBAA"
        )),
    }
}

// ------------------------------------------------------------------ Zero-Dependency XML Parser

fn strip_xml_comments(input: &str) -> Result<String, String> {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 4..];
        let Some(end) = after.find("-->") else {
            return Err("Unclosed XML comment '<!--' (missing '-->')".to_string());
        };
        rest = &after[end + 3..];
    }
    out.push_str(rest);
    Ok(out)
}

fn unescape_xml(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn parse_xml_attributes(attr_str: &str) -> Result<Vec<(String, String)>, String> {
    let mut attrs = Vec::new();
    let bytes = attr_str.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
        {
            i += 1;
        }
        let name = attr_str[name_start..i].trim();
        if name.is_empty() {
            return Err(format!("Malformed XML attribute near '{}'", &attr_str[name_start..]));
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            return Err(format!("Expected '=' after XML attribute '{name}'"));
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
            return Err(format!("Expected quoted value for XML attribute '{name}'"));
        }
        let quote = bytes[i];
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            return Err(format!("Unclosed quote in XML attribute '{name}'"));
        }
        let val = unescape_xml(&attr_str[val_start..i]);
        i += 1;
        attrs.push((name.to_string(), val));
    }
    Ok(attrs)
}

fn attr_get<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

fn slugify_theme_id(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    let base = if trimmed.is_empty() {
        "custom-theme".to_string()
    } else {
        trimmed
    };
    if matches!(base.as_str(), "dark" | "light" | "christmas" | "rose-pine") {
        format!("custom-{base}")
    } else {
        base
    }
}

/// Parses and validates a Rustudio XML theme document.
/// Any omitted `<Color>` tokens cleanly inherit from `base="dark"` or `base="light"`.
pub fn parse_xml_theme(xml: &str) -> Result<CustomTheme, String> {
    let cleaned = strip_xml_comments(xml.trim_start_matches('\u{FEFF}'))?;
    let mut rest = cleaned.as_str();

    let mut in_root = false;
    let mut saw_root = false;
    let mut saw_close_root = false;
    let mut in_colors = false;

    let mut name = String::new();
    let mut base = "dark".to_string();
    let mut author = String::new();
    let mut version = "1".to_string();
    let mut palette = dark_palette();
    let mut pending_colors: Vec<(String, Color32)> = Vec::new();

    while let Some(lt) = rest.find('<') {
        let before = rest[..lt].trim();
        if !before.is_empty() && !in_root {
            return Err(format!("Unexpected text outside <RustudioTheme>: '{before}'"));
        }
        let after_lt = &rest[lt + 1..];
        let Some(gt) = after_lt.find('>') else {
            return Err("Unclosed XML tag '<' (missing '>')".to_string());
        };
        let raw_tag = after_lt[..gt].trim();
        rest = &after_lt[gt + 1..];

        if raw_tag.is_empty() {
            return Err("Empty XML tag '<>'".to_string());
        }
        // Skip XML processing instructions like <?xml version="1.0" encoding="UTF-8"?>
        if raw_tag.starts_with('?') {
            if !raw_tag.ends_with('?') {
                return Err("Malformed XML declaration (missing '?>')".to_string());
            }
            continue;
        }
        // Closing tag
        if let Some(closing) = raw_tag.strip_prefix('/') {
            let tag_name = closing.trim();
            if tag_name.eq_ignore_ascii_case("RustudioTheme") {
                if !in_root {
                    return Err("Unexpected </RustudioTheme> without opening tag".to_string());
                }
                in_root = false;
                saw_close_root = true;
            } else if tag_name.eq_ignore_ascii_case("Colors") {
                if !in_colors {
                    return Err("Unexpected </Colors> without opening tag".to_string());
                }
                in_colors = false;
            } else if tag_name.eq_ignore_ascii_case("Color") {
                // Allowed for non-self-closing <Color name="..." value="..."></Color>
            } else {
                return Err(format!("Unknown closing XML tag '</{tag_name}>'"));
            }
            continue;
        }

        let self_closing = raw_tag.ends_with('/');
        let tag_body = raw_tag.trim_end_matches('/').trim();
        let (tag_name, attr_part) = match tag_body.find(|c: char| c.is_ascii_whitespace()) {
            Some(idx) => (&tag_body[..idx], &tag_body[idx..]),
            None => (tag_body, ""),
        };
        let attrs = parse_xml_attributes(attr_part)?;

        if tag_name.eq_ignore_ascii_case("RustudioTheme") {
            if saw_root {
                return Err("Multiple <RustudioTheme> root elements found".to_string());
            }
            saw_root = true;
            in_root = !self_closing;
            if self_closing {
                saw_close_root = true;
            }
            name = attr_get(&attrs, "name")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "<RustudioTheme> requires a non-empty 'name' attribute".to_string())?
                .to_string();
            base = attr_get(&attrs, "base")
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "dark".to_string());
            palette = match base.as_str() {
                "dark" => dark_palette(),
                "light" => light_palette(),
                other => {
                    return Err(format!(
                        "Invalid base='{other}' on <RustudioTheme> (expected 'dark' or 'light')"
                    ));
                }
            };
            author = attr_get(&attrs, "author").unwrap_or("").trim().to_string();
            version = attr_get(&attrs, "version")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("1")
                .to_string();
        } else if tag_name.eq_ignore_ascii_case("Colors") {
            if !in_root {
                return Err("<Colors> must appear inside <RustudioTheme>".to_string());
            }
            if !self_closing {
                in_colors = true;
            }
        } else if tag_name.eq_ignore_ascii_case("Color") {
            if !in_root {
                return Err("<Color> must appear inside <RustudioTheme>".to_string());
            }
            let token_name = attr_get(&attrs, "name")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "<Color> requires a 'name' attribute".to_string())?;
            let hex_val = attr_get(&attrs, "value")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("<Color name=\"{token_name}\"> requires a 'value' attribute"))?;
            let color = parse_hex_color(hex_val)?;
            pending_colors.push((token_name.to_string(), color));
        } else {
            return Err(format!("Unknown XML element '<{tag_name}>'"));
        }
    }

    if !saw_root {
        return Err("Missing <RustudioTheme> root element".to_string());
    }
    if !saw_close_root || in_root {
        return Err("Missing closing </RustudioTheme> tag".to_string());
    }
    if in_colors {
        return Err("Missing closing </Colors> tag".to_string());
    }

    for (token_name, color) in pending_colors {
        if let Some(spec) = COLOR_TOKENS
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(&token_name))
        {
            (spec.set)(&mut palette, color);
        }
        // Unknown future token names are safely ignored for forward compatibility.
    }

    Ok(CustomTheme {
        id: slugify_theme_id(&name),
        name,
        author,
        base,
        version,
        palette,
        file_path: None,
    })
}

/// Generates a richly commented, complete, valid & immediately importable `rustudio-theme-guide.xml`
/// documenting every single UI color token with Dark & Light defaults.
pub fn generate_xml_documentation() -> String {
    let dark = dark_palette();
    let light = light_palette();
    let mut out = String::with_capacity(12 * 1024);
    out.push_str(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!--
  ============================================================================
  RUSTUDIO CUSTOM XML THEME GUIDE & REFERENCE TEMPLATE
  ============================================================================

  HOW TO CREATE & IMPORT YOUR OWN THEME:
  1. Copy this file (or edit it directly) and save it with a `.xml` extension.
  2. Set `name="..."` to your theme's display name and `author="..."` to your name.
  3. Set `base="dark"` (for dark themes) or `base="light"` (for light themes).
     - Any <Color> token you OMIT automatically inherits from the chosen base theme,
       so partial themes are completely safe and will never break the UI!
     - `base="light"` also switches egui's internal widget polarity to Light mode
       for crisp shadows, text contrast, and native controls.
  4. Color values support:
     - #RGB       (e.g. #FFF)
     - #RRGGBB    (e.g. #1D63FF)
     - #RRGGBBAA  (e.g. #1D63FF33 for translucent overlays/highlights)
  5. Contrast tip: keep at least 4.5:1 contrast between `text` and `panel`/`card`,
     and keep `text_on_accent` readable over `accent`.
  6. Import via Studio Settings -> RUSTUDIO -> Themes -> "Import XML Theme File".

  NOTE: This file is itself a valid, immediately importable XML theme!
  ============================================================================
-->
<RustudioTheme name="Rustudio Custom Template" base="dark" author="Rustudio" version="1">
  <Colors>
"#,
    );

    let mut current_section = "";
    for spec in COLOR_TOKENS {
        if spec.section != current_section {
            if !current_section.is_empty() {
                out.push('\n');
            }
            current_section = spec.section;
            out.push_str(&format!("    <!-- === {} === -->\n", current_section));
        }
        let d_hex = format_hex_color((spec.get)(&dark));
        let l_hex = format_hex_color((spec.get)(&light));
        out.push_str(&format!(
            "    <!-- {} | Dark: {} | Light: {} -->\n",
            spec.desc, d_hex, l_hex
        ));
        out.push_str(&format!(
            "    <Color name=\"{}\" value=\"{}\" />\n",
            spec.name, d_hex
        ));
    }

    out.push_str("  </Colors>\n</RustudioTheme>\n");
    out
}

// ------------------------------------------------------------------ Persistence & Disk Management

/// Directory where imported user XML themes are stored (`<config_dir>/rustudio/themes`).
pub fn themes_dir() -> PathBuf {
    rustudio_core::paths::config().join("rustudio").join("themes")
}

fn load_themes_from_dir(dir: &Path) -> Vec<CustomTheme> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut themes = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_xml = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("xml"));
        if !is_xml || !path.is_file() {
            continue;
        }
        if let Ok(content) = std::fs::read_to_string(&path) {
            if let Ok(mut theme) = parse_xml_theme(&content) {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    theme.id = slugify_theme_id(stem);
                }
                theme.file_path = Some(path);
                themes.push(theme);
            }
        }
    }
    themes.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    themes
}

/// Returns all user-imported XML themes from `<config_dir>/rustudio/themes/*.xml`.
pub fn list_imported_themes() -> Vec<CustomTheme> {
    let mut s = state().write().unwrap();
    if !s.loaded_dir {
        s.imported = load_themes_from_dir(&themes_dir());
        s.loaded_dir = true;
    }
    s.imported.clone()
}

/// Forces a reload of imported themes from disk.
pub fn reload_imported_themes() {
    let mut s = state().write().unwrap();
    s.imported = load_themes_from_dir(&themes_dir());
    s.loaded_dir = true;
}

/// Imports and validates an XML theme file, saves a copy into `<config_dir>/rustudio/themes/`,
/// and returns the imported `CustomTheme`.
pub fn import_xml_theme_from_path(path: &Path) -> Result<CustomTheme, String> {
    let xml = std::fs::read_to_string(path)
        .map_err(|e| format!("Could not read '{}': {e}", path.display()))?;
    let mut theme = parse_xml_theme(&xml)?;
    let dir = themes_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Could not create themes folder '{}': {e}", dir.display()))?;
    let dest = dir.join(format!("{}.xml", theme.id));
    std::fs::write(&dest, &xml)
        .map_err(|e| format!("Could not save theme to '{}': {e}", dest.display()))?;
    theme.file_path = Some(dest);
    reload_imported_themes();
    Ok(theme)
}

/// Deletes an imported XML theme by ID. If it was active, falls back to `"dark"`.
pub fn delete_imported_theme(id: &str) -> Result<(), String> {
    let target_path = {
        let mut s = state().write().unwrap();
        if !s.loaded_dir {
            s.imported = load_themes_from_dir(&themes_dir());
            s.loaded_dir = true;
        }
        s.imported
            .iter()
            .find(|t| t.id.eq_ignore_ascii_case(id))
            .and_then(|t| t.file_path.clone())
    };
    let Some(path) = target_path else {
        return Err(format!("Theme '{id}' not found"));
    };
    std::fs::remove_file(&path)
        .map_err(|e| format!("Could not delete '{}': {e}", path.display()))?;
    let was_active = active_id().eq_ignore_ascii_case(id);
    reload_imported_themes();
    if was_active {
        let _ = set_active("dark");
    }
    Ok(())
}

/// Writes the complete XML theme documentation template to `path`.
pub fn export_xml_documentation_to_path(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    std::fs::write(path, generate_xml_documentation())
        .map_err(|e| format!("Could not write documentation to '{}': {e}", path.display()))
}

// ------------------------------------------------------------------ Unit Tests

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: Color32) -> f32 {
        0.2126 * (c.r() as f32 / 255.0)
            + 0.7152 * (c.g() as f32 / 255.0)
            + 0.0722 * (c.b() as f32 / 255.0)
    }

    #[test]
    fn builtin_palettes_have_valid_contrast_and_distinct_colors() {
        let dark = dark_palette();
        let light = light_palette();
        let xmas = christmas_palette();

        assert!(!dark.is_light);
        assert!(light.is_light);
        assert!(!xmas.is_light);

        // Distinct canvases and accents
        assert_ne!(dark.canvas, light.canvas);
        assert_ne!(dark.canvas, xmas.canvas);
        assert_ne!(dark.accent, xmas.accent);

        // Strong luminance contrast between text and panel in all three built-in palettes
        assert!(
            (luminance(dark.text) - luminance(dark.panel)).abs() > 0.5,
            "Dark theme text/panel contrast too low"
        );
        assert!(
            (luminance(light.panel) - luminance(light.text)).abs() > 0.5,
            "Light theme text/panel contrast too low"
        );
        assert!(
            (luminance(xmas.text) - luminance(xmas.panel)).abs() > 0.5,
            "Christmas theme text/panel contrast too low"
        );
    }

    #[test]
    fn parse_xml_theme_supports_hex_formats_inheritance_and_rejects_invalid() {
        // #RGB, #RRGGBB, #RRGGBBAA + base="light" inheritance
        let xml = r##"<?xml version="1.0" encoding="UTF-8"?>
        <!-- Custom test theme -->
        <RustudioTheme name="Solar Mint" base="light" author="Tester" version="2">
          <Colors>
            <Color name="canvas" value="#abc" />
            <Color name="accent" value="#123456" />
            <Color name="overlay_scrim" value="#11223380" />
          </Colors>
        </RustudioTheme>"##;

        let parsed = parse_xml_theme(xml).expect("valid XML theme should parse");
        assert_eq!(parsed.name, "Solar Mint");
        assert_eq!(parsed.id, "solar-mint");
        assert_eq!(parsed.author, "Tester");
        assert_eq!(parsed.base, "light");
        assert!(parsed.palette.is_light);
        assert_eq!(parsed.palette.canvas, Color32::from_rgb(0xAA, 0xBB, 0xCC));
        assert_eq!(parsed.palette.accent, Color32::from_rgb(0x12, 0x34, 0x56));
        assert_eq!(
            parsed.palette.overlay_scrim,
            Color32::from_rgba_unmultiplied(0x11, 0x22, 0x33, 0x80)
        );
        // Omitted token cleanly inherits from light_palette()
        assert_eq!(parsed.palette.panel, light_palette().panel);
        assert_eq!(parsed.palette.text, light_palette().text);
        assert_eq!(parsed.palette.joystick_ring, light_palette().joystick_ring);

        // Explicit joystick token overrides in XML
        let joy_xml = r##"<RustudioTheme name="Festive Joy" base="dark">
          <Colors>
            <Color name="joystick_bg" value="#10201C" />
            <Color name="joystick_ring" value="#E6BA5E" />
            <Color name="joystick_knob" value="#F5F9F7" />
            <Color name="joystick_accent" value="#C83746" />
          </Colors>
        </RustudioTheme>"##;
        let parsed_joy = parse_xml_theme(joy_xml).expect("joystick XML overrides should parse");
        assert_eq!(parsed_joy.palette.joystick_bg, Color32::from_rgb(0x10, 0x20, 0x1C));
        assert_eq!(parsed_joy.palette.joystick_ring, Color32::from_rgb(0xE6, 0xBA, 0x5E));
        assert_eq!(parsed_joy.palette.joystick_knob, Color32::from_rgb(0xF5, 0xF9, 0xF7));
        assert_eq!(parsed_joy.palette.joystick_accent, Color32::from_rgb(0xC8, 0x37, 0x46));

        // base="dark" inheritance
        let dark_partial = r##"<RustudioTheme name="Midnight" base="dark"><Colors><Color name="accent" value="#FF00AA" /></Colors></RustudioTheme>"##;
        let parsed_dark = parse_xml_theme(dark_partial).expect("dark partial should parse");
        assert!(!parsed_dark.palette.is_light);
        assert_eq!(parsed_dark.palette.accent, Color32::from_rgb(0xFF, 0x00, 0xAA));
        assert_eq!(parsed_dark.palette.canvas, dark_palette().canvas);

        // Reject malformed XML and invalid hex cleanly
        assert!(parse_xml_theme("not xml at all").is_err());
        assert!(parse_xml_theme(r#"<RustudioTheme name="Bad"><Colors><Color name="canvas" value="123456" /></Colors></RustudioTheme>"#).is_err());
        assert!(parse_xml_theme(r##"<RustudioTheme name="Bad"><Colors><Color name="canvas" value="#ZZZZZZ" /></Colors></RustudioTheme>"##).is_err());
        assert!(parse_xml_theme(r##"<RustudioTheme name="Bad" base="neon"><Colors/></RustudioTheme>"##).is_err());
        assert!(parse_xml_theme(r#"<RustudioTheme name="Unclosed"><Colors>"#).is_err());
    }

    #[test]
    fn generate_xml_documentation_round_trips_and_covers_all_tokens() {
        let doc = generate_xml_documentation();
        let parsed = parse_xml_theme(&doc).expect("generated XML docs must be a valid theme");
        assert_eq!(parsed.palette, dark_palette());
        for spec in COLOR_TOKENS {
            let needle = format!("name=\"{}\"", spec.name);
            assert!(
                doc.contains(&needle),
                "XML documentation missing token '{}'",
                spec.name
            );
        }
    }

    #[test]
    fn christmas_season_date_window() {
        // Dec 1 through Dec 31 -> true
        for day in 1..=31 {
            assert!(
                is_christmas_season_for_date(12, day),
                "Dec {day} should be Christmas season"
            );
        }
        // Jan 1 -> true
        assert!(is_christmas_season_for_date(1, 1));
        // Jan 2 through Nov 30 -> false
        assert!(!is_christmas_season_for_date(1, 2));
        assert!(!is_christmas_season_for_date(2, 14));
        assert!(!is_christmas_season_for_date(7, 4));
        assert!(!is_christmas_season_for_date(11, 30));
    }

    fn assert_visuals_match_palette(v: &egui::Visuals, p: &ThemePalette) {
        assert_eq!(v.dark_mode, !p.is_light);
        assert_eq!(v.override_text_color, Some(p.text));
        assert_eq!(v.hyperlink_color, p.accent);
        assert_eq!(v.faint_bg_color, p.chrome);
        assert_eq!(v.extreme_bg_color, p.input_bg);
        assert_eq!(v.code_bg_color, p.script_bg);
        assert_eq!(v.warn_fg_color, p.warning);
        assert_eq!(v.error_fg_color, p.danger);
        assert_eq!(v.window_fill, p.popup_bg);
        assert_eq!(v.window_stroke, Stroke::new(1.0, p.border));
        assert_eq!(v.panel_fill, p.panel);
        assert_eq!(v.selection.bg_fill, p.selection);
        assert_eq!(v.selection.stroke, Stroke::new(1.0, p.accent));

        assert_eq!(v.widgets.noninteractive.bg_fill, p.panel);
        assert_eq!(v.widgets.noninteractive.weak_bg_fill, p.panel);
        assert_eq!(v.widgets.noninteractive.bg_stroke, Stroke::new(1.0, p.divider));
        assert_eq!(v.widgets.noninteractive.fg_stroke, Stroke::new(1.0, p.text));

        assert_eq!(v.widgets.inactive.bg_fill, p.checkbox_bg);
        assert_eq!(v.widgets.inactive.weak_bg_fill, p.pill_bg);
        assert_eq!(v.widgets.inactive.bg_stroke, Stroke::new(1.0, p.border));
        assert_eq!(v.widgets.inactive.fg_stroke, Stroke::new(1.0, p.text));

        assert_eq!(v.widgets.hovered.bg_fill, p.hover);
        assert_eq!(v.widgets.hovered.weak_bg_fill, p.pill_hover);
        assert_eq!(v.widgets.hovered.bg_stroke, Stroke::new(1.0, p.border_strong));
        assert_eq!(v.widgets.hovered.fg_stroke, Stroke::new(1.0, p.text));

        assert_eq!(v.widgets.active.bg_fill, p.selection);
        assert_eq!(v.widgets.active.weak_bg_fill, p.selection);
        assert_eq!(v.widgets.active.bg_stroke, Stroke::new(1.0, p.accent));
        assert_eq!(v.widgets.active.fg_stroke, Stroke::new(1.0, p.selection_text));

        assert_eq!(v.widgets.open.bg_fill, p.tab_active);
        assert_eq!(v.widgets.open.weak_bg_fill, p.tab_active);
        assert_eq!(v.widgets.open.bg_stroke, Stroke::new(1.0, p.border));
        assert_eq!(v.widgets.open.fg_stroke, Stroke::new(1.0, p.text));
    }

    #[test]
    fn visuals_syncs_all_fields_for_dark_light_christmas_and_custom_xml() {
        let dark = dark_palette();
        let light = light_palette();
        let xmas = christmas_palette();
        let custom_xml = r##"<?xml version="1.0" encoding="UTF-8"?>
        <RustudioTheme name="Amber Slate" base="dark" author="Test" version="1">
          <Colors>
            <Color name="panel" value="#1D1A18" />
            <Color name="popup_bg" value="#24201D" />
            <Color name="script_bg" value="#151311" />
            <Color name="accent" value="#FF8A00" />
            <Color name="warning" value="#FFD166" />
            <Color name="danger" value="#EF476F" />
            <Color name="checkbox_bg" value="#2D2724" />
            <Color name="pill_bg" value="#322B27" />
          </Colors>
        </RustudioTheme>"##;
        let custom = parse_xml_theme(custom_xml).expect("custom XML theme should parse");

        let v_dark = visuals_for(&dark);
        let v_light = visuals_for(&light);
        let v_xmas = visuals_for(&xmas);
        let v_custom = visuals_for(&custom.palette);

        assert_visuals_match_palette(&v_dark, &dark);
        assert_visuals_match_palette(&v_light, &light);
        assert_visuals_match_palette(&v_xmas, &xmas);
        assert_visuals_match_palette(&v_custom, &custom.palette);

        // Distinct visuals across all four themes
        assert_ne!(v_dark.panel_fill, v_light.panel_fill);
        assert_ne!(v_dark.panel_fill, v_xmas.panel_fill);
        assert_ne!(v_dark.panel_fill, v_custom.panel_fill);
        assert_ne!(v_xmas.panel_fill, v_custom.panel_fill);
        assert_ne!(v_dark.hyperlink_color, v_xmas.hyperlink_color);
        assert_ne!(v_dark.hyperlink_color, v_custom.hyperlink_color);
        assert_ne!(v_dark.popup_shadow.color, v_light.popup_shadow.color);
    }

    #[test]
    fn apply_to_egui_syncs_context_theme_and_visuals() {
        let ctx = egui::Context::default();
        let prev = active_id();

        assert!(set_active_internal("light", false));
        apply_to_egui(&ctx);
        assert_eq!(ctx.theme(), egui::Theme::Light);
        assert_visuals_match_palette(&ctx.global_style().visuals, &light_palette());
        assert!(rustudio_engine::theme::current().is_light);

        assert!(set_active_internal("christmas", false));
        apply_to_egui(&ctx);
        assert_eq!(ctx.theme(), egui::Theme::Dark);
        assert_visuals_match_palette(&ctx.global_style().visuals, &christmas_palette());
        assert!(!rustudio_engine::theme::current().is_light);

        let _ = set_active_internal(&prev, false);
    }
}
