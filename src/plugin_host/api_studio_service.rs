//! StudioService members plugins call (GetClassIcon, PromptImportFile(s),
//! GizmoRaycast), the File objects PromptImportFile returns, and the
//! dialog-backed Plugin / PluginManager calls (PromptForExistingAssetId,
//! PromptSaveSelection, ImportFbxRig / ImportFbxAnimation, ExportPlace /
//! ExportSelection). StudioService's properties are testing_studio.rs's.
//!
//! Measured in Studio 0.747 (checks/plugins/services/captures/
//! history2.txt `icon.*`, misc.txt `icon.*`, dialogs.txt):
//! - GetClassIcon(name) → {Image = "rbxasset://studio_svg_textures/Shared/
//!   InsertableObjects/<Theme>/Standard/<Class>.png", ImageRectOffset =
//!   0,0, ImageRectSize = 16,16} for the 330 classes Studio ships an icon
//!   for (studio_class_icons.txt, the file names in Studio's content); any
//!   other class (BasePart, Plugin, FlagStand…: no fallback to a
//!   superclass) → the Placeholder icon; not a class → "GetClassIcon: X is
//!   not a Roblox class."
//! - PromptImportFile(s): a native Open dialog; cancel → nil / {}.
//! - ImportFbxRig / ImportFbxAnimation: Studio's "Open 3D File (FBX, OBJ,
//!   GLB, GLTF)" dialog; cancel → error "No file selected". A picked file's
//!   animation becomes a KeyframeSequence in Workspace (api_fbx_anim.rs).
//! - PromptForExistingAssetId(type): the asset picker; cancel → 0; a type
//!   that isn't an AssetType → "Requested asset type is not supported."
//! - PromptSaveSelection(name): a Save As dialog, even with nothing
//!   selected; true when cancelled too.
//! - PluginManager():ExportPlace / ExportSelection: open their "Export
//!   Place" / "Export Selection" save dialog and return at once.
//! Every dialog is a `prompts.rs` prompt: the editor shows it, the harness
//! answers it (`--action plugin-prompt:<answer>@S`).

use std::collections::HashMap;
use std::path::PathBuf;

use mlua::{Lua, MultiValue, Table, Value};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::InstanceBuilder;

use super::*;
use crate::plugin_host::prompts::{self, Answer, PromptKind};

const ICONS: &str = include_str!("studio_class_icons.txt");

fn has_icon(class: &str) -> bool {
    use std::sync::OnceLock;
    static SET: OnceLock<std::collections::HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| ICONS.lines().map(str::trim).filter(|l| !l.is_empty()).collect()).contains(class)
}

fn is_class(name: &str) -> bool {
    rustudio_core::doc::db().classes.contains_key(name) || rustudio_core::api::get().is_some_and(|a| a.classes.contains_key(name))
}

/// Files PromptImportFile handed out: File instance → its path.
#[derive(Default)]
struct Files(HashMap<Ref, PathBuf>);

fn files(lua: &Lua) -> mlua::AppDataRefMut<'_, Files> {
    if lua.app_data_ref::<Files>().is_none() {
        lua.set_app_data(Files::default());
    }
    lua.app_data_mut::<Files>().expect("files")
}

fn vector2(lua: &Lua, x: f32, y: f32) -> mlua::Result<Value> {
    Ok(Value::UserData(lua.create_userdata(rustudio_engine::ltypes::LVector2(glam::Vec2::new(x, y)))?))
}

