//! Roblox Studio 2026-style ColorSequence and NumberSequence editors:
//! - Inline gradient bar & mini sparkline renderers for `src/properties.rs`
//! - Floating modal `ColorSequenceDialog` with draggable keypoints + embedded HSV/RGB/Hex picker
//! - Floating modal `NumberSequenceDialog` with interactive 2D curve + envelope handles
//! Both apply live via `doc.set_prop_live` and commit one atomic undo step via `doc.record_props`.

use egui::{Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, Vec2};
use rbx_dom_weak::types::{
    Color3, ColorSequence, ColorSequenceKeypoint, NumberSequence, NumberSequenceKeypoint, Ref, Variant,
};

use crate::color_editors::{
    button, hsv_to_rgb, parse_hex, primary_button, rgb_to_hsv, spin_box, sunken, UI_FONT,
};
use crate::properties::fmt_num;

pub const MAX_KEYPOINTS: usize = 20;
const TITLE_H: f32 = 26.0;

pub const COLOR_SEQ_DIALOG_SIZE: Vec2 = Vec2::new(540.0, 412.0);
pub const NUMBER_SEQ_DIALOG_SIZE: Vec2 = Vec2::new(520.0, 368.0);

#[inline]
pub fn c3_to_u8(c: Color3) -> [u8; 3] {
    [
        (c.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (c.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (c.b.clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

#[inline]
pub fn u8_to_c3(c: [u8; 3]) -> Color3 {
    Color3::new(c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0)
}

#[inline]
fn c3_to_color32(c: Color3) -> Color32 {
    let u = c3_to_u8(c);
    Color32::from_rgb(u[0], u[1], u[2])
}

/// Ensures at least 2 sorted keypoints with endpoints pinned at `0.0` and `1.0`.
pub fn normalize_color_seq(kps: &mut Vec<ColorSequenceKeypoint>) {
    if kps.is_empty() {
        kps.push(ColorSequenceKeypoint::new(0.0, Color3::new(1.0, 1.0, 1.0)));
        kps.push(ColorSequenceKeypoint::new(1.0, Color3::new(1.0, 1.0, 1.0)));
        return;
    }
    if kps.len() == 1 {
        let c = kps[0].color;
        kps[0].time = 0.0;
        kps.push(ColorSequenceKeypoint::new(1.0, c));
        return;
    }
    for k in kps.iter_mut() {
        k.time = k.time.clamp(0.0, 1.0);
    }
    kps.sort_by(|a, b| a.time.total_cmp(&b.time));
    kps.truncate(MAX_KEYPOINTS);
    if let Some(first) = kps.first_mut() {
        first.time = 0.0;
    }
    if let Some(last) = kps.last_mut() {
        last.time = 1.0;
    }
}

/// Linearly samples a sorted `ColorSequence` at `t` in `[0, 1]`.
pub fn eval_color_seq(kps: &[ColorSequenceKeypoint], t: f32) -> Color3 {
    if kps.is_empty() {
        return Color3::new(1.0, 1.0, 1.0);
    }
    if kps.len() == 1 || t <= kps[0].time {
        return kps[0].color;
    }
    for w in kps.windows(2) {
        if t <= w[1].time {
            let f = ((t - w[0].time) / (w[1].time - w[0].time).max(1e-6)).clamp(0.0, 1.0);
            return Color3::new(
                w[0].color.r + (w[1].color.r - w[0].color.r) * f,
                w[0].color.g + (w[1].color.g - w[0].color.g) * f,
                w[0].color.b + (w[1].color.b - w[0].color.b) * f,
            );
        }
    }
    kps[kps.len() - 1].color
}

/// Paints a smooth horizontal linear gradient across `rect` using `egui::Mesh`.
pub fn paint_color_gradient(painter: &egui::Painter, rect: Rect, kps: &[ColorSequenceKeypoint]) {
    if rect.width() <= 0.5 || rect.height() <= 0.5 {
        return;
    }
    if kps.len() < 2 {
        let fill = kps.first().map(|k| c3_to_color32(k.color)).unwrap_or(Color32::WHITE);
        painter.rect_filled(rect, 0.0, fill);
        return;
    }
    let mut mesh = egui::Mesh::default();
    for w in kps.windows(2) {
        let x0 = rect.min.x + w[0].time.clamp(0.0, 1.0) * rect.width();
        let x1 = rect.min.x + w[1].time.clamp(0.0, 1.0) * rect.width();
        let c0 = c3_to_color32(w[0].color);
        let c1 = c3_to_color32(w[1].color);
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(Pos2::new(x0, rect.min.y), c0);
        mesh.colored_vertex(Pos2::new(x1, rect.min.y), c1);
        mesh.colored_vertex(Pos2::new(x1, rect.max.y), c1);
        mesh.colored_vertex(Pos2::new(x0, rect.max.y), c0);
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base, base + 2, base + 3);
    }
    painter.add(Shape::mesh(mesh));
}

pub fn normalize_number_seq(kps: &mut Vec<NumberSequenceKeypoint>, min_v: f32, max_v: f32) {
    if kps.is_empty() {
        let v = 0.0_f32.clamp(min_v, max_v);
        kps.push(NumberSequenceKeypoint::new(0.0, v, 0.0));
        kps.push(NumberSequenceKeypoint::new(1.0, v, 0.0));
        return;
    }
    if kps.len() == 1 {
        let k = kps[0];
        kps[0].time = 0.0;
        kps.push(NumberSequenceKeypoint::new(1.0, k.value, k.envelope.max(0.0)));
        return;
    }
    for k in kps.iter_mut() {
        k.time = k.time.clamp(0.0, 1.0);
        k.value = k.value.clamp(min_v, max_v);
        k.envelope = k.envelope.max(0.0);
    }
    kps.sort_by(|a, b| a.time.total_cmp(&b.time));
    kps.truncate(MAX_KEYPOINTS);
    if let Some(first) = kps.first_mut() {
        first.time = 0.0;
    }
    if let Some(last) = kps.last_mut() {
        last.time = 1.0;
    }
}

pub fn eval_number_seq(kps: &[NumberSequenceKeypoint], t: f32) -> (f32, f32) {
    if kps.is_empty() {
        return (0.0, 0.0);
    }
    if kps.len() == 1 || t <= kps[0].time {
        return (kps[0].value, kps[0].envelope);
    }
    for w in kps.windows(2) {
        if t <= w[1].time {
            let f = ((t - w[0].time) / (w[1].time - w[0].time).max(1e-6)).clamp(0.0, 1.0);
            return (
                w[0].value + (w[1].value - w[0].value) * f,
                w[0].envelope + (w[1].envelope - w[0].envelope) * f,
            );
        }
    }
    let last = kps[kps.len() - 1];
    (last.value, last.envelope)
}

#[derive(Clone, Copy, Debug)]
pub struct NumberSeqSpec {
    pub min_v: f32,
    pub max_v: f32,
    pub allow_envelope: bool,
}

impl NumberSeqSpec {
    pub fn for_prop(class: &str, prop: &str) -> Self {
        let emitter = matches!(class, "ParticleEmitter" | "ParticleEmitter2D");
        match prop {
            "Transparency" => Self { min_v: 0.0, max_v: 1.0, allow_envelope: emitter },
            "WidthScale" => Self { min_v: 0.0, max_v: 1.0, allow_envelope: false },
            "Size" => Self { min_v: 0.0, max_v: 10.0, allow_envelope: true },
            "Squash" => Self { min_v: -3.0, max_v: 3.0, allow_envelope: true },
            _ => Self { min_v: 0.0, max_v: 1.0, allow_envelope: emitter },
        }
    }
}

pub fn paint_number_sparkline(
    painter: &egui::Painter,
    rect: Rect,
    kps: &[NumberSequenceKeypoint],
    spec: NumberSeqSpec,
) {
    let pal = crate::studio_ui::theme::current();
    painter.rect_filled(rect, 3.0, pal.input_bg);
    painter.rect_stroke(rect, 3.0, Stroke::new(1.0, pal.border_subtle), egui::StrokeKind::Inside);
    if kps.len() < 2 {
        return;
    }
    let inner = rect.shrink2(Vec2::new(2.0, 2.0));
    let max_v = kps.iter().map(|k| k.value + k.envelope).fold(spec.max_v, f32::max);
    let min_v = kps.iter().map(|k| k.value - k.envelope).fold(spec.min_v, f32::min);
    let span = (max_v - min_v).max(1e-4);
    let map = |t: f32, v: f32| {
        Pos2::new(
            inner.min.x + t.clamp(0.0, 1.0) * inner.width(),
            inner.max.y - ((v - min_v) / span).clamp(0.0, 1.0) * inner.height(),
        )
    };
    if spec.allow_envelope && kps.iter().any(|k| k.envelope > 1e-4) {
        let mut mesh = egui::Mesh::default();
        for w in kps.windows(2) {
            let base = mesh.vertices.len() as u32;
            mesh.colored_vertex(map(w[0].time, w[0].value + w[0].envelope), pal.accent_soft);
            mesh.colored_vertex(map(w[1].time, w[1].value + w[1].envelope), pal.accent_soft);
            mesh.colored_vertex(map(w[1].time, w[1].value - w[1].envelope), pal.accent_soft);
            mesh.colored_vertex(map(w[0].time, w[0].value - w[0].envelope), pal.accent_soft);
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base, base + 2, base + 3);
        }
        painter.add(Shape::mesh(mesh));
    }
    let pts: Vec<Pos2> = kps.iter().map(|k| map(k.time, k.value)).collect();
    painter.add(Shape::line(pts, Stroke::new(1.3, pal.accent)));
}

fn responsive_modal_layout(ctx: &egui::Context, desktop_body: Vec2) -> (bool, f32, Vec2, Pos2) {
    let s = ctx.content_rect();
    let compact = s.height() < desktop_body.y + TITLE_H + 16.0 || s.width() < desktop_body.x + 16.0;
    let title_h = if compact { 24.0 } else { TITLE_H };
    let total = if compact {
        Vec2::new(
            (s.width() - 16.0).min(560.0).max(400.0).min(s.width()),
            (s.height() - 16.0).min(336.0).max(248.0).min(s.height()),
        )
    } else {
        Vec2::new(desktop_body.x, desktop_body.y + title_h)
    };
    let max_x = (s.max.x - total.x).max(s.min.x);
    let max_y = (s.max.y - total.y).max(s.min.y);
    let top_left = Pos2::new(
        (s.center().x - total.x * 0.5).round().clamp(s.min.x, max_x),
        (s.center().y - total.y * 0.5).round().clamp(s.min.y, max_y),
    );
    (compact, title_h, total, top_left)
}

// ============================================================ ColorSequenceDialog

pub struct ColorSequenceDialog {
    pub prop: String,
    pub attr_key: Option<String>,
    pub originals: Vec<(Ref, Variant)>,
    pub keypoints: Vec<ColorSequenceKeypoint>,
    pub selected: usize,
    pub hsv: (i32, i32, i32),
    dragging: Option<usize>,
    edit: Option<(usize, String)>,
    time_edit: Option<String>,
    texture: Option<egui::TextureHandle>,
    pub opened_frame: u64,
}

pub enum ColorSeqOut {
    None,
    Changed(ColorSequence),
    Ok(ColorSequence),
    Cancel,
}

impl ColorSequenceDialog {
    pub fn new(
        prop: &str,
        attr_key: Option<String>,
        originals: Vec<(Ref, Variant)>,
        initial: ColorSequence,
        frame: u64,
    ) -> Self {
        let mut keypoints = initial.keypoints;
        normalize_color_seq(&mut keypoints);
        let hsv = rgb_to_hsv(c3_to_u8(keypoints[0].color));
        Self {
            prop: prop.to_string(),
            attr_key,
            originals,
            keypoints,
            selected: 0,
            hsv,
            dragging: None,
            edit: None,
            time_edit: None,
            texture: None,
            opened_frame: frame,
        }
    }

    pub fn sequence(&self) -> ColorSequence {
        ColorSequence { keypoints: self.keypoints.clone() }
    }

    fn select(&mut self, idx: usize) {
        self.selected = idx.min(self.keypoints.len().saturating_sub(1));
        self.hsv = rgb_to_hsv(c3_to_u8(self.keypoints[self.selected].color));
        self.edit = None;
        self.time_edit = None;
    }

    fn set_selected_rgb(&mut self, rgb: [u8; 3]) {
        self.keypoints[self.selected].color = u8_to_c3(rgb);
        let (h, s, v) = rgb_to_hsv(rgb);
        self.hsv = (if s == 0 { self.hsv.0 } else { h }, s, v);
    }

    fn set_selected_hsv(&mut self, h: i32, s: i32, v: i32) {
        self.hsv = (h.rem_euclid(360), s.clamp(0, 255), v.clamp(0, 255));
        let rgb = hsv_to_rgb(self.hsv.0, self.hsv.1, self.hsv.2);
        self.keypoints[self.selected].color = u8_to_c3(rgb);
    }

    fn move_selected_time(&mut self, new_t: f32) {
        let last = self.keypoints.len() - 1;
        if self.selected == 0 || self.selected == last {
            return;
        }
        let t = new_t.clamp(0.001, 0.999);
        self.keypoints[self.selected].time = t;
        while self.selected > 1 && self.keypoints[self.selected].time < self.keypoints[self.selected - 1].time {
            self.keypoints.swap(self.selected, self.selected - 1);
            self.selected -= 1;
        }
        while self.selected + 1 < last && self.keypoints[self.selected].time > self.keypoints[self.selected + 1].time {
            self.keypoints.swap(self.selected, self.selected + 1);
            self.selected += 1;
        }
    }

    fn insert_at(&mut self, t: f32) -> bool {
        if self.keypoints.len() >= MAX_KEYPOINTS {
            return false;
        }
        let t = t.clamp(0.001, 0.999);
        let c = eval_color_seq(&self.keypoints, t);
        let pos = self.keypoints.partition_point(|k| k.time < t).clamp(1, self.keypoints.len() - 1);
        self.keypoints.insert(pos, ColorSequenceKeypoint::new(t, c));
        self.select(pos);
        true
    }

    fn delete_selected(&mut self) -> bool {
        let last = self.keypoints.len() - 1;
        if self.selected == 0 || self.selected == last || self.keypoints.len() <= 2 {
            return false;
        }
        self.keypoints.remove(self.selected);
        let next = self.selected.min(self.keypoints.len() - 1);
        self.select(next);
        true
    }

    fn field_texture(&mut self, ctx: &egui::Context) -> egui::TextureId {
        if self.texture.is_none() {
            let (w, h) = (210usize, 170usize);
            let mut img = egui::ColorImage::new([w, h], vec![Color32::BLACK; w * h]);
            for y in 0..h {
                for x in 0..w {
                    let hue = 360 - (x as i32) * 360 / (w as i32 - 1);
                    let sat = 255 - (y as i32) * 255 / (h as i32 - 1);
                    let c = hsv_to_rgb(hue, sat, 200);
                    img.pixels[y * w + x] = Color32::from_rgb(c[0], c[1], c[2]);
                }
            }
            self.texture = Some(ctx.load_texture("cseq_hsv_field", img, egui::TextureOptions::NEAREST));
        }
        self.texture.as_ref().map(|t| t.id()).unwrap_or_default()
    }
}

pub fn color_sequence_dialog_ui(ctx: &egui::Context, d: &mut ColorSequenceDialog, frame: u64) -> ColorSeqOut {
    let mut consumed_key = false;
    let mut out = ColorSeqOut::None;
    let mut dirty = false;
    let (compact, title_h, total_sz, init_pos) = responsive_modal_layout(ctx, COLOR_SEQ_DIALOG_SIZE);
    let body_sz = Vec2::new(total_sz.x, (total_sz.y - title_h).max(216.0));
    let tex = d.field_texture(ctx);

    let backdrop = egui::Area::new(egui::Id::new("cseq_dialog_block"))
        .order(egui::Order::Foreground)
        .fixed_pos(ctx.content_rect().min)
        .show(ctx, |ui| {
            let (_, _) = ui.allocate_exact_size(ctx.content_rect().size(), Sense::click_and_drag());
        });
    let backdrop_layer = backdrop.response.layer_id;

    egui::Area::new(egui::Id::new("cseq_dialog"))
        .order(egui::Order::Foreground)
        .constrain_to(ctx.content_rect())
        .fixed_pos(init_pos)
        .show(ctx, |ui| {
            let pal = crate::studio_ui::theme::current();
            let dialog_layer = ui.layer_id();
            ui.ctx().memory_mut(|m| m.areas_mut().set_sublayer(backdrop_layer, dialog_layer));
            let (full, _) = ui.allocate_exact_size(total_sz, Sense::click_and_drag());
            let o = full.min + Vec2::new(0.0, title_h);
            let p = ui.painter().clone();
            let font = FontId::proportional(if compact { 11.5 } else { UI_FONT });

            p.rect_filled(full, 8.0, pal.popup_bg);
            let title = Rect::from_min_size(full.min, Vec2::new(body_sz.x, title_h));
            let top_round = egui::CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 };
            p.rect_filled(title, top_round, pal.bar);
            p.line_segment([title.left_bottom(), title.right_bottom()], Stroke::new(1.0, pal.divider));
            let title_text = match &d.attr_key {
                Some(k) => format!("Color Sequence — {k} (Stop {}/{})", d.selected + 1, d.keypoints.len()),
                None => format!("Color Sequence — {} (Stop {}/{})", d.prop, d.selected + 1, d.keypoints.len()),
            };
            p.text(title.center(), egui::Align2::CENTER_CENTER, title_text, font.clone(), pal.text);
            let close_hit = Rect::from_center_size(Pos2::new(title.max.x - title_h * 0.5, title.center().y), Vec2::splat(title_h));
            let close_resp = ui.interact(close_hit, ui.id().with("cseq_close"), Sense::click());
            rustudio_engine::ti::paint(&p, Rect::from_center_size(close_hit.center(), Vec2::splat(14.0)), "x", if close_resp.hovered() { pal.text } else { pal.text_muted });
            if close_resp.clicked() {
                out = ColorSeqOut::Cancel;
            }
            p.rect_stroke(full, 8.0, Stroke::new(1.0, pal.border), egui::StrokeKind::Inside);

            let pad = if compact { 10.0 } else { 14.0 };
            let bar_h = if compact { 26.0 } else { 32.0 };
            let pin_sz = if compact { 20.0 } else { 18.0 };
            let pin_hit_r = if compact { 24.0 } else { 18.0 };
            let track_h = pin_sz + 8.0;

            let bar = Rect::from_min_size(o + Vec2::new(pad, 8.0), Vec2::new(body_sz.x - pad * 2.0, bar_h));
            sunken(&p, bar);
            paint_color_gradient(&p, bar, &d.keypoints);
            let bar_resp = ui.interact(bar, ui.id().with("cseq_bar"), Sense::click());
            if bar_resp.clicked() {
                if let Some(pos) = bar_resp.interact_pointer_pos() {
                    let t = ((pos.x - bar.min.x) / bar.width()).clamp(0.0, 1.0);
                    if d.insert_at(t) {
                        dirty = true;
                    }
                }
            }

            let track = Rect::from_min_size(Pos2::new(bar.min.x, bar.max.y), Vec2::new(bar.width(), track_h));
            let track_hit = track.expand2(Vec2::new(14.0, 2.0));
            crate::color_editors::push_modal_direct_drag(ctx, track_hit);
            let track_resp = ui.interact(track_hit, ui.id().with("cseq_track"), Sense::click_and_drag());
            if track_resp.drag_started() || track_resp.clicked() {
                if let Some(pos) = track_resp.interact_pointer_pos() {
                    let hit = d
                        .keypoints
                        .iter()
                        .enumerate()
                        .min_by(|(_, a), (_, b)| {
                            let da = (bar.min.x + a.time * bar.width() - pos.x).abs();
                            let db = (bar.min.x + b.time * bar.width() - pos.x).abs();
                            da.total_cmp(&db)
                        })
                        .filter(|(_, k)| (bar.min.x + k.time * bar.width() - pos.x).abs() <= pin_hit_r)
                        .map(|(i, _)| i);
                    if let Some(idx) = hit {
                        d.select(idx);
                        if track_resp.drag_started() {
                            d.dragging = Some(idx);
                        }
                    }
                }
            }
            if track_resp.dragged() && d.dragging.is_some() {
                if let Some(pos) = track_resp.interact_pointer_pos() {
                    let t = ((pos.x - bar.min.x) / bar.width()).clamp(0.0, 1.0);
                    d.move_selected_time(t);
                    d.dragging = Some(d.selected);
                    dirty = true;
                }
            }
            if track_resp.drag_stopped() {
                d.dragging = None;
            }
            for (i, k) in d.keypoints.iter().enumerate() {
                let x = bar.min.x + k.time * bar.width();
                let top_pt = Pos2::new(x, bar.max.y + 1.0);
                let pin = Rect::from_min_size(Pos2::new(x - pin_sz * 0.5, bar.max.y + 7.0), Vec2::splat(pin_sz));
                let sel = i == d.selected;
                let border = if sel { pal.accent } else { pal.border_strong };
                p.add(Shape::convex_polygon(
                    vec![top_pt, Pos2::new(x - 6.0, pin.min.y), Pos2::new(x + 6.0, pin.min.y)],
                    border,
                    Stroke::NONE,
                ));
                p.rect_filled(pin, 3.0, c3_to_color32(k.color));
                p.rect_stroke(pin, 3.0, Stroke::new(if sel { 2.0 } else { 1.0 }, border), egui::StrokeKind::Outside);
            }

            let footer_h = 28.0;
            let fy = o.y + body_sz.y - footer_h - 8.0;
            let main_top = track.max.y + 6.0;
            let main_h = (fy - main_top - 8.0).max(110.0);
            let field_w = (body_sz.x * 0.36).clamp(136.0, 210.0);
            let strip_w = if compact { 22.0 } else { 18.0 };

            let field = Rect::from_min_size(Pos2::new(o.x + pad, main_top), Vec2::new(field_w, main_h));
            crate::color_editors::push_modal_direct_drag(ctx, field);
            sunken(&p, field);
            p.image(tex, field, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            let fresp = ui.interact(field, ui.id().with("cseq_field"), Sense::click_and_drag());
            if let Some(q) = fresp.interact_pointer_pos().filter(|_| fresp.is_pointer_button_down_on() || fresp.clicked()) {
                let prev = c3_to_u8(d.keypoints[d.selected].color);
                let fw = (field.width() - 1.0).max(1.0);
                let fh = (field.height() - 1.0).max(1.0);
                let hue = 360 - (((q.x - field.min.x).clamp(0.0, fw) / fw) * 360.0).round() as i32;
                let sat = 255 - (((q.y - field.min.y).clamp(0.0, fh) / fh) * 255.0).round() as i32;
                d.set_selected_hsv(hue, sat, d.hsv.2);
                if c3_to_u8(d.keypoints[d.selected].color) != prev {
                    dirty = true;
                }
            }
            let cx = field.min.x + ((360 - d.hsv.0) as f32 / 360.0) * (field.width() - 1.0);
            let cy = field.min.y + ((255 - d.hsv.1) as f32 / 255.0) * (field.height() - 1.0);
            let fp = ui.painter_at(field);
            fp.rect_filled(Rect::from_min_size(Pos2::new(cx - 8.0, cy - 0.5), Vec2::new(18.0, 3.0)), 0.0, Color32::BLACK);
            fp.rect_filled(Rect::from_min_size(Pos2::new(cx - 0.5, cy - 8.0), Vec2::new(3.0, 18.0)), 0.0, Color32::BLACK);
            fp.rect_filled(Rect::from_min_size(Pos2::new(cx - 7.0, cy + 0.5), Vec2::new(16.0, 1.0)), 0.0, Color32::WHITE);
            fp.rect_filled(Rect::from_min_size(Pos2::new(cx + 0.5, cy - 7.0), Vec2::new(1.0, 16.0)), 0.0, Color32::WHITE);

            let strip = Rect::from_min_size(Pos2::new(field.max.x + 10.0, main_top), Vec2::new(strip_w, main_h));
            sunken(&p, strip);
            let top_c = hsv_to_rgb(d.hsv.0, d.hsv.1, 255);
            let tc = Color32::from_rgb(top_c[0], top_c[1], top_c[2]);
            let mut smesh = egui::Mesh::default();
            smesh.colored_vertex(strip.left_top(), tc);
            smesh.colored_vertex(strip.right_top(), tc);
            smesh.colored_vertex(strip.right_bottom(), Color32::BLACK);
            smesh.colored_vertex(strip.left_bottom(), Color32::BLACK);
            smesh.add_triangle(0, 1, 2);
            smesh.add_triangle(0, 2, 3);
            p.add(smesh);
            let strip_hit = strip.expand2(Vec2::new(8.0, 0.0));
            crate::color_editors::push_modal_direct_drag(ctx, strip_hit);
            let sresp = ui.interact(strip_hit, ui.id().with("cseq_strip"), Sense::click_and_drag());
            if let Some(q) = sresp.interact_pointer_pos().filter(|_| sresp.is_pointer_button_down_on() || sresp.clicked()) {
                let prev = c3_to_u8(d.keypoints[d.selected].color);
                let sh = (strip.height() - 1.0).max(1.0);
                let val = 255 - (((q.y - strip.min.y).clamp(0.0, sh) / sh) * 255.0).round() as i32;
                d.set_selected_hsv(d.hsv.0, d.hsv.1, val);
                if c3_to_u8(d.keypoints[d.selected].color) != prev {
                    dirty = true;
                }
            }
            let ay = strip.min.y + ((255 - d.hsv.2) as f32 / 255.0) * (strip.height() - 1.0);
            p.add(Shape::convex_polygon(
                vec![Pos2::new(strip.max.x + 2.0, ay), Pos2::new(strip.max.x + 8.0, ay - 5.0), Pos2::new(strip.max.x + 8.0, ay + 5.0)],
                pal.text,
                Stroke::NONE,
            ));

            let rx = strip.max.x + 14.0;
            let rw = (o.x + body_sz.x - pad - rx).max(176.0);
            let rgb = c3_to_u8(d.keypoints[d.selected].color);
            let sw_h = 20.0;
            let sw = Rect::from_min_size(Pos2::new(rx, main_top), Vec2::new(rw, sw_h));
            sunken(&p, sw);
            p.rect_filled(sw, 0.0, Color32::from_rgb(rgb[0], rgb[1], rgb[2]));

            let col_gap = 8.0;
            let col_w = (rw - col_gap) * 0.5;
            let lbl_w = 40.0;
            let box_w = (col_w - lbl_w - 4.0).max(44.0);
            let row_h = 21.0;
            let row_pitch = ((main_h - sw_h - 6.0) / 4.0).clamp(23.0, 27.0);
            let r0 = main_top + sw_h + 6.0;
            let col0_x = rx + lbl_w + 4.0;
            let col1_x = rx + col_w + col_gap + lbl_w + 4.0;

            let spins: [(&str, f32, f32, i32, i32); 6] = [
                ("Hue:", col0_x, r0, d.hsv.0, 359),
                ("Sat:", col0_x, r0 + row_pitch, d.hsv.1, 255),
                ("Val:", col0_x, r0 + row_pitch * 2.0, d.hsv.2, 255),
                ("Red:", col1_x, r0, rgb[0] as i32, 255),
                ("Green:", col1_x, r0 + row_pitch, rgb[1] as i32, 255),
                ("Blue:", col1_x, r0 + row_pitch * 2.0, rgb[2] as i32, 255),
            ];
            let mut changed_spin = None;
            for (i, (label, x, y, val, max)) in spins.iter().enumerate() {
                let rect = Rect::from_min_size(Pos2::new(*x, *y), Vec2::new(box_w, row_h));
                p.text(Pos2::new(rect.min.x - 4.0, rect.center().y), egui::Align2::RIGHT_CENTER, *label, font.clone(), pal.text);
                if let Some(v) = spin_box(ui, rect, i, *val, *max, &mut d.edit) {
                    changed_spin = Some((i, v));
                }
            }
            if let Some((i, v)) = changed_spin {
                match i {
                    0 => d.set_selected_hsv(v, d.hsv.1, d.hsv.2),
                    1 => d.set_selected_hsv(d.hsv.0, v, d.hsv.2),
                    2 => d.set_selected_hsv(d.hsv.0, d.hsv.1, v),
                    _ => {
                        let mut c = rgb;
                        c[i - 3] = v.clamp(0, 255) as u8;
                        d.set_selected_rgb(c);
                    }
                }
                dirty = true;
            }

            let r3 = r0 + row_pitch * 3.0;
            let hex_r = Rect::from_min_size(Pos2::new(col0_x, r3), Vec2::new(box_w, row_h));
            p.text(Pos2::new(hex_r.min.x - 4.0, hex_r.center().y), egui::Align2::RIGHT_CENTER, "Hex:", font.clone(), pal.text);
            p.rect_filled(hex_r, 4.0, pal.input_bg);
            p.rect_stroke(hex_r, 4.0, Stroke::new(1.0, pal.border_subtle), egui::StrokeKind::Inside);
            let shown_hex = format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
            let mut hex_txt = match &d.edit {
                Some((6, t)) => t.clone(),
                _ => shown_hex.clone(),
            };
            let hresp = ui.put(
                hex_r.shrink2(Vec2::new(3.0, 2.0)),
                egui::TextEdit::singleline(&mut hex_txt).frame(egui::Frame::NONE).font(font.clone()).text_color(pal.text),
            );
            if hresp.has_focus() {
                d.edit = Some((6, hex_txt.clone()));
                if hresp.changed() {
                    if let Some(c) = parse_hex(&hex_txt) {
                        if c != rgb {
                            d.set_selected_rgb(c);
                            dirty = true;
                        }
                    }
                }
                if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    if let Some(c) = parse_hex(&hex_txt) {
                        d.set_selected_rgb(c);
                        dirty = true;
                    }
                    d.edit = None;
                    hresp.surrender_focus();
                    consumed_key = true;
                } else if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    d.edit = None;
                    hresp.surrender_focus();
                    consumed_key = true;
                }
            }
            if hresp.lost_focus() {
                if let Some(c) = parse_hex(&hex_txt) {
                    if c != rgb {
                        d.set_selected_rgb(c);
                        dirty = true;
                    }
                }
                if matches!(d.edit, Some((6, _))) {
                    d.edit = None;
                }
            }

            let time_r = Rect::from_min_size(Pos2::new(col1_x, r3), Vec2::new(box_w, row_h));
            p.text(Pos2::new(time_r.min.x - 4.0, time_r.center().y), egui::Align2::RIGHT_CENTER, "Time:", font.clone(), pal.text);
            p.rect_filled(time_r, 4.0, pal.input_bg);
            p.rect_stroke(time_r, 4.0, Stroke::new(1.0, pal.border_subtle), egui::StrokeKind::Inside);
            let is_endpoint = d.selected == 0 || d.selected + 1 == d.keypoints.len();
            let t_str = fmt_num(d.keypoints[d.selected].time as f64);
            if is_endpoint {
                p.text(time_r.center(), egui::Align2::CENTER_CENTER, t_str, font.clone(), pal.text_dim);
            } else {
                let mut tt = d.time_edit.clone().unwrap_or(t_str);
                let tresp = ui.put(
                    time_r.shrink2(Vec2::new(3.0, 2.0)),
                    egui::TextEdit::singleline(&mut tt).frame(egui::Frame::NONE).font(font.clone()).text_color(pal.text),
                );
                if tresp.has_focus() {
                    d.time_edit = Some(tt.clone());
                    if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        if let Ok(v) = tt.trim().parse::<f32>() {
                            d.move_selected_time(v);
                            dirty = true;
                        }
                        d.time_edit = None;
                        tresp.surrender_focus();
                        consumed_key = true;
                    } else if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        d.time_edit = None;
                        tresp.surrender_focus();
                        consumed_key = true;
                    }
                }
                if tresp.lost_focus() {
                    if let Ok(v) = tt.trim().parse::<f32>() {
                        d.move_selected_time(v);
                        dirty = true;
                    }
                    d.time_edit = None;
                }
            }

            let mut bx = o.x + pad;
            let bw_add = if compact { 60.0 } else { 78.0 };
            let bw_del = if compact { 50.0 } else { 72.0 };
            let bw_rev = if compact { 56.0 } else { 68.0 };
            let bw_rst = if compact { 48.0 } else { 60.0 };
            if button(ui, Rect::from_min_size(Pos2::new(bx, fy), Vec2::new(bw_add, footer_h)), if compact { "+ Stop" } else { "+ Add Stop" }) {
                let next_i = (d.selected + 1).min(d.keypoints.len() - 1);
                let prev_i = if next_i == d.selected { d.selected.saturating_sub(1) } else { d.selected };
                let mid = (d.keypoints[prev_i].time + d.keypoints[next_i].time) * 0.5;
                if d.insert_at(mid) {
                    dirty = true;
                }
            }
            bx += bw_add + 5.0;
            if button(ui, Rect::from_min_size(Pos2::new(bx, fy), Vec2::new(bw_del, footer_h)), if compact { "Del" } else { "Delete" }) {
                if d.delete_selected() {
                    dirty = true;
                }
            }
            bx += bw_del + 5.0;
            if button(ui, Rect::from_min_size(Pos2::new(bx, fy), Vec2::new(bw_rev, footer_h)), "Reverse") {
                for k in &mut d.keypoints {
                    k.time = 1.0 - k.time;
                }
                d.keypoints.reverse();
                d.select(d.keypoints.len().saturating_sub(1).saturating_sub(d.selected));
                dirty = true;
            }
            bx += bw_rev + 5.0;
            if button(ui, Rect::from_min_size(Pos2::new(bx, fy), Vec2::new(bw_rst, footer_h)), "Reset") {
                d.keypoints = vec![
                    ColorSequenceKeypoint::new(0.0, Color3::new(1.0, 1.0, 1.0)),
                    ColorSequenceKeypoint::new(1.0, Color3::new(1.0, 1.0, 1.0)),
                ];
                d.select(0);
                dirty = true;
            }

            let ok_w = 68.0;
            if primary_button(ui, Rect::from_min_size(Pos2::new(o.x + body_sz.x - pad - ok_w * 2.0 - 8.0, fy), Vec2::new(ok_w, footer_h)), "OK") {
                if let Some((6, ref t)) = d.edit {
                    if let Some(c) = parse_hex(t) {
                        d.set_selected_rgb(c);
                    }
                }
                out = ColorSeqOut::Ok(d.sequence());
            }
            if button(ui, Rect::from_min_size(Pos2::new(o.x + body_sz.x - pad - ok_w, fy), Vec2::new(ok_w, footer_h)), "Cancel") {
                out = ColorSeqOut::Cancel;
            }
        });

    if matches!(out, ColorSeqOut::None) && dirty {
        out = ColorSeqOut::Changed(d.sequence());
    }
    if !consumed_key && frame > d.opened_frame && d.edit.is_none() && d.time_edit.is_none() && matches!(out, ColorSeqOut::None) {
        let (esc, enter) = ctx.input(|i| (i.key_pressed(egui::Key::Escape), i.key_pressed(egui::Key::Enter)));
        if esc {
            out = ColorSeqOut::Cancel;
        } else if enter {
            out = ColorSeqOut::Ok(d.sequence());
        }
    }
    out
}

