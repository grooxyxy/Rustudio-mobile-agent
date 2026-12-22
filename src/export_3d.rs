//! 3D mesh export (Wavefront OBJ + MTL, glTF 2.0 / GLB) and minimal glTF 2.0 /
//! GLB mesh import, with zero extra crate dependencies.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;

use glam::{Mat3, Mat4, Quat, Vec2, Vec3};
use rbx_dom_weak::types::Ref;
use rustudio_core::doc::Document;
use rustudio_core::mesh::{MeshAsset, MeshData};
use rustudio_render::render::MeshKind;
use rustudio_render::scene::Scene;

/// One world-space part mesh ready to write to OBJ or glTF.
pub struct ExportPart {
    pub name: String,
    /// World-space triangle list (3 vertices per triangle).
    pub positions: Vec<Vec3>,
    /// World-space unit normals (same length as `positions`).
    pub normals: Vec<Vec3>,
    /// Texture coordinates (same length as `positions`; top-left origin).
    pub uvs: Vec<Vec2>,
    /// Linear RGB colour (`PartDraw.color`).
    pub color: [f32; 3],
    /// Opacity in `0.0..=1.0`.
    pub alpha: f32,
    /// Optional resolved diffuse/albedo texture bytes (PNG/JPEG/WebP/etc.).
    pub diffuse_texture: Option<Vec<u8>>,
}

/// One bone in a glTF `skins` hierarchy.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedBone {
    pub name: String,
    /// Parent bone index within `ImportedSkin::bones`, or `None` for root bones.
    pub parent: Option<usize>,
    /// Bind-pose frame in mesh space (from `inverseBindMatrices.inverse()` or node world transform).
    pub rot: Mat3,
    pub pos: Vec3,
    /// Local bind transform relative to the parent bone (or bind space for root bones).
    pub local_rot: Mat3,
    pub local_pos: Vec3,
}

/// Skinning data decoded from a glTF `skins` entry and primitive `JOINTS_0` / `WEIGHTS_0`.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedSkin {
    pub bones: Vec<ImportedBone>,
    /// Per-corner (same length as `ImportedMesh::positions`) up to 4 bone indices.
    pub corner_bones: Vec<[u16; 4]>,
    /// Per-corner (same length as `ImportedMesh::positions`) up to 4 bone weights.
    pub corner_weights: Vec<[f32; 4]>,
}

/// glTF 2.0 material alpha mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GltfAlphaMode {
    #[default]
    Opaque,
    Mask,
    Blend,
}

/// One mesh decoded from a `.glb` or `.gltf` file.
pub struct ImportedMesh {
    pub name: String,
    /// Triangle list (3 vertices per triangle).
    pub positions: Vec<Vec3>,
    /// Unit normals (same length as `positions`).
    pub normals: Vec<Vec3>,
    /// Texture coordinates (same length as `positions`; top-left origin).
    pub uvs: Vec<Vec2>,
    /// Optional per-vertex sRGB RGBA8 colours (empty when uniform/white; same
    /// length as `positions` when present).
    pub colors: Vec<[u8; 4]>,
    /// Optional sRGB base colour in `0.0..=1.0`.
    pub color: Option<[f32; 3]>,
    /// Optional embedded base-colour texture bytes (PNG/JPEG/etc.).
    pub texture: Option<Vec<u8>>,
    /// Optional embedded normal map texture bytes.
    pub normal_texture: Option<Vec<u8>>,
    /// Optional embedded metallic-roughness texture bytes (G=Roughness, B=Metalness).
    pub metallic_roughness_texture: Option<Vec<u8>>,
    /// Optional embedded emissive map texture bytes.
    pub emissive_texture: Option<Vec<u8>>,
    /// Linear RGB emissive factor (`[0, 0, 0]` when not emissive).
    pub emissive_factor: [f32; 3],
    /// `KHR_materials_emissive_strength` multiplier (default `1.0`).
    pub emissive_strength: f32,
    /// Material alpha mode (`Opaque`, `Mask`, or `Blend`).
    pub alpha_mode: GltfAlphaMode,
    /// PBR metallic factor in `0.0..=1.0` (glTF default `1.0`).
    pub metallic_factor: f32,
    /// PBR roughness factor in `0.0..=1.0` (glTF default `1.0`).
    pub roughness_factor: f32,
    /// Whether the glTF material requested double-sided rendering.
    pub double_sided: bool,
    /// Opacity in `0.0..=1.0` (`1.0` for OPAQUE/MASK; `baseColorFactor[3]` for BLEND).
    pub alpha: f32,
    /// Optional skinning hierarchy and per-corner weights when the node references a glTF skin.
    pub skin: Option<ImportedSkin>,
}

fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn collect_root_filter(doc: &Document, roots: &[Ref]) -> HashSet<Ref> {
    let mut filter: HashSet<Ref> = HashSet::new();
    for &r in roots {
        filter.insert(r);
        for d in doc.dom.descendants_of(r) {
            filter.insert(d.referent());
        }
    }
    filter
}

/// Returns true if `roots` (or their descendants) contain at least one
/// exportable 3D world part in `scene`.
pub fn selection_has_parts(doc: &Document, scene: &Scene, roots: &[Ref]) -> bool {
    if roots.is_empty() {
        return false;
    }
    let filter = collect_root_filter(doc, roots);
    scene.parts.iter().any(|sp| sp.layer.is_none() && filter.contains(&sp.r))
}

fn dom_content_uri(doc: &Document, r: Ref, prop: &str) -> Option<String> {
    use rbx_dom_weak::types::Variant;
    match doc.prop(r, prop)? {
        Variant::ContentId(c) => {
            let s = c.as_str().trim();
            (!s.is_empty()).then(|| s.to_string())
        }
        Variant::Content(c) => {
            let s = c.as_uri()?.trim();
            (!s.is_empty()).then(|| s.to_string())
        }
        Variant::String(s) => {
            let s = s.trim();
            (!s.is_empty()).then(|| s.to_string())
        }
        _ => None,
    }
}

fn load_cached_texture(id: &str, doc_dir: Option<&Path>, depth: u8) -> Option<Vec<u8>> {
    let id = id.trim();
    if id.is_empty() || depth > 2 {
        return None;
    }
    let bytes: Vec<u8> = rustudio_core::assets::generated(id)
        .map(|b| b.to_vec())
        .or_else(|| match rustudio_core::assets::asset_ref(id) {
            Some(a) => rustudio_core::assets::local_asset_path(a.id)
                .and_then(|p| std::fs::read(p).ok())
                .or_else(|| std::fs::read(rustudio_core::assets::cache_path(a)).ok()),
            None => rustudio_core::assets::resolve(id, doc_dir)
                .and_then(|p| std::fs::read(p).ok())
                .or_else(|| {
                    let p = Path::new(id);
                    if p.is_file() {
                        std::fs::read(p).ok()
                    } else if let Some(dir) = doc_dir {
                        let rel = dir.join(p);
                        rel.is_file().then(|| std::fs::read(rel).ok()).flatten()
                    } else {
                        None
                    }
                }),
        })?;
    if rustudio_core::assets::is_roblox_asset_bytes(&bytes) {
        if let Some(inner) = rustudio_core::assets::unwrap_decal_uri(&bytes) {
            if inner != id {
                return load_cached_texture(&inner, doc_dir, depth + 1);
            }
        }
        return None;
    }
    Some(bytes)
}

fn resolve_part_diffuse_texture(
    doc: &Document,
    sp: &rustudio_render::scene::ScenePart,
    doc_dir: Option<&Path>,
) -> Option<Vec<u8>> {
    let mut candidates: Vec<String> = Vec::new();
    let mut push_unique = |uri: String| {
        if !uri.is_empty() && !candidates.iter().any(|c| c == &uri) {
            candidates.push(uri);
        }
    };

    // 1. Scene-resolved texture (MeshPart.TextureID, SurfaceAppearance.ColorMap, SpecialMesh.TextureId).
    if let Some(tid) = &sp.texture_id {
        push_unique(tid.clone());
    }

    // 2. Direct DOM inspection: SurfaceAppearance.ColorMap, MeshPart.TextureID, SpecialMesh/FileMesh.TextureId.
    if let Some(inst) = doc.dom.get_by_ref(sp.r) {
        for &child in inst.children() {
            if doc.dom.get_by_ref(child).is_some_and(|c| c.class.as_str() == "SurfaceAppearance") {
                if let Some(u) = dom_content_uri(doc, child, "ColorMap")
                    .or_else(|| dom_content_uri(doc, child, "ColorMapContent"))
                {
                    push_unique(u);
                }
            }
        }
        if let Some(u) = dom_content_uri(doc, sp.r, "TextureID")
            .or_else(|| dom_content_uri(doc, sp.r, "TextureContent"))
        {
            push_unique(u);
        }
        for &child in inst.children() {
            if doc.dom.get_by_ref(child).is_some_and(|c| matches!(c.class.as_str(), "SpecialMesh" | "FileMesh")) {
                if let Some(u) = dom_content_uri(doc, child, "TextureId")
                    .or_else(|| dom_content_uri(doc, child, "TextureContent"))
                {
                    push_unique(u);
                }
            }
        }
    }

    // 3. Decal / Texture children (prefer authored decals over generated base_surface layers).
    for d in sp.decals.iter().filter(|d| !d.base_surface) {
        push_unique(d.id.clone());
    }
    if let Some(inst) = doc.dom.get_by_ref(sp.r) {
        for &child in inst.children() {
            if doc.dom.get_by_ref(child).is_some_and(|c| matches!(c.class.as_str(), "Decal" | "Texture")) {
                if let Some(u) = dom_content_uri(doc, child, "Texture")
                    .or_else(|| dom_content_uri(doc, child, "TextureContent"))
                {
                    push_unique(u);
                }
            }
        }
    }
    for d in sp.decals.iter().filter(|d| d.base_surface) {
        push_unique(d.id.clone());
    }

    for uri in candidates {
        if let Some(bytes) = load_cached_texture(&uri, doc_dir, 0) {
            return Some(bytes);
        }
    }
    None
}

/// Validates and converts raw texture bytes (PNG, JPEG, WebP, BMP, TGA) into valid PNG bytes.
fn normalize_texture_to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.is_empty() {
        return None;
    }
    let img = image::load_from_memory(bytes).ok()?;
    const PNG_SIG: &[u8; 8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if bytes.starts_with(PNG_SIG) {
        return Some(bytes.to_vec());
    }
    let mut png_bytes = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
        .ok()?;
    Some(png_bytes)
}

/// Collects world-transformed geometry for all `BasePart`s under `roots`
/// (including `roots` themselves and their descendants), or every 3D world
/// part in `scene` when `roots` is empty.
pub fn collect_parts(doc: &Document, scene: &Scene, roots: &[Ref]) -> Vec<ExportPart> {
    let filter = collect_root_filter(doc, roots);
    let doc_dir = doc.path.as_deref().and_then(Path::parent);
    let mut out = Vec::new();
    for sp in &scene.parts {
        if sp.layer.is_some() {
            continue;
        }
        if !filter.is_empty() && !filter.contains(&sp.r) {
            continue;
        }
        let name = doc
            .dom
            .get_by_ref(sp.r)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "Part".into());
        let xf = sp.draw.xf;
        let size = sp.draw.size;
        let (positions, normals, uvs) = if let Some(asset) = &sp.mesh_asset {
            if let Some(m) = load_cached_mesh(asset, doc_dir) {
                transform_mesh_data(&m, asset, xf.pos, xf.rot, size)
            } else {
                primitive_world(sp.draw.mesh, xf.pos, xf.rot, size)
            }
        } else {
            primitive_world(sp.draw.mesh, xf.pos, xf.rot, size)
        };
        if positions.is_empty() {
            continue;
        }
        let diffuse_texture = resolve_part_diffuse_texture(doc, sp, doc_dir);
        out.push(ExportPart {
            name,
            positions,
            normals,
            uvs,
            color: sp.draw.color,
            alpha: sp.draw.alpha.clamp(0.0, 1.0),
            diffuse_texture,
        });
    }
    out
}

fn load_cached_mesh(asset: &MeshAsset, doc_dir: Option<&Path>) -> Option<MeshData> {
    let id = asset.id.as_str();
    let bytes: Vec<u8> = rustudio_core::assets::generated(id)
        .map(|b| b.to_vec())
        .or_else(|| match rustudio_core::assets::asset_ref(id) {
            Some(a) => rustudio_core::assets::local_asset_path(a.id)
                .and_then(|p| std::fs::read(p).ok())
                .or_else(|| std::fs::read(rustudio_core::assets::cache_path(a)).ok()),
            None => rustudio_core::assets::resolve(id, doc_dir).and_then(|p| std::fs::read(p).ok()),
        })?;
    let m = rustudio_core::mesh::parse(&bytes).ok()?;
    if m.positions.len() < 3 {
        return None;
    }
    Some(m)
}

fn transform_mesh_data(
    m: &MeshData,
    asset: &MeshAsset,
    pos: Vec3,
    rot: Mat3,
    size: Vec3,
) -> (Vec<Vec3>, Vec<Vec3>, Vec<Vec2>) {
    let n = m.positions.len() - (m.positions.len() % 3);
    let mut positions = Vec::with_capacity(n);
    let mut normals = Vec::with_capacity(n);
    let mut uvs = Vec::with_capacity(n);
    let ext = (m.max - m.min).max(Vec3::splat(1e-4));
    let center = if asset.origin { Vec3::ZERO } else { (m.max + m.min) * 0.5 };
    let scale_vec = if asset.fit_to_part {
        size / ext
    } else {
        asset.scale
    };
    let inv_scale = Vec3::new(
        if scale_vec.x.abs() > 1e-6 { 1.0 / scale_vec.x } else { 1.0 },
        if scale_vec.y.abs() > 1e-6 { 1.0 / scale_vec.y } else { 1.0 },
        if scale_vec.z.abs() > 1e-6 { 1.0 / scale_vec.z } else { 1.0 },
    );
    for i in 0..n {
        let lp = if asset.fit_to_part {
            (m.positions[i] - center) * scale_vec
        } else {
            (m.positions[i] - center) * asset.scale + asset.offset
        };
        positions.push(pos + rot * lp);
        let ln = m.normals.get(i).copied().unwrap_or(Vec3::Y);
        normals.push((rot * (ln * inv_scale)).normalize_or_zero());
        uvs.push(m.uvs.get(i).copied().unwrap_or(Vec2::ZERO));
    }
    (positions, normals, uvs)
}

fn primitive_world(
    kind: MeshKind,
    pos: Vec3,
    rot: Mat3,
    size: Vec3,
) -> (Vec<Vec3>, Vec<Vec3>, Vec<Vec2>) {
    let (lp, ln, luv) = primitive_unit(kind);
    let inv_size = Vec3::new(
        if size.x.abs() > 1e-6 { 1.0 / size.x } else { 1.0 },
        if size.y.abs() > 1e-6 { 1.0 / size.y } else { 1.0 },
        if size.z.abs() > 1e-6 { 1.0 / size.z } else { 1.0 },
    );
    let positions = lp.into_iter().map(|p| pos + rot * (p * size)).collect();
    let normals = ln
        .into_iter()
        .map(|n| (rot * (n * inv_size)).normalize_or_zero())
        .collect();
    (positions, normals, luv)
}

#[derive(Default)]
struct PrimBuilder {
    pos: Vec<Vec3>,
    norm: Vec<Vec3>,
    uv: Vec<Vec2>,
    center: Vec3,
}

impl PrimBuilder {
    fn tri(&mut self, a: (Vec3, Vec3, Vec2), b: (Vec3, Vec3, Vec2), c: (Vec3, Vec3, Vec2)) {
        self.pos.extend_from_slice(&[a.0, b.0, c.0]);
        self.norm.extend_from_slice(&[a.1, b.1, c.1]);
        self.uv.extend_from_slice(&[a.2, b.2, c.2]);
    }

    fn flat(&mut self, pts: &[Vec3]) {
        if pts.len() < 3 {
            return;
        }
        let mut n = (pts[1] - pts[0]).cross(pts[2] - pts[0]).normalize_or_zero();
        let mid: Vec3 = pts.iter().copied().sum::<Vec3>() / pts.len() as f32;
        let flip = n.dot(mid - self.center) < 0.0;
        if flip {
            n = -n;
        }
        let uvs = [
            Vec2::new(0.0, 1.0),
            Vec2::new(1.0, 1.0),
            Vec2::new(1.0, 0.0),
            Vec2::new(0.0, 0.0),
        ];
        for i in 1..pts.len() - 1 {
            let (p0, p1, p2) = if flip {
                (pts[0], pts[i + 1], pts[i])
            } else {
                (pts[0], pts[i], pts[i + 1])
            };
            let (u0, u1, u2) = if flip {
                (uvs[0], uvs[(i + 1).min(3)], uvs[i.min(3)])
            } else {
                (uvs[0], uvs[i.min(3)], uvs[(i + 1).min(3)])
            };
            self.tri((p0, n, u0), (p1, n, u1), (p2, n, u2));
        }
    }
}

fn primitive_unit(kind: MeshKind) -> (Vec<Vec3>, Vec<Vec3>, Vec<Vec2>) {
    let h = 0.5f32;
    let v = Vec3::new;
    let mut b = PrimBuilder::default();
    match kind {
        MeshKind::Block => {
            for axis in 0..3 {
                for s in [-h, h] {
                    let corner = |a: f32, c: f32| {
                        let mut p = Vec3::ZERO;
                        p[axis] = s;
                        p[(axis + 1) % 3] = a;
                        p[(axis + 2) % 3] = c;
                        p
                    };
                    b.flat(&[
                        corner(-h, -h),
                        corner(h, -h),
                        corner(h, h),
                        corner(-h, h),
                    ]);
                }
            }
        }
        MeshKind::Ball => {
            let (rings, segs) = (10usize, 24usize);
            let sp = |i: usize, j: usize| {
                let th = std::f32::consts::PI * i as f32 / rings as f32;
                let ph = std::f32::consts::TAU * j as f32 / segs as f32;
                let n = Vec3::new(th.sin() * ph.cos(), th.cos(), th.sin() * ph.sin());
                let uv = Vec2::new(j as f32 / segs as f32, i as f32 / rings as f32);
                (n * h, n, uv)
            };
            for i in 0..rings {
                for j in 0..segs {
                    let (p0, p1, p2, p3) = (sp(i, j), sp(i + 1, j), sp(i + 1, j + 1), sp(i, j + 1));
                    if i != 0 {
                        b.tri(p0, p1, p3);
                    }
                    if i != rings - 1 {
                        b.tri(p1, p2, p3);
                    }
                }
            }
        }
        MeshKind::Cylinder => {
            let segs = 24usize;
            let ring = |j: usize| {
                let a = std::f32::consts::TAU * j as f32 / segs as f32;
                Vec3::new(0.0, a.cos(), a.sin())
            };
            for j in 0..segs {
                let (n0, n1) = (ring(j), ring(j + 1));
                let (p0, p1) = (n0 * h, n1 * h);
                let u0 = j as f32 / segs as f32;
                let u1 = (j + 1) as f32 / segs as f32;
                b.tri(
                    (p0 + v(-h, 0.0, 0.0), n0, Vec2::new(u0, 0.0)),
                    (p0 + v(h, 0.0, 0.0), n0, Vec2::new(u0, 1.0)),
                    (p1 + v(h, 0.0, 0.0), n1, Vec2::new(u1, 1.0)),
                );
                b.tri(
                    (p0 + v(-h, 0.0, 0.0), n0, Vec2::new(u0, 0.0)),
                    (p1 + v(h, 0.0, 0.0), n1, Vec2::new(u1, 1.0)),
                    (p1 + v(-h, 0.0, 0.0), n1, Vec2::new(u1, 0.0)),
                );
                for s in [-h, h] {
                    let n = v(s.signum(), 0.0, 0.0);
                    let c_uv = Vec2::new(0.5, 0.5);
                    let uv0 = Vec2::new(0.5 + n0.y * 0.5, 0.5 + n0.z * 0.5);
                    let uv1 = Vec2::new(0.5 + n1.y * 0.5, 0.5 + n1.z * 0.5);
                    if s > 0.0 {
                        b.tri(
                            (v(s, 0.0, 0.0), n, c_uv),
                            (p0 + v(s, 0.0, 0.0), n, uv0),
                            (p1 + v(s, 0.0, 0.0), n, uv1),
                        );
                    } else {
                        b.tri(
                            (v(s, 0.0, 0.0), n, c_uv),
                            (p1 + v(s, 0.0, 0.0), n, uv1),
                            (p0 + v(s, 0.0, 0.0), n, uv0),
                        );
                    }
                }
            }
        }
        MeshKind::Wedge => {
            b.center = v(0.0, -0.2, 0.2);
            b.flat(&[v(-h, -h, -h), v(h, -h, -h), v(h, -h, h), v(-h, -h, h)]);
            b.flat(&[v(-h, -h, h), v(h, -h, h), v(h, h, h), v(-h, h, h)]);
            b.flat(&[v(-h, -h, -h), v(h, -h, -h), v(h, h, h), v(-h, h, h)]);
            b.flat(&[v(-h, -h, -h), v(-h, -h, h), v(-h, h, h)]);
            b.flat(&[v(h, -h, -h), v(h, -h, h), v(h, h, h)]);
        }
        MeshKind::CornerWedge => {
            b.center = v(0.25, -0.3, -0.25);
            let apex = v(h, h, -h);
            let (b0, b1, b2, b3) = (v(-h, -h, -h), v(h, -h, -h), v(h, -h, h), v(-h, -h, h));
            b.flat(&[b0, b1, b2, b3]);
            b.flat(&[apex, b1, b2]);
            b.flat(&[apex, b0, b1]);
            b.flat(&[apex, b2, b3]);
            b.flat(&[apex, b3, b0]);
        }
    }
    (b.pos, b.norm, b.uv)
}

fn safe_obj_name(s: &str, idx: usize) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    if cleaned.is_empty() {
        format!("Part_{idx}")
    } else {
        format!("{cleaned}_{idx}")
    }
}

