//! The Terrain Editor panel's widgets, drawn as Studio's Terrain Editor
//! plugin draws them (its Foundation-style controls, read off the offline Studio
//! screenshots at 1:1): the Create / Edit tab strip, the tool tiles (four
//! across), collapsible "… Settings" sections, label + control rows with a
//! fixed label column, segmented controls (text or icon), slider + number
//! box, checkboxes, X Y Z number triples, the material grid (six across,
//! a lit ball per material) and the full-width blue button.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Mutex, OnceLock};

use egui::{pos2, vec2, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2};


/// Legacy constants retained only for compatibility; live rendering uses `crate::studio_ui::theme::current()`.
#[allow(dead_code)]
pub const TAB_BAR: Color32 = Color32::from_rgb(32, 34, 39);
#[allow(dead_code)]
pub const FIELD: Color32 = Color32::from_rgb(39, 41, 48);
#[allow(dead_code)]
pub const BORDER: Color32 = Color32::from_rgb(53, 55, 65);
#[allow(dead_code)]
pub const SELECTED: Color32 = Color32::from_rgb(53, 55, 65);
#[allow(dead_code)]
pub const TILE_ON: Color32 = Color32::from_rgb(53, 55, 64);

/// Left edge of a row's label, the label column's width and row heights.
pub const INDENT: f32 = 29.0;
pub const LABEL_W: f32 = 105.0;
pub const ROW_H: f32 = 24.0;
pub const ROW_GAP: f32 = 10.0;

pub fn font() -> FontId {
    FontId::proportional(14.0)
}

fn bold() -> FontId {
    static BOLD: OnceLock<FontId> = OnceLock::new();
    BOLD.get_or_init(|| FontId::new(14.0, egui::FontFamily::Name("bold".into()))).clone()
}

/// Section headers: Builder Sans Bold (ti::install always sets "bold").
fn header_font(_ui: &Ui) -> FontId {
    bold()
}

/// The Create / Edit strip: the picked tab has a 2 px accent line on top
/// and the panel's colour; the strip is a shade lighter.
pub fn tabs(ui: &mut Ui, names: &[&str], current: &mut usize) -> bool {
    let pal = crate::studio_ui::theme::current();
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(vec2(w, 31.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 0.0, pal.bar);
    p.line_segment([r.left_bottom(), r.right_bottom()], Stroke::new(1.0, pal.divider));
    let mut x = r.min.x;
    let mut changed = false;
    for (i, n) in names.iter().enumerate() {
        let active = *current == i;
        let text_col = if active { pal.text } else { pal.text_muted };
        let galley = ui.painter().layout_no_wrap((*n).to_owned(), font(), text_col);
        let tw = galley.size().x;
        let tab = Rect::from_min_size(pos2(x, r.min.y), vec2((tw + 42.0).max(84.0), r.height()));
        let resp = ui.interact(tab, ui.id().with(("te_tab", i)), Sense::click());
        if resp.clicked() && !active {
            *current = i;
            changed = true;
        }
        let p = ui.painter();
        if active {
            p.rect_filled(tab, 0.0, pal.tab_active);
            p.rect_filled(Rect::from_min_size(tab.min, vec2(tab.width(), 2.0)), 0.0, pal.accent);
            p.line_segment([tab.right_top(), tab.right_bottom()], Stroke::new(1.0, pal.border));
            if i > 0 {
                p.line_segment([tab.left_top(), tab.left_bottom()], Stroke::new(1.0, pal.border));
            }
        } else if resp.hovered() {
            p.rect_filled(tab, 0.0, pal.tab_hover);
        }
        p.galley(tab.center() + vec2(0.0, 1.0) - galley.size() * 0.5, galley, text_col);
        x = tab.max.x;
    }
    changed
}

/// A tool tile: icon above its name, 86 × 60, four to a row.
pub struct TileIcon {
    pub icon: &'static str,
    /// A small coloured glyph at the icon's top right (Studio's tool icons
    /// are white with one coloured mark: Draw's green plus, Smooth's
    /// purple, Paint's green brush, Flatten's red line …).
    pub mark: Option<(&'static str, Color32)>,
}

pub fn tiles<T: Copy + PartialEq>(ui: &mut Ui, items: &[(T, &str, TileIcon)], current: Option<T>) -> Option<T> {
    let pal = crate::studio_ui::theme::current();
    let mut clicked = None;
    // Studio's Grid: 84 × 60 cells, 2 px apart, floor((W + 2) / 86) across.
    let cols = (((ui.available_width() + 2.0) / 86.0).floor() as usize).max(1);
    let tile = vec2(86.0, 60.0);
    let left = ui.min_rect().min.x + 3.0;
    for row in items.chunks(cols) {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), tile.y + 4.0), Sense::hover());
        for (i, (t, name, icon)) in row.iter().enumerate() {
            let tr = Rect::from_min_size(pos2(left + i as f32 * tile.x, r.min.y + 2.0), tile).shrink(1.5);
            let resp = ui.interact(tr, ui.id().with(("te_tile", name)), Sense::click());
            let p = ui.painter();
            let on = current == Some(*t);
            let (bg, border, fg) = if on {
                (pal.selection, pal.accent, pal.selection_text)
            } else if resp.hovered() {
                (pal.card_hover, pal.border_strong, pal.text)
            } else {
                (pal.card, pal.border_subtle, pal.text)
            };
            p.rect_filled(tr, 6.0, bg);
            p.rect_stroke(tr, 6.0, Stroke::new(1.0, border), StrokeKind::Inside);
            let ic = Rect::from_center_size(pos2(tr.center().x, tr.min.y + 20.0), Vec2::splat(25.0));
            rustudio_engine::ti::paint(p, ic, icon.icon, fg);
            if let Some((m, c)) = icon.mark {
                let mr = Rect::from_center_size(ic.right_top() + vec2(-1.0, 3.0), Vec2::splat(13.0));
                rustudio_engine::ti::paint(p, mr, m, c);
            }
            p.text(pos2(tr.center().x, tr.max.y - 12.0), Align2::CENTER_CENTER, *name, font(), fg);
            if resp.clicked() {
                clicked = Some(*t);
            }
        }
    }
    clicked
}