// ============================================================ NumberSequenceDialog

pub struct NumberSequenceDialog {
    pub prop: String,
    pub attr_key: Option<String>,
    pub spec: NumberSeqSpec,
    pub originals: Vec<(Ref, Variant)>,
    pub keypoints: Vec<NumberSequenceKeypoint>,
    pub selected: usize,
    dragging: Option<(usize, DragPart)>,
    edit_field: Option<(usize, String)>,
    pub opened_frame: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragPart {
    Node,
    EnvTop,
    EnvBot,
}

pub enum NumberSeqOut {
    None,
    Changed(NumberSequence),
    Ok(NumberSequence),
    Cancel,
}

impl NumberSequenceDialog {
    pub fn new(
        prop: &str,
        attr_key: Option<String>,
        spec: NumberSeqSpec,
        originals: Vec<(Ref, Variant)>,
        initial: NumberSequence,
        frame: u64,
    ) -> Self {
        let mut keypoints = initial.keypoints;
        let max_v = keypoints.iter().map(|k| k.value).fold(spec.max_v, f32::max);
        let min_v = keypoints.iter().map(|k| k.value).fold(spec.min_v, f32::min);
        normalize_number_seq(&mut keypoints, min_v, max_v);
        Self {
            prop: prop.to_string(),
            attr_key,
            spec: NumberSeqSpec { min_v, max_v, allow_envelope: spec.allow_envelope },
            originals,
            keypoints,
            selected: 0,
            dragging: None,
            edit_field: None,
            opened_frame: frame,
        }
    }

