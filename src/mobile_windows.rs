//! Touch-friendly floating editor windows for Android (`NativeActivity`) and desktop.
//!
//! Because Android's single-window `NativeActivity` cannot spawn OS-level child
//! viewports, editor panels (Explorer, Properties, Output, Toolbox, Terrain
//! Editor, Asset Manager, File Sync, Avatar Settings, MicroProfiler, Scripts,
//! Plugins) are hosted inside `egui::Area` layers on `egui::Order::Middle`.
//!
//! Each floating window supports:
//! - Dragging via a touch-sized title bar (`34.0` pt touch / `28.0` pt desktop).
//! - Tap-to-collapse on the title bar (with `<= 10.0` pt touch slop and
//!   exclusion of title-bar action buttons), collapsing into a compact title
//!   strip (`150..=240` pt wide) at the exact same position while preserving
//!   expanded dimensions and panel identity.
//! - Resizing via a `22.0` pt bottom-right touch grip plus right/bottom edges,
//!   enforcing `min_size` and screen bounds.
//! - Automatic clamping to usable screen bounds so title bars can never escape
//!   off-screen across drags, resizes, orientation changes, or zoom changes.
//! - Z-order focus promotion on interaction and deterministic back-to-front
//!   rendering.
//! - Non-overlapping default placement so Output, Explorer, and Properties can
//!   coexist cleanly around the 3D viewport.

use std::collections::HashMap;

use egui::{
    Align2, CornerRadius, CursorIcon, FontId, Id, Order, Pos2, Rect, Sense, Stroke,
    StrokeKind, UiBuilder, Vec2,
};
use serde::{Deserialize, Serialize};

use crate::app::Tab;
use crate::layout_store::SavedTab;

/// Title-bar height in touch / Android mode (logical points).
pub const TITLE_BAR_HEIGHT_TOUCH: f32 = 34.0;
/// Title-bar height in desktop / pointer mode (logical points).
pub const TITLE_BAR_HEIGHT_DESKTOP: f32 = 28.0;
/// Maximum pointer travel (in logical points) still treated as a title-bar tap
/// rather than a drag gesture.
pub const TITLE_TAP_SLOP: f32 = 10.0;
/// Minimum width of a collapsed title strip.
pub const COLLAPSED_MIN_WIDTH: f32 = 150.0;
/// Maximum width of a collapsed title strip.
pub const COLLAPSED_MAX_WIDTH: f32 = 240.0;
/// Default minimum expanded window dimensions (`[width, height]`).
pub const DEFAULT_MIN_SIZE: [f32; 2] = [176.0, 116.0];
/// Touch-friendly bottom-right corner resize hit target size.
pub const RESIZE_CORNER_HIT: f32 = 36.0;
/// Edge resize strip thickness in touch mode.
pub const RESIZE_EDGE_HIT_TOUCH: f32 = 18.0;
/// Edge resize strip thickness in desktop mode.
pub const RESIZE_EDGE_HIT_DESKTOP: f32 = 8.0;

const WINDOW_CORNER_RADIUS: u8 = 6;
const PLACEMENT_MARGIN: f32 = 10.0;
const PLACEMENT_GAP: f32 = 8.0;
/// Fast ease-out cubic animation duration (155ms) for window appear and collapse/expand.
const WINDOW_ANIM_SECS: f32 = 0.155;
/// Fast ease-out cubic animation duration (145ms) for focus border/chrome transitions.
const FOCUS_ANIM_SECS: f32 = 0.145;

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

#[inline]
fn lerp_color(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
    let lerp = |u: u8, v: u8| -> u8 { (u as f32 + (v as f32 - u as f32) * t).round() as u8 };
    egui::Color32::from_rgba_unmultiplied(
        lerp(a.r(), b.r()),
        lerp(a.g(), b.g()),
        lerp(a.b(), b.b()),
        lerp(a.a(), b.a()),
    )
}

fn default_min_size() -> [f32; 2] {
    DEFAULT_MIN_SIZE
}

/// Returns the title-bar height for the current input mode.
pub fn title_bar_height(touch_mode: bool) -> f32 {
    if touch_mode {
        TITLE_BAR_HEIGHT_TOUCH
    } else {
        TITLE_BAR_HEIGHT_DESKTOP
    }
}

/// Returns the compact strip width when a window of `expanded_width` is collapsed.
pub fn collapsed_width(expanded_width: f32) -> f32 {
    let w = if expanded_width.is_finite() {
        expanded_width
    } else {
        COLLAPSED_MAX_WIDTH
    };
    w.clamp(COLLAPSED_MIN_WIDTH, COLLAPSED_MAX_WIDTH)
}

/// Stable floating-window identifier for a [`Tab`].
///
/// Built-in panels use their canonical [`Tab::key`] (`"explorer"`, `"output"`,
/// `"properties"`, etc.). Script tabs include their instance `Ref` so multiple
/// scripts can float concurrently.
pub fn window_id_for_tab(tab: &Tab) -> String {
    match tab {
        Tab::Script(r) => format!("script:{r:?}"),
        Tab::Plugin(n) => {
            let k = tab.key();
            if k == "plugin:" || k.is_empty() {
                format!("plugin:{n}")
            } else {
                k.to_string()
            }
        }
        other => other.key().to_string(),
    }
}

/// Distinguishes a title-bar tap (toggle collapse) from a drag or a click on
/// title-bar action buttons (Dock / Close).
pub fn is_title_tap(
    press_origin: Pos2,
    release_pos: Pos2,
    total_drag_distance: f32,
    button_rects: &[Rect],
) -> bool {
    if !press_origin.is_finite()
        || !release_pos.is_finite()
        || !total_drag_distance.is_finite()
    {
        return false;
    }
    if button_rects
        .iter()
        .any(|r| r.contains(press_origin) || r.contains(release_pos))
    {
        return false;
    }
    press_origin.distance(release_pos) <= TITLE_TAP_SLOP && total_drag_distance <= TITLE_TAP_SLOP
}

/// Runtime state of a single floating editor window.
#[derive(Debug, Clone, PartialEq)]
pub struct FloatingWindowState {
    /// Stable window key (e.g. `"output"`, `"properties"`, `"script:..."`).
    pub id: String,
    /// Hosted editor tab.
    pub tab: Tab,
    /// Display title shown in the title bar.
    pub title: String,
    /// Top-left position in logical points.
    pub pos: [f32; 2],
    /// Expanded dimensions (`[width, height]`), preserved across collapse/expand.
    pub size: [f32; 2],
    /// Minimum expanded dimensions (`[width, height]`).
    pub min_size: [f32; 2],
    /// Whether the window is currently collapsed to a compact title strip.
    pub collapsed: bool,
    /// Whether the window is minimized to its side-edge collapse rail.
    pub minimized: bool,
    /// Remembered edge rail side (`Left`, `Right`, or `Bottom`) when minimized.
    pub rail_side: Option<crate::panels::RailSide>,
    /// Monotonically increasing focus order (higher renders on top).
    pub z_order: u64,
}

impl FloatingWindowState {
    /// Returns which edge rail (`Left`, `Right`, or `Bottom`) this window belongs to when minimized.
    pub fn effective_rail_side(&self) -> crate::panels::RailSide {
        self.rail_side
            .unwrap_or_else(|| crate::panels::default_rail_side(self.tab.key()))
    }

    /// Current visible dimensions, accounting for `collapsed` state.
    pub fn visible_size(&self, title_h: f32) -> Vec2 {
        if self.collapsed {
            Vec2::new(collapsed_width(self.size[0]), title_h)
        } else {
            Vec2::new(self.size[0], self.size[1])
        }
    }

    /// Current visible screen rectangle, accounting for `collapsed` state.
    pub fn visible_rect(&self, title_h: f32) -> Rect {
        Rect::from_min_size(Pos2::new(self.pos[0], self.pos[1]), self.visible_size(title_h))
    }

    /// Title-bar rectangle in screen coordinates.
    pub fn title_rect(&self, title_h: f32) -> Rect {
        let vis = self.visible_size(title_h);
        Rect::from_min_size(Pos2::new(self.pos[0], self.pos[1]), Vec2::new(vis.x, title_h))
    }

    /// Body rectangle in screen coordinates, or `None` when collapsed.
    pub fn body_rect(&self, title_h: f32) -> Option<Rect> {
        if self.collapsed {
            return None;
        }
        let min = Pos2::new(self.pos[0], self.pos[1] + title_h);
        let max = Pos2::new(self.pos[0] + self.size[0], self.pos[1] + self.size[1]);
        if max.x > min.x && max.y > min.y {
            Some(Rect::from_min_max(min, max))
        } else {
            None
        }
    }

    /// Clamps this window's size and position so its visible rect (expanded or
    /// collapsed) stays completely inside `bounds`.
    pub fn clamp_to_bounds(&mut self, bounds: Rect, title_h: f32) {
        if !bounds.is_finite() || bounds.width() <= 0.0 || bounds.height() <= 0.0 {
            return;
        }
        let title_h = if title_h.is_finite() && title_h > 0.0 {
            title_h
        } else {
            TITLE_BAR_HEIGHT_DESKTOP
        };

        // Sanitize min_size.
        let min_w = if self.min_size[0].is_finite() {
            self.min_size[0].max(120.0)
        } else {
            DEFAULT_MIN_SIZE[0]
        };
        let min_h = if self.min_size[1].is_finite() {
            self.min_size[1].max(title_h)
        } else {
            DEFAULT_MIN_SIZE[1].max(title_h)
        };
        self.min_size = [min_w, min_h];

        // Sanitize & clamp expanded size to fit within bounds.
        let eff_min_w = min_w.min(bounds.width());
        let eff_min_h = min_h.min(bounds.height());
        let raw_w = if self.size[0].is_finite() {
            self.size[0]
        } else {
            DEFAULT_MIN_SIZE[0]
        };
        let raw_h = if self.size[1].is_finite() {
            self.size[1]
        } else {
            DEFAULT_MIN_SIZE[1]
        };
        self.size[0] = raw_w.clamp(eff_min_w, bounds.width());
        self.size[1] = raw_h.clamp(eff_min_h, bounds.height());

        // Clamp position against the currently visible dimensions so the title
        // bar can never escape off-screen.
        let vis_w = if self.collapsed {
            collapsed_width(self.size[0]).min(bounds.width())
        } else {
            self.size[0]
        };
        let vis_h = if self.collapsed {
            title_h.min(bounds.height())
        } else {
            self.size[1]
        };

        let raw_x = if self.pos[0].is_finite() {
            self.pos[0]
        } else {
            bounds.min.x
        };
        let raw_y = if self.pos[1].is_finite() {
            self.pos[1]
        } else {
            bounds.min.y
        };
        let max_x = (bounds.max.x - vis_w).max(bounds.min.x);
        let max_y = (bounds.max.y - vis_h).max(bounds.min.y);
        self.pos[0] = raw_x.clamp(bounds.min.x, max_x);
        self.pos[1] = raw_y.clamp(bounds.min.y, max_y);
    }

    /// Moves the window by `delta` and clamps it inside `bounds`.
    pub fn drag_by(&mut self, delta: Vec2, bounds: Rect, title_h: f32) {
        if !delta.is_finite() {
            return;
        }
        self.pos[0] += delta.x;
        self.pos[1] += delta.y;
        self.clamp_to_bounds(bounds, title_h);
    }