/// A section header ("Brush Settings") with its chevron; click folds it.
/// Returns whether it is open.
pub fn section(ui: &mut Ui, title: &str) -> bool {
    let pal = crate::studio_ui::theme::current();
    let id = ui.id().with(("te_section", title));
    let mut open = ui.data_mut(|d| *d.get_persisted_mut_or_insert_with(id, || true));
    ui.add_space(4.0);
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
    if resp.clicked() {
        open = !open;
        ui.data_mut(|d| d.insert_persisted(id, open));
    }
    let p = ui.painter();
    let chev = Rect::from_center_size(pos2(r.min.x + 17.0, r.center().y), Vec2::splat(14.0));
    rustudio_engine::ti::paint(p, chev, if open { "chevron-down" } else { "chevron-right" }, pal.text_muted);
    p.text(pos2(r.min.x + INDENT, r.center().y), Align2::LEFT_CENTER, title, header_font(ui), pal.text);
    open
}

/// One settings row: the label in its column (top aligned) and `add`'s
/// controls in the rest, `h` tall.
pub fn row<R>(ui: &mut Ui, label: &str, h: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let pal = crate::studio_ui::theme::current();
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    ui.painter().text(
        pos2(r.min.x + INDENT, r.min.y + ROW_H * 0.5 - 1.0),
        Align2::LEFT_CENTER,
        label,
        font(),
        pal.text,
    );
    let ctl = Rect::from_min_max(pos2(r.min.x + INDENT + LABEL_W, r.min.y), pos2(r.max.x - 8.0, r.max.y));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(ctl).layout(egui::Layout::left_to_right(egui::Align::Min)));
    let out = add(&mut child);
    ui.add_space(ROW_GAP);
    out
}

/// A label on its own line across the panel ("Source Material").
pub fn caption(ui: &mut Ui, label: &str) {
    let pal = crate::studio_ui::theme::current();
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    ui.painter().text(pos2(r.min.x + INDENT, r.center().y), Align2::LEFT_CENTER, label, font(), pal.text_muted);
    ui.add_space(4.0);
}

