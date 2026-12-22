use std::collections::{HashMap, HashSet};

use glam::{Mat3, Quat, Vec3};
use rbx_dom_weak::types::Ref;
use rustudio_core::doc::Document;
use rustudio_core::math::Xform;
use rustudio_engine::ltypes::{cf_inv, cf_mul};
use rustudio_engine::rig::Rig;

use super::{is_animatable_joint_class, safe_quat_from_mat3};

#[derive(Clone)]
pub(super) struct IkChainNode {
    pub motor: Ref,
    pub part0: Ref,
    pub part1: Ref,
    pub part1_name: String,
    pub c0: Xform,
    pub c1: Xform,
}

fn is_torso_or_root_name(name: &str) -> bool {
    matches!(
        name,
        "HumanoidRootPart" | "LowerTorso" | "UpperTorso" | "Torso" | "Root" | "Hips"
    )
}

fn limb_pole_hint(end_name: &str, root_rot: Mat3) -> Vec3 {
    let lower = end_name.to_ascii_lowercase();
    let forward = -root_rot.z_axis;
    let right = root_rot.x_axis;
    if lower.contains("foot") || lower.contains("leg") || lower.contains("knee") {
        (forward + Vec3::Y * 0.15).normalize_or(Vec3::NEG_Z)
    } else if lower.contains("left") {
        (-forward - right * 0.35).normalize_or(Vec3::Z)
    } else if lower.contains("right") {
        (-forward + right * 0.35).normalize_or(Vec3::Z)
    } else {
        (-forward).normalize_or(Vec3::Z)
    }
}

pub(super) fn resolve_ik_chain(
    doc: &Document,
    rig: &Rig,
    end_motor: Ref,
    pinned: &HashSet<String>,
) -> Vec<IkChainNode> {
    let mut chain_rev = Vec::new();
    let Some(end_j) = rig.joints.iter().find(|j| j.motor == end_motor) else {
        return chain_rev;
    };
    let mut cur_j = end_j;
    let mut visited = HashSet::new();
    for _ in 0..8 {
        if !visited.insert(cur_j.motor) {
            break;
        }
        if !doc
            .class_of(cur_j.motor)
            .is_some_and(|c| is_animatable_joint_class(&c))
        {
            break;
        }
        let p1_name = doc
            .dom
            .get_by_ref(cur_j.part1)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| cur_j.name.clone());
        chain_rev.push(IkChainNode {
            motor: cur_j.motor,
            part0: cur_j.part0,
            part1: cur_j.part1,
            part1_name: p1_name.clone(),
            c0: cur_j.c0,
            c1: cur_j.c1,
        });
        if chain_rev.len() > 1 && pinned.contains(&p1_name) {
            break;
        }
        let p0_name = doc
            .dom
            .get_by_ref(cur_j.part0)
            .map(|i| i.name.as_str())
            .unwrap_or("");
        if cur_j.part0 == rig.root || is_torso_or_root_name(p0_name) || pinned.contains(p0_name) {
            break;
        }
        let Some(parent_j) = rig.joints.iter().find(|j| j.part1 == cur_j.part0) else {
            break;
        };
        cur_j = parent_j;
    }
    chain_rev.reverse();
    chain_rev
}

fn solve_two_bone_analytic(
    root: Vec3,
    mid: Vec3,
    tip: Vec3,
    target: Vec3,
    pole_hint: Vec3,
) -> (Vec3, Vec3) {
    let l1 = (mid - root).length().max(1e-4);
    let l2 = (tip - mid).length().max(1e-4);
    let to_target = target - root;
    let max_reach = (l1 + l2) * 0.999;
    let min_reach = (l1 - l2).abs().max(1e-4) + 1e-4;
    let dist = to_target.length().clamp(min_reach, max_reach);
    let dir = to_target.normalize_or(Vec3::NEG_Y);
    let clamped_tip = root + dir * dist;

    let cos_angle = ((l1 * l1 + dist * dist - l2 * l2) / (2.0 * l1 * dist)).clamp(-1.0, 1.0);
    let sin_angle = (1.0 - cos_angle * cos_angle).max(0.0).sqrt();

    let cur_bend = (mid - root) - dir * (mid - root).dot(dir);
    let hint_perp = pole_hint - dir * pole_hint.dot(dir);
    let bend_dir = if hint_perp.length_squared() > 1e-5 {
        let blended = cur_bend.normalize_or_zero() * 0.25 + hint_perp.normalize_or_zero() * 0.75;
        blended.normalize_or(hint_perp.normalize_or(Vec3::Z))
    } else if cur_bend.length_squared() > 1e-5 {
        cur_bend.normalize()
    } else {
        let fallback = if dir.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
        dir.cross(fallback).normalize_or(Vec3::Z)
    };

    let new_mid = root + dir * (l1 * cos_angle) + bend_dir * (l1 * sin_angle);
    (new_mid, clamped_tip)
}

