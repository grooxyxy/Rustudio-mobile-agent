//! Roblox Studio–parity unified asset import system (pure Rust, zero C/C++ crates):
//! - Phase 1: Animation import (FBX / glTF / GLB / RBXM / RBXMX) with Mixamo & Blender -> R15/R6 bone remapper
//! - Phase 2: Local Image (PNG/JPG/WEBP/BMP/TGA), Audio (MP3/OGG/WAV/FLAC), and Script (.lua/.luau/.txt) import
//! - Phase 3: PBR `SurfaceAppearance` extraction & mobile-clamped 3D Import Settings modal
//! - Phase 4: Unified Ribbon / File menu dialogs + Android SAF compatibility

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use egui::RichText;
use glam::{Mat3, Mat4, Quat, Vec3};
use rbx_dom_weak::types::{CFrame, Content, Enum, Matrix3, Ref, UDim2, Variant, Vector3};
use rbx_dom_weak::InstanceBuilder;

use crate::app::Editor;
use crate::file_dialog::{Kind, Purpose, Request};

static ASSET_IMPORT_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_seq() -> u64 {
    ASSET_IMPORT_SEQ.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RigKind {
    R15,
    R6,
}

#[derive(Clone, Debug)]
pub struct Import3DSettings {
    pub scale: f32,
    pub anchored: bool,
    pub import_pbr: bool,
    pub insert_at_camera: bool,
    pub target_rig: RigKind,
    /// When `Some`, the 3D Import Settings modal is open for this file.
    pub pending_path: Option<PathBuf>,
}

impl Default for Import3DSettings {
    fn default() -> Self {
        Self {
            scale: 1.0,
            anchored: true,
            import_pbr: true,
            insert_at_camera: true,
            target_rig: RigKind::R15,
            pending_path: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Phase 1: Mixamo / Blender -> Roblox R15 / R6 Bone Remapper & Animation Import
// ---------------------------------------------------------------------------

/// Maps Mixamo (`mixamorig:Hips`, `mixamorig:LeftArm`, ...), Blender Rigify
/// (`DEF-hips`, `thigh.L`, `upper_arm.R`, ...), and standard Roblox bone names
/// to canonical Roblox R15 or R6 joint names.
pub fn remap_bone_name(raw: &str, rig: RigKind) -> Option<&'static str> {
    let mut s = raw.trim();
    if let Some((_, tail)) = s.rsplit_once(':') {
        s = tail;
    }
    for prefix in ["DEF-", "ORG-", "MCH-", "mixamorig_", "mixamorig", "ValveBiped.Bip01_", "Bip01_"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
            break;
        }
    }
    let norm: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '_')
        .collect::<String>()
        .to_ascii_lowercase();

    let r15_name: &'static str = match norm.as_str() {
        // Root / Pelvis / Hips
        "humanoidrootpart" | "root" | "rootpart" => "HumanoidRootPart",
        "lowertorso" | "hips" | "pelvis" | "spine" => "LowerTorso",
        "uppertorso" | "spine1" | "spine2" | "spine.002" | "spine.003" | "chest" | "torso" => "UpperTorso",
        "head" | "neck" | "spine.006" => "Head",

        // Left Arm
        "leftupperarm" | "leftarm" | "left_arm" | "upper_arm.l" | "upperarm.l" | "arm_l" | "l_upperarm" => "LeftUpperArm",
        "leftlowerarm" | "leftforearm" | "left_forearm" | "forearm.l" | "lowerarm.l" | "l_forearm" => "LeftLowerArm",
        "lefthand" | "left_hand" | "hand.l" | "l_hand" => "LeftHand",

        // Right Arm
        "rightupperarm" | "rightarm" | "right_arm" | "upper_arm.r" | "upperarm.r" | "arm_r" | "r_upperarm" => "RightUpperArm",
        "rightlowerarm" | "rightforearm" | "right_forearm" | "forearm.r" | "lowerarm.r" | "r_forearm" => "RightLowerArm",
        "righthand" | "right_hand" | "hand.r" | "r_hand" => "RightHand",

        // Left Leg
        "leftupperleg" | "leftupleg" | "left_upleg" | "thigh.l" | "upperleg.l" | "l_thigh" => "LeftUpperLeg",
        "leftlowerleg" | "leftleg" | "left_leg" | "shin.l" | "calf.l" | "lowerleg.l" | "l_calf" => "LeftLowerLeg",
        "leftfoot" | "left_foot" | "foot.l" | "l_foot" => "LeftFoot",

        // Right Leg
        "rightupperleg" | "rightupleg" | "right_upleg" | "thigh.r" | "upperleg.r" | "r_thigh" => "RightUpperLeg",
        "rightlowerleg" | "rightleg" | "right_leg" | "shin.r" | "calf.r" | "lowerleg.r" | "r_calf" => "RightLowerLeg",
        "rightfoot" | "right_foot" | "foot.r" | "r_foot" => "RightFoot",

        _ => return None,
    };

    match rig {
        RigKind::R15 => Some(r15_name),
        RigKind::R6 => Some(match r15_name {
            "HumanoidRootPart" => "HumanoidRootPart",
            "LowerTorso" | "UpperTorso" => "Torso",
            "Head" => "Head",
            "LeftUpperArm" | "LeftLowerArm" | "LeftHand" => "Left Arm",
            "RightUpperArm" | "RightLowerArm" | "RightHand" => "Right Arm",
            "LeftUpperLeg" | "LeftLowerLeg" | "LeftFoot" => "Left Leg",
            "RightUpperLeg" | "RightLowerLeg" | "RightFoot" => "Right Leg",
            _ => "Torso",
        }),
    }
}

fn cframe_from_pos_quat(pos: Vec3, q: Quat) -> CFrame {
    let safe_pos = if pos.is_finite() { pos } else { Vec3::ZERO };
    let safe_q = if q.is_finite() && q.length_squared() > 1e-12 {
        q.normalize()
    } else {
        Quat::IDENTITY
    };
    let m = Mat3::from_quat(safe_q);
    let cols = m.to_cols_array();
    // glam Mat3 is column-major: [x0, x1, x2, y0, y1, y2, z0, z1, z2]
    let rot = Matrix3::new(
        Vector3::new(cols[0], cols[3], cols[6]),
        Vector3::new(cols[1], cols[4], cols[7]),
        Vector3::new(cols[2], cols[5], cols[8]),
    );
    CFrame::new(Vector3::new(safe_pos.x, safe_pos.y, safe_pos.z), rot)
}

pub(crate) struct GltfBone {
    pub(crate) name: String,
    pub(crate) parent: Option<usize>,
    pub(crate) rest_local_pos: Vec3,
}

pub(crate) struct SimpleKeyframe {
    pub(crate) time: f32,
    pub(crate) poses: HashMap<usize, CFrame>,
}

pub(crate) struct ParsedGltfAnim {
    pub(crate) name: String,
    pub(crate) bones: Vec<GltfBone>,
    pub(crate) frames: Vec<SimpleKeyframe>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GltfInterp {
    Linear,
    Step,
    CubicSpline,
}

struct Vec3Track {
    interp: GltfInterp,
    times: Vec<f32>,
    /// For Linear/Step: 1 Vec3 per key. For CubicSpline: 3 Vec3s per key (in_tan, val, out_tan).
    values: Vec<Vec3>,
}

struct QuatTrack {
    interp: GltfInterp,
    times: Vec<f32>,
    /// For Linear/Step: 1 Vec4 (x,y,z,w) per key. For CubicSpline: 3 Vec4s per key (in_tan, val, out_tan).
    values: Vec<[f32; 4]>,
}

impl Vec3Track {
    fn key_val(&self, idx: usize) -> Vec3 {
        let vi = if self.interp == GltfInterp::CubicSpline { idx * 3 + 1 } else { idx };
        self.values.get(vi).copied().unwrap_or(Vec3::ZERO)
    }

    fn eval(&self, t: f32) -> Option<Vec3> {
        let n = self.times.len();
        if n == 0 {
            return None;
        }
        if n == 1 || t <= self.times[0] {
            return Some(self.key_val(0));
        }
        if t >= self.times[n - 1] {
            return Some(self.key_val(n - 1));
        }
        let next = self.times.partition_point(|&kt| kt <= t).min(n - 1);
        let prev = next.saturating_sub(1);
        let t0 = self.times[prev];
        let t1 = self.times[next];
        let dt = t1 - t0;
        if dt <= 1e-6 || self.interp == GltfInterp::Step {
            return Some(self.key_val(prev));
        }
        let u = ((t - t0) / dt).clamp(0.0, 1.0);
        match self.interp {
            GltfInterp::Step => Some(self.key_val(prev)),
            GltfInterp::Linear => Some(self.key_val(prev).lerp(self.key_val(next), u)),
            GltfInterp::CubicSpline => {
                let v0 = self.values.get(prev * 3 + 1).copied().unwrap_or(Vec3::ZERO);
                let b0 = self.values.get(prev * 3 + 2).copied().unwrap_or(Vec3::ZERO);
                let a1 = self.values.get(next * 3).copied().unwrap_or(Vec3::ZERO);
                let v1 = self.values.get(next * 3 + 1).copied().unwrap_or(Vec3::ZERO);
                let u2 = u * u;
                let u3 = u2 * u;
                let p = (2.0 * u3 - 3.0 * u2 + 1.0) * v0
                    + dt * (u3 - 2.0 * u2 + u) * b0
                    + (-2.0 * u3 + 3.0 * u2) * v1
                    + dt * (u3 - u2) * a1;
                Some(if p.is_finite() { p } else { v0.lerp(v1, u) })
            }
        }
    }
}

fn quat_from_arr(a: [f32; 4]) -> Quat {
    let q = Quat::from_xyzw(a[0], a[1], a[2], a[3]);
    if q.is_finite() && q.length_squared() > 1e-12 {
        q.normalize()
    } else {
        Quat::IDENTITY
    }
}

impl QuatTrack {
    fn key_val(&self, idx: usize) -> Quat {
        let vi = if self.interp == GltfInterp::CubicSpline { idx * 3 + 1 } else { idx };
        self.values.get(vi).copied().map(quat_from_arr).unwrap_or(Quat::IDENTITY)
    }

    fn eval(&self, t: f32) -> Option<Quat> {
        let n = self.times.len();
        if n == 0 {
            return None;
        }
        if n == 1 || t <= self.times[0] {
            return Some(self.key_val(0));
        }
        if t >= self.times[n - 1] {
            return Some(self.key_val(n - 1));
        }
        let next = self.times.partition_point(|&kt| kt <= t).min(n - 1);
        let prev = next.saturating_sub(1);
        let t0 = self.times[prev];
        let t1 = self.times[next];
        let dt = t1 - t0;
        if dt <= 1e-6 || self.interp == GltfInterp::Step {
            return Some(self.key_val(prev));
        }
        let u = ((t - t0) / dt).clamp(0.0, 1.0);
        match self.interp {
            GltfInterp::Step => Some(self.key_val(prev)),
            GltfInterp::Linear => {
                let qa = self.key_val(prev);
                let mut qb = self.key_val(next);
                if qa.dot(qb) < 0.0 {
                    qb = -qb;
                }
                Some(qa.slerp(qb, u).normalize())
            }
            GltfInterp::CubicSpline => {
                let v0 = self.values.get(prev * 3 + 1).copied().unwrap_or([0.0, 0.0, 0.0, 1.0]);
                let b0 = self.values.get(prev * 3 + 2).copied().unwrap_or([0.0; 4]);
                let a1 = self.values.get(next * 3).copied().unwrap_or([0.0; 4]);
                let v1 = self.values.get(next * 3 + 1).copied().unwrap_or([0.0, 0.0, 0.0, 1.0]);
                let u2 = u * u;
                let u3 = u2 * u;
                let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
                let h10 = dt * (u3 - 2.0 * u2 + u);
                let h01 = -2.0 * u3 + 3.0 * u2;
                let h11 = dt * (u3 - u2);
                let out = [
                    h00 * v0[0] + h10 * b0[0] + h01 * v1[0] + h11 * a1[0],
                    h00 * v0[1] + h10 * b0[1] + h01 * v1[1] + h11 * a1[1],
                    h00 * v0[2] + h10 * b0[2] + h01 * v1[2] + h11 * a1[2],
                    h00 * v0[3] + h10 * b0[3] + h01 * v1[3] + h11 * a1[3],
                ];
                Some(quat_from_arr(out))
            }
        }
    }
}

fn gltf_node_rest_trs(node: &serde_json::Value) -> (Vec3, Quat, Vec3) {
    if let Some(m) = node.get("matrix").and_then(|v| v.as_array()) {
        if m.len() == 16 {
            let mut arr = [0.0f32; 16];
            let mut ok = true;
            for (i, v) in m.iter().enumerate() {
                if let Some(f) = v.as_f64() {
                    arr[i] = f as f32;
                } else {
                    ok = false;
                    break;
                }
            }
            if ok {
                let mat = Mat4::from_cols_array(&arr);
                let det = mat.determinant();
                if det.is_finite() && det.abs() > 1e-12 {
                    let (s, r, t) = mat.to_scale_rotation_translation();
                    let t = if t.is_finite() { t } else { Vec3::ZERO };
                    let r = if r.is_finite() && r.length_squared() > 1e-12 {
                        r.normalize()
                    } else {
                        Quat::IDENTITY
                    };
                    let s = if s.is_finite() { s } else { Vec3::ONE };
                    return (t, r, s);
                }
                let rigid = RigidTr::from_mat4(mat);
                let sx = mat.x_axis.truncate().length();
                let sy = mat.y_axis.truncate().length();
                let sz = mat.z_axis.truncate().length();
                let s = Vec3::new(
                    if sx.is_finite() { sx } else { 1.0 },
                    if sy.is_finite() { sy } else { 1.0 },
                    if sz.is_finite() { sz } else { 1.0 },
                );
                return (rigid.pos, rigid.rot, s);
            }
        }
    }
    let t = node
        .get("translation")
        .and_then(|v| v.as_array())
        .filter(|a| a.len() >= 3)
        .and_then(|a| Some(Vec3::new(a[0].as_f64()? as f32, a[1].as_f64()? as f32, a[2].as_f64()? as f32)))
        .filter(|v| v.is_finite())
        .unwrap_or(Vec3::ZERO);
    let q = node
        .get("rotation")
        .and_then(|v| v.as_array())
        .filter(|a| a.len() >= 4)
        .and_then(|a| {
            Some(Quat::from_xyzw(
                a[0].as_f64()? as f32,
                a[1].as_f64()? as f32,
                a[2].as_f64()? as f32,
                a[3].as_f64()? as f32,
            ))
        })
        .filter(|q| q.is_finite() && q.length_squared() > 1e-12)
        .map(|q| q.normalize())
        .unwrap_or(Quat::IDENTITY);
    let s = node
        .get("scale")
        .and_then(|v| v.as_array())
        .filter(|a| a.len() >= 3)
        .and_then(|a| Some(Vec3::new(a[0].as_f64()? as f32, a[1].as_f64()? as f32, a[2].as_f64()? as f32)))
        .filter(|v| v.is_finite())
        .unwrap_or(Vec3::ONE);
    (t, q, s)
}

#[derive(Clone, Copy, Debug)]
struct RigidTr {
    pos: Vec3,
    rot: Quat,
}

impl RigidTr {
    fn from_mat4(m: Mat4) -> Self {
        let raw_pos = m.w_axis.truncate();
        let pos = if raw_pos.is_finite() { raw_pos } else { Vec3::ZERO };
        let x = m.x_axis.truncate().normalize_or_zero();
        let y_raw = m.y_axis.truncate();
        let y = (y_raw - x * y_raw.dot(x)).normalize_or_zero();
        let rot = if x.length_squared() > 1e-6 && y.length_squared() > 1e-6 {
            let z = x.cross(y);
            let q = Quat::from_mat3(&Mat3::from_cols(x, y, z));
            if q.is_finite() && q.length_squared() > 1e-12 {
                q.normalize()
            } else {
                Quat::IDENTITY
            }
        } else {
            Quat::IDENTITY
        };
        Self { pos, rot }
    }