    /// Resizes an expanded window by `delta`, enforcing `min_size` and `bounds`.
    /// No-op while collapsed.
    pub fn resize_by(&mut self, delta: Vec2, bounds: Rect, title_h: f32) {
        if self.collapsed
            || !delta.is_finite()
            || !bounds.is_finite()
            || bounds.width() <= 0.0
            || bounds.height() <= 0.0
        {
            return;
        }
        if !self.pos[0].is_finite()
            || !self.pos[1].is_finite()
            || !self.size[0].is_finite()
            || !self.size[1].is_finite()
            || !title_h.is_finite()
        {
            self.clamp_to_bounds(bounds, title_h);
        }
        let max_w = (bounds.max.x - self.pos[0]).clamp(0.0, bounds.width());
        let max_h = (bounds.max.y - self.pos[1]).clamp(0.0, bounds.height());
        let min_w = self.min_size[0].min(max_w);
        let min_h = self.min_size[1].max(title_h).min(max_h);

        self.size[0] = (self.size[0] + delta.x).clamp(min_w, max_w);
        self.size[1] = (self.size[1] + delta.y).clamp(min_h, max_h);
        self.clamp_to_bounds(bounds, title_h);
    }
}

/// Serializable representation of a floating window for `layout.json`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SavedFloatingWindow {
    pub id: String,
    pub tab: SavedTab,
    pub title: String,
    pub pos: [f32; 2],
    pub size: [f32; 2],
    #[serde(default = "default_min_size")]
    pub min_size: [f32; 2],
    #[serde(default)]
    pub collapsed: bool,
    #[serde(default)]
    pub minimized: bool,
    #[serde(default)]
    pub rail_side: Option<crate::panels::RailSide>,
    #[serde(default)]
    pub z_order: u64,
}

/// Action emitted by [`MobileWindowManager::show`] when the user docks back or
/// closes a floating window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobileWindowAction {
    /// User tapped the Dock-back button to return the tab to the main dock.
    DockBack(Tab),
    /// User tapped the Close button (`×`).
    Closed(Tab),
}

/// Computed sub-rectangles of a window's title bar.
#[derive(Debug, Clone, Copy)]
pub struct TitleBarLayout {
    pub title_rect: Rect,
    pub chevron_rect: Rect,
    pub title_text_rect: Rect,
    pub drag_rect: Rect,
    pub min_rect: Rect,
    pub dock_rect: Rect,
    pub close_rect: Rect,
}

impl TitleBarLayout {
    /// Computes deterministic touch- or desktop-sized title-bar hit rectangles.
    pub fn compute(title_rect: Rect, touch_mode: bool) -> Self {
        let narrow = title_rect.width() < 200.0;
        let close_w = if touch_mode { if narrow { 26.0 } else { 32.0 } } else { if narrow { 22.0 } else { 26.0 } };
        let dock_w = if touch_mode { if narrow { 38.0 } else { 46.0 } } else { if narrow { 34.0 } else { 40.0 } };
        let min_w = if touch_mode { if narrow { 26.0 } else { 32.0 } } else { if narrow { 22.0 } else { 26.0 } };
        let pad_x = 4.0;
        let pad_y = 3.0;
        let gap = 3.0;

        let btn_top = title_rect.min.y + pad_y;
        let btn_bottom = (title_rect.max.y - pad_y).max(btn_top + 14.0);

        let close_max_x = (title_rect.max.x - pad_x).max(title_rect.min.x);
        let close_min_x = (close_max_x - close_w).max(title_rect.min.x);
        let close_rect =
            Rect::from_min_max(Pos2::new(close_min_x, btn_top), Pos2::new(close_max_x, btn_bottom));

        let dock_max_x = (close_rect.min.x - gap).max(title_rect.min.x);
        let dock_min_x = (dock_max_x - dock_w).max(title_rect.min.x);
        let dock_rect =
            Rect::from_min_max(Pos2::new(dock_min_x, btn_top), Pos2::new(dock_max_x, btn_bottom));

        let min_max_x = (dock_rect.min.x - gap).max(title_rect.min.x);
        let min_min_x = (min_max_x - min_w).max(title_rect.min.x);
        let min_rect =
            Rect::from_min_max(Pos2::new(min_min_x, btn_top), Pos2::new(min_max_x, btn_bottom));

        let chevron_min_x = title_rect.min.x + 6.0;
        let chevron_max_x = (chevron_min_x + 16.0).min(min_rect.min.x);
        let chevron_rect = Rect::from_min_max(
            Pos2::new(chevron_min_x, title_rect.min.y),
            Pos2::new(chevron_max_x.max(chevron_min_x), title_rect.max.y),
        );

        let drag_max_x = (min_rect.min.x - 2.0).max(title_rect.min.x);
        let drag_rect = Rect::from_min_max(
            title_rect.min,
            Pos2::new(drag_max_x, title_rect.max.y),
        );

        let text_min_x = (chevron_rect.max.x + 4.0).min(drag_max_x);
        let text_max_x = (min_rect.min.x - 6.0).max(text_min_x);
        let title_text_rect = Rect::from_min_max(
            Pos2::new(text_min_x, title_rect.min.y),
            Pos2::new(text_max_x, title_rect.max.y),
        );

        Self {
            title_rect,
            chevron_rect,
            title_text_rect,
            drag_rect,
            min_rect,
            dock_rect,
            close_rect,
        }
    }

    /// Action button rects excluded from title-bar tap-to-collapse.
    pub fn button_rects(&self) -> [Rect; 3] {
        [self.min_rect, self.dock_rect, self.close_rect]
    }
}

#[derive(Debug, Clone, Copy)]
struct TitlePressState {
    press_origin: Pos2,
    start_window_pos: [f32; 2],
    accumulated_dist: f32,
    moved_beyond_slop: bool,
}

/// Computes a clean, non-overlapping default `(pos, size)` for a floating panel
/// inside `bounds` given any `existing` floating windows.
///
/// Layout conventions:
/// - `explorer`: top-right column.
/// - `properties`, `file_sync`: bottom-right column (below Explorer).
/// - `output`, `avatar_settings`, `asset_manager`, `microprofiler`: bottom-left /
///   bottom-center, leaving the right column and upper 3D viewport clear.
/// - `toolbox`, `terrain_editor`: top-left column, staying above Output.
/// - `script` / plugin / other panels: centered-left with cascading offset.
pub fn default_placement_for(
    tab_key: &str,
    bounds: Rect,
    existing: &[FloatingWindowState],
) -> (Pos2, Vec2) {
    if !bounds.is_finite() || bounds.width() <= 0.0 || bounds.height() <= 0.0 {
        return (Pos2::ZERO, Vec2::new(DEFAULT_MIN_SIZE[0], DEFAULT_MIN_SIZE[1]));
    }

    let w_avail = (bounds.width() - 2.0 * PLACEMENT_MARGIN).max(DEFAULT_MIN_SIZE[0].min(bounds.width()));
    let h_avail = (bounds.height() - 2.0 * PLACEMENT_MARGIN).max(DEFAULT_MIN_SIZE[1].min(bounds.height()));

    let right_col_w = (bounds.width() * 0.28).clamp(240.0, 340.0).min(w_avail);
    let left_col_w = (bounds.width() * 0.26).clamp(240.0, 320.0).min(w_avail);
    let bottom_h = (bounds.height() * 0.28).clamp(140.0, 240.0).min(h_avail);
    let right_top_h = ((h_avail - PLACEMENT_GAP) * 0.48)
        .clamp(150.0, 360.0)
        .min(h_avail);
    let right_bot_h = (h_avail - right_top_h - PLACEMENT_GAP)
        .clamp(150.0, 360.0)
        .min(h_avail);

    let (pref_pos, pref_size) = match tab_key {
        "explorer" => {
            let size = Vec2::new(right_col_w, right_top_h);
            let pos = Pos2::new(bounds.min.x + PLACEMENT_MARGIN, bounds.min.y + PLACEMENT_MARGIN);
            (pos, size)
        }
        "properties" | "file_sync" => {
            // Stack cleanly below an existing Explorer window if present, otherwise
            // anchor to the bottom-right so Explorer can still open above it.
            let explorer_bottom = existing
                .iter()
                .filter(|w| !w.minimized)
                .find(|w| w.id == "explorer" || w.tab.key() == "explorer")
                .map(|w| w.pos[1] + w.size[1]);
            let (y, h) = if let Some(exp_bot) = explorer_bottom {
                let top = exp_bot + PLACEMENT_GAP;
                let rem = (bounds.max.y - PLACEMENT_MARGIN - top).max(DEFAULT_MIN_SIZE[1].min(h_avail));
                let h = rem.clamp(140.0, 380.0).min(h_avail);
                (top.min(bounds.max.y - PLACEMENT_MARGIN - h), h)
            } else {
                let h = right_bot_h;
                (bounds.max.y - PLACEMENT_MARGIN - h, h)
            };
            let size = Vec2::new(right_col_w, h);
            let pos = Pos2::new(bounds.max.x - PLACEMENT_MARGIN - size.x, y);
            (pos, size)
        }
        "output" | "avatar_settings" | "asset_manager" | "microprofiler" => {
            // Stay to the left of the right-side column so Output + Properties + Explorer
            // never overlap on standard landscape or tablet viewports.
            let max_left_span = (bounds.width() - right_col_w - 2.0 * PLACEMENT_MARGIN - PLACEMENT_GAP)
                .max(DEFAULT_MIN_SIZE[0].min(w_avail));
            let w = (bounds.width() * 0.48)
                .clamp(260.0, 560.0)
                .min(max_left_span)
                .min(w_avail);
            let h = bottom_h;
            let pos = Pos2::new(
                bounds.min.x + PLACEMENT_MARGIN,
                bounds.max.y - PLACEMENT_MARGIN - h,
            );
            (pos, Vec2::new(w, h))
        }
        "toolbox" | "terrain_editor" => {
            // Top-left, leaving vertical room for Output at bottom-left.
            let max_top_h = (h_avail - bottom_h - PLACEMENT_GAP).max(DEFAULT_MIN_SIZE[1].min(h_avail));
            let h = (h_avail * 0.56).clamp(180.0, 380.0).min(max_top_h).min(h_avail);
            let size = Vec2::new(left_col_w, h);
            let pos = Pos2::new(bounds.min.x + PLACEMENT_MARGIN, bounds.min.y + PLACEMENT_MARGIN);
            (pos, size)
        }
        _ => {
            // Scripts, plugins, and other panels: comfortably sized near center-left.
            let w = (bounds.width() * 0.46).clamp(300.0, 620.0).min(w_avail);
            let h = (bounds.height() * 0.54).clamp(220.0, 460.0).min(h_avail);
            let x = bounds.min.x + ((bounds.width() - w) * 0.35).max(PLACEMENT_MARGIN);
            let y = bounds.min.y + ((bounds.height() - h) * 0.25).max(PLACEMENT_MARGIN);
            (Pos2::new(x, y), Vec2::new(w, h))
        }
    };

    let size = Vec2::new(
        pref_size.x.clamp(DEFAULT_MIN_SIZE[0].min(bounds.width()), bounds.width()),
        pref_size.y.clamp(DEFAULT_MIN_SIZE[1].min(bounds.height()), bounds.height()),
    );
    let clamp_pos = |p: Pos2| -> Pos2 {
        Pos2::new(
            p.x.clamp(bounds.min.x, (bounds.max.x - size.x).max(bounds.min.x)),
            p.y.clamp(bounds.min.y, (bounds.max.y - size.y).max(bounds.min.y)),
        )
    };

    let primary = clamp_pos(pref_pos);
    let existing_rects: Vec<Rect> = existing
        .iter()
        .filter(|w| !w.minimized)
        .map(|w| {
            let vis = if w.collapsed {
                Vec2::new(collapsed_width(w.size[0]), TITLE_BAR_HEIGHT_TOUCH)
            } else {
                Vec2::new(w.size[0], w.size[1])
            };
            Rect::from_min_size(Pos2::new(w.pos[0], w.pos[1]), vis)
        })
        .collect();

    if overlap_area(Rect::from_min_size(primary, size), &existing_rects) <= 1.0 {
        return (primary, size);
    }

    // Try candidate non-overlapping / cascaded positions and pick the least overlapping.
    let step = 28.0;
    let mut candidates = vec![primary];
    for k in 1..=6 {
        let offset = step * k as f32;
        candidates.push(clamp_pos(primary + Vec2::new(offset, offset)));
        candidates.push(clamp_pos(primary + Vec2::new(offset, 0.0)));
        candidates.push(clamp_pos(primary + Vec2::new(-offset, 0.0)));
        candidates.push(clamp_pos(primary + Vec2::new(0.0, -offset)));
    }

    let mut best_pos = primary;
    let mut best_overlap = overlap_area(Rect::from_min_size(primary, size), &existing_rects);
    for cand in candidates {
        let ov = overlap_area(Rect::from_min_size(cand, size), &existing_rects);
        if ov + 0.5 < best_overlap {
            best_overlap = ov;
            best_pos = cand;
            if best_overlap <= 1.0 {
                break;
            }
        }
    }

    (best_pos, size)
}