/// What a segment shows.
pub enum Seg {
    Text(&'static str),
    Icon(&'static str),
}

/// Studio's segmented control: an outlined bar split evenly, the picked
/// segment filled. Text segments are 24 tall, icon ones 52.
pub fn segmented<T: Copy + PartialEq>(ui: &mut Ui, value: &mut T, opts: &[(T, Seg)]) -> bool {
    let pal = crate::studio_ui::theme::current();
    let icons = opts.iter().any(|(_, s)| matches!(s, Seg::Icon(_)));
    let h = if icons { 52.0 } else { ROW_H };
    let w = ui.available_width();
    // Each bar's own (auto) id: segments keyed only by index clicked the
    // same segment of every bar in the panel at once.
    let (r, bar) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    ui.painter().rect_filled(r, 5.0, pal.input_bg);
    let n = opts.len().max(1) as f32;
    let sw = r.width() / n;
    let mut changed = false;
    for (i, (v, s)) in opts.iter().enumerate() {
        let sr = Rect::from_min_size(pos2(r.min.x + i as f32 * sw, r.min.y), vec2(sw, h));
        let resp = ui.interact(sr, bar.id.with(("te_seg", i)), Sense::click());
        if resp.clicked() && *value != *v {
            *value = *v;
            changed = true;
        }
        let p = ui.painter();
        let active = *value == *v;
        if active {
            p.rect_filled(sr.shrink(1.0), 4.0, pal.selection);
        } else if resp.hovered() {
            p.rect_filled(sr.shrink(1.0), 4.0, pal.hover);
        }
        if i > 0 {
            p.line_segment([sr.left_top(), sr.left_bottom()], Stroke::new(1.0, pal.border));
        }
        let fg = if active { pal.selection_text } else { pal.text };
        match s {
            Seg::Text(t) => {
                // Narrow panel: the label shrinks to fit its segment.
                let mut f = font();
                let mut galley = p.layout_no_wrap((*t).to_owned(), f.clone(), fg);
                let tw = galley.size().x;
                if tw > sw - 6.0 && tw > 0.0 {
                    f.size = (f.size * (sw - 6.0) / tw).max(9.0);
                    galley = p.layout_no_wrap((*t).to_owned(), f, fg);
                }
                p.galley(sr.center() - galley.size() * 0.5, galley, fg);
            }
            Seg::Icon(ic) => {
                rustudio_engine::ti::paint(p, Rect::from_center_size(sr.center(), Vec2::splat(30.0)), ic, fg);
            }
        }
    }
    ui.painter().rect_stroke(r, 5.0, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    changed
}

/// Format an f32 with up to `decimals` places, trimming trailing zeros in-place.
fn fmt_number(v: f32, decimals: usize) -> String {
    let mut s = String::with_capacity(16);
    let _ = write!(s, "{v:.decimals$}");
    if s.contains('.') {
        let trimmed = s.trim_end_matches('0').trim_end_matches('.').len();
        s.truncate(trimmed);
    }
    s
}

/// A number box (Studio's dark field) for an f32, typed in; `decimals`
/// places shown.
pub fn number(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, value: &mut f32, w: f32, range: (f32, f32), decimals: usize) -> bool {
    let pal = crate::studio_ui::theme::current();
    let id = ui.id().with(("te_num", id));
    let (r, resp) = ui.allocate_exact_size(vec2(w, ROW_H), Sense::click());
    ui.painter().rect_filled(r, 4.0, pal.input_bg);
    ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    let mut editing: Option<String> = ui.data(|d| d.get_temp(id));
    if resp.clicked() && editing.is_none() {
        editing = Some(fmt_number(*value, decimals));
    }
    let mut changed = false;
    if let Some(mut text) = editing {
        let te = egui::TextEdit::singleline(&mut text)
            .frame(egui::Frame::NONE)
            .font(font())
            .margin(vec2(8.0, 3.0))
            .desired_width(w - 4.0);
        let out = ui.put(r, te);
        if resp.clicked() {
            out.request_focus();
        }
        let commit = out.lost_focus();
        if commit {
            if let Ok(v) = text.trim().parse::<f32>() {
                let v = v.clamp(range.0, range.1);
                changed = v != *value;
                *value = v;
            }
            ui.data_mut(|d| d.remove::<String>(id));
        } else {
            ui.data_mut(|d| d.insert_temp(id, text));
        }
    } else {
        ui.painter().text(
            pos2(r.min.x + 8.0, r.center().y),
            Align2::LEFT_CENTER,
            fmt_number(*value, decimals),
            font(),
            pal.text,
        );
    }
    changed
}

/// Number box then a slider across the rest (Brush Size, Strength,
/// Blending): white fill to the knob, a 16 px white knob.
pub fn slider(ui: &mut Ui, id: &str, value: &mut f32, range: (f32, f32), step: f32, decimals: usize) -> bool {
    let mut changed = number(ui, id, value, 50.0, range, decimals);
    ui.add_space(10.0);
    let w = ui.available_width();
    let (r, resp) = ui.allocate_exact_size(vec2(w, ROW_H), Sense::click_and_drag());
    let track = Rect::from_min_max(pos2(r.min.x + 8.0, r.center().y - 2.0), pos2(r.max.x - 8.0, r.center().y + 2.0));
    if let (true, Some(pp)) = ((resp.dragged() || resp.clicked()) && track.width() > 0.0, resp.interact_pointer_pos()) {
        let t = ((pp.x - track.min.x) / track.width()).clamp(0.0, 1.0);
        let mut v = range.0 + t * (range.1 - range.0);
        if step > 0.0 {
            v = (v / step).round() * step;
        }
        let v = v.clamp(range.0, range.1);
        if v != *value {
            *value = v;
            changed = true;
        }
    }
    let t = ((*value - range.0) / (range.1 - range.0).max(1e-6)).clamp(0.0, 1.0);
    let kx = track.min.x + t * track.width();
    let pal = crate::studio_ui::theme::current();
    let p = ui.painter();
    p.rect_filled(track, 2.0, pal.slider_track);
    p.rect_filled(Rect::from_min_max(track.min, pos2(kx, track.max.y)), 2.0, pal.slider_fill);
    p.circle_filled(pos2(kx, track.center().y), 7.5, pal.accent);
    p.circle_stroke(pos2(kx, track.center().y), 7.5, Stroke::new(1.5, pal.text_on_accent));
    changed
}

/// Studio's checkbox: an outlined 18 px square, accent filled with contrast tick when on.
pub fn checkbox(ui: &mut Ui, value: &mut bool, text: Option<&str>) -> bool {
    let pal = crate::studio_ui::theme::current();
    let galley = text.map(|t| ui.painter().layout_no_wrap(t.to_owned(), font(), pal.text));
    let tw = galley.as_ref().map(|g| g.size().x + 10.0).unwrap_or(0.0);
    let (r, resp) = ui.allocate_exact_size(vec2(22.0 + tw, ROW_H - 2.0), Sense::click());
    let b = Rect::from_center_size(pos2(r.min.x + 9.0, r.center().y), Vec2::splat(17.0));
    let p = ui.painter();
    if *value {
        p.rect_filled(b, 4.0, pal.accent);
        rustudio_engine::ti::paint(p, b.shrink(2.0), "check", pal.text_on_accent);
    } else {
        p.rect_filled(b, 4.0, pal.checkbox_bg);
        p.rect_stroke(b, 4.0, Stroke::new(1.0, if resp.hovered() { pal.accent } else { pal.border_strong }), StrokeKind::Inside);
    }
    if let Some(g) = galley {
        p.galley(pos2(b.max.x + 10.0, r.center().y - g.size().y * 0.5), g, pal.text);
    }
    if resp.clicked() {
        *value = !*value;
        return true;
    }
    false
}

/// X [ ] Y [ ] Z [ ] number boxes (Selection Size / Position, Rotation).
pub fn vec3(ui: &mut Ui, id: &str, v: &mut [f32; 3], range: (f32, f32)) -> bool {
    let pal = crate::studio_ui::theme::current();
    let mut changed = false;
    let bw = ((ui.available_width() - 3.0 * 18.0) / 3.0).clamp(30.0, 54.0);
    for (k, axis) in ["X", "Y", "Z"].iter().enumerate() {
        let (lr, _) = ui.allocate_exact_size(vec2(16.0, ROW_H), Sense::hover());
        ui.painter().text(lr.center(), Align2::CENTER_CENTER, *axis, font(), pal.text_muted);
        changed |= number(ui, (id, k), &mut v[k], bw, range, 2);
        ui.add_space(2.0);
    }
    changed
}

/// A wide text-like field for a whole number (Biome Size, Seed).
pub fn int_field(ui: &mut Ui, id: &str, value: &mut f32, range: (f32, f32)) -> bool {
    let w = ui.available_width();
    number(ui, id, value, w, range, 0)
}

/// The Seed: a whole number typed in (any integer; Studio hashes its text).
pub fn seed_field(ui: &mut Ui, id: &str, value: &mut i64) -> bool {
    let pal = crate::studio_ui::theme::current();
    let w = ui.available_width();
    let id = ui.id().with(("te_seed", id));
    let (r, resp) = ui.allocate_exact_size(vec2(w, ROW_H), Sense::click());
    ui.painter().rect_filled(r, 4.0, pal.input_bg);
    ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    let mut editing: Option<String> = ui.data(|d| d.get_temp(id));
    if resp.clicked() && editing.is_none() {
        editing = Some(value.to_string());
    }
    let mut changed = false;
    if let Some(mut text) = editing {
        let out = ui.put(r, egui::TextEdit::singleline(&mut text).frame(egui::Frame::NONE).font(font()).margin(vec2(8.0, 3.0)).desired_width(w - 4.0));
        if resp.clicked() {
            out.request_focus();
        }
        if out.lost_focus() {
            if let Ok(v) = text.trim().parse::<i64>() {
                changed = v != *value;
                *value = v;
            }
            ui.data_mut(|d| d.remove::<String>(id));
        } else {
            ui.data_mut(|d| d.insert_temp(id, text));
        }
    } else {
        ui.painter().text(pos2(r.min.x + 8.0, r.center().y), Align2::LEFT_CENTER, value.to_string(), font(), pal.text);
    }
    changed
}

/// The full-width accent button (Generate, Fill, Create …), or the muted
/// disabled one (Clear All Terrain while there is none).
pub fn primary(ui: &mut Ui, text: &str, enabled: bool) -> bool {
    let pal = crate::studio_ui::theme::current();
    let w = ui.available_width() - INDENT - 8.0;
    ui.horizontal(|ui| {
        ui.add_space(INDENT);
        let (r, resp) = ui.allocate_exact_size(vec2(w, 32.0), if enabled { Sense::click() } else { Sense::hover() });
        let p = ui.painter();
        let (bg, fg) = if enabled {
            (if resp.hovered() { pal.accent_hover } else { pal.accent }, pal.text_on_accent)
        } else {
            (pal.pill_bg, pal.text_dim)
        };
        p.rect_filled(r, 6.0, bg);
        p.text(r.center(), Align2::CENTER_CENTER, text, font(), fg);
        enabled && resp.clicked()
    })
    .inner
}

/// A bordered box for an image (Import's Heightmap / Colormap):
/// shows the file name once one is picked; click to choose.
pub fn image_box(ui: &mut Ui, name: Option<&str>, preview: Option<&egui::TextureHandle>) -> egui::Response {
    let pal = crate::studio_ui::theme::current();
    let (r, resp) = ui.allocate_exact_size(vec2(100.0, 100.0), Sense::click());
    let p = ui.painter();
    p.rect_filled(r, 6.0, if resp.hovered() { pal.card_hover } else { pal.input_bg });
    p.rect_stroke(r, 6.0, Stroke::new(1.0, pal.border), StrokeKind::Inside);
    if let Some(t) = preview {
        p.image(t.id(), r.shrink(2.0), Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
    } else if let Some(n) = name {
        p.text(r.center(), Align2::CENTER_CENTER, n, FontId::proportional(11.0), pal.text_muted);
    } else {
        rustudio_engine::ti::paint(p, Rect::from_center_size(r.center(), Vec2::splat(22.0)), "photo-plus", pal.text_muted);
    }
    resp
}

enum CachedBall {
    Ready(egui::TextureHandle),
    Unavailable,
}

#[derive(Default)]
struct BallCache {
    textured: HashMap<(u8, bool), CachedBall>,
    plain: HashMap<[u8; 3], egui::TextureHandle>,
}

static BALL_CACHE: OnceLock<Mutex<BallCache>> = OnceLock::new();

/// Max material ball textures baked per frame so 20+ packs completing at once
/// never hitch the UI thread on mobile.
const MAX_BAKES_PER_FRAME: usize = 2;

thread_local! {
    static GRID_TEX_IDS: RefCell<Vec<Option<egui::TextureId>>> = const { RefCell::new(Vec::new()) };
}

fn plain_ball_tex_id(ctx: &egui::Context, cache: &mut BallCache, m: u8) -> egui::TextureId {
    let col = rustudio_core::terrain::material_color(m);
    if let Some(t) = cache.plain.get(&col) {
        return t.id();
    }
    let image = plain_ball_image(col);
    let tex = ctx.load_texture(
        format!("terrain-plain-ball-{}-{}-{}", col[0], col[1], col[2]),
        image,
        egui::TextureOptions::LINEAR,
    );
    let id = tex.id();
    cache.plain.insert(col, tex);
    id
}

/// Resolve all material ball `TextureId`s for a grid under a single mutex lock.
/// Caches `Unavailable` packs (e.g. Water) and plain-color lit spheres so every
/// cell renders as a single textured quad (2 triangles) instead of a 760-tri
/// per-frame procedural mesh.
fn resolve_material_balls(ctx: &egui::Context, items: &[u8], out: &mut Vec<Option<egui::TextureId>>) {
    out.clear();
    out.reserve(items.len());
    let use2022 = rustudio_core::terrain::use2022();
    let cache_lock = BALL_CACHE.get_or_init(Default::default);
    let Ok(mut cache) = cache_lock.lock() else {
        out.resize(items.len(), None);
        return;
    };
    let mut bakes_left = MAX_BAKES_PER_FRAME;
    let mut more_to_bake = false;
    let mut any_pending = false;
    for &m in items {
        let id = match cache.textured.get(&(m, use2022)) {
            Some(CachedBall::Ready(tex)) => tex.id(),
            Some(CachedBall::Unavailable) => plain_ball_tex_id(ctx, &mut cache, m),
            None => {
                let pack = rustudio_core::terrain_mat::material(m, use2022)
                    .and_then(|mat| mat.faces[0].as_ref().map(|t| t.pack))
                    .filter(|p| *p != 0);
                match pack {
                    None => {
                        cache.textured.insert((m, use2022), CachedBall::Unavailable);
                        plain_ball_tex_id(ctx, &mut cache, m)
                    }
                    Some(pack) => {
                        if bakes_left == 0 {
                            more_to_bake = true;
                            plain_ball_tex_id(ctx, &mut cache, m)
                        } else {
                            match rustudio_render::matpack::terrain_pack_preview(pack, 0xff80_8080) {
                                rustudio_render::matpack::Lookup::Ready(maps) => {
                                    bakes_left -= 1;
                                    let image = ball_image(&maps.preview, BALL_PX);
                                    let tex = ctx.load_texture(
                                        format!("terrain-ball-{m}-{use2022}"),
                                        image,
                                        egui::TextureOptions::LINEAR,
                                    );
                                    let id = tex.id();
                                    cache.textured.insert((m, use2022), CachedBall::Ready(tex));
                                    id
                                }
                                rustudio_render::matpack::Lookup::Pending => {
                                    any_pending = true;
                                    plain_ball_tex_id(ctx, &mut cache, m)
                                }
                                rustudio_render::matpack::Lookup::Unavailable(_) => {
                                    cache.textured.insert((m, use2022), CachedBall::Unavailable);
                                    plain_ball_tex_id(ctx, &mut cache, m)
                                }
                            }
                        }
                    }
                }
            }
        };
        out.push(Some(id));
    }
    drop(cache);
    if more_to_bake {
        ctx.request_repaint();
    } else if any_pending {
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }
}

/// The material grid: 48 px cells, six across, each a lit ball in the
/// material's colour; the picked one outlined in the accent blue.
/// Returns the material clicked.
pub fn material_grid(ui: &mut Ui, id: &str, items: &[u8], current: u8) -> Option<u8> {
    let cell = 50.0;
    let cols = (((ui.available_width() - INDENT - 4.0) / cell).floor() as usize).clamp(1, 6);
    let mut out = None;
    let pal = crate::studio_ui::theme::current();
    GRID_TEX_IDS.with(|slot| {
        let mut tex_ids = slot.borrow_mut();
        resolve_material_balls(ui.ctx(), items, &mut tex_ids);
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let radius = cell * 0.42;
        let ball_size = Vec2::splat(radius * 2.0);
        for (ri, row) in items.chunks(cols).enumerate() {
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), cell), Sense::hover());
            for (ci, m) in row.iter().enumerate() {
                let cr = Rect::from_min_size(pos2(r.min.x + INDENT + ci as f32 * cell, r.min.y), Vec2::splat(cell)).shrink(1.0);
                let resp = ui.interact(cr, ui.id().with((id, ri, ci)), Sense::click());
                let p = ui.painter();
                p.rect_filled(cr, 6.0, if resp.hovered() { pal.card_hover } else { pal.card });
                if let Some(tex_id) = tex_ids.get(ri * cols + ci).copied().flatten() {
                    let br = Rect::from_center_size(cr.center(), ball_size);
                    p.image(tex_id, br, uv, Color32::WHITE);
                } else {
                    let col = rustudio_core::terrain::material_color(*m);
                    ball(p, cr.center(), radius, Color32::from_rgb(col[0], col[1], col[2]));
                }
                let stroke = if *m == current { Stroke::new(1.5, pal.accent) } else { Stroke::new(1.0, pal.border) };
                p.rect_stroke(cr, 6.0, stroke, StrokeKind::Inside);
                if resp.on_hover_text(rustudio_core::terrain::material_name(*m)).clicked() {
                    out = Some(*m);
                }
            }
        }
    });
    out
}

/// Pixels a side of a textured material ball (drawn at ~42 px; 2× for HiDPI).
const BALL_PX: usize = 96;
/// 2×2 supersampling at 96×96 px (>4.5× effective SSAA at 42 px display size).
const BALL_SS: usize = 2;

#[derive(Clone, Copy)]
struct BallSample {
    u2: f32,
    v: f32,
    k: f32,
    spec: f32,
}

#[derive(Clone, Copy)]
struct BallPixel {
    start: u32,
    hits: u8,
}

struct BallSampleLut {
    pixels: Vec<BallPixel>,
    samples: Vec<BallSample>,
}

#[inline]
fn pow24(s: f32) -> f32 {
    let s2 = s * s;
    let s4 = s2 * s2;
    let s8 = s4 * s4;
    s8 * s8 * s8
}

fn ball_sample_lut() -> &'static BallSampleLut {
    static LUT: OnceLock<BallSampleLut> = OnceLock::new();
    LUT.get_or_init(|| {
        let light = glam::Vec3::new(-0.45, 0.6, 0.66).normalize();
        let half = (light + glam::Vec3::Z).normalize();
        let mut pixels = Vec::with_capacity(BALL_PX * BALL_PX);
        let mut samples = Vec::with_capacity((BALL_PX * BALL_PX * BALL_SS * BALL_SS * 4) / 5);
        for py in 0..BALL_PX {
            for qx in 0..BALL_PX {
                let start = samples.len() as u32;
                let mut hits = 0u8;
                for sy in 0..BALL_SS {
                    for sx in 0..BALL_SS {
                        let x = ((qx as f32 + (sx as f32 + 0.5) / BALL_SS as f32) / BALL_PX as f32) * 2.0 - 1.0;
                        let y = ((py as f32 + (sy as f32 + 0.5) / BALL_SS as f32) / BALL_PX as f32) * 2.0 - 1.0;
                        let rr = x * x + y * y;
                        if rr > 1.0 {
                            continue;
                        }
                        let n = glam::Vec3::new(x, -y, (1.0 - rr).sqrt());
                        let u = n.x.atan2(n.z) / std::f32::consts::TAU + 0.5;
                        let v = n.y.clamp(-1.0, 1.0).acos() / std::f32::consts::PI;
                        let diff = n.dot(light).max(0.0);
                        let spec = pow24(n.dot(half).max(0.0)) * 0.2;
                        let k = 0.3 + 0.85 * diff;
                        samples.push(BallSample {
                            u2: (u * 2.0).rem_euclid(1.0),
                            v: v.rem_euclid(1.0),
                            k,
                            spec,
                        });
                        hits += 1;
                    }
                }
                pixels.push(BallPixel { start, hits });
            }
        }
        BallSampleLut { pixels, samples }
    })
}

