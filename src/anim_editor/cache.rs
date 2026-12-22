use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use egui::{Color32, Pos2};
use glam::{Mat3, Vec3};
use rbx_dom_weak::types::Ref;
use rustudio_core::math::Xform;

use super::{
    evaluate_easing, sanitize_xform, slerp_xform, time_to_frame, KeyframeData, PoseEasingDirection,
    PoseEasingStyle, RigJointInfo,
};

#[derive(Default)]
pub(super) struct TimelineDrawScratch {
    pub label_buf: String,
    pub grid_x: Vec<f32>,
    pub grid_t: Vec<f32>,
    pub eval_motors: HashMap<Ref, Xform>,
    pub eval_bones: Vec<(Ref, Xform)>,
    pub eval_parts: Vec<(Ref, Xform)>,
    pub eval_extra_motors: Vec<(Ref, Xform)>,
}

impl TimelineDrawScratch {
    pub fn format_tick_label(&mut self, t: f32, fps: u32, in_frames: bool) -> &str {
        self.label_buf.clear();
        if in_frames {
            let _ = write!(&mut self.label_buf, "{}", time_to_frame(t, fps));
        } else {
            let _ = write!(&mut self.label_buf, "{:.2}s", t);
        }
        self.label_buf.as_str()
    }

    pub fn push_diamond(
        mesh: &mut egui::Mesh,
        cx: f32,
        cy: f32,
        r: f32,
        outline: f32,
        fill: Color32,
        stroke: Color32,
    ) {
        if outline > 0.0 {
            let ro = r + outline;
            let base = mesh.vertices.len() as u32;
            mesh.colored_vertex(Pos2::new(cx, cy - ro), stroke);
            mesh.colored_vertex(Pos2::new(cx + ro, cy), stroke);
            mesh.colored_vertex(Pos2::new(cx, cy + ro), stroke);
            mesh.colored_vertex(Pos2::new(cx - ro, cy), stroke);
            mesh.add_triangle(base, base + 1, base + 2);
            mesh.add_triangle(base, base + 2, base + 3);
        }
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(Pos2::new(cx, cy - r), fill);
        mesh.colored_vertex(Pos2::new(cx + r, cy), fill);
        mesh.colored_vertex(Pos2::new(cx, cy + r), fill);
        mesh.colored_vertex(Pos2::new(cx - r, cy), fill);
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base, base + 2, base + 3);
    }
}

pub(super) struct CompiledJointTrack {
    pub motor: Ref,
    pub part1: Ref,
    pub part1_name: String,
    pub is_bone: bool,
    pub is_part: bool,
    pub in_rig_topo: bool,
    pub sibling_bones: Vec<Ref>,
    pub keys: Vec<(f32, Xform, PoseEasingStyle, PoseEasingDirection)>,
}

pub(super) struct CompiledClip {
    pub tracks: Vec<CompiledJointTrack>,
}

impl CompiledClip {
    pub fn compile(
        joints: &[RigJointInfo],
        rig_motors: &HashSet<Ref>,
        kfs: &[KeyframeData],
    ) -> Self {
        let mut tracks = Vec::with_capacity(joints.len());
        for j in joints {
            let mut keys = Vec::new();
            for kf in kfs {
                if let Some(pose) = kf.lookup_joint(j) {
                    if pose.weight > 0.0 {
                        keys.push((
                            kf.time,
                            sanitize_xform(pose.xform),
                            pose.easing_style,
                            pose.easing_dir,
                        ));
                    }
                }
            }
            tracks.push(CompiledJointTrack {
                motor: j.motor,
                part1: j.part1,
                part1_name: j.part1_name.clone(),
                is_bone: j.is_bone,
                is_part: j.is_part,
                in_rig_topo: !j.is_bone && !j.is_part && rig_motors.contains(&j.motor),
                sibling_bones: j.sibling_bones.clone(),
                keys,
            });
        }
        Self { tracks }
    }

    pub fn evaluate_into(
        &self,
        t: f32,
        muted_joints: &HashSet<String>,
        out_motors: &mut HashMap<Ref, Xform>,
        out_bones: &mut Vec<(Ref, Xform)>,
        out_parts: &mut Vec<(Ref, Xform)>,
        out_extra_motors: &mut Vec<(Ref, Xform)>,
    ) {
        out_motors.clear();
        out_bones.clear();
        out_parts.clear();
        out_extra_motors.clear();

        let id = Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        };

        for tr in &self.tracks {
            let xf = if muted_joints.contains(&tr.part1_name) || tr.keys.is_empty() {
                id
            } else if tr.keys.len() == 1 || t <= tr.keys[0].0 {
                tr.keys[0].1
            } else {
                let last = tr.keys.len() - 1;
                if t >= tr.keys[last].0 {
                    tr.keys[last].1
                } else {
                    let hi = tr.keys.partition_point(|k| k.0 <= t).clamp(1, last);
                    let lo = hi - 1;
                    let (t0, x0, style, dir) = tr.keys[lo];
                    let (t1, x1, _, _) = tr.keys[hi];
                    let span = (t1 - t0).max(1e-6);
                    let raw_a = ((t - t0) / span).clamp(0.0, 1.0);
                    let a = evaluate_easing(raw_a, style, dir);
                    sanitize_xform(slerp_xform(x0, x1, a))
                }
            };

            if tr.is_bone {
                out_bones.push((tr.motor, xf));
                for &sb in &tr.sibling_bones {
                    out_bones.push((sb, xf));
                }
            } else if tr.is_part {
                out_parts.push((tr.part1, xf));
            } else if tr.in_rig_topo {
                out_motors.insert(tr.motor, xf);
            } else {
                out_extra_motors.push((tr.motor, xf));
            }
        }
    }
}