pub fn call(lua: &Lua, class: &str, name: &str, this: Ref, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    let r = match (class, name) {
        ("StudioService", "GetClassIcon") => (|| {
            let c = arg_string(args, 1)?;
            if !is_class(&c) {
                return Err(rt_err(format!("GetClassIcon: {c} is not a Roblox class.")));
            }
            let theme = super::theme::theme_name();
            let image = if has_icon(&c) {
                format!("rbxasset://studio_svg_textures/Shared/InsertableObjects/{theme}/Standard/{c}.png")
            } else {
                format!("rbxasset://studio_svg_textures/Shared/Placeholder/{theme}/Standard/Placeholder.png")
            };
            let t = lua.create_table()?;
            t.set("Image", image)?;
            t.set("ImageRectOffset", vector2(lua, 0.0, 0.0)?)?;
            t.set("ImageRectSize", vector2(lua, 16.0, 16.0)?)?;
            ret1(Value::Table(t))
        })(),
        ("StudioService", "GizmoRaycast") => gizmo_raycast(lua, args),
        ("File", "GetBinaryContents") => (|| {
            let path = files(lua).0.get(&this).cloned().ok_or_else(|| rt_err("File is no longer available"))?;
            let bytes = std::fs::read(&path).map_err(|e| rt_err(format!("Could not read {}: {e}", path.display())))?;
            ret1(Value::String(lua.create_string(&bytes)?))
        })(),
        ("File", "GetTemporaryId") => (|| {
            let path = files(lua).0.get(&this).cloned().ok_or_else(|| rt_err("File is no longer available"))?;
            // The file's bytes are served under the temporary id (images
            // and meshes a plugin previews with it).
            let id = format!("rbxtemp://{}", this_id(this));
            if let Ok(b) = std::fs::read(&path) {
                rustudio_core::assets::register_generated(&id, b);
            }
            ret1(lstr(lua, &id)?)
        })(),
        // A new, parentless Plugin object (Studio: ClassName Plugin, Name
        // "Instance", not the calling plugin; captures/misc2.txt).
        ("PluginManagerInterface" | "PluginManager", "CreatePlugin") => (|| {
            let r = world(lua)?.dm().dom.insert(Ref::none(), InstanceBuilder::new("Plugin").with_name("Instance"));
            ret1(inst_value(lua, r)?)
        })(),
        // Studio returns at once and opens its Asset Configuration window
        // for the selection (nothing with an empty selection).
        ("Plugin", "SaveSelectedToRoblox") => (|| {
            let first = {
                let w = world(lua)?;
                let d = w.d();
                let root = d.dom.root_ref();
                d.selection.iter().copied().find(|r| d.is_ancestor(root, *r)).and_then(|r| d.dom.get_by_ref(r).map(|i| i.name.clone()))
            };
            if let Some(name) = first {
                prompts::open(PromptKind::SaveToRoblox { name });
            }
            ret0()
        })(),
        ("PluginManagerInterface" | "PluginManager", "ExportPlace" | "ExportSelection") => (|| {
            prompts::open(PromptKind::Export { selection: name == "ExportSelection" });
            ret0()
        })(),
        _ => return None,
    };
    Some(r)
}

fn ray_sphere_hit(ray: &rustudio_core::math::Ray, center: glam::Vec3, radius: f32) -> Option<(f32, glam::Vec3)> {
    let oc = ray.origin - center;
    let b = oc.dot(ray.dir);
    let c = oc.length_squared() - radius * radius;
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let s = disc.sqrt();
    let t = if -b - s >= 0.0 {
        -b - s
    } else if -b + s >= 0.0 {
        -b + s
    } else {
        return None;
    };
    let n = (ray.at(t) - center).normalize_or(glam::Vec3::Y);
    Some((t, n))
}

fn ray_obb_hit(
    ray: &rustudio_core::math::Ray,
    xf: &rustudio_core::math::Xform,
    size: glam::Vec3,
) -> Option<(f32, glam::Vec3)> {
    let inv = xf.rot.transpose();
    let o = inv * (ray.origin - xf.pos);
    let d = inv * ray.dir;
    let half = size * 0.5;
    let mut tmin = f32::NEG_INFINITY;
    let mut tmax = f32::INFINITY;
    let mut hit_axis = 0usize;
    let mut hit_sign = 1.0f32;
    for i in 0..3 {
        if d[i].abs() < 1e-8 {
            if o[i] < -half[i] || o[i] > half[i] {
                return None;
            }
        } else {
            let t1 = (-half[i] - o[i]) / d[i];
            let t2 = (half[i] - o[i]) / d[i];
            let (near, far, sign) = if t1 <= t2 { (t1, t2, -1.0) } else { (t2, t1, 1.0) };
            if near > tmin {
                tmin = near;
                hit_axis = i;
                hit_sign = sign;
            }
            tmax = tmax.min(far);
        }
    }
    if tmax < tmin.max(0.0) {
        return None;
    }
    let t = tmin.max(0.0);
    let local_n = if tmin < 0.0 {
        (-d).normalize_or(glam::Vec3::Y)
    } else {
        let mut n = glam::Vec3::ZERO;
        n[hit_axis] = hit_sign;
        n
    };
    Some((t, (xf.rot * local_n).normalize_or(glam::Vec3::Y)))
}

