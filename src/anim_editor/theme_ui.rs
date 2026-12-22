use egui::{Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use rustudio_engine::ti;

pub(super) const MAT_CARD: Color32 = Color32::from_rgb(0x14, 0x12, 0x1D);
pub(super) const MAT_HEADER: Color32 = Color32::from_rgb(0x1E, 0x1B, 0x2E);
pub(super) const MAT_TRACK_EVEN: Color32 = Color32::from_rgb(0x1A, 0x18, 0x26);
pub(super) const MAT_TRACK_ODD: Color32 = Color32::from_rgb(0x17, 0x15, 0x22);
pub(super) const MAT_SELECTED: Color32 = Color32::from_rgb(0x2B, 0x26, 0x42);
pub(super) const MAT_LAVENDER: Color32 = Color32::from_rgb(0xC5, 0xA3, 0xFF);
pub(super) const MAT_PEACH: Color32 = Color32::from_rgb(0xF5, 0xB7, 0xB1);
pub(super) const MAT_KEY_NORM: Color32 = Color32::from_rgb(0x9E, 0xA3, 0xB8);
pub(super) const MAT_KEY_SEL: Color32 = Color32::from_rgb(0xF5, 0xB7, 0xB1);
pub(super) const MAT_KEY_SUM: Color32 = Color32::from_rgb(0xE0, 0xE2, 0xF0);
pub(super) const MAT_PILL_BG: Color32 = Color32::from_rgb(0x24, 0x20, 0x36);
pub(super) const MAT_PILL_HOVER: Color32 = Color32::from_rgb(0x31, 0x2B, 0x4A);
pub(super) const MAT_PILL_DISABLED: Color32 = Color32::from_rgb(0x1B, 0x18, 0x28);
pub(super) const MAT_BORDER: Color32 = Color32::from_rgb(0x2E, 0x29, 0x44);
pub(super) const MAT_BORDER_SUBTLE: Color32 = Color32::from_rgb(0x23, 0x1F, 0x35);
pub(super) const MAT_TEXT: Color32 = Color32::from_rgb(0xEC, 0xE9, 0xF7);
pub(super) const MAT_TEXT_MUTED: Color32 = Color32::from_rgb(0xA8, 0xA2, 0xC0);
pub(super) const MAT_TEXT_DIM: Color32 = Color32::from_rgb(0x73, 0x6D, 0x8C);
pub(super) const MAT_INK_ON_ACCENT: Color32 = Color32::from_rgb(0x14, 0x12, 0x1D);
pub(super) const MAT_EVENT_AMBER: Color32 = Color32::from_rgb(0xF6, 0xC1, 0x77);
pub(super) const MAT_DANGER: Color32 = Color32::from_rgb(0xF2, 0x74, 0x88);

pub(super) const CARD_RADIUS: f32 = 14.0;
pub(super) const PILL_RADIUS: f32 = 10.0;

pub(super) fn mat_icon_pill(
    ui: &mut egui::Ui,
    icon: &str,
    tooltip: &str,
    active: bool,
    accent: Color32,
    enabled: bool,
    size: Vec2,
) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    if ui.is_rect_visible(rect) {
        let hovered = enabled && resp.hovered();
        let fill = if !enabled {
            MAT_PILL_DISABLED
        } else if active {
            accent
        } else if hovered {
            MAT_PILL_HOVER
        } else {
            MAT_PILL_BG
        };
        let stroke_col = if !enabled {
            MAT_BORDER_SUBTLE
        } else if active {
            accent
        } else if hovered {
            MAT_LAVENDER
        } else {
            MAT_BORDER
        };
        let fg = if !enabled {
            MAT_TEXT_DIM
        } else if active {
            MAT_INK_ON_ACCENT
        } else if hovered {
            MAT_TEXT
        } else {
            MAT_TEXT_MUTED
        };
        let p = ui.painter();
        p.rect_filled(rect, PILL_RADIUS, fill);
        p.rect_stroke(rect, PILL_RADIUS, Stroke::new(1.0, stroke_col), egui::StrokeKind::Inside);
        let icon_side = (size.x.min(size.y) * 0.52).clamp(13.0, 19.0);
        let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(icon_side));
        ti::paint(p, icon_rect, icon, fg);
    }
    if !tooltip.is_empty() {
        resp.on_hover_text(tooltip)
    } else {
        resp
    }
}