fn overlap_area(candidate: Rect, others: &[Rect]) -> f32 {
    others
        .iter()
        .map(|other| {
            let inter = candidate.intersect(*other);
            if inter.is_positive() {
                inter.width() * inter.height()
            } else {
                0.0
            }
        })
        .sum()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowGestureKind {
    Move,
    ResizeSE,
    ResizeE,
    ResizeS,
}

#[derive(Debug, Clone)]
struct ActiveWindowGesture {
    win_id: String,
    kind: WindowGestureKind,
    pointer_origin: Pos2,
    start_pos: [f32; 2],
    start_size: [f32; 2],
}

/// Manages all touch-friendly floating editor windows inside the main viewport.
#[derive(Debug, Clone)]
pub struct MobileWindowManager {
    windows: Vec<FloatingWindowState>,
    next_z: u64,
    touch_mode: bool,
    title_press: HashMap<String, TitlePressState>,
    /// Active drag/resize gesture applied pre-layout for 0-frame lag and zero clamp drift.
    active_gesture: Option<ActiveWindowGesture>,
    /// Preserves each window's preferred expanded height across transient
    /// viewport shrinks (e.g. Android soft keyboard open/close).
    preferred_height: HashMap<String, f32>,
    /// Window IDs that just opened or restored and should play their 155ms entrance animation.
    newly_opened: Vec<String>,
    /// Reusable z-order sorting buffer to avoid per-frame `Vec` allocations in `show()`.
    order_buf: Vec<usize>,
}

impl Default for MobileWindowManager {
    fn default() -> Self {
        Self::new()
    }
}

impl MobileWindowManager {
    /// Creates an empty manager. `touch_mode` defaults to `true` on Android and
    /// `false` on desktop platforms.
    pub fn new() -> Self {
        Self {
            windows: Vec::new(),
            next_z: 1,
            touch_mode: cfg!(target_os = "android"),
            title_press: HashMap::new(),
            active_gesture: None,
            preferred_height: HashMap::new(),
            newly_opened: Vec::new(),
            order_buf: Vec::new(),
        }
    }

    /// Builder-style override for touch vs desktop chrome metrics.
    pub fn with_touch_mode(mut self, touch_mode: bool) -> Self {
        self.touch_mode = touch_mode;
        self
    }

    /// Updates touch vs desktop chrome metrics at runtime.
    pub fn set_touch_mode(&mut self, touch_mode: bool) {
        self.touch_mode = touch_mode;
    }

    /// Whether touch-sized chrome metrics are active.
    pub fn touch_mode(&self) -> bool {
        self.touch_mode
    }

    /// Current title-bar height in logical points.
    pub fn current_title_bar_height(&self) -> f32 {
        title_bar_height(self.touch_mode)
    }

    /// Read-only slice of all open floating windows.
    pub fn windows(&self) -> &[FloatingWindowState] {
        &self.windows
    }

    /// Mutable slice of all open floating windows.
    pub fn windows_mut(&mut self) -> &mut [FloatingWindowState] {
        &mut self.windows
    }

    /// Number of open floating windows.
    pub fn len(&self) -> usize {
        self.windows.len()
    }

    /// Whether no floating windows are open.
    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    /// Looks up a floating window by `id` (or fallback `tab.key()`).
    pub fn get(&self, key: &str) -> Option<&FloatingWindowState> {
        self.find_index(key).map(|i| &self.windows[i])
    }

    /// Returns `true` if a floating window matching `key` is open.
    pub fn contains(&self, key: &str) -> bool {
        self.find_index(key).is_some()
    }

    /// Returns `true` if a floating window hosting `tab` is open.
    pub fn contains_tab(&self, tab: &Tab) -> bool {
        if self.windows.is_empty() {
            return false;
        }
        if self.windows.iter().any(|w| w.tab == *tab) {
            return true;
        }
        let id = window_id_for_tab(tab);
        self.windows.iter().any(|w| w.id == id)
    }

    /// Returns the `id` of the topmost (highest `z_order`) floating window.
    pub fn focused_id(&self) -> Option<&str> {
        self.windows
            .iter()
            .filter(|w| !w.minimized)
            .max_by_key(|w| w.z_order)
            .map(|w| w.id.as_str())
    }

    /// Promotes the window matching `key` to the front of the z-order stack.
    pub fn focus(&mut self, key: &str) -> bool {
        if let Some(idx) = self.find_index(key) {
            let z = self.alloc_z();
            self.windows[idx].z_order = z;
            true
        } else {
            false
        }
    }

    /// Opens `tab` as a floating window, or focuses (and expands) it if already open.
    pub fn open_or_focus(&mut self, tab: Tab, title: String, bounds: Rect) {
        self.open_or_focus_with_size(tab, title, bounds, None, None);
    }

    /// Opens `tab` as a floating window with an optional requested initial size
    /// and position (used by plugin `DockWidgetPluginGui` float widgets and
    /// Plugin Mode overlays), or focuses and expands it if already open.
    pub fn open_or_focus_with_size(
        &mut self,
        tab: Tab,
        title: String,
        bounds: Rect,
        initial_size: Option<Vec2>,
        initial_pos: Option<Pos2>,
    ) {
        let id = window_id_for_tab(&tab);
        let title_h = self.current_title_bar_height();

        if let Some(idx) = self.windows.iter().position(|w| w.id == id || w.tab == tab) {
            if !title.is_empty() {
                self.windows[idx].title = title;
            }
            self.windows[idx].minimized = false;
            self.windows[idx].collapsed = false;
            self.windows[idx].z_order = self.alloc_z();
            self.windows[idx].clamp_to_bounds(bounds, title_h);
            return;
        }

        let (default_pos, default_size) = default_placement_for(tab.key(), bounds, &self.windows);
        let size = match initial_size {
            Some(sz) if sz.x.is_finite() && sz.y.is_finite() && sz.x > 0.0 && sz.y > 0.0 => {
                Vec2::new(sz.x.max(120.0), sz.y.max(title_h + 40.0))
            }
            _ => default_size,
        };
        let pos = match initial_pos {
            Some(p) if p.is_finite() => p,
            _ => default_pos,
        };
        let min_size = [
            DEFAULT_MIN_SIZE[0].min(size.x).max(120.0),
            DEFAULT_MIN_SIZE[1].min(size.y).max(title_h + 40.0),
        ];
        let z = self.alloc_z();
        let mut win = FloatingWindowState {
            id,
            tab,
            title,
            pos: [pos.x, pos.y],
            size: [size.x, size.y],
            min_size,
            collapsed: false,
            minimized: false,
            rail_side: Some(crate::panels::default_rail_side(tab.key())),
            z_order: z,
        };
        win.clamp_to_bounds(bounds, title_h);
        self.preferred_height.insert(win.id.clone(), win.size[1]);
        if !self.newly_opened.iter().any(|x| x == &win.id) {
            self.newly_opened.push(win.id.clone());
        }
        self.windows.push(win);
    }

    /// Updates the displayed title of an open floating window hosting `tab`
    /// (for live `DockWidgetPluginGui.Title` updates).
    pub fn set_title(&mut self, tab: &Tab, title: String) {
        if title.is_empty() {
            return;
        }
        let id = window_id_for_tab(tab);
        if let Some(w) = self.windows.iter_mut().find(|w| w.tab == *tab || w.id == id) {
            if w.title != title {
                w.title = title;
            }
        }
    }

    /// Updates the expanded size of a floating window hosting `tab` and clamps it to `bounds`.
    pub fn set_size(&mut self, tab: &Tab, size: Vec2, bounds: Rect) {
        if !size.x.is_finite() || !size.y.is_finite() || size.x <= 0.0 || size.y <= 0.0 {
            return;
        }
        let id = window_id_for_tab(tab);
        let title_h = self.current_title_bar_height();
        if let Some(w) = self.windows.iter_mut().find(|w| w.tab == *tab || w.id == id) {
            w.size = [size.x, size.y];
            w.clamp_to_bounds(bounds, title_h);
            self.preferred_height.insert(w.id.clone(), w.size[1]);
        }
    }

    /// Closes the floating window matching `key` (`id` or `tab.key()`), returning
    /// its hosted [`Tab`] if found.
    pub fn close(&mut self, key: &str) -> Option<Tab> {
        let idx = self.find_index(key)?;
        let removed = self.windows.remove(idx);
        self.title_press.remove(&removed.id);
        self.preferred_height.remove(&removed.id);
        self.newly_opened.retain(|x| x != &removed.id);
        Some(removed.tab)
    }

    /// Toggles `collapsed` on the window matching `key`, preserving `pos`,
    /// expanded `size`, and `tab` identity.
    pub fn toggle_collapse(&mut self, key: &str) {
        if let Some(idx) = self.find_index(key) {
            self.windows[idx].collapsed = !self.windows[idx].collapsed;
            self.windows[idx].z_order = self.alloc_z();
        }
    }

    /// Clamps every visible (non-minimized) floating window so it stays inside `bounds`.
    /// Minimized windows are skipped so transient collapse rails or soft keyboards
    /// never shift their saved `(pos, size)` before they are restored.
    pub fn clamp_all(&mut self, bounds: Rect) {
        let title_h = self.current_title_bar_height();
        for w in &mut self.windows {
            if w.minimized {
                continue;
            }
            if let Some(&pref_h) = self.preferred_height.get(&w.id) {
                if bounds.height() > w.size[1] && w.size[1] < pref_h {
                    w.size[1] = pref_h.min(bounds.height());
                }
            } else {
                self.preferred_height.insert(w.id.clone(), w.size[1]);
            }
            w.clamp_to_bounds(bounds, title_h);
        }
    }

    /// Returns the screen rectangles currently occupied by all floating windows
    /// (collapsed title strips or full expanded frames), in ascending `z_order`.
    ///
    /// Touch input handlers and the 3D viewport can query this to avoid passing
    /// touch drags or taps through floating windows.
    pub fn hit_rects(&self) -> Vec<Rect> {
        let mut out = Vec::new();
        self.fill_hit_rects(&mut out);
        out
    }

    /// Writes the screen rectangles occupied by visible floating windows in
    /// ascending `z_order` into `out`, reusing its capacity.
    pub fn fill_hit_rects(&self, out: &mut Vec<Rect>) {
        self.fill_hit_rects_filtered(out, |_| true);
    }

    /// Writes the screen rectangles occupied by visible floating windows matching
    /// `filter` in ascending `z_order` into `out`, reusing its capacity.
    pub fn fill_hit_rects_filtered(
        &self,
        out: &mut Vec<Rect>,
        filter: impl Fn(&FloatingWindowState) -> bool,
    ) {
        out.clear();
        if self.windows.is_empty() {
            return;
        }
        let title_h = self.current_title_bar_height();
        let mut order: Vec<usize> = (0..self.windows.len())
            .filter(|&i| !self.windows[i].minimized && filter(&self.windows[i]))
            .collect();
        order.sort_by_key(|&i| (self.windows[i].z_order, i));
        out.reserve(order.len());
        for i in order {
            out.push(self.windows[i].visible_rect(title_h));
        }
    }

    /// Returns title-bar and resize-grip rects for immediate touch dragging.
    pub fn drag_handle_rects(&self) -> Vec<Rect> {
        let mut out = Vec::new();
        self.fill_drag_handle_rects(&mut out);
        out
    }

    /// Writes title-bar and resize-grip rects for immediate touch dragging
    /// into `out`, reusing its capacity.
    pub fn fill_drag_handle_rects(&self, out: &mut Vec<Rect>) {
        self.fill_drag_handle_rects_filtered(out, |_| true);
    }

    /// Writes title-bar and resize-grip rects for visible floating windows matching
    /// `filter` into `out`, reusing its capacity.
    pub fn fill_drag_handle_rects_filtered(
        &self,
        out: &mut Vec<Rect>,
        filter: impl Fn(&FloatingWindowState) -> bool,
    ) {
        out.clear();
        if self.windows.is_empty() {
            return;
        }
        let title_h = self.current_title_bar_height();
        let edge_in = 2.0_f32;
        let edge_out = if self.touch_mode { 14.0 } else { 8.0 };
        let corner_in = 4.0_f32;
        let corner_out = if self.touch_mode { 18.0 } else { 10.0 };
        for w in self.windows.iter().filter(|w| !w.minimized && filter(w)) {
            let r = w.visible_rect(title_h);
            let title_r = Rect::from_min_max(r.min, Pos2::new(r.max.x, (r.min.y + title_h).min(r.max.y)));
            let lay = TitleBarLayout::compute(title_r, self.touch_mode);
            out.push(lay.drag_rect);
            if !w.collapsed {
                let corner = Rect::from_min_max(
                    Pos2::new(r.max.x - corner_in, r.max.y - corner_in),
                    Pos2::new(r.max.x + corner_out, r.max.y + corner_out),
                );
                let right_r = Rect::from_min_max(
                    Pos2::new(r.max.x - edge_in, (r.min.y + title_h).min(r.max.y)),
                    Pos2::new(r.max.x + edge_out, corner.min.y.max((r.min.y + title_h).min(r.max.y))),
                );
                let bottom_r = Rect::from_min_max(
                    Pos2::new(r.min.x, r.max.y - edge_in),
                    Pos2::new(corner.min.x.max(r.min.x), r.max.y + edge_out),
                );
                out.push(corner);
                if right_r.is_positive() {
                    out.push(right_r);
                }
                if bottom_r.is_positive() {
                    out.push(bottom_r);
                }
            }
        }
    }

    /// Returns `true` if `pos` falls inside any visible (non-minimized) floating window.
    pub fn point_in_any_window(&self, pos: Pos2) -> bool {
        let title_h = self.current_title_bar_height();
        self.windows.iter().filter(|w| !w.minimized).any(|w| w.visible_rect(title_h).contains(pos))
    }

    /// Restores a minimized floating window and brings it to front.
    pub fn restore(&mut self, id: &str) -> bool {
        if let Some(w) = self.windows.iter_mut().find(|w| w.id == id) {
            w.minimized = false;
            w.collapsed = false;
            let z = self.next_z;
            self.next_z = self.next_z.saturating_add(1);
            w.z_order = z;
            if !self.newly_opened.iter().any(|x| x == id) {
                self.newly_opened.push(id.to_string());
            }
            return true;
        }
        false
    }

    /// Returns `true` if any floating window is currently minimized.
    pub fn has_minimized(&self) -> bool {
        self.windows.iter().any(|w| w.minimized)
    }

    /// Lists currently minimized floating windows as `(id, title, tab)`.
    pub fn minimized_windows(&self) -> Vec<(String, String, Tab)> {
        self.windows
            .iter()
            .filter(|w| w.minimized)
            .map(|w| (w.id.clone(), w.title.clone(), w.tab))
            .collect()
    }

    /// Lists currently minimized floating windows with their assigned edge rail side.
    pub fn minimized_windows_with_side(&self) -> Vec<(String, String, Tab, crate::panels::RailSide)> {
        self.windows
            .iter()
            .filter(|w| w.minimized)
            .map(|w| (w.id.clone(), w.title.clone(), w.tab, w.effective_rail_side()))
            .collect()
    }

    /// Serializes all persistable floating windows for `layout.json`.
    ///
    /// Ephemeral tabs not represented in [`SavedTab`] (scripts and plugin widgets)
    /// are skipped, matching `layout_store::saved_dock`.
    pub fn to_saved(&self) -> Vec<SavedFloatingWindow> {
        self.windows
            .iter()
            .filter_map(|w| {
                let saved_tab = SavedTab::from_tab(&w.tab)?;
                Some(SavedFloatingWindow {
                    id: w.id.clone(),
                    tab: saved_tab,
                    title: w.title.clone(),
                    pos: w.pos,
                    size: w.size,
                    min_size: w.min_size,
                    collapsed: w.collapsed,
                    minimized: w.minimized,
                    rail_side: w.rail_side,
                    z_order: w.z_order,
                })
            })
            .collect()
    }

    /// Restores a [`MobileWindowManager`] from saved `layout.json` entries.
    pub fn from_saved(saved: &[SavedFloatingWindow]) -> Self {
        let mut mgr = Self::new();
        let mut max_z = 0u64;
        for entry in saved {
            if entry.id.is_empty() || mgr.windows.iter().any(|w| w.id == entry.id) {
                continue;
            }
            let tab = entry.tab.tab();
            let min_w = if entry.min_size[0].is_finite() {
                entry.min_size[0].max(120.0)
            } else {
                DEFAULT_MIN_SIZE[0]
            };
            let min_h = if entry.min_size[1].is_finite() {
                entry.min_size[1].max(TITLE_BAR_HEIGHT_DESKTOP)
            } else {
                DEFAULT_MIN_SIZE[1]
            };
            let size_w = if entry.size[0].is_finite() {
                entry.size[0].max(min_w)
            } else {
                DEFAULT_MIN_SIZE[0]
            };
            let size_h = if entry.size[1].is_finite() {
                entry.size[1].max(min_h)
            } else {
                DEFAULT_MIN_SIZE[1]
            };
            let pos_x = if entry.pos[0].is_finite() { entry.pos[0] } else { PLACEMENT_MARGIN };
            let pos_y = if entry.pos[1].is_finite() { entry.pos[1] } else { PLACEMENT_MARGIN };

            max_z = max_z.max(entry.z_order);
            mgr.windows.push(FloatingWindowState {
                id: entry.id.clone(),
                tab,
                title: entry.title.clone(),
                pos: [pos_x, pos_y],
                size: [size_w, size_h],
                min_size: [min_w, min_h],
                collapsed: entry.collapsed,
                minimized: entry.minimized,
                rail_side: entry.rail_side,
                z_order: entry.z_order,
            });
            mgr.preferred_height.insert(entry.id.clone(), size_h);
        }
        mgr.next_z = max_z.saturating_add(1).max(1);
        mgr
    }

    /// Renders all floating windows on `egui::Order::Middle` inside `bounds`,
    /// handling dragging, tap-to-collapse, resizing, focus promotion, Dock-back,
    /// and Close.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        bounds: Rect,
        modal_open: bool,
        render_body: impl FnMut(&mut egui::Ui, &mut Tab),
    ) -> Vec<MobileWindowAction> {
        self.show_filtered(ctx, bounds, modal_open, |_| true, render_body)
    }

    /// Renders only floating windows matching `filter` on `egui::Order::Middle`
    /// inside `bounds` (used by Fullscreen Plugin Mode so built-in floating panels
    /// stay hidden while plugin widgets and RuANIMATOR remain draggable and resizable).
    pub fn show_filtered(
        &mut self,
        ctx: &egui::Context,
        bounds: Rect,
        modal_open: bool,
        filter: impl Fn(&FloatingWindowState) -> bool,
        mut render_body: impl FnMut(&mut egui::Ui, &mut Tab),
    ) -> Vec<MobileWindowAction> {
        self.clamp_all(bounds);
        if self.windows.is_empty() {
            return Vec::new();
        }

        let title_h = self.current_title_bar_height();
        let top_z = self
            .windows
            .iter()
            .filter(|w| !w.minimized && filter(w))
            .map(|w| w.z_order)
            .max()
            .unwrap_or(0);

        let mut order = std::mem::take(&mut self.order_buf);
        order.clear();
        order.extend(0..self.windows.len());
        order.sort_by_key(|&i| (self.windows[i].z_order, i));

        let pal = crate::studio_ui::theme::current();
        let primary_pressed = ctx.input(|i| i.pointer.primary_pressed());
        let primary_down = ctx.input(|i| i.pointer.primary_down());
        let pointer_pos = ctx.input(|i| i.pointer.interact_pos());
        let popup_open = egui::Popup::is_any_open(ctx);
        let suppress_z_focus = modal_open || popup_open;

        // Pre-layout zero-lag application of any active window move/resize gesture.
        let mut gesture_applied_win: Option<String> = None;
        let mut clear_stale_gesture = false;
        if !primary_down || modal_open {
            self.active_gesture = None;
        } else if let (Some(g), Some(cur)) = (self.active_gesture.as_ref(), pointer_pos) {
            if cur.is_finite() && g.pointer_origin.is_finite() {
                if let Some(w_idx) = self.windows.iter().position(|w| w.id == g.win_id) {
                    let total = cur - g.pointer_origin;
                    ctx.data_mut(|d| {
                        d.insert_temp(egui::Id::new("egui_dock_separator_dragged_this_frame"), true);
                    });
                    match g.kind {
                        WindowGestureKind::Move => {
                            self.windows[w_idx].pos = [
                                g.start_pos[0] + total.x,
                                g.start_pos[1] + total.y,
                            ];
                            self.windows[w_idx].clamp_to_bounds(bounds, title_h);
                        }
                        WindowGestureKind::ResizeSE => {
                            self.windows[w_idx].size = [
                                g.start_size[0] + total.x,
                                g.start_size[1] + total.y,
                            ];
                            self.windows[w_idx].clamp_to_bounds(bounds, title_h);
                            self.preferred_height.insert(g.win_id.clone(), self.windows[w_idx].size[1]);
                        }
                        WindowGestureKind::ResizeE => {
                            self.windows[w_idx].size = [
                                g.start_size[0] + total.x,
                                g.start_size[1],
                            ];
                            self.windows[w_idx].clamp_to_bounds(bounds, title_h);
                        }
                        WindowGestureKind::ResizeS => {
                            self.windows[w_idx].size = [
                                g.start_size[0],
                                g.start_size[1] + total.y,
                            ];
                            self.windows[w_idx].clamp_to_bounds(bounds, title_h);
                            self.preferred_height.insert(g.win_id.clone(), self.windows[w_idx].size[1]);
                        }
                    }
                    gesture_applied_win = Some(g.win_id.clone());
                } else {
                    clear_stale_gesture = true;
                }
            }
        }
        if clear_stale_gesture {
            self.active_gesture = None;
        }

        let mut actions = Vec::new();
        let mut to_remove: Vec<usize> = Vec::new();
        let mut to_minimize: Vec<usize> = Vec::new();
        let mut to_focus: Option<usize> = None;

        for &idx in &order {
            if self.windows[idx].minimized || !filter(&self.windows[idx]) {
                continue;
            }
            let win_id = self.windows[idx].id.clone();
            let is_focused = self.windows[idx].z_order == top_z;
            let collapsed = self.windows[idx].collapsed;
            let expanded_size = Vec2::new(self.windows[idx].size[0], self.windows[idx].size[1]);
            let collapsed_sz = Vec2::new(collapsed_width(expanded_size.x), title_h);
            let base_pos = Pos2::new(self.windows[idx].pos[0], self.windows[idx].pos[1]);
            let tab_copy = self.windows[idx].tab;

            // Zero-idle-repaint 155ms ease-out cubic entrance, collapse/expand, and focus transitions.
            let appear_id = Id::new(("mw_appear", &win_id));
            if let Some(pos_idx) = self.newly_opened.iter().position(|x| x == &win_id) {
                self.newly_opened.swap_remove(pos_idx);
                let _ = ctx.animate_bool_with_time(appear_id, false, 0.0);
            }
            let appear_t = ctx.animate_bool_with_time(appear_id, true, WINDOW_ANIM_SECS);
            let appear_ease = ease_out_cubic(appear_t);

            let expand_t = ctx.animate_bool_with_time(
                Id::new(("mw_expand", &win_id)),
                !collapsed,
                WINDOW_ANIM_SECS,
            );
            let expand_ease = ease_out_cubic(expand_t);
            let focus_ease = ease_out_cubic(ctx.animate_bool_with_time(
                Id::new(("mw_focus", &win_id)),
                is_focused,
                FOCUS_ANIM_SECS,
            ));

            let vis_size = if expand_t <= 0.0 {
                collapsed_sz
            } else if expand_t >= 1.0 {
                expanded_size
            } else {
                Vec2::new(
                    collapsed_sz.x + (expanded_size.x - collapsed_sz.x) * expand_ease,
                    collapsed_sz.y + (expanded_size.y - collapsed_sz.y) * expand_ease,
                )
            };
            let pos = if appear_t < 1.0 {
                Pos2::new(base_pos.x, base_pos.y + (1.0 - appear_ease) * 8.0)
            } else {
                base_pos
            };

            egui::Area::new(Id::new(("mobile_floating_window", &win_id)))
                .order(Order::Middle)
                .fixed_pos(pos)
                .movable(false)
                .constrain(false)
                .interactable(!modal_open)
                .show(ctx, |ui| {
                    // Only enforce Middle z_order when no modal dialog or dropdown popup is open above us.
                    if !suppress_z_focus {
                        ui.ctx().move_to_top(ui.layer_id());
                    }
                    if appear_t < 1.0 {
                        ui.multiply_opacity(0.2 + 0.8 * appear_ease);
                    }

                    let (win_rect, _bg_resp) = ui.allocate_exact_size(vis_size, Sense::hover());
                    let painter = ui.painter().clone();

                    // Promote focus on pointer press anywhere inside the window, unless a
                    // foreground dropdown/popup/modal owns the layer under the pointer.
                    if !suppress_z_focus
                        && primary_pressed
                        && pointer_pos.is_some_and(|p| {
                            win_rect.contains(p)
                                && !ctx.layer_id_at(p).is_some_and(|l| l.order > Order::Middle)
                        })
                    {
                        to_focus = Some(idx);
                    }

                    // Window container background & border.
                    let rounding = CornerRadius::same(WINDOW_CORNER_RADIUS);
                    let border_color = lerp_color(pal.border, pal.accent, focus_ease);
                    let border_width = 1.0 + 0.5 * focus_ease;

                    painter.rect_filled(win_rect, rounding, pal.panel);

                    // Title bar background.
                    let title_rect = Rect::from_min_size(win_rect.min, Vec2::new(win_rect.width(), title_h));
                    let show_body = expand_ease > 0.02;
                    let title_rounding = if !show_body {
                        rounding
                    } else {
                        CornerRadius {
                            nw: WINDOW_CORNER_RADIUS,
                            ne: WINDOW_CORNER_RADIUS,
                            sw: 0,
                            se: 0,
                        }
                    };
                    let title_bg = lerp_color(pal.bar, pal.chrome, focus_ease);
                    painter.rect_filled(title_rect, title_rounding, title_bg);

                    if show_body {
                        painter.line_segment(
                            [
                                Pos2::new(title_rect.min.x, title_rect.max.y),
                                Pos2::new(title_rect.max.x, title_rect.max.y),
                            ],
                            Stroke::new(1.0, pal.divider),
                        );
                    }

                    let layout = TitleBarLayout::compute(title_rect, self.touch_mode);

                    // Collapse/expand chevron indicator.
                    let chevron = if collapsed { "▸" } else { "▾" };
                    let chevron_color = lerp_color(pal.text_muted, pal.text, focus_ease);
                    painter.text(
                        layout.chevron_rect.center(),
                        Align2::CENTER_CENTER,
                        chevron,
                        FontId::proportional(if self.touch_mode { 14.0 } else { 12.0 }),
                        chevron_color,
                    );

                    // Tabler vector icon + clipped window title text.
                    let title_clip = painter.with_clip_rect(layout.title_text_rect);
                    let has_tabler = {
                        static HAS_TABLER: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
                        match HAS_TABLER.load(std::sync::atomic::Ordering::Relaxed) {
                            1 => false,
                            2 => true,
                            _ => {
                                let found = ui.fonts_mut(|f| {
                                    f.families()
                                        .iter()
                                        .any(|fam| *fam == egui::FontFamily::Name("tabler".into()))
                                });
                                HAS_TABLER.store(if found { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
                                found
                            }
                        }
                    };
                    let text_x = if has_tabler {
                        let icon_sz = if self.touch_mode { 14.0 } else { 13.0 };
                        let icon_rect = Rect::from_center_size(
                            Pos2::new(
                                layout.title_text_rect.min.x + icon_sz * 0.5,
                                layout.title_text_rect.center().y,
                            ),
                            Vec2::splat(icon_sz),
                        );
                        rustudio_engine::ti::paint(
                            &title_clip,
                            icon_rect,
                            self.windows[idx].tab.icon_name(),
                            chevron_color,
                        );
                        layout.title_text_rect.min.x + icon_sz + 5.0
                    } else {
                        layout.title_text_rect.min.x
                    };
                    title_clip.text(
                        Pos2::new(text_x, layout.title_text_rect.center().y),
                        Align2::LEFT_CENTER,
                        &self.windows[idx].title,
                        FontId::proportional(if self.touch_mode { 13.5 } else { 12.5 }),
                        chevron_color,
                    );

                    // Title-bar action button: Minimize (−).
                    let min_resp = ui
                        .interact(layout.min_rect, ui.id().with("min_btn"), Sense::click())
                        .on_hover_text("Minimize panel");
                    let min_fill = if min_resp.is_pointer_button_down_on() {
                        pal.tab_active
                    } else if min_resp.hovered() {
                        pal.hover
                    } else {
                        pal.panel_alt
                    };
                    painter.rect_filled(layout.min_rect, CornerRadius::same(4), min_fill);
                    painter.rect_stroke(
                        layout.min_rect,
                        CornerRadius::same(4),
                        Stroke::new(1.0, pal.border),
                        StrokeKind::Inside,
                    );
                    painter.text(
                        layout.min_rect.center(),
                        Align2::CENTER_CENTER,
                        "−",
                        FontId::proportional(if self.touch_mode { 15.0 } else { 13.5 }),
                        pal.text,
                    );
                    if min_resp.clicked() {
                        to_minimize.push(idx);
                    }

                    // Title-bar action button: Dock back.
                    let dock_resp = ui
                        .interact(layout.dock_rect, ui.id().with("dock_btn"), Sense::click())
                        .on_hover_text("Dock back into main layout");
                    let dock_fill = if dock_resp.is_pointer_button_down_on() {
                        pal.tab_active
                    } else if dock_resp.hovered() {
                        pal.hover
                    } else {
                        pal.panel_alt
                    };
                    painter.rect_filled(layout.dock_rect, CornerRadius::same(4), dock_fill);
                    painter.rect_stroke(
                        layout.dock_rect,
                        CornerRadius::same(4),
                        Stroke::new(1.0, pal.border),
                        StrokeKind::Inside,
                    );
                    painter.text(
                        layout.dock_rect.center(),
                        Align2::CENTER_CENTER,
                        "Dock",
                        FontId::proportional(if self.touch_mode { 11.5 } else { 10.5 }),
                        pal.text,
                    );
                    if dock_resp.clicked() {
                        actions.push(MobileWindowAction::DockBack(tab_copy));
                        to_remove.push(idx);
                    }

                    // Title-bar action button: Close (×).
                    let close_resp = ui
                        .interact(layout.close_rect, ui.id().with("close_btn"), Sense::click())
                        .on_hover_text("Close panel");
                    let close_hot = close_resp.hovered() || close_resp.is_pointer_button_down_on();
                    let close_fill = if close_resp.is_pointer_button_down_on() {
                        pal.danger
                    } else if close_resp.hovered() {
                        pal.danger.gamma_multiply(0.8)
                    } else {
                        pal.panel_alt
                    };
                    painter.rect_filled(layout.close_rect, CornerRadius::same(4), close_fill);
                    painter.rect_stroke(
                        layout.close_rect,
                        CornerRadius::same(4),
                        Stroke::new(1.0, pal.border),
                        StrokeKind::Inside,
                    );
                    painter.text(
                        layout.close_rect.center(),
                        Align2::CENTER_CENTER,
                        "×",
                        FontId::proportional(if self.touch_mode { 15.0 } else { 13.5 }),
                        if close_hot { pal.text_on_accent } else { pal.text },
                    );
                    if close_resp.clicked() {
                        actions.push(MobileWindowAction::Closed(tab_copy));
                        to_remove.push(idx);
                    }

                    // Title-bar drag + tap-to-collapse (strictly excludes Dock/Close buttons).
                    let title_resp = ui.interact(
                        layout.drag_rect,
                        ui.id().with("title_drag"),
                        Sense::click_and_drag(),
                    );
                    if title_resp.dragged() {
                        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                    } else if title_resp.hovered() {
                        ui.ctx().set_cursor_icon(CursorIcon::Grab);
                    }

                    let mut toggled_this_frame = false;
                    let button_rects = layout.button_rects();

                    if title_resp.drag_started()
                        || (title_resp.is_pointer_button_down_on()
                            && !self.title_press.contains_key(&win_id))
                    {
                        to_focus = Some(idx);
                        if let Some(origin) = title_resp.interact_pointer_pos().or(pointer_pos) {
                            self.title_press.insert(
                                win_id.clone(),
                                TitlePressState {
                                    press_origin: origin,
                                    start_window_pos: self.windows[idx].pos,
                                    accumulated_dist: 0.0,
                                    moved_beyond_slop: false,
                                },
                            );
                        }
                    }

                    if title_resp.dragged() {
                        to_focus = Some(idx);
                        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("egui_dock_separator_dragged_this_frame"), true));
                        let already_applied = gesture_applied_win.as_deref() == Some(win_id.as_str());
                        if !already_applied {
                            let delta = title_resp.drag_delta();
                            if let Some(state) = self.title_press.get_mut(&win_id) {
                                state.accumulated_dist += delta.length();
                                let current = title_resp.interact_pointer_pos().or(pointer_pos);
                                let displacement = current
                                    .map(|c| c.distance(state.press_origin))
                                    .unwrap_or(state.accumulated_dist);
                                if !state.moved_beyond_slop
                                    && (state.accumulated_dist > TITLE_TAP_SLOP
                                        || displacement > TITLE_TAP_SLOP)
                                {
                                    state.moved_beyond_slop = true;
                                    if let Some(cur) = current {
                                        let total = cur - state.press_origin;
                                        self.windows[idx].pos = [
                                            state.start_window_pos[0] + total.x,
                                            state.start_window_pos[1] + total.y,
                                        ];
                                        self.windows[idx].clamp_to_bounds(bounds, title_h);
                                        self.active_gesture = Some(ActiveWindowGesture {
                                            win_id: win_id.clone(),
                                            kind: WindowGestureKind::Move,
                                            pointer_origin: state.press_origin,
                                            start_pos: state.start_window_pos,
                                            start_size: self.windows[idx].size,
                                        });
                                    } else {
                                        self.windows[idx].drag_by(delta, bounds, title_h);
                                    }
                                } else if state.moved_beyond_slop {
                                    self.windows[idx].drag_by(delta, bounds, title_h);
                                }
                            } else {
                                self.windows[idx].drag_by(delta, bounds, title_h);
                            }
                        }
                    }

                    if title_resp.drag_stopped() {
                        if let Some(state) = self.title_press.remove(&win_id) {
                            let release = title_resp
                                .interact_pointer_pos()
                                .or(pointer_pos)
                                .unwrap_or(state.press_origin);
                            if !state.moved_beyond_slop
                                && is_title_tap(
                                    state.press_origin,
                                    release,
                                    state.accumulated_dist,
                                    &button_rects,
                                )
                            {
                                self.windows[idx].collapsed = !self.windows[idx].collapsed;
                                self.windows[idx].clamp_to_bounds(bounds, title_h);
                                to_focus = Some(idx);
                                toggled_this_frame = true;
                            }
                        }
                    }

                    if !toggled_this_frame && title_resp.clicked() {
                        self.title_press.remove(&win_id);
                        let click_pos = title_resp
                            .interact_pointer_pos()
                            .or(pointer_pos)
                            .unwrap_or(layout.drag_rect.center());
                        if is_title_tap(click_pos, click_pos, 0.0, &button_rects) {
                            self.windows[idx].collapsed = !self.windows[idx].collapsed;
                            self.windows[idx].clamp_to_bounds(bounds, title_h);
                            to_focus = Some(idx);
                        }
                    }

                    // Expanded body content & non-occluding resize grips.
                    if show_body {
                        let edge_in = 2.0_f32;
                        let edge_out = if self.touch_mode { 14.0 } else { 8.0 };
                        let corner_out = if self.touch_mode { 18.0 } else { 10.0 };
                        let body_rect = Rect::from_min_max(
                            Pos2::new(win_rect.min.x + 2.0, title_rect.max.y + 1.0),
                            Pos2::new(
                                (win_rect.max.x - edge_in).max(win_rect.min.x + 2.0),
                                (win_rect.max.y - edge_in).max(title_rect.max.y + 1.0),
                            ),
                        );
                        if body_rect.is_positive() {
                            let mut child_ui = ui.new_child(
                                UiBuilder::new()
                                    .max_rect(body_rect)
                                    .layout(egui::Layout::top_down(egui::Align::Min)),
                            );
                            child_ui.set_clip_rect(body_rect.intersect(ui.clip_rect()));
                            child_ui.set_min_size(Vec2::ZERO);
                            child_ui.set_max_size(body_rect.size());
                            if expand_ease < 0.999 {
                                child_ui.multiply_opacity(expand_ease);
                            }
                            render_body(&mut child_ui, &mut self.windows[idx].tab);
                        }

                        if !self.windows[idx].collapsed {
                        // Bottom-right corner resize grip straddling the outer border (disjoint from body_rect).
                        let corner_rect = Rect::from_min_max(
                            Pos2::new(body_rect.max.x, body_rect.max.y),
                            Pos2::new(win_rect.max.x + corner_out, win_rect.max.y + corner_out),
                        );
                        let corner_resp = ui.interact(
                            corner_rect,
                            ui.id().with("resize_se"),
                            Sense::drag(),
                        );
                        if corner_resp.hovered() || corner_resp.dragged() {
                            ui.ctx().set_cursor_icon(CursorIcon::ResizeSouthEast);
                        }
                        if corner_resp.drag_started() || corner_resp.dragged() {
                            to_focus = Some(idx);
                            ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("egui_dock_separator_dragged_this_frame"), true));
                            if gesture_applied_win.as_deref() != Some(win_id.as_str()) {
                                if let Some(origin) = corner_resp.interact_pointer_pos().or(pointer_pos) {
                                    self.active_gesture = Some(ActiveWindowGesture {
                                        win_id: win_id.clone(),
                                        kind: WindowGestureKind::ResizeSE,
                                        pointer_origin: origin - corner_resp.drag_delta(),
                                        start_pos: self.windows[idx].pos,
                                        start_size: self.windows[idx].size,
                                    });
                                }
                                self.windows[idx].resize_by(corner_resp.drag_delta(), bounds, title_h);
                                self.preferred_height.insert(win_id.clone(), self.windows[idx].size[1]);
                            }
                        }

                        // Right edge resize strip outside body_rect.
                        let right_rect = Rect::from_min_max(
                            Pos2::new(body_rect.max.x, title_rect.max.y),
                            Pos2::new(win_rect.max.x + edge_out, corner_rect.min.y.max(title_rect.max.y)),
                        );
                        if right_rect.is_positive() {
                            let right_resp = ui.interact(
                                right_rect,
                                ui.id().with("resize_e"),
                                Sense::drag(),
                            );
                            if right_resp.hovered() || right_resp.dragged() {
                                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                            }
                            if right_resp.drag_started() || right_resp.dragged() {
                                to_focus = Some(idx);
                                ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("egui_dock_separator_dragged_this_frame"), true));
                                if gesture_applied_win.as_deref() != Some(win_id.as_str()) {
                                    if let Some(origin) = right_resp.interact_pointer_pos().or(pointer_pos) {
                                        self.active_gesture = Some(ActiveWindowGesture {
                                            win_id: win_id.clone(),
                                            kind: WindowGestureKind::ResizeE,
                                            pointer_origin: origin - right_resp.drag_delta(),
                                            start_pos: self.windows[idx].pos,
                                            start_size: self.windows[idx].size,
                                        });
                                    }
                                    self.windows[idx].resize_by(
                                        Vec2::new(right_resp.drag_delta().x, 0.0),
                                        bounds,
                                        title_h,
                                    );
                                }
                            }
                        }

                        // Bottom edge resize strip outside body_rect.
                        let bottom_rect = Rect::from_min_max(
                            Pos2::new(win_rect.min.x, body_rect.max.y),
                            Pos2::new(corner_rect.min.x.max(win_rect.min.x), win_rect.max.y + edge_out),
                        );
                        if bottom_rect.is_positive() {
                            let bottom_resp = ui.interact(
                                bottom_rect,
                                ui.id().with("resize_s"),
                                Sense::drag(),
                            );
                            if bottom_resp.hovered() || bottom_resp.dragged() {
                                ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
                            }
                            if bottom_resp.drag_started() || bottom_resp.dragged() {
                                to_focus = Some(idx);
                                ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("egui_dock_separator_dragged_this_frame"), true));
                                if gesture_applied_win.as_deref() != Some(win_id.as_str()) {
                                    if let Some(origin) = bottom_resp.interact_pointer_pos().or(pointer_pos) {
                                        self.active_gesture = Some(ActiveWindowGesture {
                                            win_id: win_id.clone(),
                                            kind: WindowGestureKind::ResizeS,
                                            pointer_origin: origin - bottom_resp.drag_delta(),
                                            start_pos: self.windows[idx].pos,
                                            start_size: self.windows[idx].size,
                                        });
                                    }
                                    self.windows[idx].resize_by(
                                        Vec2::new(0.0, bottom_resp.drag_delta().y),
                                        bounds,
                                        title_h,
                                    );
                                    self.preferred_height.insert(win_id.clone(), self.windows[idx].size[1]);
                                }
                            }
                        }

                        // Draw subtle diagonal resize grip indicator in bottom-right corner.
                        let grip_color = if corner_resp.hovered() || corner_resp.dragged() {
                            pal.accent
                        } else {
                            pal.text_dim
                        };
                        let grip_stroke = Stroke::new(1.25, grip_color);
                        for offset in [5.0_f32, 9.5, 14.0] {
                            painter.line_segment(
                                [
                                    Pos2::new(win_rect.max.x - offset, win_rect.max.y - 3.0),
                                    Pos2::new(win_rect.max.x - 3.0, win_rect.max.y - offset),
                                ],
                                grip_stroke,
                            );
                        }
                        }
                    }

                    // Outer window border drawn last so it frames title bar and body cleanly.
                    painter.rect_stroke(
                        win_rect,
                        rounding,
                        Stroke::new(border_width, border_color),
                        StrokeKind::Inside,
                    );
                });
        }

        self.order_buf = order;

        if let Some(focus_idx) = to_focus {
            if let Some(w) = self.windows.get_mut(focus_idx) {
                let z = self.next_z;
                self.next_z = self.next_z.saturating_add(1);
                w.z_order = z;
            }
        }

        for min_idx in to_minimize {
            if let Some(w) = self.windows.get_mut(min_idx) {
                self.title_press.remove(&w.id);
                if w.rail_side.is_none() {
                    w.rail_side = Some(crate::panels::default_rail_side(w.tab.key()));
                }
                w.minimized = true;
            }
        }
        if !to_remove.is_empty() {
            to_remove.sort_unstable();
            to_remove.dedup();
            for rem_idx in to_remove.into_iter().rev() {
                if rem_idx < self.windows.len() {
                    let removed = self.windows.remove(rem_idx);
                    self.title_press.remove(&removed.id);
                    self.preferred_height.remove(&removed.id);
                    self.newly_opened.retain(|x| x != &removed.id);
                }
            }
        }
        if !primary_down {
            self.title_press.clear();
        }

        actions
    }

    fn alloc_z(&mut self) -> u64 {
        let z = self.next_z;
        self.next_z = self.next_z.saturating_add(1);
        z
    }

    fn find_index(&self, key: &str) -> Option<usize> {
        self.windows
            .iter()
            .position(|w| w.id == key)
            .or_else(|| self.windows.iter().position(|w| w.tab.key() == key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tablet_bounds() -> Rect {
        Rect::from_min_size(Pos2::new(0.0, 40.0), Vec2::new(1024.0, 600.0))
    }

    #[test]
    fn drag_and_clamp_cannot_escape_screen_bounds() {
        let bounds = tablet_bounds();
        let title_h = TITLE_BAR_HEIGHT_TOUCH;
        let mut mgr = MobileWindowManager::new().with_touch_mode(true);
        mgr.open_or_focus(Tab::Output, "Output".into(), bounds);

        let win = &mut mgr.windows_mut()[0];
        // Drag far past top-left.
        win.drag_by(Vec2::new(-5000.0, -5000.0), bounds, title_h);
        assert_eq!(win.pos[0], bounds.min.x);
        assert_eq!(win.pos[1], bounds.min.y);

        // Drag far past bottom-right.
        win.drag_by(Vec2::new(9000.0, 9000.0), bounds, title_h);
        let vis = win.visible_rect(title_h);
        assert!(vis.min.x >= bounds.min.x);
        assert!(vis.min.y >= bounds.min.y);
        assert!((vis.max.x - bounds.max.x).abs() < 1e-3);
        assert!((vis.max.y - bounds.max.y).abs() < 1e-3);

        // Simulate orientation change / smaller viewport: clamp_all keeps title bar reachable.
        let portrait = Rect::from_min_size(Pos2::new(0.0, 32.0), Vec2::new(390.0, 720.0));
        mgr.clamp_all(portrait);
        let clamped_rect = mgr.windows()[0].visible_rect(title_h);
        assert!(portrait.contains_rect(clamped_rect));
    }

    #[test]
    fn resize_enforces_min_size_and_screen_max_bounds() {
        let bounds = tablet_bounds();
        let title_h = TITLE_BAR_HEIGHT_TOUCH;
        let mut win = FloatingWindowState {
            id: "properties".into(),
            tab: Tab::Properties,
            title: "Properties".into(),
            pos: [200.0, 100.0],
            size: [320.0, 260.0],
            min_size: DEFAULT_MIN_SIZE,
            collapsed: false,
            minimized: false,
            rail_side: Some(crate::panels::RailSide::Right),
            z_order: 1,
        };

        // Shrink far below minimum size.
        win.resize_by(Vec2::new(-1000.0, -1000.0), bounds, title_h);
        assert_eq!(win.size[0], DEFAULT_MIN_SIZE[0]);
        assert_eq!(win.size[1], DEFAULT_MIN_SIZE[1]);

        // Grow far beyond screen max bounds from pos [200, 100].
        win.resize_by(Vec2::new(5000.0, 5000.0), bounds, title_h);
        assert_eq!(win.size[0], bounds.max.x - win.pos[0]);
        assert_eq!(win.size[1], bounds.max.y - win.pos[1]);
        assert!(bounds.contains_rect(win.visible_rect(title_h)));

        // Resizing while collapsed must not alter expanded dimensions.
        let expanded = win.size;
        win.collapsed = true;
        win.resize_by(Vec2::new(-80.0, -80.0), bounds, title_h);
        assert_eq!(win.size, expanded);
    }

    #[test]
    fn click_to_collapse_preserves_pos_size_tab_and_restores_exact_dimensions() {
        let bounds = tablet_bounds();
        let title_h = TITLE_BAR_HEIGHT_TOUCH;
        let mut mgr = MobileWindowManager::new().with_touch_mode(true);
        mgr.open_or_focus(Tab::Properties, "Properties".into(), bounds);

        let orig = mgr.get("properties").unwrap().clone();
        assert!(!orig.collapsed);
        assert!(orig.body_rect(title_h).is_some());

        // Collapse.
        mgr.toggle_collapse("properties");
        let collapsed = mgr.get("properties").unwrap().clone();
        assert!(collapsed.collapsed);
        assert_eq!(collapsed.id, orig.id);
        assert_eq!(collapsed.tab, Tab::Properties);
        assert_eq!(collapsed.pos, orig.pos);
        assert_eq!(collapsed.size, orig.size);
        assert!(collapsed.body_rect(title_h).is_none());

        let strip = collapsed.visible_rect(title_h);
        assert_eq!(strip.min, Pos2::new(orig.pos[0], orig.pos[1]));
        assert_eq!(strip.height(), title_h);
        assert!(strip.width() >= COLLAPSED_MIN_WIDTH && strip.width() <= COLLAPSED_MAX_WIDTH);

        // Expand again: exact dimensions, position, and identity restored.
        mgr.toggle_collapse("properties");
        let restored = mgr.get("properties").unwrap().clone();
        assert!(!restored.collapsed);
        assert_eq!(restored.id, orig.id);
        assert_eq!(restored.tab, orig.tab);
        assert_eq!(restored.pos, orig.pos);
        assert_eq!(restored.size, orig.size);
        assert_eq!(
            restored.visible_rect(title_h),
            Rect::from_min_size(Pos2::new(orig.pos[0], orig.pos[1]), Vec2::new(orig.size[0], orig.size[1]))
        );
    }

    #[test]
    fn title_tap_vs_drag_threshold_and_button_exclusion() {
        let title_rect = Rect::from_min_size(Pos2::new(100.0, 80.0), Vec2::new(280.0, TITLE_BAR_HEIGHT_TOUCH));
        let layout = TitleBarLayout::compute(title_rect, true);
        let buttons = layout.button_rects();

        // Small finger jitter (<= 10 pt) on title text counts as a tap.
        let start = Pos2::new(140.0, 96.0);
        let jitter_end = Pos2::new(146.0, 102.0); // distance ~8.49 pt
        assert!(is_title_tap(start, jitter_end, 8.5, &buttons));

        // Exact boundary (10.0 pt) still counts as a tap.
        let boundary_end = Pos2::new(150.0, 96.0);
        assert!(is_title_tap(start, boundary_end, 10.0, &buttons));

        // Movement > 10 pt is a drag, not a tap.
        let drag_end = Pos2::new(151.0, 96.0);
        assert!(!is_title_tap(start, drag_end, 11.0, &buttons));

        // Out-and-back drag that returns to start but traveled > 10 pt is NOT a tap.
        assert!(!is_title_tap(start, start, 18.0, &buttons));

        // Taps on Dock-back or Close buttons must NEVER trigger collapse.
        assert!(!is_title_tap(layout.dock_rect.center(), layout.dock_rect.center(), 0.0, &buttons));
        assert!(!is_title_tap(layout.close_rect.center(), layout.close_rect.center(), 0.0, &buttons));
        // Drag starting on title bar and releasing on Close button is excluded.
        assert!(!is_title_tap(start, layout.close_rect.center(), 2.0, &buttons));
    }

    #[test]
    fn z_order_focus_promotion() {
        let bounds = tablet_bounds();
        let mut mgr = MobileWindowManager::new();
        mgr.open_or_focus(Tab::Explorer, "Explorer".into(), bounds);
        mgr.open_or_focus(Tab::Properties, "Properties".into(), bounds);
        mgr.open_or_focus(Tab::Output, "Output".into(), bounds);

        let z_exp = mgr.get("explorer").unwrap().z_order;
        let z_prop = mgr.get("properties").unwrap().z_order;
        let z_out = mgr.get("output").unwrap().z_order;
        assert!(z_exp < z_prop && z_prop < z_out);
        assert_eq!(mgr.focused_id(), Some("output"));

        // Focusing Explorer promotes it above Output.
        assert!(mgr.focus("explorer"));
        assert_eq!(mgr.focused_id(), Some("explorer"));
        assert!(mgr.get("explorer").unwrap().z_order > mgr.get("output").unwrap().z_order);

        // open_or_focus on an existing window also promotes it without duplicating.
        mgr.open_or_focus(Tab::Properties, "Properties".into(), bounds);
        assert_eq!(mgr.len(), 3);
        assert_eq!(mgr.focused_id(), Some("properties"));
    }

    #[test]
    fn coexistence_placement_of_output_properties_explorer_is_non_overlapping() {
        let bounds = tablet_bounds();
        let title_h = TITLE_BAR_HEIGHT_TOUCH;
        let mut mgr = MobileWindowManager::new().with_touch_mode(true);

        mgr.open_or_focus(Tab::Explorer, "Explorer".into(), bounds);
        mgr.open_or_focus(Tab::Properties, "Properties".into(), bounds);
        mgr.open_or_focus(Tab::Output, "Output".into(), bounds);

        let exp = mgr.get("explorer").unwrap().visible_rect(title_h);
        let prop = mgr.get("properties").unwrap().visible_rect(title_h);
        let out = mgr.get("output").unwrap().visible_rect(title_h);

        // Every window must be fully inside bounds.
        assert!(bounds.contains_rect(exp));
        assert!(bounds.contains_rect(prop));
        assert!(bounds.contains_rect(out));

        // Zero pairwise overlap between Explorer, Properties, and Output.
        assert!(!exp.intersects(prop), "Explorer {exp:?} overlapped Properties {prop:?}");
        assert!(!exp.intersects(out), "Explorer {exp:?} overlapped Output {out:?}");
        assert!(!prop.intersects(out), "Properties {prop:?} overlapped Output {out:?}");

        // Explorer sits above Properties on the right; Output sits at bottom-left.
        assert!(exp.max.y <= prop.min.y);
        assert!(out.max.x <= prop.min.x);

        // hit_rects returns all 3 windows in ascending z_order.
        assert_eq!(mgr.hit_rects().len(), 3);
        assert!(mgr.point_in_any_window(out.center()));
    }

    #[test]
    fn json_persistence_round_trip() {
        let bounds = tablet_bounds();
        let mut mgr = MobileWindowManager::new().with_touch_mode(true);
        mgr.open_or_focus(Tab::Explorer, "Explorer".into(), bounds);
        mgr.open_or_focus(Tab::Output, "Output".into(), bounds);
        mgr.toggle_collapse("output");

        let saved = mgr.to_saved();
        assert_eq!(saved.len(), 2);

        let json = serde_json::to_string_pretty(&saved).expect("serialize SavedFloatingWindow");
        let decoded: Vec<SavedFloatingWindow> =
            serde_json::from_str(&json).expect("deserialize SavedFloatingWindow");
        assert_eq!(saved, decoded);

        let restored = MobileWindowManager::from_saved(&decoded);
        assert_eq!(restored.len(), 2);
        let out = restored.get("output").expect("restored output");
        assert!(out.collapsed);
        assert_eq!(out.tab, Tab::Output);
        assert_eq!(out.size, mgr.get("output").unwrap().size);
        assert_eq!(out.pos, mgr.get("output").unwrap().pos);
        assert_eq!(out.z_order, mgr.get("output").unwrap().z_order);

        let exp = restored.get("explorer").expect("restored explorer");
        assert!(!exp.collapsed);
        assert_eq!(exp.tab, Tab::Explorer);
    }

    #[test]
    fn close_removes_window_and_returns_tab() {
        let bounds = tablet_bounds();
        let mut mgr = MobileWindowManager::new();
        mgr.open_or_focus(Tab::Toolbox, "Toolbox".into(), bounds);
        assert!(mgr.contains("toolbox"));

        let closed = mgr.close("toolbox");
        assert_eq!(closed, Some(Tab::Toolbox));
        assert!(!mgr.contains("toolbox"));
        assert!(mgr.is_empty());
        assert_eq!(mgr.close("toolbox"), None);
    }

    #[test]
    fn show_renders_expanded_and_collapsed_frames_with_egui() {
        let ctx = egui::Context::default();
        let bounds = tablet_bounds();
        let mut mgr = MobileWindowManager::new().with_touch_mode(true);
        mgr.open_or_focus(Tab::Explorer, "Explorer".into(), bounds);
        mgr.open_or_focus(Tab::Output, "Output".into(), bounds);
        mgr.toggle_collapse("output");

        let mut rendered_tabs = Vec::new();
        let input = egui::RawInput {
            screen_rect: Some(bounds),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let actions = mgr.show(ui.ctx(), bounds, false, |body_ui, tab| {
                rendered_tabs.push(*tab);
                body_ui.label("panel body");
            });
            assert!(actions.is_empty());
        });
        output.textures_delta.clear();

        // Only the expanded Explorer body should render; collapsed Output hides its body.
        assert_eq!(rendered_tabs, vec![Tab::Explorer]);
    }

    #[test]
    fn stale_title_press_clears_when_pointer_is_not_down() {
        let ctx = egui::Context::default();
        let bounds = tablet_bounds();
        let mut mgr = MobileWindowManager::new().with_touch_mode(true);
        mgr.open_or_focus(Tab::Explorer, "Explorer".into(), bounds);
        // Simulate an interrupted title-bar press that never received drag_stopped/clicked.
        mgr.title_press.insert(
            "explorer".to_string(),
            TitlePressState {
                press_origin: Pos2::new(50.0, 50.0),
                start_window_pos: [10.0, 10.0],
                accumulated_dist: 42.0,
                moved_beyond_slop: true,
            },
        );
        assert!(!mgr.title_press.is_empty());

        let input = egui::RawInput {
            screen_rect: Some(bounds),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            let _ = mgr.show(ui.ctx(), bounds, false, |body_ui, _| {
                body_ui.label("body");
            });
        });
        out.textures_delta.clear();
        assert!(mgr.title_press.is_empty(), "stale title_press must clear when pointer is up");
    }

    #[test]
    fn minimized_and_closed_windows_leave_no_stale_hit_or_drag_rects() {
        let bounds = tablet_bounds();
        let mut mgr = MobileWindowManager::new().with_touch_mode(true);
        mgr.open_or_focus(Tab::Explorer, "Explorer".into(), bounds);
        mgr.open_or_focus(Tab::Properties, "Properties".into(), bounds);
        assert_eq!(mgr.hit_rects().len(), 2);
        assert!(!mgr.drag_handle_rects().is_empty());

        // Minimize Explorer -> must disappear from hit_rects and drag_handle_rects.
        mgr.windows_mut()[0].minimized = true;
        assert_eq!(mgr.hit_rects().len(), 1);
        assert_eq!(mgr.minimized_windows().len(), 1);

        // Close Properties -> zero hit_rects and zero drag_handle_rects remain.
        mgr.close("properties");
        assert!(mgr.hit_rects().is_empty());
        assert!(mgr.drag_handle_rects().is_empty());
    }

    #[test]
    fn minimized_floating_windows_report_assigned_rail_sides() {
        let bounds = tablet_bounds();
        let mut mgr = MobileWindowManager::new().with_touch_mode(true);
        mgr.open_or_focus(Tab::Explorer, "Explorer".into(), bounds);
        mgr.open_or_focus(Tab::Properties, "Properties".into(), bounds);
        mgr.open_or_focus(Tab::Output, "Output".into(), bounds);

        for w in mgr.windows_mut() {
            w.minimized = true;
        }
        let mins = mgr.minimized_windows_with_side();
        assert_eq!(mins.len(), 3);
        assert!(mins.iter().any(|(_, _, t, s)| *t == Tab::Explorer && *s == crate::panels::RailSide::Left));
        assert!(mins.iter().any(|(_, _, t, s)| *t == Tab::Properties && *s == crate::panels::RailSide::Right));
        assert!(mins.iter().any(|(_, _, t, s)| *t == Tab::Output && *s == crate::panels::RailSide::Bottom));

        // Round-trip through SavedFloatingWindow preserves rail_side.
        let saved = mgr.to_saved();
        let restored = MobileWindowManager::from_saved(&saved);
        let restored_mins = restored.minimized_windows_with_side();
        assert_eq!(restored_mins, mins);
    }

    #[test]
    fn minimize_and_restore_preserves_exact_pos_size_and_rail_side_across_bounds_shrink() {
        let full_bounds = tablet_bounds();
        let mut mgr = MobileWindowManager::new().with_touch_mode(true);
        mgr.open_or_focus(Tab::Explorer, "Explorer".into(), full_bounds);
        mgr.open_or_focus(Tab::Properties, "Properties".into(), full_bounds);

        // Place Explorer flush against the left edge and Properties flush against the right edge.
        {
            let ex = &mut mgr.windows_mut()[0];
            ex.pos = [full_bounds.min.x + 2.0, full_bounds.min.y + 12.0];
            ex.size = [260.0, 290.0];
            ex.rail_side = Some(crate::panels::RailSide::Left);
        }
        {
            let pr = &mut mgr.windows_mut()[1];
            pr.pos = [full_bounds.max.x - 280.0 - 2.0, full_bounds.min.y + 44.0];
            pr.size = [280.0, 310.0];
            pr.rail_side = Some(crate::panels::RailSide::Right);
        }
        let ex_orig = (mgr.windows()[0].pos, mgr.windows()[0].size, mgr.windows()[0].rail_side);
        let pr_orig = (mgr.windows()[1].pos, mgr.windows()[1].size, mgr.windows()[1].rail_side);

        // Minimize both windows.
        for w in mgr.windows_mut() {
            w.minimized = true;
        }

        // Simulate collapse rails shrinking the available dock_rect while minimized.
        let shrunken_bounds = Rect::from_min_max(
            Pos2::new(full_bounds.min.x + 34.0, full_bounds.min.y),
            Pos2::new(full_bounds.max.x - 34.0, full_bounds.max.y - 24.0),
        );
        mgr.clamp_all(shrunken_bounds);

        // Restore both windows and clamp to full bounds again -> exact (pos, size, rail_side) preserved!
        assert!(mgr.restore("explorer"));
        assert!(mgr.restore("properties"));
        mgr.clamp_all(full_bounds);

        assert_eq!(
            (mgr.windows()[0].pos, mgr.windows()[0].size, mgr.windows()[0].rail_side),
            ex_orig,
            "Explorer floating window must restore at exact (pos, size, rail_side)"
        );
        assert_eq!(
            (mgr.windows()[1].pos, mgr.windows()[1].size, mgr.windows()[1].rail_side),
            pr_orig,
            "Properties floating window must restore at exact (pos, size, rail_side)"
        );
    }

    #[test]
    fn open_or_focus_with_size_and_set_title_for_plugin_tabs() {
        let bounds = tablet_bounds();
        let mut mgr = MobileWindowManager::new().with_touch_mode(true);

        // Open two distinct plugin widgets with explicit size and position.
        mgr.open_or_focus_with_size(
            Tab::Plugin(0),
            "Rig Builder".into(),
            bounds,
            Some(Vec2::new(260.0, 200.0)),
            Some(Pos2::new(120.0, 90.0)),
        );
        mgr.open_or_focus_with_size(
            Tab::Plugin(1),
            "Terrain Brush".into(),
            bounds,
            Some(Vec2::new(300.0, 240.0)),
            Some(Pos2::new(420.0, 110.0)),
        );

        assert_eq!(mgr.len(), 2);
        let id0 = window_id_for_tab(&Tab::Plugin(0));
        let id1 = window_id_for_tab(&Tab::Plugin(1));
        assert_ne!(id0, id1, "distinct Tab::Plugin slots must have distinct window IDs");

        let w0 = mgr.get(&id0).expect("plugin 0 open");
        assert_eq!(w0.title, "Rig Builder");
        assert_eq!(w0.pos, [120.0, 90.0]);
        assert_eq!(w0.size, [260.0, 200.0]);

        let w1 = mgr.get(&id1).expect("plugin 1 open");
        assert_eq!(w1.title, "Terrain Brush");
        assert_eq!(w1.pos, [420.0, 110.0]);
        assert_eq!(w1.size, [300.0, 240.0]);
        assert_eq!(mgr.focused_id(), Some(id1.as_str()));

        // Live DockWidgetPluginGui.Title update via set_title.
        mgr.set_title(&Tab::Plugin(0), "Rig Builder v2".into());
        assert_eq!(mgr.get(&id0).unwrap().title, "Rig Builder v2");
        assert_eq!(mgr.get(&id1).unwrap().title, "Terrain Brush");

        // Empty title must be ignored rather than blanking the title bar.
        mgr.set_title(&Tab::Plugin(0), String::new());
        assert_eq!(mgr.get(&id0).unwrap().title, "Rig Builder v2");

        // Re-focusing Plugin(0) promotes it without duplicating and updates non-empty title.
        mgr.open_or_focus_with_size(
            Tab::Plugin(0),
            "Rig Builder Pro".into(),
            bounds,
            Some(Vec2::new(500.0, 400.0)),
            None,
        );
        assert_eq!(mgr.len(), 2);
        assert_eq!(mgr.focused_id(), Some(id0.as_str()));
        assert_eq!(mgr.get(&id0).unwrap().title, "Rig Builder Pro");
    }

    #[test]
    fn plugin_and_anim_editor_dragging_and_filtered_plugin_mode_rects() {
        let bounds = tablet_bounds();
        let title_h = TITLE_BAR_HEIGHT_TOUCH;
        let mut mgr = MobileWindowManager::new().with_touch_mode(true);

        // Built-in panel (hidden in Plugin Mode) + Plugin widget + RuANIMATOR.
        mgr.open_or_focus(Tab::Explorer, "Explorer".into(), bounds);
        mgr.open_or_focus_with_size(
            Tab::Plugin(2),
            "Moon Animator".into(),
            bounds,
            Some(Vec2::new(280.0, 210.0)),
            Some(Pos2::new(80.0, 80.0)),
        );
        mgr.open_or_focus_with_size(
            Tab::AnimEditor,
            "RuANIMATOR".into(),
            bounds,
            Some(Vec2::new(640.0, 200.0)),
            Some(Pos2::new(100.0, 420.0)),
        );
        mgr.set_title(&Tab::AnimEditor, "RuANIMATOR - Idle".into());
        assert_eq!(
            mgr.get(&window_id_for_tab(&Tab::AnimEditor)).unwrap().title,
            "RuANIMATOR - Idle"
        );

        let pm_filter = |w: &FloatingWindowState| {
            matches!(w.tab, Tab::Plugin(_)) || w.tab == Tab::AnimEditor
        };

        // Filtered hit rects and drag handle rects exclude Explorer and include Plugin + AnimEditor.
        let mut hit_rects = Vec::new();
        let mut drag_rects = Vec::new();
        mgr.fill_hit_rects_filtered(&mut hit_rects, pm_filter);
        mgr.fill_drag_handle_rects_filtered(&mut drag_rects, pm_filter);
        assert_eq!(hit_rects.len(), 2, "only Plugin and AnimEditor should be hit-tested in Plugin Mode");
        // Each expanded window contributes 1 title-bar drag rect + 1 bottom-right resize corner rect.
        assert_eq!(drag_rects.len(), 4);

        // Drag both Tab::Plugin(2) and Tab::AnimEditor and verify movement + bounds clamping.
        let plug_id = window_id_for_tab(&Tab::Plugin(2));
        let anim_id = window_id_for_tab(&Tab::AnimEditor);

        {
            let w = mgr.windows_mut().iter_mut().find(|w| w.id == plug_id).unwrap();
            let before = w.pos;
            w.drag_by(Vec2::new(150.0, 75.0), bounds, title_h);
            assert_eq!(w.pos, [before[0] + 150.0, before[1] + 75.0]);
            // Clamp far outside bounds.
            w.drag_by(Vec2::new(5000.0, -5000.0), bounds, title_h);
            assert!(bounds.contains_rect(w.visible_rect(title_h)));
        }
        {
            let w = mgr.windows_mut().iter_mut().find(|w| w.id == anim_id).unwrap();
            let before = w.pos;
            w.drag_by(Vec2::new(90.0, -120.0), bounds, title_h);
            assert_eq!(w.pos, [before[0] + 90.0, before[1] - 120.0]);
            assert!(bounds.contains_rect(w.visible_rect(title_h)));
        }

        // Verify show_filtered only renders Plugin + AnimEditor bodies (skipping Explorer).
        let ctx = egui::Context::default();
        let mut rendered = Vec::new();
        let input = egui::RawInput {
            screen_rect: Some(bounds),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            let actions = mgr.show_filtered(ui.ctx(), bounds, false, pm_filter, |body_ui, tab| {
                rendered.push(*tab);
                body_ui.label("plugin mode body");
            });
            assert!(actions.is_empty());
        });
        out.textures_delta.clear();
        assert_eq!(rendered.len(), 2);
        assert!(rendered.contains(&Tab::Plugin(2)));
        assert!(rendered.contains(&Tab::AnimEditor));
        assert!(!rendered.contains(&Tab::Explorer));
    }
}