/// A sphere `px` across with the pack's albedo (a mip chain from
/// matpack::mip_chain, LAYER_SIZE first) wrapped round it twice, lit from
/// the upper left; anti-aliased edge.
fn ball_image(albedo: &[u8], px: usize) -> egui::ColorImage {
    debug_assert_eq!(px, BALL_PX);
    // The mip about 2 texels per screen pixel across one wrap.
    let levels = rustudio_render::matpack::preview_levels();
    let want = (px as u32).max(1);
    let (off, size) = levels.iter().copied().find(|(_, s)| *s <= want).unwrap_or(levels[0]);
    let size = size as usize;
    let size_f = size as f32;
    let lut = ball_sample_lut();
    let inv_ss2 = 1.0 / (BALL_SS * BALL_SS) as f32;
    let mut pixels = vec![Color32::TRANSPARENT; px * px];
    for (dst, px_info) in pixels.iter_mut().zip(&lut.pixels) {
        if px_info.hits == 0 {
            continue;
        }
        let mut acc = [0.0f32; 3];
        let start = px_info.start as usize;
        let end = start + px_info.hits as usize;
        for s in &lut.samples[start..end] {
            let x = (s.u2 * size_f) as usize % size;
            let y = (s.v * size_f) as usize % size;
            let i = off + (y * size + x) * 4;
            let c = match albedo.get(i..i + 3) {
                Some(c) => [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0],
                None => [0.5; 3],
            };
            acc[0] += (c[0] * s.k + s.spec).min(1.0);
            acc[1] += (c[1] * s.k + s.spec).min(1.0);
            acc[2] += (c[2] * s.k + s.spec).min(1.0);
        }
        let n = px_info.hits as f32;
        let cov = n * inv_ss2;
        let scale = cov / n * 255.0;
        *dst = Color32::from_rgba_premultiplied(
            (acc[0] * scale).round() as u8,
            (acc[1] * scale).round() as u8,
            (acc[2] * scale).round() as u8,
            (cov * 255.0).round() as u8,
        );
    }
    egui::ColorImage { size: [px, px], pixels, source_size: Vec2::splat(px as f32) }
}