    pub fn sequence(&self) -> NumberSequence {
        NumberSequence { keypoints: self.keypoints.clone() }
    }

    fn move_selected(&mut self, new_t: f32, new_v: f32) {
        let last = self.keypoints.len() - 1;
        let v = new_v.clamp(self.spec.min_v, self.spec.max_v);
        self.keypoints[self.selected].value = v;
        if self.selected > 0 && self.selected < last {
            self.keypoints[self.selected].time = new_t.clamp(0.001, 0.999);
            while self.selected > 1 && self.keypoints[self.selected].time < self.keypoints[self.selected - 1].time {
                self.keypoints.swap(self.selected, self.selected - 1);
                self.selected -= 1;
            }
            while self.selected + 1 < last && self.keypoints[self.selected].time > self.keypoints[self.selected + 1].time {
                self.keypoints.swap(self.selected, self.selected + 1);
                self.selected += 1;
            }
        }
    }

    fn insert_at(&mut self, t: f32, v: f32) -> bool {
        if self.keypoints.len() >= MAX_KEYPOINTS {
            return false;
        }
        let t = t.clamp(0.001, 0.999);
        let v = v.clamp(self.spec.min_v, self.spec.max_v);
        let pos = self.keypoints.partition_point(|k| k.time < t).clamp(1, self.keypoints.len() - 1);
        self.keypoints.insert(pos, NumberSequenceKeypoint::new(t, v, 0.0));
        self.selected = pos;
        self.edit_field = None;
        true
    }