/// Writes Wavefront `.obj`, a sibling `.mtl` file, and valid `.png` textures
/// referenced by `map_Kd` next to the `.obj`/`.mtl`.
pub fn write_obj(path: &Path, parts: &[ExportPart]) -> Result<(), String> {
    let out_dir = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = out_dir {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mtl_path = path.with_extension("mtl");
    let mtl_name = mtl_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("materials.mtl");
    let tex_stem: String = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| {
            s.chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "scene".into());

    let mut obj = String::with_capacity(parts.len() * 512);
    let mut mtl = String::with_capacity(parts.len() * 128);
    let _ = writeln!(obj, "# Exported by rustudio");
    let _ = writeln!(obj, "mtllib {mtl_name}");
    let _ = writeln!(mtl, "# Materials exported by rustudio");

    // Deduplicate exported PNG textures by raw bytes so shared textures are written once.
    let mut written_textures: HashMap<Vec<u8>, String> = HashMap::new();
    let mut next_tex_idx = 0usize;

    let mut base_idx = 1usize;
    for (i, part) in parts.iter().enumerate() {
        let count = part.positions.len() - (part.positions.len() % 3);
        if count == 0 {
            continue;
        }
        let obj_name = safe_obj_name(&part.name, i);
        let mat_name = format!("mat_{i}");
        let _ = writeln!(obj, "\no {obj_name}");
        let _ = writeln!(obj, "usemtl {mat_name}");
        for k in 0..count {
            let p = part.positions[k];
            let _ = writeln!(obj, "v {:.6} {:.6} {:.6}", p.x, p.y, p.z);
        }
        for k in 0..count {
            let n = part.normals.get(k).copied().unwrap_or(Vec3::Y);
            let _ = writeln!(obj, "vn {:.6} {:.6} {:.6}", n.x, n.y, n.z);
        }
        for k in 0..count {
            let uv = part.uvs.get(k).copied().unwrap_or(Vec2::ZERO);
            let _ = writeln!(obj, "vt {:.6} {:.6}", uv.x, 1.0 - uv.y);
        }
        for t in (0..count).step_by(3) {
            let a = base_idx + t;
            let b = a + 1;
            let c = a + 2;
            let _ = writeln!(obj, "f {a}/{a}/{a} {b}/{b}/{b} {c}/{c}/{c}");
        }
        base_idx += count;

        let map_kd_file = part
            .diffuse_texture
            .as_deref()
            .and_then(normalize_texture_to_png)
            .map(|png_bytes| -> Result<String, String> {
                if let Some(existing) = written_textures.get(&png_bytes) {
                    return Ok(existing.clone());
                }
                let tex_name = format!("{tex_stem}_tex_{next_tex_idx}.png");
                next_tex_idx += 1;
                let tex_path = match out_dir {
                    Some(dir) => dir.join(&tex_name),
                    None => std::path::PathBuf::from(&tex_name),
                };
                std::fs::write(&tex_path, &png_bytes)
                    .map_err(|e| format!("write {}: {e}", tex_path.display()))?;
                written_textures.insert(png_bytes, tex_name.clone());
                Ok(tex_name)
            })
            .transpose()?;

        let _ = writeln!(mtl, "\nnewmtl {mat_name}");
        if let Some(tex_file) = map_kd_file {
            let _ = writeln!(mtl, "Ka 1.00000 1.00000 1.00000");
            let _ = writeln!(mtl, "Kd 1.00000 1.00000 1.00000");
            let _ = writeln!(mtl, "d {:.5}", part.alpha.clamp(0.0, 1.0));
            let _ = writeln!(mtl, "map_Kd {tex_file}");
        } else {
            let r = linear_to_srgb(part.color[0]);
            let g = linear_to_srgb(part.color[1]);
            let bl = linear_to_srgb(part.color[2]);
            let _ = writeln!(mtl, "Kd {r:.5} {g:.5} {bl:.5}");
            let _ = writeln!(mtl, "d {:.5}", part.alpha.clamp(0.0, 1.0));
        }
    }

    std::fs::write(path, obj).map_err(|e| format!("write {}: {e}", path.display()))?;
    std::fs::write(&mtl_path, mtl).map_err(|e| format!("write {}: {e}", mtl_path.display()))?;
    Ok(())
}

/// Writes self-contained glTF 2.0 `.glb` (or `.gltf` + sibling `.bin` when
/// `path` ends with `.gltf`).
pub fn write_gltf(path: &Path, parts: &[ExportPart]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }

    let mut bin: Vec<u8> = Vec::new();
    let mut buffer_views = Vec::<serde_json::Value>::new();
    let mut accessors = Vec::<serde_json::Value>::new();
    let mut images = Vec::<serde_json::Value>::new();
    let mut textures = Vec::<serde_json::Value>::new();
    let mut image_dedup: HashMap<Vec<u8>, usize> = HashMap::new();
    let mut materials = Vec::<serde_json::Value>::new();
    let mut meshes = Vec::<serde_json::Value>::new();
    let mut nodes = Vec::<serde_json::Value>::new();

    for part in parts {
        let count = part.positions.len() - (part.positions.len() % 3);
        if count == 0 {
            continue;
        }
        // Align to 4 bytes before each view.
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let pos_offset = bin.len();
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for &p in &part.positions[..count] {
            lo = lo.min(p);
            hi = hi.max(p);
            for f in [p.x, p.y, p.z] {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        let pos_len = bin.len() - pos_offset;
        let pos_bv = buffer_views.len();
        buffer_views.push(serde_json::json!({
            "buffer": 0,
            "byteOffset": pos_offset,
            "byteLength": pos_len,
            "target": 34962
        }));
        let pos_acc = accessors.len();
        accessors.push(serde_json::json!({
            "bufferView": pos_bv,
            "componentType": 5126,
            "count": count,
            "type": "VEC3",
            "min": [lo.x, lo.y, lo.z],
            "max": [hi.x, hi.y, hi.z]
        }));

        let norm_offset = bin.len();
        for k in 0..count {
            let n = part.normals.get(k).copied().unwrap_or(Vec3::Y);
            for f in [n.x, n.y, n.z] {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        let norm_len = bin.len() - norm_offset;
        let norm_bv = buffer_views.len();
        buffer_views.push(serde_json::json!({
            "buffer": 0,
            "byteOffset": norm_offset,
            "byteLength": norm_len,
            "target": 34962
        }));
        let norm_acc = accessors.len();
        accessors.push(serde_json::json!({
            "bufferView": norm_bv,
            "componentType": 5126,
            "count": count,
            "type": "VEC3"
        }));

        let uv_offset = bin.len();
        for k in 0..count {
            let uv = part.uvs.get(k).copied().unwrap_or(Vec2::ZERO);
            for f in [uv.x, uv.y] {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        let uv_len = bin.len() - uv_offset;
        let uv_bv = buffer_views.len();
        buffer_views.push(serde_json::json!({
            "buffer": 0,
            "byteOffset": uv_offset,
            "byteLength": uv_len,
            "target": 34962
        }));
        let uv_acc = accessors.len();
        accessors.push(serde_json::json!({
            "bufferView": uv_bv,
            "componentType": 5126,
            "count": count,
            "type": "VEC2"
        }));

        let alpha = part.alpha.clamp(0.0, 1.0);
        let tex_idx = part
            .diffuse_texture
            .as_deref()
            .and_then(normalize_texture_to_png)
            .map(|png_bytes| {
                if let Some(&existing_tex) = image_dedup.get(&png_bytes) {
                    return existing_tex;
                }
                while bin.len() % 4 != 0 {
                    bin.push(0);
                }
                let img_offset = bin.len();
                bin.extend_from_slice(&png_bytes);
                let img_bv = buffer_views.len();
                buffer_views.push(serde_json::json!({
                    "buffer": 0,
                    "byteOffset": img_offset,
                    "byteLength": png_bytes.len()
                }));
                let img_idx = images.len();
                images.push(serde_json::json!({
                    "bufferView": img_bv,
                    "mimeType": "image/png"
                }));
                let ti = textures.len();
                textures.push(serde_json::json!({ "source": img_idx }));
                image_dedup.insert(png_bytes, ti);
                ti
            });

        let mat_idx = materials.len();
        let pbr = if let Some(ti) = tex_idx {
            serde_json::json!({
                "baseColorFactor": [1.0, 1.0, 1.0, alpha],
                "baseColorTexture": { "index": ti },
                "metallicFactor": 0.0,
                "roughnessFactor": 0.6
            })
        } else {
            serde_json::json!({
                "baseColorFactor": [
                    part.color[0].clamp(0.0, 1.0),
                    part.color[1].clamp(0.0, 1.0),
                    part.color[2].clamp(0.0, 1.0),
                    alpha
                ],
                "metallicFactor": 0.0,
                "roughnessFactor": 0.6
            })
        };
        materials.push(serde_json::json!({
            "name": format!("mat_{mat_idx}"),
            "pbrMetallicRoughness": pbr,
            "alphaMode": if alpha < 0.999 { "BLEND" } else { "OPAQUE" }
        }));

        let mesh_idx = meshes.len();
        meshes.push(serde_json::json!({
            "name": part.name,
            "primitives": [{
                "attributes": {
                    "POSITION": pos_acc,
                    "NORMAL": norm_acc,
                    "TEXCOORD_0": uv_acc
                },
                "material": mat_idx,
                "mode": 4
            }]
        }));
        nodes.push(serde_json::json!({
            "name": part.name,
            "mesh": mesh_idx
        }));
    }

    let node_indices: Vec<usize> = (0..nodes.len()).collect();
    let is_json_gltf = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("gltf"));

    if is_json_gltf {
        let bin_path = path.with_extension("bin");
        let bin_name = bin_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("scene.bin");
        let mut doc = serde_json::json!({
            "asset": { "version": "2.0", "generator": "rustudio" },
            "scene": 0,
            "scenes": [{ "nodes": node_indices }],
            "nodes": nodes,
            "meshes": meshes,
            "materials": materials,
            "accessors": accessors,
            "bufferViews": buffer_views,
            "buffers": [{ "byteLength": bin.len(), "uri": bin_name }]
        });
        if !images.is_empty() {
            doc["images"] = serde_json::Value::Array(images);
            doc["textures"] = serde_json::Value::Array(textures);
        }
        let text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
        std::fs::write(&bin_path, &bin).map_err(|e| format!("write {}: {e}", bin_path.display()))?;
        std::fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))?;
        return Ok(());
    }

    // Self-contained GLB (12-byte header + JSON chunk + BIN chunk).
    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let mut doc = serde_json::json!({
        "asset": { "version": "2.0", "generator": "rustudio" },
        "scene": 0,
        "scenes": [{ "nodes": node_indices }],
        "nodes": nodes,
        "meshes": meshes,
        "materials": materials,
        "accessors": accessors,
        "bufferViews": buffer_views,
        "buffers": [{ "byteLength": bin.len() }]
    });
    if !images.is_empty() {
        doc["images"] = serde_json::Value::Array(images);
        doc["textures"] = serde_json::Value::Array(textures);
    }
    let mut json_bytes = serde_json::to_vec(&doc).map_err(|e| e.to_string())?;
    while json_bytes.len() % 4 != 0 {
        json_bytes.push(b' ');
    }
    let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut glb = Vec::with_capacity(total_len);
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&(total_len as u32).to_le_bytes());
    // JSON chunk
    glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
    glb.extend_from_slice(&json_bytes);
    // BIN chunk
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
    glb.extend_from_slice(&bin);

    std::fs::write(path, glb).map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(())
}

/// Encodes de-indexed triangles into Roblox "version 2.00" binary mesh bytes,
/// ready for `rustudio_core::assets::register_generated`.
pub fn mesh_data_to_v2(positions: &[Vec3], normals: &[Vec3], uvs: &[Vec2]) -> Vec<u8> {
    let n = positions.len() - (positions.len() % 3);
    let mut b = Vec::with_capacity(32 + n * 36 + (n / 3) * 12);
    b.extend_from_slice(b"version 2.00\n");
    b.extend_from_slice(&12u16.to_le_bytes());
    b.push(36);
    b.push(12);
    b.extend_from_slice(&(n as u32).to_le_bytes());
    b.extend_from_slice(&((n / 3) as u32).to_le_bytes());
    for i in 0..n {
        let p = positions[i];
        let nn = normals.get(i).copied().unwrap_or(Vec3::Y);
        let uv = uvs.get(i).copied().unwrap_or(Vec2::ZERO);
        for f in [p.x, p.y, p.z, nn.x, nn.y, nn.z, uv.x, uv.y, 0.0] {
            b.extend_from_slice(&f.to_le_bytes());
        }
    }
    for t in 0..n / 3 {
        for k in 0..3 {
            b.extend_from_slice(&((t * 3 + k) as u32).to_le_bytes());
        }
    }
    b
}

/// Encodes de-indexed triangles into Roblox "version 2.00" binary mesh bytes
/// with optional per-vertex sRGB RGBA8 colours (40-byte vertices when
/// `colors` contains non-white entries, otherwise 36-byte vertices).
pub fn mesh_data_to_v2_colored(
    positions: &[Vec3],
    normals: &[Vec3],
    uvs: &[Vec2],
    colors: &[[u8; 4]],
) -> Vec<u8> {
    let n = positions.len() - (positions.len() % 3);
    let has_colors = colors.len() >= n && colors[..n].iter().any(|c| *c != [255, 255, 255, 255]);
    if !has_colors {
        return mesh_data_to_v2(positions, normals, uvs);
    }
    let mut b = Vec::with_capacity(32 + n * 40 + (n / 3) * 12);
    b.extend_from_slice(b"version 2.00\n");
    b.extend_from_slice(&12u16.to_le_bytes());
    b.push(40);
    b.push(12);
    b.extend_from_slice(&(n as u32).to_le_bytes());
    b.extend_from_slice(&((n / 3) as u32).to_le_bytes());
    for i in 0..n {
        let p = positions[i];
        let nn = normals.get(i).copied().unwrap_or(Vec3::Y);
        let uv = uvs.get(i).copied().unwrap_or(Vec2::ZERO);
        for f in [p.x, p.y, p.z, nn.x, nn.y, nn.z, uv.x, uv.y, 0.0] {
            b.extend_from_slice(&f.to_le_bytes());
        }
        b.extend_from_slice(&colors[i]);
    }
    for t in 0..n / 3 {
        for k in 0..3 {
            b.extend_from_slice(&((t * 3 + k) as u32).to_le_bytes());
        }
    }
    b
}

/// Encodes de-indexed triangles with optional per-vertex sRGB RGBA8 colours and
/// skinning into Roblox `"version 4.00"` binary mesh bytes via
/// [`rustudio_core::mesh::encode_mesh_v4_skinned`].
pub fn mesh_data_to_v4_skinned(
    positions: &[Vec3],
    normals: &[Vec3],
    uvs: &[Vec2],
    colors: &[[u8; 4]],
    skin: &ImportedSkin,
) -> Vec<u8> {
    let n = positions.len() - (positions.len() % 3);
    let color_slice = if colors.len() >= n && colors[..n].iter().any(|c| *c != [255, 255, 255, 255]) {
        Some(colors)
    } else {
        None
    };
    let bones: Vec<rustudio_core::mesh::SkinBoneInput> = skin
        .bones
        .iter()
        .map(|b| rustudio_core::mesh::SkinBoneInput {
            name: b.name.clone(),
            parent: b.parent,
            rot: b.rot,
            pos: b.pos,
        })
        .collect();
    let weights: Vec<rustudio_core::mesh::SkinWeightInput> = skin
        .corner_bones
        .iter()
        .zip(skin.corner_weights.iter())
        .map(|(&bones, &weights)| rustudio_core::mesh::SkinWeightInput { bones, weights })
        .collect();
    rustudio_core::mesh::encode_mesh_v4_skinned(positions, normals, uvs, color_slice, &bones, &weights)
}

/// Decoded 3D scene from a `.zip` bundle (`.glb`/`.gltf`, `.fbx`, `.obj`, `.ply`, or `.stl`).
pub enum Zip3DScene {
    Gltf(Vec<ImportedMesh>),
    Fbx(Vec<rustudio_core::fbx::ImportNode>),
    Obj(Vec<rustudio_core::mesh::ObjMeshPart>),
    Stl(Vec<ImportedMesh>),
    Ply(Vec<ImportedMesh>),
}

/// Parses a `.zip` archive containing a `.glb`/`.gltf`, `.fbx` (+ textures), or
/// `.obj` (+ `.mtl` + textures) by extracting to a temporary directory.
pub fn parse_zip_3d(bytes: &[u8]) -> Result<Zip3DScene, String> {
    use std::io::Read as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    static ZIP_SEQ: AtomicU64 = AtomicU64::new(1);

    // Locate End of Central Directory (EOCD) signature 0x06054b50.
    if bytes.len() < 22 {
        return Err("Invalid ZIP archive: file too small".into());
    }
    let search_start = bytes.len().saturating_sub(65557);
    let mut eocd_pos = None;
    for i in (search_start..=bytes.len() - 22).rev() {
        if &bytes[i..i + 4] == b"PK" {
            let comment_len = u16::from_le_bytes([bytes[i + 20], bytes[i + 21]]) as usize;
            if i + 22 + comment_len == bytes.len() {
                eocd_pos = Some(i);
                break;
            }
        }
    }
    let eocd = eocd_pos.ok_or("Invalid ZIP archive: missing central directory")?;
    let total_entries = u16::from_le_bytes([bytes[eocd + 10], bytes[eocd + 11]]) as usize;
    let cd_size = u32::from_le_bytes([
        bytes[eocd + 12],
        bytes[eocd + 13],
        bytes[eocd + 14],
        bytes[eocd + 15],
    ]) as usize;
    let cd_offset = u32::from_le_bytes([
        bytes[eocd + 16],
        bytes[eocd + 17],
        bytes[eocd + 18],
        bytes[eocd + 19],
    ]) as usize;
    let cd_end = cd_offset
        .checked_add(cd_size)
        .filter(|&e| e <= bytes.len())
        .ok_or("Invalid ZIP archive: central directory out of bounds")?;

    struct TempDirGuard(std::path::PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let seq = ZIP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = std::env::temp_dir().join(format!("rustudio_gltf_zip_{}_{}", std::process::id(), seq));
    std::fs::create_dir_all(&tmp_dir)
        .map_err(|e| format!("Could not create temp dir for ZIP extraction: {e}"))?;
    let _guard = TempDirGuard(tmp_dir.clone());

    const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;
    let mut total_written = 0usize;
    let mut pos = cd_offset;
    let mut candidates: Vec<(usize, std::path::PathBuf)> = Vec::new();

    for _ in 0..total_entries {
        if pos + 46 > cd_end || &bytes[pos..pos + 4] != b"PK" {
            return Err("Invalid ZIP archive: corrupt central directory entry".into());
        }
        let method = u16::from_le_bytes([bytes[pos + 10], bytes[pos + 11]]);
        let comp_size = u32::from_le_bytes([
            bytes[pos + 20],
            bytes[pos + 21],
            bytes[pos + 22],
            bytes[pos + 23],
        ]) as usize;
        let name_len = u16::from_le_bytes([bytes[pos + 28], bytes[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([bytes[pos + 30], bytes[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([bytes[pos + 32], bytes[pos + 33]]) as usize;
        let local_off = u32::from_le_bytes([
            bytes[pos + 42],
            bytes[pos + 43],
            bytes[pos + 44],
            bytes[pos + 45],
        ]) as usize;
        let name_end = pos + 46 + name_len;
        if name_end > cd_end {
            return Err("Invalid ZIP archive: entry name out of bounds".into());
        }
        let raw_name = String::from_utf8_lossy(&bytes[pos + 46..name_end]).into_owned();
        pos = name_end + extra_len + comment_len;

        // Skip directory entries and macOS resource fork metadata.
        if raw_name.ends_with('/') || raw_name.starts_with("__MACOSX/") || raw_name.contains("/__MACOSX/") {
            continue;
        }
        let normalized_name = raw_name.replace('\\', "/");
        let rel_path = Path::new(&normalized_name);
        if rel_path.is_absolute()
            || rel_path.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
        {
            continue;
        }

        // Parse local file header to locate compressed payload.
        if local_off + 30 > bytes.len() || &bytes[local_off..local_off + 4] != b"PK" {
            return Err(format!("Invalid ZIP archive: corrupt local header for {raw_name}"));
        }
        let lh_name_len = u16::from_le_bytes([bytes[local_off + 26], bytes[local_off + 27]]) as usize;
        let lh_extra_len = u16::from_le_bytes([bytes[local_off + 28], bytes[local_off + 29]]) as usize;
        let data_start = local_off + 30 + lh_name_len + lh_extra_len;
        let data_end = data_start
            .checked_add(comp_size)
            .filter(|&e| e <= bytes.len())
            .ok_or_else(|| format!("Invalid ZIP archive: payload out of bounds for {raw_name}"))?;
        let payload = &bytes[data_start..data_end];

        let remaining_budget = MAX_TOTAL_BYTES.saturating_sub(total_written);
        let decoded = match method {
            0 => {
                if payload.len() > remaining_budget {
                    return Err("ZIP archive exceeds 256 MiB extraction limit".into());
                }
                payload.to_vec()
            }
            8 => {
                let mut out_buf = Vec::new();
                flate2::read::DeflateDecoder::new(payload)
                    .take((remaining_budget + 1) as u64)
                    .read_to_end(&mut out_buf)
                    .map_err(|e| format!("ZIP deflate error for {raw_name}: {e}"))?;
                if out_buf.len() > remaining_budget {
                    return Err("ZIP archive exceeds 256 MiB extraction limit".into());
                }
                out_buf
            }
            other => {
                return Err(format!(
                    "Unsupported ZIP compression method {other} for {raw_name} (only Store and Deflate are supported)"
                ));
            }
        };
        total_written += decoded.len();

        let dst = tmp_dir.join(rel_path);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Could not create directory for {raw_name}: {e}"))?;
        }
        std::fs::write(&dst, &decoded)
            .map_err(|e| format!("Could not extract {raw_name}: {e}"))?;

        if let Some(ext) = dst.extension().and_then(|e| e.to_str()) {
            let ext_low = ext.to_ascii_lowercase();
            let priority = match ext_low.as_str() {
                "glb" => Some(0usize),
                "gltf" => Some(1usize),
                "fbx" => Some(2usize),
                "obj" => Some(3usize),
                "ply" => Some(4usize),
                "stl" => Some(5usize),
                _ => None,
            };
            if let Some(prio) = priority {
                let depth = rel_path.components().count();
                candidates.push((depth * 10 + prio, dst));
            }
        }
    }

    candidates.sort_by_key(|(rank, p)| (*rank, p.clone()));
    let (_, main_path) = candidates
        .into_iter()
        .next()
        .ok_or("ZIP archive contains no .glb, .gltf, .fbx, .obj, .ply, or .stl file")?;
    let main_bytes = std::fs::read(&main_path)
        .map_err(|e| format!("Could not read extracted 3D file: {e}"))?;
    let ext_low = main_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext_low.as_str() {
        "glb" | "gltf" => parse_gltf(&main_path, &main_bytes).map(Zip3DScene::Gltf),
        "fbx" => rustudio_core::fbx::import_with_base_dir(&main_bytes, main_path.parent())
            .map(Zip3DScene::Fbx),
        "obj" => rustudio_core::mesh::parse_obj_scene(&main_bytes, main_path.parent())
            .map(Zip3DScene::Obj),
        "stl" => parse_stl(&main_path, &main_bytes).map(Zip3DScene::Stl),
        "ply" => parse_ply(&main_path, &main_bytes).map(Zip3DScene::Ply),
        _ => Err("ZIP archive contains no supported 3D model".into()),
    }
}

/// Parses a `.zip` archive containing a `.gltf`/`.glb`, `.fbx`, or `.obj` (+ `.mtl` + textures)
/// into a unified list of [`ImportedMesh`]es.
pub fn parse_zip_gltf(bytes: &[u8]) -> Result<Vec<ImportedMesh>, String> {
    match parse_zip_3d(bytes)? {
        Zip3DScene::Gltf(meshes) | Zip3DScene::Stl(meshes) | Zip3DScene::Ply(meshes) => Ok(meshes),
        Zip3DScene::Obj(parts) => Ok(parts
            .into_iter()
            .map(|p| {
                let alpha = (1.0 - p.transparency).clamp(0.0, 1.0);
                let colors = if p.mesh.colors.len() == p.mesh.positions.len() {
                    p.mesh
                        .colors
                        .iter()
                        .map(|c| {
                            [
                                (c.x.clamp(0.0, 1.0) * 255.0).round() as u8,
                                (c.y.clamp(0.0, 1.0) * 255.0).round() as u8,
                                (c.z.clamp(0.0, 1.0) * 255.0).round() as u8,
                                (c.w.clamp(0.0, 1.0) * 255.0).round() as u8,
                            ]
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                ImportedMesh {
                    name: p.name,
                    positions: p.mesh.positions,
                    normals: p.mesh.normals,
                    uvs: p.mesh.uvs,
                    colors,
                    color: p.color,
                    texture: p.diffuse_texture,
                    normal_texture: p.normal_texture,
                    metallic_roughness_texture: None,
                    emissive_factor: if p.emissive_texture.is_some() { [1.0, 1.0, 1.0] } else { [0.0, 0.0, 0.0] },
                    emissive_texture: p.emissive_texture,
                    emissive_strength: 1.0,
                    alpha_mode: if alpha < 0.999 {
                        GltfAlphaMode::Blend
                    } else {
                        GltfAlphaMode::Opaque
                    },
                    metallic_factor: 0.0,
                    roughness_factor: 0.6,
                    double_sided: false,
                    alpha,
                    skin: None,
                }
            })
            .collect()),
        Zip3DScene::Fbx(nodes) => {
            let mut out = Vec::new();
            for n in nodes {
                let Some(g) = n.mesh else { continue };
                if g.positions.len() < 3 {
                    continue;
                }
                let skin = n.skin.map(|s| ImportedSkin {
                    bones: s
                        .bones
                        .iter()
                        .map(|b| ImportedBone {
                            name: b.name.clone(),
                            parent: b.parent,
                            rot: b.rot,
                            pos: b.pos,
                            local_rot: b.rot,
                            local_pos: b.pos,
                        })
                        .collect(),
                    corner_bones: s.corner_bones,
                    corner_weights: s.corner_weights,
                });
                out.push(ImportedMesh {
                    name: n.name,
                    positions: g.positions,
                    normals: g.normals,
                    uvs: g.uvs,
                    colors: Vec::new(),
                    color: n.color,
                    texture: n.texture.map(|(_, b)| b),
                    normal_texture: n.normal_texture.map(|(_, b)| b),
                    metallic_roughness_texture: None,
                    emissive_factor: if n.emissive_texture.is_some() { [1.0, 1.0, 1.0] } else { [0.0, 0.0, 0.0] },
                    emissive_texture: n.emissive_texture.map(|(_, b)| b),
                    emissive_strength: 1.0,
                    alpha_mode: GltfAlphaMode::Opaque,
                    metallic_factor: 0.0,
                    roughness_factor: 0.6,
                    double_sided: false,
                    alpha: 1.0,
                    skin,
                });
            }
            if out.is_empty() {
                Err("ZIP FBX contains no triangle geometry".into())
            } else {
                Ok(out)
            }
        }
    }
}

/// Parses a glTF 2.0 `.glb` or `.gltf` file into world-transformed meshes.
pub fn parse_gltf(path: &Path, bytes: &[u8]) -> Result<Vec<ImportedMesh>, String> {
    let (mut json, bin_chunk): (serde_json::Value, Option<&[u8]>) =
        if bytes.len() >= 12 && &bytes[0..4] == b"glTF" {
            let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            if version != 2 {
                return Err(format!("Unsupported GLB version {version}"));
            }
            let mut offset = 12usize;
            let mut json_val: Option<serde_json::Value> = None;
            let mut bin_slice: Option<&[u8]> = None;
            while offset + 8 <= bytes.len() {
                let len = u32::from_le_bytes([
                    bytes[offset],
                    bytes[offset + 1],
                    bytes[offset + 2],
                    bytes[offset + 3],
                ]) as usize;
                let kind = u32::from_le_bytes([
                    bytes[offset + 4],
                    bytes[offset + 5],
                    bytes[offset + 6],
                    bytes[offset + 7],
                ]);
                offset += 8;
                let end = offset.checked_add(len).ok_or("GLB chunk length overflow")?;
                if end > bytes.len() {
                    return Err("Truncated GLB chunk".into());
                }
                let data = &bytes[offset..end];
                if kind == 0x4E4F_534A && json_val.is_none() {
                    json_val = Some(
                        serde_json::from_slice(data)
                            .map_err(|e| format!("Invalid GLB JSON chunk: {e}"))?,
                    );
                } else if kind == 0x004E_4942 && bin_slice.is_none() {
                    bin_slice = Some(data);
                }
                offset = end;
            }
            (json_val.ok_or("GLB missing JSON chunk")?, bin_slice)
        } else {
            let v: serde_json::Value =
                serde_json::from_slice(bytes).map_err(|e| format!("Invalid glTF JSON: {e}"))?;
            (v, None)
        };

    // Resolve buffer bytes.
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut buffers: Vec<Vec<u8>> = Vec::new();
    if let Some(arr) = json.get("buffers").and_then(|v| v.as_array()) {
        for (i, buf) in arr.iter().enumerate() {
            if let Some(uri) = buf.get("uri").and_then(|u| u.as_str()) {
                if let Some(rest) = strip_data_uri_prefix(uri) {
                    buffers.push(decode_data_uri(rest)?);
                } else {
                    let buf_path = safe_gltf_uri_path(base_dir, uri)?;
                    let data = std::fs::read(&buf_path)
                        .map_err(|e| format!("Could not read glTF buffer {uri}: {e}"))?;
                    buffers.push(data);
                }
            } else if i == 0 {
                buffers.push(bin_chunk.map(|b| b.to_vec()).unwrap_or_default());
            } else {
                buffers.push(Vec::new());
            }
        }
    } else if let Some(b) = bin_chunk {
        buffers.push(b.to_vec());
    }

    // Decode EXT_meshopt_compression / KHR_meshopt_compression bufferViews in place.
    decode_meshopt_buffer_views(&mut json, &mut buffers)?;

    let nodes = json
        .get("nodes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let meshes = json
        .get("meshes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let materials = json
        .get("materials")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    // Determine root node indices from the active scene (or nodes without parents).
    let mut roots: Vec<usize> = Vec::new();
    let scene_idx = json.get("scene").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    if let Some(scene_nodes) = json
        .get("scenes")
        .and_then(|v| v.as_array())
        .and_then(|s| s.get(scene_idx))
        .and_then(|s| s.get("nodes"))
        .and_then(|n| n.as_array())
    {
        for n in scene_nodes {
            if let Some(idx) = n.as_u64() {
                roots.push(idx as usize);
            }
        }
    }
    if roots.is_empty() && !nodes.is_empty() {
        let mut children_set: HashSet<usize> = HashSet::new();
        for node in &nodes {
            if let Some(kids) = node.get("children").and_then(|c| c.as_array()) {
                for k in kids {
                    if let Some(idx) = k.as_u64() {
                        children_set.insert(idx as usize);
                    }
                }
            }
        }
        for i in 0..nodes.len() {
            if !children_set.contains(&i) {
                roots.push(i);
            }
        }
    }

    // Build node parent map for skin bone hierarchy resolution.
    let mut node_parents: HashMap<usize, usize> = HashMap::new();
    for (pi, node) in nodes.iter().enumerate() {
        if let Some(kids) = node.get("children").and_then(|c| c.as_array()) {
            for k in kids {
                if let Some(ki) = k.as_u64() {
                    node_parents.entry(ki as usize).or_insert(pi);
                }
            }
        }
    }

    // Compute world transforms for active-scene reachable nodes (with cycle guard).
    let mut world_xforms: HashMap<usize, Mat4> = HashMap::new();
    let mut active_order: Vec<usize> = Vec::new();
    let mut visited: Vec<bool> = vec![false; nodes.len()];
    let mut stack: Vec<(usize, Mat4)> = roots.into_iter().rev().map(|r| (r, Mat4::IDENTITY)).collect();
    while let Some((idx, parent_xf)) = stack.pop() {
        let Some(node) = nodes.get(idx) else { continue };
        if visited[idx] {
            continue;
        }
        visited[idx] = true;
        active_order.push(idx);
        let local = node_local_mat4(node);
        let world = parent_xf * local;
        world_xforms.insert(idx, world);
        if let Some(kids) = node.get("children").and_then(|c| c.as_array()) {
            for k in kids.iter().rev() {
                if let Some(ki) = k.as_u64() {
                    let ki = ki as usize;
                    if ki < nodes.len() && !visited[ki] {
                        stack.push((ki, world));
                    }
                }
            }
        }
    }

    // Parse glTF `skins` (`joints`, `inverseBindMatrices`, `skeleton`).
    let skins = json
        .get("skins")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut parsed_skins: Vec<ParsedGltfSkin> = skins
        .iter()
        .map(|s| parse_gltf_skin_bones(&json, &buffers, s, &nodes, &node_parents, &world_xforms))
        .collect();

    // Aggregate skinned vertices across ALL meshes sharing each skin so sub-meshes with
    // fewer than 4 weighted joints (e.g. separate eye, face, or hair meshes) inherit the
    // exact same permuted IBM scale fix as the main body mesh.
    if !parsed_skins.is_empty() && !nodes.is_empty() {
        let mut skin_pos: Vec<Vec<Vec3>> = vec![Vec::new(); parsed_skins.len()];
        let mut skin_jts: Vec<Vec<[u16; 4]>> = vec![Vec::new(); parsed_skins.len()];
        let mut skin_wts: Vec<Vec<[f32; 4]>> = vec![Vec::new(); parsed_skins.len()];
        for &ni in &active_order {
            let Some(node) = nodes.get(ni) else { continue };
            let Some(mesh_idx) = node.get("mesh").and_then(|v| v.as_u64()).map(|v| v as usize) else { continue };
            let Some(skin_idx) = node.get("skin").and_then(|v| v.as_u64()).map(|v| v as usize) else { continue };
            if skin_idx >= parsed_skins.len() || parsed_skins[skin_idx].ibms.len() < 4 { continue; }
            let Some(mesh) = meshes.get(mesh_idx) else { continue };
            let Some(prims) = mesh.get("primitives").and_then(|v| v.as_array()) else { continue };
            for prim in prims {
                let Some(attrs) = prim.get("attributes").and_then(|v| v.as_object()) else { continue };
                let Some(pos_acc) = attrs.get("POSITION").and_then(|v| v.as_u64()).map(|v| v as usize) else { continue };
                let Some(j_acc) = attrs.get("JOINTS_0").and_then(|v| v.as_u64()).map(|v| v as usize) else { continue };
                let Some(w_acc) = attrs.get("WEIGHTS_0").and_then(|v| v.as_u64()).map(|v| v as usize) else { continue };
                if let (Ok(rp), Ok(rj), Ok(rw)) = (
                    read_vec3_accessor(&json, &buffers, pos_acc),
                    read_joints_accessor(&json, &buffers, j_acc),
                    read_weights_accessor(&json, &buffers, w_acc),
                ) {
                    if rp.len() == rj.len() && rp.len() == rw.len() {
                        skin_pos[skin_idx].extend_from_slice(&rp);
                        skin_jts[skin_idx].extend_from_slice(&rj);
                        skin_wts[skin_idx].extend_from_slice(&rw);
                    }
                }
            }
        }
        for (si, skin_ref) in parsed_skins.iter_mut().enumerate() {
            if !skin_pos[si].is_empty() {
                skin_ref.ibm_scale_fix = detect_permuted_ibm_scale_fix(
                    &skin_pos[si],
                    &skin_jts[si],
                    &skin_wts[si],
                    skin_ref,
                    &nodes,
                    &node_parents,
                    &world_xforms,
                );
            }
        }
    }

    let mut out = Vec::new();
    if nodes.is_empty() {
        // Fallback: load meshes directly if there are no nodes.
        for (mi, mesh) in meshes.iter().enumerate() {
            let name = mesh
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("Mesh")
                .to_string();
            extract_gltf_mesh(
                &json,
                &buffers,
                base_dir,
                mesh,
                &materials,
                &nodes,
                &node_parents,
                &world_xforms,
                &name,
                mi,
                Mat4::IDENTITY,
                None,
                None,
                &mut out,
            )?;
        }
    } else {
        for ni in active_order {
            let Some(node) = nodes.get(ni) else { continue };
            let Some(mesh_idx) = node.get("mesh").and_then(|v| v.as_u64()).map(|v| v as usize) else {
                continue;
            };
            let Some(mesh) = meshes.get(mesh_idx) else { continue };
            let parsed_skin = node
                .get("skin")
                .and_then(|v| v.as_u64())
                .and_then(|si| parsed_skins.get(si as usize))
                .filter(|s| !s.bones.is_empty());
            let rigid_attach = if parsed_skin.is_none() {
                find_rigid_joint_attachment(ni, &node_parents, &parsed_skins)
            } else {
                None
            };
            let world = world_xforms.get(&ni).copied().unwrap_or(Mat4::IDENTITY);
            let name = node
                .get("name")
                .and_then(|v| v.as_str())
                .or_else(|| mesh.get("name").and_then(|v| v.as_str()))
                .unwrap_or("Mesh")
                .to_string();

            // Support EXT_mesh_gpu_instancing (TRANSLATION, ROTATION, SCALE).
            if let Some(inst_attrs) = node
                .get("extensions")
                .and_then(|e| e.get("EXT_mesh_gpu_instancing"))
                .and_then(|g| g.get("attributes"))
            {
                let translations = inst_attrs
                    .get("TRANSLATION")
                    .and_then(|v| v.as_u64())
                    .and_then(|acc| read_vec3_accessor(&json, &buffers, acc as usize).ok())
                    .unwrap_or_default();
                let rotations = inst_attrs
                    .get("ROTATION")
                    .and_then(|v| v.as_u64())
                    .and_then(|acc| read_quat_accessor(&json, &buffers, acc as usize).ok())
                    .unwrap_or_default();
                let scales = inst_attrs
                    .get("SCALE")
                    .and_then(|v| v.as_u64())
                    .and_then(|acc| read_vec3_accessor(&json, &buffers, acc as usize).ok())
                    .unwrap_or_default();
                let inst_count = translations.len().max(rotations.len()).max(scales.len());
                if inst_count > 0 {
                    for k in 0..inst_count {
                        let t = translations.get(k).copied().unwrap_or(Vec3::ZERO);
                        let r = rotations.get(k).copied().unwrap_or(Quat::IDENTITY);
                        let s = scales.get(k).copied().unwrap_or(Vec3::ONE);
                        let inst_world = world * Mat4::from_scale_rotation_translation(s, r, t);
                        let inst_name = if inst_count > 1 {
                            format!("{name}_{k}")
                        } else {
                            name.clone()
                        };
                        extract_gltf_mesh(
                            &json,
                            &buffers,
                            base_dir,
                            mesh,
                            &materials,
                            &nodes,
                            &node_parents,
                            &world_xforms,
                            &inst_name,
                            ni,
                            inst_world,
                            parsed_skin,
                            rigid_attach.as_ref(),
                            &mut out,
                        )?;
                    }
                    continue;
                }
            }

            extract_gltf_mesh(
                &json,
                &buffers,
                base_dir,
                mesh,
                &materials,
                &nodes,
                &node_parents,
                &world_xforms,
                &name,
                ni,
                world,
                parsed_skin,
                rigid_attach.as_ref(),
                &mut out,
            )?;
        }
    }

    if out.is_empty() {
        return Err("glTF file contains no triangle meshes".into());
    }
    Ok(out)
}

fn finite_f32(v: &serde_json::Value, default: f32) -> f32 {
    let f = v.as_f64().map(|x| x as f32).unwrap_or(default);
    if f.is_finite() { f } else { default }
}

fn node_local_mat4(node: &serde_json::Value) -> Mat4 {
    if let Some(m) = node.get("matrix").and_then(|v| v.as_array()) {
        if m.len() == 16 {
            let mut cols = [0.0f32; 16];
            for (i, v) in m.iter().enumerate() {
                cols[i] = finite_f32(v, if i % 5 == 0 { 1.0 } else { 0.0 });
            }
            return Mat4::from_cols_array(&cols);
        }
    }
    let t = node
        .get("translation")
        .and_then(|v| v.as_array())
        .filter(|a| a.len() == 3)
        .map(|a| Vec3::new(finite_f32(&a[0], 0.0), finite_f32(&a[1], 0.0), finite_f32(&a[2], 0.0)))
        .unwrap_or(Vec3::ZERO);
    let r = node
        .get("rotation")
        .and_then(|v| v.as_array())
        .filter(|a| a.len() == 4)
        .map(|a| {
            let q = Quat::from_xyzw(
                finite_f32(&a[0], 0.0),
                finite_f32(&a[1], 0.0),
                finite_f32(&a[2], 0.0),
                finite_f32(&a[3], 1.0),
            );
            let len_sq = q.length_squared();
            if len_sq > 1e-12 && len_sq.is_finite() {
                q.normalize()
            } else {
                Quat::IDENTITY
            }
        })
        .unwrap_or(Quat::IDENTITY);
    let s = node
        .get("scale")
        .and_then(|v| v.as_array())
        .filter(|a| a.len() == 3)
        .map(|a| Vec3::new(finite_f32(&a[0], 1.0), finite_f32(&a[1], 1.0), finite_f32(&a[2], 1.0)))
        .unwrap_or(Vec3::ONE);
    Mat4::from_scale_rotation_translation(s, r, t)
}

fn mat4_to_rot_pos(m: Mat4) -> (Mat3, Vec3) {
    let pos = m.w_axis.truncate();
    let mut x = m.x_axis.truncate().normalize_or_zero();
    let mut y = m.y_axis.truncate().normalize_or_zero();
    let mut z = m.z_axis.truncate().normalize_or_zero();
    let rot = if x.length_squared() > 1e-6 && y.length_squared() > 1e-6 && z.length_squared() > 1e-6
    {
        let raw = Mat3::from_cols(x, y, z);
        // Strip improper reflection (e.g. glTF joint scale = [-1, -1, -1]) so
        // Bone.CFrame always holds a proper SO(3) rotation with det = +1.
        if raw.determinant() < 0.0 {
            x = -x;
            y = -y;
            z = -z;
        }
        // Gram-Schmidt orthonormalization removes minor shear from non-uniform parent scale.
        let y_ortho = (y - x * x.dot(y)).normalize_or_zero();
        let z_ortho = x.cross(y_ortho).normalize_or_zero();
        if y_ortho.length_squared() > 1e-6 && z_ortho.length_squared() > 1e-6 {
            Mat3::from_cols(x, y_ortho, z_ortho)
        } else {
            Mat3::from_cols(x, y, z)
        }
    } else {
        Mat3::IDENTITY
    };
    (rot, if pos.is_finite() { pos } else { Vec3::ZERO })
}

struct ParsedGltfSkin {
    bones: Vec<ImportedBone>,
    /// Per-joint rest-pose skinning matrices (`world_xform[joint] * ibm[joint]`)
    /// that map raw mesh vertices into glTF world space at rest pose.
    rest_skin_mats: Vec<Mat4>,
    /// Per-joint inverse bind matrices (aligned with `0..orig_joint_count`).
    ibms: Vec<Mat4>,
    joint_to_bone: HashMap<usize, usize>,
    orig_joint_count: usize,
    /// Shared per-skin IBM non-uniform scale permutation fix aggregated across all
    /// meshes referencing this skin so 1-joint sub-meshes (eyes, hair, face) stay
    /// aligned with the full-body mesh.
    ibm_scale_fix: Option<Mat4>,
}

impl ParsedGltfSkin {
    fn empty() -> Self {
        Self {
            bones: Vec::new(),
            rest_skin_mats: Vec::new(),
            ibms: Vec::new(),
            joint_to_bone: HashMap::new(),
            orig_joint_count: 0,
            ibm_scale_fix: None,
        }
    }
}

struct RigidJointAttachment {
    bones: Vec<ImportedBone>,
    target_bone: u16,
}

fn find_rigid_joint_attachment(
    node_idx: usize,
    node_parents: &HashMap<usize, usize>,
    parsed_skins: &[ParsedGltfSkin],
) -> Option<RigidJointAttachment> {
    if parsed_skins.is_empty() {
        return None;
    }
    let mut cur = Some(node_idx);
    let mut guard = 0usize;
    while let Some(ni) = cur {
        guard += 1;
        if guard > 256 {
            break;
        }
        for skin in parsed_skins {
            if let Some(&bi) = skin.joint_to_bone.get(&ni) {
                if bi < skin.orig_joint_count && bi < skin.bones.len() {
                    let mut chain_indices = Vec::new();
                    let mut bcur = Some(bi);
                    let mut bguard = 0usize;
                    while let Some(b) = bcur {
                        bguard += 1;
                        if bguard > 256 || chain_indices.contains(&b) {
                            break;
                        }
                        chain_indices.push(b);
                        bcur = skin.bones[b].parent.filter(|&p| p < skin.bones.len());
                    }
                    chain_indices.reverse();
                    let mut chain_bones = Vec::with_capacity(chain_indices.len());
                    for (new_idx, &orig_idx) in chain_indices.iter().enumerate() {
                        let mut bone = skin.bones[orig_idx].clone();
                        bone.parent = if new_idx == 0 { None } else { Some(new_idx - 1) };
                        if new_idx == 0 {
                            bone.local_rot = bone.rot;
                            bone.local_pos = bone.pos;
                        }
                        chain_bones.push(bone);
                    }
                    let target_bone = (chain_bones.len() - 1) as u16;
                    return Some(RigidJointAttachment {
                        bones: chain_bones,
                        target_bone,
                    });
                }
            }
        }
        cur = node_parents.get(&ni).copied();
    }
    None
}

fn parse_gltf_skin_bones(
    json: &serde_json::Value,
    buffers: &[Vec<u8>],
    skin: &serde_json::Value,
    nodes: &[serde_json::Value],
    node_parents: &HashMap<usize, usize>,
    world_xforms: &HashMap<usize, Mat4>,
) -> ParsedGltfSkin {
    let Some(joints_arr) = skin.get("joints").and_then(|v| v.as_array()) else {
        return ParsedGltfSkin::empty();
    };
    let joints: Vec<usize> = joints_arr
        .iter()
        .filter_map(|v| v.as_u64().map(|x| x as usize))
        .collect();
    if joints.is_empty() {
        return ParsedGltfSkin::empty();
    }
    let skeleton_root = skin
        .get("skeleton")
        .and_then(|v| v.as_u64())
        .map(|x| x as usize)
        .filter(|&sr| sr < nodes.len());

    let ibms: Option<Vec<Mat4>> = skin
        .get("inverseBindMatrices")
        .and_then(|v| v.as_u64())
        .and_then(|acc| read_mat4_accessor(json, buffers, acc as usize).ok());

    // Preserve original skin.joints at indices 0..orig_joint_count so vertex JOINTS_0
    // indices stay valid, and append skeleton_root + any unweighted intermediate ancestors.
    let orig_joint_count = joints.len();
    let mut bone_nodes: Vec<usize> = joints;
    let mut joint_to_bone: HashMap<usize, usize> = bone_nodes
        .iter()
        .enumerate()
        .map(|(bi, &ni)| (ni, bi))
        .collect();

    if let Some(skel_root) = skeleton_root {
        if !joint_to_bone.contains_key(&skel_root) {
            let idx = bone_nodes.len();
            bone_nodes.push(skel_root);
            joint_to_bone.insert(skel_root, idx);
        }
        for j_i in 0..orig_joint_count {
            let mut chain = Vec::new();
            let mut cur = bone_nodes[j_i];
            let mut guard = 0;
            let mut reached_root = cur == skel_root;
            while !reached_root {
                let Some(&p_node) = node_parents.get(&cur) else {
                    break;
                };
                guard += 1;
                if guard > 256 {
                    break;
                }
                if p_node == skel_root {
                    reached_root = true;
                    break;
                }
                chain.push(p_node);
                cur = p_node;
            }
            if reached_root {
                for anc in chain.into_iter().rev() {
                    if anc < nodes.len() && !joint_to_bone.contains_key(&anc) {
                        let idx = bone_nodes.len();
                        bone_nodes.push(anc);
                        joint_to_bone.insert(anc, idx);
                    }
                }
            }
        }
    }

    // Evaluate all bones in glTF world rest space so weighted joints, unweighted
    // skeleton ancestors, and rigid bone-child props share one consistent space.
    // Per glTF 2.0 spec, skinned vertices transform into world rest space via
    // `world_xform[joint] * inverseBindMatrix[joint]`.
    let mut world_rots: Vec<Mat3> = Vec::with_capacity(bone_nodes.len());
    let mut world_poss: Vec<Vec3> = Vec::with_capacity(bone_nodes.len());
    let mut rest_skin_mats: Vec<Mat4> = Vec::with_capacity(orig_joint_count);
    let mut ibm_list: Vec<Mat4> = Vec::with_capacity(orig_joint_count);
    for (bi, &ni) in bone_nodes.iter().enumerate() {
        let world_m = world_xforms.get(&ni).copied().unwrap_or(Mat4::IDENTITY);
        let (rot, pos) = mat4_to_rot_pos(world_m);
        world_rots.push(rot);
        world_poss.push(pos);
        if bi < orig_joint_count {
            let ibm = ibms
                .as_ref()
                .and_then(|arr| arr.get(bi).copied())
                .filter(|m| m.is_finite())
                .unwrap_or(Mat4::IDENTITY);
            let m = world_m * ibm;
            rest_skin_mats.push(if m.is_finite() { m } else { Mat4::IDENTITY });
            ibm_list.push(ibm);
        }
    }

    let mut bones = Vec::with_capacity(bone_nodes.len());
    for (bi, &ni) in bone_nodes.iter().enumerate() {
        let name = nodes
            .get(ni)
            .and_then(|n| n.get("name"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("Bone_{bi}"));

        // Walk up node parents to find the nearest ancestor joint in this skin.
        let mut parent_bone = None;
        let mut cur = ni;
        let mut guard = 0;
        while let Some(&p_node) = node_parents.get(&cur) {
            guard += 1;
            if guard > 256 {
                break;
            }
            if let Some(&p_bi) = joint_to_bone.get(&p_node) {
                if p_bi != bi {
                    parent_bone = Some(p_bi);
                    break;
                }
            }
            cur = p_node;
        }

        let rot = world_rots[bi];
        let pos = world_poss[bi];
        // Compute exact rigid-body relative transforms so Roblox `Bone.CFrame`
        // hierarchy composition reproduces `(rot, pos)` at rest pose with zero
        // scale drift (even when glTF armature nodes carry non-unit scales).
        let (local_rot, local_pos) = match parent_bone {
            Some(pi) => {
                let p_rot_t = world_rots[pi].transpose();
                (p_rot_t * rot, p_rot_t * (pos - world_poss[pi]))
            }
            None => (rot, pos),
        };
        bones.push(ImportedBone {
            name,
            parent: parent_bone,
            rot,
            pos,
            local_rot,
            local_pos,
        });
    }
    ParsedGltfSkin {
        bones,
        rest_skin_mats,
        ibms: ibm_list,
        joint_to_bone,
        orig_joint_count,
        ibm_scale_fix: None,
    }
}

/// Detects and repairs glTF files exported with a permuted non-uniform scale in
/// `inverseBindMatrices` relative to the mesh's `POSITION` vertices (a known
/// FBX-to-glTF conversion artifact when a skinned mesh node has both a 90° axis
/// rotation and non-uniform scale, e.g. `[0.785, 0.710, 1.222]`).
///
/// Returns `Some(fix_mat)` mapping `v_raw -> k * v_raw + t` only when:
/// 1. Weighted joints share a consistent orthogonal non-uniform scale `S_ibm`
///    (`max/min > 1.08`).
/// 2. Under the identity mapping (`t = 0`), weighted vertex clusters deviate
///    grossly from `ibm.inverse()` bind-pose joint positions (`> 15%` of
///    skeleton diagonal).
/// 3. A non-identity axis permutation `S_mesh = perm(S_ibm)` reduces the
///    metric-normalized bind-pose RMS error by more than 60% vs raw identity
///    and more than 50% vs translation-only identity.
fn detect_permuted_ibm_scale_fix(
    raw_pos: &[Vec3],
    joints: &[[u16; 4]],
    weights: &[[f32; 4]],
    skin_ref: &ParsedGltfSkin,
    nodes: &[serde_json::Value],
    node_parents: &HashMap<usize, usize>,
    world_xforms: &HashMap<usize, Mat4>,
) -> Option<Mat4> {
    let ibms = &skin_ref.ibms;
    if raw_pos.is_empty() || joints.len() != raw_pos.len() || weights.len() != raw_pos.len() || ibms.len() < 4 {
        return None;
    }
    let n_joints = ibms.len();
    let mut sum_pos = vec![Vec3::ZERO; n_joints];
    let mut counts = vec![0u32; n_joints];
    for vi in 0..raw_pos.len() {
        let p = raw_pos[vi];
        if !p.is_finite() {
            continue;
        }
        let j = joints[vi];
        let w = weights[vi];
        // Pick primary influencing joint with weight > 0.5.
        let mut best_k = 0usize;
        for k in 1..4 {
            if w[k] > w[best_k] {
                best_k = k;
            }
        }
        let bw = w[best_k];
        let ji = j[best_k] as usize;
        if bw.is_finite() && bw > 0.5 && ji < n_joints {
            sum_pos[ji] += p;
            counts[ji] += 1;
        }
    }

    let mut samples: Vec<(Vec3, Vec3)> = Vec::new();
    let mut weighted_jis: Vec<usize> = Vec::new();
    let mut scale_samples: Vec<Vec3> = Vec::new();
    for ji in 0..n_joints {
        if counts[ji] == 0 {
            continue;
        }
        let ibm = ibms[ji];
        if !ibm.is_finite() || ibm.determinant().abs() < 1e-12 {
            continue;
        }
        let c0 = ibm.x_axis.truncate();
        let c1 = ibm.y_axis.truncate();
        let c2 = ibm.z_axis.truncate();
        let s = Vec3::new(c0.length(), c1.length(), c2.length());
        if !s.is_finite() || s.min_element() < 1e-6 {
            continue;
        }
        // Require nearly orthogonal columns (axis-aligned scale in mesh space).
        let n0 = c0 / s.x;
        let n1 = c1 / s.y;
        let n2 = c2 / s.z;
        if n0.dot(n1).abs() > 0.05 || n0.dot(n2).abs() > 0.05 || n1.dot(n2).abs() > 0.05 {
            continue;
        }
        let ibm_inv = ibm.inverse();
        if !ibm_inv.is_finite() {
            continue;
        }
        let p_vert = sum_pos[ji] / (counts[ji] as f32);
        let p_bone = ibm_inv.w_axis.truncate();
        if p_vert.is_finite() && p_bone.is_finite() {
            samples.push((p_vert, p_bone));
            weighted_jis.push(ji);
            scale_samples.push(s);
        }
    }

    if samples.len() < 4 {
        return None;
    }

    // Compute median per-axis scale across weighted joints.
    let mut xs: Vec<f32> = scale_samples.iter().map(|s| s.x).collect();
    let mut ys: Vec<f32> = scale_samples.iter().map(|s| s.y).collect();
    let mut zs: Vec<f32> = scale_samples.iter().map(|s| s.z).collect();
    xs.sort_by(|a, b| a.total_cmp(b));
    ys.sort_by(|a, b| a.total_cmp(b));
    zs.sort_by(|a, b| a.total_cmp(b));
    let mid = scale_samples.len() / 2;
    let s_ibm = Vec3::new(xs[mid], ys[mid], zs[mid]);

    // Must be genuinely non-uniform and consistent across weighted joints.
    if s_ibm.max_element() / s_ibm.min_element() <= 1.08 {
        return None;
    }
    let consistent = scale_samples.iter().filter(|s| {
        ((s.x - s_ibm.x).abs() / s_ibm.x) < 0.05
            && ((s.y - s_ibm.y).abs() / s_ibm.y) < 0.05
            && ((s.z - s_ibm.z).abs() / s_ibm.z) < 0.05
    }).count();
    if consistent * 2 < scale_samples.len() {
        return None;
    }

    // Compute skeleton bounding-box diagonal in true bone units (`s_ibm * p_bone`).
    let mut bmin = Vec3::splat(f32::MAX);
    let mut bmax = Vec3::splat(f32::MIN);
    for &(_, pb) in &samples {
        let sb = pb * s_ibm;
        bmin = bmin.min(sb);
        bmax = bmax.max(sb);
    }
    let skel_diag = (bmax - bmin).length();
    if !skel_diag.is_finite() || skel_diag < 1e-4 {
        return None;
    }

    let n = samples.len() as f32;
    let rms_with = |k: Vec3, t: Vec3| -> f32 {
        let sum_sq: f32 = samples
            .iter()
            .map(|&(pv, pb)| ((pv * k + t - pb) * s_ibm).length_squared())
            .sum();
        (sum_sq / n).sqrt()
    };

    let err_raw_id = rms_with(Vec3::ONE, Vec3::ZERO);
    if err_raw_id <= 0.15 * skel_diag {
        return None;
    }

    let t_id: Vec3 = samples.iter().map(|&(pv, pb)| pb - pv).sum::<Vec3>() / n;
    let err_id_t = rms_with(Vec3::ONE, t_id);
    let s_arr = [s_ibm.x, s_ibm.y, s_ibm.z];

    // Pass 1 (exact scene-graph recovery): if a non-joint-descendant node in the glTF
    // hierarchy carries the matching non-uniform scale and a 90° axis-permutation rotation,
    // use its exact permutation and world-space pivot mapped back through the shallowest
    // weighted joint's rest skin matrix (`world_xform[root_joint] * ibm[root_joint]`).
    let bone_depth = |ji: usize| -> usize {
        let mut d = 0usize;
        let mut cur = skin_ref.bones.get(ji).and_then(|b| b.parent);
        while let Some(p) = cur {
            d += 1;
            if d > 256 {
                break;
            }
            cur = skin_ref.bones.get(p).and_then(|b| b.parent);
        }
        d
    };
    let root_ji = weighted_jis.iter().copied().min_by_key(|&ji| (bone_depth(ji), ji));
    let m_root_inv = root_ji
        .and_then(|ji| skin_ref.rest_skin_mats.get(ji).copied())
        .filter(|m| m.is_finite() && m.determinant().abs() > 1e-18)
        .map(|m| m.inverse())
        .filter(|m| m.is_finite());

    if let Some(m_root_inv) = m_root_inv {
        let is_under_skin_joint = |ni: usize| -> bool {
            let mut cur = Some(ni);
            let mut guard = 0usize;
            while let Some(idx) = cur {
                if skin_ref.joint_to_bone.contains_key(&idx) {
                    return true;
                }
                guard += 1;
                if guard > 256 {
                    break;
                }
                cur = node_parents.get(&idx).copied();
            }
            false
        };
        let scale_matches = |a: Vec3, b: Vec3| -> bool {
            ((a.x - b.x).abs() / b.x.max(1e-6)) < 0.02
                && ((a.y - b.y).abs() / b.y.max(1e-6)) < 0.02
                && ((a.z - b.z).abs() / b.z.max(1e-6)) < 0.02
        };

        let mut best_node_fix: Option<(f32, Vec3, Vec3)> = None;
        for (ni, node) in nodes.iter().enumerate() {
            if is_under_skin_joint(ni) {
                continue;
            }
            let local_m = node_local_mat4(node);
            if !local_m.is_finite() {
                continue;
            }
            let (s_node, q_node, _) = local_m.to_scale_rotation_translation();
            let s_abs = s_node.abs();
            if !s_abs.is_finite() || s_abs.min_element() < 1e-6 {
                continue;
            }
            let r_mat = Mat3::from_quat(q_node);
            let cols = [r_mat.x_axis, r_mat.y_axis, r_mat.z_axis];
            let mut perm = [0usize; 3];
            let mut valid_perm = true;
            for c in 0..3 {
                let a = [cols[c].x.abs(), cols[c].y.abs(), cols[c].z.abs()];
                let mut best_r = 0usize;
                if a[1] > a[best_r] { best_r = 1; }
                if a[2] > a[best_r] { best_r = 2; }
                if a[best_r] < 0.98 {
                    valid_perm = false;
                    break;
                }
                perm[c] = best_r;
            }
            if !valid_perm
                || perm[0] == perm[1]
                || perm[0] == perm[2]
                || perm[1] == perm[2]
                || perm == [0, 1, 2]
            {
                continue;
            }
            let Some(&w_node) = world_xforms.get(&ni) else { continue };
            let p0 = w_node.w_axis.truncate();
            if !p0.is_finite() {
                continue;
            }
            let origin_in_mesh = m_root_inv.transform_point3(p0);
            if !origin_in_mesh.is_finite() {
                continue;
            }

            let mut inv_perm = [0usize; 3];
            for c in 0..3 {
                inv_perm[perm[c]] = c;
            }
            let candidates = if inv_perm == perm {
                vec![perm]
            } else {
                vec![perm, inv_perm]
            };
            for cand in candidates {
                let s_mesh = Vec3::new(s_arr[cand[0]], s_arr[cand[1]], s_arr[cand[2]]);
                if !scale_matches(s_abs, s_ibm) && !scale_matches(s_abs, s_mesh) {
                    continue;
                }
                let k = s_mesh / s_ibm;
                let t_piv = origin_in_mesh * (Vec3::ONE - k);
                let err = rms_with(k, t_piv);
                if err < 0.40 * err_raw_id
                    && err < 0.50 * err_id_t
                    && best_node_fix.is_none_or(|(be, _, _)| err < be)
                {
                    best_node_fix = Some((err, k, t_piv));
                }
            }
        }
        if let Some((_, k_best, t_best)) = best_node_fix {
            return Some(Mat4::from_scale_rotation_translation(k_best, Quat::IDENTITY, t_best));
        }
    }

    // Pass 2 (fallback when source transform node was stripped): score 2-cycles (single
    // 90° axis swaps) and 3-cycles fairly with full translation, and only prefer a 3-cycle
    // over a 2-cycle when it improves RMS by >15% (preventing noise shrinkage on a thin
    // axis from spuriously selecting a 3-cycle).
    let two_cycles: [[usize; 3]; 3] = [
        [0, 2, 1],
        [1, 0, 2],
        [2, 1, 0],
    ];
    let three_cycles: [[usize; 3]; 2] = [
        [1, 2, 0],
        [2, 0, 1],
    ];
    let eval_perm = |perm: [usize; 3]| -> (f32, Vec3, Vec3) {
        let s_mesh = Vec3::new(s_arr[perm[0]], s_arr[perm[1]], s_arr[perm[2]]);
        let k = s_mesh / s_ibm;
        let t_full: Vec3 = samples.iter().map(|&(pv, pb)| pb - pv * k).sum::<Vec3>() / n;
        let err_full = rms_with(k, t_full);
        (err_full, k, t_full)
    };
    let best_2 = two_cycles
        .into_iter()
        .map(eval_perm)
        .min_by(|a, b| a.0.total_cmp(&b.0))?;
    let best_3 = three_cycles
        .into_iter()
        .map(eval_perm)
        .min_by(|a, b| a.0.total_cmp(&b.0))?;

    let (_, k_best, mut t_best) = if best_3.0 < 0.85 * best_2.0 {
        best_3
    } else {
        best_2
    };
    if (k_best.x - 1.0).abs() < 1e-4 { t_best.x = 0.0; }
    if (k_best.y - 1.0).abs() < 1e-4 { t_best.y = 0.0; }
    if (k_best.z - 1.0).abs() < 1e-4 { t_best.z = 0.0; }
    let err_best = rms_with(k_best, t_best);
    if err_best < 0.40 * err_raw_id && err_best < 0.50 * err_id_t {
        Some(Mat4::from_scale_rotation_translation(k_best, Quat::IDENTITY, t_best))
    } else {
        None
    }
}

struct DecodedDracoPrimitive {
    positions: Vec<Vec3>,
    normals: Option<Vec<Vec3>>,
    uvs: Option<Vec<Vec2>>,
    colors: Option<Vec<[f32; 4]>>,
    joints: Option<Vec<[u16; 4]>>,
    weights: Option<Vec<[f32; 4]>>,
    indices: Vec<u32>,
}

fn draco_norm_scale(dt: draco_core::draco_types::DataType) -> f32 {
    use draco_core::draco_types::DataType as T;
    match dt {
        T::Uint8 => 1.0 / 255.0,
        T::Uint16 => 1.0 / 65535.0,
        T::Int8 => 1.0 / 127.0,
        T::Int16 => 1.0 / 32767.0,
        _ => 1.0,
    }
}

fn decode_draco_primitive(
    json: &serde_json::Value,
    buffers: &[Vec<u8>],
    draco_ext: &serde_json::Value,
    uv_attr: &str,
) -> Result<DecodedDracoPrimitive, String> {
    let bv_idx = draco_ext
        .get("bufferView")
        .and_then(|v| v.as_u64())
        .ok_or("KHR_draco_mesh_compression missing bufferView")? as usize;
    let bv = json
        .get("bufferViews")
        .and_then(|v| v.as_array())
        .and_then(|a| a.get(bv_idx))
        .ok_or_else(|| format!("KHR_draco_mesh_compression missing bufferView {bv_idx}"))?;
    let buf_idx = bv.get("buffer").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let buf = buffers
        .get(buf_idx)
        .ok_or_else(|| format!("KHR_draco_mesh_compression missing buffer {buf_idx}"))?;
    let offset = bv.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let len = bv
        .get("byteLength")
        .and_then(|v| v.as_u64())
        .ok_or("KHR_draco_mesh_compression bufferView missing byteLength")? as usize;
    let end = offset
        .checked_add(len)
        .filter(|&e| e <= buf.len())
        .ok_or("KHR_draco_mesh_compression bufferView out of bounds")?;

    let mut dec_buf = draco_core::decoder_buffer::DecoderBuffer::new(&buf[offset..end]);
    let mut dmesh = draco_core::mesh::Mesh::new();
    draco_core::mesh_decoder::MeshDecoder::new()
        .decode(&mut dec_buf, &mut dmesh)
        .map_err(|e| format!("KHR_draco_mesh_compression decode failed: {e:?}"))?;

    let n = dmesh.num_points();
    let d_attrs = draco_ext
        .get("attributes")
        .and_then(|v| v.as_object())
        .ok_or("KHR_draco_mesh_compression missing attributes map")?;

    let find_attr = |name: &str| {
        d_attrs
            .get(name)
            .and_then(|v| v.as_u64())
            .and_then(|uid| dmesh.attribute_by_unique_id(uid as u32))
    };

    let pos_attr = find_attr("POSITION")
        .ok_or("KHR_draco_mesh_compression missing POSITION attribute")?;
    let pos_scale = if pos_attr.normalized() {
        draco_norm_scale(pos_attr.data_type())
    } else {
        1.0
    };
    let pos_raw = pos_attr.read_f32s(n, 3);
    let positions: Vec<Vec3> = (0..n)
        .map(|i| {
            Vec3::new(
                pos_raw[i * 3] * pos_scale,
                pos_raw[i * 3 + 1] * pos_scale,
                pos_raw[i * 3 + 2] * pos_scale,
            )
        })
        .collect();

    let normals = find_attr("NORMAL").map(|a| {
        let scale = if a.normalized() {
            draco_norm_scale(a.data_type())
        } else {
            1.0
        };
        let raw = a.read_f32s(n, 3);
        (0..n)
            .map(|i| {
                Vec3::new(
                    raw[i * 3] * scale,
                    raw[i * 3 + 1] * scale,
                    raw[i * 3 + 2] * scale,
                )
            })
            .collect()
    });

    let uvs = find_attr(uv_attr)
        .or_else(|| find_attr("TEXCOORD_0"))
        .map(|a| {
            let scale = if a.normalized() { draco_norm_scale(a.data_type()) } else { 1.0 };
            let raw = a.read_f32s(n, 2);
            (0..n)
                .map(|i| Vec2::new(raw[i * 2] * scale, raw[i * 2 + 1] * scale))
                .collect()
        });

    let colors = find_attr("COLOR_0").map(|a| {
        let comps = (a.num_components() as usize).clamp(3, 4);
        let scale = draco_norm_scale(a.data_type());
        let raw = a.read_f32s(n, comps);
        (0..n)
            .map(|i| {
                let r = (raw[i * comps] * scale).clamp(0.0, 1.0);
                let g = (raw[i * comps + 1] * scale).clamp(0.0, 1.0);
                let b = (raw[i * comps + 2] * scale).clamp(0.0, 1.0);
                let al = if comps == 4 {
                    (raw[i * comps + 3] * scale).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                [r, g, b, al]
            })
            .collect()
    });

    let joints = find_attr("JOINTS_0").map(|a| {
        let raw = a.read_f32s(n, 4);
        (0..n)
            .map(|i| {
                [
                    raw[i * 4].max(0.0) as u16,
                    raw[i * 4 + 1].max(0.0) as u16,
                    raw[i * 4 + 2].max(0.0) as u16,
                    raw[i * 4 + 3].max(0.0) as u16,
                ]
            })
            .collect()
    });

    let weights = find_attr("WEIGHTS_0").map(|a| {
        let scale = draco_norm_scale(a.data_type());
        let raw = a.read_f32s(n, 4);
        (0..n)
            .map(|i| {
                [
                    (raw[i * 4] * scale).max(0.0),
                    (raw[i * 4 + 1] * scale).max(0.0),
                    (raw[i * 4 + 2] * scale).max(0.0),
                    (raw[i * 4 + 3] * scale).max(0.0),
                ]
            })
            .collect()
    });

    let mut indices = Vec::with_capacity(dmesh.num_faces() * 3);
    for f in 0..dmesh.num_faces() {
        let face = dmesh.face(draco_core::geometry_indices::FaceIndex(f as u32));
        for p in face {
            if (p.0 as usize) >= n {
                return Err("KHR_draco_mesh_compression face index out of range".into());
            }
            indices.push(p.0);
        }
    }

    Ok(DecodedDracoPrimitive {
        positions,
        normals,
        uvs,
        colors,
        joints,
        weights,
        indices,
    })
}

#[allow(clippy::too_many_arguments)]
fn extract_gltf_mesh(
    json: &serde_json::Value,
    buffers: &[Vec<u8>],
    base_dir: &Path,
    mesh: &serde_json::Value,
    materials: &[serde_json::Value],
    nodes: &[serde_json::Value],
    node_parents: &HashMap<usize, usize>,
    world_xforms: &HashMap<usize, Mat4>,
    base_name: &str,
    _idx: usize,
    world: Mat4,
    parsed_skin: Option<&ParsedGltfSkin>,
    rigid_attach: Option<&RigidJointAttachment>,
    out: &mut Vec<ImportedMesh>,
) -> Result<(), String> {
    let Some(prims) = mesh.get("primitives").and_then(|v| v.as_array()) else {
        return Ok(());
    };
    for (pi, prim) in prims.iter().enumerate() {
        let draco_ext = prim
            .get("extensions")
            .and_then(|e| e.get("KHR_draco_mesh_compression"));
        let mode = if draco_ext.is_some() {
            4
        } else {
            prim.get("mode").and_then(|v| v.as_u64()).unwrap_or(4)
        };
        if !matches!(mode, 4 | 5 | 6) {
            continue;
        }

        let mat = prim
            .get("material")
            .and_then(|v| v.as_u64())
            .and_then(|mi| materials.get(mi as usize));
        let base_tex_info = mat.and_then(material_base_texture_info);
        let tex_transform = base_tex_info.and_then(parse_khr_texture_transform);
        let (texture, tex_coord) = match base_tex_info {
            Some(ti) => {
                let tc_override = tex_transform.as_ref().and_then(|t| t.tex_coord);
                match extract_gltf_texture_by_info(json, buffers, base_dir, ti) {
                    Some((bytes, tc)) => (Some(bytes), tc_override.unwrap_or(tc)),
                    None => (
                        None,
                        tc_override.unwrap_or_else(|| {
                            ti.get("texCoord").and_then(|v| v.as_u64()).unwrap_or(0) as usize
                        }),
                    ),
                }
            }
            None => (None, 0),
        };
        let uv_attr = if tex_coord == 0 {
            "TEXCOORD_0".to_string()
        } else {
            format!("TEXCOORD_{tex_coord}")
        };

        let (raw_pos, raw_norm, raw_uv, raw_col, raw_joints, raw_weights, indices) =
            if let Some(d_ext) = draco_ext {
                let d = match decode_draco_primitive(json, buffers, d_ext, &uv_attr) {
                    Ok(v) => v,
                    Err(e) => {
                        log::warn!("Skipping Draco primitive {pi} of '{base_name}': {e}");
                        continue;
                    }
                };
                if d.positions.len() < 3 {
                    continue;
                }
                let n_pts = d.positions.len();
                let attrs = prim.get("attributes");
                let raw_uv = d.uvs.or_else(|| {
                    attrs
                        .and_then(|a| a.get(uv_attr.as_str()).or_else(|| a.get("TEXCOORD_0")))
                        .and_then(|v| v.as_u64())
                        .and_then(|idx| read_vec2_accessor(json, buffers, idx as usize).ok())
                        .filter(|v| v.len() == n_pts)
                });
                let raw_col = d.colors.or_else(|| {
                    attrs
                        .and_then(|a| a.get("COLOR_0"))
                        .and_then(|v| v.as_u64())
                        .and_then(|idx| read_color_accessor(json, buffers, idx as usize).ok())
                        .filter(|v| v.len() == n_pts)
                });
                let raw_joints = d.joints.or_else(|| {
                    attrs
                        .and_then(|a| a.get("JOINTS_0"))
                        .and_then(|v| v.as_u64())
                        .and_then(|idx| read_joints_accessor(json, buffers, idx as usize).ok())
                        .filter(|v| v.len() == n_pts)
                });
                let raw_weights = d.weights.or_else(|| {
                    attrs
                        .and_then(|a| a.get("WEIGHTS_0"))
                        .and_then(|v| v.as_u64())
                        .and_then(|idx| read_weights_accessor(json, buffers, idx as usize).ok())
                        .filter(|v| v.len() == n_pts)
                });
                (
                    d.positions,
                    d.normals,
                    raw_uv,
                    raw_col,
                    raw_joints,
                    raw_weights,
                    d.indices,
                )
            } else {
                let Some(attrs) = prim.get("attributes") else { continue };
                let Some(pos_acc) = attrs.get("POSITION").and_then(|v| v.as_u64()).map(|v| v as usize) else {
                    continue;
                };
                let raw_pos = match read_vec3_accessor(json, buffers, pos_acc) {
                    Ok(v) => v,
                    Err(e) => {
                        log::warn!("Skipping glTF primitive {pi} of '{base_name}' (POSITION): {e}");
                        continue;
                    }
                };
                if raw_pos.len() < 3 {
                    continue;
                }
                let raw_norm = attrs
                    .get("NORMAL")
                    .and_then(|v| v.as_u64())
                    .and_then(|idx| read_vec3_accessor(json, buffers, idx as usize).ok());
                let raw_uv = attrs
                    .get(uv_attr.as_str())
                    .or_else(|| attrs.get("TEXCOORD_0"))
                    .and_then(|v| v.as_u64())
                    .and_then(|idx| read_vec2_accessor(json, buffers, idx as usize).ok());
                let raw_col = attrs
                    .get("COLOR_0")
                    .and_then(|v| v.as_u64())
                    .and_then(|idx| read_color_accessor(json, buffers, idx as usize).ok());
                let raw_joints = attrs
                    .get("JOINTS_0")
                    .and_then(|v| v.as_u64())
                    .and_then(|idx| read_joints_accessor(json, buffers, idx as usize).ok());
                let raw_weights = attrs
                    .get("WEIGHTS_0")
                    .and_then(|v| v.as_u64())
                    .and_then(|idx| read_weights_accessor(json, buffers, idx as usize).ok());
                let indices: Vec<u32> = match prim.get("indices").and_then(|v| v.as_u64()) {
                    Some(idx) => match read_indices_accessor(json, buffers, idx as usize) {
                        Ok(v) => v,
                        Err(e) => {
                            log::warn!("Skipping glTF primitive {pi} of '{base_name}' (indices): {e}");
                            continue;
                        }
                    },
                    None => (0..raw_pos.len() as u32).collect(),
                };
                (raw_pos, raw_norm, raw_uv, raw_col, raw_joints, raw_weights, indices)
            };

        let skin_bones = parsed_skin.map(|s| s.bones.as_slice());
        let is_skinned = parsed_skin.is_some() && raw_joints.is_some() && raw_weights.is_some();
        // Precompute world-space vertex positions (and optional normals) once per
        // vertex: for skinned meshes evaluate glTF 2.0 rest-pose skinning
        // `sum_k w_k * (world_xform[j_k] * ibm[j_k]) * v`; for static and
        // rigid-joint-attached meshes apply the node's world transform.
        let mut world_pos: Vec<Vec3> = Vec::with_capacity(raw_pos.len());
        let mut world_norm: Option<Vec<Vec3>> = raw_norm.as_ref().map(|n| Vec::with_capacity(n.len()));
        let flip_winding = if is_skinned {
            let skin_ref = parsed_skin.unwrap();
            let joints_slice = raw_joints.as_ref().unwrap();
            let weights_slice = raw_weights.as_ref().unwrap();
            let fixed_rest_mats: Option<Vec<Mat4>> = skin_ref
                .ibm_scale_fix
                .or_else(|| {
                    detect_permuted_ibm_scale_fix(
                        &raw_pos,
                        joints_slice,
                        weights_slice,
                        skin_ref,
                        nodes,
                        node_parents,
                        world_xforms,
                    )
                })
                .map(|fix_m| skin_ref.rest_skin_mats.iter().map(|&rm| rm * fix_m).collect());
            let rest_mats: &[Mat4] = fixed_rest_mats
                .as_deref()
                .unwrap_or(skin_ref.rest_skin_mats.as_slice());
            let mut neg_det_votes = 0usize;
            let mut pos_det_votes = 0usize;
            for vi in 0..raw_pos.len() {
                let rp = raw_pos[vi];
                if !rp.is_finite() {
                    world_pos.push(Vec3::NAN);
                    if let Some(wn) = world_norm.as_mut() {
                        wn.push(Vec3::ZERO);
                    }
                    continue;
                }
                let j = joints_slice.get(vi).copied().unwrap_or([0; 4]);
                let w = weights_slice.get(vi).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);
                let w_sum: f32 = w.iter().copied().filter(|x| x.is_finite() && *x > 0.0).sum();
                let m_skin = if w_sum > 1e-6 {
                    let mut acc = Mat4::ZERO;
                    for k in 0..4 {
                        if w[k].is_finite() && w[k] > 0.0 {
                            let jm = rest_mats.get(j[k] as usize).copied().unwrap_or(Mat4::IDENTITY);
                            acc += jm * (w[k] / w_sum);
                        }
                    }
                    if acc.is_finite() { acc } else { Mat4::IDENTITY }
                } else {
                    rest_mats.first().copied().unwrap_or(Mat4::IDENTITY)
                };
                let m3 = Mat3::from_mat4(m_skin);
                let det3 = m3.determinant();
                if det3.is_finite() {
                    if det3 < 0.0 { neg_det_votes += 1; } else { pos_det_votes += 1; }
                }
                world_pos.push(m_skin.transform_point3(rp));
                if let Some(wn) = world_norm.as_mut() {
                    let n_out = raw_norm
                        .as_ref()
                        .and_then(|ns| ns.get(vi).copied())
                        .filter(|n| n.is_finite())
                        .map(|n| {
                            let nm = if det3.is_finite() && det3.abs() > 1e-18 {
                                m3.inverse().transpose()
                            } else {
                                m3
                            };
                            nm * n
                        })
                        .filter(|n| n.is_finite() && n.length_squared() > 1e-18)
                        .map(|n| n.normalize())
                        .unwrap_or(Vec3::ZERO);
                    wn.push(n_out);
                }
            }
            neg_det_votes > pos_det_votes
        } else {
            let m3 = Mat3::from_mat4(world);
            let det3 = m3.determinant();
            let normal_mat = if det3.is_finite() && det3.abs() > 1e-18 {
                m3.inverse().transpose()
            } else {
                Mat3::IDENTITY
            };
            for vi in 0..raw_pos.len() {
                let rp = raw_pos[vi];
                if rp.is_finite() {
                    world_pos.push(world.transform_point3(rp));
                } else {
                    world_pos.push(Vec3::NAN);
                }
                if let Some(wn) = world_norm.as_mut() {
                    let n_out = raw_norm
                        .as_ref()
                        .and_then(|ns| ns.get(vi).copied())
                        .filter(|n| n.is_finite())
                        .map(|n| normal_mat * n)
                        .filter(|n| n.is_finite() && n.length_squared() > 1e-18)
                        .map(|n| n.normalize())
                        .unwrap_or(Vec3::ZERO);
                    wn.push(n_out);
                }
            }
            det3.is_finite() && det3 < 0.0
        };

        // Expand TRIANGLES (4), TRIANGLE_STRIP (5), or TRIANGLE_FAN (6) into triangle index triples.
        let mut tri_indices: Vec<[usize; 3]> = Vec::new();
        match mode {
            4 => {
                tri_indices.reserve(indices.len() / 3);
                for tri in indices.chunks_exact(3) {
                    tri_indices.push([tri[0] as usize, tri[1] as usize, tri[2] as usize]);
                }
            }
            5 => {
                if indices.len() >= 3 {
                    tri_indices.reserve(indices.len() - 2);
                    for i in 0..indices.len() - 2 {
                        let (a, b, c) = if i % 2 == 0 {
                            (indices[i] as usize, indices[i + 1] as usize, indices[i + 2] as usize)
                        } else {
                            (indices[i + 1] as usize, indices[i] as usize, indices[i + 2] as usize)
                        };
                        if a != b && b != c && a != c {
                            tri_indices.push([a, b, c]);
                        }
                    }
                }
            }
            6 => {
                if indices.len() >= 3 {
                    tri_indices.reserve(indices.len() - 2);
                    let root = indices[0] as usize;
                    for i in 1..indices.len() - 1 {
                        let (b, c) = (indices[i] as usize, indices[i + 1] as usize);
                        if root != b && b != c && root != c {
                            tri_indices.push([root, b, c]);
                        }
                    }
                }
            }
            _ => continue,
        }

        let mut positions = Vec::with_capacity(tri_indices.len() * 3);
        let mut normals = Vec::with_capacity(tri_indices.len() * 3);
        let mut uvs = Vec::with_capacity(tri_indices.len() * 3);
        let mut linear_vcols: Vec<[f32; 4]> = if raw_col.is_some() {
            Vec::with_capacity(tri_indices.len() * 3)
        } else {
            Vec::new()
        };
        let mut corner_bones: Vec<[u16; 4]> = if is_skinned {
            Vec::with_capacity(tri_indices.len() * 3)
        } else {
            Vec::new()
        };
        let mut corner_weights: Vec<[f32; 4]> = if is_skinned {
            Vec::with_capacity(tri_indices.len() * 3)
        } else {
            Vec::new()
        };
        let num_bones = skin_bones.map(|b| b.len()).unwrap_or(0);

        // When NORMAL is absent, precompute area-weighted smooth vertex normals
        // across all valid non-degenerate triangles (for indexed meshes this
        // produces smooth shading; for non-indexed meshes each vertex belongs
        // to one triangle so it yields exact unit flat normals).
        let smooth_normals: Option<Vec<Vec3>> = if world_norm.is_none() {
            let mut acc = vec![Vec3::ZERO; world_pos.len()];
            for &[a0, a1, a2] in &tri_indices {
                let [i0, i1, i2] = if flip_winding { [a0, a2, a1] } else { [a0, a1, a2] };
                if i0 >= world_pos.len() || i1 >= world_pos.len() || i2 >= world_pos.len() {
                    continue;
                }
                let (p0, p1, p2) = (world_pos[i0], world_pos[i1], world_pos[i2]);
                if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() {
                    continue;
                }
                let cross = (p1 - p0).cross(p2 - p0);
                let area2_sq = cross.length_squared();
                if area2_sq.is_finite() && area2_sq > 1e-24 {
                    acc[i0] += cross;
                    acc[i1] += cross;
                    acc[i2] += cross;
                }
            }
            for n in &mut acc {
                let len_sq = n.length_squared();
                if len_sq.is_finite() && len_sq > 1e-24 {
                    *n /= len_sq.sqrt();
                } else {
                    *n = Vec3::ZERO;
                }
            }
            Some(acc)
        } else {
            None
        };

        for [a0, a1, a2] in tri_indices {
            let [i0, i1, i2] = if flip_winding { [a0, a2, a1] } else { [a0, a1, a2] };
            if i0 >= world_pos.len() || i1 >= world_pos.len() || i2 >= world_pos.len() {
                continue;
            }
            let (p0, p1, p2) = (world_pos[i0], world_pos[i1], world_pos[i2]);
            if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() {
                continue;
            }
            let cross = (p1 - p0).cross(p2 - p0);
            let area2_sq = cross.length_squared();
            if !area2_sq.is_finite() || area2_sq <= 1e-24 {
                continue;
            }
            let flat_n = cross / area2_sq.sqrt();
            positions.extend_from_slice(&[p0, p1, p2]);
            for &vi in &[i0, i1, i2] {
                let n = world_norm
                    .as_ref()
                    .and_then(|ns| ns.get(vi).copied())
                    .filter(|n| n.is_finite() && n.length_squared() > 1e-12)
                    .or_else(|| {
                        smooth_normals
                            .as_ref()
                            .and_then(|sn| sn.get(vi).copied())
                            .filter(|n| n.is_finite() && n.length_squared() > 1e-12)
                    })
                    .unwrap_or(flat_n);
                normals.push(if n.is_finite() && n.length_squared() > 1e-12 {
                    n
                } else {
                    Vec3::Y
                });
                // glTF TEXCOORD_0 already uses top-left (0, 0) origin with V
                // growing downwards, matching binary Roblox v2 mesh UVs.
                let uv_raw = raw_uv
                    .as_ref()
                    .and_then(|us| us.get(vi).copied())
                    .unwrap_or(Vec2::ZERO);
                let uv_clean = Vec2::new(
                    if uv_raw.x.is_finite() { uv_raw.x } else { 0.0 },
                    if uv_raw.y.is_finite() { uv_raw.y } else { 0.0 },
                );
                let uv_final = match &tex_transform {
                    Some(tf) => tf.apply(uv_clean),
                    None => uv_clean,
                };
                uvs.push(Vec2::new(
                    if uv_final.x.is_finite() { uv_final.x } else { 0.0 },
                    if uv_final.y.is_finite() { uv_final.y } else { 0.0 },
                ));
                if let Some(cols) = &raw_col {
                    let c = cols.get(vi).copied().unwrap_or([1.0, 1.0, 1.0, 1.0]);
                    linear_vcols.push([
                        if c[0].is_finite() { c[0].clamp(0.0, 1.0) } else { 1.0 },
                        if c[1].is_finite() { c[1].clamp(0.0, 1.0) } else { 1.0 },
                        if c[2].is_finite() { c[2].clamp(0.0, 1.0) } else { 1.0 },
                        if c[3].is_finite() { c[3].clamp(0.0, 1.0) } else { 1.0 },
                    ]);
                }
                if is_skinned {
                    let j = raw_joints
                        .as_ref()
                        .and_then(|js| js.get(vi).copied())
                        .unwrap_or([0; 4]);
                    let w_raw = raw_weights
                        .as_ref()
                        .and_then(|ws| ws.get(vi).copied())
                        .unwrap_or([1.0, 0.0, 0.0, 0.0]);
                    let mut bs = [0u16; 4];
                    let mut ws = [0.0f32; 4];
                    let mut sum = 0.0f32;
                    for k in 0..4 {
                        if (j[k] as usize) < num_bones && w_raw[k].is_finite() && w_raw[k] > 0.0 {
                            bs[k] = j[k];
                            ws[k] = w_raw[k];
                            sum += w_raw[k];
                        }
                    }
                    if sum > 1e-6 {
                        for w in &mut ws {
                            *w /= sum;
                        }
                    } else {
                        bs = [0; 4];
                        ws = [1.0, 0.0, 0.0, 0.0];
                    }
                    corner_bones.push(bs);
                    corner_weights.push(ws);
                }
            }
        }
        if positions.is_empty() {
            continue;
        }

        let skin = if is_skinned {
            skin_bones.map(|bones| ImportedSkin {
                bones: bones.to_vec(),
                corner_bones,
                corner_weights,
            })
        } else if let Some(ra) = rigid_attach {
            Some(ImportedSkin {
                bones: ra.bones.clone(),
                corner_bones: vec![[ra.target_bone, 0, 0, 0]; positions.len()],
                corner_weights: vec![[1.0, 0.0, 0.0, 0.0]; positions.len()],
            })
        } else {
            None
        };

        // Read material base colour factor (linear RGBA): pbrMetallicRoughness.baseColorFactor,
        // falling back to KHR_materials_pbrSpecularGlossiness.diffuseFactor.
        let factor_linear: Option<[f32; 4]> = mat.and_then(|m| {
            let arr = m
                .get("pbrMetallicRoughness")
                .and_then(|p| p.get("baseColorFactor"))
                .and_then(|c| c.as_array())
                .or_else(|| {
                    m.get("extensions")
                        .and_then(|e| e.get("KHR_materials_pbrSpecularGlossiness"))
                        .and_then(|sg| sg.get("diffuseFactor"))
                        .and_then(|c| c.as_array())
                })?;
            if arr.len() < 3 {
                return None;
            }
            Some([
                finite_f32(&arr[0], 1.0).clamp(0.0, 1.0),
                finite_f32(&arr[1], 1.0).clamp(0.0, 1.0),
                finite_f32(&arr[2], 1.0).clamp(0.0, 1.0),
                arr.get(3).map(|v| finite_f32(v, 1.0).clamp(0.0, 1.0)).unwrap_or(1.0),
            ])
        });
        let double_sided = mat
            .and_then(|m| m.get("doubleSided"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let alpha_mode_str = mat
            .and_then(|m| m.get("alphaMode"))
            .and_then(|v| v.as_str())
            .unwrap_or("OPAQUE");
        let alpha_mode = match alpha_mode_str {
            "MASK" => GltfAlphaMode::Mask,
            "BLEND" => GltfAlphaMode::Blend,
            _ => GltfAlphaMode::Opaque,
        };
        let alpha = if alpha_mode == GltfAlphaMode::Blend {
            let raw_a = factor_linear.map(|f| f[3]).unwrap_or(1.0);
            // Prevent broken exports with `baseColorFactor[3] == 0.0` from making
            // models silently invisible; preserve intentional translucent values.
            if !raw_a.is_finite() || raw_a <= 0.001 {
                1.0
            } else {
                raw_a.clamp(0.05, 1.0)
            }
        } else {
            1.0
        };

        let linear_to_u8 = |c: f32| -> u8 { (linear_to_srgb(c) * 255.0).round().clamp(0.0, 255.0) as u8 };

        let has_nonwhite_vcol = linear_vcols.iter().any(|c| {
            c[0] < 0.996 || c[1] < 0.996 || c[2] < 0.996 || c[3] < 0.996
        });
        let vcol_varies = if has_nonwhite_vcol && linear_vcols.len() > 1 {
            let first = linear_vcols[0];
            linear_vcols.iter().any(|c| {
                (c[0] - first[0]).abs() > 1e-3
                    || (c[1] - first[1]).abs() > 1e-3
                    || (c[2] - first[2]).abs() > 1e-3
            })
        } else {
            false
        };

        let mut colors: Vec<[u8; 4]> = Vec::new();
        let color: Option<[f32; 3]>;

        if texture.is_some() {
            // MeshPart TextureID renders with TexMode::Opaque (`t.rgb * vtint`),
            // which does not multiply by the part's Color3uint8. Keep the part
            // Color at baseColorFactor (default white) and bake any non-white
            // baseColorFactor or COLOR_0 tint into per-vertex mesh colours so
            // the viewport displays the exact glTF result.
            let f = factor_linear.unwrap_or([1.0, 1.0, 1.0, 1.0]);
            let factor_is_tinted = f[0] < 0.996 || f[1] < 0.996 || f[2] < 0.996;
            color = Some([linear_to_srgb(f[0]), linear_to_srgb(f[1]), linear_to_srgb(f[2])]);
            if has_nonwhite_vcol {
                colors = linear_vcols
                    .iter()
                    .map(|c| {
                        [
                            linear_to_u8(c[0] * f[0]),
                            linear_to_u8(c[1] * f[1]),
                            linear_to_u8(c[2] * f[2]),
                            (c[3].clamp(0.0, 1.0) * 255.0).round() as u8,
                        ]
                    })
                    .collect();
            } else if factor_is_tinted {
                let tint = [linear_to_u8(f[0]), linear_to_u8(f[1]), linear_to_u8(f[2]), 255];
                colors = vec![tint; positions.len()];
            }
        } else if has_nonwhite_vcol && vcol_varies {
            // Varying per-vertex COLOR_0: encode into 40-byte v2 mesh vertices
            // and keep baseColorFactor on the MeshPart's Color3uint8 so the
            // shader computes `Color * vtint = baseColorFactor * COLOR_0`.
            let f = factor_linear.unwrap_or([1.0, 1.0, 1.0, 1.0]);
            color = Some([linear_to_srgb(f[0]), linear_to_srgb(f[1]), linear_to_srgb(f[2])]);
            colors = linear_vcols
                .iter()
                .map(|c| {
                    [
                        linear_to_u8(c[0]),
                        linear_to_u8(c[1]),
                        linear_to_u8(c[2]),
                        (c[3].clamp(0.0, 1.0) * 255.0).round() as u8,
                    ]
                })
                .collect();
        } else if has_nonwhite_vcol {
            // Uniform non-white COLOR_0: fold into MeshPart Color3uint8 so it
            // is also editable cleanly in the Properties panel.
            let f = factor_linear.unwrap_or([1.0, 1.0, 1.0, 1.0]);
            let c = linear_vcols[0];
            color = Some([
                linear_to_srgb(f[0] * c[0]),
                linear_to_srgb(f[1] * c[1]),
                linear_to_srgb(f[2] * c[2]),
            ]);
        } else {
            color = factor_linear.map(|f| [linear_to_srgb(f[0]), linear_to_srgb(f[1]), linear_to_srgb(f[2])]);
        }

        let name = if prims.len() > 1 {
            format!("{base_name}_{pi}")
        } else {
            base_name.to_string()
        };
        let normal_texture = mat
            .and_then(|m| m.get("normalTexture"))
            .and_then(|ti| extract_gltf_texture_by_info(json, buffers, base_dir, ti))
            .map(|(b, _)| b);
        let metallic_roughness_texture = mat
            .and_then(|m| m.get("pbrMetallicRoughness"))
            .and_then(|p| p.get("metallicRoughnessTexture"))
            .and_then(|ti| extract_gltf_texture_by_info(json, buffers, base_dir, ti))
            .map(|(b, _)| b);
        let emissive_texture = mat
            .and_then(|m| m.get("emissiveTexture"))
            .and_then(|ti| extract_gltf_texture_by_info(json, buffers, base_dir, ti))
            .map(|(b, _)| b);
        let emissive_factor = mat
            .and_then(|m| m.get("emissiveFactor"))
            .and_then(|v| v.as_array())
            .filter(|a| a.len() >= 3)
            .map(|a| {
                [
                    finite_f32(&a[0], 0.0).clamp(0.0, 1.0),
                    finite_f32(&a[1], 0.0).clamp(0.0, 1.0),
                    finite_f32(&a[2], 0.0).clamp(0.0, 1.0),
                ]
            })
            .unwrap_or([0.0, 0.0, 0.0]);
        let emissive_strength = mat
            .and_then(|m| m.get("extensions"))
            .and_then(|e| e.get("KHR_materials_emissive_strength"))
            .and_then(|s| s.get("emissiveStrength"))
            .map(|v| finite_f32(v, 1.0).max(0.0))
            .unwrap_or(1.0);
        let is_unlit = mat
            .and_then(|m| m.get("extensions"))
            .and_then(|e| e.get("KHR_materials_unlit"))
            .is_some();
        let spec_gloss = mat
            .and_then(|m| m.get("extensions"))
            .and_then(|e| e.get("KHR_materials_pbrSpecularGlossiness"));
        let metallic_factor = if is_unlit {
            0.0
        } else {
            mat.and_then(|m| m.get("pbrMetallicRoughness"))
                .and_then(|p| p.get("metallicFactor"))
                .map(|v| finite_f32(v, 1.0).clamp(0.0, 1.0))
                .unwrap_or(if spec_gloss.is_some() { 0.0 } else { 1.0 })
        };
        let roughness_factor = if is_unlit {
            1.0
        } else {
            mat.and_then(|m| m.get("pbrMetallicRoughness"))
                .and_then(|p| p.get("roughnessFactor"))
                .map(|v| finite_f32(v, 1.0).clamp(0.0, 1.0))
                .or_else(|| {
                    spec_gloss.map(|sg| {
                        let gloss = sg
                            .get("glossinessFactor")
                            .map(|v| finite_f32(v, 1.0).clamp(0.0, 1.0))
                            .unwrap_or(1.0);
                        (1.0 - gloss).clamp(0.0, 1.0)
                    })
                })
                .unwrap_or(1.0)
        };
        out.push(ImportedMesh {
            name,
            positions,
            normals,
            uvs,
            colors,
            color,
            texture,
            normal_texture,
            metallic_roughness_texture,
            emissive_texture,
            emissive_factor,
            emissive_strength,
            alpha_mode,
            metallic_factor,
            roughness_factor,
            double_sided,
            alpha,
            skin,
        });
    }
    Ok(())
}

struct TextureTransform {
    offset: Vec2,
    rotation: f32,
    scale: Vec2,
    tex_coord: Option<usize>,
}

impl TextureTransform {
    fn apply(&self, uv: Vec2) -> Vec2 {
        let (s, c) = self.rotation.sin_cos();
        let su = uv.x * self.scale.x;
        let sv = uv.y * self.scale.y;
        Vec2::new(
            c * su + s * sv + self.offset.x,
            -s * su + c * sv + self.offset.y,
        )
    }
}

fn parse_khr_texture_transform(tex_info: &serde_json::Value) -> Option<TextureTransform> {
    let ext = tex_info
        .get("extensions")
        .and_then(|e| e.get("KHR_texture_transform"))?;
    let offset = ext
        .get("offset")
        .and_then(|v| v.as_array())
        .filter(|a| a.len() >= 2)
        .map(|a| Vec2::new(finite_f32(&a[0], 0.0), finite_f32(&a[1], 0.0)))
        .unwrap_or(Vec2::ZERO);
    let rotation = ext
        .get("rotation")
        .map(|v| finite_f32(v, 0.0))
        .unwrap_or(0.0);
    let scale = ext
        .get("scale")
        .and_then(|v| v.as_array())
        .filter(|a| a.len() >= 2)
        .map(|a| Vec2::new(finite_f32(&a[0], 1.0), finite_f32(&a[1], 1.0)))
        .unwrap_or(Vec2::ONE);
    let tex_coord = ext.get("texCoord").and_then(|v| v.as_u64()).map(|v| v as usize);
    Some(TextureTransform {
        offset,
        rotation,
        scale,
        tex_coord,
    })
}

fn material_base_texture_info(mat: &serde_json::Value) -> Option<&serde_json::Value> {
    mat.get("pbrMetallicRoughness")
        .and_then(|p| p.get("baseColorTexture"))
        .or_else(|| {
            mat.get("extensions")
                .and_then(|e| e.get("KHR_materials_pbrSpecularGlossiness"))
                .and_then(|sg| sg.get("diffuseTexture"))
        })
}

fn extract_gltf_texture_by_info(
    json: &serde_json::Value,
    buffers: &[Vec<u8>],
    base_dir: &Path,
    tex_info: &serde_json::Value,
) -> Option<(Vec<u8>, usize)> {
    let tex_idx = tex_info.get("index")?.as_u64()? as usize;
    let tex_coord = tex_info.get("texCoord").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let tex = json.get("textures")?.as_array()?.get(tex_idx)?;
    let img_idx = tex
        .get("source")
        .and_then(|v| v.as_u64())
        .or_else(|| {
            tex.get("extensions")
                .and_then(|e| e.get("EXT_texture_webp"))
                .and_then(|w| w.get("source"))
                .and_then(|v| v.as_u64())
        })? as usize;
    let img = json.get("images")?.as_array()?.get(img_idx)?;

    if let Some(bv_idx) = img.get("bufferView").and_then(|v| v.as_u64()) {
        let bv = json.get("bufferViews")?.as_array()?.get(bv_idx as usize)?;
        let buf_idx = bv.get("buffer").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let buf = buffers.get(buf_idx)?;
        let offset = bv.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let len = bv.get("byteLength").and_then(|v| v.as_u64())? as usize;
        let end = offset.checked_add(len)?;
        if end <= buf.len() {
            return Some((buf[offset..end].to_vec(), tex_coord));
        }
    }
    if let Some(uri) = img.get("uri").and_then(|u| u.as_str()) {
        if let Some(rest) = strip_data_uri_prefix(uri) {
            return decode_data_uri(rest).ok().map(|b| (b, tex_coord));
        } else {
            let img_path = safe_gltf_uri_path(base_dir, uri).ok()?;
            return std::fs::read(img_path).ok().map(|b| (b, tex_coord));
        }
    }
    None
}

fn safe_gltf_uri_path(base_dir: &Path, uri: &str) -> Result<std::path::PathBuf, String> {
    let rel = percent_decode(uri);
    if rel.is_empty() || rel.contains('\0') || rel.contains('\\') {
        return Err(format!("Unsafe glTF URI: {uri}"));
    }
    let rel_path = Path::new(&rel);
    if rel_path.is_absolute() {
        return Err(format!("Absolute glTF URI rejected: {uri}"));
    }
    for comp in rel_path.components() {
        match comp {
            std::path::Component::Normal(_) | std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                return Err(format!("Path traversal in glTF URI rejected: {uri}"));
            }
        }
    }
    let joined = base_dir.join(rel_path);
    if let (Ok(canon_base), Ok(canon_target)) = (base_dir.canonicalize(), joined.canonicalize()) {
        if !canon_target.starts_with(&canon_base) {
            return Err(format!("glTF URI escapes base directory: {uri}"));
        }
    }
    Ok(joined)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| -> Option<u8> {
                match b {
                    b'0'..=b'9' => Some(b - b'0'),
                    b'a'..=b'f' => Some(b - b'a' + 10),
                    b'A'..=b'F' => Some(b - b'A' + 10),
                    _ => None,
                }
            };
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn component_byte_size(comp: u64) -> Option<usize> {
    match comp {
        5120 | 5121 => Some(1),
        5122 | 5123 => Some(2),
        5125 | 5126 => Some(4),
        _ => None,
    }
}

fn read_component_f32(slice: &[u8], offset: usize, comp: u64, normalized: bool) -> f32 {
    match comp {
        5120 => {
            let v = slice[offset] as i8 as f32;
            if normalized {
                (v / 127.0).max(-1.0)
            } else {
                v
            }
        }
        5121 => {
            let v = slice[offset] as f32;
            if normalized {
                v / 255.0
            } else {
                v
            }
        }
        5122 => {
            let v = i16::from_le_bytes([slice[offset], slice[offset + 1]]) as f32;
            if normalized {
                (v / 32767.0).max(-1.0)
            } else {
                v
            }
        }
        5123 => {
            let v = u16::from_le_bytes([slice[offset], slice[offset + 1]]) as f32;
            if normalized {
                v / 65535.0
            } else {
                v
            }
        }
        5125 => {
            let v = u32::from_le_bytes([
                slice[offset],
                slice[offset + 1],
                slice[offset + 2],
                slice[offset + 3],
            ]) as f64;
            if normalized {
                (v / 4_294_967_295.0) as f32
            } else {
                v as f32
            }
        }
        5126 => f32::from_le_bytes([
            slice[offset],
            slice[offset + 1],
            slice[offset + 2],
            slice[offset + 3],
        ]),
        _ => 0.0,
    }
}

/// Reads a glTF accessor into a tightly-packed byte buffer (`count * elem_bytes`),
/// supporting omitted `bufferView` (zero-initialized per spec) and `accessor.sparse`
/// index/value overrides.
fn read_accessor_bytes(
    json: &serde_json::Value,
    buffers: &[Vec<u8>],
    acc_idx: usize,
    elem_bytes: usize,
) -> Result<(Vec<u8>, usize, u64), String> {
    let acc = json
        .get("accessors")
        .and_then(|v| v.as_array())
        .and_then(|a| a.get(acc_idx))
        .ok_or_else(|| format!("glTF missing accessor {acc_idx}"))?;
    let count = acc.get("count").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let comp = acc.get("componentType").and_then(|v| v.as_u64()).unwrap_or(0);
    const MAX_GLTF_ACCESSOR_BYTES: usize = 256 * 1024 * 1024;
    let total_bytes = count
        .checked_mul(elem_bytes)
        .ok_or("glTF accessor size overflow")?;
    if total_bytes > MAX_GLTF_ACCESSOR_BYTES {
        return Err("glTF accessor exceeds maximum size".into());
    }
    let mut out = if acc.get("bufferView").is_some() {
        Vec::new()
    } else {
        vec![0u8; total_bytes]
    };

    if let Some(bv_idx) = acc.get("bufferView").and_then(|v| v.as_u64()).map(|v| v as usize) {
        let bv = json
            .get("bufferViews")
            .and_then(|v| v.as_array())
            .and_then(|a| a.get(bv_idx))
            .ok_or_else(|| format!("glTF missing bufferView {bv_idx}"))?;
        if bv
            .get("extensions")
            .and_then(|e| {
                e.get("EXT_meshopt_compression")
                    .or_else(|| e.get("KHR_meshopt_compression"))
            })
            .is_some()
        {
            return Err(format!(
                "EXT_meshopt_compression: bufferView {bv_idx} was not decoded before accessor read"
            ));
        }
        let buf_idx = bv.get("buffer").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let buf = buffers
            .get(buf_idx)
            .ok_or_else(|| format!("glTF missing buffer {buf_idx}"))?;
        let bv_offset = bv.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let acc_offset = acc.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let stride = bv
            .get("byteStride")
            .and_then(|v| v.as_u64())
            .map(|s| s as usize)
            .unwrap_or(elem_bytes)
            .max(elem_bytes);
        let start = bv_offset.checked_add(acc_offset).ok_or("glTF offset overflow")?;
        if start > buf.len() {
            return Err("glTF accessor out of buffer bounds".into());
        }
        if count > 0 {
            let last_end = start
                .checked_add((count - 1).checked_mul(stride).ok_or("glTF buffer bounds overflow")?)
                .and_then(|v| v.checked_add(elem_bytes))
                .ok_or("glTF buffer bounds overflow")?;
            if last_end > buf.len() {
                return Err("glTF accessor out of buffer bounds".into());
            }
            out.resize(total_bytes, 0u8);
            if stride == elem_bytes {
                out.copy_from_slice(&buf[start..start + total_bytes]);
            } else {
                for i in 0..count {
                    let s = start + i * stride;
                    out[i * elem_bytes..(i + 1) * elem_bytes].copy_from_slice(&buf[s..s + elem_bytes]);
                }
            }
        }
    }

    // Apply glTF `accessor.sparse` overrides when present.
    if let Some(sparse) = acc.get("sparse") {
        let s_count = sparse.get("count").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        if s_count > 0 {
            let s_idx = sparse
                .get("indices")
                .ok_or("glTF sparse accessor missing indices")?;
            let s_val = sparse
                .get("values")
                .ok_or("glTF sparse accessor missing values")?;

            let idx_bv_i = s_idx
                .get("bufferView")
                .and_then(|v| v.as_u64())
                .ok_or("glTF sparse indices missing bufferView")? as usize;
            let idx_bv = json
                .get("bufferViews")
                .and_then(|v| v.as_array())
                .and_then(|a| a.get(idx_bv_i))
                .ok_or_else(|| format!("glTF missing sparse indices bufferView {idx_bv_i}"))?;
            let idx_buf = buffers
                .get(idx_bv.get("buffer").and_then(|v| v.as_u64()).unwrap_or(0) as usize)
                .ok_or("glTF missing sparse indices buffer")?;
            let idx_off = (idx_bv.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize)
                .checked_add(s_idx.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize)
                .ok_or("glTF sparse indices offset overflow")?;
            let idx_comp = s_idx.get("componentType").and_then(|v| v.as_u64()).unwrap_or(0);
            let idx_size = match idx_comp {
                5121 => 1usize,
                5123 => 2usize,
                5125 => 4usize,
                _ => return Err(format!("Unsupported glTF sparse index componentType {idx_comp}")),
            };
            let idx_end = idx_off
                .checked_add(s_count.checked_mul(idx_size).ok_or("glTF sparse indices overflow")?)
                .filter(|&e| e <= idx_buf.len())
                .ok_or("glTF sparse indices out of bounds")?;
            let idx_slice = &idx_buf[idx_off..idx_end];

            let val_bv_i = s_val
                .get("bufferView")
                .and_then(|v| v.as_u64())
                .ok_or("glTF sparse values missing bufferView")? as usize;
            let val_bv = json
                .get("bufferViews")
                .and_then(|v| v.as_array())
                .and_then(|a| a.get(val_bv_i))
                .ok_or_else(|| format!("glTF missing sparse values bufferView {val_bv_i}"))?;
            let val_buf = buffers
                .get(val_bv.get("buffer").and_then(|v| v.as_u64()).unwrap_or(0) as usize)
                .ok_or("glTF missing sparse values buffer")?;
            let val_off = (val_bv.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize)
                .checked_add(s_val.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize)
                .ok_or("glTF sparse values offset overflow")?;
            let val_end = val_off
                .checked_add(s_count.checked_mul(elem_bytes).ok_or("glTF sparse values overflow")?)
                .filter(|&e| e <= val_buf.len())
                .ok_or("glTF sparse values out of bounds")?;
            let val_slice = &val_buf[val_off..val_end];

            for i in 0..s_count {
                let target = match idx_comp {
                    5121 => idx_slice[i] as usize,
                    5123 => u16::from_le_bytes([idx_slice[i * 2], idx_slice[i * 2 + 1]]) as usize,
                    5125 => u32::from_le_bytes([
                        idx_slice[i * 4],
                        idx_slice[i * 4 + 1],
                        idx_slice[i * 4 + 2],
                        idx_slice[i * 4 + 3],
                    ]) as usize,
                    _ => unreachable!(),
                };
                if target < count {
                    let dst = target * elem_bytes;
                    let src = i * elem_bytes;
                    out[dst..dst + elem_bytes].copy_from_slice(&val_slice[src..src + elem_bytes]);
                }
            }
        }
    }

    Ok((out, count, comp))
}

fn read_vec3_accessor(
    json: &serde_json::Value,
    buffers: &[Vec<u8>],
    acc_idx: usize,
) -> Result<Vec<Vec3>, String> {
    let acc = json
        .get("accessors")
        .and_then(|v| v.as_array())
        .and_then(|a| a.get(acc_idx))
        .ok_or_else(|| format!("glTF missing accessor {acc_idx}"))?;
    let comp = acc.get("componentType").and_then(|v| v.as_u64()).unwrap_or(0);
    let normalized = acc.get("normalized").and_then(|v| v.as_bool()).unwrap_or(false);
    if !matches!(comp, 5120 | 5121 | 5122 | 5123 | 5125 | 5126) {
        return Err(format!("Unsupported glTF VEC3 componentType {comp}"));
    }
    let csize = component_byte_size(comp).unwrap();
    let elem = csize * 3;
    let (data, count, _) = read_accessor_bytes(json, buffers, acc_idx, elem)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = i * elem;
        let x = read_component_f32(&data, o, comp, normalized);
        let y = read_component_f32(&data, o + csize, comp, normalized);
        let z = read_component_f32(&data, o + csize * 2, comp, normalized);
        out.push(Vec3::new(x, y, z));
    }
    Ok(out)
}

fn read_vec2_accessor(
    json: &serde_json::Value,
    buffers: &[Vec<u8>],
    acc_idx: usize,
) -> Result<Vec<Vec2>, String> {
    let acc = json
        .get("accessors")
        .and_then(|v| v.as_array())
        .and_then(|a| a.get(acc_idx))
        .ok_or_else(|| format!("glTF missing accessor {acc_idx}"))?;
    let comp = acc.get("componentType").and_then(|v| v.as_u64()).unwrap_or(0);
    // Per glTF 2.0 & KHR_mesh_quantization spec, `normalized` defaults to `false`.
    let normalized = acc.get("normalized").and_then(|v| v.as_bool()).unwrap_or(false);
    if !matches!(comp, 5120 | 5121 | 5122 | 5123 | 5125 | 5126) {
        return Err(format!("Unsupported glTF VEC2 componentType {comp}"));
    }
    let csize = component_byte_size(comp).unwrap();
    let elem = csize * 2;
    let (data, count, _) = read_accessor_bytes(json, buffers, acc_idx, elem)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = i * elem;
        let u = read_component_f32(&data, o, comp, normalized);
        let v = read_component_f32(&data, o + csize, comp, normalized);
        out.push(Vec2::new(u, v));
    }
    Ok(out)
}

#[allow(dead_code)]
fn read_vec4_accessor(
    json: &serde_json::Value,
    buffers: &[Vec<u8>],
    acc_idx: usize,
) -> Result<Vec<[f32; 4]>, String> {
    let acc = json
        .get("accessors")
        .and_then(|v| v.as_array())
        .and_then(|a| a.get(acc_idx))
        .ok_or_else(|| format!("glTF missing VEC4 accessor {acc_idx}"))?;
    let comp = acc.get("componentType").and_then(|v| v.as_u64()).unwrap_or(0);
    let normalized = acc.get("normalized").and_then(|v| v.as_bool()).unwrap_or(false);
    if !matches!(comp, 5120 | 5121 | 5122 | 5123 | 5125 | 5126) {
        return Err(format!("Unsupported glTF VEC4 componentType {comp}"));
    }
    let csize = component_byte_size(comp).unwrap();
    let elem = csize * 4;
    let (data, count, _) = read_accessor_bytes(json, buffers, acc_idx, elem)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = i * elem;
        out.push([
            read_component_f32(&data, o, comp, normalized),
            read_component_f32(&data, o + csize, comp, normalized),
            read_component_f32(&data, o + csize * 2, comp, normalized),
            read_component_f32(&data, o + csize * 3, comp, normalized),
        ]);
    }
    Ok(out)
}

fn read_color_accessor(
    json: &serde_json::Value,
    buffers: &[Vec<u8>],
    acc_idx: usize,
) -> Result<Vec<[f32; 4]>, String> {
    let acc = json
        .get("accessors")
        .and_then(|v| v.as_array())
        .and_then(|a| a.get(acc_idx))
        .ok_or_else(|| format!("glTF missing COLOR_0 accessor {acc_idx}"))?;
    let ncomp = match acc.get("type").and_then(|v| v.as_str()) {
        Some("VEC3") => 3usize,
        Some("VEC4") => 4usize,
        other => return Err(format!("Unsupported glTF COLOR_0 type {other:?}")),
    };
    let comp = acc.get("componentType").and_then(|v| v.as_u64()).unwrap_or(0);
    if !matches!(comp, 5120 | 5121 | 5122 | 5123 | 5125 | 5126) {
        return Err(format!("Unsupported glTF COLOR_0 componentType {comp}"));
    }
    // Per glTF 2.0 spec, integer COLOR_0 attributes are normalized.
    let normalized = acc
        .get("normalized")
        .and_then(|v| v.as_bool())
        .unwrap_or(matches!(comp, 5121 | 5123));
    let csize = component_byte_size(comp).unwrap();
    let elem = csize * ncomp;
    let (data, count, _) = read_accessor_bytes(json, buffers, acc_idx, elem)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = i * elem;
        let r = read_component_f32(&data, o, comp, normalized).clamp(0.0, 1.0);
        let g = read_component_f32(&data, o + csize, comp, normalized).clamp(0.0, 1.0);
        let b = read_component_f32(&data, o + csize * 2, comp, normalized).clamp(0.0, 1.0);
        let a = if ncomp == 4 {
            read_component_f32(&data, o + csize * 3, comp, normalized).clamp(0.0, 1.0)
        } else {
            1.0
        };
        out.push([r, g, b, a]);
    }
    Ok(out)
}

fn read_joints_accessor(
    json: &serde_json::Value,
    buffers: &[Vec<u8>],
    acc_idx: usize,
) -> Result<Vec<[u16; 4]>, String> {
    let acc = json
        .get("accessors")
        .and_then(|v| v.as_array())
        .and_then(|a| a.get(acc_idx))
        .ok_or_else(|| format!("glTF missing JOINTS_0 accessor {acc_idx}"))?;
    let comp = acc.get("componentType").and_then(|v| v.as_u64()).unwrap_or(0);
    let csize = match comp {
        5121 => 1usize,
        5123 => 2usize,
        _ => return Err(format!("Unsupported glTF JOINTS_0 componentType {comp}")),
    };
    let elem = csize * 4;
    let (data, count, _) = read_accessor_bytes(json, buffers, acc_idx, elem)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = i * elem;
        let j = match comp {
            5121 => [
                data[o] as u16,
                data[o + 1] as u16,
                data[o + 2] as u16,
                data[o + 3] as u16,
            ],
            5123 => [
                u16::from_le_bytes([data[o], data[o + 1]]),
                u16::from_le_bytes([data[o + 2], data[o + 3]]),
                u16::from_le_bytes([data[o + 4], data[o + 5]]),
                u16::from_le_bytes([data[o + 6], data[o + 7]]),
            ],
            _ => unreachable!(),
        };
        out.push(j);
    }
    Ok(out)
}

fn read_weights_accessor(
    json: &serde_json::Value,
    buffers: &[Vec<u8>],
    acc_idx: usize,
) -> Result<Vec<[f32; 4]>, String> {
    let acc = json
        .get("accessors")
        .and_then(|v| v.as_array())
        .and_then(|a| a.get(acc_idx))
        .ok_or_else(|| format!("glTF missing WEIGHTS_0 accessor {acc_idx}"))?;
    let comp = acc.get("componentType").and_then(|v| v.as_u64()).unwrap_or(0);
    if !matches!(comp, 5120 | 5121 | 5122 | 5123 | 5125 | 5126) {
        return Err(format!("Unsupported glTF WEIGHTS_0 componentType {comp}"));
    }
    let normalized = acc
        .get("normalized")
        .and_then(|v| v.as_bool())
        .unwrap_or(matches!(comp, 5121 | 5123));
    let csize = component_byte_size(comp).unwrap();
    let elem = csize * 4;
    let (data, count, _) = read_accessor_bytes(json, buffers, acc_idx, elem)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = i * elem;
        out.push([
            read_component_f32(&data, o, comp, normalized).max(0.0),
            read_component_f32(&data, o + csize, comp, normalized).max(0.0),
            read_component_f32(&data, o + csize * 2, comp, normalized).max(0.0),
            read_component_f32(&data, o + csize * 3, comp, normalized).max(0.0),
        ]);
    }
    Ok(out)
}

fn read_mat4_accessor(
    json: &serde_json::Value,
    buffers: &[Vec<u8>],
    acc_idx: usize,
) -> Result<Vec<Mat4>, String> {
    let acc = json
        .get("accessors")
        .and_then(|v| v.as_array())
        .and_then(|a| a.get(acc_idx))
        .ok_or_else(|| format!("glTF missing MAT4 accessor {acc_idx}"))?;
    let comp = acc.get("componentType").and_then(|v| v.as_u64()).unwrap_or(0);
    if comp != 5126 {
        return Err(format!("Unsupported glTF MAT4 componentType {comp}"));
    }
    let elem = 64usize;
    let (data, count, _) = read_accessor_bytes(json, buffers, acc_idx, elem)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = i * elem;
        let mut cols = [0.0f32; 16];
        for k in 0..16 {
            let b = o + k * 4;
            cols[k] = f32::from_le_bytes([data[b], data[b + 1], data[b + 2], data[b + 3]]);
        }
        out.push(Mat4::from_cols_array(&cols));
    }
    Ok(out)
}

fn read_indices_accessor(
    json: &serde_json::Value,
    buffers: &[Vec<u8>],
    acc_idx: usize,
) -> Result<Vec<u32>, String> {
    let acc = json
        .get("accessors")
        .and_then(|v| v.as_array())
        .and_then(|a| a.get(acc_idx))
        .ok_or_else(|| format!("glTF missing index accessor {acc_idx}"))?;
    let comp = acc.get("componentType").and_then(|v| v.as_u64()).unwrap_or(0);
    let elem_bytes = match comp {
        5120 | 5121 => 1,
        5122 | 5123 => 2,
        5125 => 4,
        _ => return Err(format!("Unsupported glTF index componentType {comp}")),
    };
    let (data, count, _) = read_accessor_bytes(json, buffers, acc_idx, elem_bytes)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = i * elem_bytes;
        let idx = match comp {
            5120 => (data[o] as i8).max(0) as u32,
            5121 => data[o] as u32,
            5122 => i16::from_le_bytes([data[o], data[o + 1]]).max(0) as u32,
            5123 => u16::from_le_bytes([data[o], data[o + 1]]) as u32,
            5125 => u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]),
            _ => unreachable!(),
        };
        out.push(idx);
    }
    Ok(out)
}

fn read_quat_accessor(
    json: &serde_json::Value,
    buffers: &[Vec<u8>],
    acc_idx: usize,
) -> Result<Vec<Quat>, String> {
    let acc = json
        .get("accessors")
        .and_then(|v| v.as_array())
        .and_then(|a| a.get(acc_idx))
        .ok_or_else(|| format!("glTF missing QUAT accessor {acc_idx}"))?;
    let comp = acc.get("componentType").and_then(|v| v.as_u64()).unwrap_or(0);
    if !matches!(comp, 5120 | 5121 | 5122 | 5123 | 5125 | 5126) {
        return Err(format!("Unsupported glTF QUAT componentType {comp}"));
    }
    let normalized = acc
        .get("normalized")
        .and_then(|v| v.as_bool())
        .unwrap_or(comp != 5126);
    let csize = component_byte_size(comp).unwrap();
    let elem = csize * 4;
    let (data, count, _) = read_accessor_bytes(json, buffers, acc_idx, elem)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = i * elem;
        let q = Quat::from_xyzw(
            read_component_f32(&data, o, comp, normalized),
            read_component_f32(&data, o + csize, comp, normalized),
            read_component_f32(&data, o + csize * 2, comp, normalized),
            read_component_f32(&data, o + csize * 3, comp, normalized),
        );
        let len_sq = q.length_squared();
        out.push(if len_sq > 1e-12 && len_sq.is_finite() {
            q.normalize()
        } else {
            Quat::IDENTITY
        });
    }
    Ok(out)
}

fn percent_decode_bytes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| -> Option<u8> {
                match b {
                    b'0'..=b'9' => Some(b - b'0'),
                    b'a'..=b'f' => Some(b - b'a' + 10),
                    b'A'..=b'F' => Some(b - b'A' + 10),
                    _ => None,
                }
            };
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn strip_data_uri_prefix(uri: &str) -> Option<&str> {
    let trimmed = uri.trim();
    if trimmed.len() >= 5 && trimmed[..5].eq_ignore_ascii_case("data:") {
        Some(&trimmed[5..])
    } else {
        None
    }
}

fn decode_data_uri(rest: &str) -> Result<Vec<u8>, String> {
    let (meta, payload) = rest
        .split_once(',')
        .ok_or("Invalid data URI in glTF")?;
    let is_base64 = meta
        .split(';')
        .any(|part| part.trim().eq_ignore_ascii_case("base64"));
    if is_base64 {
        if payload.contains('%') {
            let decoded_str = percent_decode(payload);
            decode_base64(&decoded_str)
        } else {
            decode_base64(payload)
        }
    } else {
        Ok(percent_decode_bytes(payload))
    }
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return Err("Invalid base64 character in glTF buffer".into()),
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}


// ---------------------------------------------------------------------------
// Clean-room pure-Rust EXT_meshopt_compression / KHR_meshopt_compression decoder
// (per the open Khronos / MIT meshoptimizer bitstream specification)
// ---------------------------------------------------------------------------

fn meshopt_unzigzag8(v: u8) -> u8 {
    if (v & 1) != 0 {
        !(v >> 1)
    } else {
        v >> 1
    }
}

fn meshopt_unzigzag16(v: u16) -> u16 {
    if (v & 1) != 0 {
        !(v >> 1)
    } else {
        v >> 1
    }
}

fn meshopt_decode_varint32(data: &[u8], pos: &mut usize) -> Result<u32, String> {
    let mut lead = 0u32;
    let mut shift = 0u32;
    for _ in 0..5 {
        if *pos >= data.len() {
            return Err("EXT_meshopt_compression: truncated varint in index stream".into());
        }
        let b = data[*pos];
        *pos += 1;
        lead |= ((b & 0x7F) as u32).wrapping_shl(shift);
        if (b & 0x80) == 0 {
            return Ok(lead);
        }
        shift += 7;
    }
    Err("EXT_meshopt_compression: varint exceeds 5 bytes".into())
}

fn meshopt_decode_bytes_group(
    data: &[u8],
    pos: &mut usize,
    bits: u8,
    out: &mut [u8; 16],
) -> Result<(), String> {
    match bits {
        0 => {
            *out = [0u8; 16];
            Ok(())
        }
        1 => {
            if *pos + 2 > data.len() {
                return Err("EXT_meshopt_compression: truncated 1-bit vertex group".into());
            }
            let b0 = data[*pos];
            let b1 = data[*pos + 1];
            *pos += 2;
            for i in 0..8 {
                out[i] = (b0 >> i) & 1;
                out[i + 8] = (b1 >> i) & 1;
            }
            for v in out.iter_mut() {
                if *v == 1 {
                    if *pos >= data.len() {
                        return Err("EXT_meshopt_compression: truncated 1-bit sentinel byte".into());
                    }
                    *v = data[*pos];
                    *pos += 1;
                }
            }
            Ok(())
        }
        2 => {
            if *pos + 4 > data.len() {
                return Err("EXT_meshopt_compression: truncated 2-bit vertex group".into());
            }
            for g in 0..4 {
                let b = data[*pos + g];
                out[g * 4] = (b >> 6) & 3;
                out[g * 4 + 1] = (b >> 4) & 3;
                out[g * 4 + 2] = (b >> 2) & 3;
                out[g * 4 + 3] = b & 3;
            }
            *pos += 4;
            for v in out.iter_mut() {
                if *v == 3 {
                    if *pos >= data.len() {
                        return Err("EXT_meshopt_compression: truncated 2-bit sentinel byte".into());
                    }
                    *v = data[*pos];
                    *pos += 1;
                }
            }
            Ok(())
        }
        4 => {
            if *pos + 8 > data.len() {
                return Err("EXT_meshopt_compression: truncated 4-bit vertex group".into());
            }
            for g in 0..8 {
                let b = data[*pos + g];
                out[g * 2] = (b >> 4) & 0x0F;
                out[g * 2 + 1] = b & 0x0F;
            }
            *pos += 8;
            for v in out.iter_mut() {
                if *v == 15 {
                    if *pos >= data.len() {
                        return Err("EXT_meshopt_compression: truncated 4-bit sentinel byte".into());
                    }
                    *v = data[*pos];
                    *pos += 1;
                }
            }
            Ok(())
        }
        8 => {
            if *pos + 16 > data.len() {
                return Err("EXT_meshopt_compression: truncated 8-bit vertex group".into());
            }
            out.copy_from_slice(&data[*pos..*pos + 16]);
            *pos += 16;
            Ok(())
        }
        _ => Err("EXT_meshopt_compression: invalid bit width".into()),
    }
}

fn meshopt_decode_vertex_buffer(
    vertex_count: usize,
    vertex_size: usize,
    data: &[u8],
) -> Result<Vec<u8>, String> {
    if vertex_size == 0 || vertex_size > 256 || vertex_size % 4 != 0 {
        return Err(format!(
            "EXT_meshopt_compression: invalid ATTRIBUTES byteStride {vertex_size}"
        ));
    }
    if data.is_empty() {
        return Err("EXT_meshopt_compression: empty ATTRIBUTES stream".into());
    }
    let header = data[0];
    if (header & 0xF0) != 0xA0 {
        return Err(format!(
            "EXT_meshopt_compression: invalid ATTRIBUTES header 0x{header:02x}"
        ));
    }
    let version = header & 0x0F;
    if version > 1 {
        return Err(format!(
            "EXT_meshopt_compression: unsupported ATTRIBUTES version {version}"
        ));
    }

    let channel_bytes = if version == 1 { vertex_size / 4 } else { 0 };
    let tail_block_len = vertex_size + channel_bytes;
    let tail_min = if version == 0 { 32usize } else { 24usize };
    let tail_size = tail_block_len.max(tail_min);
    if data.len() < 1 + tail_size {
        return Err("EXT_meshopt_compression: ATTRIBUTES stream shorter than header + tail".into());
    }

    let stream_end = data.len() - tail_size;
    let baseline_start = data.len() - tail_block_len;
    let mut last_vertex = [0u8; 256];
    last_vertex[..vertex_size].copy_from_slice(&data[baseline_start..baseline_start + vertex_size]);

    let mut channels = [0u8; 64];
    if version == 1 {
        let ch_slice = &data[data.len() - channel_bytes..];
        for (c, &ch) in ch_slice.iter().enumerate() {
            let mode = ch & 0x0F;
            if mode > 2 || (mode < 2 && (ch & 0xF0) != 0) {
                return Err(format!(
                    "EXT_meshopt_compression: invalid v1 channel mode 0x{ch:02x}"
                ));
            }
            channels[c] = ch;
        }
    }

    let total_bytes = vertex_count
        .checked_mul(vertex_size)
        .ok_or("EXT_meshopt_compression: output size overflow")?;
    let mut out = vec![0u8; total_bytes];
    if vertex_count == 0 {
        if stream_end != 1 {
            return Err("EXT_meshopt_compression: unexpected payload for zero-count ATTRIBUTES".into());
        }
        return Ok(out);
    }

    let max_block_elems = ((8192 / vertex_size) & !15).min(256);
    let mut pos = 1usize;
    let mut offset = 0usize;
    let mut transposed = vec![[0u8; 256]; vertex_size];

    while offset < vertex_count {
        let block_elems = (vertex_count - offset).min(max_block_elems);
        let group_count = (block_elems + 15) / 16;
        let aligned_elems = group_count * 16;

        let ctrl_bytes = if version == 1 {
            let n = vertex_size / 4;
            if pos + n > stream_end {
                return Err("EXT_meshopt_compression: truncated v1 control header".into());
            }
            let s = &data[pos..pos + n];
            pos += n;
            Some(s)
        } else {
            None
        };

        for k in 0..vertex_size {
            let ctrl = ctrl_bytes
                .map(|cb| (cb[k / 4] >> ((k % 4) * 2)) & 3)
                .unwrap_or(0);
            if version == 1 && ctrl == 2 {
                transposed[k][..aligned_elems].fill(0);
            } else if version == 1 && ctrl == 3 {
                if pos + aligned_elems > stream_end {
                    return Err("EXT_meshopt_compression: truncated v1 literal block".into());
                }
                transposed[k][..aligned_elems].copy_from_slice(&data[pos..pos + aligned_elems]);
                pos += aligned_elems;
            } else {
                let hdr_bytes = (group_count + 3) / 4;
                if pos + hdr_bytes > stream_end {
                    return Err("EXT_meshopt_compression: truncated group header bits".into());
                }
                let hdr = &data[pos..pos + hdr_bytes];
                pos += hdr_bytes;
                for g in 0..group_count {
                    let code = (hdr[g / 4] >> ((g % 4) * 2)) & 3;
                    let bits = if version == 0 {
                        match code {
                            0 => 0,
                            1 => 2,
                            2 => 4,
                            _ => 8,
                        }
                    } else if ctrl == 0 {
                        match code {
                            0 => 0,
                            1 => 1,
                            2 => 2,
                            _ => 4,
                        }
                    } else {
                        match code {
                            0 => 1,
                            1 => 2,
                            2 => 4,
                            _ => 8,
                        }
                    };
                    let mut grp = [0u8; 16];
                    meshopt_decode_bytes_group(&data[..stream_end], &mut pos, bits, &mut grp)?;
                    transposed[k][g * 16..(g + 1) * 16].copy_from_slice(&grp);
                }
            }
        }

        // Reconstruct elements for this block according to channel modes.
        for c in 0..(vertex_size / 4) {
            let ch_byte = channels[c];
            let ch_mode = ch_byte & 0x0F;
            let base_k = c * 4;
            match ch_mode {
                0 => {
                    for j in 0..4 {
                        let k = base_k + j;
                        let mut last = last_vertex[k];
                        for i in 0..block_elems {
                            last = last.wrapping_add(meshopt_unzigzag8(transposed[k][i]));
                            out[(offset + i) * vertex_size + k] = last;
                        }
                        last_vertex[k] = last;
                    }
                }
                1 => {
                    for j in [0usize, 2usize] {
                        let k = base_k + j;
                        let mut last = u16::from_le_bytes([last_vertex[k], last_vertex[k + 1]]);
                        for i in 0..block_elems {
                            let raw = u16::from_le_bytes([transposed[k][i], transposed[k + 1][i]]);
                            last = last.wrapping_add(meshopt_unzigzag16(raw));
                            let le = last.to_le_bytes();
                            let dst = (offset + i) * vertex_size + k;
                            out[dst] = le[0];
                            out[dst + 1] = le[1];
                        }
                        let le = last.to_le_bytes();
                        last_vertex[k] = le[0];
                        last_vertex[k + 1] = le[1];
                    }
                }
                2 => {
                    let rot = (ch_byte >> 4) as u32;
                    let k = base_k;
                    let mut last = u32::from_le_bytes([
                        last_vertex[k],
                        last_vertex[k + 1],
                        last_vertex[k + 2],
                        last_vertex[k + 3],
                    ]);
                    for i in 0..block_elems {
                        let raw = u32::from_le_bytes([
                            transposed[k][i],
                            transposed[k + 1][i],
                            transposed[k + 2][i],
                            transposed[k + 3][i],
                        ]);
                        last ^= raw.rotate_left(rot);
                        let le = last.to_le_bytes();
                        let dst = (offset + i) * vertex_size + k;
                        out[dst..dst + 4].copy_from_slice(&le);
                    }
                    last_vertex[k..k + 4].copy_from_slice(&last.to_le_bytes());
                }
                _ => unreachable!(),
            }
        }

        offset += block_elems;
    }

    if pos != stream_end {
        return Err(format!(
            "EXT_meshopt_compression: ATTRIBUTES trailing bytes ({pos} != {stream_end})"
        ));
    }
    Ok(out)
}

fn meshopt_decode_index_buffer(
    index_count: usize,
    index_size: usize,
    data: &[u8],
) -> Result<Vec<u8>, String> {
    if index_count % 3 != 0 || (index_size != 2 && index_size != 4) {
        return Err(format!(
            "EXT_meshopt_compression: invalid TRIANGLES count={index_count} stride={index_size}"
        ));
    }
    let tri_count = index_count / 3;
    if data.len() < 1 + tri_count + 16 {
        return Err("EXT_meshopt_compression: TRIANGLES stream too short".into());
    }
    let header = data[0];
    if (header & 0xF0) != 0xE0 {
        return Err(format!(
            "EXT_meshopt_compression: invalid TRIANGLES header 0x{header:02x}"
        ));
    }
    let version = header & 0x0F;
    if version > 1 {
        return Err(format!(
            "EXT_meshopt_compression: unsupported TRIANGLES version {version}"
        ));
    }

    let codeaux_table = &data[data.len() - 16..];
    let code_slice = &data[1..1 + tri_count];
    let payload = &data[1 + tri_count..data.len() - 16];
    let mut pos = 0usize;

    let mut edgefifo = [(u32::MAX, u32::MAX); 16];
    let mut edgefifo_off = 0usize;
    let mut vertexfifo = [u32::MAX; 16];
    let mut vertexfifo_off = 0usize;
    let mut next = 0u32;
    let mut last = 0u32;
    let fecmax: u8 = if version >= 1 { 13 } else { 15 };

    let mut out = Vec::with_capacity(index_count * index_size);

    let push_edge = |ef: &mut [(u32, u32); 16], efo: &mut usize, a: u32, b: u32| {
        ef[*efo & 15] = (a, b);
        *efo = efo.wrapping_add(1);
    };
    let push_vert = |vf: &mut [u32; 16], vfo: &mut usize, v: u32| {
        vf[*vfo & 15] = v;
        *vfo = vfo.wrapping_add(1);
    };
    let decode_idx = |payload: &[u8], pos: &mut usize, last: &mut u32| -> Result<u32, String> {
        let v = meshopt_decode_varint32(payload, pos)?;
        let delta = if (v & 1) != 0 { !(v >> 1) } else { v >> 1 };
        *last = last.wrapping_add(delta);
        Ok(*last)
    };

    for &codetri in code_slice {
        let (a, b, c) = if codetri < 0xF0 {
            let fe = (codetri >> 4) as usize;
            let (a, b) = edgefifo[edgefifo_off.wrapping_sub(1 + fe) & 15];
            let fec = codetri & 0x0F;
            let c = if fec < fecmax {
                if fec == 0 {
                    let v = next;
                    next = next.wrapping_add(1);
                    push_vert(&mut vertexfifo, &mut vertexfifo_off, v);
                    v
                } else {
                    vertexfifo[vertexfifo_off.wrapping_sub(1 + fec as usize) & 15]
                }
            } else {
                let v = if fec != 15 {
                    let delta = if fec == 13 { u32::MAX } else { 1u32 };
                    last = last.wrapping_add(delta);
                    last
                } else {
                    decode_idx(payload, &mut pos, &mut last)?
                };
                push_vert(&mut vertexfifo, &mut vertexfifo_off, v);
                v
            };
            push_edge(&mut edgefifo, &mut edgefifo_off, c, b);
            push_edge(&mut edgefifo, &mut edgefifo_off, a, c);
            (a, b, c)
        } else if codetri < 0xFE {
            let codeaux = codeaux_table[(codetri & 0x0F) as usize];
            let feb = (codeaux >> 4) as usize;
            let fec = (codeaux & 0x0F) as usize;
            let a = next;
            next = next.wrapping_add(1);
            let b = if feb == 0 {
                let v = next;
                next = next.wrapping_add(1);
                v
            } else {
                vertexfifo[vertexfifo_off.wrapping_sub(feb) & 15]
            };
            let c = if fec == 0 {
                let v = next;
                next = next.wrapping_add(1);
                v
            } else {
                vertexfifo[vertexfifo_off.wrapping_sub(fec) & 15]
            };
            push_edge(&mut edgefifo, &mut edgefifo_off, b, a);
            push_edge(&mut edgefifo, &mut edgefifo_off, c, b);
            push_edge(&mut edgefifo, &mut edgefifo_off, a, c);
            push_vert(&mut vertexfifo, &mut vertexfifo_off, a);
            if feb == 0 {
                push_vert(&mut vertexfifo, &mut vertexfifo_off, b);
            }
            if fec == 0 {
                push_vert(&mut vertexfifo, &mut vertexfifo_off, c);
            }
            (a, b, c)
        } else {
            if pos >= payload.len() {
                return Err("EXT_meshopt_compression: truncated TRIANGLES codeaux byte".into());
            }
            let codeaux = payload[pos];
            pos += 1;
            if codeaux == 0x00 {
                next = 0;
            }
            let feb = (codeaux >> 4) as usize;
            let fec = (codeaux & 0x0F) as usize;
            let a = if codetri == 0xFE {
                let v = next;
                next = next.wrapping_add(1);
                v
            } else {
                decode_idx(payload, &mut pos, &mut last)?
            };
            let b = if feb == 0 {
                let v = next;
                next = next.wrapping_add(1);
                v
            } else if feb < 15 {
                vertexfifo[vertexfifo_off.wrapping_sub(feb) & 15]
            } else {
                decode_idx(payload, &mut pos, &mut last)?
            };
            let c = if fec == 0 {
                let v = next;
                next = next.wrapping_add(1);
                v
            } else if fec < 15 {
                vertexfifo[vertexfifo_off.wrapping_sub(fec) & 15]
            } else {
                decode_idx(payload, &mut pos, &mut last)?
            };
            push_edge(&mut edgefifo, &mut edgefifo_off, b, a);
            push_edge(&mut edgefifo, &mut edgefifo_off, c, b);
            push_edge(&mut edgefifo, &mut edgefifo_off, a, c);
            push_vert(&mut vertexfifo, &mut vertexfifo_off, a);
            if feb == 0 || feb == 15 {
                push_vert(&mut vertexfifo, &mut vertexfifo_off, b);
            }
            if fec == 0 || fec == 15 {
                push_vert(&mut vertexfifo, &mut vertexfifo_off, c);
            }
            (a, b, c)
        };

        for idx in [a, b, c] {
            if index_size == 2 {
                out.extend_from_slice(&(idx as u16).to_le_bytes());
            } else {
                out.extend_from_slice(&idx.to_le_bytes());
            }
        }
    }

    if pos != payload.len() {
        return Err(format!(
            "EXT_meshopt_compression: TRIANGLES trailing bytes ({pos} != {})",
            payload.len()
        ));
    }
    Ok(out)
}

fn meshopt_decode_index_sequence(
    index_count: usize,
    index_size: usize,
    data: &[u8],
) -> Result<Vec<u8>, String> {
    if index_size != 2 && index_size != 4 {
        return Err(format!(
            "EXT_meshopt_compression: invalid INDICES byteStride {index_size}"
        ));
    }
    if data.len() < 1 + 4 {
        return Err("EXT_meshopt_compression: INDICES stream too short".into());
    }
    let header = data[0];
    if (header & 0xF0) != 0xD0 {
        return Err(format!(
            "EXT_meshopt_compression: invalid INDICES header 0x{header:02x}"
        ));
    }
    let version = header & 0x0F;
    if version > 1 {
        return Err(format!(
            "EXT_meshopt_compression: unsupported INDICES version {version}"
        ));
    }

    let payload = &data[1..data.len() - 4];
    let mut pos = 0usize;
    let mut last = [0u32; 2];
    let mut out = Vec::with_capacity(index_count * index_size);

    for _ in 0..index_count {
        let v = meshopt_decode_varint32(payload, &mut pos)?;
        let baseline = (v & 1) as usize;
        let delta = if (v & 2) != 0 { !(v >> 2) } else { v >> 2 };
        last[baseline] = last[baseline].wrapping_add(delta);
        let idx = last[baseline];
        if index_size == 2 {
            out.extend_from_slice(&(idx as u16).to_le_bytes());
        } else {
            out.extend_from_slice(&idx.to_le_bytes());
        }
    }

    if pos != payload.len() {
        return Err(format!(
            "EXT_meshopt_compression: INDICES trailing bytes ({pos} != {})",
            payload.len()
        ));
    }
    Ok(out)
}

fn meshopt_decode_filter_oct(buf: &mut [u8], count: usize, stride: usize) -> Result<(), String> {
    match stride {
        4 => {
            for i in 0..count {
                let o = i * 4;
                let x_in = buf[o] as i8 as f32;
                let y_in = buf[o + 1] as i8 as f32;
                let one = buf[o + 2] as i8 as f32;
                let w_in = buf[o + 3];
                if one == 0.0 {
                    buf[o..o + 3].copy_from_slice(&[0, 0, 127]);
                    buf[o + 3] = w_in;
                    continue;
                }
                let mut x = x_in / one;
                let mut y = y_in / one;
                let z = 1.0 - x.abs() - y.abs();
                let t = z.min(0.0);
                x -= t.copysign(x);
                y -= t.copysign(y);
                let len = (x * x + y * y + z * z).sqrt();
                let (nx, ny, nz) = if len > 1e-12 && len.is_finite() {
                    (x / len, y / len, z / len)
                } else {
                    (0.0, 0.0, 1.0)
                };
                buf[o] = (nx * 127.0).round().clamp(-127.0, 127.0) as i8 as u8;
                buf[o + 1] = (ny * 127.0).round().clamp(-127.0, 127.0) as i8 as u8;
                buf[o + 2] = (nz * 127.0).round().clamp(-127.0, 127.0) as i8 as u8;
                buf[o + 3] = w_in;
            }
            Ok(())
        }
        8 => {
            for i in 0..count {
                let o = i * 8;
                let x_in = i16::from_le_bytes([buf[o], buf[o + 1]]) as f32;
                let y_in = i16::from_le_bytes([buf[o + 2], buf[o + 3]]) as f32;
                let one = i16::from_le_bytes([buf[o + 4], buf[o + 5]]) as f32;
                let w0 = buf[o + 6];
                let w1 = buf[o + 7];
                let (nx, ny, nz) = if one == 0.0 {
                    (0.0, 0.0, 1.0)
                } else {
                    let mut x = x_in / one;
                    let mut y = y_in / one;
                    let z = 1.0 - x.abs() - y.abs();
                    let t = z.min(0.0);
                    x -= t.copysign(x);
                    y -= t.copysign(y);
                    let len = (x * x + y * y + z * z).sqrt();
                    if len > 1e-12 && len.is_finite() {
                        (x / len, y / len, z / len)
                    } else {
                        (0.0, 0.0, 1.0)
                    }
                };
                let ox = (nx * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
                let oy = (ny * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
                let oz = (nz * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
                buf[o..o + 2].copy_from_slice(&ox.to_le_bytes());
                buf[o + 2..o + 4].copy_from_slice(&oy.to_le_bytes());
                buf[o + 4..o + 6].copy_from_slice(&oz.to_le_bytes());
                buf[o + 6] = w0;
                buf[o + 7] = w1;
            }
            Ok(())
        }
        _ => Err(format!(
            "EXT_meshopt_compression: OCTAHEDRAL filter requires stride 4 or 8, got {stride}"
        )),
    }
}

fn meshopt_decode_filter_quat(buf: &mut [u8], count: usize, stride: usize) -> Result<(), String> {
    if stride != 8 {
        return Err(format!(
            "EXT_meshopt_compression: QUATERNION filter requires stride 8, got {stride}"
        ));
    }
    let range = std::f32::consts::FRAC_1_SQRT_2;
    for i in 0..count {
        let o = i * 8;
        let i0 = i16::from_le_bytes([buf[o], buf[o + 1]]) as f32;
        let i1 = i16::from_le_bytes([buf[o + 2], buf[o + 3]]) as f32;
        let i2 = i16::from_le_bytes([buf[o + 4], buf[o + 5]]) as f32;
        let i3 = i16::from_le_bytes([buf[o + 6], buf[o + 7]]);
        let one = (i3 | 3) as f32;
        let maxcomp = (i3 & 3) as usize;
        let (x, y, z, w) = if one == 0.0 {
            (0.0, 0.0, 0.0, 1.0)
        } else {
            let x = (i0 / one) * range;
            let y = (i1 / one) * range;
            let z = (i2 / one) * range;
            let w = (1.0 - x * x - y * y - z * z).max(0.0).sqrt();
            (x, y, z, w)
        };
        let mut q = [0i16; 4];
        q[(maxcomp + 1) & 3] = (x * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
        q[(maxcomp + 2) & 3] = (y * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
        q[(maxcomp + 3) & 3] = (z * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
        q[maxcomp & 3] = (w * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
        for (c, val) in q.iter().enumerate() {
            buf[o + c * 2..o + c * 2 + 2].copy_from_slice(&val.to_le_bytes());
        }
    }
    Ok(())
}

fn meshopt_decode_filter_exp(buf: &mut [u8], count: usize, stride: usize) -> Result<(), String> {
    if stride == 0 || stride % 4 != 0 {
        return Err(format!(
            "EXT_meshopt_compression: EXPONENTIAL filter requires stride divisible by 4, got {stride}"
        ));
    }
    let words = count * (stride / 4);
    for w in 0..words {
        let o = w * 4;
        let v = i32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]);
        let e = v >> 24;
        let m = (v << 8) >> 8;
        let f = (2.0f64.powi(e) * (m as f64)) as f32;
        buf[o..o + 4].copy_from_slice(&f.to_le_bytes());
    }
    Ok(())
}

fn meshopt_decode_filter_color(buf: &mut [u8], count: usize, stride: usize) -> Result<(), String> {
    match stride {
        4 => {
            for i in 0..count {
                let o = i * 4;
                let y = buf[o] as i32;
                let co = buf[o + 1] as i8 as i32;
                let cg = buf[o + 2] as i8 as i32;
                let a_raw = buf[o + 3];
                let msb = if a_raw == 0 { 0 } else { 7 - a_raw.leading_zeros() };
                let as_val = (1i32 << (msb + 1)) - 1;
                if as_val <= 0 {
                    continue;
                }
                let r = y + co - cg;
                let g = y + cg;
                let b = y - co - cg;
                let a0 = (a_raw as i32) & (as_val >> 1);
                let a = (a0 << 1) | (a0 & 1);
                let ss = 255.0 / (as_val as f32);
                buf[o] = ((r as f32) * ss).round().clamp(0.0, 255.0) as u8;
                buf[o + 1] = ((g as f32) * ss).round().clamp(0.0, 255.0) as u8;
                buf[o + 2] = ((b as f32) * ss).round().clamp(0.0, 255.0) as u8;
                buf[o + 3] = ((a as f32) * ss).round().clamp(0.0, 255.0) as u8;
            }
            Ok(())
        }
        8 => {
            for i in 0..count {
                let o = i * 8;
                let y = u16::from_le_bytes([buf[o], buf[o + 1]]) as i32;
                let co = i16::from_le_bytes([buf[o + 2], buf[o + 3]]) as i32;
                let cg = i16::from_le_bytes([buf[o + 4], buf[o + 5]]) as i32;
                let a_raw = u16::from_le_bytes([buf[o + 6], buf[o + 7]]);
                let msb = if a_raw == 0 { 0 } else { 15 - a_raw.leading_zeros() };
                let as_val = (1i32 << (msb + 1)) - 1;
                if as_val <= 0 {
                    continue;
                }
                let r = y + co - cg;
                let g = y + cg;
                let b = y - co - cg;
                let a0 = (a_raw as i32) & (as_val >> 1);
                let a = (a0 << 1) | (a0 & 1);
                let ss = 65535.0 / (as_val as f32);
                let ro = ((r as f32) * ss).round().clamp(0.0, 65535.0) as u16;
                let go = ((g as f32) * ss).round().clamp(0.0, 65535.0) as u16;
                let bo = ((b as f32) * ss).round().clamp(0.0, 65535.0) as u16;
                let ao = ((a as f32) * ss).round().clamp(0.0, 65535.0) as u16;
                buf[o..o + 2].copy_from_slice(&ro.to_le_bytes());
                buf[o + 2..o + 4].copy_from_slice(&go.to_le_bytes());
                buf[o + 4..o + 6].copy_from_slice(&bo.to_le_bytes());
                buf[o + 6..o + 8].copy_from_slice(&ao.to_le_bytes());
            }
            Ok(())
        }
        _ => Err(format!(
            "EXT_meshopt_compression: COLOR filter requires stride 4 or 8, got {stride}"
        )),
    }
}

fn decode_meshopt_buffer_views(
    json: &mut serde_json::Value,
    buffers: &mut Vec<Vec<u8>>,
) -> Result<(), String> {
    const MAX_DECODED_BYTES: usize = 256 * 1024 * 1024;
    let Some(bvs) = json.get_mut("bufferViews").and_then(|v| v.as_array_mut()) else {
        return Ok(());
    };
    for (bv_idx, bv) in bvs.iter_mut().enumerate() {
        let ext_opt = bv
            .get("extensions")
            .and_then(|e| {
                e.get("EXT_meshopt_compression")
                    .or_else(|| e.get("KHR_meshopt_compression"))
            })
            .cloned();
        let Some(ext) = ext_opt else { continue };

        let src_buf_idx = ext
            .get("buffer")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| {
                format!("EXT_meshopt_compression: bufferView {bv_idx} missing 'buffer'")
            })? as usize;
        let src_offset = ext.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let src_len = ext
            .get("byteLength")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| {
                format!("EXT_meshopt_compression: bufferView {bv_idx} missing 'byteLength'")
            })? as usize;
        let byte_stride = ext
            .get("byteStride")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| {
                format!("EXT_meshopt_compression: bufferView {bv_idx} missing 'byteStride'")
            })? as usize;
        let count = ext
            .get("count")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| {
                format!("EXT_meshopt_compression: bufferView {bv_idx} missing 'count'")
            })? as usize;
        let mode = ext
            .get("mode")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                format!("EXT_meshopt_compression: bufferView {bv_idx} missing 'mode'")
            })?;
        let filter = ext.get("filter").and_then(|v| v.as_str()).unwrap_or("NONE");

        let out_bytes = count
            .checked_mul(byte_stride)
            .ok_or("EXT_meshopt_compression: decoded size overflow")?;
        if out_bytes > MAX_DECODED_BYTES {
            return Err("EXT_meshopt_compression: decoded bufferView exceeds 256 MiB limit".into());
        }

        let src_buf = buffers.get(src_buf_idx).ok_or_else(|| {
            format!("EXT_meshopt_compression: bufferView {bv_idx} references missing buffer {src_buf_idx}")
        })?;
        let src_end = src_offset
            .checked_add(src_len)
            .filter(|&e| e <= src_buf.len())
            .ok_or_else(|| {
                format!("EXT_meshopt_compression: bufferView {bv_idx} compressed slice out of bounds")
            })?;
        let compressed = &src_buf[src_offset..src_end];

        let mut decoded = match mode {
            "ATTRIBUTES" => {
                let mut d = meshopt_decode_vertex_buffer(count, byte_stride, compressed)?;
                match filter {
                    "NONE" => {}
                    "OCTAHEDRAL" => meshopt_decode_filter_oct(&mut d, count, byte_stride)?,
                    "QUATERNION" => meshopt_decode_filter_quat(&mut d, count, byte_stride)?,
                    "EXPONENTIAL" => meshopt_decode_filter_exp(&mut d, count, byte_stride)?,
                    "COLOR" => meshopt_decode_filter_color(&mut d, count, byte_stride)?,
                    other => {
                        return Err(format!(
                            "EXT_meshopt_compression: unsupported filter '{other}'"
                        ));
                    }
                }
                d
            }
            "TRIANGLES" => {
                if filter != "NONE" {
                    return Err(format!(
                        "EXT_meshopt_compression: TRIANGLES mode does not allow filter '{filter}'"
                    ));
                }
                meshopt_decode_index_buffer(count, byte_stride, compressed)?
            }
            "INDICES" => {
                if filter != "NONE" {
                    return Err(format!(
                        "EXT_meshopt_compression: INDICES mode does not allow filter '{filter}'"
                    ));
                }
                meshopt_decode_index_sequence(count, byte_stride, compressed)?
            }
            other => {
                return Err(format!(
                    "EXT_meshopt_compression: unsupported mode '{other}'"
                ));
            }
        };

        let decoded_len = decoded.len();
        let new_buf_idx = buffers.len();
        buffers.push(std::mem::take(&mut decoded));

        if let Some(obj) = bv.as_object_mut() {
            obj.insert("buffer".into(), serde_json::json!(new_buf_idx));
            obj.insert("byteOffset".into(), serde_json::json!(0));
            obj.insert("byteLength".into(), serde_json::json!(decoded_len));
            if mode == "ATTRIBUTES" && !obj.contains_key("byteStride") {
                obj.insert("byteStride".into(), serde_json::json!(byte_stride));
            }
            if let Some(exts) = obj.get_mut("extensions").and_then(|e| e.as_object_mut()) {
                exts.remove("EXT_meshopt_compression");
                exts.remove("KHR_meshopt_compression");
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Pure-Rust STL (Binary + ASCII) Importer
// ---------------------------------------------------------------------------

fn default_imported_mesh(
    name: String,
    positions: Vec<Vec3>,
    normals: Vec<Vec3>,
    uvs: Vec<Vec2>,
    colors: Vec<[u8; 4]>,
    color: Option<[f32; 3]>,
) -> ImportedMesh {
    ImportedMesh {
        name,
        positions,
        normals,
        uvs,
        colors,
        color,
        texture: None,
        normal_texture: None,
        metallic_roughness_texture: None,
        emissive_texture: None,
        emissive_factor: [0.0, 0.0, 0.0],
        emissive_strength: 1.0,
        alpha_mode: GltfAlphaMode::Opaque,
        metallic_factor: 0.0,
        roughness_factor: 0.6,
        double_sided: false,
        alpha: 1.0,
        skin: None,
    }
}

fn push_sanitized_stl_tri(
    positions: &mut Vec<Vec3>,
    normals: &mut Vec<Vec3>,
    uvs: &mut Vec<Vec2>,
    v0: Vec3,
    v1: Vec3,
    v2: Vec3,
    stored_n: Option<Vec3>,
) {
    if !v0.is_finite() || !v1.is_finite() || !v2.is_finite() {
        return;
    }
    let cross = (v1 - v0).cross(v2 - v0);
    let area2_sq = cross.length_squared();
    if !area2_sq.is_finite() || area2_sq <= 1e-24 {
        return;
    }
    let face_n = cross / area2_sq.sqrt();
    let n = stored_n
        .filter(|n| n.is_finite() && n.length_squared() > 1e-12)
        .map(|n| n.normalize())
        .unwrap_or(face_n);
    positions.extend_from_slice(&[v0, v1, v2]);
    normals.extend_from_slice(&[n, n, n]);
    uvs.extend_from_slice(&[Vec2::ZERO; 3]);
}

fn parse_stl_binary(name: &str, bytes: &[u8]) -> Result<Vec<ImportedMesh>, String> {
    if bytes.len() < 84 {
        return Err("Binary STL file is too small (< 84 bytes)".into());
    }
    let tri_count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
    let needed = tri_count
        .checked_mul(50)
        .and_then(|n| n.checked_add(84))
        .ok_or("Binary STL triangle count overflow")?;
    if bytes.len() < needed {
        return Err(format!(
            "Truncated Binary STL: expected at least {needed} bytes for {tri_count} triangles, got {}",
            bytes.len()
        ));
    }

    let mut positions = Vec::with_capacity(tri_count.saturating_mul(3).min(3_000_000));
    let mut normals = Vec::with_capacity(positions.capacity());
    let mut uvs = Vec::with_capacity(positions.capacity());

    let read_vec3 = |off: usize| -> Vec3 {
        let x = f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
        let y = f32::from_le_bytes([bytes[off + 4], bytes[off + 5], bytes[off + 6], bytes[off + 7]]);
        let z = f32::from_le_bytes([bytes[off + 8], bytes[off + 9], bytes[off + 10], bytes[off + 11]]);
        Vec3::new(x, y, z)
    };

    for t in 0..tri_count {
        let off = 84 + t * 50;
        let sn = read_vec3(off);
        let v0 = read_vec3(off + 12);
        let v1 = read_vec3(off + 24);
        let v2 = read_vec3(off + 36);
        push_sanitized_stl_tri(&mut positions, &mut normals, &mut uvs, v0, v1, v2, Some(sn));
    }

    if positions.is_empty() {
        return Err("Binary STL contains no valid triangles".into());
    }
    Ok(vec![default_imported_mesh(
        name.to_string(),
        positions,
        normals,
        uvs,
        Vec::new(),
        None,
    )])
}

fn parse_stl_ascii(default_name: &str, text: &str) -> Result<Vec<ImportedMesh>, String> {
    let mut out = Vec::new();
    let mut cur_name = default_name.to_string();
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut facet_normal: Option<Vec3> = None;
    let mut loop_verts: Vec<Vec3> = Vec::with_capacity(4);
    let mut saw_solid = false;

    let flush_facet = |positions: &mut Vec<Vec3>,
                       normals: &mut Vec<Vec3>,
                       uvs: &mut Vec<Vec2>,
                       loop_verts: &mut Vec<Vec3>,
                       facet_normal: &mut Option<Vec3>| {
        if loop_verts.len() >= 3 {
            let v0 = loop_verts[0];
            for i in 1..loop_verts.len() - 1 {
                push_sanitized_stl_tri(
                    positions,
                    normals,
                    uvs,
                    v0,
                    loop_verts[i],
                    loop_verts[i + 1],
                    *facet_normal,
                );
            }
        }
        loop_verts.clear();
        *facet_normal = None;
    };

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(kw) = parts.next() else { continue };
        if kw.eq_ignore_ascii_case("solid") {
            if saw_solid && !positions.is_empty() {
                flush_facet(&mut positions, &mut normals, &mut uvs, &mut loop_verts, &mut facet_normal);
                out.push(default_imported_mesh(
                    std::mem::take(&mut cur_name),
                    std::mem::take(&mut positions),
                    std::mem::take(&mut normals),
                    std::mem::take(&mut uvs),
                    Vec::new(),
                    None,
                ));
            }
            saw_solid = true;
            let rest = line[kw.len()..].trim();
            cur_name = if rest.is_empty() {
                default_name.to_string()
            } else {
                rest.to_string()
            };
        } else if kw.eq_ignore_ascii_case("facet") {
            flush_facet(&mut positions, &mut normals, &mut uvs, &mut loop_verts, &mut facet_normal);
            if parts.next().is_some_and(|s| s.eq_ignore_ascii_case("normal")) {
                if let (Some(nx), Some(ny), Some(nz)) = (
                    parts.next().and_then(|s| s.parse::<f32>().ok()),
                    parts.next().and_then(|s| s.parse::<f32>().ok()),
                    parts.next().and_then(|s| s.parse::<f32>().ok()),
                ) {
                    facet_normal = Some(Vec3::new(nx, ny, nz));
                }
            }
        } else if kw.eq_ignore_ascii_case("vertex") {
            if let (Some(x), Some(y), Some(z)) = (
                parts.next().and_then(|s| s.parse::<f32>().ok()),
                parts.next().and_then(|s| s.parse::<f32>().ok()),
                parts.next().and_then(|s| s.parse::<f32>().ok()),
            ) {
                loop_verts.push(Vec3::new(x, y, z));
            }
        } else if kw.eq_ignore_ascii_case("endfacet") || kw.eq_ignore_ascii_case("endloop") {
            flush_facet(&mut positions, &mut normals, &mut uvs, &mut loop_verts, &mut facet_normal);
        } else if kw.eq_ignore_ascii_case("endsolid") {
            flush_facet(&mut positions, &mut normals, &mut uvs, &mut loop_verts, &mut facet_normal);
            if !positions.is_empty() {
                out.push(default_imported_mesh(
                    std::mem::take(&mut cur_name),
                    std::mem::take(&mut positions),
                    std::mem::take(&mut normals),
                    std::mem::take(&mut uvs),
                    Vec::new(),
                    None,
                ));
                cur_name = default_name.to_string();
            }
        }
    }

    flush_facet(&mut positions, &mut normals, &mut uvs, &mut loop_verts, &mut facet_normal);
    if !positions.is_empty() {
        out.push(default_imported_mesh(
            cur_name,
            positions,
            normals,
            uvs,
            Vec::new(),
            None,
        ));
    }
    if out.is_empty() {
        return Err("ASCII STL contains no valid triangles".into());
    }
    Ok(out)
}

/// Parses a Binary or ASCII `.stl` file into [`ImportedMesh`]es, auto-computing
/// unit normals when missing or zero and sanitizing NaN/Inf coordinates.
pub fn parse_stl(path: &Path, bytes: &[u8]) -> Result<Vec<ImportedMesh>, String> {
    if bytes.is_empty() {
        return Err("STL file is empty".into());
    }
    let default_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("STL_Mesh");

    // Binary STL files sometimes start with "solid " in their 80-byte header!
    // Check exact binary size match first, and only prefer ASCII when the file
    // contains no NUL bytes and valid ASCII STL keywords (`facet` + `vertex`).
    let has_nul = bytes.contains(&0);
    let exact_binary = bytes.len() >= 84 && {
        let tc = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
        tc.checked_mul(50).and_then(|n| n.checked_add(84)) == Some(bytes.len())
    };

    if exact_binary && has_nul {
        return parse_stl_binary(default_name, bytes);
    }

    if !has_nul {
        if let Ok(text) = std::str::from_utf8(bytes) {
            let trimmed = text.trim_start_matches('\u{feff}').trim_start();
            let starts_solid = trimmed.as_bytes().get(..5).is_some_and(|b| b.eq_ignore_ascii_case(b"solid"));
            if starts_solid {
                if let Ok(meshes) = parse_stl_ascii(default_name, trimmed) {
                    return Ok(meshes);
                }
            }
        }
    }

    if bytes.len() >= 84 {
        return parse_stl_binary(default_name, bytes);
    }

    Err("Invalid STL file: neither valid Binary STL nor ASCII STL".into())
}

// ---------------------------------------------------------------------------
// Pure-Rust PLY (ASCII + Binary Little-Endian / Big-Endian) Importer
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlyFormat {
    Ascii,
    BinaryLe,
    BinaryBe,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlyScalar {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl PlyScalar {
    fn from_name(s: &str) -> Option<Self> {
        match s {
            "char" | "int8" => Some(Self::I8),
            "uchar" | "uint8" => Some(Self::U8),
            "short" | "int16" => Some(Self::I16),
            "ushort" | "uint16" => Some(Self::U16),
            "int" | "int32" => Some(Self::I32),
            "uint" | "uint32" => Some(Self::U32),
            "float" | "float32" => Some(Self::F32),
            "double" | "float64" => Some(Self::F64),
            _ => None,
        }
    }

    fn byte_size(self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }

    fn is_float(self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }

    fn read_bin(self, data: &[u8], pos: &mut usize, be: bool) -> Result<f64, String> {
        let n = self.byte_size();
        if *pos + n > data.len() {
            return Err("Truncated binary PLY data".into());
        }
        let s = &data[*pos..*pos + n];
        *pos += n;
        let val = match self {
            Self::I8 => s[0] as i8 as f64,
            Self::U8 => s[0] as f64,
            Self::I16 => {
                let b = [s[0], s[1]];
                (if be { i16::from_be_bytes(b) } else { i16::from_le_bytes(b) }) as f64
            }
            Self::U16 => {
                let b = [s[0], s[1]];
                (if be { u16::from_be_bytes(b) } else { u16::from_le_bytes(b) }) as f64
            }
            Self::I32 => {
                let b = [s[0], s[1], s[2], s[3]];
                (if be { i32::from_be_bytes(b) } else { i32::from_le_bytes(b) }) as f64
            }
            Self::U32 => {
                let b = [s[0], s[1], s[2], s[3]];
                (if be { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) }) as f64
            }
            Self::F32 => {
                let b = [s[0], s[1], s[2], s[3]];
                (if be { f32::from_be_bytes(b) } else { f32::from_le_bytes(b) }) as f64
            }
            Self::F64 => {
                let b = [s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]];
                if be { f64::from_be_bytes(b) } else { f64::from_le_bytes(b) }
            }
        };
        Ok(val)
    }

    fn color_to_u8(self, v: f64) -> u8 {
        if !v.is_finite() {
            return 255;
        }
        if self.is_float() {
            (v.clamp(0.0, 1.0) * 255.0).round() as u8
        } else if self == Self::U16 {
            ((v / 65535.0).clamp(0.0, 1.0) * 255.0).round() as u8
        } else {
            v.clamp(0.0, 255.0).round() as u8
        }
    }
}

enum PlyPropKind {
    Scalar(PlyScalar),
    List { count: PlyScalar, item: PlyScalar },
}

struct PlyProp {
    name: String,
    kind: PlyPropKind,
}

struct PlyElement {
    name: String,
    count: usize,
    props: Vec<PlyProp>,
}

/// Parses an ASCII, `binary_little_endian`, or `binary_big_endian` `.ply` file
/// into [`ImportedMesh`]es, fan-triangulating quads/n-gons, auto-computing
/// smooth normals when absent, and sanitizing NaN/Inf coordinates.
pub fn parse_ply(path: &Path, bytes: &[u8]) -> Result<Vec<ImportedMesh>, String> {
    if bytes.len() < 16 {
        return Err("PLY file is too small".into());
    }
    let default_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("PLY_Mesh");

    // Parse header line-by-line until `end_header`.
    let mut header_end = None;
    let mut cursor = 0usize;
    let mut format: Option<PlyFormat> = None;
    let mut elements: Vec<PlyElement> = Vec::new();
    let mut first_line = true;

    while cursor < bytes.len() {
        let line_start = cursor;
        while cursor < bytes.len() && bytes[cursor] != b'\n' {
            cursor += 1;
        }
        let line_end = cursor;
        if cursor < bytes.len() && bytes[cursor] == b'\n' {
            cursor += 1;
        }
        let line_bytes = &bytes[line_start..line_end];
        let line_str = std::str::from_utf8(line_bytes)
            .map_err(|_| "Invalid UTF-8 in PLY header")?
            .trim_end_matches('\r')
            .trim();

        if first_line {
            first_line = false;
            let magic = line_str.trim_start_matches('\u{feff}');
            if magic != "ply" {
                return Err("Invalid PLY file: missing 'ply' magic header".into());
            }
            continue;
        }
        if line_str.is_empty() || line_str.starts_with("comment") || line_str.starts_with("obj_info") {
            continue;
        }
        if line_str == "end_header" {
            header_end = Some(cursor);
            break;
        }
        let tokens: Vec<&str> = line_str.split_whitespace().collect();
        match tokens.first().copied() {
            Some("format") if tokens.len() >= 2 => {
                format = match tokens[1] {
                    "ascii" => Some(PlyFormat::Ascii),
                    "binary_little_endian" => Some(PlyFormat::BinaryLe),
                    "binary_big_endian" => Some(PlyFormat::BinaryBe),
                    other => return Err(format!("Unsupported PLY format '{other}'")),
                };
            }
            Some("element") if tokens.len() >= 3 => {
                let count = tokens[2]
                    .parse::<usize>()
                    .map_err(|_| format!("Invalid PLY element count '{}'", tokens[2]))?;
                if count > 50_000_000 {
                    return Err(format!("PLY element count {count} exceeds safety limit"));
                }
                elements.push(PlyElement {
                    name: tokens[1].to_string(),
                    count,
                    props: Vec::new(),
                });
            }
            Some("property") => {
                let elem = elements
                    .last_mut()
                    .ok_or("PLY property declared before any element")?;
                if tokens.get(1).copied() == Some("list") {
                    if tokens.len() < 5 {
                        return Err("Malformed PLY list property".into());
                    }
                    let count_ty = PlyScalar::from_name(tokens[2])
                        .ok_or_else(|| format!("Unknown PLY list count type '{}'", tokens[2]))?;
                    let item_ty = PlyScalar::from_name(tokens[3])
                        .ok_or_else(|| format!("Unknown PLY list item type '{}'", tokens[3]))?;
                    elem.props.push(PlyProp {
                        name: tokens[4].to_string(),
                        kind: PlyPropKind::List {
                            count: count_ty,
                            item: item_ty,
                        },
                    });
                } else if tokens.len() >= 3 {
                    let ty = PlyScalar::from_name(tokens[1])
                        .ok_or_else(|| format!("Unknown PLY property type '{}'", tokens[1]))?;
                    elem.props.push(PlyProp {
                        name: tokens[2].to_string(),
                        kind: PlyPropKind::Scalar(ty),
                    });
                }
            }
            _ => {}
        }
    }

    let body_start = header_end.ok_or("Invalid PLY file: missing 'end_header'")?;
    let fmt = format.ok_or("Invalid PLY file: missing 'format' declaration")?;
    let body = &bytes[body_start..];

    let mut raw_pos: Vec<Vec3> = Vec::new();
    let mut raw_norm: Vec<Vec3> = Vec::new();
    let mut raw_uv: Vec<Vec2> = Vec::new();
    let mut raw_col: Vec<[u8; 4]> = Vec::new();
    let mut has_norm = false;
    let mut has_uv = false;
    let mut has_col = false;
    let mut tri_indices: Vec<[usize; 3]> = Vec::new();

    match fmt {
        PlyFormat::Ascii => {
            let body_str = std::str::from_utf8(body).map_err(|_| "Invalid UTF-8 in ASCII PLY body")?;
            let mut lines = body_str
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty());

            for elem in &elements {
                if elem.name == "vertex" {
                    raw_pos.reserve(elem.count);
                    let mut ix = None;
                    let mut iy = None;
                    let mut iz = None;
                    let mut inx = None;
                    let mut iny = None;
                    let mut inz = None;
                    let mut iu = None;
                    let mut iv = None;
                    let mut ir: Option<(usize, PlyScalar)> = None;
                    let mut ig: Option<(usize, PlyScalar)> = None;
                    let mut ib: Option<(usize, PlyScalar)> = None;
                    let mut ia: Option<(usize, PlyScalar)> = None;
                    for (pi, prop) in elem.props.iter().enumerate() {
                        let PlyPropKind::Scalar(sc) = prop.kind else { continue };
                        match prop.name.as_str() {
                            "x" => ix = Some(pi),
                            "y" => iy = Some(pi),
                            "z" => iz = Some(pi),
                            "nx" => inx = Some(pi),
                            "ny" => iny = Some(pi),
                            "nz" => inz = Some(pi),
                            "u" | "s" | "texture_u" => iu = Some(pi),
                            "v" | "t" | "texture_v" => iv = Some(pi),
                            "red" | "r" => ir = Some((pi, sc)),
                            "green" | "g" => ig = Some((pi, sc)),
                            "blue" | "b" => ib = Some((pi, sc)),
                            "alpha" | "a" => ia = Some((pi, sc)),
                            _ => {}
                        }
                    }
                    has_norm = inx.is_some() && iny.is_some() && inz.is_some();
                    has_uv = iu.is_some() && iv.is_some();
                    has_col = ir.is_some() && ig.is_some() && ib.is_some();
                    if has_norm {
                        raw_norm.reserve(elem.count);
                    }
                    if has_uv {
                        raw_uv.reserve(elem.count);
                    }
                    if has_col {
                        raw_col.reserve(elem.count);
                    }
                    for _ in 0..elem.count {
                        let line = lines.next().ok_or("Truncated ASCII PLY vertex list")?;
                        let toks: Vec<&str> = line.split_whitespace().collect();
                        let get_f64 = |idx: Option<usize>| -> f64 {
                            idx.and_then(|i| toks.get(i))
                                .and_then(|s| s.parse::<f64>().ok())
                                .unwrap_or(f64::NAN)
                        };
                        raw_pos.push(Vec3::new(
                            get_f64(ix) as f32,
                            get_f64(iy) as f32,
                            get_f64(iz) as f32,
                        ));
                        if has_norm {
                            raw_norm.push(Vec3::new(
                                get_f64(inx) as f32,
                                get_f64(iny) as f32,
                                get_f64(inz) as f32,
                            ));
                        }
                        if has_uv {
                            let u = get_f64(iu) as f32;
                            let v = get_f64(iv) as f32;
                            raw_uv.push(Vec2::new(
                                if u.is_finite() { u } else { 0.0 },
                                if v.is_finite() { v } else { 0.0 },
                            ));
                        }
                        if has_col {
                            let r = ir.map(|(i, s)| s.color_to_u8(get_f64(Some(i)))).unwrap_or(255);
                            let g = ig.map(|(i, s)| s.color_to_u8(get_f64(Some(i)))).unwrap_or(255);
                            let b = ib.map(|(i, s)| s.color_to_u8(get_f64(Some(i)))).unwrap_or(255);
                            let a = ia.map(|(i, s)| s.color_to_u8(get_f64(Some(i)))).unwrap_or(255);
                            raw_col.push([r, g, b, a]);
                        }
                    }
                } else if elem.name == "face" {
                    let face_list_idx = elem
                        .props
                        .iter()
                        .position(|p| {
                            matches!(p.kind, PlyPropKind::List { .. })
                                && (p.name == "vertex_indices" || p.name == "vertex_index")
                        })
                        .or_else(|| {
                            elem.props
                                .iter()
                                .position(|p| matches!(p.kind, PlyPropKind::List { .. }))
                        });
                    for _ in 0..elem.count {
                        let line = lines.next().ok_or("Truncated ASCII PLY face list")?;
                        let mut toks = line.split_whitespace();
                        for (pi, prop) in elem.props.iter().enumerate() {
                            match prop.kind {
                                PlyPropKind::Scalar(_) => {
                                    let _ = toks.next();
                                }
                                PlyPropKind::List { .. } => {
                                    let n = toks
                                        .next()
                                        .and_then(|s| s.parse::<usize>().ok())
                                        .unwrap_or(0);
                                    if Some(pi) == face_list_idx && n >= 3 {
                                        let mut poly = Vec::with_capacity(n);
                                        for _ in 0..n {
                                            if let Some(v) = toks.next().and_then(|s| s.parse::<i64>().ok()) {
                                                if v >= 0 {
                                                    poly.push(v as usize);
                                                }
                                            }
                                        }
                                        if poly.len() >= 3 {
                                            let root = poly[0];
                                            for i in 1..poly.len() - 1 {
                                                tri_indices.push([root, poly[i], poly[i + 1]]);
                                            }
                                        }
                                    } else {
                                        for _ in 0..n {
                                            let _ = toks.next();
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    for _ in 0..elem.count {
                        let _ = lines.next();
                    }
                }
            }
        }
        PlyFormat::BinaryLe | PlyFormat::BinaryBe => {
            let be = fmt == PlyFormat::BinaryBe;
            let mut pos = 0usize;
            for elem in &elements {
                if elem.name == "vertex" {
                    raw_pos.reserve(elem.count);
                    let mut has_nx = false;
                    let mut has_ny = false;
                    let mut has_nz = false;
                    let mut has_u = false;
                    let mut has_v = false;
                    let mut has_r = false;
                    let mut has_g = false;
                    let mut has_b = false;
                    for prop in &elem.props {
                        if !matches!(prop.kind, PlyPropKind::Scalar(_)) {
                            continue;
                        }
                        match prop.name.as_str() {
                            "nx" => has_nx = true,
                            "ny" => has_ny = true,
                            "nz" => has_nz = true,
                            "u" | "s" | "texture_u" => has_u = true,
                            "v" | "t" | "texture_v" => has_v = true,
                            "red" | "r" => has_r = true,
                            "green" | "g" => has_g = true,
                            "blue" | "b" => has_b = true,
                            _ => {}
                        }
                    }
                    has_norm = has_nx && has_ny && has_nz;
                    has_uv = has_u && has_v;
                    has_col = has_r && has_g && has_b;
                    if has_norm {
                        raw_norm.reserve(elem.count);
                    }
                    if has_uv {
                        raw_uv.reserve(elem.count);
                    }
                    if has_col {
                        raw_col.reserve(elem.count);
                    }

                    for _ in 0..elem.count {
                        let (mut x, mut y, mut z) = (f32::NAN, f32::NAN, f32::NAN);
                        let (mut nx, mut ny, mut nz) = (0.0f32, 0.0f32, 0.0f32);
                        let (mut u, mut v) = (0.0f32, 0.0f32);
                        let (mut r, mut g, mut b, mut a) = (255u8, 255u8, 255u8, 255u8);
                        for prop in &elem.props {
                            match prop.kind {
                                PlyPropKind::Scalar(sc) => {
                                    let val = sc.read_bin(body, &mut pos, be)?;
                                    match prop.name.as_str() {
                                        "x" => x = val as f32,
                                        "y" => y = val as f32,
                                        "z" => z = val as f32,
                                        "nx" => nx = val as f32,
                                        "ny" => ny = val as f32,
                                        "nz" => nz = val as f32,
                                        "u" | "s" | "texture_u" => u = val as f32,
                                        "v" | "t" | "texture_v" => v = val as f32,
                                        "red" | "r" => r = sc.color_to_u8(val),
                                        "green" | "g" => g = sc.color_to_u8(val),
                                        "blue" | "b" => b = sc.color_to_u8(val),
                                        "alpha" | "a" => a = sc.color_to_u8(val),
                                        _ => {}
                                    }
                                }
                                PlyPropKind::List { count: ct, item: it } => {
                                    let n = ct.read_bin(body, &mut pos, be)?.max(0.0) as usize;
                                    let skip = n.checked_mul(it.byte_size()).ok_or("PLY list overflow")?;
                                    if pos + skip > body.len() {
                                        return Err("Truncated binary PLY vertex list property".into());
                                    }
                                    pos += skip;
                                }
                            }
                        }
                        raw_pos.push(Vec3::new(x, y, z));
                        if has_norm {
                            raw_norm.push(Vec3::new(nx, ny, nz));
                        }
                        if has_uv {
                            raw_uv.push(Vec2::new(
                                if u.is_finite() { u } else { 0.0 },
                                if v.is_finite() { v } else { 0.0 },
                            ));
                        }
                        if has_col {
                            raw_col.push([r, g, b, a]);
                        }
                    }
                } else if elem.name == "face" {
                    let face_list_idx = elem
                        .props
                        .iter()
                        .position(|p| {
                            matches!(p.kind, PlyPropKind::List { .. })
                                && (p.name == "vertex_indices" || p.name == "vertex_index")
                        })
                        .or_else(|| {
                            elem.props
                                .iter()
                                .position(|p| matches!(p.kind, PlyPropKind::List { .. }))
                        });
                    for _ in 0..elem.count {
                        for (pi, prop) in elem.props.iter().enumerate() {
                            match prop.kind {
                                PlyPropKind::Scalar(sc) => {
                                    let _ = sc.read_bin(body, &mut pos, be)?;
                                }
                                PlyPropKind::List { count: ct, item: it } => {
                                    let n_raw = ct.read_bin(body, &mut pos, be)?;
                                    let n = if n_raw.is_finite() && n_raw >= 0.0 {
                                        n_raw as usize
                                    } else {
                                        0
                                    };
                                    if Some(pi) == face_list_idx && n >= 3 {
                                        let mut poly = Vec::with_capacity(n.min(64));
                                        for _ in 0..n {
                                            let iv = it.read_bin(body, &mut pos, be)?;
                                            if iv.is_finite() && iv >= 0.0 {
                                                poly.push(iv as usize);
                                            }
                                        }
                                        if poly.len() >= 3 {
                                            let root = poly[0];
                                            for i in 1..poly.len() - 1 {
                                                tri_indices.push([root, poly[i], poly[i + 1]]);
                                            }
                                        }
                                    } else {
                                        let skip = n.checked_mul(it.byte_size()).ok_or("PLY list overflow")?;
                                        if pos + skip > body.len() {
                                            return Err("Truncated binary PLY face list property".into());
                                        }
                                        pos += skip;
                                    }
                                }
                            }
                        }
                    }
                } else {
                    for _ in 0..elem.count {
                        for prop in &elem.props {
                            match prop.kind {
                                PlyPropKind::Scalar(sc) => {
                                    let _ = sc.read_bin(body, &mut pos, be)?;
                                }
                                PlyPropKind::List { count: ct, item: it } => {
                                    let n = ct.read_bin(body, &mut pos, be)?.max(0.0) as usize;
                                    let skip = n.checked_mul(it.byte_size()).ok_or("PLY list overflow")?;
                                    if pos + skip > body.len() {
                                        return Err("Truncated binary PLY element".into());
                                    }
                                    pos += skip;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if raw_pos.len() < 3 || tri_indices.is_empty() {
        return Err("PLY file contains no triangle faces".into());
    }

    // Auto-compute area-weighted smooth normals when absent.
    let smooth_normals: Option<Vec<Vec3>> = if !has_norm {
        let mut acc = vec![Vec3::ZERO; raw_pos.len()];
        for &[i0, i1, i2] in &tri_indices {
            if i0 >= raw_pos.len() || i1 >= raw_pos.len() || i2 >= raw_pos.len() {
                continue;
            }
            let (p0, p1, p2) = (raw_pos[i0], raw_pos[i1], raw_pos[i2]);
            if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() {
                continue;
            }
            let cross = (p1 - p0).cross(p2 - p0);
            let area2_sq = cross.length_squared();
            if area2_sq.is_finite() && area2_sq > 1e-24 {
                acc[i0] += cross;
                acc[i1] += cross;
                acc[i2] += cross;
            }
        }
        for n in &mut acc {
            let len_sq = n.length_squared();
            if len_sq.is_finite() && len_sq > 1e-24 {
                *n /= len_sq.sqrt();
            } else {
                *n = Vec3::ZERO;
            }
        }
        Some(acc)
    } else {
        None
    };

    let mut positions = Vec::with_capacity(tri_indices.len() * 3);
    let mut normals = Vec::with_capacity(tri_indices.len() * 3);
    let mut uvs = Vec::with_capacity(tri_indices.len() * 3);
    let mut corner_cols: Vec<[u8; 4]> = if has_col {
        Vec::with_capacity(tri_indices.len() * 3)
    } else {
        Vec::new()
    };

    for [i0, i1, i2] in tri_indices {
        if i0 >= raw_pos.len() || i1 >= raw_pos.len() || i2 >= raw_pos.len() {
            continue;
        }
        let (p0, p1, p2) = (raw_pos[i0], raw_pos[i1], raw_pos[i2]);
        if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() {
            continue;
        }
        let cross = (p1 - p0).cross(p2 - p0);
        let area2_sq = cross.length_squared();
        if !area2_sq.is_finite() || area2_sq <= 1e-24 {
            continue;
        }
        let flat_n = cross / area2_sq.sqrt();
        positions.extend_from_slice(&[p0, p1, p2]);
        for &vi in &[i0, i1, i2] {
            let n = if has_norm {
                raw_norm
                    .get(vi)
                    .copied()
                    .filter(|n| n.is_finite() && n.length_squared() > 1e-12)
                    .map(|n| n.normalize())
                    .unwrap_or(flat_n)
            } else {
                smooth_normals
                    .as_ref()
                    .and_then(|sn| sn.get(vi).copied())
                    .filter(|n| n.is_finite() && n.length_squared() > 1e-12)
                    .unwrap_or(flat_n)
            };
            normals.push(if n.is_finite() && n.length_squared() > 1e-12 {
                n
            } else {
                Vec3::Y
            });
            let uv = if has_uv {
                raw_uv.get(vi).copied().unwrap_or(Vec2::ZERO)
            } else {
                Vec2::ZERO
            };
            uvs.push(uv);
            if has_col {
                corner_cols.push(raw_col.get(vi).copied().unwrap_or([255, 255, 255, 255]));
            }
        }
    }

    if positions.is_empty() {
        return Err("PLY file contains no valid non-degenerate triangles".into());
    }

    let (colors, color) = if has_col && !corner_cols.is_empty() {
        let has_nonwhite = corner_cols.iter().any(|c| *c != [255, 255, 255, 255]);
        let first = corner_cols[0];
        let varies = corner_cols.iter().any(|c| *c != first);
        if has_nonwhite && varies {
            (corner_cols, Some([1.0, 1.0, 1.0]))
        } else if has_nonwhite {
            (
                Vec::new(),
                Some([
                    first[0] as f32 / 255.0,
                    first[1] as f32 / 255.0,
                    first[2] as f32 / 255.0,
                ]),
            )
        } else {
            (Vec::new(), None)
        }
    } else {
        (Vec::new(), None)
    };

    Ok(vec![default_imported_mesh(
        default_name.to_string(),
        positions,
        normals,
        uvs,
        colors,
        color,
    )])
}

#[cfg(test)]
mod gltf_import_tests {
    use super::*;

    fn pack_glb(json: &serde_json::Value, bin: &[u8]) -> Vec<u8> {
        let mut jb = serde_json::to_vec(json).unwrap();
        while jb.len() % 4 != 0 {
            jb.push(b' ');
        }
        let mut bb = bin.to_vec();
        while bb.len() % 4 != 0 {
            bb.push(0);
        }
        let total = 12 + 8 + jb.len() + 8 + bb.len();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(jb.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        out.extend_from_slice(&jb);
        out.extend_from_slice(&(bb.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        out.extend_from_slice(&bb);
        out
    }

    #[test]
    fn zero_quat_and_zero_blend_alpha_are_guarded() {
        let mut bin = Vec::new();
        for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [{
                "name": "Tri",
                "mesh": 0,
                "rotation": [0.0, 0.0, 0.0, 0.0]
            }],
            "materials": [{
                "alphaMode": "BLEND",
                "pbrMetallicRoughness": { "baseColorFactor": [1.0, 0.5, 0.25, 0.0] }
            }],
            "meshes": [{
                "primitives": [{
                    "attributes": { "POSITION": 0 },
                    "material": 0
                }]
            }],
            "accessors": [{
                "bufferView": 0,
                "componentType": 5126,
                "count": 3,
                "type": "VEC3"
            }],
            "bufferViews": [{
                "buffer": 0,
                "byteOffset": 0,
                "byteLength": bin.len()
            }],
            "buffers": [{ "byteLength": bin.len() }]
        });
        let glb = pack_glb(&json, &bin);
        let meshes = parse_gltf(Path::new("test.glb"), &glb).expect("parse guarded glb");
        assert_eq!(meshes.len(), 1);
        assert!(meshes[0].positions.iter().all(|p| p.is_finite()));
        assert!((meshes[0].alpha - 1.0).abs() < 1e-6);
    }

    /// Minimal clean-room v0 ATTRIBUTES encoder (literal 8-bit groups) for testing
    /// EXT_meshopt_compression roundtrips.
    fn encode_meshopt_v0_attrs(raw: &[u8], count: usize, stride: usize) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(0xA0); // v0 header
        let mut last = vec![0u8; stride];
        let max_block = ((8192 / stride) & !15).min(256);
        let mut off = 0usize;
        let zigzag8 = |v: u8| -> u8 {
            if (v & 0x80) != 0 {
                !(v << 1)
            } else {
                v << 1
            }
        };
        while off < count {
            let block = (count - off).min(max_block);
            let groups = (block + 15) / 16;
            let hdr_bytes = (groups + 3) / 4;
            for k in 0..stride {
                // Header: code 3 (8-bit literal) for every group.
                let mut hdr = vec![0u8; hdr_bytes];
                for g in 0..groups {
                    hdr[g / 4] |= 3u8 << ((g % 4) * 2);
                }
                out.extend_from_slice(&hdr);
                let mut prev = last[k];
                for i in 0..(groups * 16) {
                    if i < block {
                        let cur = raw[(off + i) * stride + k];
                        out.push(zigzag8(cur.wrapping_sub(prev)));
                        prev = cur;
                    } else {
                        out.push(0);
                    }
                }
                last[k] = prev;
            }
            off += block;
        }
        // Tail padding to >= 32 bytes, ending with zero baseline element of `stride` bytes.
        let tail_size = stride.max(32);
        out.resize(out.len() + tail_size, 0);
        out
    }

    #[test]
    fn meshopt_extension_returns_clear_error() {
        // 1. Valid EXT_meshopt_compression GLB with compressed ATTRIBUTES (positions)
        //    and compressed TRIANGLES (index buffer) decodes cleanly.
        let raw_pos_f32: [f32; 9] = [0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 3.0, 0.0];
        let mut raw_pos = Vec::with_capacity(36);
        for f in raw_pos_f32 {
            raw_pos.extend_from_slice(&f.to_le_bytes());
        }
        let enc_pos = encode_meshopt_v0_attrs(&raw_pos, 3, 12);

        // Encode triangle (0, 1, 2) using TRIANGLES mode (0xE1 header, code 0xF0 -> codeaux[0] = 0x00 -> (next, next, next) = (0,1,2)).
        let mut enc_idx = vec![0xE1u8, 0xF0u8];
        enc_idx.extend_from_slice(&[0u8; 16]); // 16-byte codeaux table (entry 0 = 0x00)

        let mut bin = Vec::new();
        let pos_off = 0usize;
        bin.extend_from_slice(&enc_pos);
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let idx_off = bin.len();
        bin.extend_from_slice(&enc_idx);

        let valid_json = serde_json::json!({
            "asset": { "version": "2.0" },
            "extensionsUsed": ["EXT_meshopt_compression"],
            "extensionsRequired": ["EXT_meshopt_compression"],
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [{ "name": "MeshoptTri", "mesh": 0 }],
            "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 }, "indices": 1 }] }],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
                { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" }
            ],
            "bufferViews": [
                {
                    "buffer": 1,
                    "byteOffset": 0,
                    "byteLength": 36,
                    "byteStride": 12,
                    "extensions": {
                        "EXT_meshopt_compression": {
                            "buffer": 0,
                            "byteOffset": pos_off,
                            "byteLength": enc_pos.len(),
                            "byteStride": 12,
                            "count": 3,
                            "mode": "ATTRIBUTES"
                        }
                    }
                },
                {
                    "buffer": 1,
                    "byteOffset": 36,
                    "byteLength": 6,
                    "extensions": {
                        "EXT_meshopt_compression": {
                            "buffer": 0,
                            "byteOffset": idx_off,
                            "byteLength": enc_idx.len(),
                            "byteStride": 2,
                            "count": 3,
                            "mode": "TRIANGLES"
                        }
                    }
                }
            ],
            "buffers": [
                { "byteLength": bin.len() },
                { "byteLength": 42, "extensions": { "EXT_meshopt_compression": { "fallback": true } } }
            ]
        });
        let glb = pack_glb(&valid_json, &bin);
        let meshes = parse_gltf(Path::new("opt_valid.glb"), &glb).expect("valid meshopt glb should decode");
        assert_eq!(meshes.len(), 1);
        assert_eq!(
            meshes[0].positions,
            vec![
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(2.0, 0.0, 0.0),
                Vec3::new(0.0, 3.0, 0.0),
            ]
        );

        // 2. Corrupt EXT_meshopt_compression header returns a clear error mentioning EXT_meshopt_compression.
        let corrupt_bin = [0xFFu8; 40];
        let corrupt_json = serde_json::json!({
            "asset": { "version": "2.0" },
            "extensionsRequired": ["EXT_meshopt_compression"],
            "bufferViews": [{
                "buffer": 0,
                "byteOffset": 0,
                "byteLength": 36,
                "extensions": {
                    "EXT_meshopt_compression": {
                        "buffer": 0,
                        "byteOffset": 0,
                        "byteLength": corrupt_bin.len(),
                        "byteStride": 12,
                        "count": 3,
                        "mode": "ATTRIBUTES"
                    }
                }
            }],
            "buffers": [{ "byteLength": corrupt_bin.len() }]
        });
        let corrupt_glb = pack_glb(&corrupt_json, &corrupt_bin);
        let err = parse_gltf(Path::new("opt_corrupt.glb"), &corrupt_glb)
            .err()
            .expect("corrupt meshopt should error");
        assert!(err.contains("EXT_meshopt_compression"), "{err}");
    }

    #[test]
    fn sparse_position_accessor_overrides_values() {
        // 3 zero-initialized vertices with sparse overrides on indices 1 and 2.
        let mut bin = Vec::new();
        // Sparse indices (u16): [1, 2]
        bin.extend_from_slice(&1u16.to_le_bytes());
        bin.extend_from_slice(&2u16.to_le_bytes());
        // Sparse values (2 * VEC3 f32): (2,0,0), (0,3,0)
        let val_off = bin.len();
        for f in [2.0f32, 0.0, 0.0, 0.0, 3.0, 0.0] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [{ "name": "SparseTri", "mesh": 0 }],
            "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 } }] }],
            "accessors": [{
                "componentType": 5126,
                "count": 3,
                "type": "VEC3",
                "sparse": {
                    "count": 2,
                    "indices": { "bufferView": 0, "byteOffset": 0, "componentType": 5123 },
                    "values": { "bufferView": 1, "byteOffset": 0 }
                }
            }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": 0, "byteLength": 4 },
                { "buffer": 0, "byteOffset": val_off, "byteLength": 24 }
            ],
            "buffers": [{ "byteLength": bin.len() }]
        });
        let glb = pack_glb(&json, &bin);
        let meshes = parse_gltf(Path::new("sparse.glb"), &glb).expect("parse sparse glb");
        assert_eq!(meshes[0].positions, vec![Vec3::ZERO, Vec3::new(2.0, 0.0, 0.0), Vec3::new(0.0, 3.0, 0.0)]);
    }

    #[test]
    fn skinned_gltf_preserves_bind_space_and_encodes_v4() {
        let mut bin = Vec::new();
        // Positions (3 * VEC3)
        let pos_off = bin.len();
        for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        // JOINTS_0 (3 * VEC4 u8)
        let j_off = bin.len();
        bin.extend_from_slice(&[0u8, 0, 0, 0, 0, 1, 0, 0, 1, 0, 0, 0]);
        // WEIGHTS_0 (3 * VEC4 f32)
        let w_off = bin.len();
        for f in [1.0f32, 0.0, 0.0, 0.0, 0.5, 0.5, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        // inverseBindMatrices (2 * MAT4)
        let ibm_off = bin.len();
        let ibm0 = Mat4::IDENTITY;
        let ibm1 = Mat4::from_translation(Vec3::new(0.0, -2.0, 0.0));
        for m in [ibm0, ibm1] {
            for f in m.to_cols_array() {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0, 1] }],
            "nodes": [
                { "name": "SkinnedMesh", "mesh": 0, "skin": 0, "translation": [99.0, 99.0, 99.0] },
                { "name": "RootBone", "children": [2] },
                { "name": "ChildBone", "translation": [0.0, 2.0, 0.0] }
            ],
            "skins": [{
                "joints": [1, 2],
                "skeleton": 1,
                "inverseBindMatrices": 3
            }],
            "meshes": [{
                "primitives": [{
                    "attributes": {
                        "POSITION": 0,
                        "JOINTS_0": 1,
                        "WEIGHTS_0": 2
                    }
                }]
            }],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
                { "bufferView": 1, "componentType": 5121, "count": 3, "type": "VEC4" },
                { "bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC4" },
                { "bufferView": 3, "componentType": 5126, "count": 2, "type": "MAT4" }
            ],
            "bufferViews": [
                { "buffer": 0, "byteOffset": pos_off, "byteLength": 36 },
                { "buffer": 0, "byteOffset": j_off, "byteLength": 12 },
                { "buffer": 0, "byteOffset": w_off, "byteLength": 48 },
                { "buffer": 0, "byteOffset": ibm_off, "byteLength": 128 }
            ],
            "buffers": [{ "byteLength": bin.len() }]
        });
        let glb = pack_glb(&json, &bin);
        let meshes = parse_gltf(Path::new("rig.glb"), &glb).expect("parse skinned glb");
        assert_eq!(meshes.len(), 1);
        // Bind-space vertex positions preserved (NOT shifted by node translation [99,99,99]).
        assert!((meshes[0].positions[0] - Vec3::ZERO).length() < 1e-5);
        let skin = meshes[0].skin.as_ref().expect("skin decoded");
        assert_eq!(skin.bones.len(), 2);
        assert_eq!(skin.bones[0].name, "RootBone");
        assert_eq!(skin.bones[0].parent, None);
        assert_eq!(skin.bones[1].name, "ChildBone");
        assert_eq!(skin.bones[1].parent, Some(0));
        assert!((skin.bones[1].pos - Vec3::new(0.0, 2.0, 0.0)).length() < 1e-5);

        // Round-trip through Roblox Mesh v4.00 skinned encoder.
        let v4 = mesh_data_to_v4_skinned(&meshes[0].positions, &meshes[0].normals, &meshes[0].uvs, &meshes[0].colors, skin);
        let parsed = rustudio_core::mesh::parse(&v4).expect("parse v4 from gltf skin");
        let ps = parsed.skin.expect("v4 skin present");
        assert_eq!(ps.bones.len(), 2);
        assert_eq!(ps.bones[1].name, "ChildBone");
    }

    #[test]
    fn active_scene_gpu_instancing_texture_transform_and_pbr_factors() {
        let mut bin = Vec::new();
        // 0: Positions (3 * VEC3)
        let pos_off = bin.len();
        for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        // 1: TEXCOORD_1 (3 * VEC2)
        let uv_off = bin.len();
        for f in [0.0f32, 0.0, 1.0, 0.0, 0.0, 1.0] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        // 2: Instance TRANSLATION (2 * VEC3)
        let tr_off = bin.len();
        for f in [10.0f32, 0.0, 0.0, 20.0, 0.0, 0.0] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [
                { "nodes": [0] },
                { "nodes": [1] }
            ],
            "nodes": [
                {
                    "name": "Instanced",
                    "mesh": 0,
                    "extensions": {
                        "EXT_mesh_gpu_instancing": {
                            "attributes": { "TRANSLATION": 2 }
                        }
                    }
                },
                { "name": "InactiveSceneNode", "mesh": 0 }
            ],
            "materials": [{
                "alphaMode": "MASK",
                "emissiveFactor": [0.2, 0.4, 0.6],
                "extensions": {
                    "KHR_materials_emissive_strength": { "emissiveStrength": 2.5 }
                },
                "pbrMetallicRoughness": {
                    "metallicFactor": 0.3,
                    "roughnessFactor": 0.7,
                    "baseColorTexture": {
                        "index": 0,
                        "extensions": {
                            "KHR_texture_transform": {
                                "offset": [0.5, 0.25],
                                "scale": [2.0, 4.0],
                                "texCoord": 1
                            }
                        }
                    }
                }
            }],
            "textures": [{ "source": 0 }],
            "images": [{ "uri": "data:application/octet-stream,%01%02%03" }],
            "meshes": [{
                "primitives": [{
                    "attributes": { "POSITION": 0, "TEXCOORD_1": 1 },
                    "material": 0
                }]
            }],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
                { "bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC2" },
                { "bufferView": 2, "componentType": 5126, "count": 2, "type": "VEC3" }
            ],
            "bufferViews": [
                { "buffer": 0, "byteOffset": pos_off, "byteLength": 36 },
                { "buffer": 0, "byteOffset": uv_off, "byteLength": 24 },
                { "buffer": 0, "byteOffset": tr_off, "byteLength": 24 }
            ],
            "buffers": [{ "byteLength": bin.len() }]
        });
        let glb = pack_glb(&json, &bin);
        let meshes = parse_gltf(Path::new("scene.glb"), &glb).expect("parse instanced glb");
        // Only active scene node (2 GPU instances); InactiveSceneNode is excluded.
        assert_eq!(meshes.len(), 2);
        assert_eq!(meshes[0].name, "Instanced_0");
        assert_eq!(meshes[1].name, "Instanced_1");
        assert!((meshes[0].positions[0] - Vec3::new(10.0, 0.0, 0.0)).length() < 1e-5);
        assert!((meshes[1].positions[0] - Vec3::new(20.0, 0.0, 0.0)).length() < 1e-5);
        // KHR_texture_transform applied to TEXCOORD_1: (1, 0) * (2, 4) + (0.5, 0.25) = (2.5, 0.25).
        assert!((meshes[0].uvs[1] - Vec2::new(2.5, 0.25)).length() < 1e-5);
        // Percent-encoded data URI decoded.
        assert_eq!(meshes[0].texture.as_deref(), Some(&[1u8, 2, 3][..]));
        // PBR / emissive / alphaMode fields populated.
        assert_eq!(meshes[0].alpha_mode, GltfAlphaMode::Mask);
        assert!((meshes[0].metallic_factor - 0.3).abs() < 1e-5);
        assert!((meshes[0].roughness_factor - 0.7).abs() < 1e-5);
        assert!((meshes[0].emissive_strength - 2.5).abs() < 1e-5);
        assert!((meshes[0].emissive_factor[2] - 0.6).abs() < 1e-5);

        // URL-safe base64 decoding (`-` and `_`).
        assert_eq!(decode_base64("-_8").unwrap(), vec![0xFB, 0xFF]);
    }

    #[test]
    fn rigid_mesh_parented_under_joint_synthesizes_skin() {
        let mut bin = Vec::new();
        for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [
                { "name": "RootJoint", "children": [1] },
                { "name": "HandJoint", "translation": [0.0, 2.0, 0.0], "children": [2] },
                { "name": "BatHolder", "translation": [0.5, 0.0, 0.0], "children": [3] },
                { "name": "BatMesh", "mesh": 0 }
            ],
            "skins": [{
                "joints": [0, 1],
                "skeleton": 0
            }],
            "meshes": [{
                "primitives": [{ "attributes": { "POSITION": 0 } }]
            }],
            "accessors": [{
                "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"
            }],
            "bufferViews": [{ "buffer": 0, "byteOffset": 0, "byteLength": 36 }],
            "buffers": [{ "byteLength": bin.len() }]
        });
        let glb = pack_glb(&json, &bin);
        let meshes = parse_gltf(Path::new("rigid_prop.glb"), &glb).expect("parse rigid prop glb");
        assert_eq!(meshes.len(), 1);
        let bat = &meshes[0];
        assert_eq!(bat.name, "BatMesh");
        let skin = bat.skin.as_ref().expect("rigid child of joint must synthesize skin");
        assert_eq!(skin.bones.len(), 2);
        assert_eq!(skin.bones[0].name, "RootJoint");
        assert_eq!(skin.bones[0].parent, None);
        assert_eq!(skin.bones[1].name, "HandJoint");
        assert_eq!(skin.bones[1].parent, Some(0));
        assert_eq!(skin.corner_bones.len(), 3);
        assert!(skin.corner_bones.iter().all(|b| *b == [1, 0, 0, 0]));
        assert!(skin.corner_weights.iter().all(|w| *w == [1.0, 0.0, 0.0, 0.0]));
        assert!((bat.positions[0] - Vec3::new(0.5, 2.0, 0.0)).length() < 1e-5);
    }

    #[test]
    fn granny_7_glb_bat_and_accessories_bind_to_parent_bones() {
        let path = Path::new(
            "/working_dir/c_9011c79f826bdb1d/user_uploaded_files/ttl=63d/user_uploaded/granny_7.glb",
        );
        if !path.exists() {
            return;
        }
        let bytes = std::fs::read(path).expect("read granny_7.glb");
        let meshes = parse_gltf(path, &bytes).expect("parse granny_7.glb");

        for bat_name in ["BatBloody_Blood_0", "BatBloody_ASHSEN_2_0"] {
            let m = meshes
                .iter()
                .find(|m| m.name == bat_name)
                .unwrap_or_else(|| panic!("missing mesh {bat_name}"));
            let skin = m
                .skin
                .as_ref()
                .unwrap_or_else(|| panic!("{bat_name} should have synthesized skin"));
            let target_idx = skin.corner_bones[0][0] as usize;
            assert_eq!(skin.bones[target_idx].name, "Bip01 R Hand_046");
            assert!(skin
                .corner_bones
                .iter()
                .all(|b| *b == [target_idx as u16, 0, 0, 0]));
            assert!(skin
                .corner_weights
                .iter()
                .all(|w| *w == [1.0, 0.0, 0.0, 0.0]));
            // Verify vertices and bones are in realistic glTF world space near Granny's right hand.
            let centroid = m.positions.iter().copied().fold(Vec3::ZERO, |a, b| a + b)
                / (m.positions.len() as f32);
            let hand_pos = skin.bones[target_idx].pos;
            let dist = (centroid - hand_pos).length();
            assert!(
                dist < 3.0,
                "{bat_name} centroid {centroid:?} too far ({dist}) from Bip01 R Hand_046 {hand_pos:?}"
            );
            // Verify rigid-body Bone.CFrame composition matches every bone's world bind pose.
            let mut composed_rot = vec![Mat3::IDENTITY; skin.bones.len()];
            let mut composed_pos = vec![Vec3::ZERO; skin.bones.len()];
            for (bi, b) in skin.bones.iter().enumerate() {
                if let Some(pi) = b.parent {
                    composed_rot[bi] = composed_rot[pi] * b.local_rot;
                    composed_pos[bi] = composed_pos[pi] + composed_rot[pi] * b.local_pos;
                } else {
                    composed_rot[bi] = b.rot;
                    composed_pos[bi] = b.pos;
                }
                assert!(
                    (composed_pos[bi] - b.pos).length() < 1e-3,
                    "{bat_name} bone {} composed pos {:?} != bind pos {:?}",
                    b.name, composed_pos[bi], b.pos
                );
            }
        }

        for head_prop in ["Hair_HairMap1_0", "Eyes_Eye_0"] {
            let m = meshes
                .iter()
                .find(|m| m.name == head_prop)
                .unwrap_or_else(|| panic!("missing mesh {head_prop}"));
            let skin = m
                .skin
                .as_ref()
                .unwrap_or_else(|| panic!("{head_prop} should have synthesized skin"));
            let target_idx = skin.corner_bones[0][0] as usize;
            assert_eq!(skin.bones[target_idx].name, "Bip01 Head_020");
        }
    }

    #[test]
    fn granny_7_glb_skinned_body_aligns_with_head_and_roundtrips_v4() {
        let path = Path::new(
            "/working_dir/c_9011c79f826bdb1d/user_uploaded_files/ttl=63d/user_uploaded/granny_7.glb",
        );
        if !path.exists() {
            return;
        }
        let bytes = std::fs::read(path).expect("read granny_7.glb");
        let meshes = parse_gltf(path, &bytes).expect("parse granny_7.glb");

        let body = meshes
            .iter()
            .find(|m| m.name == "Object_13" || m.name == "Granny_GrannyBakeLight11_0")
            .expect("missing skinned body mesh");
        let eyes = meshes
            .iter()
            .find(|m| m.name == "Eyes_Eye_0")
            .expect("missing Eyes_Eye_0");
        let hat = meshes
            .iter()
            .find(|m| m.name == "PREFAB_Hat_Santa1_MAT_Hat_Santa_0")
            .expect("missing PREFAB_Hat_Santa1_MAT_Hat_Santa_0");
        let skin = body.skin.as_ref().expect("body should be skinned");
        assert!(skin.bones.len() >= 62, "expected >=62 bones, got {}", skin.bones.len());

        // Every bone must have a proper SO(3) rotation (det ~ +1, including scale=[-1,-1,-1] nubs).
        for b in &skin.bones {
            let det = b.rot.determinant();
            assert!(
                (det - 1.0).abs() < 1e-3,
                "bone {} has non-SO(3) determinant {det}",
                b.name
            );
        }

        let bbox_y = |pts: &[Vec3]| -> (f32, f32) {
            let lo = pts.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
            let hi = pts.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max);
            (lo, hi)
        };
        let (body_min_y, body_max_y) = bbox_y(&body.positions);
        let (eyes_min_y, eyes_max_y) = bbox_y(&eyes.positions);
        let (_hat_min_y, hat_max_y) = bbox_y(&hat.positions);
        let head_bone_idx = skin
            .bones
            .iter()
            .position(|b| b.name == "Bip01 Head_020")
            .expect("missing Bip01 Head_020");
        let head_bone_y = skin.bones[head_bone_idx].pos.y;

        // Body top Y must reach above Bip01 Head_020 and encompass Eyes_Eye_0 (not squished to waist).
        assert!(
            body_max_y > head_bone_y + 0.004 && body_max_y >= eyes_min_y && body_max_y <= hat_max_y + 0.005,
            "body Y [{body_min_y:.5}, {body_max_y:.5}] failed to reach head_bone_y={head_bone_y:.5} / eyes=[{eyes_min_y:.5}, {eyes_max_y:.5}]"
        );

        // Head-weighted vertices specifically must sit at head height, not waist height.
        let mut head_v_min = f32::INFINITY;
        let mut head_v_max = f32::NEG_INFINITY;
        let mut head_v_count = 0usize;
        for (i, &p) in body.positions.iter().enumerate() {
            if skin.corner_bones[i][0] as usize == head_bone_idx && skin.corner_weights[i][0] > 0.5 {
                head_v_min = head_v_min.min(p.y);
                head_v_max = head_v_max.max(p.y);
                head_v_count += 1;
            }
        }
        assert!(head_v_count > 100);
        assert!(
            head_v_min >= head_bone_y - 0.004 && head_v_max >= eyes_max_y - 0.002,
            "head-weighted verts Y [{head_v_min:.5}, {head_v_max:.5}] misaligned with head_bone_y={head_bone_y:.5} / eyes_max_y={eyes_max_y:.5}"
        );

        // Right-finger vertices must sit near right-finger bone Y (no upward spike to head height).
        let rfinger_idx = skin
            .bones
            .iter()
            .position(|b| b.name == "SlendrinaMom R Finger21_054")
            .expect("missing SlendrinaMom R Finger21_054");
        let rfinger_bone_y = skin.bones[rfinger_idx].pos.y;
        let mut rf_max = f32::NEG_INFINITY;
        for (i, &p) in body.positions.iter().enumerate() {
            if skin.corner_bones[i][0] as usize == rfinger_idx && skin.corner_weights[i][0] > 0.5 {
                rf_max = rf_max.max(p.y);
            }
        }
        assert!(
            (rf_max - rfinger_bone_y).abs() < 0.005,
            "R Finger21 verts max Y {rf_max:.5} spiked away from bone Y {rfinger_bone_y:.5}"
        );

        // Round-trip all 63 bones, positions, bone indices, and weights through v4 skinned encoding.
        let v4 = mesh_data_to_v4_skinned(&body.positions, &body.normals, &body.uvs, &body.colors, skin);
        let parsed = rustudio_core::mesh::parse(&v4).expect("parse v4 skinned granny_7");
        assert_eq!(parsed.positions.len(), body.positions.len());
        let pskin = parsed.skin.expect("parsed v4 mesh missing skin");
        assert_eq!(pskin.bones.len(), skin.bones.len());
        for (orig, rt) in skin.bones.iter().zip(pskin.bones.iter()) {
            assert_eq!(orig.name, rt.name);
            assert_eq!(orig.parent, rt.parent);
            assert!((orig.pos - rt.pos).length() < 1e-5, "bone {} pos drift", orig.name);
            assert!(orig.rot.abs_diff_eq(rt.rot, 1e-5), "bone {} rot drift", orig.name);
        }
        for (i, (&p_orig, &p_rt)) in body.positions.iter().zip(parsed.positions.iter()).enumerate() {
            assert!((p_orig - p_rt).length() < 1e-5, "vert {i} pos drift");
        }
        assert_eq!(pskin.corner_bones.len(), skin.corner_bones.len());
        for i in 0..skin.corner_bones.len() {
            let w_sum: f32 = pskin.corner_weights[i].iter().sum();
            assert!((w_sum - 1.0).abs() < 1e-3, "vert {i} weight sum {w_sum}");
            for k in 0..4 {
                let w_orig = skin.corner_weights[i][k];
                let w_rt = pskin.corner_weights[i][k];
                assert!(
                    (w_orig - w_rt).abs() <= (1.0 / 255.0) + 1e-4,
                    "vert {i} slot {k} weight drift: {w_orig} vs {w_rt}"
                );
                if w_rt > 0.0 {
                    assert_eq!(
                        pskin.corner_bones[i][k], skin.corner_bones[i][k],
                        "vert {i} slot {k} bone index mismatch across >26-bone subset chunking"
                    );
                }
            }
        }
    }
    #[test]
    fn granny_7_glb_all_submeshes_align_to_exact_rest_pose() {
        let path = Path::new(
            "/working_dir/c_9011c79f826bdb1d/user_uploaded_files/ttl=63d/user_uploaded/granny_7.glb",
        );
        if !path.exists() {
            return;
        }
        let bytes = std::fs::read(path).expect("read granny_7.glb");
        let meshes = parse_gltf(path, &bytes).expect("parse granny_7.glb");

        let find = |name: &str| {
            meshes
                .iter()
                .find(|m| m.name == name)
                .unwrap_or_else(|| panic!("missing mesh {name}"))
        };
        let aabb = |pts: &[Vec3]| -> (Vec3, Vec3) {
            let mut lo = Vec3::splat(f32::INFINITY);
            let mut hi = Vec3::splat(f32::NEG_INFINITY);
            for &p in pts {
                lo = lo.min(p);
                hi = hi.max(p);
            }
            (lo, hi)
        };

        let body = meshes
            .iter()
            .find(|m| m.name == "Object_13" || m.name == "Granny_GrannyBakeLight11_0")
            .expect("missing skinned body mesh");
        let eyes = find("Eyes_Eye_0");
        let eyes_lock = find("EyesLock_Skin_0");
        let teeth_u = find("Tand_TandUppe_0");
        let teeth_l = find("Tand_TandNere_0");
        let hair = find("Hair_HairMap1_0");
        let hat = find("PREFAB_Hat_Santa1_MAT_Hat_Santa_0");
        let lleg = find("GrannyLleg2_GrannyLeg_0");
        let rleg = find("GrannyRleg2_GrannyLeg_0");
        let bat_blood = find("BatBloody_Blood_0");
        let bat_wood = find("BatBloody_ASHSEN_2_0");

        let skin = body.skin.as_ref().expect("body must be skinned");
        let head_idx = skin
            .bones
            .iter()
            .position(|b| b.name == "Bip01 Head_020")
            .expect("missing Bip01 Head_020");
        let lhand_idx = skin
            .bones
            .iter()
            .position(|b| b.name == "Bip01 L Hand_027")
            .expect("missing Bip01 L Hand_027");
        let rhand_idx = skin
            .bones
            .iter()
            .position(|b| b.name == "Bip01 R Hand_046")
            .expect("missing Bip01 R Hand_046");

        let head_verts: Vec<Vec3> = body
            .positions
            .iter()
            .enumerate()
            .filter(|&(i, _)| skin.corner_bones[i][0] as usize == head_idx && skin.corner_weights[i][0] > 0.5)
            .map(|(_, &p)| p)
            .collect();
        let (head_lo, head_hi) = aabb(&head_verts);
        let (eyes_lo, eyes_hi) = aabb(&eyes.positions);
        let (eyes_lock_lo, _eyes_lock_hi) = aabb(&eyes_lock.positions);
        let (tu_lo, tu_hi) = aabb(&teeth_u.positions);
        let (tl_lo, tl_hi) = aabb(&teeth_l.positions);
        let (hair_lo, hair_hi) = aabb(&hair.positions);
        let (hat_lo, hat_hi) = aabb(&hat.positions);
        let (body_lo, body_hi) = aabb(&body.positions);
        let (lleg_lo, _) = aabb(&lleg.positions);
        let (rleg_lo, _) = aabb(&rleg.positions);
        let (bat_b_lo, bat_b_hi) = aabb(&bat_blood.positions);
        let (bat_w_lo, bat_w_hi) = aabb(&bat_wood.positions);

        // Granny faces -X: nose tip (head_lo.x) must project IN FRONT of eyes and teeth
        // (regression guard against 3-cycle [1,2,0] X compression that pushed eyes/teeth out in front).
        assert!(
            head_lo.x < eyes_lo.x - 0.0005,
            "eyes jutting out in front of face: head_lo.x={:.5} vs eyes_lo.x={:.5}",
            head_lo.x,
            eyes_lo.x
        );
        assert!(
            head_lo.x < eyes_lock_lo.x - 0.0005,
            "EyesLock jutting out in front of face: head_lo.x={:.5} vs eyes_lock_lo.x={:.5}",
            head_lo.x,
            eyes_lock_lo.x
        );
        assert!(
            head_lo.x < tu_lo.x - 0.0005 && head_lo.x < tl_lo.x - 0.0005,
            "teeth jutting out in front of face: head_lo.x={:.5} vs teeth_u={:.5} teeth_l={:.5}",
            head_lo.x,
            tu_lo.x,
            tl_lo.x
        );
        // Eyes and teeth must sit strictly inside the head's Y and Z envelopes.
        assert!(
            eyes_lo.y > head_lo.y && eyes_hi.y < head_hi.y && eyes_lo.z > head_lo.z && eyes_hi.z < head_hi.z,
            "eyes [{eyes_lo:?}, {eyes_hi:?}] outside head [{head_lo:?}, {head_hi:?}]"
        );
        assert!(
            tu_lo.y > head_lo.y && tu_hi.y < head_hi.y && tl_lo.y > head_lo.y && tl_hi.y < head_hi.y,
            "teeth Y outside head Y [{:.5}, {:.5}]",
            head_lo.y,
            head_hi.y
        );
        // Back of head and width must align tightly with Hair (within 0.0005 world units = 0.05 studs at 100x).
        assert!(
            (head_hi.x - hair_hi.x).abs() < 0.0005,
            "head back X {:.5} drifted from hair back X {:.5}",
            head_hi.x,
            hair_hi.x
        );
        assert!(
            (head_lo.z - hair_lo.z).abs() < 0.0005 && (head_hi.z - hair_hi.z).abs() < 0.0005,
            "head Z [{:.5}, {:.5}] drifted from hair Z [{:.5}, {:.5}]",
            head_lo.z,
            head_hi.z,
            hair_lo.z,
            hair_hi.z
        );
        // Crown of head must sit right under the Santa hat rim (within 0.001 of 0.1657).
        assert!(
            head_hi.y > hat_lo.y && head_hi.y < hat_hi.y && (head_hi.y - 0.16571).abs() < 0.0004,
            "head top Y {:.5} misaligned with hat [{:.5}, {:.5}]",
            head_hi.y,
            hat_lo.y,
            hat_hi.y
        );
        // Body feet must align closely with rigid leg meshes (within 0.0008 world units).
        assert!(
            (body_lo.y - lleg_lo.y).abs() < 0.0008 && (body_lo.y - rleg_lo.y).abs() < 0.0008,
            "body bottom Y {:.5} drifted from legs ({:.5}, {:.5})",
            body_lo.y,
            lleg_lo.y,
            rleg_lo.y
        );
        assert!(body_hi.y >= head_hi.y - 1e-5);
        // Hand vertices must stay tightly centered on L/R hand bones (within 0.0006 world units).
        for (h_idx, h_name) in [(lhand_idx, "L Hand"), (rhand_idx, "R Hand")] {
            let pts: Vec<Vec3> = body
                .positions
                .iter()
                .enumerate()
                .filter(|&(i, _)| skin.corner_bones[i][0] as usize == h_idx && skin.corner_weights[i][0] > 0.5)
                .map(|(_, &p)| p)
                .collect();
            let ctr = pts.iter().copied().fold(Vec3::ZERO, |a, b| a + b) / (pts.len() as f32);
            let dist = (ctr - skin.bones[h_idx].pos).length();
            assert!(
                dist < 0.0006,
                "{h_name} verts centroid {ctr:?} drifted {dist:.5} from bone {:?}",
                skin.bones[h_idx].pos
            );
        }
        // Bat parts must share exact glTF world coordinates near the right hand.
        assert!(
            (bat_b_hi - bat_w_hi).length() < 0.01 && (bat_b_lo.y - bat_w_lo.y).abs() < 0.005,
            "bat submeshes misaligned: blood=[{bat_b_lo:?},{bat_b_hi:?}] wood=[{bat_w_lo:?},{bat_w_hi:?}]"
        );
    }

    #[test]
    fn permuted_ibm_scale_fix_uses_exact_scene_node_pivot_and_2cycle_fallback() {
        // Synthetic skinned mesh with non-uniform scale S = [0.8, 0.7, 1.4] and a -90 deg X
        // rotation (Y<->Z swap) around a non-zero world pivot P0 = [10, 5, -2].
        let s_ibm = Vec3::new(0.8, 0.7, 1.4);
        let s_mesh = Vec3::new(0.8, 1.4, 0.7); // perm = [0, 2, 1]
        let p0 = Vec3::new(10.0, 5.0, -2.0);
        let world_scale = 0.01f32;
        // Bind-pose joint world positions (standing along Y, spread along Z, thin along X)
        let joint_world_pos = [
            p0 + Vec3::new(0.0, 0.0, 0.0),
            p0 + Vec3::new(0.0, 0.5, 0.0),
            p0 + Vec3::new(0.0, 1.0, 0.0),
            p0 + Vec3::new(0.0, 0.8, 0.4),
            p0 + Vec3::new(0.0, 0.8, -0.4),
        ];
        // Build IBMs with scale s_ibm and world scale 0.01: W_j * IBM_j = diag(0.01 * s_ibm)
        let mut ibms = Vec::new();
        let mut rest_skin_mats = Vec::new();
        let mut bones = Vec::new();
        let mut world_xforms = HashMap::new();
        let mut node_parents = HashMap::new();
        let mut joint_to_bone = HashMap::new();
        for (i, &jw) in joint_world_pos.iter().enumerate() {
            let w_j = Mat4::from_scale_rotation_translation(Vec3::splat(world_scale), Quat::IDENTITY, jw);
            let m_bind = Mat4::from_scale(s_ibm * world_scale);
            let ibm = w_j.inverse() * m_bind;
            ibms.push(ibm);
            rest_skin_mats.push(w_j * ibm);
            world_xforms.insert(i + 1, w_j);
            joint_to_bone.insert(i + 1, i);
            if i > 0 {
                node_parents.insert(i + 1, 1);
            }
            bones.push(ImportedBone {
                name: format!("J{i}"),
                parent: if i == 0 { None } else { Some(0) },
                rot: Mat3::IDENTITY,
                pos: jw,
                local_rot: Mat3::IDENTITY,
                local_pos: if i == 0 { jw } else { jw - joint_world_pos[0] },
            });
        }
        // Build vertices with permuted scale around p0: v_raw = origin + (p_world - p0) / (world_scale * s_mesh)
        let origin_in_mesh = p0 / (s_ibm * world_scale);
        let mut raw_pos = Vec::new();
        let mut joints_attr = Vec::new();
        let mut weights_attr = Vec::new();
        for (ji, &jw) in joint_world_pos.iter().enumerate() {
            // Add slight front/back X offset to mimic a humanoid body (testing 2-cycle vs 3-cycle!)
            let x_off = if ji == 0 { -0.05 } else { 0.02 };
            let target_w = jw + Vec3::new(x_off, 0.0, 0.0);
            let v_raw = origin_in_mesh + (target_w - p0) / (s_mesh * world_scale);
            raw_pos.push(v_raw);
            joints_attr.push([ji as u16, 0, 0, 0]);
            weights_attr.push([1.0, 0.0, 0.0, 0.0]);
        }
        let skin_ref = ParsedGltfSkin {
            bones,
            rest_skin_mats: rest_skin_mats.clone(),
            ibms,
            joint_to_bone,
            orig_joint_count: 5,
            ibm_scale_fix: None,
        };

        // Case 1: Scene node 0 carries the source non-uniform scale + -90 deg X rotation at P0.
        let q_neg90_x = Quat::from_rotation_x(-std::f32::consts::FRAC_PI_2);
        let nodes = vec![serde_json::json!({
            "name": "SourceMeshNode",
            "rotation": [q_neg90_x.x, q_neg90_x.y, q_neg90_x.z, q_neg90_x.w],
            "scale": [s_ibm.x, s_ibm.y, s_ibm.z]
        })];
        world_xforms.insert(0, Mat4::from_scale_rotation_translation(s_ibm * world_scale, q_neg90_x, p0));

        let fix = detect_permuted_ibm_scale_fix(
            &raw_pos,
            &joints_attr,
            &weights_attr,
            &skin_ref,
            &nodes,
            &node_parents,
            &world_xforms,
        )
        .expect("must detect exact scene-node permuted IBM scale fix");
        for (ji, &jw) in joint_world_pos.iter().enumerate() {
            let x_off = if ji == 0 { -0.05 } else { 0.02 };
            let expected_w = jw + Vec3::new(x_off, 0.0, 0.0);
            let got_w = (rest_skin_mats[ji] * fix).transform_point3(raw_pos[ji]);
            assert!(
                (got_w - expected_w).length() < 1e-4,
                "joint {ji} world pos mismatch: got {got_w:?} vs expected {expected_w:?}"
            );
        }

        // Case 2: Source node stripped — fallback must still select 2-cycle [0,2,1] (k.x == 1.0).
        let fix_fallback = detect_permuted_ibm_scale_fix(
            &raw_pos,
            &joints_attr,
            &weights_attr,
            &skin_ref,
            &[],
            &node_parents,
            &world_xforms,
        )
        .expect("fallback must detect 2-cycle permutation when source node is stripped");
        assert!(
            (fix_fallback.x_axis.x - 1.0).abs() < 1e-4,
            "fallback must keep unchanged X axis at scale 1.0, got {}",
            fix_fallback.x_axis.x
        );
    }

    #[test]
    fn crying_slendrina_glb_all_meshes_and_animation_align() {
        let p = Path::new("/working_dir/c_9011c79f826bdb1d/user_uploaded_files/ttl=63d/user_uploaded/crying_slendrina_mom_bed.glb");
        if !p.exists() {
            return;
        }
        let bytes = std::fs::read(p).expect("read glb");
        let meshes = parse_gltf(p, &bytes).expect("parse_gltf crying_slendrina_mom_bed.glb");
        assert_eq!(meshes.len(), 6, "expected 6 skinned meshes");
        // Verify all 6 meshes (including 1-joint eyes/face/hair) lie within the body bounding box + small margin
        let mut body_min = Vec3::splat(f32::MAX);
        let mut body_max = Vec3::splat(f32::MIN);
        for m in &meshes[..2] {
            for &pt in &m.positions {
                body_min = body_min.min(pt);
                body_max = body_max.max(pt);
            }
        }
        let diag = (body_max - body_min).length();
        for m in &meshes {
            let mut m_min = Vec3::splat(f32::MAX);
            let mut m_max = Vec3::splat(f32::MIN);
            for &pt in &m.positions {
                assert!(pt.is_finite(), "non-finite vertex in {}", m.name);
                m_min = m_min.min(pt);
                m_max = m_max.max(pt);
            }
            let center = (m_min + m_max) * 0.5;
            let body_center = (body_min + body_max) * 0.5;
            assert!(
                (center - body_center).length() < diag * 1.2,
                "mesh {} drifted away from body: center={center:?}, body_center={body_center:?}, diag={diag}",
                m.name
            );
        }
        let clips = crate::import_studio::parse_gltf_animations(&bytes, p.parent(), None)
            .expect("parse_gltf_animations crying_slendrina_mom_bed.glb");
        assert!(!clips.is_empty(), "expected at least 1 animation clip");
        assert!(!clips[0].frames.is_empty(), "expected keyframes in clip {}", clips[0].name);
        assert!(!clips[0].bones.is_empty(), "expected bones in clip {}", clips[0].name);
    }

    fn make_tiny_png(rgba: [u8; 4]) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba(rgba));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .expect("encode tiny png");
        out
    }

    #[test]
    fn obj_mtl_selection_export_writes_only_selected_parts_and_valid_png_textures() {
        use rbx_dom_weak::{types::Variant, InstanceBuilder};
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(1);

        let mut doc = Document::new_place();
        let ws = doc.default_parent();

        let tex_mesh_id = "rbxtemp://rustudio/import/test_export/mesh_tex_1";
        let tex_sa_id = "rbxtemp://rustudio/import/test_export/sa_tex_2";
        let tex_decal_id = "rbxtemp://rustudio/import/test_export/decal_tex_3";
        rustudio_core::assets::register_generated(tex_mesh_id, make_tiny_png([255, 0, 0, 255]));
        rustudio_core::assets::register_generated(tex_sa_id, make_tiny_png([0, 255, 0, 255]));
        rustudio_core::assets::register_generated(tex_decal_id, make_tiny_png([0, 0, 255, 255]));

        // Selected Model containing a MeshPart with TextureID, a Part with SurfaceAppearance,
        // and a Part with a Decal.
        let model = doc.insert(ws, InstanceBuilder::new("Model").with_name("HeroModel"));
        let _mesh_part = doc.insert(
            model,
            InstanceBuilder::new("MeshPart")
                .with_name("TexturedMesh")
                .with_property("TextureID", Variant::ContentId(tex_mesh_id.into())),
        );
        let sa_part = doc.insert(model, InstanceBuilder::new("Part").with_name("SurfacePart"));
        let _sa = doc.insert(
            sa_part,
            InstanceBuilder::new("SurfaceAppearance")
                .with_name("SurfaceAppearance")
                .with_property("ColorMap", Variant::ContentId(tex_sa_id.into())),
        );
        let decal_part = doc.insert(model, InstanceBuilder::new("Part").with_name("DecalPart"));
        let _decal = doc.insert(
            decal_part,
            InstanceBuilder::new("Decal")
                .with_name("LogoDecal")
                .with_property("Texture", Variant::ContentId(tex_decal_id.into())),
        );

        // Unselected sibling Part outside HeroModel must NOT be exported.
        let _outside = doc.insert(ws, InstanceBuilder::new("Part").with_name("OutsidePart"));
        let empty_folder = doc.insert(ws, InstanceBuilder::new("Folder").with_name("EmptyFolder"));

        let mut scene = Scene::default();
        scene.sync(&mut doc);

        assert!(selection_has_parts(&doc, &scene, &[model]));
        assert!(!selection_has_parts(&doc, &scene, &[empty_folder]));
        assert!(!selection_has_parts(&doc, &scene, &[]));

        let parts = collect_parts(&doc, &scene, &[model]);
        assert_eq!(parts.len(), 3, "only the 3 parts inside HeroModel should be collected");
        assert!(parts.iter().all(|p| p.name != "OutsidePart"));
        assert!(parts.iter().all(|p| p.diffuse_texture.is_some()), "all 3 texture sources must resolve");

        let tmp = std::env::temp_dir().join(format!(
            "rustudio_obj_sel_test_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let obj_path = tmp.join("HeroModel.obj");

        write_obj(&obj_path, &parts).expect("write_obj");

        let obj_text = std::fs::read_to_string(&obj_path).expect("read obj");
        assert!(obj_text.contains("mtllib HeroModel.mtl"));
        assert!(obj_text.contains("TexturedMesh"));
        assert!(obj_text.contains("SurfacePart"));
        assert!(obj_text.contains("DecalPart"));
        assert!(!obj_text.contains("OutsidePart"));

        let mtl_path = obj_path.with_extension("mtl");
        let mtl_text = std::fs::read_to_string(&mtl_path).expect("read mtl");
        let map_kd_files: Vec<&str> = mtl_text
            .lines()
            .filter_map(|l| l.strip_prefix("map_Kd "))
            .collect();
        assert_eq!(map_kd_files.len(), 3, "each textured part must have a map_Kd entry: {mtl_text}");
        for tex_file in &map_kd_files {
            let tex_path = tmp.join(tex_file);
            let bytes = std::fs::read(&tex_path).unwrap_or_else(|e| panic!("missing {tex_file}: {e}"));
            assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "{tex_file} must be a valid PNG");
            let decoded = image::load_from_memory(&bytes).expect("decode exported PNG");
            assert_eq!((decoded.width(), decoded.height()), (2, 2));
        }

        // Also verify GLB export embeds textures and round-trips cleanly.
        let glb_path = tmp.join("HeroModel.glb");
        write_gltf(&glb_path, &parts).expect("write_gltf");
        let glb_bytes = std::fs::read(&glb_path).expect("read glb");
        let imported = parse_gltf(&glb_path, &glb_bytes).expect("parse exported glb");
        assert_eq!(imported.len(), 3);
        assert!(imported.iter().all(|m| m.texture.is_some()));

        let _ = std::fs::remove_dir_all(&tmp);
        rustudio_core::assets::unregister_generated(tex_mesh_id);
        rustudio_core::assets::unregister_generated(tex_sa_id);
        rustudio_core::assets::unregister_generated(tex_decal_id);
    }

    #[test]
    fn gltf_missing_normals_auto_computes_smooth_indexed_normals() {
        // Two triangles sharing edge (0,0,0)-(1,0,0) bent at 90 degrees:
        // tri0 in XY plane (normal +Z), tri1 in XZ plane (normal +Y).
        // Shared vertices 0 and 1 should receive smooth unit normals pointing toward (0, +1, +1).normalize().
        let mut bin = Vec::new();
        let verts: [[f32; 3]; 4] = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, -1.0],
        ];
        for v in verts {
            for f in v {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        let idx_off = bin.len();
        for idx in [0u16, 1, 2, 0, 1, 3] {
            bin.extend_from_slice(&idx.to_le_bytes());
        }
        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [{ "name": "NoNormals", "mesh": 0 }],
            "meshes": [{
                "primitives": [{
                    "attributes": { "POSITION": 0 },
                    "indices": 1
                }]
            }],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3" },
                { "bufferView": 1, "componentType": 5123, "count": 6, "type": "SCALAR" }
            ],
            "bufferViews": [
                { "buffer": 0, "byteOffset": 0, "byteLength": 48 },
                { "buffer": 0, "byteOffset": idx_off, "byteLength": 12 }
            ],
            "buffers": [{ "byteLength": bin.len() }]
        });
        let glb = pack_glb(&json, &bin);
        let meshes = parse_gltf(Path::new("no_normals.glb"), &glb).expect("parse glb without normals");
        assert_eq!(meshes.len(), 1);
        assert_eq!(meshes[0].positions.len(), 6);
        assert_eq!(meshes[0].normals.len(), 6);
        for n in &meshes[0].normals {
            assert!(n.is_finite(), "normal must be finite: {n:?}");
            assert!((n.length() - 1.0).abs() < 1e-4, "normal must be unit length, got {n:?}");
        }
        // Vertex 0 is shared by both faces, so its smooth normal is (0, 1, 1).normalize().
        let expected_shared = Vec3::new(0.0, 1.0, 1.0).normalize();
        assert!(
            (meshes[0].normals[0] - expected_shared).length() < 1e-4,
            "expected smooth normal {expected_shared:?}, got {:?}",
            meshes[0].normals[0]
        );
    }

    #[test]
    fn gltf_non_indexed_triangle_strip_fan_and_base64_spec_gloss_material() {
        // Non-indexed TRIANGLE_STRIP (mode 5) with 4 vertices -> 2 triangles,
        // plus a TRIANGLE_FAN (mode 6) primitive with 4 vertices -> 2 triangles,
        // using KHR_materials_pbrSpecularGlossiness and a data:image/png;base64,... URI.
        let mut bin = Vec::new();
        for f in [
            0.0f32, 0.0, 0.0,
            1.0, 0.0, 0.0,
            0.0, 1.0, 0.0,
            1.0, 1.0, 0.0,
        ] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        let fan_off = bin.len();
        for f in [
            0.0f32, 0.0, 0.0,
            1.0, 0.0, 0.0,
            1.0, 1.0, 0.0,
            0.0, 1.0, 0.0,
        ] {
            bin.extend_from_slice(&f.to_le_bytes());
        }
        // "PNG!" in base64 -> "UE5HIQ=="
        let data_uri = "DATA:image/png;base64,UE5HIQ==";
        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [{ "name": "StripAndFan", "mesh": 0 }],
            "materials": [{
                "extensions": {
                    "KHR_materials_pbrSpecularGlossiness": {
                        "diffuseFactor": [0.8, 0.4, 0.2, 1.0],
                        "glossinessFactor": 0.25,
                        "diffuseTexture": { "index": 0 }
                    }
                }
            }],
            "textures": [{ "source": 0 }],
            "images": [{ "uri": data_uri }],
            "meshes": [{
                "primitives": [
                    { "attributes": { "POSITION": 0 }, "mode": 5, "material": 0 },
                    { "attributes": { "POSITION": 1 }, "mode": 6, "material": 0 }
                ]
            }],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3" },
                { "bufferView": 1, "componentType": 5126, "count": 4, "type": "VEC3" }
            ],
            "bufferViews": [
                { "buffer": 0, "byteOffset": 0, "byteLength": 48 },
                { "buffer": 0, "byteOffset": fan_off, "byteLength": 48 }
            ],
            "buffers": [{ "byteLength": bin.len() }]
        });
        let glb = pack_glb(&json, &bin);
        let meshes = parse_gltf(Path::new("strip_fan.glb"), &glb).expect("parse strip/fan glb");
        assert_eq!(meshes.len(), 2);
        // Strip: 4 verts -> 2 triangles (6 corners)
        assert_eq!(meshes[0].positions.len(), 6);
        assert!(meshes[0].normals.iter().all(|n| n.is_finite() && (n.length() - 1.0).abs() < 1e-4));
        // Fan: 4 verts -> 2 triangles (6 corners)
        assert_eq!(meshes[1].positions.len(), 6);
        // SpecularGlossiness diffuse texture + glossiness/metallic fallback
        assert_eq!(meshes[0].texture.as_deref(), Some(&b"PNG!"[..]));
        assert!((meshes[0].metallic_factor - 0.0).abs() < 1e-5);
        assert!((meshes[0].roughness_factor - 0.75).abs() < 1e-5);
        assert!(meshes[0].color.is_some());
    }

    #[test]
    fn gltf_sanitizes_nan_inf_and_skips_degenerate_triangles() {
        // 3 triangles:
        // tri 0: contains NaN position -> skipped
        // tri 1: collinear / zero-area degenerate triangle -> skipped
        // tri 2: valid triangle with NaN/Inf UV and NaN normal -> kept with finite UV + computed normal
        let mut bin = Vec::new();
        let pos_off = bin.len();
        let positions: [[f32; 3]; 9] = [
            [f32::NAN, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0],
            [0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0],
        ];
        for p in positions {
            for f in p {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        let norm_off = bin.len();
        let normals: [[f32; 3]; 9] = [
            [0.0, 0.0, 1.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0],
            [f32::NAN, 0.0, 0.0], [f32::INFINITY, 0.0, 0.0], [0.0, 0.0, 0.0],
        ];
        for n in normals {
            for f in n {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        let uv_off = bin.len();
        let uvs: [[f32; 2]; 9] = [
            [0.0, 0.0], [1.0, 0.0], [0.0, 1.0],
            [0.0, 0.0], [1.0, 0.0], [0.0, 1.0],
            [f32::NAN, 0.5], [0.25, f32::INFINITY], [0.5, 0.75],
        ];
        for u in uvs {
            for f in u {
                bin.extend_from_slice(&f.to_le_bytes());
            }
        }
        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [{ "name": "DirtyMesh", "mesh": 0 }],
            "meshes": [{
                "primitives": [{
                    "attributes": { "POSITION": 0, "NORMAL": 1, "TEXCOORD_0": 2 }
                }]
            }],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 9, "type": "VEC3" },
                { "bufferView": 1, "componentType": 5126, "count": 9, "type": "VEC3" },
                { "bufferView": 2, "componentType": 5126, "count": 9, "type": "VEC2" }
            ],
            "bufferViews": [
                { "buffer": 0, "byteOffset": pos_off, "byteLength": 108 },
                { "buffer": 0, "byteOffset": norm_off, "byteLength": 108 },
                { "buffer": 0, "byteOffset": uv_off, "byteLength": 72 }
            ],
            "buffers": [{ "byteLength": bin.len() }]
        });
        let glb = pack_glb(&json, &bin);
        let meshes = parse_gltf(Path::new("dirty.glb"), &glb).expect("parse dirty glb");
        assert_eq!(meshes.len(), 1);
        // Only the 1 valid triangle (3 vertices) remains.
        assert_eq!(meshes[0].positions.len(), 3);
        assert!(meshes[0].positions.iter().all(|p| p.is_finite()));
        assert!(meshes[0].normals.iter().all(|n| n.is_finite() && (n.length() - 1.0).abs() < 1e-4));
        assert!(meshes[0].uvs.iter().all(|u| u.is_finite()));
        assert_eq!(meshes[0].uvs[0], Vec2::new(0.0, 0.5));
        assert_eq!(meshes[0].uvs[1], Vec2::new(0.25, 0.0));
        assert_eq!(meshes[0].uvs[2], Vec2::new(0.5, 0.75));
    }

    #[test]
    fn stl_binary_and_ascii_import_with_auto_normals_and_nan_guard() {
        // Binary STL whose 80-byte header intentionally starts with "solid " (real-world edge case).
        let mut bin_stl = vec![0u8; 80];
        bin_stl[..12].copy_from_slice(b"solid binary");
        bin_stl.extend_from_slice(&2u32.to_le_bytes()); // 2 triangles (1 valid w/ zero normal, 1 NaN)
        // Triangle 0: zero normal -> must auto-compute +Z normal
        for f in [0.0f32, 0.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 2.0, 0.0] {
            bin_stl.extend_from_slice(&f.to_le_bytes());
        }
        bin_stl.extend_from_slice(&0u16.to_le_bytes());
        // Triangle 1: NaN vertex -> must be skipped
        for f in [0.0f32, 0.0, 1.0, f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin_stl.extend_from_slice(&f.to_le_bytes());
        }
        bin_stl.extend_from_slice(&0u16.to_le_bytes());

        let bin_meshes = parse_stl(Path::new("part.stl"), &bin_stl).expect("binary stl");
        assert_eq!(bin_meshes.len(), 1);
        assert_eq!(bin_meshes[0].name, "part");
        assert_eq!(bin_meshes[0].positions.len(), 3);
        assert!((bin_meshes[0].normals[0] - Vec3::Z).length() < 1e-5);

        // ASCII STL with missing/zero normal and a second triangle with explicit normal.
        let ascii_stl = b"solid Widget
  facet normal 0 0 0
    outer loop
      vertex 0 0 0
      vertex 1 0 0
      vertex 0 1 0
    endloop
  endfacet
  facet normal 0 0 1
    outer loop
      vertex 0 0 0
      vertex 0 1 0
      vertex -1 0 0
    endloop
  endfacet
endsolid Widget
";
        let ascii_meshes = parse_stl(Path::new("widget.stl"), ascii_stl).expect("ascii stl");
        assert_eq!(ascii_meshes.len(), 1);
        assert_eq!(ascii_meshes[0].name, "Widget");
        assert_eq!(ascii_meshes[0].positions.len(), 6);
        assert!(ascii_meshes[0].normals.iter().all(|n| (n.length() - 1.0).abs() < 1e-5));
        assert!((ascii_meshes[0].normals[0] - Vec3::Z).length() < 1e-5);
    }

    #[test]
    fn ply_ascii_and_binary_le_import_with_vertex_colors_and_quads() {
        // ASCII PLY quad with per-vertex RGB colors and no normals (must fan-triangulate + smooth normals).
        let ascii_ply = b"ply
format ascii 1.0
comment test quad
element vertex 4
property float x
property float y
property float z
property uchar red
property uchar green
property uchar blue
element face 1
property list uchar int vertex_indices
end_header
0 0 0 255 0 0
1 0 0 0 255 0
1 1 0 0 0 255
0 1 0 255 255 0
4 0 1 2 3
";
        let ascii_meshes = parse_ply(Path::new("quad.ply"), ascii_ply).expect("ascii ply");
        assert_eq!(ascii_meshes.len(), 1);
        assert_eq!(ascii_meshes[0].positions.len(), 6); // 1 quad -> 2 triangles
        assert_eq!(ascii_meshes[0].colors.len(), 6);
        assert_eq!(ascii_meshes[0].colors[0], [255, 0, 0, 255]);
        assert_eq!(ascii_meshes[0].colors[1], [0, 255, 0, 255]);
        assert_eq!(ascii_meshes[0].colors[2], [0, 0, 255, 255]);
        assert_eq!(ascii_meshes[0].colors[5], [255, 255, 0, 255]);
        assert!((ascii_meshes[0].normals[0] - Vec3::Z).length() < 1e-5);

        // Binary Little-Endian PLY with quad, UVs (s/t), and RGB colors.
        let header = b"ply
format binary_little_endian 1.0
element vertex 4
property float x
property float y
property float z
property float s
property float t
property uchar red
property uchar green
property uchar blue
element face 1
property list uchar uint vertex_indices
end_header
";
        let mut bin_ply = header.to_vec();
        let verts: [(f32, f32, f32, f32, f32, u8, u8, u8); 4] = [
            (0.0, 0.0, 0.0, 0.0, 0.0, 255, 10, 20),
            (2.0, 0.0, 0.0, 1.0, 0.0, 10, 255, 20),
            (2.0, 2.0, 0.0, 1.0, 1.0, 10, 20, 255),
            (0.0, 2.0, 0.0, 0.0, 1.0, 255, 255, 10),
        ];
        for (x, y, z, s, t, r, g, b) in verts {
            for f in [x, y, z, s, t] {
                bin_ply.extend_from_slice(&f.to_le_bytes());
            }
            bin_ply.extend_from_slice(&[r, g, b]);
        }
        bin_ply.push(4u8); // quad
        for idx in [0u32, 1, 2, 3] {
            bin_ply.extend_from_slice(&idx.to_le_bytes());
        }

        let bin_meshes = parse_ply(Path::new("quad_le.ply"), &bin_ply).expect("binary le ply");
        assert_eq!(bin_meshes.len(), 1);
        assert_eq!(bin_meshes[0].positions.len(), 6);
        assert_eq!(bin_meshes[0].uvs[2], Vec2::new(1.0, 1.0));
        assert_eq!(bin_meshes[0].colors[0], [255, 10, 20, 255]);
        assert!((bin_meshes[0].normals[0] - Vec3::Z).length() < 1e-5);
    }

    #[test]
    fn gltf_khr_mesh_quantization_and_unlit_material() {
        // KHR_mesh_quantization:
        // - POSITION: signed i16 (5122), unnormalized, 8-byte stride (6 bytes data + 2 bytes pad)
        // - TEXCOORD_0: unsigned u16 (5123), normalized=true (65535 -> 1.0)
        // - Material: KHR_materials_unlit -> metallic_factor=0.0, roughness_factor=1.0
        let mut bin = Vec::new();
        let pos_off = 0usize;
        for [x, y, z] in [[0i16, 0, 0], [4, 0, 0], [0, 6, 0]] {
            bin.extend_from_slice(&x.to_le_bytes());
            bin.extend_from_slice(&y.to_le_bytes());
            bin.extend_from_slice(&z.to_le_bytes());
            bin.extend_from_slice(&0u16.to_le_bytes()); // 4-byte alignment padding
        }
        let uv_off = bin.len();
        for [u, v] in [[0u16, 0], [65535, 0], [0, 32768]] {
            bin.extend_from_slice(&u.to_le_bytes());
            bin.extend_from_slice(&v.to_le_bytes());
        }

        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "extensionsUsed": ["KHR_mesh_quantization", "KHR_materials_unlit"],
            "extensionsRequired": ["KHR_mesh_quantization"],
            "scene": 0,
            "scenes": [{ "nodes": [0] }],
            "nodes": [{ "name": "QuantTri", "mesh": 0, "scale": [0.5, 0.5, 0.5] }],
            "materials": [{
                "pbrMetallicRoughness": { "baseColorFactor": [1.0, 1.0, 1.0, 1.0] },
                "extensions": { "KHR_materials_unlit": {} }
            }],
            "meshes": [{
                "primitives": [{
                    "attributes": { "POSITION": 0, "TEXCOORD_0": 1 },
                    "material": 0
                }]
            }],
            "accessors": [
                { "bufferView": 0, "componentType": 5122, "count": 3, "type": "VEC3" },
                { "bufferView": 1, "componentType": 5123, "normalized": true, "count": 3, "type": "VEC2" }
            ],
            "bufferViews": [
                { "buffer": 0, "byteOffset": pos_off, "byteLength": 24, "byteStride": 8 },
                { "buffer": 0, "byteOffset": uv_off, "byteLength": 12 }
            ],
            "buffers": [{ "byteLength": bin.len() }]
        });
        let glb = pack_glb(&json, &bin);
        let meshes = parse_gltf(Path::new("quant.glb"), &glb).expect("quantized glb");
        assert_eq!(meshes.len(), 1);
        assert_eq!(
            meshes[0].positions,
            vec![
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(2.0, 0.0, 0.0),
                Vec3::new(0.0, 3.0, 0.0),
            ]
        );
        assert!((meshes[0].uvs[1] - Vec2::new(1.0, 0.0)).length() < 1e-4);
        assert!((meshes[0].uvs[2] - Vec2::new(0.0, 0.5)).length() < 1e-3);
        assert_eq!(meshes[0].metallic_factor, 0.0);
        assert_eq!(meshes[0].roughness_factor, 1.0);
    }

    #[test]
    fn meshopt_filters_and_index_sequence_decode_accurately() {
        // Test INDICES mode (0xD1 header, 2-baseline zigzag deltas) for [0, 1, 2].
        // v=0 -> baseline 0, delta 0 -> 0
        // v=4 -> baseline 0, delta +1 (4 >> 2 = 1) -> 1
        // v=4 -> baseline 0, delta +1 -> 2
        let mut enc_seq = vec![0xD1u8, 0u8, 4u8, 4u8];
        enc_seq.extend_from_slice(&[0u8; 4]); // 4-byte tail
        let dec_seq = meshopt_decode_index_sequence(3, 2, &enc_seq).expect("index sequence");
        let idxs: Vec<u16> = dec_seq
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(idxs, vec![0, 1, 2]);

        // Test OCTAHEDRAL filter (4-byte i8x4): (0, 0, 127, 42) -> (0, 0, 127, 42) (+Z unit normal).
        let mut oct_buf = vec![0u8, 0u8, 127u8, 42u8];
        meshopt_decode_filter_oct(&mut oct_buf, 1, 4).expect("oct filter");
        assert_eq!(oct_buf, vec![0u8, 0u8, 127u8, 42u8]);

        // Test QUATERNION filter (8-byte i16x4): identity quat (maxcomp = 3 -> w = 1.0, x=y=z=0).
        let mut quat_buf = Vec::new();
        for v in [0i16, 0, 0, (1023i16 & !3) | 3] {
            quat_buf.extend_from_slice(&v.to_le_bytes());
        }
        meshopt_decode_filter_quat(&mut quat_buf, 1, 8).expect("quat filter");
        let q: Vec<i16> = quat_buf
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(q, vec![0, 0, 0, 32767]);

        // Test EXPONENTIAL filter: e = -2, m = 6 -> 2^-2 * 6 = 1.5
        let packed = ((-2i32) << 24) | (6i32 & 0x00FF_FFFF);
        let mut exp_buf = packed.to_le_bytes().to_vec();
        meshopt_decode_filter_exp(&mut exp_buf, 1, 4).expect("exp filter");
        let val = f32::from_le_bytes([exp_buf[0], exp_buf[1], exp_buf[2], exp_buf[3]]);
        assert!((val - 1.5).abs() < 1e-6);
    }

    fn pack_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for &(name, data) in entries {
            let local_off = out.len() as u32;
            let name_bytes = name.as_bytes();
            // Local file header
            out.extend_from_slice(b"PK\x03\x04");
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // store
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes()); // crc
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(data);

            // Central directory header
            cd.extend_from_slice(b"PK\x01\x02");
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // store
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_off.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }
        let cd_off = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);
        // EOCD
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn zip_bundles_containing_stl_or_ply_import_cleanly() {
        let stl = b"solid ZipStl\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid ZipStl\n";
        let zip_stl = pack_stored_zip(&[("model/part.stl", stl)]);
        let stl_meshes = parse_zip_gltf(&zip_stl).expect("zip with stl");
        assert_eq!(stl_meshes.len(), 1);
        assert_eq!(stl_meshes[0].positions.len(), 3);

        let ply = b"ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n2 0 0\n0 2 0\n3 0 1 2\n";
        let zip_ply = pack_stored_zip(&[("scan.ply", ply)]);
        let ply_meshes = parse_zip_gltf(&zip_ply).expect("zip with ply");
        assert_eq!(ply_meshes.len(), 1);
        assert_eq!(ply_meshes[0].positions.len(), 3);
    }

}