fn solve_fabrik(pts: &mut [Vec3], lens: &[f32], target: Vec3, pole_hint: Vec3) {
    let n = pts.len();
    if n < 2 {
        return;
    }
    let root = pts[0];
    let total_len: f32 = lens.iter().sum();
    let to_target = target - root;
    if to_target.length() >= total_len * 0.999 {
        let dir = to_target.normalize_or(Vec3::NEG_Y);
        for i in 0..lens.len() {
            pts[i + 1] = pts[i] + dir * lens[i];
        }
        return;
    }
    for _ in 0..12 {
        pts[n - 1] = target;
        for i in (0..n - 1).rev() {
            let d = (pts[i] - pts[i + 1]).normalize_or(Vec3::Y);
            pts[i] = pts[i + 1] + d * lens[i];
        }
        pts[0] = root;
        for i in 0..n - 1 {
            let d = (pts[i + 1] - pts[i]).normalize_or(Vec3::NEG_Y);
            pts[i + 1] = pts[i] + d * lens[i];
        }
        if n >= 3 {
            let line = (pts[n - 1] - root).normalize_or(Vec3::NEG_Y);
            let bias = (pole_hint - line * pole_hint.dot(line)).normalize_or_zero();
            if bias.length_squared() > 1e-5 {
                pts[1] += bias * (lens[0] * 0.04);
                let d0 = (pts[1] - root).normalize_or(Vec3::NEG_Y);
                pts[1] = root + d0 * lens[0];
            }
        }
        if (pts[n - 1] - target).length() < 1e-3 {
            break;
        }
    }
}

pub(super) fn solve_limb_ik(
    rig: &Rig,
    root_xf: Xform,
    base_transforms: &HashMap<Ref, Xform>,
    chain: &[IkChainNode],
    target_world: Vec3,
) -> Vec<(Ref, String, Xform)> {
    let mut results = Vec::new();
    if chain.is_empty() {
        return results;
    }
    let solved_base = rig.solve(root_xf, base_transforms);
    let world_map: HashMap<Ref, Xform> = solved_base.into_iter().collect();

    let mut pts: Vec<Vec3> = Vec::with_capacity(chain.len() + 1);
    for node in chain {
        let Some(p0_xf) = world_map.get(&node.part0) else {
            return results;
        };
        pts.push(p0_xf.apply(node.c0.pos));
    }
    let Some(end_xf) = world_map.get(&chain[chain.len() - 1].part1) else {
        return results;
    };
    pts.push(end_xf.pos);

    let mut lens: Vec<f32> = Vec::with_capacity(chain.len());
    for i in 0..chain.len() {
        lens.push((pts[i + 1] - pts[i]).length().max(1e-4));
    }

    let end_name = chain[chain.len() - 1].part1_name.as_str();
    let pole = limb_pole_hint(end_name, root_xf.rot);

    if chain.len() == 1 {
        let dir = (target_world - pts[0]).normalize_or(Vec3::NEG_Y);
        pts[1] = pts[0] + dir * lens[0];
    } else if chain.len() == 2 {
        let (new_mid, new_tip) = solve_two_bone_analytic(pts[0], pts[1], pts[2], target_world, pole);
        pts[1] = new_mid;
        pts[2] = new_tip;
    } else if chain.len() == 3 {
        let tip_offset = pts[3] - pts[2];
        let wrist_target = target_world - tip_offset;
        let (new_mid, new_wrist) = solve_two_bone_analytic(pts[0], pts[1], pts[2], wrist_target, pole);
        pts[1] = new_mid;
        pts[2] = new_wrist;
        pts[3] = new_wrist + (target_world - new_wrist).normalize_or(tip_offset.normalize_or(Vec3::NEG_Y)) * lens[2];
    } else {
        solve_fabrik(&mut pts, &lens, target_world, pole);
    }

    let Some(mut cur_p0_xf) = world_map.get(&chain[0].part0).copied() else {
        return results;
    };

    for (i, node) in chain.iter().enumerate() {
        let base_t = base_transforms.get(&node.motor).copied().unwrap_or(Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        });
        let p0_c0 = cf_mul(&cur_p0_xf, &node.c0);
        let cur_p1 = cf_mul(&cf_mul(&p0_c0, &base_t), &cf_inv(&node.c1));
        let cur_next = if i + 1 < chain.len() {
            cur_p1.apply(chain[i + 1].c0.pos)
        } else {
            cur_p1.pos
        };
        let v_from = (cur_next - p0_c0.pos).normalize_or_zero();
        let v_to = (pts[i + 1] - p0_c0.pos).normalize_or_zero();
        let new_t = if v_from.length_squared() > 1e-6 && v_to.length_squared() > 1e-6 {
            let delta_w = Quat::from_rotation_arc(v_from, v_to);
            let p0_c0_q = safe_quat_from_mat3(&p0_c0.rot);
            let delta_local = p0_c0_q.conjugate() * delta_w * p0_c0_q;
            let base_q = safe_quat_from_mat3(&base_t.rot);
            let final_q = (delta_local * base_q).normalize();
            Xform {
                pos: base_t.pos,
                rot: Mat3::from_quat(final_q),
            }
        } else {
            base_t
        };
        cur_p0_xf = cf_mul(&cf_mul(&p0_c0, &new_t), &cf_inv(&node.c1));
        results.push((node.motor, node.part1_name.clone(), new_t));
    }

    results
}
