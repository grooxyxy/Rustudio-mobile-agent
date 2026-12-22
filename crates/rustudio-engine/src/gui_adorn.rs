use egui::{Pos2, Shape, Stroke};
use glam::{Mat3, Vec3};

use super::*;
use rustudio_core::math::Xform;
use rustudio_render::scene::{enum_u32, vec3_of, xform_of};

const HANDLE_R: f32 = 0.55;
const ADORN_NEAR_W: f32 = 0.05;

pub(super) fn is_adornment(class: &str) -> bool {
    doc::is_a(class, "HandleAdornment")
        || doc::is_a(class, "HandlesBase")
        || matches!(
            class,
            "SelectionBox"
                | "SelectionSphere"
                | "SelectionPartLasso"
                | "SelectionPointLasso"
                | "SurfaceSelection"
                | "FloorWire"
        )
}

fn adorn_rgb(d: &Document, a: Ref, key_c3: &str, key_bc: &str, default: [f32; 3]) -> [f32; 3] {
    match d.prop(a, key_c3) {
        Some(Variant::Color3(c)) => [c.r, c.g, c.b],
        Some(Variant::Color3uint8(c)) => [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0],
        _ => match d.prop(a, key_bc) {
            Some(Variant::BrickColor(b)) => {
                let u = b.to_color3uint8();
                [u.r as f32 / 255.0, u.g as f32 / 255.0, u.b as f32 / 255.0]
            }
            _ => default,
        },
    }
}

fn humanoid_origin(d: &Document, a: Ref) -> Option<Vec3> {
    let hum = match d.prop(a, "Humanoid") {
        Some(Variant::Ref(r)) if d.exists(r) => r,
        _ => return None,
    };
    let model = d.dom.get_by_ref(hum)?.parent();
    if model.is_none() || !d.exists(model) {
        return None;
    }
    let part = d
        .find_named(model, "Torso")
        .or_else(|| d.find_named(model, "UpperTorso"))
        .or_else(|| d.find_named(model, "HumanoidRootPart"))?;
    xform_of(d, part).map(|x| x.pos)
}

fn draw_shaded_sphere(painter: &egui::Painter, center: Pos2, px: f32, rgb: [f32; 3], alpha: f32) {
    if px < 1.0 {
        return;
    }
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    let dark = Color32::from_rgba_unmultiplied(
        (rgb[0] * 0.55 * 255.0).clamp(0.0, 255.0) as u8,
        (rgb[1] * 0.55 * 255.0).clamp(0.0, 255.0) as u8,
        (rgb[2] * 0.55 * 255.0).clamp(0.0, 255.0) as u8,
        a,
    );
    let mid = Color32::from_rgba_unmultiplied(
        (rgb[0] * 255.0).clamp(0.0, 255.0) as u8,
        (rgb[1] * 255.0).clamp(0.0, 255.0) as u8,
        (rgb[2] * 255.0).clamp(0.0, 255.0) as u8,
        a,
    );
    let hi = Color32::from_rgba_unmultiplied(
        ((rgb[0] * 0.55 + 0.45) * 255.0).clamp(0.0, 255.0) as u8,
        ((rgb[1] * 0.55 + 0.45) * 255.0).clamp(0.0, 255.0) as u8,
        ((rgb[2] * 0.55 + 0.45) * 255.0).clamp(0.0, 255.0) as u8,
        ((alpha * 0.85).clamp(0.0, 1.0) * 255.0).round() as u8,
    );
    let spec = Color32::from_rgba_unmultiplied(255, 255, 255, ((alpha * 0.55).clamp(0.0, 1.0) * 255.0).round() as u8);
    painter.circle_filled(center, px, dark);
    painter.circle_filled(center - egui::vec2(px * 0.08, px * 0.08), px * 0.88, mid);
    if px >= 4.0 {
        painter.circle_filled(center - egui::vec2(px * 0.22, px * 0.22), px * 0.52, hi);
        painter.circle_filled(center - egui::vec2(px * 0.30, px * 0.32), px * 0.22, spec);
    }
}