fn ray_cylinder_z_hit(
    ray: &rustudio_core::math::Ray,
    xf: &rustudio_core::math::Xform,
    radius: f32,
    inner_radius: f32,
    height: f32,
) -> Option<(f32, glam::Vec3)> {
    if radius <= 1e-5 || inner_radius >= radius - 1e-5 {
        return None;
    }
    let inv = xf.rot.transpose();
    let o = inv * (ray.origin - xf.pos);
    let d = inv * ray.dir;
    let hz = height * 0.5;
    let mut best: Option<(f32, glam::Vec3)> = None;

    // Curved outer (and optional inner) lateral surface along local Z.
    let a = d.x * d.x + d.y * d.y;
    let b = 2.0 * (o.x * d.x + o.y * d.y);
    if a > 1e-8 {
        let mut test_wall = |rad: f32, normal_sign: f32| {
            let c = o.x * o.x + o.y * o.y - rad * rad;
            let disc = b * b - 4.0 * a * c;
            if disc >= 0.0 {
                let s = disc.sqrt();
                for t in [(-b - s) / (2.0 * a), (-b + s) / (2.0 * a)] {
                    if t >= 0.0 {
                        let p = o + d * t;
                        if p.z >= -hz && p.z <= hz {
                            let ln = glam::Vec3::new(p.x, p.y, 0.0).normalize_or(glam::Vec3::X) * normal_sign;
                            if best.is_none_or(|(bt, _)| t < bt) {
                                best = Some((t, (xf.rot * ln).normalize_or(glam::Vec3::Y)));
                            }
                        }
                    }
                }
            }
        };
        test_wall(radius, 1.0);
        if inner_radius > 1e-4 {
            test_wall(inner_radius, -1.0);
        }
    }

    // End caps at z = ±hz (annular when inner_radius > 0).
    let r2_outer = radius * radius;
    let r2_inner = inner_radius * inner_radius;
    if d.z.abs() > 1e-8 {
        for (cap_z, sign) in [(-hz, -1.0f32), (hz, 1.0f32)] {
            let t = (cap_z - o.z) / d.z;
            if t >= 0.0 {
                let p = o + d * t;
                let r2 = p.x * p.x + p.y * p.y;
                if r2 <= r2_outer && r2 >= r2_inner && best.is_none_or(|(bt, _)| t < bt) {
                    let ln = glam::Vec3::new(0.0, 0.0, sign);
                    best = Some((t, (xf.rot * ln).normalize_or(glam::Vec3::Y)));
                }
            }
        }
    }
    best
}

fn resolve_gizmo_adornee(
    doc: &rustudio_core::doc::Document,
    r: Ref,
    inst: &rbx_dom_weak::Instance,
) -> Option<(rustudio_core::math::Xform, glam::Vec3)> {
    let target_ref = match doc.prop(r, "Adornee") {
        Some(Variant::Ref(a)) if doc.exists(a) => Some(a),
        _ => {
            let par = inst.parent();
            doc.exists(par).then_some(par)
        }
    }?;
    let target_cls = doc.class_of(target_ref)?;
    if target_cls == "Terrain" {
        return Some((
            rustudio_core::math::Xform {
                pos: glam::Vec3::ZERO,
                rot: glam::Mat3::IDENTITY,
            },
            glam::Vec3::ZERO,
        ));
    }
    if target_cls == "Bone" {
        return Some((rustudio_core::attachment::world(doc, target_ref, true)?, glam::Vec3::ZERO));
    }
    if rustudio_core::doc::is_a(&target_cls, "Attachment") {
        return Some((rustudio_core::attachment::world(doc, target_ref, false)?, glam::Vec3::ZERO));
    }
    if target_cls == "Model" {
        let (mut lo, mut hi) = (glam::Vec3::splat(f32::MAX), glam::Vec3::splat(f32::MIN));
        for sub in doc.subtree(target_ref) {
            if doc.class_of(sub).is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart")) {
                if let (Some(Variant::CFrame(c)), Some(Variant::Vector3(s))) =
                    (doc.prop(sub, "CFrame"), doc.prop(sub, "Size"))
                {
                    let x = rustudio_core::math::Xform::from_cframe(&c);
                    let sv = rustudio_core::math::v3(s);
                    let e = x.rot.x_axis.abs() * sv.x * 0.5
                        + x.rot.y_axis.abs() * sv.y * 0.5
                        + x.rot.z_axis.abs() * sv.z * 0.5;
                    lo = lo.min(x.pos - e);
                    hi = hi.max(x.pos + e);
                }
            }
        }
        if lo.x <= hi.x {
            return Some((
                rustudio_core::math::Xform {
                    pos: (lo + hi) * 0.5,
                    rot: glam::Mat3::IDENTITY,
                },
                hi - lo,
            ));
        }
        return None;
    }
    if let Some(Variant::CFrame(cf)) = doc.prop(target_ref, "CFrame") {
        let ad_xf = rustudio_core::math::Xform::from_cframe(&cf);
        let ad_size = match doc.prop(target_ref, "Size") {
            Some(Variant::Vector3(v)) => rustudio_core::math::v3(v),
            _ => glam::Vec3::ZERO,
        };
        return Some((ad_xf, ad_size));
    }
    None
}