/// Solid-color lit sphere texture (used for packless materials like Water and
/// as a zero-overhead placeholder while texture packs stream in).
fn plain_ball_image(col: [u8; 3]) -> egui::ColorImage {
    let c = [col[0] as f32 / 255.0, col[1] as f32 / 255.0, col[2] as f32 / 255.0];
    let lut = ball_sample_lut();
    let inv_ss2 = 1.0 / (BALL_SS * BALL_SS) as f32;
    let mut pixels = vec![Color32::TRANSPARENT; BALL_PX * BALL_PX];
    for (dst, px_info) in pixels.iter_mut().zip(&lut.pixels) {
        if px_info.hits == 0 {
            continue;
        }
        let mut acc = [0.0f32; 3];
        let start = px_info.start as usize;
        let end = start + px_info.hits as usize;
        for s in &lut.samples[start..end] {
            acc[0] += (c[0] * s.k + s.spec).min(1.0);
            acc[1] += (c[1] * s.k + s.spec).min(1.0);
            acc[2] += (c[2] * s.k + s.spec).min(1.0);
        }
        let n = px_info.hits as f32;
        let cov = n * inv_ss2;
        let scale = cov / n * 255.0;
        *dst = Color32::from_rgba_premultiplied(
            (acc[0] * scale).round() as u8,
            (acc[1] * scale).round() as u8,
            (acc[2] * scale).round() as u8,
            (cov * 255.0).round() as u8,
        );
    }
    egui::ColorImage { size: [BALL_PX, BALL_PX], pixels, source_size: Vec2::splat(BALL_PX as f32) }
}