    fn delete_selected(&mut self) -> bool {
        let last = self.keypoints.len() - 1;
        if self.selected == 0 || self.selected == last || self.keypoints.len() <= 2 {
            return false;
        }
        self.keypoints.remove(self.selected);
        self.selected = self.selected.min(self.keypoints.len() - 1);
        self.edit_field = None;
        true
    }
}

pub fn number_sequence_dialog_ui(ctx: &egui::Context, d: &mut NumberSequenceDialog, frame: u64) -> NumberSeqOut {
    let mut consumed_key = false;
    let mut out = NumberSeqOut::None;
    let mut dirty = false;
    let (compact, title_h, total_sz, init_pos) = responsive_modal_layout(ctx, NUMBER_SEQ_DIALOG_SIZE);
    let body_sz = Vec2::new(total_sz.x, (total_sz.y - title_h).max(210.0));

    let backdrop = egui::Area::new(egui::Id::new("nseq_dialog_block"))
        .order(egui::Order::Foreground)
        .fixed_pos(ctx.content_rect().min)
        .show(ctx, |ui| {
            let (_, _) = ui.allocate_exact_size(ctx.content_rect().size(), Sense::click_and_drag());
        });
    let backdrop_layer = backdrop.response.layer_id;

    egui::Area::new(egui::Id::new("nseq_dialog"))
        .order(egui::Order::Foreground)
        .constrain_to(ctx.content_rect())
        .fixed_pos(init_pos)
        .show(ctx, |ui| {
            let pal = crate::studio_ui::theme::current();
            let dialog_layer = ui.layer_id();
            ui.ctx().memory_mut(|m| m.areas_mut().set_sublayer(backdrop_layer, dialog_layer));
            let (full, _) = ui.allocate_exact_size(total_sz, Sense::click_and_drag());
            let o = full.min + Vec2::new(0.0, title_h);
            let p = ui.painter().clone();
            let font = FontId::proportional(if compact { 11.5 } else { UI_FONT });

            p.rect_filled(full, 8.0, pal.popup_bg);
            let title = Rect::from_min_size(full.min, Vec2::new(body_sz.x, title_h));
            let top_round = egui::CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 };
            p.rect_filled(title, top_round, pal.bar);
            p.line_segment([title.left_bottom(), title.right_bottom()], Stroke::new(1.0, pal.divider));
            let title_text = match &d.attr_key {
                Some(k) => format!("Number Sequence — {k}"),
                None => format!("Number Sequence — {}", d.prop),
            };
            p.text(title.center(), egui::Align2::CENTER_CENTER, title_text, font.clone(), pal.text);
            let close_hit = Rect::from_center_size(Pos2::new(title.max.x - title_h * 0.5, title.center().y), Vec2::splat(title_h));
            let close_resp = ui.interact(close_hit, ui.id().with("nseq_close"), Sense::click());
            rustudio_engine::ti::paint(&p, Rect::from_center_size(close_hit.center(), Vec2::splat(14.0)), "x", if close_resp.hovered() { pal.text } else { pal.text_muted });
            if close_resp.clicked() {
                out = NumberSeqOut::Cancel;
            }
            p.rect_stroke(full, 8.0, Stroke::new(1.0, pal.border), egui::StrokeKind::Inside);

            // 2D curve canvas sized dynamically to fit above fields & footer
            let canvas_h = (body_sz.y - 108.0).clamp(110.0, 210.0);
            let canvas = Rect::from_min_size(o + Vec2::new(42.0, 12.0), Vec2::new(body_sz.x - 58.0, canvas_h));
            sunken(&p, canvas);
            p.rect_filled(canvas, 2.0, pal.input_bg);

            let min_v = d.spec.min_v;
            let span = (d.spec.max_v - min_v).max(1e-4);
            let map = |t: f32, v: f32| {
                Pos2::new(
                    canvas.min.x + t.clamp(0.0, 1.0) * canvas.width(),
                    canvas.max.y - ((v - min_v) / span).clamp(0.0, 1.0) * canvas.height(),
                )
            };
            let unmap = |pt: Pos2| {
                let t = ((pt.x - canvas.min.x) / canvas.width()).clamp(0.0, 1.0);
                let v = min_v + (1.0 - ((pt.y - canvas.min.y) / canvas.height()).clamp(0.0, 1.0)) * span;
                (t, v)
            };

            // Grid & Y labels
            for i in 0..=4 {
                let f = i as f32 / 4.0;
                let y = canvas.max.y - f * canvas.height();
                p.line_segment([Pos2::new(canvas.min.x, y), Pos2::new(canvas.max.x, y)], Stroke::new(1.0, pal.border_subtle));
                let val = d.spec.min_v + f * span;
                p.text(Pos2::new(canvas.min.x - 6.0, y), egui::Align2::RIGHT_CENTER, fmt_num(val as f64), FontId::proportional(10.5), pal.text_muted);
                let x = canvas.min.x + f * canvas.width();
                p.line_segment([Pos2::new(x, canvas.min.y), Pos2::new(x, canvas.max.y)], Stroke::new(1.0, pal.border_subtle));
            }

            // Envelope band
            if d.spec.allow_envelope && d.keypoints.iter().any(|k| k.envelope > 1e-4) {
                let mut mesh = egui::Mesh::default();
                for w in d.keypoints.windows(2) {
                    let base = mesh.vertices.len() as u32;
                    mesh.colored_vertex(map(w[0].time, w[0].value + w[0].envelope), pal.accent_soft);
                    mesh.colored_vertex(map(w[1].time, w[1].value + w[1].envelope), pal.accent_soft);
                    mesh.colored_vertex(map(w[1].time, w[1].value - w[1].envelope), pal.accent_soft);
                    mesh.colored_vertex(map(w[0].time, w[0].value - w[0].envelope), pal.accent_soft);
                    mesh.add_triangle(base, base + 1, base + 2);
                    mesh.add_triangle(base, base + 2, base + 3);
                }
                p.add(Shape::mesh(mesh));
            }

            // Curve polyline
            let pts: Vec<Pos2> = d.keypoints.iter().map(|k| map(k.time, k.value)).collect();
            p.add(Shape::line(pts, Stroke::new(2.0, pal.accent)));

            // Pointer interaction on canvas
            let canvas_hit = canvas.expand(8.0);
            crate::color_editors::push_modal_direct_drag(ctx, canvas_hit);
            let cresp = ui.interact(canvas_hit, ui.id().with("nseq_canvas"), Sense::click_and_drag());
            if cresp.drag_started() || cresp.clicked() {
                if let Some(pos) = cresp.interact_pointer_pos() {
                    let mut hit: Option<(usize, DragPart)> = d
                        .keypoints
                        .iter()
                        .enumerate()
                        .min_by(|(_, a), (_, b)| {
                            let da = (map(a.time, a.value) - pos).length();
                            let db = (map(b.time, b.value) - pos).length();
                            da.total_cmp(&db)
                        })
                        .filter(|(_, k)| (map(k.time, k.value) - pos).length() <= 18.0)
                        .map(|(i, _)| (i, DragPart::Node));
                    if hit.is_none() && d.spec.allow_envelope {
                        let sk = d.keypoints[d.selected];
                        let top_h = map(sk.time, sk.value + sk.envelope);
                        let bot_h = map(sk.time, sk.value - sk.envelope);
                        if (pos - top_h).length() <= 14.0 {
                            hit = Some((d.selected, DragPart::EnvTop));
                        } else if (pos - bot_h).length() <= 14.0 {
                            hit = Some((d.selected, DragPart::EnvBot));
                        }
                    }
                    if let Some((idx, part)) = hit {
                        d.selected = idx;
                        d.edit_field = None;
                        if cresp.drag_started() {
                            d.dragging = Some((idx, part));
                        }
                    } else if cresp.clicked() && canvas.contains(pos) {
                        let (t, v) = unmap(pos);
                        if d.insert_at(t, v) {
                            dirty = true;
                        }
                    }
                }
            }
            if cresp.dragged() {
                if let (Some((_, part)), Some(pos)) = (d.dragging, cresp.interact_pointer_pos()) {
                    let (t, v) = unmap(pos);
                    match part {
                        DragPart::Node => {
                            d.move_selected(t, v);
                            d.dragging = Some((d.selected, DragPart::Node));
                        }
                        DragPart::EnvTop | DragPart::EnvBot => {
                            let cur = d.keypoints[d.selected].value;
                            d.keypoints[d.selected].envelope = (v - cur).abs().min(span);
                        }
                    }
                    dirty = true;
                }
            }
            if cresp.drag_stopped() {
                d.dragging = None;
            }

            // Draw keypoint nodes
            for (i, k) in d.keypoints.iter().enumerate() {
                let pt = map(k.time, k.value);
                let sel = i == d.selected;
                let node_fill = if sel { pal.accent } else if pal.is_light { pal.panel } else { pal.text };
                let node_stroke = if pal.is_light { pal.border_strong } else { pal.canvas };
                p.circle_filled(pt, if sel { 6.5 } else { 5.0 }, node_fill);
                p.circle_stroke(pt, if sel { 6.5 } else { 5.0 }, Stroke::new(1.5, node_stroke));
            }

            // Selected keypoint Time / Value / Envelope numeric fields
            let ry = canvas.max.y + 18.0;
            let is_end = d.selected == 0 || d.selected + 1 == d.keypoints.len();
            let fields: [(&str, f32, f32, bool); 3] = [
                ("Time:", 54.0, d.keypoints[d.selected].time, is_end),
                ("Value:", 178.0, d.keypoints[d.selected].value, false),
                ("Envelope:", 320.0, d.keypoints[d.selected].envelope, !d.spec.allow_envelope),
            ];
            for (fi, (lbl, x, val, ro)) in fields.iter().enumerate() {
                let r = Rect::from_min_size(Pos2::new(o.x + *x, ry), Vec2::new(66.0, 22.0));
                p.text(Pos2::new(r.min.x - 5.0, r.center().y), egui::Align2::RIGHT_CENTER, *lbl, font.clone(), pal.text);
                p.rect_filled(r, 4.0, pal.input_bg);
                p.rect_stroke(r, 4.0, Stroke::new(1.0, pal.border_subtle), egui::StrokeKind::Inside);
                let s_val = fmt_num(*val as f64);
                if *ro {
                    p.text(r.center(), egui::Align2::CENTER_CENTER, s_val, font.clone(), pal.text_dim);
                } else {
                    let mut buf = match &d.edit_field {
                        Some((idx, s)) if *idx == fi => s.clone(),
                        _ => s_val,
                    };
                    let resp = ui.put(
                        r.shrink2(Vec2::new(4.0, 2.0)),
                        egui::TextEdit::singleline(&mut buf).frame(egui::Frame::NONE).font(font.clone()).text_color(pal.text),
                    );
                    if resp.has_focus() {
                        d.edit_field = Some((fi, buf.clone()));
                        if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            if let Ok(nv) = buf.trim().parse::<f32>() {
                                match fi {
                                    0 => d.move_selected(nv, d.keypoints[d.selected].value),
                                    1 => d.move_selected(d.keypoints[d.selected].time, nv),
                                    _ => d.keypoints[d.selected].envelope = nv.max(0.0),
                                }
                                dirty = true;
                            }
                            d.edit_field = None;
                            resp.surrender_focus();
                            consumed_key = true;
                        } else if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            d.edit_field = None;
                            resp.surrender_focus();
                            consumed_key = true;
                        }
                    }
                    if resp.lost_focus() {
                        if let Ok(nv) = buf.trim().parse::<f32>() {
                            match fi {
                                0 => d.move_selected(nv, d.keypoints[d.selected].value),
                                1 => d.move_selected(d.keypoints[d.selected].time, nv),
                                _ => d.keypoints[d.selected].envelope = nv.max(0.0),
                            }
                            dirty = true;
                        }
                        if matches!(d.edit_field, Some((idx, _)) if idx == fi) {
                            d.edit_field = None;
                        }
                    }
                }
            }