fn gizmo_raycast(lua: &Lua, args: &MultiValue) -> mlua::Result<MultiValue> {
    require_args(args, 2)?;
    let origin = opt_ud::<rustudio_engine::ltypes::LVector3>(&argv(args, 1))
        .map(|v| v.0)
        .ok_or_else(|| rt_err("Unable to cast value to Vector3"))?;
    let direction = opt_ud::<rustudio_engine::ltypes::LVector3>(&argv(args, 2))
        .map(|v| v.0)
        .ok_or_else(|| rt_err("Unable to cast value to Vector3"))?;
    let max_dist = direction.length();
    if !max_dist.is_finite() || max_dist <= 1e-6 || !origin.is_finite() {
        return ret1(Value::Nil);
    }
    let ray = rustudio_core::math::Ray {
        origin,
        dir: direction / max_dist,
    };
    let params = rustudio_engine::ltypes::raycast_params(&argv(args, 3));
    let (filter_refs, filter_include) = match &params {
        Some(p) => (p.filter.iter().filter_map(opt_inst).collect::<Vec<_>>(), p.is_include()),
        None => (Vec::new(), false),
    };

    let best: Option<(Ref, f32, glam::Vec3, String)> = {
        let w = world(lua)?;
        let doc = w.d();
        let root = doc.dom.root_ref();
        let mut best: Option<(Ref, f32, glam::Vec3, String)> = None;
        let num_prop = |r: Ref, key: &str, def: f32| match doc.prop(r, key) {
            Some(Variant::Float32(x)) => x,
            Some(Variant::Float64(x)) => x as f32,
            Some(Variant::Int32(x)) => x as f32,
            _ => def,
        };

        for container_name in ["CoreGui", "Workspace"] {
            let Some(container) = doc.find_child(root, container_name) else {
                continue;
            };
            let mut stack = vec![container];
            while let Some(r) = stack.pop() {
                let Some(inst) = doc.dom.get_by_ref(r) else { continue };
                let cls = inst.class.as_str();
                if matches!(
                    cls,
                    "BoxHandleAdornment"
                        | "SphereHandleAdornment"
                        | "CylinderHandleAdornment"
                        | "ConeHandleAdornment"
                        | "LineHandleAdornment"
                        | "ImageHandleAdornment"
                        | "PyramidHandleAdornment"
                        | "Handles"
                        | "ArcHandles"
                ) {
                    let visible = !matches!(doc.prop(r, "Visible"), Some(Variant::Bool(false)));
                    let allowed = if params.is_none() {
                        true
                    } else {
                        let in_list = filter_refs.iter().any(|&f| r == f || doc.is_ancestor(f, r));
                        if filter_include { in_list } else { !in_list }
                    };
                    if visible && allowed {
                        if let Some((ad_xf, ad_size)) = resolve_gizmo_adornee(doc, r, inst) {
                            let hit: Option<(f32, glam::Vec3)> = match cls {
                                "Handles" => {
                                    let faces = match doc.prop(r, "Faces") {
                                        Some(Variant::Faces(f)) => f,
                                        _ => rbx_dom_weak::types::Faces::all(),
                                    };
                                    use rbx_dom_weak::types::Faces as F;
                                    let mut hbest: Option<(f32, glam::Vec3)> = None;
                                    for (flag, n) in [
                                        (F::RIGHT, glam::Vec3::X),
                                        (F::LEFT, -glam::Vec3::X),
                                        (F::TOP, glam::Vec3::Y),
                                        (F::BOTTOM, -glam::Vec3::Y),
                                        (F::BACK, glam::Vec3::Z),
                                        (F::FRONT, -glam::Vec3::Z),
                                    ] {
                                        if !faces.contains(flag) {
                                            continue;
                                        }
                                        let out = (n * ad_size).abs().max_element() * 0.5 + 2.0;
                                        if let Some((t, hn)) = ray_sphere_hit(&ray, ad_xf.apply(n * out), 0.55) {
                                            if t <= max_dist && hbest.is_none_or(|(bt, _)| t < bt) {
                                                hbest = Some((t, hn));
                                            }
                                        }
                                    }
                                    hbest
                                }
                                "ArcHandles" => {
                                    let radius = (ad_size * 0.5).length() + 2.0;
                                    let axes = match doc.prop(r, "Axes") {
                                        Some(Variant::Axes(x)) => x,
                                        _ => rbx_dom_weak::types::Axes::all(),
                                    };
                                    use rbx_dom_weak::types::Axes as A;
                                    let mut hbest: Option<(f32, glam::Vec3)> = None;
                                    for (flag, axis_local) in [
                                        (A::X, glam::Vec3::X),
                                        (A::Y, glam::Vec3::Y),
                                        (A::Z, glam::Vec3::Z),
                                    ] {
                                        if !axes.contains(flag) {
                                            continue;
                                        }
                                        let axis_w = (ad_xf.rot * axis_local).normalize_or(axis_local);
                                        if let Some(t) = ray.hit_plane(ad_xf.pos, axis_w) {
                                            if t <= max_dist {
                                                let dist_r = (ray.at(t) - ad_xf.pos).length();
                                                if (dist_r - radius).abs() <= 0.35
                                                    && hbest.is_none_or(|(bt, _)| t < bt)
                                                {
                                                    let n = if axis_w.dot(ray.dir) > 0.0 { -axis_w } else { axis_w };
                                                    hbest = Some((t, n));
                                                }
                                            }
                                        }
                                    }
                                    hbest
                                }
                                _ => {
                                    let rel = match doc.prop(r, "SizeRelativeOffset") {
                                        Some(Variant::Vector3(v)) => rustudio_core::math::v3(v),
                                        _ => glam::Vec3::ZERO,
                                    };
                                    let local = match doc.prop(r, "CFrame") {
                                        Some(Variant::CFrame(lcf)) => rustudio_core::math::Xform::from_cframe(&lcf),
                                        _ => rustudio_core::math::Xform {
                                            pos: glam::Vec3::ZERO,
                                            rot: glam::Mat3::IDENTITY,
                                        },
                                    };
                                    let off_xf = rustudio_core::math::Xform {
                                        pos: ad_xf.apply(ad_size * rel * 0.5),
                                        rot: ad_xf.rot,
                                    };
                                    let base = rustudio_core::math::cf_mul(&off_xf, &local);
                                    match cls {
                                        "BoxHandleAdornment" => {
                                            let sz = match doc.prop(r, "Size") {
                                                Some(Variant::Vector3(v)) => rustudio_core::math::v3(v),
                                                _ => glam::Vec3::ONE,
                                            };
                                            ray_obb_hit(&ray, &base, sz)
                                        }
                                        "SphereHandleAdornment" => {
                                            let radius = num_prop(r, "Radius", 1.0).max(0.01);
                                            ray_sphere_hit(&ray, base.pos, radius)
                                        }
                                        "CylinderHandleAdornment" => {
                                            let radius = num_prop(r, "Radius", 1.0).max(0.01);
                                            let inner_radius = num_prop(r, "InnerRadius", 0.0).max(0.0);
                                            let height = num_prop(r, "Height", 1.0).max(0.01);
                                            ray_cylinder_z_hit(&ray, &base, radius, inner_radius, height)
                                        }
                                        "ConeHandleAdornment" => {
                                            let radius = num_prop(r, "Radius", 1.0).max(0.01);
                                            let height = num_prop(r, "Height", 2.0).max(0.01);
                                            let center_xf = rustudio_core::math::Xform {
                                                pos: base.apply(glam::Vec3::new(0.0, 0.0, -height * 0.5)),
                                                rot: base.rot,
                                            };
                                            ray_obb_hit(&ray, &center_xf, glam::Vec3::new(radius * 2.0, radius * 2.0, height))
                                        }
                                        "LineHandleAdornment" => {
                                            let len = num_prop(r, "Length", 5.0).max(0.01);
                                            let thick = (num_prop(r, "Thickness", 1.0) * 0.05).max(0.15);
                                            let center_xf = rustudio_core::math::Xform {
                                                pos: base.apply(glam::Vec3::new(0.0, 0.0, -len * 0.5)),
                                                rot: base.rot,
                                            };
                                            ray_obb_hit(&ray, &center_xf, glam::Vec3::new(thick, thick, len))
                                        }
                                        "ImageHandleAdornment" => {
                                            let sz = match doc.prop(r, "Size") {
                                                Some(Variant::Vector2(v)) => glam::Vec3::new(v.x.max(0.01), v.y.max(0.01), 0.05),
                                                _ => glam::Vec3::new(1.0, 1.0, 0.05),
                                            };
                                            ray_obb_hit(&ray, &base, sz)
                                        }
                                        "PyramidHandleAdornment" => {
                                            let size = num_prop(r, "Size", 1.0).max(0.01);
                                            let height = num_prop(r, "Height", 1.0).max(0.01);
                                            let center_xf = rustudio_core::math::Xform {
                                                pos: base.apply(glam::Vec3::new(0.0, 0.0, -height * 0.5)),
                                                rot: base.rot,
                                            };
                                            ray_obb_hit(&ray, &center_xf, glam::Vec3::new(size, size, height))
                                        }
                                        _ => None,
                                    }
                                }
                            };
                            if let Some((t, normal)) = hit {
                                if t >= 0.0 && t <= max_dist && best.as_ref().is_none_or(|b| t < b.1) {
                                    best = Some((r, t, normal, inst.name.clone()));
                                }
                            }
                        }
                    }
                }
                stack.extend_from_slice(inst.children());
            }
        }
        best
    };

    let Some((hit_ref, hit_dist, hit_normal, name)) = best else {
        return ret1(Value::Nil);
    };
    let material = rustudio_engine::ltypes::LEnumItem::from_name("Material", "Plastic");
    let res = rustudio_engine::ltypes::LRaycastResult {
        instance: inst_value(lua, hit_ref)?,
        name,
        position: ray.at(hit_dist),
        normal: hit_normal,
        distance: hit_dist,
        material,
    };
    ret1(Value::UserData(lua.create_userdata(res)?))
}