struct BallMeshTemplate {
    verts: Vec<(Vec2, f32, f32)>,
    indices: Vec<u32>,
}

fn ball_mesh_template() -> &'static BallMeshTemplate {
    static TEMPLATE: OnceLock<BallMeshTemplate> = OnceLock::new();
    TEMPLATE.get_or_init(|| {
        let light = glam::Vec3::new(-0.45, 0.6, 0.66).normalize();
        let half = (light + glam::Vec3::Z).normalize();
        let shade = |x: f32, y: f32| -> (f32, f32) {
            let z = (1.0 - x * x - y * y).max(0.0).sqrt();
            let n = glam::Vec3::new(x, -y, z);
            let diff = n.dot(light).max(0.0);
            let spec = pow24(n.dot(half).max(0.0)) * 0.35;
            let k = 0.18 + 0.95 * diff;
            (k, spec)
        };
        let rings = 10u32;
        let segs = 40u32;
        let mut verts = Vec::with_capacity(1 + (rings * segs) as usize);
        let (k0, s0) = shade(0.0, 0.0);
        verts.push((Vec2::ZERO, k0, s0));
        for i in 1..=rings {
            let rr = i as f32 / rings as f32;
            for j in 0..segs {
                let a = j as f32 / segs as f32 * std::f32::consts::TAU;
                let (x, y) = (rr * a.cos(), rr * a.sin());
                let (k, spec) = shade(x * 0.999, y * 0.999);
                verts.push((vec2(x, y), k, spec));
            }
        }
        let idx = |ring: u32, j: u32| -> u32 { if ring == 0 { 0 } else { 1 + (ring - 1) * segs + j % segs } };
        let mut indices = Vec::with_capacity((segs * 3 + (rings - 1) * segs * 6) as usize);
        for j in 0..segs {
            indices.extend_from_slice(&[0, idx(1, j), idx(1, j + 1)]);
        }
        for ring in 1..rings {
            for j in 0..segs {
                let (a, b, c2, d) = (idx(ring, j), idx(ring, j + 1), idx(ring + 1, j), idx(ring + 1, j + 1));
                indices.extend_from_slice(&[a, c2, d, a, d, b]);
            }
        }
        BallMeshTemplate { verts, indices }
    })
}