    fn inverse(self) -> Self {
        let inv_r = self.rot.conjugate();
        Self {
            pos: -(inv_r * self.pos),
            rot: inv_r,
        }
    }

    fn mul(self, rhs: Self) -> Self {
        Self {
            pos: self.pos + self.rot * rhs.pos,
            rot: (self.rot * rhs.rot).normalize(),
        }
    }
}

/// Computes the median scale ratio `rig_bone_len / anim_bone_len` across matching
/// parent-child bones in `rig_ref`, so animations imported onto a scaled `Bone`
/// rig (e.g. cm→studs or custom Import 3D scale) automatically match translation units.
pub(crate) fn compute_rig_scale_ratio(
    doc: &rustudio_core::doc::Document,
    rig_ref: Ref,
    anim_child_bones: &[(&str, Vec3)],
) -> f32 {
    let mut rig_bone_len: HashMap<String, f32> = HashMap::new();
    for desc in doc.dom.descendants_of(rig_ref) {
        if desc.class != "Bone" {
            continue;
        }
        // Only measure child bones (parent is also a Bone) so root MeshPart center offsets don't skew the ratio.
        let parent_is_bone = doc
            .dom
            .get_by_ref(desc.parent())
            .is_some_and(|p| p.class == "Bone");
        if !parent_is_bone {
            continue;
        }
        if let Some(Variant::CFrame(cf)) = doc.prop(desc.referent(), "CFrame") {
            let len = Vec3::new(cf.position.x, cf.position.y, cf.position.z).length();
            if len.is_finite() && len > 1e-6 {
                rig_bone_len.entry(desc.name.clone()).or_insert(len);
            }
        }
    }
    let model_scale_fallback = || -> f32 {
        match doc.prop(rig_ref, "Scale") {
            Some(Variant::Float32(s)) if s.is_finite() && s > 1e-4 => s,
            Some(Variant::Float64(s)) if s.is_finite() && s > 1e-4 => s as f32,
            _ => 1.0,
        }
    };
    if rig_bone_len.is_empty() {
        return model_scale_fallback();
    }
    let mut ratios: Vec<f32> = Vec::new();
    for &(bname, rest_local_pos) in anim_child_bones {
        let anim_len = rest_local_pos.length();
        if !anim_len.is_finite() || anim_len <= 1e-6 {
            continue;
        }
        if let Some(&rig_len) = rig_bone_len.get(bname) {
            let r = rig_len / anim_len;
            if r.is_finite() && r > 1e-6 && r < 1e6 {
                ratios.push(r);
            }
        }
    }
    if ratios.is_empty() {
        return model_scale_fallback();
    }
    ratios.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let med = ratios[ratios.len() / 2];
    if (med - 1.0).abs() > 0.01 { med } else { 1.0 }
}

fn percent_decode_gltf(input: &str) -> String {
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

fn decode_base64_gltf(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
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

fn safe_gltf_uri_path(base_dir: &Path, uri: &str) -> Result<PathBuf, String> {
    let rel = percent_decode_gltf(uri);
    if rel.is_empty() || rel.contains('\0') || rel.contains('\\') {
        return Err(format!("Unsafe glTF buffer URI: {uri}"));
    }
    let rel_path = Path::new(&rel);
    if rel_path.is_absolute() {
        return Err(format!("Absolute glTF buffer URI rejected: {uri}"));
    }
    for comp in rel_path.components() {
        match comp {
            std::path::Component::Normal(_) | std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                return Err(format!("Path traversal in glTF buffer URI rejected: {uri}"));
            }
        }
    }
    let joined = base_dir.join(rel_path);
    if let (Ok(canon_base), Ok(canon_target)) = (base_dir.canonicalize(), joined.canonicalize()) {
        if !canon_target.starts_with(&canon_base) {
            return Err(format!("glTF buffer URI escapes parent directory: {uri}"));
        }
    }
    Ok(joined)
}

/// Pure-Rust glTF/GLB animation parser extracting all animation clips with:
/// - Exact rest-pose deltas (`rest_inv * animated_local`) for Roblox `Pose.CFrame` / `Bone.Transform`
/// - Multi-channel timestamp union + `STEP`, `LINEAR`, and `CUBICSPLINE` interpolation
/// - Float and normalized integer (`BYTE`/`UBYTE`/`SHORT`/`USHORT`) accessors
/// - Optional Mixamo/Blender -> R15/R6 remapping (`remap_rig = None` preserves raw bone names for skinned `Bone` rigs)
pub(crate) fn parse_gltf_animations(
    bytes: &[u8],
    base_dir: Option<&Path>,
    remap_rig: Option<RigKind>,
) -> Result<Vec<ParsedGltfAnim>, String> {
    let (json, bin_chunk): (serde_json::Value, Option<&[u8]>) = if bytes.len() >= 20 && &bytes[0..4] == b"glTF" {
        let mut off = 12usize;
        let mut json_slice: Option<&[u8]> = None;
        let mut bin_slice: Option<&[u8]> = None;
        while let Some(header_end) = off.checked_add(8) {
            if header_end > bytes.len() {
                break;
            }
            let chunk_len = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap()) as usize;
            let chunk_type = &bytes[off + 4..header_end];
            off = header_end;
            let Some(chunk_end) = off.checked_add(chunk_len) else {
                break;
            };
            if chunk_end > bytes.len() {
                break;
            }
            if chunk_type == b"JSON" {
                json_slice = Some(&bytes[off..chunk_end]);
            } else if chunk_type == b"BIN\0" {
                bin_slice = Some(&bytes[off..chunk_end]);
            }
            off = chunk_end;
        }
        let js = json_slice.ok_or_else(|| "GLB missing JSON chunk".to_string())?;
        let val: serde_json::Value = serde_json::from_slice(js).map_err(|e| format!("GLB JSON: {e}"))?;
        (val, bin_slice)
    } else {
        let val: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| format!("glTF JSON: {e}"))?;
        (val, None)
    };