/// PluginManager(): the DataModel's PluginManagerInterface (made on first
/// use, parentless, as Studio's: tostring and ClassName
/// "PluginManagerInterface").
pub fn plugin_manager(lua: &Lua) -> mlua::Result<Value> {
    #[derive(Default)]
    struct Pm(Option<Ref>);
    let have = lua.app_data_ref::<Pm>().and_then(|p| p.0);
    if let Some(r) = have.filter(|r| world(lua).is_ok_and(|w| w.d().exists(*r))) {
        return inst_value(lua, r);
    }
    let r = world(lua)?
        .dm()
        .dom
        .insert(Ref::none(), InstanceBuilder::new("PluginManagerInterface").with_name("PluginManagerInterface"));
    lua.set_app_data(Pm(Some(r)));
    inst_value(lua, r)
}

fn this_id(r: Ref) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    r.hash(&mut h);
    h.finish() & 0xffff_ffff
}

pub fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    if class != "File" {
        return Ok(None);
    }
    Ok(match key {
        "Size" => {
            let path = files(lua).0.get(&r).cloned();
            let n = path.and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len()).unwrap_or(0);
            Some(Value::Number(n as f64))
        }
        _ => None,
    })
}

/// A File instance for a picked path (Name = the file name, as Studio's).
fn make_file(lua: &Lua, path: PathBuf) -> mlua::Result<Value> {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let r = world(lua)?.dm().dom.insert(Ref::none(), InstanceBuilder::new("File").with_name(name));
    files(lua).0.insert(r, path);
    inst_value(lua, r)
}