/// A material ball: a sphere lit from the upper left (Lambert + a soft
/// specular spot), shaded per vertex on a fan of rings.
pub fn ball(p: &egui::Painter, c: Pos2, r: f32, base: Color32) {
    let tpl = ball_mesh_template();
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(tpl.verts.len());
    let br = base.r() as f32 / 255.0;
    let bg = base.g() as f32 / 255.0;
    let bb = base.b() as f32 / 255.0;
    for &(off, k, spec) in &tpl.verts {
        let col = Color32::from_rgb(
            ((br * k + spec).min(1.0) * 255.0) as u8,
            ((bg * k + spec).min(1.0) * 255.0) as u8,
            ((bb * k + spec).min(1.0) * 255.0) as u8,
        );
        mesh.colored_vertex(c + off * r, col);
    }
    mesh.indices.extend_from_slice(&tpl.indices);
    p.add(egui::Shape::mesh(mesh));
}

#[cfg(test)]
mod seg_tests {
    use super::*;

    /// Two bars in one panel: clicking a segment of the second changes only
    /// the second (they used to share ids, so every bar took the click).
    #[test]
    fn segmented_bars_take_their_own_clicks() {
        let ctx = egui::Context::default();
        let (mut a, mut b) = (0u8, 0u8);
        let opts = [(0u8, Seg::Text("Off")), (1, Seg::Text("Auto")), (2, Seg::Text("Manual"))];
        let mut second = Rect::NOTHING;
        let mut frame = |events: Vec<egui::Event>, a: &mut u8, b: &mut u8, second: &mut Rect| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                segmented(ui, a, &opts);
                let top = ui.cursor().min.y;
                segmented(ui, b, &opts);
                *second = Rect::from_min_max(pos2(ui.min_rect().min.x, top), pos2(ui.min_rect().max.x, top + ROW_H));
            });
            // No renderer here: the font atlas upload is dropped on purpose.
            out.textures_delta.clear();
        };
        frame(vec![], &mut a, &mut b, &mut second);
        let w = second.width() / 3.0;
        let at = pos2(second.min.x + w * 1.5, second.center().y);
        let press = |down: bool| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: down,
            modifiers: Default::default(),
        };
        frame(vec![egui::Event::PointerMoved(at), press(true)], &mut a, &mut b, &mut second);
        frame(vec![press(false)], &mut a, &mut b, &mut second);
        frame(vec![], &mut a, &mut b, &mut second);
        assert_eq!((a, b), (0, 1), "only the clicked bar changes");
    }
}