fn draw_lasso_beam(
    vp: glam::Mat4,
    cam: &Camera,
    rect: Rect,
    from: Vec3,
    to: Vec3,
    world_radius: f32,
    rgb: [f32; 3],
    alpha: f32,
    painter: &egui::Painter,
) {
    let Some(seg) = clip_project_segment(vp, rect, from, to) else {
        return;
    };
    let mid = (from + to) * 0.5;
    let wpp = cam.world_per_px(rect, mid).max(1e-4);
    let px = (world_radius * 2.0 / wpp).clamp(2.5, 10.0);
    let outer = Color32::from_rgba_unmultiplied(
        (rgb[0] * 0.65 * 255.0).clamp(0.0, 255.0) as u8,
        (rgb[1] * 0.65 * 255.0).clamp(0.0, 255.0) as u8,
        (rgb[2] * 0.65 * 255.0).clamp(0.0, 255.0) as u8,
        (alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
    );
    let core = Color32::from_rgba_unmultiplied(
        ((rgb[0] * 0.8 + 0.2) * 255.0).clamp(0.0, 255.0) as u8,
        ((rgb[1] * 0.8 + 0.2) * 255.0).clamp(0.0, 255.0) as u8,
        ((rgb[2] * 0.8 + 0.2) * 255.0).clamp(0.0, 255.0) as u8,
        (alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
    );
    painter.line_segment(seg, Stroke::new(px, outer));
    painter.line_segment(seg, Stroke::new((px * 0.5).max(1.5), core));
}

fn adornee(d: &Document, a: Ref) -> Option<(Xform, Vec3)> {
    let ad = match d.prop(a, "Adornee") {
        Some(Variant::Ref(r)) if r.is_some() && d.exists(r) => r,
        _ => {
            let p = d.dom.get_by_ref(a)?.parent();
            if p.is_some() && d.exists(p) { p } else { return None }
        }
    };
    let class = d.class_of(ad)?;
    if class == "Terrain" {
        return Some((
            Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
            vec3_of(d.prop(ad, "Size")).unwrap_or(Vec3::ZERO),
        ));
    }
    if class == "Bone" {
        return Some((rustudio_core::attachment::world(d, ad, true)?, Vec3::ZERO));
    }
    if doc::is_a(&class, "Attachment") {
        return Some((rustudio_core::attachment::world(d, ad, false)?, Vec3::ZERO));
    }
    if doc::is_a(&class, "BasePart") {
        return Some((xform_of(d, ad)?, vec3_of(d.prop(ad, "Size")).unwrap_or(Vec3::ONE)));
    }
    if class == "Model" {
        let rot = match d.prop(ad, "PrimaryPart") {
            Some(Variant::Ref(pp)) if pp.is_some() && d.exists(pp) => {
                xform_of(d, pp).map(|x| x.rot).unwrap_or(Mat3::IDENTITY)
            }
            _ => Mat3::IDENTITY,
        };
        let inv_rot = rot.transpose();
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for r in d.subtree(ad) {
            if d.class_of(r).is_some_and(|c| doc::is_a(&c, "BasePart")) {
                if let (Some(x), Some(s)) = (xform_of(d, r), vec3_of(d.prop(r, "Size"))) {
                    let p = inv_rot * x.pos;
                    let rel = inv_rot * x.rot;
                    let e = rel.x_axis.abs() * (s.x * 0.5)
                        + rel.y_axis.abs() * (s.y * 0.5)
                        + rel.z_axis.abs() * (s.z * 0.5);
                    lo = lo.min(p - e);
                    hi = hi.max(p + e);
                }
            }
        }
        if lo.x <= hi.x {
            return Some((Xform { pos: rot * ((lo + hi) * 0.5), rot }, hi - lo));
        }
    }
    None
}

fn is_always_on_top(d: &Document, a: Ref) -> bool {
    if boolp(d, a, "AlwaysOnTop", false) {
        return true;
    }
    static ALWAYS_VAL: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let always_val = *ALWAYS_VAL.get_or_init(|| {
        doc::enum_item_by_name("AdornShading", "AlwaysOnTop")
            .map(|(_, v)| v)
            .unwrap_or(4)
    });
    enum_u32(d.prop(a, "Shading")) == Some(always_val)
}

fn then(a: &Xform, b: &Xform) -> Xform {
    Xform { pos: a.apply(b.pos), rot: a.rot * b.rot }
}

#[inline]
fn clip_to_screen(c: glam::Vec4, rect: Rect) -> Pos2 {
    let ndc = c.truncate() / c.w;
    Pos2::new(
        rect.min.x + (ndc.x + 1.0) * 0.5 * rect.width(),
        rect.min.y + (1.0 - ndc.y) * 0.5 * rect.height(),
    )
}

fn clip_project_segment(vp: glam::Mat4, rect: Rect, a: Vec3, b: Vec3) -> Option<[Pos2; 2]> {
    let mut ca = vp * a.extend(1.0);
    let mut cb = vp * b.extend(1.0);
    if ca.w < ADORN_NEAR_W && cb.w < ADORN_NEAR_W {
        return None;
    }
    if ca.w < ADORN_NEAR_W {
        let t = (ADORN_NEAR_W - ca.w) / (cb.w - ca.w);
        ca = ca + (cb - ca) * t;
    } else if cb.w < ADORN_NEAR_W {
        let t = (ADORN_NEAR_W - cb.w) / (ca.w - cb.w);
        cb = cb + (ca - cb) * t;
    }
    Some([clip_to_screen(ca, rect), clip_to_screen(cb, rect)])
}

fn clip_project_poly(vp: glam::Mat4, rect: Rect, pts: &[Vec3]) -> Option<Vec<Pos2>> {
    if pts.len() < 3 {
        return None;
    }
    let clip: Vec<glam::Vec4> = pts.iter().map(|p| vp * p.extend(1.0)).collect();
    let mut out: Vec<glam::Vec4> = Vec::with_capacity(clip.len() + 2);
    let n = clip.len();
    for i in 0..n {
        let a = clip[i];
        let b = clip[(i + 1) % n];
        let a_in = a.w >= ADORN_NEAR_W;
        let b_in = b.w >= ADORN_NEAR_W;
        if a_in {
            out.push(a);
            if !b_in {
                let t = (ADORN_NEAR_W - a.w) / (b.w - a.w);
                out.push(a + (b - a) * t);
            }
        } else if b_in {
            let t = (ADORN_NEAR_W - a.w) / (b.w - a.w);
            out.push(a + (b - a) * t);
        }
    }
    if out.len() < 3 {
        return None;
    }
    let mut screen: Vec<Pos2> = out.into_iter().map(|c| clip_to_screen(c, rect)).collect();
    let area: f32 = (0..screen.len())
        .map(|i| {
            let (a, b) = (screen[i], screen[(i + 1) % screen.len()]);
            a.x * b.y - b.x * a.y
        })
        .sum();
    if area < 0.0 {
        screen.reverse();
    }
    Some(screen)
}

fn draw_clipped_polyline(
    vp: glam::Mat4,
    rect: Rect,
    pts: &[Vec3],
    closed: bool,
    stroke: Stroke,
    painter: &egui::Painter,
) {
    if pts.len() < 2 {
        return;
    }
    let clip: Vec<glam::Vec4> = pts.iter().map(|p| vp * p.extend(1.0)).collect();
    if closed && clip.iter().all(|c| c.w >= ADORN_NEAR_W) {
        let screen: Vec<Pos2> = clip.into_iter().map(|c| clip_to_screen(c, rect)).collect();
        painter.add(Shape::closed_line(screen, stroke));
        return;
    }
    let seg_count = if closed { pts.len() } else { pts.len() - 1 };
    let mut run: Vec<Pos2> = Vec::new();
    for i in 0..seg_count {
        let a = clip[i];
        let b = clip[(i + 1) % pts.len()];
        let a_in = a.w >= ADORN_NEAR_W;
        let b_in = b.w >= ADORN_NEAR_W;
        match (a_in, b_in) {
            (true, true) => {
                if run.is_empty() {
                    run.push(clip_to_screen(a, rect));
                }
                run.push(clip_to_screen(b, rect));
            }
            (true, false) => {
                if run.is_empty() {
                    run.push(clip_to_screen(a, rect));
                }
                let t = (ADORN_NEAR_W - a.w) / (b.w - a.w);
                run.push(clip_to_screen(a + (b - a) * t, rect));
                if run.len() >= 2 {
                    painter.add(Shape::line(std::mem::take(&mut run), stroke));
                } else {
                    run.clear();
                }
            }
            (false, true) => {
                let t = (ADORN_NEAR_W - a.w) / (b.w - a.w);
                run.push(clip_to_screen(a + (b - a) * t, rect));
                run.push(clip_to_screen(b, rect));
            }
            (false, false) => {
                if run.len() >= 2 {
                    painter.add(Shape::line(std::mem::take(&mut run), stroke));
                } else {
                    run.clear();
                }
            }
        }
    }
    if run.len() >= 2 {
        painter.add(Shape::line(run, stroke));
    }
}

fn draw_culled_faces(
    vp: glam::Mat4,
    cam_pos: Vec3,
    rect: Rect,
    faces: Vec<Vec<Vec3>>,
    col: Color32,
    painter: &egui::Painter,
    bounds: &mut Option<Rect>,
) {
    let mut visible: Vec<(f32, Vec<Vec3>)> = faces
        .into_iter()
        .filter_map(|poly| {
            if poly.len() < 3 {
                return None;
            }
            let n = (poly[1] - poly[0]).cross(poly[2] - poly[0]);
            if n.dot(cam_pos - poly[0]) <= 0.0 {
                return None;
            }
            let center: Vec3 = poly.iter().copied().sum::<Vec3>() / poly.len() as f32;
            Some(((center - cam_pos).length_squared(), poly))
        })
        .collect();
    visible.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut mesh = egui::Mesh::default();
    for (_, poly) in visible {
        if let Some(screen) = clip_project_poly(vp, rect, &poly) {
            if screen.len() < 3 {
                continue;
            }
            let base = mesh.vertices.len() as u32;
            for p in &screen {
                extend_rect(bounds, *p);
                mesh.vertices.push(egui::epaint::Vertex {
                    pos: *p,
                    uv: egui::epaint::WHITE_UV,
                    color: col,
                });
            }
            for i in 1..(screen.len() as u32 - 1) {
                mesh.indices.push(base);
                mesh.indices.push(base + i);
                mesh.indices.push(base + i + 1);
            }
        }
    }
    if !mesh.is_empty() {
        painter.add(Shape::mesh(mesh));
    }
}

fn draw_textured_quad(
    vp: glam::Mat4,
    rect: Rect,
    quad: &[(Vec3, Pos2); 4],
    tex_id: egui::TextureId,
    tint: Color32,
    painter: &egui::Painter,
    bounds: &mut Option<Rect>,
) {
    let clip: Vec<(glam::Vec4, Pos2)> = quad.iter().map(|(p, uv)| (vp * p.extend(1.0), *uv)).collect();
    let mut out: Vec<(glam::Vec4, Pos2)> = Vec::with_capacity(6);
    let n = clip.len();
    for i in 0..n {
        let (a, uva) = clip[i];
        let (b, uvb) = clip[(i + 1) % n];
        let a_in = a.w >= ADORN_NEAR_W;
        let b_in = b.w >= ADORN_NEAR_W;
        if a_in {
            out.push((a, uva));
            if !b_in {
                let t = (ADORN_NEAR_W - a.w) / (b.w - a.w);
                out.push((
                    a + (b - a) * t,
                    Pos2::new(uva.x + (uvb.x - uva.x) * t, uva.y + (uvb.y - uva.y) * t),
                ));
            }
        } else if b_in {
            let t = (ADORN_NEAR_W - a.w) / (b.w - a.w);
            out.push((
                a + (b - a) * t,
                Pos2::new(uva.x + (uvb.x - uva.x) * t, uva.y + (uvb.y - uva.y) * t),
            ));
        }
    }
    if out.len() < 3 {
        return;
    }
    let mut mesh = egui::Mesh::with_texture(tex_id);
    for (c, uv) in &out {
        let p = clip_to_screen(*c, rect);
        extend_rect(bounds, p);
        mesh.vertices.push(egui::epaint::Vertex {
            pos: p,
            uv: *uv,
            color: tint,
        });
    }
    for i in 1..(out.len() as u32 - 1) {
        mesh.indices.push(0);
        mesh.indices.push(i);
        mesh.indices.push(i + 1);
    }
    painter.add(Shape::mesh(mesh));
}

#[inline]
fn extend_rect(bounds: &mut Option<Rect>, p: Pos2) {
    match bounds {
        Some(r) => r.extend_with(p),
        None => *bounds = Some(Rect::from_min_max(p, p)),
    }
}

#[inline]
fn extend_rect_with(bounds: &mut Option<Rect>, add: Rect) {
    match bounds {
        Some(r) => *r = r.union(add),
        None => *bounds = Some(add),
    }
}

impl Gui {
    pub fn adorn_refs(&self) -> &std::collections::HashSet<Ref> {
        &self.adorn_roots
    }

    pub(super) fn draw_adornments(
        &mut self,
        ctx: &egui::Context,
        d: &Document,
        cam: &Camera,
        rect: Rect,
        store: &mut AssetStore,
        doc_dir: Option<&std::path::Path>,
        painter: &egui::Painter,
    ) {
        self.cache_with.adorn_screen_rects.clear();
        let mut list: Vec<Ref> = self.adorn_roots.iter().copied().filter(|r| d.exists(*r)).collect();
        if !self.adorn_pg.is_empty() {
            if self.adorn_pg_order.is_none() {
                self.adorn_pg_order = Some(match self.adorn_pg_of {
                    Some(pg) => d.subtree(pg).into_iter().filter(|r| self.adorn_pg.contains(r)).collect(),
                    None => Vec::new(),
                });
            }
            list.extend(self.adorn_pg_order.iter().flatten().copied().filter(|r| d.exists(*r)));
        }
        list.sort_by_key(|&a| (is_always_on_top(d, a), num(d, a, "ZIndex", 0.0) as i32));
        let vp = cam.view_proj(rect);
        let proj = |p: Vec3| cam.project(rect, p);
        for a in list {
            let Some(class) = d.class_of(a) else { continue };
            if !boolp(d, a, "Visible", true) {
                continue;
            }
            let alpha = (1.0 - num(d, a, "Transparency", 0.0)).clamp(0.0, 1.0);
            if alpha <= 0.001 && !matches!(class.as_str(), "SelectionBox" | "SelectionSphere") {
                continue;
            }
            let default_rgb = [13.0 / 255.0, 105.0 / 255.0, 172.0 / 255.0];
            let rgb = adorn_rgb(d, a, "Color3", "Color", default_rgb);
            let col = rgba(rgb, alpha);

            match class.as_str() {
                "SelectionPartLasso" => {
                    if let (Some(from), Some(Variant::Ref(part))) = (humanoid_origin(d, a), d.prop(a, "Part")) {
                        if d.exists(part) {
                            if let Some(xf) = xform_of(d, part) {
                                draw_lasso_beam(vp, cam, rect, from, xf.pos, 0.14, rgb, alpha, painter);
                            }
                        }
                    }
                    continue;
                }
                "SelectionPointLasso" => {
                    if let (Some(from), Some(to)) = (humanoid_origin(d, a), vec3_of(d.prop(a, "Point"))) {
                        draw_lasso_beam(vp, cam, rect, from, to, 0.14, rgb, alpha, painter);
                    }
                    continue;
                }
                "FloorWire" => {
                    let end = |k: &str| match d.prop(a, k) {
                        Some(Variant::Ref(r)) if d.exists(r) => xform_of(d, r).map(|x| x.pos),
                        _ => None,
                    };
                    if let (Some(from), Some(to)) = (end("From"), end("To")) {
                        let wr = num(d, a, "WireRadius", 0.0625).max(0.03);
                        draw_lasso_beam(vp, cam, rect, from, to, wr, rgb, alpha, painter);
                    }
                    continue;
                }
                _ => {}
            }

            let Some((cf, size)) = adornee(d, a) else { continue };
            let mut hit_bounds: Option<Rect> = None;
            let sphere = |c: Vec3, r: f32, colour: Color32, hit: &mut Option<Rect>| {
                if let Some(p) = proj(c) {
                    let px = r / cam.world_per_px(rect, c).max(1e-4);
                    painter.circle_filled(p, px, colour);
                    extend_rect_with(hit, Rect::from_center_size(p, egui::Vec2::splat((px * 2.0).max(4.0))));
                }
            };

            match class.as_str() {
                "SelectionBox" => {
                    let h = size * 0.5 + Vec3::splat(0.02);
                    let pt = |x: f32, y: f32, z: f32| cf.apply(Vec3::new(x * h.x, y * h.y, z * h.z));
                    let surf_t = num(d, a, "SurfaceTransparency", 1.0).clamp(0.0, 1.0);
                    if surf_t < 0.999 {
                        let srgb = adorn_rgb(d, a, "SurfaceColor3", "SurfaceColor", rgb);
                        let scol = rgba(srgb, 1.0 - surf_t);
                        let faces = vec![
                            vec![pt(1., -1., -1.), pt(1., 1., -1.), pt(1., 1., 1.), pt(1., -1., 1.)],
                            vec![pt(-1., -1., -1.), pt(-1., -1., 1.), pt(-1., 1., 1.), pt(-1., 1., -1.)],
                            vec![pt(-1., 1., -1.), pt(-1., 1., 1.), pt(1., 1., 1.), pt(1., 1., -1.)],
                            vec![pt(-1., -1., -1.), pt(1., -1., -1.), pt(1., -1., 1.), pt(-1., -1., 1.)],
                            vec![pt(-1., -1., 1.), pt(1., -1., 1.), pt(1., 1., 1.), pt(-1., 1., 1.)],
                            vec![pt(-1., -1., -1.), pt(-1., 1., -1.), pt(1., 1., -1.), pt(1., -1., -1.)],
                        ];
                        draw_culled_faces(vp, cam.pos, rect, faces, scol, painter, &mut None);
                    }
                    let lt = num(d, a, "LineThickness", 0.15).max(0.0);
                    if alpha > 0.001 && lt > 0.0 {
                        let wpp = cam.world_per_px(rect, cf.pos).max(1e-4);
                        let stroke = Stroke::new((lt / wpp).clamp(1.75, 8.0), col);
                        let corners = [
                            pt(-1., -1., -1.), pt(1., -1., -1.), pt(1., 1., -1.), pt(-1., 1., -1.),
                            pt(-1., -1., 1.), pt(1., -1., 1.), pt(1., 1., 1.), pt(-1., 1., 1.),
                        ];
                        const EDGES: [(usize, usize); 12] = [
                            (0, 1), (1, 2), (2, 3), (3, 0),
                            (4, 5), (5, 6), (6, 7), (7, 4),
                            (0, 4), (1, 5), (2, 6), (3, 7),
                        ];
                        for (i, j) in EDGES {
                            if let Some(seg) = clip_project_segment(vp, rect, corners[i], corners[j]) {
                                painter.line_segment(seg, stroke);
                            }
                        }
                    }
                }
                "SelectionSphere" => {
                    let rad = (size * 0.5).length().max(0.5);
                    let surf_t = num(d, a, "SurfaceTransparency", 1.0).clamp(0.0, 1.0);
                    if surf_t < 0.999 {
                        if let Some(p) = proj(cf.pos) {
                            let px = rad / cam.world_per_px(rect, cf.pos).max(1e-4);
                            let srgb = adorn_rgb(d, a, "SurfaceColor3", "SurfaceColor", rgb);
                            painter.circle_filled(p, px, rgba(srgb, 1.0 - surf_t));
                        }
                    }
                    if alpha > 0.001 {
                        let stroke = Stroke::new(2.0, col);
                        for (u, v) in [(Vec3::X, Vec3::Y), (Vec3::X, Vec3::Z), (Vec3::Y, Vec3::Z)] {
                            let pts: Vec<Vec3> = (0..48)
                                .map(|i| {
                                    let t = i as f32 / 48.0 * std::f32::consts::TAU;
                                    cf.apply((u * t.cos() + v * t.sin()) * rad)
                                })
                                .collect();
                            draw_clipped_polyline(vp, rect, &pts, true, stroke, painter);
                        }
                    }
                }
                "SurfaceSelection" => {
                    let face = enum_u32(d.prop(a, "TargetSurface")).unwrap_or(0);
                    let h = size * 0.5 + Vec3::splat(0.02);
                    let pt = |x: f32, y: f32, z: f32| cf.apply(Vec3::new(x * h.x, y * h.y, z * h.z));
                    let quad = match face {
                        0 => vec![pt(1., -1., -1.), pt(1., 1., -1.), pt(1., 1., 1.), pt(1., -1., 1.)],
                        1 => vec![pt(-1., 1., -1.), pt(-1., 1., 1.), pt(1., 1., 1.), pt(1., 1., -1.)],
                        2 => vec![pt(-1., -1., 1.), pt(1., -1., 1.), pt(1., 1., 1.), pt(-1., 1., 1.)],
                        3 => vec![pt(-1., -1., -1.), pt(-1., -1., 1.), pt(-1., 1., 1.), pt(-1., 1., -1.)],
                        4 => vec![pt(-1., -1., -1.), pt(1., -1., -1.), pt(1., -1., 1.), pt(-1., -1., 1.)],
                        _ => vec![pt(-1., -1., -1.), pt(-1., 1., -1.), pt(1., 1., -1.), pt(1., -1., -1.)],
                    };
                    if let Some(screen) = clip_project_poly(vp, rect, &quad) {
                        painter.add(Shape::convex_polygon(screen, rgba(rgb, alpha * 0.25), Stroke::NONE));
                    }
                    draw_clipped_polyline(vp, rect, &quad, true, Stroke::new(2.5, col), painter);
                }
                "Handles" => {
                    let faces = match d.prop(a, "Faces") {
                        Some(Variant::Faces(f)) => f,
                        _ => rbx_dom_weak::types::Faces::all(),
                    };
                    let style = enum_u32(d.prop(a, "Style")).unwrap_or(0);
                    use rbx_dom_weak::types::Faces as F;
                    let mut items: Vec<(f32, Vec3, Vec3, Vec3)> = Vec::with_capacity(6);
                    for (flag, n) in [
                        (F::RIGHT, Vec3::X),
                        (F::LEFT, -Vec3::X),
                        (F::TOP, Vec3::Y),
                        (F::BOTTOM, -Vec3::Y),
                        (F::BACK, Vec3::Z),
                        (F::FRONT, -Vec3::Z),
                    ] {
                        if faces.contains(flag) {
                            let half = (n * size).abs().max_element() * 0.5;
                            let world_base = cf.apply(n * half);
                            let world_pos = cf.apply(n * (half + 2.0));
                            let world_dir = (cf.rot * n).normalize_or_zero();
                            items.push(((world_pos - cam.pos).length_squared(), world_base, world_pos, world_dir));
                        }
                    }
                    items.sort_by(|a, b| b.0.total_cmp(&a.0));
                    for (_, world_base, world_pos, world_dir) in items {
                        if style == 1 {
                            let tip = world_pos + world_dir * 0.85;
                            let base_cone = world_pos - world_dir * 0.35;
                            if let Some(seg) = clip_project_segment(vp, rect, world_base, base_cone) {
                                let wpp = cam.world_per_px(rect, world_pos).max(1e-4);
                                painter.line_segment(seg, Stroke::new((0.18 / wpp).clamp(2.0, 6.0), col));
                            }
                            let up = if world_dir.y.abs() < 0.7 { Vec3::Y } else { Vec3::X };
                            let u = world_dir.cross(up).normalize_or_zero();
                            let v = world_dir.cross(u).normalize_or_zero();
                            let segs = 12usize;
                            let cr = 0.45;
                            let mut cfaces = Vec::with_capacity(segs + 1);
                            let mut cap = Vec::with_capacity(segs);
                            for i in 0..segs {
                                let t0 = i as f32 / segs as f32 * std::f32::consts::TAU;
                                let t1 = ((i + 1) % segs) as f32 / segs as f32 * std::f32::consts::TAU;
                                let p0 = base_cone + (u * t0.cos() + v * t0.sin()) * cr;
                                let p1 = base_cone + (u * t1.cos() + v * t1.sin()) * cr;
                                cfaces.push(vec![p0, p1, tip]);
                                cap.push(p0);
                            }
                            cap.reverse();
                            cfaces.push(cap);
                            draw_culled_faces(vp, cam.pos, rect, cfaces, col, painter, &mut hit_bounds);
                        } else if let Some(p) = proj(world_pos) {
                            let px = HANDLE_R / cam.world_per_px(rect, world_pos).max(1e-4);
                            draw_shaded_sphere(painter, p, px, rgb, alpha);
                            extend_rect_with(&mut hit_bounds, Rect::from_center_size(p, egui::Vec2::splat((px * 2.0).max(4.0))));
                        }
                    }
                }
                "ArcHandles" => {
                    let radius = (size * 0.5).length() + 2.0;
                    let axes = match d.prop(a, "Axes") {
                        Some(Variant::Axes(x)) => x,
                        _ => rbx_dom_weak::types::Axes::all(),
                    };
                    use rbx_dom_weak::types::Axes as A;
                    for (flag, u, v, arc_rgb) in [
                        (A::X, Vec3::Y, Vec3::Z, [220.0 / 255.0, 30.0 / 255.0, 30.0 / 255.0]),
                        (A::Y, Vec3::X, Vec3::Z, [40.0 / 255.0, 200.0 / 255.0, 40.0 / 255.0]),
                        (A::Z, Vec3::X, Vec3::Y, [40.0 / 255.0, 40.0 / 255.0, 230.0 / 255.0]),
                    ] {
                        if !axes.contains(flag) {
                            continue;
                        }
                        let c = rgba(arc_rgb, alpha);
                        let pts: Vec<Vec3> = (0..64)
                            .map(|i| {
                                let t = i as f32 / 64.0 * std::f32::consts::TAU;
                                cf.apply((u * t.cos() + v * t.sin()) * radius)
                            })
                            .collect();
                        draw_clipped_polyline(vp, rect, &pts, true, Stroke::new(1.75, c), painter);
                        for pt in &pts {
                            if let Some(sp) = proj(*pt) {
                                extend_rect(&mut hit_bounds, sp);
                            }
                        }
                        let spot = if flag == A::X { Vec3::Z } else if flag == A::Y { Vec3::X } else { Vec3::Y };
                        for sign in [1.0_f32, -1.0] {
                            let wp = cf.apply(spot * (radius * sign));
                            if let Some(p) = proj(wp) {
                                let px = HANDLE_R / cam.world_per_px(rect, wp).max(1e-4);
                                draw_shaded_sphere(painter, p, px, arc_rgb, alpha);
                                extend_rect_with(&mut hit_bounds, Rect::from_center_size(p, egui::Vec2::splat((px * 2.0).max(4.0))));
                            }
                        }
                    }
                }
                _ => {
                    let local = match d.prop(a, "CFrame") {
                        Some(Variant::CFrame(c)) => Xform::from_cframe(&c),
                        _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
                    };
                    let rel = vec3_of(d.prop(a, "SizeRelativeOffset")).unwrap_or(Vec3::ZERO);
                    let base = then(&Xform { pos: cf.apply(size * rel * 0.5), rot: cf.rot }, &local);
                    let boxed = |s: Vec3, off: Vec3, hit: &mut Option<Rect>| {
                        let h = s * 0.5;
                        let c = |x: f32, y: f32, z: f32| base.apply(off + Vec3::new(x * h.x, y * h.y, z * h.z));
                        let faces = vec![
                            vec![c(1., -1., -1.), c(1., 1., -1.), c(1., 1., 1.), c(1., -1., 1.)],
                            vec![c(-1., -1., -1.), c(-1., -1., 1.), c(-1., 1., 1.), c(-1., 1., -1.)],
                            vec![c(-1., 1., -1.), c(-1., 1., 1.), c(1., 1., 1.), c(1., 1., -1.)],
                            vec![c(-1., -1., -1.), c(1., -1., -1.), c(1., -1., 1.), c(-1., -1., 1.)],
                            vec![c(-1., -1., 1.), c(1., -1., 1.), c(1., 1., 1.), c(-1., 1., 1.)],
                            vec![c(-1., -1., -1.), c(-1., 1., -1.), c(1., 1., -1.), c(1., -1., -1.)],
                        ];
                        draw_culled_faces(vp, cam.pos, rect, faces, col, painter, hit);
                    };
                    match class.as_str() {
                        "SphereHandleAdornment" => sphere(base.pos, num(d, a, "Radius", 1.0), col, &mut hit_bounds),
                        "BoxHandleAdornment" => boxed(vec3_of(d.prop(a, "Size")).unwrap_or(Vec3::ONE), Vec3::ZERO, &mut hit_bounds),
                        "ImageHandleAdornment" => {
                            let s2 = match d.prop(a, "Size") {
                                Some(Variant::Vector2(v)) => egui::vec2(v.x, v.y),
                                _ => egui::vec2(1.0, 1.0),
                            };
                            let img_id = {
                                let primary = text_prop(d, a, "Image");
                                if primary.is_empty() {
                                    text_prop(d, a, "ImageContent")
                                } else {
                                    primary
                                }
                            };
                            if !img_id.is_empty() {
                                if let Some((tex_id, _)) = self.texture(ctx, store, doc_dir, &img_id) {
                                    let hx = s2.x * 0.5;
                                    let hy = s2.y * 0.5;
                                    let quad = [
                                        (base.apply(Vec3::new(-hx, hy, 0.0)), Pos2::new(0.0, 0.0)),
                                        (base.apply(Vec3::new(hx, hy, 0.0)), Pos2::new(1.0, 0.0)),
                                        (base.apply(Vec3::new(hx, -hy, 0.0)), Pos2::new(1.0, 1.0)),
                                        (base.apply(Vec3::new(-hx, -hy, 0.0)), Pos2::new(0.0, 1.0)),
                                    ];
                                    let tint = rgba(adorn_rgb(d, a, "Color3", "Color", [1.0, 1.0, 1.0]), alpha);
                                    draw_textured_quad(vp, rect, &quad, tex_id, tint, painter, &mut hit_bounds);
                                } else {
                                    boxed(Vec3::new(s2.x, s2.y, 0.05), Vec3::ZERO, &mut hit_bounds);
                                }
                            } else {
                                boxed(Vec3::new(s2.x, s2.y, 0.05), Vec3::ZERO, &mut hit_bounds);
                            }
                        }
                        "CylinderHandleAdornment" => {
                            let r = num(d, a, "Radius", 1.0).max(0.0);
                            let h = num(d, a, "Height", 1.0).max(0.0);
                            let inner = num(d, a, "InnerRadius", 0.0).clamp(0.0, r);
                            let angle_deg = num(d, a, "Angle", 360.0).clamp(0.0, 360.0);
                            if r > 1e-5 && angle_deg > 1e-4 {
                                let full = angle_deg >= 359.9;
                                let sweep = angle_deg.to_radians();
                                let wpp = cam.world_per_px(rect, base.pos).max(1e-5);
                                if inner > 1e-4 && inner < r {
                                    let dr = r - inner;
                                    let mid_r = 0.5 * (r + inner);
                                    let px_thick = dr.max(h) / wpp;
                                    let segs = ((angle_deg / 360.0) * 64.0).ceil().clamp(8.0, 64.0) as usize;
                                    if inner >= r * 0.75 && h <= dr * 4.0 && px_thick <= 4.0 {
                                        let count = if full { segs } else { segs + 1 };
                                        let pts: Vec<Vec3> = (0..count)
                                            .map(|i| {
                                                let t = (i as f32 / segs as f32) * sweep;
                                                base.apply(Vec3::new(t.cos() * mid_r, t.sin() * mid_r, 0.0))
                                            })
                                            .collect();
                                        draw_clipped_polyline(
                                            vp,
                                            rect,
                                            &pts,
                                            full,
                                            Stroke::new(px_thick.clamp(1.25, 4.0), col),
                                            painter,
                                        );
                                        for pt in &pts {
                                            if let Some(sp) = proj(*pt) {
                                                extend_rect(&mut hit_bounds, sp);
                                            }
                                        }
                                    } else {
                                        let z0 = -h * 0.5;
                                        let z1 = h * 0.5;
                                        let ring_pt = |rad: f32, i: usize, z: f32| {
                                            let t = (i as f32 / segs as f32) * sweep;
                                            base.apply(Vec3::new(t.cos() * rad, t.sin() * rad, z))
                                        };
                                        let mut faces = Vec::with_capacity(segs * 4 + 2);
                                        for i in 0..segs {
                                            let j = if full && i + 1 == segs { 0 } else { i + 1 };
                                            let o00 = ring_pt(r, i, z0);
                                            let o10 = ring_pt(r, j, z0);
                                            let o11 = ring_pt(r, j, z1);
                                            let o01 = ring_pt(r, i, z1);
                                            let i00 = ring_pt(inner, i, z0);
                                            let i10 = ring_pt(inner, j, z0);
                                            let i11 = ring_pt(inner, j, z1);
                                            let i01 = ring_pt(inner, i, z1);
                                            if h > 1e-5 {
                                                faces.push(vec![o00, o10, o11, o01]);
                                                faces.push(vec![i10, i00, i01, i11]);
                                            }
                                            faces.push(vec![i01, o01, o11, i11]);
                                            faces.push(vec![o00, i00, i10, o10]);
                                        }
                                        if !full && h > 1e-5 {
                                            faces.push(vec![ring_pt(inner, 0, z0), ring_pt(r, 0, z0), ring_pt(r, 0, z1), ring_pt(inner, 0, z1)]);
                                            faces.push(vec![ring_pt(r, segs, z0), ring_pt(inner, segs, z0), ring_pt(inner, segs, z1), ring_pt(r, segs, z1)]);
                                        }
                                        draw_culled_faces(vp, cam.pos, rect, faces, col, painter, &mut hit_bounds);
                                    }
                                } else {
                                    let px_diam = (2.0 * r) / wpp;
                                    let z0 = -h * 0.5;
                                    let z1 = h * 0.5;
                                    if h > r * 4.0 && px_diam <= 3.0 {
                                        if let Some(seg) = clip_project_segment(
                                            vp,
                                            rect,
                                            base.apply(Vec3::new(0.0, 0.0, z0)),
                                            base.apply(Vec3::new(0.0, 0.0, z1)),
                                        ) {
                                            painter.line_segment(seg, Stroke::new(px_diam.clamp(1.25, 3.0), col));
                                            extend_rect(&mut hit_bounds, seg[0]);
                                            extend_rect(&mut hit_bounds, seg[1]);
                                        }
                                    } else {
                                        let segs = ((angle_deg / 360.0) * 32.0).ceil().clamp(6.0, 32.0) as usize;
                                        let ring_pt = |i: usize, z: f32| {
                                            let t = (i as f32 / segs as f32) * sweep;
                                            base.apply(Vec3::new(t.cos() * r, t.sin() * r, z))
                                        };
                                        let mut faces = Vec::with_capacity(segs + 4);
                                        for i in 0..segs {
                                            let j = if full && i + 1 == segs { 0 } else { i + 1 };
                                            if h > 1e-5 {
                                                faces.push(vec![ring_pt(i, z0), ring_pt(j, z0), ring_pt(j, z1), ring_pt(i, z1)]);
                                            }
                                        }
                                        if full {
                                            let top: Vec<Vec3> = (0..segs).map(|i| ring_pt(i, z1)).collect();
                                            let bot: Vec<Vec3> = (0..segs).rev().map(|i| ring_pt(i, z0)).collect();
                                            faces.push(top);
                                            faces.push(bot);
                                        } else {
                                            let c0 = base.apply(Vec3::new(0.0, 0.0, z0));
                                            let c1 = base.apply(Vec3::new(0.0, 0.0, z1));
                                            for i in 0..segs {
                                                faces.push(vec![c1, ring_pt(i, z1), ring_pt(i + 1, z1)]);
                                                faces.push(vec![c0, ring_pt(i + 1, z0), ring_pt(i, z0)]);
                                            }
                                            if h > 1e-5 {
                                                faces.push(vec![c0, ring_pt(0, z0), ring_pt(0, z1), c1]);
                                                faces.push(vec![ring_pt(segs, z0), c0, c1, ring_pt(segs, z1)]);
                                            }
                                        }
                                        draw_culled_faces(vp, cam.pos, rect, faces, col, painter, &mut hit_bounds);
                                    }
                                }
                            }
                        }
                        "ConeHandleAdornment" => {
                            let r = num(d, a, "Radius", 1.0).max(0.0);
                            let h = num(d, a, "Height", 1.0).max(0.0);
                            if r > 1e-5 && h > 1e-5 {
                                let segs = 24usize;
                                let apex = base.apply(Vec3::new(0.0, 0.0, -h));
                                let ring_pt = |i: usize| {
                                    let t = (i as f32 / segs as f32) * std::f32::consts::TAU;
                                    base.apply(Vec3::new(t.cos() * r, t.sin() * r, 0.0))
                                };
                                let mut faces = Vec::with_capacity(segs + 1);
                                let mut base_cap = Vec::with_capacity(segs);
                                for i in 0..segs {
                                    let p0 = ring_pt(i);
                                    let p1 = ring_pt((i + 1) % segs);
                                    faces.push(vec![p1, p0, apex]);
                                    base_cap.push(p0);
                                }
                                faces.push(base_cap);
                                draw_culled_faces(vp, cam.pos, rect, faces, col, painter, &mut hit_bounds);
                            }
                        }
                        "PyramidHandleAdornment" => {
                            let h = num(d, a, "Height", 1.0);
                            let s = num(d, a, "Size", 1.0);
                            boxed(Vec3::new(s, s, h), Vec3::new(0.0, 0.0, -h * 0.5), &mut hit_bounds)
                        }
                        "LineHandleAdornment" => {
                            let l = num(d, a, "Length", 5.0);
                            if let Some(seg) = clip_project_segment(vp, rect, base.pos, base.apply(Vec3::new(0.0, 0.0, -l))) {
                                painter.line_segment(seg, Stroke::new(num(d, a, "Thickness", 1.0).max(1.0), col));
                                extend_rect(&mut hit_bounds, seg[0]);
                                extend_rect(&mut hit_bounds, seg[1]);
                            }
                        }
                        _ => {}
                    }
                }
            }
            if let Some(b) = hit_bounds {
                if b.intersects(rect)
                    && alpha > 0.01
                    && (doc::is_a(&class, "HandleAdornment") || doc::is_a(&class, "HandlesBase"))
                {
                    self.cache_with.adorn_screen_rects.push(b);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_project_segment_clips_behind_camera() {
        let mut cam = Camera::default();
        cam.pos = Vec3::new(0.0, 0.0, 0.0);
        cam.yaw = 0.0;
        cam.pitch = 0.0;
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let vp = cam.view_proj(rect);
        let fwd = cam.forward();
        let behind = cam.pos - fwd * 10.0;
        let front = cam.pos + fwd * 10.0;
        let seg = clip_project_segment(vp, rect, behind, front).expect("clipped segment");
        assert!(seg[0].x.is_finite() && seg[0].y.is_finite());
        assert!(seg[1].x.is_finite() && seg[1].y.is_finite());
        assert!(clip_project_segment(vp, rect, behind, cam.pos - fwd * 2.0).is_none());
    }
}