    // Resolve external/embedded buffers (data: base64 URIs, relative .bin files, or GLB BIN chunk).
    let mut buffers: Vec<Vec<u8>> = Vec::new();
    if let Some(arr) = json.get("buffers").and_then(|v| v.as_array()) {
        for (i, buf) in arr.iter().enumerate() {
            if let Some(uri) = buf.get("uri").and_then(|u| u.as_str()) {
                if let Some(rest) = uri.strip_prefix("data:") {
                    let b64 = rest
                        .split_once(',')
                        .map(|(_, d)| d)
                        .ok_or_else(|| "Invalid data URI in glTF buffer".to_string())?;
                    buffers.push(decode_base64_gltf(b64)?);
                } else {
                    let dir = base_dir.ok_or_else(|| format!("External glTF buffer {uri} requires a parent directory"))?;
                    let buf_path = safe_gltf_uri_path(dir, uri)?;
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

    let anims = json
        .get("animations")
        .and_then(|v| v.as_array())
        .filter(|a| !a.is_empty())
        .ok_or_else(|| "glTF file contains no animations".to_string())?;

    let accessors = json.get("accessors").and_then(|v| v.as_array()).ok_or("glTF missing accessors")?;
    let buffer_views = json.get("bufferViews").and_then(|v| v.as_array()).ok_or("glTF missing bufferViews")?;
    let nodes = json.get("nodes").and_then(|v| v.as_array()).ok_or("glTF missing nodes")?;

    let read_f32s = |acc_idx: usize| -> Option<Vec<f32>> {
        let acc = accessors.get(acc_idx)?;
        let comp_type = acc.get("componentType")?.as_u64()?;
        let comp_bytes = match comp_type {
            5120 | 5121 => 1usize, // BYTE / UNSIGNED_BYTE
            5122 | 5123 => 2usize, // SHORT / UNSIGNED_SHORT
            5126 => 4usize,        // FLOAT
            _ => return None,
        };
        let normalized = acc.get("normalized").and_then(|v| v.as_bool()).unwrap_or(false);
        let count = acc.get("count")?.as_u64()? as usize;
        let comps = match acc.get("type")?.as_str()? {
            "SCALAR" => 1usize,
            "VEC3" => 3usize,
            "VEC4" => 4usize,
            "MAT4" => 16usize,
            _ => return None,
        };
        let bv_idx = acc.get("bufferView")?.as_u64()? as usize;
        let bv = buffer_views.get(bv_idx)?;
        let buf_idx = bv.get("buffer").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let bin = buffers.get(buf_idx)?;
        let bv_off = bv.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let acc_off = acc.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let base = bv_off.checked_add(acc_off)?;
        if base > bin.len() {
            return None;
        }
        let elem_bytes = comps.checked_mul(comp_bytes)?;
        let stride = bv
            .get("byteStride")
            .and_then(|v| v.as_u64())
            .map(|s| s as usize)
            .unwrap_or(elem_bytes)
            .max(elem_bytes);
        let max_items = bin.len().saturating_sub(base) / elem_bytes.max(1);
        let mut out = Vec::with_capacity(count.min(max_items).saturating_mul(comps));
        for i in 0..count {
            let start = i.checked_mul(stride).and_then(|o| base.checked_add(o))?;
            let end = start.checked_add(elem_bytes)?;
            if end > bin.len() {
                break;
            }
            for c in 0..comps {
                let b = c.checked_mul(comp_bytes).and_then(|o| start.checked_add(o))?;
                let val = match comp_type {
                    5126 => f32::from_le_bytes(bin.get(b..b + 4)?.try_into().ok()?),
                    5120 => {
                        let v = bin[b] as i8 as f32;
                        if normalized { (v / 127.0).max(-1.0) } else { v }
                    }
                    5121 => {
                        let v = bin[b] as f32;
                        if normalized { v / 255.0 } else { v }
                    }
                    5122 => {
                        let v = i16::from_le_bytes(bin.get(b..b + 2)?.try_into().ok()?) as f32;
                        if normalized { (v / 32767.0).max(-1.0) } else { v }
                    }
                    5123 => {
                        let v = u16::from_le_bytes(bin.get(b..b + 2)?.try_into().ok()?) as f32;
                        if normalized { v / 65535.0 } else { v }
                    }
                    _ => return None,
                };
                out.push(val);
            }
        }
        Some(out)
    };

    // Build parent map, topological node order, & rest local TRS across glTF nodes
    // so ancestor scales (e.g. Blender Armature 0.01x), non-bone animated parents,
    // and skin inverseBindMatrices are all accounted for accurately.
    let mut node_parent: Vec<Option<usize>> = vec![None; nodes.len()];
    let mut node_rest: Vec<(Vec3, Quat, Vec3)> = Vec::with_capacity(nodes.len());
    for (pi, node) in nodes.iter().enumerate() {
        node_rest.push(gltf_node_rest_trs(node));
        if let Some(kids) = node.get("children").and_then(|c| c.as_array()) {
            for k in kids {
                if let Some(ci) = k.as_u64().map(|v| v as usize) {
                    if ci < node_parent.len() && ci != pi && node_parent[ci].is_none() {
                        node_parent[ci] = Some(pi);
                    }
                }
            }
        }
    }

    // Topological order of all glTF nodes (parents before children) for fast world-matrix evaluation.
    let mut node_topo: Vec<usize> = Vec::with_capacity(nodes.len());
    let mut node_vis: Vec<u8> = vec![0; nodes.len()];
    fn visit_node_topo(ni: usize, parent: &[Option<usize>], vis: &mut [u8], out: &mut Vec<usize>) {
        if vis[ni] != 0 {
            return;
        }
        vis[ni] = 1;
        if let Some(p) = parent[ni] {
            if vis[p] == 0 {
                visit_node_topo(p, parent, vis, out);
            }
        }
        vis[ni] = 2;
        out.push(ni);
    }
    for ni in 0..nodes.len() {
        visit_node_topo(ni, &node_parent, &mut node_vis, &mut node_topo);
    }

    let mut world_rest: Vec<Mat4> = vec![Mat4::IDENTITY; nodes.len()];
    for &ni in &node_topo {
        let (t, r, s) = node_rest[ni];
        let local = Mat4::from_scale_rotation_translation(s, r, t);
        world_rest[ni] = match node_parent[ni] {
            Some(p) => world_rest[p] * local,
            None => local,
        };
    }

    // Collect skin bone nodes (joints + skeleton root + intermediate ancestors) matching
    // export_3d.rs::parse_gltf_skin_bones. All Bone.CFrame values in the imported rig live in
    // glTF world rest space (`world_rest`), NOT `ibm.inverse()`, so rest_world_bones must use
    // `world_rest` as well. Non-joint ancestors of skin bones (e.g. root wrappers animated in a
    // clip) still evaluate into `world_anim` so their motion folds into the root skin bone rather
    // than becoming unmatched phantom Pose parents.
    let mut skin_bone_nodes: std::collections::HashSet<usize> = std::collections::HashSet::new();
    if let Some(skins) = json.get("skins").and_then(|v| v.as_array()) {
        for skin in skins {
            let Some(joints) = skin.get("joints").and_then(|v| v.as_array()) else {
                continue;
            };
            let joint_ids: Vec<usize> = joints
                .iter()
                .filter_map(|v| v.as_u64().map(|x| x as usize))
                .filter(|&ni| ni < nodes.len())
                .collect();
            for &ni in &joint_ids {
                skin_bone_nodes.insert(ni);
            }
            if let Some(skel_root) = skin
                .get("skeleton")
                .and_then(|v| v.as_u64())
                .map(|x| x as usize)
                .filter(|&sr| sr < nodes.len())
            {
                skin_bone_nodes.insert(skel_root);
                for &ji in &joint_ids {
                    let mut chain = Vec::new();
                    let mut cur = ji;
                    let mut guard = 0usize;
                    let mut reached = cur == skel_root;
                    while !reached && guard < nodes.len() {
                        let Some(p) = node_parent.get(cur).copied().flatten() else {
                            break;
                        };
                        guard += 1;
                        if p == skel_root {
                            reached = true;
                            break;
                        }
                        chain.push(p);
                        cur = p;
                    }
                    if reached {
                        for anc in chain {
                            skin_bone_nodes.insert(anc);
                        }
                    }
                }
            } else {
                // Even when `skin.skeleton` is omitted, include unweighted intermediate
                // nodes lying between two weighted joints so their animations are preserved.
                let mut extra_ancs = Vec::new();
                for &ji in &joint_ids {
                    let mut chain = Vec::new();
                    let mut cur = ji;
                    let mut guard = 0usize;
                    while guard < nodes.len() {
                        let Some(p) = node_parent.get(cur).copied().flatten() else {
                            break;
                        };
                        guard += 1;
                        if skin_bone_nodes.contains(&p) {
                            extra_ancs.extend(chain.drain(..));
                            break;
                        }
                        chain.push(p);
                        cur = p;
                    }
                }
                for anc in extra_ancs {
                    skin_bone_nodes.insert(anc);
                }
            }
        }
    }
    let mut skin_root_bones: Vec<usize> = Vec::new();
    let mut non_joint_skin_ancestors: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for &bi in &skin_bone_nodes {
        let mut has_skin_anc = false;
        let mut cur = node_parent.get(bi).copied().flatten();
        let mut guard = 0usize;
        while let Some(p) = cur {
            if guard >= nodes.len() {
                break;
            }
            guard += 1;
            if skin_bone_nodes.contains(&p) {
                has_skin_anc = true;
            } else {
                non_joint_skin_ancestors.insert(p);
            }
            cur = node_parent.get(p).copied().flatten();
        }
        if !has_skin_anc {
            skin_root_bones.push(bi);
        }
    }
    skin_root_bones.sort_unstable();

    let node_bone_name = |node_idx: usize| -> String {
        let raw_bone = nodes
            .get(node_idx)
            .and_then(|n| n.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if let Some(rig) = remap_rig {
            if let Some(mapped) = remap_bone_name(raw_bone, rig) {
                return mapped.to_string();
            }
        }
        if raw_bone.is_empty() {
            format!("Bone_{node_idx}")
        } else {
            raw_bone.to_string()
        }
    };

    let mut parsed_clips = Vec::new();
    for (anim_idx, anim) in anims.iter().enumerate() {
        let anim_name = anim
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                if anims.len() == 1 {
                    "ImportedAnimation".to_string()
                } else {
                    format!("Animation_{}", anim_idx + 1)
                }
            });

        let Some(samplers) = anim.get("samplers").and_then(|v| v.as_array()) else { continue };
        let Some(channels) = anim.get("channels").and_then(|v| v.as_array()) else { continue };

        let mut bone_name_to_raw: HashMap<String, usize> = HashMap::new();
        let mut raw_bones: Vec<(String, usize)> = Vec::new(); // (bone_name, glTF node_idx)
        let mut trans_tracks: HashMap<usize, Vec3Track> = HashMap::new(); // keyed by glTF node_idx
        let mut rot_tracks: HashMap<usize, QuatTrack> = HashMap::new();   // keyed by glTF node_idx
        let mut scale_tracks: HashMap<usize, Vec3Track> = HashMap::new(); // keyed by glTF node_idx
        let mut time_buckets: std::collections::BTreeMap<i64, f32> = std::collections::BTreeMap::new();

        for ch in channels {
            let Some(sampler_idx) = ch.get("sampler").and_then(|v| v.as_u64()).map(|v| v as usize) else { continue };
            let Some(target) = ch.get("target") else { continue };
            let Some(node_idx) = target.get("node").and_then(|v| v.as_u64()).map(|v| v as usize) else { continue };
            if node_idx >= nodes.len() {
                continue;
            }
            let Some(path) = target.get("path").and_then(|v| v.as_str()) else { continue };
            if path != "translation" && path != "rotation" && path != "scale" {
                continue;
            }
            let Some(sampler) = samplers.get(sampler_idx) else { continue };
            let interp = match sampler.get("interpolation").and_then(|v| v.as_str()) {
                Some("STEP") => GltfInterp::Step,
                Some("CUBICSPLINE") => GltfInterp::CubicSpline,
                _ => GltfInterp::Linear,
            };
            let Some(in_idx) = sampler.get("input").and_then(|v| v.as_u64()).map(|v| v as usize) else { continue };
            let Some(out_idx) = sampler.get("output").and_then(|v| v.as_u64()).map(|v| v as usize) else { continue };
            let (Some(times), Some(vals)) = (read_f32s(in_idx), read_f32s(out_idx)) else { continue };
            if times.is_empty() {
                continue;
            }

            if path == "translation" || path == "rotation" {
                if remap_rig.is_none() && non_joint_skin_ancestors.contains(&node_idx) {
                    // Fold non-joint ancestor motion into every descendant root skin bone.
                    for &root_bi in &skin_root_bones {
                        let mut cur = node_parent.get(root_bi).copied().flatten();
                        let mut guard = 0usize;
                        let mut is_desc = false;
                        while let Some(p) = cur {
                            if guard >= nodes.len() {
                                break;
                            }
                            guard += 1;
                            if p == node_idx {
                                is_desc = true;
                                break;
                            }
                            cur = node_parent.get(p).copied().flatten();
                        }
                        if is_desc {
                            let root_name = node_bone_name(root_bi);
                            bone_name_to_raw.entry(root_name.clone()).or_insert_with(|| {
                                let idx = raw_bones.len();
                                raw_bones.push((root_name, root_bi));
                                idx
                            });
                        }
                    }
                } else {
                    let bone_name = node_bone_name(node_idx);
                    bone_name_to_raw.entry(bone_name.clone()).or_insert_with(|| {
                        let idx = raw_bones.len();
                        raw_bones.push((bone_name, node_idx));
                        idx
                    });
                }
            }

            let tuple_mult = if interp == GltfInterp::CubicSpline { 3usize } else { 1usize };
            if path == "translation" || path == "scale" {
                let mut track_times = Vec::with_capacity(times.len());
                let mut track_vals = Vec::with_capacity(times.len() * tuple_mult);
                for (i, &t) in times.iter().enumerate() {
                    if !t.is_finite() || t < 0.0 {
                        continue;
                    }
                    let base = i.saturating_mul(tuple_mult).saturating_mul(3);
                    let needed = tuple_mult * 3;
                    if base.checked_add(needed).is_none_or(|end| end > vals.len()) {
                        break;
                    }
                    time_buckets.entry((t * 1000.0).round() as i64).or_insert(t);
                    track_times.push(t);
                    for k in 0..tuple_mult {
                        let o = base + k * 3;
                        track_vals.push(Vec3::new(vals[o], vals[o + 1], vals[o + 2]));
                    }
                }
                if !track_times.is_empty() {
                    let tr = Vec3Track { interp, times: track_times, values: track_vals };
                    if path == "translation" {
                        trans_tracks.insert(node_idx, tr);
                    } else {
                        scale_tracks.insert(node_idx, tr);
                    }
                }
            } else if path == "rotation" {
                let mut track_times = Vec::with_capacity(times.len());
                let mut track_vals = Vec::with_capacity(times.len() * tuple_mult);
                for (i, &t) in times.iter().enumerate() {
                    if !t.is_finite() || t < 0.0 {
                        continue;
                    }
                    let base = i.saturating_mul(tuple_mult).saturating_mul(4);
                    let needed = tuple_mult * 4;
                    if base.checked_add(needed).is_none_or(|end| end > vals.len()) {
                        break;
                    }
                    time_buckets.entry((t * 1000.0).round() as i64).or_insert(t);
                    track_times.push(t);
                    for k in 0..tuple_mult {
                        let o = base + k * 4;
                        track_vals.push([vals[o], vals[o + 1], vals[o + 2], vals[o + 3]]);
                    }
                }
                if !track_times.is_empty() {
                    rot_tracks.insert(
                        node_idx,
                        QuatTrack { interp, times: track_times, values: track_vals },
                    );
                }
            }
        }

        if time_buckets.is_empty() || raw_bones.is_empty() {
            continue;
        }

        // Resolve nearest animated ancestor for each animated bone.
        let mut raw_parent: Vec<Option<usize>> = vec![None; raw_bones.len()];
        for (bi, (bname, node_idx)) in raw_bones.iter().enumerate() {
            let mut cur = node_parent.get(*node_idx).copied().flatten();
            let mut steps = 0usize;
            while let Some(p_node) = cur {
                if steps >= nodes.len() {
                    break;
                }
                steps += 1;
                let p_name = node_bone_name(p_node);
                if &p_name != bname {
                    if let Some(&p_bi) = bone_name_to_raw.get(&p_name) {
                        raw_parent[bi] = Some(p_bi);
                        break;
                    }
                }
                cur = node_parent.get(p_node).copied().flatten();
            }
        }

        // Topologically order bones (parents before children) with cycle protection.
        let mut state: Vec<u8> = vec![0; raw_bones.len()];
        let mut order: Vec<usize> = Vec::with_capacity(raw_bones.len());
        fn topo_visit(
            bi: usize,
            raw_parent: &[Option<usize>],
            state: &mut [u8],
            order: &mut Vec<usize>,
        ) {
            if state[bi] != 0 {
                return;
            }
            state[bi] = 1;
            if let Some(pi) = raw_parent[bi] {
                if state[pi] == 0 {
                    topo_visit(pi, raw_parent, state, order);
                }
            }
            state[bi] = 2;
            order.push(bi);
        }
        for bi in 0..raw_bones.len() {
            topo_visit(bi, &raw_parent, &mut state, &mut order);
        }

        let mut old_to_new: Vec<usize> = vec![0; raw_bones.len()];
        for (new_idx, &old_idx) in order.iter().enumerate() {
            old_to_new[old_idx] = new_idx;
        }

        let ordered_node_indices: Vec<usize> = order.iter().map(|&old_idx| raw_bones[old_idx].1).collect();
        let rest_world_bones: Vec<RigidTr> = ordered_node_indices
            .iter()
            .map(|&ni| RigidTr::from_mat4(world_rest.get(ni).copied().unwrap_or(Mat4::IDENTITY)))
            .collect();

        let mut rest_local_bones: Vec<RigidTr> = Vec::with_capacity(order.len());
        let mut bones: Vec<GltfBone> = Vec::with_capacity(order.len());
        for (new_idx, &old_idx) in order.iter().enumerate() {
            let parent = raw_parent[old_idx]
                .map(|p| old_to_new[p])
                .filter(|&p_new| p_new < new_idx);
            let rest_local = match parent {
                Some(p) => rest_world_bones[p].inverse().mul(rest_world_bones[new_idx]),
                None => rest_world_bones[new_idx],
            };
            rest_local_bones.push(rest_local);
            // Measure rest_local_pos against the actual skin parent bone (when present) so
            // compute_rig_scale_ratio compares matching Bone.CFrame segments even in partial clips.
            let rig_rest_local_pos = if remap_rig.is_none() && !skin_bone_nodes.is_empty() {
                let ni = ordered_node_indices[new_idx];
                let mut skin_p = None;
                let mut cur = node_parent.get(ni).copied().flatten();
                let mut guard = 0usize;
                while let Some(p) = cur {
                    if guard >= nodes.len() {
                        break;
                    }
                    guard += 1;
                    if skin_bone_nodes.contains(&p) {
                        skin_p = Some(p);
                        break;
                    }
                    cur = node_parent.get(p).copied().flatten();
                }
                match skin_p {
                    Some(p_ni) => RigidTr::from_mat4(world_rest[p_ni])
                        .inverse()
                        .mul(rest_world_bones[new_idx])
                        .pos,
                    None => rest_local.pos,
                }
            } else {
                rest_local.pos
            };
            bones.push(GltfBone {
                name: raw_bones[old_idx].0.clone(),
                parent,
                rest_local_pos: rig_rest_local_pos,
            });
        }

        // Sample every node in topological order at the union of all keyframe timestamps,
        // folding ancestor scales & non-bone parent transforms into world space, then
        // extracting exact Roblox rest-pose deltas: delta = rest_local⁻¹ * anim_local.
        let mut frames = Vec::with_capacity(time_buckets.len());
        let mut world_anim: Vec<Mat4> = vec![Mat4::IDENTITY; nodes.len()];
        for (_, t) in time_buckets {
            for &ni in &node_topo {
                let (t_rest, q_rest, s_rest) = node_rest[ni];
                let t_a = trans_tracks.get(&ni).and_then(|tr| tr.eval(t)).unwrap_or(t_rest);
                let q_a = rot_tracks.get(&ni).and_then(|tr| tr.eval(t)).unwrap_or(q_rest);
                let s_a = scale_tracks.get(&ni).and_then(|tr| tr.eval(t)).unwrap_or(s_rest);
                let local = Mat4::from_scale_rotation_translation(s_a, q_a, t_a);
                world_anim[ni] = match node_parent[ni] {
                    Some(p) => world_anim[p] * local,
                    None => local,
                };
            }
            let anim_world_bones: Vec<RigidTr> = ordered_node_indices
                .iter()
                .map(|&ni| RigidTr::from_mat4(world_anim[ni]))
                .collect();

            let mut poses = HashMap::with_capacity(bones.len());
            for bi in 0..bones.len() {
                let anim_local = match bones[bi].parent {
                    Some(p) => anim_world_bones[p].inverse().mul(anim_world_bones[bi]),
                    None => anim_world_bones[bi],
                };
                let delta = rest_local_bones[bi].inverse().mul(anim_local);
                poses.insert(bi, cframe_from_pos_quat(delta.pos, delta.rot));
            }
            frames.push(SimpleKeyframe { time: t, poses });
        }

        parsed_clips.push(ParsedGltfAnim {
            name: anim_name,
            bones,
            frames,
        });
    }

    if parsed_clips.is_empty() {
        return Err("No keyframe tracks found in glTF animation".to_string());
    }
    Ok(parsed_clips)
}

// ---------------------------------------------------------------------------
// Phase 3: PBR Roughness/Metalness Channel Splitter (glTF G=Rough, B=Metal)
// ---------------------------------------------------------------------------

/// Splits a glTF `metallicRoughnessTexture` (G = roughness, B = metalness) into
/// separate 1-channel grayscale PNG buffers for Roblox `SurfaceAppearance.RoughnessMap`
/// and `SurfaceAppearance.MetalnessMap`.
pub fn split_gltf_metallic_roughness(bytes: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    split_gltf_metallic_roughness_with_factors(bytes, 1.0, 1.0)
}

/// Splits a glTF `metallicRoughnessTexture` (G = roughness, B = metalness) into
/// separate 1-channel `GrayImage` PNG buffers, scaling by `metallic_factor` and
/// `roughness_factor` per the glTF 2.0 PBR specification.
pub fn split_gltf_metallic_roughness_with_factors(
    bytes: &[u8],
    metallic_factor: f32,
    roughness_factor: f32,
) -> Option<(Vec<u8>, Vec<u8>)> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    let mf = if metallic_factor.is_finite() {
        metallic_factor.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let rf = if roughness_factor.is_finite() {
        roughness_factor.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let mut rough = image::GrayImage::new(w, h);
    let mut metal = image::GrayImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels() {
        let g = ((px[1] as f32) * rf).round().clamp(0.0, 255.0) as u8;
        let b = ((px[2] as f32) * mf).round().clamp(0.0, 255.0) as u8;
        rough.put_pixel(x, y, image::Luma([g]));
        metal.put_pixel(x, y, image::Luma([b]));
    }
    let mut rough_png = Vec::new();
    let mut metal_png = Vec::new();
    image::DynamicImage::ImageLuma8(rough)
        .write_to(&mut std::io::Cursor::new(&mut rough_png), image::ImageFormat::Png)
        .ok()?;
    image::DynamicImage::ImageLuma8(metal)
        .write_to(&mut std::io::Cursor::new(&mut metal_png), image::ImageFormat::Png)
        .ok()?;
    Some((rough_png, metal_png))
}

/// Ensures image bytes (including WebP / BMP / TGA) are stored as PNG if needed
/// so Roblox's texture pipeline decodes every format reliably. Inspects actual
/// PNG/JPEG magic bytes rather than trusting the file extension.
pub fn normalize_image_bytes(path: &Path, bytes: Vec<u8>) -> Result<((u32, u32), Vec<u8>), String> {
    let img = image::load_from_memory(&bytes)
        .map_err(|e| format!("Could not decode image {}: {e}", path.display()))?;
    let dims = (img.width(), img.height());
    let is_png = bytes.starts_with(b"\x89PNG\r\n\x1a\n");
    let is_jpeg = bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF;
    if is_png || is_jpeg {
        return Ok((dims, bytes));
    }
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| format!("PNG conversion failed: {e}"))?;
    Ok((dims, png))
}

/// Validates that `bytes` has a supported audio container header (WAV/OGG/FLAC/MP3)
/// and can be decoded by `rodio`.
pub fn validate_audio_bytes(bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("Audio file is empty".into());
    }
    let known_header = (bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE")
        || bytes.starts_with(b"OggS")
        || bytes.starts_with(b"fLaC")
        || bytes.starts_with(b"ID3")
        || (bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0);
    let dec = rodio::Decoder::builder()
        .with_data(std::io::Cursor::new(bytes.to_vec()))
        .with_byte_len(bytes.len() as u64)
        .build();
    match dec {
        Ok(_) => Ok(()),
        Err(e) if !known_header => Err(format!(
            "Unrecognised or unsupported audio format (expected MP3, OGG, WAV, or FLAC): {e}"
        )),
        Err(e) => Err(format!("Could not decode audio data: {e}")),
    }
}

// ---------------------------------------------------------------------------
// Editor Methods (Dialogs, Importers, 3D Import Settings Modal)
// ---------------------------------------------------------------------------

impl Editor {
    pub fn import_animation_dialog(&mut self) {
        let d = Request::new()
            .set_title("Import Animation")
            .add_filter("Animations", &["fbx", "glb", "gltf", "rbxm", "rbxmx"]);
        self.dialogs.start(Purpose::ImportAnimation, d, Kind::PickFile);
    }

    pub fn import_image_dialog(&mut self) {
        let d = Request::new()
            .set_title("Import Image / Decal")
            .add_filter("Images", &["png", "jpg", "jpeg", "webp", "bmp", "tga"]);
        self.dialogs.start(Purpose::ImportImage, d, Kind::PickFile);
    }

    pub fn import_audio_dialog(&mut self) {
        let d = Request::new()
            .set_title("Import Audio")
            .add_filter("Audio", &["mp3", "ogg", "wav", "flac"]);
        self.dialogs.start(Purpose::ImportAudio, d, Kind::PickFile);
    }

    pub fn import_script_dialog(&mut self) {
        let d = Request::new()
            .set_title("Import Script")
            .add_filter("Luau Scripts", &["luau", "lua", "txt"]);
        self.dialogs.start(Purpose::ImportScript, d, Kind::PickFile);
    }

    /// Phase 1: Imports an animation file (FBX / glTF / GLB / RBXM / RBXMX) into
    /// Roblox `KeyframeSequence`(s) inside the selected rig's `AnimSaves` or `ReplicatedStorage`,
    /// preserving raw bone names for skinned `Bone` rigs (e.g., Granny GLB) and remapping for R15/R6.
    pub fn import_animation_file(&mut self, path: PathBuf) {
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                self.error(format!("Could not read {}: {e}", path.display()));
                return;
            }
        };
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

        // Target parent: walk up from selection to find an enclosing rig Model; else ReplicatedStorage.
        let root = self.game.doc.dom.root_ref();
        let selected_rig = self.game.doc.selection.first().copied().and_then(|start| {
            let mut cur = start;
            while cur.is_some() {
                if crate::studio_panels::anim_editor::is_rig_model_ref(&self.game.doc, cur) {
                    return Some(cur);
                }
                cur = self.game.doc.dom.get_by_ref(cur).map(|i| i.parent()).unwrap_or(Ref::none());
            }
            // Fallback to a directly selected Model even without joints yet.
            self.game
                .doc
                .dom
                .get_by_ref(start)
                .filter(|i| i.class == "Model")
                .map(|_| start)
        });
        let parent = if let Some(rig_ref) = selected_rig {
            if let Some(existing) = self.game.doc.find_child(rig_ref, "AnimSaves") {
                existing
            } else {
                self.game.doc.insert(rig_ref, InstanceBuilder::new("Folder").with_name("AnimSaves"))
            }
        } else {
            self.game
                .doc
                .find_child(root, "ReplicatedStorage")
                .unwrap_or_else(|| self.game.doc.default_parent())
        };

        let looks_roblox_model = matches!(ext.as_str(), "rbxm" | "rbxmx")
            || bytes.starts_with(b"<roblox!")
            || bytes.starts_with(b"<roblox")
            || bytes.starts_with(b"<?xml");
        if looks_roblox_model {
            let refs = self.game.doc.paste(&bytes, parent, "Import Animation");
            if refs.is_empty() {
                self.error(format!("Could not decode animation model {}", path.display()));
            } else {
                self.explorer.expanded.insert(parent);
                self.select(refs.clone());
                let clip_r = refs.iter().find_map(|&r| {
                    self.game.doc.dom.descendants_of(r).find_map(|d| {
                        matches!(d.class.as_str(), "KeyframeSequence" | "CurveAnimation")
                            .then_some(d.referent())
                    })
                });
                if let Some(cr) = clip_r {
                    self.select_imported_clip(cr);
                }
                self.info(format!("Imported animation from {}", path.display()));
            }
            return;
        }

        // Detect whether the target rig is a skinned Bone rig (preserve raw bone names)
        // vs a standard R15/R6 Motor6D rig (remap Mixamo/Blender names).
        let remap_rig: Option<RigKind> = if let Some(rig_ref) = selected_rig {
            let has_motor = self.game.doc.dom.descendants_of(rig_ref).any(|d| {
                matches!(d.class.as_str(), "Motor6D" | "AnimationConstraint")
            });
            let has_bone = self.game.doc.dom.descendants_of(rig_ref).any(|d| d.class == "Bone");
            let is_standard_humanoid = self.game.doc.find_named(rig_ref, "UpperTorso").is_some()
                || self.game.doc.find_named(rig_ref, "Torso").is_some();
            if has_bone && (!has_motor || !is_standard_humanoid) {
                None
            } else if self.game.doc.find_named(rig_ref, "UpperTorso").is_some() {
                Some(RigKind::R15)
            } else if self.game.doc.find_named(rig_ref, "Torso").is_some() {
                Some(RigKind::R6)
            } else {
                Some(self.import_3d_settings.target_rig)
            }
        } else {
            Some(self.import_3d_settings.target_rig)
        };
        let r15 = remap_rig != Some(RigKind::R6);
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("ImportedAnimation")
            .to_string();

        if ext == "fbx" || rustudio_core::fbx::is_fbx(&bytes) {
            if remap_rig.is_none() {
                match rustudio_core::fbx_anim::read_skinned_bones(&bytes) {
                    Ok(clip) => {
                        let scale_ratio = selected_rig.map_or(1.0, |rr| {
                            let child_bones: Vec<(&str, Vec3)> = clip
                                .bones
                                .iter()
                                .filter(|b| b.parent.is_some())
                                .map(|b| (b.name.as_str(), b.rest_local.pos.as_vec3()))
                                .collect();
                            compute_rig_scale_ratio(&self.game.doc, rr, &child_bones)
                        });
                        let kfs = self.game.doc.insert(
                            parent,
                            InstanceBuilder::new("KeyframeSequence")
                                .with_name(if clip.name.is_empty() { stem } else { clip.name.clone() })
                                .with_property("Loop", true)
                                .with_property("Priority", Variant::Enum(Enum::from_u32(2))),
                        );
                        for (fi, &time) in clip.times.iter().enumerate() {
                            let kf_ref = self.game.doc.insert(
                                kfs,
                                InstanceBuilder::new("Keyframe")
                                    .with_name(if fi + 1 == clip.times.len() { "End" } else { "Keyframe" })
                                    .with_property("Time", time as f32),
                            );
                            let mut made_poses: Vec<Ref> = Vec::with_capacity(clip.bones.len());
                            for bone in &clip.bones {
                                let parent_ref = bone
                                    .parent
                                    .and_then(|pi| made_poses.get(pi).copied())
                                    .unwrap_or(kf_ref);
                                let cf = bone.poses.get(fi).map_or_else(
                                    || CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity()),
                                    |xf| {
                                        let pos = xf.pos.as_vec3() * scale_ratio;
                                        let rot = xf.rot.as_mat3();
                                        let safe_pos = if pos.is_finite() { pos } else { Vec3::ZERO };
                                        let safe_rot = if rot.is_finite() { rot } else { Mat3::IDENTITY };
                                        rustudio_core::math::Xform {
                                            pos: safe_pos,
                                            rot: safe_rot,
                                        }
                                        .to_cframe()
                                    },
                                );
                                let pose_ref = self.game.doc.insert(
                                    parent_ref,
                                    InstanceBuilder::new("Pose")
                                        .with_name(bone.name.as_str())
                                        .with_property("CFrame", cf)
                                        .with_property("Weight", 1.0f32),
                                );
                                made_poses.push(pose_ref);
                            }
                        }
                        self.explorer.expanded.insert(parent);
                        self.explorer.expanded.insert(kfs);
                        self.select(vec![kfs]);
                        self.select_imported_clip(kfs);
                        self.info(format!(
                            "Imported skinned FBX animation ({} keyframes) from {}",
                            clip.times.len(),
                            path.display()
                        ));
                    }
                    Err(e) => self.error(format!("Could not import FBX animation {}: {e}", path.display())),
                }
                return;
            }
            let fbx_res = rustudio_core::fbx_anim::read(&bytes, r15).and_then(|clip| {
                if clip.bones.is_empty() && r15 {
                    rustudio_core::fbx_anim::read(&bytes, false).or(Ok(clip))
                } else {
                    Ok(clip)
                }
            });
            match fbx_res {
                Ok(clip) => {
                    let kfs = self.game.doc.insert(
                        parent,
                        InstanceBuilder::new("KeyframeSequence")
                            .with_name(if clip.name.is_empty() { stem } else { clip.name.clone() })
                            .with_property("Loop", true)
                            .with_property("Priority", Variant::Enum(Enum::from_u32(2))),
                    );
                    for (fi, &time) in clip.times.iter().enumerate() {
                        let kf_ref = self.game.doc.insert(
                            kfs,
                            InstanceBuilder::new("Keyframe")
                                .with_name(if fi + 1 == clip.times.len() { "End" } else { "Keyframe" })
                                .with_property("Time", time as f32),
                        );
                        let mut made_poses: Vec<Ref> = Vec::with_capacity(clip.bones.len());
                        for bone in &clip.bones {
                            let parent_ref = bone
                                .parent
                                .and_then(|pi| made_poses.get(pi).copied())
                                .unwrap_or(kf_ref);
                            let mapped = remap_rig
                                .and_then(|rk| remap_bone_name(&bone.name, rk))
                                .unwrap_or(&bone.name);
                            let cf = bone.poses.get(fi).map_or_else(
                                || CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity()),
                                |xf| {
                                    let pos = xf.pos.as_vec3();
                                    let rot = xf.rot.as_mat3();
                                    let safe_pos = if pos.is_finite() { pos } else { Vec3::ZERO };
                                    let safe_rot = if rot.is_finite() { rot } else { Mat3::IDENTITY };
                                    rustudio_core::math::Xform {
                                        pos: safe_pos,
                                        rot: safe_rot,
                                    }
                                    .to_cframe()
                                },
                            );
                            let pose_ref = self.game.doc.insert(
                                parent_ref,
                                InstanceBuilder::new("Pose")
                                    .with_name(mapped)
                                    .with_property("CFrame", cf)
                                    .with_property("Weight", 1.0f32),
                            );
                            made_poses.push(pose_ref);
                        }
                    }
                    self.explorer.expanded.insert(parent);
                    self.explorer.expanded.insert(kfs);
                    self.select(vec![kfs]);
                    self.select_imported_clip(kfs);
                    self.info(format!(
                        "Imported FBX animation ({} keyframes) from {}",
                        clip.times.len(),
                        path.display()
                    ));
                }
                Err(e) => self.error(format!("Could not import FBX animation {}: {e}", path.display())),
            }
            return;
        }