pub(super) fn mat_text_pill(
    ui: &mut egui::Ui,
    icon: Option<&str>,
    label: &str,
    tooltip: &str,
    active: bool,
    accent: Color32,
    enabled: bool,
    height: f32,
) -> egui::Response {
    let font_size = if height >= 34.0 { 12.5 } else { 11.5 };
    let font = FontId::proportional(font_size);
    let fg = if !enabled {
        MAT_TEXT_DIM
    } else if active {
        MAT_INK_ON_ACCENT
    } else {
        MAT_TEXT
    };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, fg);
    let icon_side = if icon.is_some() {
        (height * 0.46).clamp(13.0, 17.0)
    } else {
        0.0
    };
    let pad_x = if height >= 34.0 { 11.0 } else { 8.0 };
    let gap = if icon.is_some() && !label.is_empty() { 5.0 } else { 0.0 };
    let total_w = (pad_x * 2.0 + icon_side + gap + galley.size().x).max(height);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(total_w, height), sense);
    if ui.is_rect_visible(rect) {
        let hovered = enabled && resp.hovered();
        let fill = if !enabled {
            MAT_PILL_DISABLED
        } else if active {
            accent
        } else if hovered {
            MAT_PILL_HOVER
        } else {
            MAT_PILL_BG
        };
        let stroke_col = if !enabled {
            MAT_BORDER_SUBTLE
        } else if active {
            accent
        } else if hovered {
            MAT_LAVENDER
        } else {
            MAT_BORDER
        };
        let p = ui.painter();
        p.rect_filled(rect, PILL_RADIUS, fill);
        p.rect_stroke(rect, PILL_RADIUS, Stroke::new(1.0, stroke_col), egui::StrokeKind::Inside);
        let mut x = rect.min.x + pad_x;
        if let Some(ic) = icon {
            let ic_center = Pos2::new(x + icon_side * 0.5, rect.center().y);
            ti::paint(p, Rect::from_center_size(ic_center, Vec2::splat(icon_side)), ic, fg);
            x += icon_side + gap;
        }
        if !label.is_empty() {
            let text_pos = Pos2::new(x, rect.center().y - galley.size().y * 0.5);
            p.galley(text_pos, galley, fg);
        }
    }
    if !tooltip.is_empty() {
        resp.on_hover_text(tooltip)
    } else {
        resp
    }
}

pub(super) fn mat_menu_row(ui: &mut egui::Ui, icon: &str, label: &str, checked: Option<bool>) -> bool {
    let row_h = if cfg!(target_os = "android") { 34.0 } else { 28.0 };
    let w = ui.available_width().max(185.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, row_h), Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if resp.hovered() {
            p.rect_filled(rect, 8.0, MAT_PILL_HOVER);
        }
        let icon_col = if checked == Some(true) {
            MAT_LAVENDER
        } else if resp.hovered() {
            MAT_TEXT
        } else {
            MAT_TEXT_MUTED
        };
        let icon_rect = Rect::from_center_size(
            Pos2::new(rect.min.x + 15.0, rect.center().y),
            Vec2::splat(15.0),
        );
        ti::paint(p, icon_rect, icon, icon_col);
        p.text(
            Pos2::new(rect.min.x + 30.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            FontId::proportional(12.5),
            if checked == Some(true) { MAT_LAVENDER } else { MAT_TEXT },
        );
        if let Some(on) = checked {
            let badge = if on { "ON" } else { "OFF" };
            let col = if on { MAT_LAVENDER } else { MAT_TEXT_DIM };
            p.text(
                Pos2::new(rect.max.x - 10.0, rect.center().y),
                egui::Align2::RIGHT_CENTER,
                badge,
                FontId::proportional(10.5),
                col,
            );
        }
    }
    resp.clicked()
}