fn filters(v: &Value) -> mlua::Result<Vec<String>> {
    match v {
        Value::Nil => Ok(Vec::new()),
        Value::Table(t) => {
            let mut out = Vec::new();
            for x in t.sequence_values::<Value>() {
                match x? {
                    Value::String(s) => out.push(s.to_string_lossy().trim_start_matches("*.").trim_start_matches('.').to_string()),
                    v => return Err(rt_err(format!("Unable to cast {} to string", v.type_name()))),
                }
            }
            Ok(out)
        }
        v => Err(rt_err(format!("Unable to cast {} to Array", v.type_name()))),
    }
}

/// `__svc_prompt_open(kind, ...)` → prompt id, or nil and the call's
/// immediate error (raised by the Luau side without a position, as Studio's).
fn prompt_open(lua: &Lua, (kind, a, b): (String, Value, Value)) -> mlua::Result<(Option<u64>, Option<String>)> {
    match prompt_open_inner(lua, (kind, a, b)) {
        Ok(id) => Ok((Some(id), None)),
        Err(e) => Ok((None, Some(rustudio_engine::runtime::describe_error(&e)))),
    }
}

fn prompt_open_inner(_lua: &Lua, (kind, a, b): (String, Value, Value)) -> mlua::Result<u64> {
    let k = match kind.as_str() {
        "ImportFile" | "ImportFiles" => PromptKind::ImportFile { filters: filters(&a)?, multi: kind == "ImportFiles" },
        "FbxRig" => PromptKind::Import3d { rig: true },
        "FbxAnimation" => {
            if opt_inst(&a).is_none() {
                return Err(rt_err("Argument 1 missing or nil"));
            }
            PromptKind::Import3d { rig: false }
        }
        "AssetId" => {
            let t = match &a {
                Value::Nil => return Err(rt_err("Argument 1 missing or nil")),
                Value::String(s) => s.to_string_lossy(),
                v => return Err(rt_err(format!("Unable to cast {} to string", v.type_name()))),
            };
            if rustudio_engine::ltypes::LEnumItem::from_name("AssetType", &t).is_none() {
                return Err(rt_err("Requested asset type is not supported."));
            }
            PromptKind::ExistingAssetId { asset_type: t }
        }
        "SaveSelection" => PromptKind::SaveSelection {
            name: match &a {
                Value::String(s) => s.to_string_lossy(),
                _ => String::new(),
            },
        },
        _ => return Err(rt_err("unknown prompt")),
    };
    let _ = b;
    Ok(prompts::open(k))
}