        if matches!(ext.as_str(), "glb" | "gltf") {
            match parse_gltf_animations(&bytes, path.parent(), remap_rig) {
                Ok(clips) => {
                    let mut created_kfs = Vec::with_capacity(clips.len());
                    let mut total_kfs = 0usize;
                    for clip in clips {
                        total_kfs += clip.frames.len();
                        let scale_ratio = if remap_rig.is_none() {
                            selected_rig.map_or(1.0, |rr| {
                                let child_bones: Vec<(&str, Vec3)> = clip
                                    .bones
                                    .iter()
                                    .map(|b| (b.name.as_str(), b.rest_local_pos))
                                    .collect();
                                compute_rig_scale_ratio(&self.game.doc, rr, &child_bones)
                            })
                        } else {
                            1.0
                        };
                        let clip_name = if clip.name.is_empty() { stem.clone() } else { clip.name };
                        let kfs = self.game.doc.insert(
                            parent,
                            InstanceBuilder::new("KeyframeSequence")
                                .with_name(clip_name)
                                .with_property("Loop", true)
                                .with_property("Priority", Variant::Enum(Enum::from_u32(2))),
                        );
                        let has_root_bone = clip
                            .bones
                            .iter()
                            .any(|b| b.parent.is_none() && b.name == "HumanoidRootPart");
                        let wrap_with_hrp = remap_rig.is_some() && !has_root_bone;
                        for (fi, kf) in clip.frames.iter().enumerate() {
                            let kf_ref = self.game.doc.insert(
                                kfs,
                                InstanceBuilder::new("Keyframe")
                                    .with_name(if fi + 1 == clip.frames.len() { "End" } else { "Keyframe" })
                                    .with_property("Time", kf.time),
                            );
                            let default_parent = if wrap_with_hrp {
                                self.game.doc.insert(
                                    kf_ref,
                                    InstanceBuilder::new("Pose")
                                        .with_name("HumanoidRootPart")
                                        .with_property("Weight", 0.0f32),
                                )
                            } else {
                                kf_ref
                            };
                            let mut made_poses: Vec<Ref> = Vec::with_capacity(clip.bones.len());
                            for (bi, bone) in clip.bones.iter().enumerate() {
                                let parent_ref = bone
                                    .parent
                                    .and_then(|pi| made_poses.get(pi).copied())
                                    .unwrap_or(default_parent);
                                let mut cf = kf.poses.get(&bi).copied().unwrap_or_else(|| {
                                    CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity())
                                });
                                if (scale_ratio - 1.0).abs() > 1e-4 {
                                    cf.position = Vector3::new(
                                        cf.position.x * scale_ratio,
                                        cf.position.y * scale_ratio,
                                        cf.position.z * scale_ratio,
                                    );
                                }
                                let pose_ref = self.game.doc.insert(
                                    parent_ref,
                                    InstanceBuilder::new("Pose")
                                        .with_name(bone.name.clone())
                                        .with_property("CFrame", cf)
                                        .with_property("Weight", 1.0f32),
                                );
                                made_poses.push(pose_ref);
                            }
                        }
                        self.explorer.expanded.insert(kfs);
                        created_kfs.push(kfs);
                    }
                    self.explorer.expanded.insert(parent);
                    if let Some(&first_kfs) = created_kfs.first() {
                        self.select(created_kfs.clone());
                        self.select_imported_clip(first_kfs);
                    }
                    self.info(format!(
                        "Imported {} glTF animation(s) ({total_kfs} keyframes) from {}",
                        created_kfs.len(),
                        path.display()
                    ));
                }
                Err(e) => self.error(format!("Could not import glTF animation {}: {e}", path.display())),
            }
            return;
        }

        self.error(format!("Unsupported animation format: {}", path.display()));
    }

    /// Automatically imports all embedded animations from a 3D model file (`.glb`, `.gltf`, `.fbx`)
    /// into `rig_ref/AnimSaves/` as named `KeyframeSequence` instances. Returns the number of clips imported.
    pub(crate) fn import_embedded_animations_into(
        &mut self,
        rig_ref: Ref,
        bytes: &[u8],
        base_dir: Option<&std::path::Path>,
        fmt: &str,
        fallback_stem: &str,
    ) -> usize {
        use rbx_dom_weak::types::{CFrame, Enum, Matrix3, Variant, Vector3};

        let mut tmp_dom = rbx_dom_weak::WeakDom::new(InstanceBuilder::new("Folder"));
        let tmp_root = tmp_dom.root_ref();
        let mut built_kfs: Vec<Ref> = Vec::new();
        if matches!(fmt, "glb" | "gltf") {
            if let Ok(clips) = parse_gltf_animations(bytes, base_dir, None) {
                for clip in clips {
                    if clip.frames.is_empty() || clip.bones.is_empty() {
                        continue;
                    }
                    let child_bones: Vec<(&str, Vec3)> = clip
                        .bones
                        .iter()
                        .map(|b| (b.name.as_str(), b.rest_local_pos))
                        .collect();
                    let scale_ratio = compute_rig_scale_ratio(&self.game.doc, rig_ref, &child_bones);
                    let clip_name = if clip.name.is_empty() {
                        fallback_stem.to_string()
                    } else {
                        clip.name
                    };
                    let kfs = tmp_dom.insert(
                        tmp_root,
                        InstanceBuilder::new("KeyframeSequence")
                            .with_name(clip_name)
                            .with_property("Loop", true)
                            .with_property("Priority", Variant::Enum(Enum::from_u32(2))),
                    );
                    for (fi, kf) in clip.frames.iter().enumerate() {
                        let kf_ref = tmp_dom.insert(
                            kfs,
                            InstanceBuilder::new("Keyframe")
                                .with_name(if fi + 1 == clip.frames.len() { "End" } else { "Keyframe" })
                                .with_property("Time", kf.time),
                        );
                        let mut made_poses: Vec<Ref> = Vec::with_capacity(clip.bones.len());
                        for (bi, bone) in clip.bones.iter().enumerate() {
                            let parent_ref = bone
                                .parent
                                .and_then(|pi| made_poses.get(pi).copied())
                                .unwrap_or(kf_ref);
                            let mut cf = kf.poses.get(&bi).copied().unwrap_or_else(|| {
                                CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity())
                            });
                            if (scale_ratio - 1.0).abs() > 1e-4 {
                                cf.position = Vector3::new(
                                    cf.position.x * scale_ratio,
                                    cf.position.y * scale_ratio,
                                    cf.position.z * scale_ratio,
                                );
                            }
                            let pose_ref = tmp_dom.insert(
                                parent_ref,
                                InstanceBuilder::new("Pose")
                                    .with_name(bone.name.clone())
                                    .with_property("CFrame", cf)
                                    .with_property("Weight", 1.0f32),
                            );
                            made_poses.push(pose_ref);
                        }
                    }
                    built_kfs.push(kfs);
                }
            }
            if !built_kfs.is_empty() {
                let anim_saves = if let Some(existing) = self.game.doc.find_child(rig_ref, "AnimSaves") {
                    existing
                } else {
                    self.game.doc.insert(rig_ref, InstanceBuilder::new("Folder").with_name("AnimSaves"))
                };
                let created_kfs = self.game.doc.paste_dom_groups(
                    tmp_dom,
                    vec![(built_kfs, anim_saves)],
                    "Import embedded animations",
                );
                if let Some(&first_kfs) = created_kfs.first() {
                    self.select_imported_clip(first_kfs);
                }
                return created_kfs.len();
            }
            return 0;
        }
        let mut anim_saves_ref: Option<Ref> = None;
        let mut get_anim_saves = |doc: &mut rustudio_core::doc::Document| -> Ref {
            if let Some(r) = anim_saves_ref {
                return r;
            }
            let r = if let Some(existing) = doc.find_child(rig_ref, "AnimSaves") {
                existing
            } else {
                doc.insert(rig_ref, InstanceBuilder::new("Folder").with_name("AnimSaves"))
            };
            anim_saves_ref = Some(r);
            r
        };
        let mut created_kfs: Vec<Ref> = Vec::new();
        if fmt == "fbx" {
            if let Ok(sc) = rustudio_core::fbx_anim::read_skinned_bones(bytes) {
                if !sc.times.is_empty() && !sc.bones.is_empty() {
                    let child_bones: Vec<(&str, Vec3)> = sc
                        .bones
                        .iter()
                        .filter(|b| b.parent.is_some())
                        .map(|b| (b.name.as_str(), b.rest_local.pos.as_vec3()))
                        .collect();
                    let scale_ratio = compute_rig_scale_ratio(&self.game.doc, rig_ref, &child_bones);
                    let clip_name = if sc.name.is_empty() {
                        fallback_stem.to_string()
                    } else {
                        sc.name
                    };
                    let parent = get_anim_saves(&mut self.game.doc);
                    let kfs = self.game.doc.insert(
                        parent,
                        InstanceBuilder::new("KeyframeSequence")
                            .with_name(clip_name)
                            .with_property("Loop", true)
                            .with_property("Priority", Variant::Enum(Enum::from_u32(2))),
                    );
                    for (fi, &time) in sc.times.iter().enumerate() {
                        let kf_ref = self.game.doc.insert(
                            kfs,
                            InstanceBuilder::new("Keyframe")
                                .with_name(if fi + 1 == sc.times.len() { "End" } else { "Keyframe" })
                                .with_property("Time", time as f32),
                        );
                        let mut made_poses: Vec<Ref> = Vec::with_capacity(sc.bones.len());
                        for bone in &sc.bones {
                            let parent_ref = bone
                                .parent
                                .and_then(|pi| made_poses.get(pi).copied())
                                .unwrap_or(kf_ref);
                            let cf = bone.poses.get(fi).map_or_else(
                                || CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity()),
                                |xf| {
                                    let pos = xf.pos.as_vec3() * scale_ratio;
                                    let rot = xf.rot.as_mat3();
                                    let safe_pos = if pos.is_finite() { pos } else { Vec3::ZERO };
                                    let safe_rot = if rot.is_finite() { rot } else { Mat3::IDENTITY };
                                    rustudio_core::math::Xform { pos: safe_pos, rot: safe_rot }.to_cframe()
                                },
                            );
                            let pose_ref = self.game.doc.insert(
                                parent_ref,
                                InstanceBuilder::new("Pose")
                                    .with_name(bone.name.clone())
                                    .with_property("CFrame", cf)
                                    .with_property("Weight", 1.0f32),
                            );
                            made_poses.push(pose_ref);
                        }
                    }
                    created_kfs.push(kfs);
                }
            }
        }
        if let Some(saves) = anim_saves_ref {
            self.explorer.expanded.insert(saves);
        }
        created_kfs.len()
    }

    /// Phase 2A: Imports a local image (PNG/JPG/WEBP/BMP/TGA) as an `ImageLabel`
    /// (if a GUI container is selected), a `Decal` on a selected `BasePart`, or
    /// a new sized `Part` + `Decal` in front of the camera.
    pub fn import_image_file(&mut self, path: PathBuf) {
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                self.error(format!("Could not read {}: {e}", path.display()));
                return;
            }
        };
        let ((w, h), normalized) = match normalize_image_bytes(&path, bytes) {
            Ok(v) => v,
            Err(e) => {
                self.error(e);
                return;
            }
        };
        let seq = next_seq();
        let tex_id = format!("rbxtemp://rustudio/import/image/{seq}");
        rustudio_core::assets::register_generated(&tex_id, normalized);
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("ImportedImage")
            .to_string();

        let sel = self.game.doc.selection.first().copied();
        let sel_class = sel
            .and_then(|r| self.game.doc.dom.get_by_ref(r))
            .map(|i| i.class.as_str())
            .unwrap_or("");

        if matches!(
            sel_class,
            "ScreenGui" | "SurfaceGui" | "BillboardGui" | "Frame" | "ScrollingFrame" | "CanvasGroup"
        ) {
            let parent = sel.unwrap();
            let r = self.game.doc.insert(
                parent,
                InstanceBuilder::new("ImageLabel")
                    .with_name(stem)
                    .with_property("Image", Variant::ContentId(tex_id.clone().into()))
                    .with_property("ImageContent", Variant::Content(Content::from_uri(tex_id)))
                    .with_property("Size", Variant::UDim2(UDim2::new(
                        rbx_dom_weak::types::UDim::new(0.0, w.min(512) as i32),
                        rbx_dom_weak::types::UDim::new(0.0, h.min(512) as i32),
                    ))),
            );
            self.explorer.expanded.insert(parent);
            self.select(vec![r]);
            self.info(format!("Imported image ({w}×{h}) as ImageLabel from {}", path.display()));
            return;
        }

        if let Some(part_ref) = sel.filter(|_| rustudio_core::doc::is_a(sel_class, "BasePart")) {
            let r = self.game.doc.insert(
                part_ref,
                InstanceBuilder::new("Decal")
                    .with_name(stem)
                    .with_property("Texture", Variant::ContentId(tex_id.clone().into()))
                    .with_property("TextureContent", Variant::Content(Content::from_uri(tex_id))),
            );
            self.explorer.expanded.insert(part_ref);
            self.select(vec![r]);
            self.info(format!("Applied image ({w}×{h}) as Decal from {}", path.display()));
            return;
        }

        let aspect = (w.max(1) as f32) / (h.max(1) as f32);
        let part_h = 6.0f32;
        let part_w = (part_h * aspect).clamp(1.0, 24.0);
        let pos = self.game.cam.pos + self.game.cam.forward() * 14.0;
        let pos = Vec3::new(pos.x, pos.y.max(part_h * 0.5 + 0.5), pos.z);
        let parent = self.game.doc.default_parent();
        let part = self.game.doc.insert(
            parent,
            InstanceBuilder::new("Part")
                .with_name(stem.clone())
                .with_property("Size", Vector3::new(part_w, part_h, 0.2))
                .with_property("CFrame", CFrame::new(Vector3::new(pos.x, pos.y, pos.z), Matrix3::identity()))
                .with_property("Anchored", true),
        );
        let _ = self.game.doc.insert(
            part,
            InstanceBuilder::new("Decal")
                .with_name(stem)
                .with_property("Texture", Variant::ContentId(tex_id.clone().into()))
                .with_property("TextureContent", Variant::Content(Content::from_uri(tex_id))),
        );
        self.explorer.expanded.insert(parent);
        self.explorer.expanded.insert(part);
        self.select(vec![part]);
        self.info(format!("Imported image ({w}×{h}) from {}", path.display()));
    }

    /// Phase 2B: Imports a local audio file (MP3/OGG/WAV/FLAC) as a `Sound` instance.
    pub fn import_audio_file(&mut self, path: PathBuf) {
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                self.error(format!("Could not read {}: {e}", path.display()));
                return;
            }
        };
        if let Err(e) = validate_audio_bytes(&bytes) {
            self.error(format!("Invalid audio file {}: {e}", path.display()));
            return;
        }
        let seq = next_seq();
        let sound_id = format!("rbxtemp://rustudio/import/audio/{seq}");
        rustudio_core::assets::register_generated(&sound_id, bytes);
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("ImportedSound")
            .to_string();
        let root = self.game.doc.dom.root_ref();
        let parent = self
            .game
            .doc
            .selection
            .first()
            .copied()
            .filter(|&r| self.game.doc.exists(r) && r != root)
            .or_else(|| self.game.doc.find_child(root, "SoundService"))
            .unwrap_or_else(|| self.game.doc.default_parent());
        let r = self.game.doc.insert(
            parent,
            InstanceBuilder::new("Sound")
                .with_name(stem)
                .with_property("SoundId", Variant::ContentId(sound_id.clone().into()))
                .with_property("AudioContent", Variant::Content(Content::from_uri(sound_id)))
                .with_property("Volume", 0.5f32),
        );
        self.explorer.expanded.insert(parent);
        self.select(vec![r]);
        self.info(format!("Imported audio from {}", path.display()));
    }

    /// Phase 2C: Imports a local `.lua` / `.luau` / `.txt` file as a `Script`,
    /// `LocalScript` (`.client.luau`), or `ModuleScript` (`.module.luau`).
    pub fn import_script_file(&mut self, path: PathBuf) {
        let source = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                self.error(format!("Could not read {}: {e}", path.display()));
                return;
            }
        };
        let fname = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("ImportedScript.luau");
        let lower = fname.to_ascii_lowercase();
        let (class, default_service, strip_suffix) = if lower.ends_with(".client.luau") || lower.ends_with(".client.lua") {
            ("LocalScript", "StarterPlayer", ".client")
        } else if lower.ends_with(".module.luau") || lower.ends_with(".module.lua") {
            ("ModuleScript", "ReplicatedStorage", ".module")
        } else {
            ("Script", "ServerScriptService", ".server")
        };
        let mut name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("ImportedScript")
            .to_string();
        if let Some(stripped) = name.strip_suffix(strip_suffix) {
            if !stripped.is_empty() {
                name = stripped.to_string();
            }
        }
        let root = self.game.doc.dom.root_ref();
        let parent = self
            .game
            .doc
            .selection
            .first()
            .copied()
            .filter(|&r| self.game.doc.exists(r) && r != root)
            .or_else(|| self.game.doc.find_child(root, default_service))
            .unwrap_or_else(|| self.game.doc.default_parent());
        let r = self.game.doc.insert(
            parent,
            InstanceBuilder::new(class)
                .with_name(name)
                .with_property("Source", source),
        );
        self.explorer.expanded.insert(parent);
        self.select(vec![r]);
        self.info(format!("Imported {class} from {}", path.display()));
    }

    /// Phase 3: Mobile-clamped 3D Import Settings modal (scale, anchored, PBR SurfaceAppearance, placement).
    pub fn import_3d_settings_modal(&mut self, ctx: &egui::Context) {
        let Some(path) = self.import_3d_settings.pending_path.clone() else {
            return;
        };
        let mut confirm = false;
        let mut cancel = false;
        let screen = ctx.content_rect();
        let max_w = (screen.width() - 32.0).clamp(260.0, 440.0);
        let max_h = (screen.height() - 110.0).max(160.0);

        egui::Modal::new(egui::Id::new("import_3d_settings_modal")).show(ctx, |ui| {
            ui.set_max_width(max_w);
            egui::ScrollArea::vertical()
                .id_salt("import_3d_settings_scroll")
                .max_height(max_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.label(RichText::new("Import 3D Settings").strong().size(15.0));
                    ui.add_space(4.0);
                    let fname = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string());
                    ui.label(RichText::new(fname).color(rustudio_engine::theme::TEXT_DIM));
                    ui.add_space(8.0);

                    ui.horizontal(|ui| {
                        ui.label("Scale:");
                        ui.add(
                            egui::DragValue::new(&mut self.import_3d_settings.scale)
                                .speed(0.05)
                                .range(0.001..=100.0)
                                .suffix("×"),
                        );
                        if ui.small_button("1×").clicked() {
                            self.import_3d_settings.scale = 1.0;
                        }
                        if ui.small_button("0.01×").on_hover_text("cm → studs").clicked() {
                            self.import_3d_settings.scale = 0.01;
                        }
                        if ui.small_button("3.57×").on_hover_text("meters → studs").clicked() {
                            self.import_3d_settings.scale = 3.5714;
                        }
                    });
                    ui.add_space(4.0);
                    ui.checkbox(&mut self.import_3d_settings.anchored, "Anchored");
                    ui.checkbox(
                        &mut self.import_3d_settings.import_pbr,
                        "Import PBR Materials (SurfaceAppearance)",
                    );
                    ui.checkbox(
                        &mut self.import_3d_settings.insert_at_camera,
                        "Place in front of camera",
                    );
                });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Import").clicked() {
                    confirm = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });

        if confirm {
            self.import_3d_settings.pending_path = None;
            self.import_3d_file(path);
        } else if cancel {
            self.import_3d_settings.pending_path = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaps_mixamo_and_blender_bones_to_r15_and_r6() {
        assert_eq!(remap_bone_name("mixamorig:Hips", RigKind::R15), Some("LowerTorso"));
        assert_eq!(remap_bone_name("mixamorig:LeftArm", RigKind::R15), Some("LeftUpperArm"));
        assert_eq!(remap_bone_name("mixamorig:RightForeArm", RigKind::R15), Some("RightLowerArm"));
        assert_eq!(remap_bone_name("DEF-thigh.L", RigKind::R15), Some("LeftUpperLeg"));
        assert_eq!(remap_bone_name("upper_arm.R", RigKind::R6), Some("Right Arm"));
        assert_eq!(remap_bone_name("mixamorig:Hips", RigKind::R6), Some("Torso"));
    }

    #[test]
    fn normalize_image_bytes_checks_magic_not_extension() {
        let mut img = image::RgbaImage::new(2, 2);
        for p in img.pixels_mut() {
            *p = image::Rgba([10, 20, 30, 255]);
        }
        let mut webp = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut webp), image::ImageFormat::WebP)
            .unwrap();
        // WebP bytes misnamed as .png must be converted to real PNG.
        let ((w, h), out) = normalize_image_bytes(Path::new("fake.png"), webp).unwrap();
        assert_eq!((w, h), (2, 2));
        assert!(out.starts_with(b"\x89PNG\r\n\x1a\n"));

        // Real PNG bytes with an unknown extension pass through untouched.
        let (_, passthrough) = normalize_image_bytes(Path::new("blob.bin"), out.clone()).unwrap();
        assert_eq!(passthrough, out);
    }

    #[test]
    fn split_metallic_roughness_emits_luma8_with_factors() {
        let mut img = image::RgbaImage::new(2, 1);
        img.put_pixel(0, 0, image::Rgba([0, 200, 100, 255]));
        img.put_pixel(1, 0, image::Rgba([0, 100, 200, 255]));
        let mut mr_png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut mr_png), image::ImageFormat::Png)
            .unwrap();

        let (rough_png, metal_png) =
            split_gltf_metallic_roughness_with_factors(&mr_png, 0.5, 0.25).unwrap();
        let rough = image::load_from_memory(&rough_png).unwrap();
        let metal = image::load_from_memory(&metal_png).unwrap();
        assert_eq!(rough.color(), image::ColorType::L8);
        assert_eq!(metal.color(), image::ColorType::L8);
        assert_eq!(rough.to_luma8().get_pixel(0, 0)[0], 50);
        assert_eq!(metal.to_luma8().get_pixel(1, 0)[0], 100);
    }


    fn build_test_glb(json_val: &serde_json::Value, bin: &[u8]) -> Vec<u8> {
        let mut json_bytes = serde_json::to_vec(json_val).unwrap();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        let mut bin_bytes = bin.to_vec();
        while bin_bytes.len() % 4 != 0 {
            bin_bytes.push(0);
        }
        let total_len = 12 + 8 + json_bytes.len() + 8 + bin_bytes.len();
        let mut out = Vec::with_capacity(total_len);
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total_len as u32).to_le_bytes());
        out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&json_bytes);
        out.extend_from_slice(&(bin_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&bin_bytes);
        out
    }

    #[test]
    fn gltf_skinned_bone_anim_rest_delta_multichannel_union_and_cubicspline() {
        // Build binary buffer:
        // 0: times_trans = [0.0, 1.0] (2 floats = 8 bytes)
        // 1: vals_trans (CUBICSPLINE, 2 keys * 3 vec3s = 18 floats = 72 bytes):
        //    key0: in=(0,0,0), val=(1,2,3) [rest], out=(0,0,0)
        //    key1: in=(0,0,0), val=(1,4,3) [+2 on Y], out=(0,0,0)
        // 2: times_rot = [0.0, 0.5, 1.0] (3 floats = 12 bytes)
        // 3: vals_rot (LINEAR, normalized SHORT 5122, 3 * 4 i16 = 24 bytes):
        //    rest rot is +90° about Y; anim rotates from +90° to +180° (delta = +90° Y at t=1.0, +45° at t=0.5)
        let mut bin = Vec::new();
        let push_f32s = |bin: &mut Vec<u8>, xs: &[f32]| -> (usize, usize) {
            let off = bin.len();
            for &x in xs {
                bin.extend_from_slice(&x.to_le_bytes());
            }
            (off, bin.len() - off)
        };
        let (off_tt, len_tt) = push_f32s(&mut bin, &[0.0, 1.0]);
        let (off_vt, len_vt) = push_f32s(
            &mut bin,
            &[
                0.0, 0.0, 0.0, 1.0, 2.0, 3.0, 0.0, 0.0, 0.0, // key 0 (in, val, out)
                0.0, 0.0, 0.0, 1.0, 4.0, 3.0, 0.0, 0.0, 0.0, // key 1 (in, val, out)
            ],
        );
        let (off_tr, len_tr) = push_f32s(&mut bin, &[0.0, 0.5, 1.0]);
        let q0 = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        let q1 = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2 + std::f32::consts::FRAC_PI_4);
        let q2 = Quat::from_rotation_y(std::f32::consts::PI);
        let off_vr = bin.len();
        for q in [q0, q1, q2] {
            for c in [q.x, q.y, q.z, q.w] {
                let s = (c * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
                bin.extend_from_slice(&s.to_le_bytes());
            }
        }
        let len_vr = bin.len() - off_vr;

        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": off_tt, "byteLength": len_tt },
                { "buffer": 0, "byteOffset": off_vt, "byteLength": len_vt },
                { "buffer": 0, "byteOffset": off_tr, "byteLength": len_tr },
                { "buffer": 0, "byteOffset": off_vr, "byteLength": len_vr }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 2, "type": "SCALAR" },
                { "bufferView": 1, "componentType": 5126, "count": 6, "type": "VEC3" },
                { "bufferView": 2, "componentType": 5126, "count": 3, "type": "SCALAR" },
                { "bufferView": 3, "componentType": 5122, "normalized": true, "count": 3, "type": "VEC4" }
            ],
            "nodes": [
                {
                    "name": "Granny_Hips",
                    "translation": [1.0, 2.0, 3.0],
                    "rotation": [q0.x, q0.y, q0.z, q0.w],
                    "children": [1]
                },
                {
                    "name": "Granny_Head",
                    "translation": [0.0, 1.5, 0.0]
                }
            ],
            "animations": [
                {
                    "name": "GrannyWalk",
                    "samplers": [
                        { "input": 0, "output": 1, "interpolation": "CUBICSPLINE" },
                        { "input": 2, "output": 3, "interpolation": "LINEAR" }
                    ],
                    "channels": [
                        { "sampler": 0, "target": { "node": 0, "path": "translation" } },
                        { "sampler": 1, "target": { "node": 0, "path": "rotation" } }
                    ]
                },
                {
                    "name": "GrannyAttack",
                    "samplers": [
                        { "input": 2, "output": 3, "interpolation": "STEP" }
                    ],
                    "channels": [
                        { "sampler": 0, "target": { "node": 1, "path": "rotation" } }
                    ]
                }
            ]
        });

        let glb = build_test_glb(&json, &bin);
        let clips = parse_gltf_animations(&glb, None, None).expect("parse glb anims");
        assert_eq!(clips.len(), 2, "must import all animations from GLB");
        assert_eq!(clips[0].name, "GrannyWalk");
        assert_eq!(clips[1].name, "GrannyAttack");
        assert_eq!(clips[0].bones[0].name, "Granny_Hips");

        // Union of timestamps [0.0, 0.5, 1.0] => 3 frames
        assert_eq!(clips[0].frames.len(), 3);
        assert!((clips[0].frames[1].time - 0.5).abs() < 1e-4);

        // At t=0.0: anim == rest => delta pos == (0,0,0) and delta rot == identity!
        let p0 = clips[0].frames[0].poses[&0];
        assert!(Vec3::new(p0.position.x, p0.position.y, p0.position.z).length() < 1e-4);
        let xf0 = rustudio_core::math::Xform::from_cframe(&p0);
        assert!(Quat::from_mat3(&xf0.rot).angle_between(Quat::IDENTITY) < 1e-3);

        // At t=0.5 (missing from translation channel, present in rotation channel):
        // translation must be smoothly Hermite-interpolated to +1.0 on Y (NOT dropped to 0 or -t_rest!)
        let p_mid = clips[0].frames[1].poses[&0];
        assert!((p_mid.position.y - 1.0).abs() < 1e-3, "expected delta_pos.y=1.0 at t=0.5, got {}", p_mid.position.y);
        assert!(p_mid.position.x.abs() < 1e-3 && p_mid.position.z.abs() < 1e-3);
        let xf_mid = rustudio_core::math::Xform::from_cframe(&p_mid);
        let expected_mid_q = Quat::from_rotation_y(std::f32::consts::FRAC_PI_4);
        assert!(Quat::from_mat3(&xf_mid.rot).angle_between(expected_mid_q) < 1e-2);

        // At t=1.0: delta pos == (0, 2, 0) and delta rot == +90° Y
        let p1 = clips[0].frames[2].poses[&0];
        assert!((p1.position.y - 2.0).abs() < 1e-3);
        let xf1 = rustudio_core::math::Xform::from_cframe(&p1);
        let expected_end_q = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        assert!(Quat::from_mat3(&xf1.rot).angle_between(expected_end_q) < 1e-2);
    }

    #[test]
    fn validate_audio_bytes_rejects_garbage_and_accepts_wav() {
        assert!(validate_audio_bytes(b"").is_err());
        assert!(validate_audio_bytes(b"not valid audio data at all").is_err());
        // Minimal 1-channel 16-bit PCM WAV with 4 samples.
        let mut wav = Vec::new();
        let data_len = 8u32;
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&88200u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend_from_slice(&[0u8; 8]);
        assert!(validate_audio_bytes(&wav).is_ok());
    }

    #[test]
    fn gltf_armature_scale_and_rotated_parent_child_chain_reconstructs_exact_world_pose() {
        // Simulates a Blender/Mixamo/Unity GLB export (like GrannyMesh):
        //   Node 0: Armature (scale = 0.01 cm->m, rotation = +90° X)
        //   Node 1: Hips (translation = [0, 100, 0] cm, rotation = +45° Y)
        //     - Animated translation: [0, 100, 0] -> [50, 150, 0] cm
        //     - Animated rotation: +45° Y -> +90° Y
        //   Node 2: Spine (translation = [0, 40, 0] cm, rotation = +30° Z)
        //     - Partial TRS: ROTATION ONLY (+30° Z -> -15° Z); translation stays at rest [0, 40, 0] cm!
        let mut bin = Vec::new();
        let push_f32s = |bin: &mut Vec<u8>, xs: &[f32]| -> (usize, usize) {
            let off = bin.len();
            for &x in xs {
                bin.extend_from_slice(&x.to_le_bytes());
            }
            (off, bin.len() - off)
        };
        let q_arm = Quat::from_rotation_x(std::f32::consts::FRAC_PI_2);
        let q_hips_rest = Quat::from_rotation_y(std::f32::consts::FRAC_PI_4);
        let q_hips_anim = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        let q_spine_rest = Quat::from_rotation_z(30.0f32.to_radians());
        let q_spine_anim = Quat::from_rotation_z((-15.0f32).to_radians());

        let (off_t, len_t) = push_f32s(&mut bin, &[0.0, 1.0]);
        let (off_ht, len_ht) = push_f32s(&mut bin, &[0.0, 100.0, 0.0, 50.0, 150.0, 0.0]);
        let (off_hr, len_hr) = push_f32s(
            &mut bin,
            &[
                q_hips_rest.x, q_hips_rest.y, q_hips_rest.z, q_hips_rest.w,
                q_hips_anim.x, q_hips_anim.y, q_hips_anim.z, q_hips_anim.w,
            ],
        );
        let (off_sr, len_sr) = push_f32s(
            &mut bin,
            &[
                q_spine_rest.x, q_spine_rest.y, q_spine_rest.z, q_spine_rest.w,
                q_spine_anim.x, q_spine_anim.y, q_spine_anim.z, q_spine_anim.w,
            ],
        );

        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": off_t, "byteLength": len_t },
                { "buffer": 0, "byteOffset": off_ht, "byteLength": len_ht },
                { "buffer": 0, "byteOffset": off_hr, "byteLength": len_hr },
                { "buffer": 0, "byteOffset": off_sr, "byteLength": len_sr }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 2, "type": "SCALAR" },
                { "bufferView": 1, "componentType": 5126, "count": 2, "type": "VEC3" },
                { "bufferView": 2, "componentType": 5126, "count": 2, "type": "VEC4" },
                { "bufferView": 3, "componentType": 5126, "count": 2, "type": "VEC4" }
            ],
            "nodes": [
                {
                    "name": "Armature",
                    "scale": [0.01, 0.01, 0.01],
                    "rotation": [q_arm.x, q_arm.y, q_arm.z, q_arm.w],
                    "children": [1]
                },
                {
                    "name": "Hips",
                    "translation": [0.0, 100.0, 0.0],
                    "rotation": [q_hips_rest.x, q_hips_rest.y, q_hips_rest.z, q_hips_rest.w],
                    "children": [2]
                },
                {
                    "name": "Spine",
                    "translation": [0.0, 40.0, 0.0],
                    "rotation": [q_spine_rest.x, q_spine_rest.y, q_spine_rest.z, q_spine_rest.w]
                }
            ],
            "animations": [{
                "name": "Walk",
                "samplers": [
                    { "input": 0, "output": 1, "interpolation": "LINEAR" },
                    { "input": 0, "output": 2, "interpolation": "LINEAR" },
                    { "input": 0, "output": 3, "interpolation": "LINEAR" }
                ],
                "channels": [
                    { "sampler": 0, "target": { "node": 1, "path": "translation" } },
                    { "sampler": 1, "target": { "node": 1, "path": "rotation" } },
                    { "sampler": 2, "target": { "node": 2, "path": "rotation" } }
                ]
            }]
        });

        let glb = build_test_glb(&json, &bin);
        let clips = parse_gltf_animations(&glb, None, None).expect("parse glb");
        assert_eq!(clips.len(), 1);
        let clip = &clips[0];
        let hips_idx = clip.bones.iter().position(|b| b.name == "Hips").unwrap();
        let spine_idx = clip.bones.iter().position(|b| b.name == "Spine").unwrap();
        assert_eq!(clip.bones[spine_idx].parent, Some(hips_idx));

        // Ground-truth world transforms at rest and at t = 1.0:
        let m_arm = Mat4::from_scale_rotation_translation(Vec3::splat(0.01), q_arm, Vec3::ZERO);
        let m_hips_rest = m_arm * Mat4::from_rotation_translation(q_hips_rest, Vec3::new(0.0, 100.0, 0.0));
        let m_spine_rest = m_hips_rest * Mat4::from_rotation_translation(q_spine_rest, Vec3::new(0.0, 40.0, 0.0));
        let m_hips_anim = m_arm * Mat4::from_rotation_translation(q_hips_anim, Vec3::new(50.0, 150.0, 0.0));
        let m_spine_anim = m_hips_anim * Mat4::from_rotation_translation(q_spine_anim, Vec3::new(0.0, 40.0, 0.0));

        // Simulate Roblox skin.rs: Bone.World = Parent.World * Bone.CFrame * Bone.Transform
        let r_hips_rest = RigidTr::from_mat4(m_hips_rest);
        let r_spine_rest = RigidTr::from_mat4(m_spine_rest);
        let bone_hips_cf = r_hips_rest;
        let bone_spine_cf = r_hips_rest.inverse().mul(r_spine_rest);

        let f1 = &clip.frames[1];
        let xf_from_cf = |cf: CFrame| -> RigidTr {
            let x = rustudio_core::math::Xform::from_cframe(&cf);
            RigidTr { pos: x.pos, rot: Quat::from_mat3(&x.rot).normalize() }
        };
        let t_hips = xf_from_cf(f1.poses[&hips_idx]);
        let t_spine = xf_from_cf(f1.poses[&spine_idx]);

        // Spine was rotation-only, so its translation delta must be zero!
        assert!(t_spine.pos.length() < 1e-4, "expected zero pos delta for rotation-only track, got {:?}", t_spine.pos);
        // Hips translation delta magnitude must be ~0.707m (sqrt(0.5^2 + 0.5^2)), NOT 70.7m!
        assert!((t_hips.pos.length() - 0.70710678).abs() < 1e-3, "Armature 0.01 scale not applied: {:?}", t_hips.pos);

        let sim_hips_world = bone_hips_cf.mul(t_hips);
        let sim_spine_world = sim_hips_world.mul(bone_spine_cf).mul(t_spine);
        let want_hips = RigidTr::from_mat4(m_hips_anim);
        let want_spine = RigidTr::from_mat4(m_spine_anim);

        assert!((sim_hips_world.pos - want_hips.pos).length() < 1e-4, "Hips world pos mismatch");
        assert!(sim_hips_world.rot.dot(want_hips.rot).abs() > 0.9999, "Hips world rot mismatch");
        assert!((sim_spine_world.pos - want_spine.pos).length() < 1e-4, "Spine world pos mismatch");
        assert!(sim_spine_world.rot.dot(want_spine.rot).abs() > 0.9999, "Spine world rot mismatch");
    }

    #[test]
    fn gltf_skin_ibm_differs_from_node_rest_uses_world_rest_space() {
        // export_3d.rs evaluates Bone.CFrame in glTF world rest space (world_xform[joint])
        // and pre-skins rest vertices by world_xform[joint] * ibm[joint].
        // Therefore Pose.CFrame MUST be relative to world_rest (NOT ibm.inverse()), even when
        // IBM has a large mesh-space offset or non-unit scale.
        let mut bin = Vec::new();
        let push_f32s = |bin: &mut Vec<u8>, xs: &[f32]| -> (usize, usize) {
            let off = bin.len();
            for &x in xs {
                bin.extend_from_slice(&x.to_le_bytes());
            }
            (off, bin.len() - off)
        };
        let ibm_offset = Mat4::from_translation(Vec3::new(-700.0, 1800.0, 190.0)).to_cols_array();
        let q_node_rest = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
        let q_anim = Quat::from_rotation_z(std::f32::consts::FRAC_PI_4);
        let (off_ibm, len_ibm) = push_f32s(&mut bin, &ibm_offset);
        let (off_t, len_t) = push_f32s(&mut bin, &[0.0]);
        let (off_r, len_r) = push_f32s(&mut bin, &[q_anim.x, q_anim.y, q_anim.z, q_anim.w]);

        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": off_ibm, "byteLength": len_ibm },
                { "buffer": 0, "byteOffset": off_t, "byteLength": len_t },
                { "buffer": 0, "byteOffset": off_r, "byteLength": len_r }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 1, "type": "MAT4" },
                { "bufferView": 1, "componentType": 5126, "count": 1, "type": "SCALAR" },
                { "bufferView": 2, "componentType": 5126, "count": 1, "type": "VEC4" }
            ],
            "nodes": [{
                "name": "Arm",
                "rotation": [q_node_rest.x, q_node_rest.y, q_node_rest.z, q_node_rest.w]
            }],
            "skins": [{
                "joints": [0],
                "inverseBindMatrices": 0
            }],
            "animations": [{
                "name": "Pose",
                "samplers": [{ "input": 1, "output": 2, "interpolation": "LINEAR" }],
                "channels": [{ "sampler": 0, "target": { "node": 0, "path": "rotation" } }]
            }]
        });

        let glb = build_test_glb(&json, &bin);
        let clips = parse_gltf_animations(&glb, None, None).expect("parse glb");
        let cf = clips[0].frames[0].poses[&0];
        let xf = rustudio_core::math::Xform::from_cframe(&cf);
        assert!(xf.pos.length() < 1e-3, "IBM mesh-space offset leaked into Pose delta: {:?}", xf.pos);
        let expected = q_node_rest.conjugate() * q_anim;
        let q_out = Quat::from_mat3(&xf.rot).normalize();
        assert!(
            q_out.dot(expected).abs() > 0.9999,
            "expected -45° Z relative to world_rest, got {:?}",
            q_out
        );
    }

    #[test]
    fn rig_scale_ratio_reconciles_scaled_bone_rig() {
        let mut doc = rustudio_core::doc::Document::empty();
        let root = doc.dom.root_ref();
        let ws = doc.insert(root, InstanceBuilder::new("Workspace"));
        let model = doc.insert(ws, InstanceBuilder::new("Model").with_name("GrannyMesh"));
        let part = doc.insert(model, InstanceBuilder::new("MeshPart").with_name("Body"));
        let hips = doc.insert(
            part,
            InstanceBuilder::new("Bone")
                .with_name("Hips")
                .with_property("CFrame", CFrame::new(Vector3::new(0.0, 1.0, 0.0), Matrix3::identity())),
        );
        let _spine = doc.insert(
            hips,
            InstanceBuilder::new("Bone")
                .with_name("Spine")
                .with_property("CFrame", CFrame::new(Vector3::new(0.0, 3.5714, 0.0), Matrix3::identity())),
        );
        let _head = doc.insert(
            hips,
            InstanceBuilder::new("Bone")
                .with_name("Head")
                .with_property("CFrame", CFrame::new(Vector3::new(0.0, 7.1428, 0.0), Matrix3::identity())),
        );
        let ratio = compute_rig_scale_ratio(
            &doc,
            model,
            &[("Spine", Vec3::new(0.0, 1.0, 0.0)), ("Head", Vec3::new(0.0, 2.0, 0.0))],
        );
        assert!((ratio - 3.5714).abs() < 1e-3, "expected 3.5714, got {ratio}");
    }

    #[test]
    fn granny_7_glb_imports_all_9_animations_if_present() {
        let p = std::path::Path::new(
            "/working_dir/c_9011c79f826bdb1d/user_uploaded_files/ttl=63d/user_uploaded/granny_7.glb",
        );
        if !p.exists() {
            return;
        }
        let bytes = std::fs::read(p).expect("read granny_7.glb");
        let clips = parse_gltf_animations(&bytes, p.parent(), None).expect("parse granny_7.glb anims");
        let names: Vec<&str> = clips.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(clips.len(), 9, "expected all 9 animations from granny_7.glb, got {:?}", names);
        for expected in ["idle", "Hit", "Walk", "arrowHit", "Look", "lookBed", "idle_1", "pepperHit", "freezeTrap"] {
            assert!(names.contains(&expected), "missing clip {expected} in {:?}", names);
        }
        let meshes = crate::export_3d::parse_gltf(p, &bytes).expect("parse granny_7.glb meshes");
        // Build a mock rig Document matching app.rs's Bone hierarchy for scale-ratio verification.
        let mut doc = rustudio_core::doc::Document::empty();
        let root = doc.dom.root_ref();
        let ws = doc.insert(root, InstanceBuilder::new("Workspace"));
        let model = doc.insert(ws, InstanceBuilder::new("Model").with_name("granny_7"));
        for m in &meshes {
            let Some(skin) = &m.skin else { continue };
            let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
            for pt in &m.positions {
                if pt.is_finite() {
                    lo = lo.min(*pt);
                    hi = hi.max(*pt);
                }
            }
            let centre = (hi + lo) * 0.5;
            let part = doc.insert(model, InstanceBuilder::new("MeshPart").with_name(m.name.clone()));
            let mut bone_refs: Vec<Option<Ref>> = vec![None; skin.bones.len()];
            let mut remaining: Vec<usize> = (0..skin.bones.len()).collect();
            while !remaining.is_empty() {
                let mut next = Vec::new();
                for idx in remaining {
                    let b = &skin.bones[idx];
                    if let Some(pi) = b.parent.filter(|&pi| pi < skin.bones.len() && pi != idx) {
                        if bone_refs[pi].is_none() {
                            next.push(idx);
                            continue;
                        }
                        let pb = &skin.bones[pi];
                        let inv = pb.rot.transpose();
                        let lrot = inv * b.rot;
                        let lpos = inv * (b.pos - pb.pos);
                        let cf = CFrame::new(
                            Vector3::new(lpos.x, lpos.y, lpos.z),
                            Matrix3::new(
                                Vector3::new(lrot.x_axis.x, lrot.y_axis.x, lrot.z_axis.x),
                                Vector3::new(lrot.x_axis.y, lrot.y_axis.y, lrot.z_axis.y),
                                Vector3::new(lrot.x_axis.z, lrot.y_axis.z, lrot.z_axis.z),
                            ),
                        );
                        bone_refs[idx] = Some(doc.insert(
                            bone_refs[pi].unwrap(),
                            InstanceBuilder::new("Bone").with_name(b.name.clone()).with_property("CFrame", cf),
                        ));
                    } else {
                        let lpos = b.pos - centre;
                        let cf = CFrame::new(
                            Vector3::new(lpos.x, lpos.y, lpos.z),
                            Matrix3::new(
                                Vector3::new(b.rot.x_axis.x, b.rot.y_axis.x, b.rot.z_axis.x),
                                Vector3::new(b.rot.x_axis.y, b.rot.y_axis.y, b.rot.z_axis.y),
                                Vector3::new(b.rot.x_axis.z, b.rot.y_axis.z, b.rot.z_axis.z),
                            ),
                        );
                        bone_refs[idx] = Some(doc.insert(
                            part,
                            InstanceBuilder::new("Bone").with_name(b.name.clone()).with_property("CFrame", cf),
                        ));
                    }
                }
                remaining = next;
            }
        }

        // Verify rigid head/hand accessories share the exact same Bone.CFrame rest hierarchy
        // as the skinned body so eyes, teeth, hair, hat, and bat stay locked during all 9 clips.
        let body_mesh = meshes
            .iter()
            .find(|m| m.name == "Object_13" || m.name == "Granny_GrannyBakeLight11_0")
            .expect("missing skinned body mesh");
        let body_skin = body_mesh.skin.as_ref().expect("body must be skinned");
        let body_bones_by_name: HashMap<&str, &crate::export_3d::ImportedBone> = body_skin
            .bones
            .iter()
            .map(|b| (b.name.as_str(), b))
            .collect();
        for acc_name in [
            "Eyes_Eye_0",
            "Tand_TandUppe_0",
            "Tand_TandNere_0",
            "Hair_HairMap1_0",
            "PREFAB_Hat_Santa1_MAT_Hat_Santa_0",
            "BatBloody_ASHSEN_2_0",
        ] {
            let acc = meshes
                .iter()
                .find(|m| m.name == acc_name)
                .unwrap_or_else(|| panic!("missing accessory {acc_name}"));
            let acc_skin = acc.skin.as_ref().unwrap_or_else(|| panic!("{acc_name} missing skin"));
            for b in &acc_skin.bones {
                let bb = body_bones_by_name
                    .get(b.name.as_str())
                    .unwrap_or_else(|| panic!("{acc_name} bone {} missing from body skin", b.name));
                assert!(
                    (b.pos - bb.pos).length() < 1e-5 && b.rot.abs_diff_eq(bb.rot, 1e-4),
                    "{acc_name} bone {} rest pose drifted from body skin",
                    b.name
                );
            }
        }

        for clip in &clips {
            assert!(!clip.frames.is_empty(), "clip {} has no frames", clip.name);
            assert!(!clip.bones.is_empty(), "clip {} has no bones", clip.name);
            assert!(
                !clip.bones.iter().any(|b| b.name == "SlendrinaMom"),
                "clip {} must fold non-joint ancestor SlendrinaMom into skin root rather than emitting a phantom bone",
                clip.name
            );
            let child_bones: Vec<(&str, Vec3)> = clip
                .bones
                .iter()
                .filter(|b| b.parent.is_some())
                .map(|b| (b.name.as_str(), b.rest_local_pos))
                .collect();
            let ratio = compute_rig_scale_ratio(&doc, model, &child_bones);
            assert!(
                (ratio - 1.0).abs() < 0.05,
                "clip {} scale ratio against 1x granny_7 rig must be ~1.0, got {ratio}",
                clip.name
            );
            for frame in &clip.frames {
                for (&bi, cf) in &frame.poses {
                    let dp = Vec3::new(cf.position.x, cf.position.y, cf.position.z);
                    assert!(
                        dp.is_finite() && dp.length() < 20.0,
                        "clip {} bone {} has exploded translation delta {:?} (len={})",
                        clip.name,
                        clip.bones[bi].name,
                        dp,
                        dp.length()
                    );
                }
            }
        }
    }

    #[test]
    fn ascii_fbx_and_obj_textures_normalize_cleanly() {
        let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let ascii_fbx = format!(
            "; FBX 7.4.0 project file\n\
Objects: {{\n\
    Geometry: 10, \"Geometry::Box\", \"Mesh\" {{\n\
        Vertices: *9 {{ a: 0,0,0,100,0,0,0,100,0 }}\n\
        PolygonVertexIndex: *3 {{ a: 0,1,-3 }}\n\
    }}\n\
    Model: 20, \"Model::Box\", \"Mesh\" {{}}\n\
    Material: 30, \"Material::Mat\", \"\" {{}}\n\
    Texture: 40, \"Texture::Tex\", \"\" {{ RelativeFilename: \"tex.png\" }}\n\
    Video: 50, \"Video::Vid\", \"Clip\" {{\n\
        RelativeFilename: \"tex.png\"\n\
        Content: \"{png_b64}\"\n\
    }}\n\
}}\n\
Connections: {{\n\
    C: \"OO\", 10, 20\n\
    C: \"OO\", 20, 0\n\
    C: \"OO\", 30, 20\n\
    C: \"OP\", 40, 30, \"DiffuseColor\"\n\
    C: \"OO\", 50, 40\n\
}}\n"
        );
        let nodes = rustudio_core::fbx::import(ascii_fbx.as_bytes()).expect("import ASCII FBX");
        let (name, raw_tex) = nodes[0].texture.clone().expect("embedded ASCII FBX texture");
        let ((w, h), norm) = normalize_image_bytes(Path::new(&name), raw_tex).expect("normalize FBX PNG");
        assert_eq!((w, h), (1, 1));
        assert!(norm.starts_with(b"\x89PNG\r\n\x1a\n"));

        let obj = "\u{feff}mtllib missing.mtl\r\nv 0 0 0\r\nv 1 0 0\r\nv 0 1 0\r\nf -3 -2 -1\r\n";
        let parts = rustudio_core::mesh::parse_obj_scene(obj.as_bytes(), None).expect("parse BOM OBJ");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].mesh.positions.len(), 3);
    }

    #[test]
    fn detect_model_format_supports_stl_ply_and_ascii_fbx() {
        // ASCII STL (even without extension, e.g. Android SAF)
        let ascii_stl = b"solid tri\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid tri\n";
        assert_eq!(Editor::detect_model_format(Path::new("cached_blob"), ascii_stl), "stl");
        assert_eq!(Editor::detect_model_format(Path::new("part.STL"), b"not-yet-parsed"), "stl");

        // Binary STL (80-byte header + 4-byte tri count=1 + 50-byte triangle = 134 bytes)
        let mut bin_stl = vec![0u8; 80 + 4 + 50];
        bin_stl[80..84].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(Editor::detect_model_format(Path::new("cached_blob"), &bin_stl), "stl");

        // PLY (magic header without extension and by extension)
        let ascii_ply = b"ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n0 1 0\n3 0 1 2\n";
        assert_eq!(Editor::detect_model_format(Path::new("cached_blob"), ascii_ply), "ply");
        assert_eq!(Editor::detect_model_format(Path::new("scan.PLY"), b"ply\r\n"), "ply");

        // ASCII FBX without .fbx extension
        let ascii_fbx = b"; FBX 7.4.0 project file\nObjects: {}\n";
        assert_eq!(Editor::detect_model_format(Path::new("cached_blob"), ascii_fbx), "fbx");

        // End-to-end parse_stl and parse_ply into ImportedMesh
        let stl_meshes = crate::export_3d::parse_stl(Path::new("tri.stl"), ascii_stl).expect("parse_stl");
        assert_eq!(stl_meshes.len(), 1);
        assert_eq!(stl_meshes[0].positions.len(), 3);

        let ply_meshes = crate::export_3d::parse_ply(Path::new("tri.ply"), ascii_ply).expect("parse_ply");
        assert_eq!(ply_meshes.len(), 1);
        assert_eq!(ply_meshes[0].positions.len(), 3);
    }

    #[test]
    fn gltf_negative_scale_mirror_singular_matrix_and_scale_100_partial_clip() {
        // 1. Singular (zero-scale) node matrix must not panic in gltf_node_rest_trs.
        let singular = serde_json::json!({
            "matrix": [0.0,0.0,0.0,0.0, 0.0,0.0,0.0,0.0, 0.0,0.0,0.0,0.0, 1.0,2.0,3.0,1.0]
        });
        let (t, r, s) = gltf_node_rest_trs(&singular);
        assert!(t.abs_diff_eq(Vec3::new(1.0, 2.0, 3.0), 1e-5));
        assert!(r.is_finite() && s.is_finite());

        // 2. Negative-scaled (mirrored) Armature ancestor + partial clip animating only a child bone.
        let mut bin = Vec::new();
        let push_f32s = |bin: &mut Vec<u8>, xs: &[f32]| -> (usize, usize) {
            let off = bin.len();
            for &x in xs {
                bin.extend_from_slice(&x.to_le_bytes());
            }
            (off, bin.len() - off)
        };
        let q0 = Quat::IDENTITY;
        let q1 = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
        let (off_t, len_t) = push_f32s(&mut bin, &[0.0, 1.0]);
        let (off_r, len_r) = push_f32s(&mut bin, &[q0.x, q0.y, q0.z, q0.w, q1.x, q1.y, q1.z, q1.w]);

        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": off_t, "byteLength": len_t },
                { "buffer": 0, "byteOffset": off_r, "byteLength": len_r }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 2, "type": "SCALAR" },
                { "bufferView": 1, "componentType": 5126, "count": 2, "type": "VEC4" }
            ],
            "nodes": [
                { "name": "MirroredArmature", "scale": [-0.01, 0.01, 0.01], "children": [1] },
                { "name": "Root", "translation": [0.0, 0.0, 0.0], "children": [2] },
                { "name": "Arm", "translation": [0.0, 100.0, 0.0] }
            ],
            "skins": [{ "joints": [1, 2] }],
            "animations": [{
                "name": "Wave",
                "samplers": [{ "input": 0, "output": 1, "interpolation": "LINEAR" }],
                "channels": [{ "sampler": 0, "target": { "node": 2, "path": "rotation" } }]
            }]
        });
        let glb = build_test_glb(&json, &bin);
        let clips = parse_gltf_animations(&glb, None, None).expect("parse mirrored glb");
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].bones.len(), 1);
        assert_eq!(clips[0].bones[0].name, "Arm");
        // Rest frame delta must be identity even under negative-scale Armature.
        let xf0 = rustudio_core::math::Xform::from_cframe(&clips[0].frames[0].poses[&0]);
        assert!(xf0.pos.length() < 1e-4);
        assert!(xf0.rot.abs_diff_eq(Mat3::IDENTITY, 1e-4));
        // Partial clip child bone rest_local_pos is measured against skin parent Root (1.0m),
        // so compute_rig_scale_ratio resolves 100x on a Model.Scale = 100 rig.
        let mut doc = rustudio_core::doc::Document::empty();
        let root = doc.dom.root_ref();
        let ws = doc.insert(root, InstanceBuilder::new("Workspace"));
        let model = doc.insert(ws, InstanceBuilder::new("Model").with_property("Scale", Variant::Float32(100.0)));
        let part = doc.insert(model, InstanceBuilder::new("MeshPart"));
        let rb = doc.insert(part, InstanceBuilder::new("Bone").with_name("Root"));
        let _ab = doc.insert(
            rb,
            InstanceBuilder::new("Bone")
                .with_name("Arm")
                .with_property("CFrame", CFrame::new(Vector3::new(0.0, 100.0, 0.0), Matrix3::identity())),
        );
        let all_bones: Vec<(&str, Vec3)> = clips[0]
            .bones
            .iter()
            .map(|b| (b.name.as_str(), b.rest_local_pos))
            .collect();
        let ratio = compute_rig_scale_ratio(&doc, model, &all_bones);
        assert!((ratio - 100.0).abs() < 1e-2, "expected 100.0 scale ratio on partial clip, got {ratio}");
    }
}