            // Action & footer buttons
            let fy = o.y + body_sz.y - 36.0;
            if button(ui, Rect::from_min_size(Pos2::new(o.x + 16.0, fy), Vec2::new(82.0, 28.0)), "Delete Stop") {
                if d.delete_selected() {
                    dirty = true;
                }
            }
            if button(ui, Rect::from_min_size(Pos2::new(o.x + 106.0, fy), Vec2::new(72.0, 28.0)), "Reset") {
                let v = 0.0_f32.clamp(d.spec.min_v, d.spec.max_v);
                d.keypoints = vec![
                    NumberSequenceKeypoint::new(0.0, v, 0.0),
                    NumberSequenceKeypoint::new(1.0, v, 0.0),
                ];
                d.selected = 0;
                dirty = true;
            }
            if primary_button(ui, Rect::from_min_size(Pos2::new(o.x + body_sz.x - 166.0, fy), Vec2::new(72.0, 28.0)), "OK") {
                out = NumberSeqOut::Ok(d.sequence());
            }
            if button(ui, Rect::from_min_size(Pos2::new(o.x + body_sz.x - 86.0, fy), Vec2::new(72.0, 28.0)), "Cancel") {
                out = NumberSeqOut::Cancel;
            }
        });

    if matches!(out, NumberSeqOut::None) && dirty {
        out = NumberSeqOut::Changed(d.sequence());
    }
    if !consumed_key && frame > d.opened_frame && d.edit_field.is_none() && matches!(out, NumberSeqOut::None) {
        let (esc, enter) = ctx.input(|i| (i.key_pressed(egui::Key::Escape), i.key_pressed(egui::Key::Enter)));
        if esc {
            out = NumberSeqOut::Cancel;
        } else if enter {
            out = NumberSeqOut::Ok(d.sequence());
        }
    }
    out
}