/// `__svc_prompt_poll(id, kind, a, b)` → (done, results…): the call's
/// return values once the dialog closed (`a`, `b`: the call's arguments).
fn prompt_poll(lua: &Lua, (id, kind, a_arg, extra): (u64, String, Value, Value)) -> mlua::Result<MultiValue> {
    let Some(a) = prompts::poll(id) else { return Ok(MultiValue::from_iter([Value::Boolean(false)])) };
    let done = Value::Boolean(true);
    let paths = match &a {
        Answer::Paths(p) => p.clone(),
        Answer::Text(t) => vec![PathBuf::from(t)],
        Answer::Cancel => Vec::new(),
    };
    let out: Vec<Value> = match kind.as_str() {
        "ImportFile" => match paths.into_iter().next() {
            Some(p) => vec![make_file(lua, p)?],
            None => vec![Value::Nil],
        },
        "ImportFiles" => {
            let t = lua.create_table()?;
            for (i, p) in paths.into_iter().enumerate() {
                t.raw_set(i + 1, make_file(lua, p)?)?;
            }
            vec![Value::Table(t)]
        }
        "FbxRig" | "FbxAnimation" => {
            let Some(p) = paths.into_iter().next() else {
                return Ok(MultiValue::from_iter([done, Value::Nil, lstr(lua, "No file selected")?]));
            };
            let res = if kind == "FbxRig" { import_3d(lua, &p, true, &extra) } else { import_anim(lua, &p, &a_arg, &extra) };
            match res {
                Ok(v) => vec![v],
                Err(e) => return Ok(MultiValue::from_iter([done, Value::Nil, lstr(lua, &e)?])),
            }
        }
        "AssetId" => {
            let n = match &a {
                Answer::Text(t) => t.trim().parse::<f64>().unwrap_or(0.0),
                _ => 0.0,
            };
            vec![Value::Number(n)]
        }
        "SaveSelection" => {
            if let Some(p) = paths.into_iter().next() {
                let sel: Vec<Ref> = world(lua)?.d().selection.clone();
                if let Err(e) = world(lua)?.d().save_selection_to(&sel, &p) {
                    world(lua)?.output.push((rustudio_core::log::Level::Error, format!("Save failed: {e}")));
                }
            }
            vec![Value::Boolean(true)]
        }
        _ => vec![Value::Nil],
    };
    let mut mv = MultiValue::from_iter([done, Value::Boolean(false)]);
    for v in out {
        mv.push_back(v);
    }
    Ok(mv)
}

/// ImportFbxAnimation: the file's animation as a KeyframeSequence in
/// Workspace (crates/rustudio-core/src/fbx_anim.rs, api_fbx_anim.rs). After the pick, a rig
/// that isn't a Model is refused (Studio, measured with a Part); any file
/// Studio can't read gives "Import failed".
fn import_anim(lua: &Lua, path: &std::path::Path, rig: &Value, is_r15: &Value) -> Result<Value, String> {
    let rig = opt_inst(rig).ok_or("Argument 1 missing or nil")?;
    let is_model = world(lua).map_err(|e| e.to_string())?.dm().dom.get_by_ref(rig).is_some_and(|i| i.class == "Model");
    if !is_model {
        return Err("A Model rig must be passed as the first argument".into());
    }
    let r15 = !matches!(is_r15, Value::Boolean(false));
    let bytes = std::fs::read(path).map_err(|_| rustudio_core::fbx_anim::IMPORT_FAILED.to_string())?;
    let clip = rustudio_core::fbx_anim::read(&bytes, r15)?;
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let r = super::fbx_anim::build(lua, &clip, &stem, r15)?;
    let v = inst_value(lua, r).map_err(|e| e.to_string())?;
    // Into Workspace the way a plugin script's own write goes (no waypoint).
    let parent: mlua::Function = lua
        .load("local s = ... s.Parent = workspace")
        .set_name("=ImportFbxAnimation")
        .into_function()
        .map_err(|e| e.to_string())?;
    parent.call::<()>(v.clone()).map_err(|e| e.to_string())?;
    Ok(v)
}

/// ImportFbxRig: the file's meshes as a parentless Model (rustudio's FBX
/// importer, crates/rustudio-core/src/fbx.rs).
fn import_3d(lua: &Lua, path: &std::path::Path, rig: bool, _extra: &Value) -> Result<Value, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    if !rustudio_core::fbx::is_fbx(&bytes) {
        return Err("Unsupported file format".into());
    }
    if !rig {
        return Err("rustudio: ImportFbxRig reads rigs only".into());
    }
    let id = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut h);
        h.finish() >> 8
    };
    let r = rustudio_engine::runtime::ext::load_fbx(lua, id, &bytes).map_err(|e| e.to_string())?;
    if let Ok(mut w) = world(lua) {
        let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        if let Some(i) = w.dm().dom.get_by_ref_mut(r) {
            i.name = name;
        }
    }
    inst_value(lua, r).map_err(|e| e.to_string())
}

pub const LUA_CODE: &str = r#"
local open, poll = ...
local M = __rs_lua_methods
local function ask(kind, a, b)
	local id, err = open(kind, a, b)
	if not id then error(err, 0) end
	while true do
		local r = table.pack(poll(id, kind, a, b))
		if r[1] then
			if r[2] == nil and r[3] ~= nil and r.n == 3 then error(r[3], 0) end
			return table.unpack(r, 3, r.n)
		end
		task.wait()
	end
end
local function pick(kind)
	return function(self, types) return ask(kind, types) end
end
M.PromptImportFile = pick("ImportFile")
M.PromptImportFileAsync = M.PromptImportFile
M.PromptImportFiles = pick("ImportFiles")
M.PromptImportFilesAsync = M.PromptImportFiles
M.ImportFbxRig = function(self, isR15) return ask("FbxRig", nil, isR15) end
M.ImportFbxRigAsync = M.ImportFbxRig
M.ImportFbxAnimation = function(self, rig, isR15) return ask("FbxAnimation", rig, isR15) end
M.ImportFbxAnimationAsync = M.ImportFbxAnimation
M.PromptForExistingAssetId = function(self, assetType) return ask("AssetId", assetType) end
M.PromptForExistingAssetIdAsync = M.PromptForExistingAssetId
M.PromptSaveSelection = function(self, name) return ask("SaveSelection", name) end
M.PromptSaveSelectionAsync = M.PromptSaveSelection
"#;

pub fn install(lua: &Lua) -> mlua::Result<()> {
    let open = lua.create_function(prompt_open)?;
    let poll = lua.create_function(prompt_poll)?;
    lua.load(LUA_CODE).set_name("=rustudio.plugin.prompts").call::<()>((open, poll))
}
