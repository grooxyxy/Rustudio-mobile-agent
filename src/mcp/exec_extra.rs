//! Execution handlers for the 500+ extended MCP tools (RuANIMATOR frame-by-frame rig
//! animation, Cloud Save/Publish/Push, Experience Settings & Events, R6/R15 Rig Builder,
//! Modeling/Spatial/Bulk Ops, Lighting Presets, Camera Views, Terrain, Scripts, Tags/Attributes,
//! Typed Roblox Class Creators, Material & Color Painters, Pose Presets, and Scene Builders).

use std::path::PathBuf;

use glam::{Mat3, Vec3};
use rbx_dom_weak::types::{Attributes, Color3, Enum, Ref, Tags, Variant, Vector3};
use rbx_dom_weak::{ustr, InstanceBuilder};
use rustudio_core::math::Xform;
use serde_json::{json, Value as J};

use super::server::ToolResult;
use super::tools_extra::{COLOR_MAP, MATERIAL_MAP, ROBLOX_CLASS_MAP};
use super::{tree, Step};
use crate::app::Editor;

type R<T> = Result<T, String>;

fn s<'a>(a: &'a J, k: &str) -> Option<&'a str> {
    a.get(k).and_then(|v| v.as_str())
}

fn req<'a>(a: &'a J, k: &str) -> R<&'a str> {
    s(a, k).ok_or_else(|| format!("missing \"{k}\" (a string)"))
}

fn num(a: &J, k: &str) -> Option<f64> {
    a.get(k).and_then(|v| v.as_f64())
}

fn flag(a: &J, k: &str, d: bool) -> bool {
    a.get(k).and_then(|v| v.as_bool()).unwrap_or(d)
}

fn vec3_arg(a: &J, k: &str) -> Option<[f32; 3]> {
    let arr = a.get(k)?.as_array()?;
    if arr.len() < 3 {
        return None;
    }
    Some([arr[0].as_f64()? as f32, arr[1].as_f64()? as f32, arr[2].as_f64()? as f32])
}

fn color3_arg(a: &J, k: &str) -> Option<Color3> {
    let [mut r, mut g, mut b] = vec3_arg(a, k)?;
    if r > 1.0 || g > 1.0 || b > 1.0 {
        r /= 255.0;
        g /= 255.0;
        b /= 255.0;
    }
    Some(Color3::new(r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)))
}

fn material_enum(name: &str) -> Option<u32> {
    let db = rustudio_core::doc::db();
    let e = db.enums.get("Material")?;
    e.items.get(name).copied().or_else(|| {
        e.items
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, &v)| v)
    })
}

fn parse_easing_style(v: Option<&J>) -> Option<u32> {
    let v = v?;
    if let Some(n) = v.as_u64() {
        return Some(n as u32);
    }
    if let Some(f) = v.as_f64() {
        return Some(f.max(0.0) as u32);
    }
    match v.as_str()?.trim().to_ascii_lowercase().as_str() {
        "linear" => Some(0),
        "constant" => Some(1),
        "elastic" => Some(2),
        "cubic" => Some(3),
        "bounce" => Some(4),
        "cubicv2" => Some(5),
        _ => None,
    }
}

fn parse_easing_direction(v: Option<&J>) -> Option<u32> {
    let v = v?;
    if let Some(n) = v.as_u64() {
        return Some(n as u32);
    }
    if let Some(f) = v.as_f64() {
        return Some(f.max(0.0) as u32);
    }
    match v.as_str()?.trim().to_ascii_lowercase().as_str() {
        "in" => Some(0),
        "out" => Some(1),
        "inout" => Some(2),
        _ => None,
    }
}

fn parse_anim_priority(v: Option<&J>) -> u32 {
    let Some(v) = v else { return 2 }; // Default Action
    if let Some(n) = v.as_u64() {
        return n as u32;
    }
    if let Some(f) = v.as_f64() {
        return f.max(0.0) as u32;
    }
    match v.as_str().unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "idle" => 0,
        "movement" => 1,
        "action" => 2,
        "action2" => 3,
        "action3" => 4,
        "action4" => 5,
        "core" => 1000,
        _ => 2,
    }
}

fn xform_pos_rot(pos: [f32; 3], rot_deg: [f32; 3]) -> Variant {
    let rot = Mat3::from_euler(
        glam::EulerRot::YXZ,
        rot_deg[1].to_radians(),
        rot_deg[0].to_radians(),
        rot_deg[2].to_radians(),
    );
    Variant::CFrame(Xform { pos: Vec3::from(pos), rot }.to_cframe())
}

impl Editor {
    fn mcp_service(&mut self, cls: &str) -> Ref {
        let root = self.game.doc.dom.root_ref();
        self.game
            .doc
            .dom
            .get_by_ref(root)
            .and_then(|r| {
                r.children().iter().copied().find(|&c| {
                    self.game
                        .doc
                        .dom
                        .get_by_ref(c)
                        .is_some_and(|i| i.class.as_str() == cls)
                })
            })
            .or_else(|| self.game.doc.find_child(root, cls))
            .unwrap_or_else(|| self.game.doc.insert(root, InstanceBuilder::new(cls).with_name(cls)))
    }

    fn mcp_service_opt(&self, cls: &str) -> Option<Ref> {
        let root = self.game.doc.dom.root_ref();
        self.game
            .doc
            .dom
            .get_by_ref(root)
            .and_then(|r| {
                r.children().iter().copied().find(|&c| {
                    self.game
                        .doc
                        .dom
                        .get_by_ref(c)
                        .is_some_and(|i| i.class.as_str() == cls)
                })
            })
            .or_else(|| self.game.doc.find_child(root, cls))
    }

    fn mcp_parent_or_workspace(&mut self, a: &J) -> R<Ref> {
        if let Some(p) = s(a, "parent") {
            tree::resolve(&self.game.doc, p)
        } else {
            Ok(self.mcp_service("Workspace"))
        }
    }

    fn mcp_resolve_anim_rig(&self, a: &J) -> R<Ref> {
        if let Some(p) = s(a, "rig") {
            tree::resolve(&self.game.doc, p)
        } else if let Some(r) = self.mcp_anim_rig_ref().filter(|r| self.game.doc.exists(*r)) {
            Ok(r)
        } else {
            // Fall back to the first rig Model in Workspace so one-shot AI calls work seamlessly.
            let rigs = self.mcp_anim_list_rigs();
            if let Some(path) = rigs["rigs"].as_array().and_then(|arr| arr.first()).and_then(|v| v["path"].as_str()) {
                tree::resolve(&self.game.doc, path)
            } else {
                Err("No active rig selected and no rig Model found in place (pass \"rig\" or create a rig with create_rig_r6 / create_rig_r15 first)".into())
            }
        }
    }

    fn mcp_resolve_anim_clip(&self, a: &J) -> R<Ref> {
        if let Some(p) = s(a, "clip") {
            tree::resolve(&self.game.doc, p)
        } else {
            self.mcp_anim_clip_ref()
                .filter(|r| self.game.doc.exists(*r))
                .ok_or_else(|| "No active clip selected (pass \"clip\" or call anim_create_clip / anim_select_clip first)".into())
        }
    }

    fn mcp_anim_time_arg(&self, a: &J) -> f32 {
        if let Some(t) = num(a, "time") {
            t as f32
        } else if let Some(fr) = num(a, "frame") {
            let fps = self.mcp_anim_fps().max(1) as f32;
            (fr as f32) / fps
        } else {
            self.mcp_anim_time()
        }
    }

    pub(crate) fn mcp_call_extra(&mut self, tool: &str, a: &J) -> R<Step> {
        // 1. Typed Roblox Class Creators (220 tools)
        if let Some((_, cls)) = ROBLOX_CLASS_MAP.iter().find(|(k, _)| *k == tool) {
            self.mcp_writable_extra()?;
            return self.mcp_create_typed(cls, a).map(Into::into);
        }
        // 2. Material Painters (44 tools)
        if let Some((_, mat)) = MATERIAL_MAP.iter().find(|(k, _)| *k == tool) {
            self.mcp_writable_extra()?;
            return self.mcp_apply_material(a, mat).map(Into::into);
        }
        // 3. Named Color Painters (48 tools)
        if let Some((_, rgb)) = COLOR_MAP.iter().find(|(k, _)| *k == tool) {
            self.mcp_writable_extra()?;
            return self.mcp_apply_named_color(a, *rgb).map(Into::into);
        }
        // 4. RuANIMATOR Pose Presets (36 tools)
        if tool.starts_with("anim_pose_") {
            self.mcp_writable_extra()?;
            return self.mcp_anim_apply_pose_preset(tool, a).map(Into::into);
        }
        // 5. Scene Builders (50 tools)
        if tool.starts_with("build_") {
            self.mcp_writable_extra()?;
            return self.mcp_scene_builder(tool, a).map(Into::into);
        }

        match tool {
            // ---- RuANIMATOR Suite ----
            "anim_list_rigs" => Ok(ToolResult::json(&self.mcp_anim_list_rigs()).into()),
            "anim_inspect_rig" => {
                let rig_r = self.mcp_resolve_anim_rig(a)?;
                Ok(ToolResult::json(&self.mcp_anim_inspect_rig(rig_r)).into())
            }
            "anim_create" => {
                self.mcp_writable_extra()?;
                let rig_r = self.mcp_resolve_anim_rig(a)?;
                let name = req(a, "name")?;
                let kfs_arr = a
                    .get("keyframes")
                    .and_then(|v| v.as_array())
                    .ok_or("missing \"keyframes\" array")?;
                let fps_opt = num(a, "fps").map(|v| (v.max(1.0) as u32).clamp(1, 240));
                let eff_fps = fps_opt.unwrap_or_else(|| self.mcp_anim_fps().max(1)) as f32;
                let mut keyframes = Vec::with_capacity(kfs_arr.len());
                for kf in kfs_arr {
                    let t = if let Some(tv) = num(kf, "time") {
                        tv as f32
                    } else if let Some(fr) = num(kf, "frame") {
                        (fr as f32) / eff_fps
                    } else {
                        0.0
                    };
                    let mut poses = Vec::new();
                    if let Some(parr) = kf.get("poses").and_then(|v| v.as_array()) {
                        for item in parr {
                            let j = item
                                .get("joint")
                                .and_then(|v| v.as_str())
                                .ok_or("each pose in keyframes[].poses needs a \"joint\" string")?
                                .to_string();
                            let pos = vec3_arg(item, "pos").unwrap_or([0.0, 0.0, 0.0]);
                            let rot_deg = vec3_arg(item, "rot_deg").unwrap_or([0.0, 0.0, 0.0]);
                            let easing_style = parse_easing_style(item.get("easing_style"));
                            let easing_direction = parse_easing_direction(item.get("easing_direction"));
                            let weight = num(item, "weight").map(|v| v as f32);
                            poses.push(crate::studio_panels::anim_editor::McpPoseSpec {
                                joint: j,
                                pos,
                                rot_deg,
                                easing_style,
                                easing_direction,
                                weight,
                            });
                        }
                    }
                    let mut markers = Vec::new();
                    if let Some(marr) = kf.get("markers").and_then(|v| v.as_array()) {
                        for m in marr {
                            if let Some(mname) = m.get("name").and_then(|v| v.as_str()) {
                                let mval = m.get("value").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                markers.push((mname.to_string(), mval));
                            }
                        }
                    }
                    keyframes.push(crate::studio_panels::anim_editor::McpKeyframeSpec { time: t, poses, markers });
                }
                let looped = flag(a, "loop", true);
                let prio = parse_anim_priority(a.get("priority"));
                let auto_play = flag(a, "auto_play", false);
                let overwrite = flag(a, "overwrite", true);
                let res = self.mcp_anim_create(rig_r, name, &keyframes, looped, prio, fps_opt, auto_play, overwrite)?;
                Ok(ToolResult::json(&res).into())
            }
            "anim_playback" => {
                let action = req(a, "action")?.trim().to_ascii_lowercase();
                let rig_r = match s(a, "rig") {
                    Some(p) => Some(tree::resolve(&self.game.doc, p)?),
                    None => None,
                };
                let clip_r = match s(a, "clip") {
                    Some(p) => Some(tree::resolve(&self.game.doc, p)?),
                    None => None,
                };
                let looped = a.get("loop").and_then(|v| v.as_bool());
                let speed = num(a, "speed").map(|v| v as f32);
                let fps = num(a, "fps").map(|v| v as u32);
                let explicit_time = if let Some(t) = num(a, "time") {
                    Some(t as f32)
                } else if let Some(fr) = num(a, "frame") {
                    let eff_fps = fps.unwrap_or_else(|| self.mcp_anim_fps()).max(1) as f32;
                    Some((fr as f32) / eff_fps)
                } else {
                    None
                };
                let res = match action.as_str() {
                    "play" => self.mcp_anim_playback_full(rig_r, clip_r, Some(true), false, explicit_time, looped, speed, fps)?,
                    "pause" => self.mcp_anim_playback_full(rig_r, clip_r, Some(false), false, explicit_time, looped, speed, fps)?,
                    "stop" => self.mcp_anim_playback_full(rig_r, clip_r, None, true, None, looped, speed, fps)?,
                    "scrub" => {
                        let t = explicit_time.ok_or("anim_playback action=\"scrub\" requires \"time\" or \"frame\"")?;
                        self.mcp_anim_playback_full(rig_r, clip_r, Some(false), false, Some(t), looped, speed, fps)?
                    }
                    _ => return Err(format!("Unknown anim_playback action \"{action}\" (expected play, pause, stop, or scrub)")),
                };
                Ok(ToolResult::json(&res).into())
            }
            "anim_list_joints" => {
                let rig_r = self.mcp_resolve_anim_rig(a)?;
                Ok(ToolResult::json(&self.mcp_anim_list_joints(rig_r)).into())
            }
            "anim_list_clips" => {
                let scope = match s(a, "rig") {
                    Some(p) => Some(tree::resolve(&self.game.doc, p)?),
                    None => None,
                };
                Ok(ToolResult::json(&self.mcp_anim_list_clips(scope)).into())
            }
            "anim_get_state" => Ok(ToolResult::json(&self.mcp_anim_get_state()).into()),
            "anim_select_rig" => {
                let rig_r = tree::resolve(&self.game.doc, req(a, "rig")?)?;
                Ok(ToolResult::json(&self.mcp_anim_select(Some(rig_r), None)).into())
            }
            "anim_select_clip" => {
                let clip_r = tree::resolve(&self.game.doc, req(a, "clip")?)?;
                let rig_r = match s(a, "rig") {
                    Some(p) => Some(tree::resolve(&self.game.doc, p)?),
                    None => None,
                };
                Ok(ToolResult::json(&self.mcp_anim_select(rig_r, Some(clip_r))).into())
            }
            "anim_create_clip" => {
                self.mcp_writable_extra()?;
                let rig_r = tree::resolve(&self.game.doc, req(a, "rig")?)?;
                let name = req(a, "name")?;
                let dur = num(a, "duration").unwrap_or(2.0) as f32;
                let looped = flag(a, "loop", true);
                let prio = num(a, "priority").map(|v| v as u32);
                Ok(ToolResult::json(&self.mcp_anim_create_clip(rig_r, name, dur, looped, prio)).into())
            }
            "anim_set_time" => {
                let t = self.mcp_anim_time_arg(a);
                Ok(ToolResult::json(&self.mcp_anim_set_time(t)?).into())
            }
            "anim_play" => {
                let l = a.get("loop").and_then(|v| v.as_bool());
                let sp = num(a, "speed").map(|v| v as f32);
                Ok(ToolResult::json(&self.mcp_anim_playback(Some(true), false, l, sp, None)).into())
            }
            "anim_pause" => Ok(ToolResult::json(&self.mcp_anim_playback(Some(false), false, None, None, None)).into()),
            "anim_stop" => Ok(ToolResult::json(&self.mcp_anim_playback(None, true, None, None, None)).into()),
            "anim_set_loop" => {
                self.mcp_writable_extra()?;
                let l = flag(a, "loop", true);
                Ok(ToolResult::json(&self.mcp_anim_playback(None, false, Some(l), None, None)).into())
            }
            "anim_set_speed" => {
                let sp = num(a, "speed").ok_or("missing \"speed\"")? as f32;
                Ok(ToolResult::json(&self.mcp_anim_playback(None, false, None, Some(sp), None)).into())
            }
            "anim_set_fps" => {
                let fps = num(a, "fps").ok_or("missing \"fps\"")? as u32;
                Ok(ToolResult::json(&self.mcp_anim_playback(None, false, None, None, Some(fps))).into())
            }
            "anim_list_keyframes" => {
                let clip_r = self.mcp_resolve_anim_clip(a)?;
                Ok(ToolResult::json(&self.mcp_anim_list_keyframes(clip_r)).into())
            }
            "anim_set_pose" => {
                self.mcp_writable_extra()?;
                let rig_r = self.mcp_resolve_anim_rig(a)?;
                let clip_r = self.mcp_resolve_anim_clip(a)?;
                let t = self.mcp_anim_time_arg(a);
                let joint = req(a, "joint")?.to_string();
                let pos = vec3_arg(a, "pos").unwrap_or([0.0, 0.0, 0.0]);
                let rot = vec3_arg(a, "rot_deg").unwrap_or([0.0, 0.0, 0.0]);
                let style = parse_easing_style(a.get("easing_style"));
                let dir = parse_easing_direction(a.get("easing_direction"));
                let weight = num(a, "weight").map(|v| v as f32);
                let res = self.mcp_anim_set_frame_poses(rig_r, clip_r, t, &[(joint, pos, rot, style, dir, weight)])?;
                Ok(ToolResult::json(&res).into())
            }
            "anim_set_frame_poses" => {
                self.mcp_writable_extra()?;
                let rig_r = self.mcp_resolve_anim_rig(a)?;
                let clip_r = self.mcp_resolve_anim_clip(a)?;
                let t = self.mcp_anim_time_arg(a);
                let arr = a.get("poses").and_then(|v| v.as_array()).ok_or("missing \"poses\" array")?;
                let mut poses = Vec::with_capacity(arr.len());
                for item in arr {
                    let j = item.get("joint").and_then(|v| v.as_str()).ok_or("each pose needs \"joint\"")?.to_string();
                    let pos = vec3_arg(item, "pos").unwrap_or([0.0, 0.0, 0.0]);
                    let rot = vec3_arg(item, "rot_deg").unwrap_or([0.0, 0.0, 0.0]);
                    let style = parse_easing_style(item.get("easing_style"));
                    let dir = parse_easing_direction(item.get("easing_direction"));
                    let weight = num(item, "weight").map(|v| v as f32);
                    poses.push((j, pos, rot, style, dir, weight));
                }
                let res = self.mcp_anim_set_frame_poses(rig_r, clip_r, t, &poses)?;
                Ok(ToolResult::json(&res).into())
            }
            "anim_delete_keyframe" => {
                self.mcp_writable_extra()?;
                let clip_r = self.mcp_resolve_anim_clip(a)?;
                let t = self.mcp_anim_time_arg(a);
                Ok(ToolResult::json(&self.mcp_anim_delete_keyframe(clip_r, t)?).into())
            }
            "anim_copy_keyframe" => {
                self.mcp_writable_extra()?;
                let clip_r = self.mcp_resolve_anim_clip(a)?;
                let src_t = num(a, "source_time").ok_or("missing \"source_time\"")? as f32;
                let dst_t = num(a, "target_time").ok_or("missing \"target_time\"")? as f32;
                let src_kf = self.find_keyframe_near(clip_r, src_t)?;
                let bytes = self.game.doc.copy(&[src_kf]).ok_or("Failed to copy keyframe")?;
                let pasted = self.game.doc.paste(&bytes, clip_r, "Copy Keyframe");
                let copy = *pasted.first().ok_or("Failed to paste keyframe")?;
                self.game.doc.set_props("Copy Keyframe", vec![(copy, ustr("Time"), Variant::Float32(dst_t.max(0.0)))], None);
                Ok(ToolResult::json(&json!({ "copied_from": src_t, "target_time": dst_t, "path": tree::path(&self.game.doc, copy) })).into())
            }
            "anim_move_keyframe" => {
                self.mcp_writable_extra()?;
                let clip_r = self.mcp_resolve_anim_clip(a)?;
                let old_t = num(a, "old_time").ok_or("missing \"old_time\"")? as f32;
                let new_t = num(a, "new_time").ok_or("missing \"new_time\"")? as f32;
                let kf = self.find_keyframe_near(clip_r, old_t)?;
                self.game.doc.set_props("Move Keyframe", vec![(kf, ustr("Time"), Variant::Float32(new_t.max(0.0)))], None);
                Ok(ToolResult::json(&json!({ "old_time": old_t, "new_time": new_t })).into())
            }
            "anim_add_marker" => {
                self.mcp_writable_extra()?;
                let clip_r = self.mcp_resolve_anim_clip(a)?;
                let t = self.mcp_anim_time_arg(a);
                let name = req(a, "name")?;
                let val = s(a, "value").unwrap_or("");
                let kf = self.find_keyframe_near(clip_r, t).unwrap_or_else(|_| {
                    self.game.doc.insert(clip_r, InstanceBuilder::new("Keyframe").with_name("Keyframe").with_property("Time", Variant::Float32(t.max(0.0))))
                });
                let mk = self.game.doc.insert(
                    kf,
                    InstanceBuilder::new("KeyframeMarker")
                        .with_name(name)
                        .with_property("Value", Variant::String(val.to_string())),
                );
                Ok(ToolResult::json(&json!({ "marker": tree::path(&self.game.doc, mk), "time": t, "name": name, "value": val })).into())
            }
            "anim_reset_pose" => {
                self.mcp_writable_extra()?;
                let rig_r = self.mcp_resolve_anim_rig(a)?;
                let clip_r = self.mcp_resolve_anim_clip(a)?;
                let t = self.mcp_anim_time_arg(a);
                let joints: Vec<String> = if let Some(j) = s(a, "joint") {
                    vec![j.to_string()]
                } else {
                    self.mcp_anim_list_joints(rig_r)["joints"]
                        .as_array()
                        .map(|arr| arr.iter().filter_map(|x| x.get("part1").and_then(|v| v.as_str()).map(str::to_string)).collect())
                        .unwrap_or_default()
                };
                let poses: Vec<_> = joints.into_iter().map(|j| (j, [0.0, 0.0, 0.0], [0.0, 0.0, 0.0], None, None, Some(1.0))).collect();
                let res = self.mcp_anim_set_frame_poses(rig_r, clip_r, t, &poses)?;
                Ok(ToolResult::json(&res).into())
            }
            "anim_import_asset" => {
                self.mcp_writable_extra()?;
                let id = num(a, "asset_id").ok_or("missing \"asset_id\"")? as u64;
                let rig_r = match s(a, "rig") {
                    Some(p) => Some(tree::resolve(&self.game.doc, p)?),
                    None => None,
                };
                Ok(ToolResult::json(&self.mcp_anim_import_asset(id, rig_r)).into())
            }
            "anim_publish_to_roblox" => {
                let clip_r = self.mcp_resolve_anim_clip(a)?;
                Ok(ToolResult::json(&self.mcp_anim_open_publish(clip_r, s(a, "title"))).into())
            }
            "anim_list_attached_parts" => {
                let rig_r = self.mcp_resolve_anim_rig(a)?;
                Ok(ToolResult::json(&self.mcp_anim_list_attached_parts(rig_r)).into())
            }
            "anim_attach_part" => {
                self.mcp_writable_extra()?;
                let rig_r = self.mcp_resolve_anim_rig(a)?;
                let source_ref = tree::resolve(&self.game.doc, req(a, "source")?)?;
                let target_part = req(a, "target_part")?;
                let joint_mode = match s(a, "joint_mode").unwrap_or("motor6d").to_ascii_lowercase().as_str() {
                    "weld" | "weldconstraint" => crate::studio_panels::anim_editor::AttachJointMode::WeldConstraint,
                    _ => crate::studio_panels::anim_editor::AttachJointMode::Motor6D,
                };
                let offset_mode = match s(a, "offset_mode").unwrap_or("snap").to_ascii_lowercase().as_str() {
                    "keep" | "keep_current" | "keepcurrentoffset" => crate::studio_panels::anim_editor::AttachOffsetMode::KeepCurrentOffset,
                    _ => crate::studio_panels::anim_editor::AttachOffsetMode::SnapToLimbGrip,
                };
                let reparent = flag(a, "reparent_into_rig", true);
                let auto_weld = flag(a, "auto_weld_model", true);
                Ok(ToolResult::json(&self.mcp_anim_attach_part(rig_r, source_ref, target_part, joint_mode, offset_mode, reparent, auto_weld)?).into())
            }
            "anim_detach_part" => {
                self.mcp_writable_extra()?;
                let rig_r = self.mcp_resolve_anim_rig(a)?;
                let joint_spec = s(a, "joint");
                let part_spec = s(a, "part");
                let detach_all = flag(a, "all", false);
                let reparent = flag(a, "reparent_to_workspace", true);
                Ok(ToolResult::json(&self.mcp_anim_detach_part(rig_r, joint_spec, part_spec, detach_all, reparent)?).into())
            }
            "anim_list_parts" => {
                let rig_r = s(a, "rig").and_then(|p| tree::resolve(&self.game.doc, p).ok());
                Ok(ToolResult::json(&self.mcp_anim_list_parts(rig_r)).into())
            }
            "anim_add_part" => {
                self.mcp_writable_extra()?;
                let mut refs = Vec::new();
                if let Some(p) = s(a, "part") {
                    refs.push(tree::resolve(&self.game.doc, p)?);
                }
                if let Some(arr) = a.get("parts").and_then(|v| v.as_array()) {
                    for item in arr {
                        if let Some(p) = item.as_str() {
                            refs.push(tree::resolve(&self.game.doc, p)?);
                        }
                    }
                }
                if refs.is_empty() {
                    return Err("missing `part` or `parts`".into());
                }
                Ok(ToolResult::json(&self.mcp_anim_add_parts(&refs)).into())
            }
            "anim_remove_part" => {
                self.mcp_writable_extra()?;
                let remove_all = flag(a, "all", false);
                let target = match s(a, "part") {
                    Some(p) => Some(tree::resolve(&self.game.doc, p)?),
                    None => None,
                };
                if !remove_all && target.is_none() {
                    return Err("Provide `part` or `all`: true".into());
                }
                let restore = flag(a, "restore_rest", true);
                let clear_kfs = flag(a, "clear_keyframes", false);
                Ok(ToolResult::json(&self.mcp_anim_remove_parts(target, remove_all, restore, clear_kfs)).into())
            }
            "anim_set_part_keyframe" => {
                self.mcp_writable_extra()?;
                let target = tree::resolve(&self.game.doc, req(a, "part")?)?;
                let t = self.mcp_anim_time_arg(a);
                let size = vec3_arg(a, "size");
                let transparency = num(a, "transparency").map(|v| v as f32);
                let color = vec3_arg(a, "color");
                let style = parse_easing_style(a.get("easing_style"));
                let dir = parse_easing_direction(a.get("easing_direction"));
                Ok(ToolResult::json(&self.mcp_anim_set_part_keyframe(target, t, size, transparency, color, style, dir)?).into())
            }
            "anim_delete_part_keyframe" => {
                self.mcp_writable_extra()?;
                let target = tree::resolve(&self.game.doc, req(a, "part")?)?;
                let del_all = flag(a, "all", false);
                let t = if del_all { None } else { Some(self.mcp_anim_time_arg(a)) };
                Ok(ToolResult::json(&self.mcp_anim_delete_part_keyframe(target, t, del_all)).into())
            }
            "anim_save_part_tracks" => {
                self.mcp_writable_extra()?;
                let rig_r = self.mcp_resolve_anim_rig(a)?;
                let clip_r = self.mcp_resolve_anim_clip(a)?;
                Ok(ToolResult::json(&self.mcp_anim_save_part_tracks(rig_r, clip_r)).into())
            }
            "anim_configure" => {
                if let Some(p) = s(a, "rig") {
                    let rr = tree::resolve(&self.game.doc, p)?;
                    self.mcp_anim_select(Some(rr), None);
                }
                if let Some(p) = s(a, "clip") {
                    let cr = tree::resolve(&self.game.doc, p)?;
                    self.mcp_anim_select(None, Some(cr));
                }
                let open = a.get("open").and_then(|v| v.as_bool());
                let split_view = a.get("split_view").and_then(|v| v.as_bool());
                let ik_mode = a.get("ik_mode").and_then(|v| v.as_bool());
                let reverse = a.get("reverse").and_then(|v| v.as_bool());
                let focus = flag(a, "focus_target", false);
                let mut mute = Vec::new();
                if let Some(j) = s(a, "mute_joint") { mute.push(j.to_string()); }
                if let Some(arr) = a.get("mute_joints").and_then(|v| v.as_array()) {
                    mute.extend(arr.iter().filter_map(|v| v.as_str().map(str::to_string)));
                }
                let mut unmute = Vec::new();
                if let Some(j) = s(a, "unmute_joint") { unmute.push(j.to_string()); }
                if let Some(arr) = a.get("unmute_joints").and_then(|v| v.as_array()) {
                    unmute.extend(arr.iter().filter_map(|v| v.as_str().map(str::to_string)));
                }
                Ok(ToolResult::json(&self.mcp_anim_configure(open, split_view, ik_mode, reverse, &mute, &unmute, focus)).into())
            }
            "anim_history" => {
                self.mcp_writable_extra()?;
                let undo = match req(a, "action")?.to_ascii_lowercase().as_str() {
                    "undo" => true,
                    "redo" => false,
                    other => return Err(format!("action must be `undo` or `redo`, got {other:?}")),
                };
                Ok(ToolResult::json(&self.mcp_anim_history(undo)).into())
            }

            // ---- Cloud, Save/Publish/Push, Export/Import, Experience Settings & Events ----
            "save_to_roblox" => {
                self.run_action("save_to_roblox");
                Ok(ToolResult::json(&json!({
                    "triggered": "save_to_roblox",
                    "cloud_place": self.game.doc.cloud.as_ref().map(|o| json!({"place_id": o.place_id, "universe_id": o.universe_id, "name": o.name})),
                })).into())
            }
            "publish_to_roblox" => {
                self.run_action("publish_to_roblox");
                Ok(ToolResult::json(&json!({ "triggered": "publish_to_roblox" })).into())
            }
            "push_changes" => {
                let commit_drafts = flag(a, "commit_drafts", true);
                let save_cloud = flag(a, "save_cloud", true);
                let mut actions = Vec::new();
                if self.file_sync.pending.is_some() {
                    let _ = self.file_sync_mcp_apply(&json!({ "all": false }));
                    actions.push("file_sync_applied");
                }
                if commit_drafts && self.cloud.has_live_session() {
                    self.run_action("commit_all_drafts");
                    actions.push("team_create_drafts_committed");
                }
                if save_cloud && self.game.doc.cloud.is_some() {
                    self.run_action("save_to_roblox");
                    actions.push("save_to_roblox_triggered");
                }
                Ok(ToolResult::json(&json!({ "pushed": true, "actions": actions })).into())
            }
            "export_model" => {
                let target = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let file = PathBuf::from(req(a, "file")?);
                if !file.is_absolute() {
                    return Err("\"file\" must be an absolute path".into());
                }
                let bytes = self.game.doc.copy(&[target]).ok_or("Failed to serialize instance")?;
                let xml = false;
                std::fs::write(&file, &bytes).map_err(|e| format!("Failed to write {}: {e}", file.display()))?;
                Ok(ToolResult::json(&json!({ "exported": file.display().to_string(), "bytes": bytes.len(), "xml": xml })).into())
            }
            "import_asset_id" => {
                self.mcp_writable_extra()?;
                let id = num(a, "asset_id").ok_or("missing \"asset_id\"")? as u64;
                let parent = self.mcp_parent_or_workspace(a)?;
                let name = s(a, "name").map(str::to_string).unwrap_or_else(|| format!("Asset_{id}"));
                let r = self.game.doc.insert(
                    parent,
                    InstanceBuilder::new("MeshPart")
                        .with_name(&name)
                        .with_property("MeshId", Variant::ContentId(format!("rbxassetid://{id}").into())),
                );
                Ok(ToolResult::json(&json!({ "path": tree::path(&self.game.doc, r), "asset_id": id })).into())
            }
            "cloud_account_info" => {
                Ok(ToolResult::json(&json!({
                    "signed_in": self.game.account.signed_in(),
                    "cloud_origin": self.game.doc.cloud.as_ref().map(|o| json!({
                        "place_id": o.place_id,
                        "universe_id": o.universe_id,
                        "root_place_id": o.root_place_id,
                        "name": o.name,
                        "experience": o.experience,
                        "version": o.version,
                        "local_copy": o.local_copy,
                    })),
                })).into())
            }
            "get_experience_settings" => Ok(ToolResult::json(&self.mcp_get_experience_settings()).into()),
            "set_experience_settings" => {
                self.mcp_writable_extra()?;
                Ok(ToolResult::json(&self.mcp_set_experience_settings(a)).into())
            }
            "set_http_enabled" => {
                self.mcp_writable_extra()?;
                let on = flag(a, "enabled", true);
                let hs = self.mcp_service("HttpService");
                self.game.doc.set_props("HttpService.HttpEnabled", vec![(hs, ustr("HttpEnabled"), Variant::Bool(on))], None);
                Ok(ToolResult::json(&json!({ "HttpService.HttpEnabled": on })).into())
            }
            "set_loadstring_enabled" => {
                self.mcp_writable_extra()?;
                let on = flag(a, "enabled", true);
                let sss = self.mcp_service("ServerScriptService");
                self.game.doc.set_props("ServerScriptService.LoadStringEnabled", vec![(sss, ustr("LoadStringEnabled"), Variant::Bool(on))], None);
                Ok(ToolResult::json(&json!({ "ServerScriptService.LoadStringEnabled": on })).into())
            }
            "set_streaming_enabled" => {
                self.mcp_writable_extra()?;
                let on = flag(a, "enabled", true);
                let ws = self.mcp_service("Workspace");
                self.game.doc.set_props("Workspace.StreamingEnabled", vec![(ws, ustr("StreamingEnabled"), Variant::Bool(on))], None);
                Ok(ToolResult::json(&json!({ "Workspace.StreamingEnabled": on })).into())
            }
            "open_experience_settings" => {
                self.cloud.settings_open = true;
                Ok(ToolResult::json(&json!({ "settings_open": true })).into())
            }
            "set_avatar_type" => {
                self.mcp_writable_extra()?;
                let v = num(a, "avatar_type").ok_or("missing \"avatar_type\" (0=R6, 1=R15, 2=PlayerChoice)")? as u32;
                let sp = self.mcp_service("StarterPlayer");
                self.game.doc.set_props("StarterPlayer.GameSettingsAvatar", vec![(sp, ustr("GameSettingsAvatar"), Variant::Enum(Enum::from_u32(v.min(2))))], None);
                Ok(ToolResult::json(&json!({ "avatar_type": v.min(2) })).into())
            }
            "set_world_gravity" => {
                self.mcp_writable_extra()?;
                let g = num(a, "gravity").ok_or("missing \"gravity\"")? as f32;
                let ws = self.mcp_service("Workspace");
                self.game.doc.set_props("Workspace.Gravity", vec![(ws, ustr("Gravity"), Variant::Float32(g))], None);
                Ok(ToolResult::json(&json!({ "Gravity": g })).into())
            }
            "set_walk_speed" => {
                self.mcp_writable_extra()?;
                let sp_val = num(a, "speed").ok_or("missing \"speed\"")? as f32;
                let sp = self.mcp_service("StarterPlayer");
                self.game.doc.set_props("StarterPlayer.CharacterWalkSpeed", vec![(sp, ustr("CharacterWalkSpeed"), Variant::Float32(sp_val))], None);
                Ok(ToolResult::json(&json!({ "CharacterWalkSpeed": sp_val })).into())
            }
            "set_jump_power" => {
                self.mcp_writable_extra()?;
                let jp = num(a, "power").ok_or("missing \"power\"")? as f32;
                let sp = self.mcp_service("StarterPlayer");
                self.game.doc.set_props("StarterPlayer.CharacterJumpPower", vec![(sp, ustr("CharacterJumpPower"), Variant::Float32(jp))], None);
                Ok(ToolResult::json(&json!({ "CharacterJumpPower": jp })).into())
            }
            "list_experience_events" => Ok(ToolResult::json(&self.mcp_list_experience_events()).into()),
            "create_experience_event" | "update_experience_event" => {
                self.mcp_writable_extra()?;
                Ok(ToolResult::json(&self.mcp_upsert_experience_event(a)?).into())
            }
            "delete_experience_event" => {
                self.mcp_writable_extra()?;
                let title = req(a, "title")?;
                let rs = self.mcp_service("ReplicatedStorage");
                let folder = self.game.doc.find_child(rs, "ExperienceEvents").ok_or("No ExperienceEvents folder")?;
                let ev = self.game.doc.find_child(folder, title).ok_or_else(|| format!("Event \"{title}\" not found"))?;
                self.game.doc.remove(&[ev]);
                Ok(ToolResult::json(&json!({ "deleted": title })).into())
            }

            // ---- Modeling, Rigging, Spatial & Bulk ----
            "create_rig_r6" => {
                self.mcp_writable_extra()?;
                Ok(ToolResult::json(&self.mcp_build_rig_r6(a)?).into())
            }
            "create_rig_r15" => {
                self.mcp_writable_extra()?;
                Ok(ToolResult::json(&self.mcp_build_rig_r15(a)?).into())
            }
            "weld_parts" => {
                self.mcp_writable_extra()?;
                let p0 = tree::resolve(&self.game.doc, req(a, "part0")?)?;
                let p1 = tree::resolve(&self.game.doc, req(a, "part1")?)?;
                let name = s(a, "name").unwrap_or("WeldConstraint");
                let w = self.game.doc.insert(
                    p0,
                    InstanceBuilder::new("WeldConstraint")
                        .with_name(name)
                        .with_property("Part0", Variant::Ref(p0))
                        .with_property("Part1", Variant::Ref(p1)),
                );
                Ok(ToolResult::json(&json!({ "path": tree::path(&self.game.doc, w) })).into())
            }
            "create_motor6d_joint" => {
                self.mcp_writable_extra()?;
                let p0 = tree::resolve(&self.game.doc, req(a, "part0")?)?;
                let p1 = tree::resolve(&self.game.doc, req(a, "part1")?)?;
                let parent = match s(a, "parent") {
                    Some(p) => tree::resolve(&self.game.doc, p)?,
                    None => p0,
                };
                let name = s(a, "name").unwrap_or("Motor6D");
                let c0 = vec3_arg(a, "c0_pos").unwrap_or([0.0, 0.0, 0.0]);
                let c1 = vec3_arg(a, "c1_pos").unwrap_or([0.0, 0.0, 0.0]);
                let m = self.game.doc.insert(
                    parent,
                    InstanceBuilder::new("Motor6D")
                        .with_name(name)
                        .with_property("Part0", Variant::Ref(p0))
                        .with_property("Part1", Variant::Ref(p1))
                        .with_property("C0", xform_pos_rot(c0, [0.0, 0.0, 0.0]))
                        .with_property("C1", xform_pos_rot(c1, [0.0, 0.0, 0.0])),
                );
                Ok(ToolResult::json(&json!({ "path": tree::path(&self.game.doc, m) })).into())
            }
            "group_instances" => {
                self.mcp_writable_extra()?;
                let refs = self.mcp_resolve_paths_arg(a, "paths")?;
                let parent = self.mcp_parent_or_workspace(a)?;
                let name = s(a, "name").unwrap_or("Model");
                let model = self.game.doc.insert(parent, InstanceBuilder::new("Model").with_name(name));
                for r in &refs {
                    self.game.doc.reparent(&[*r], model);
                }
                Ok(ToolResult::json(&json!({ "model": tree::path(&self.game.doc, model), "count": refs.len() })).into())
            }
            "ungroup_model" => {
                self.mcp_writable_extra()?;
                let m = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let par = self.game.doc.dom.get_by_ref(m).map(|i| i.parent()).ok_or("not found")?;
                let kids: Vec<Ref> = self.game.doc.dom.get_by_ref(m).map(|i| i.children().to_vec()).unwrap_or_default();
                self.game.doc.reparent(&kids, par);
                self.game.doc.remove(&[m]);
                Ok(ToolResult::json(&json!({ "ungrouped_children": kids.len() })).into())
            }
            "set_primary_part" => {
                self.mcp_writable_extra()?;
                let m = tree::resolve(&self.game.doc, req(a, "model")?)?;
                let p = tree::resolve(&self.game.doc, req(a, "part")?)?;
                self.game.doc.set_props("Set PrimaryPart", vec![(m, ustr("PrimaryPart"), Variant::Ref(p))], None);
                Ok(ToolResult::json(&json!({ "ok": true })).into())
            }
            "set_part_position" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let pos = vec3_arg(a, "position").ok_or("missing \"position\" [x,y,z]")?;
                let cur_rot = self.part_xform(r).rot;
                let cf = Variant::CFrame(Xform { pos: Vec3::from(pos), rot: cur_rot }.to_cframe());
                self.game.doc.set_props("Set Position", vec![(r, ustr("CFrame"), cf)], None);
                Ok(ToolResult::json(&json!({ "position": pos })).into())
            }
            "set_part_size" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let sz = vec3_arg(a, "size").ok_or("missing \"size\" [x,y,z]")?;
                self.game.doc.set_props("Set Size", vec![(r, ustr("Size"), Variant::Vector3(Vector3::new(sz[0], sz[1], sz[2])))], None);
                Ok(ToolResult::json(&json!({ "size": sz })).into())
            }
            "set_part_orientation" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let ori = vec3_arg(a, "orientation").ok_or("missing \"orientation\" [rx,ry,rz]")?;
                let cur_pos = self.part_xform(r).pos;
                let cf = xform_pos_rot([cur_pos.x, cur_pos.y, cur_pos.z], ori);
                self.game.doc.set_props("Set Orientation", vec![(r, ustr("CFrame"), cf)], None);
                Ok(ToolResult::json(&json!({ "orientation": ori })).into())
            }
            "set_part_color" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let c = color3_arg(a, "color").ok_or("missing \"color\" [r,g,b]")?;
                self.game.doc.set_props("Set Color", vec![(r, ustr("Color"), Variant::Color3(c))], None);
                Ok(ToolResult::json(&json!({ "ok": true })).into())
            }
            "set_part_material" => {
                self.mcp_writable_extra()?;
                let mat = req(a, "material")?;
                self.mcp_apply_material(a, mat).map(Into::into)
            }
            "set_part_transparency" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let t = num(a, "transparency").ok_or("missing \"transparency\"")? as f32;
                self.game.doc.set_props("Set Transparency", vec![(r, ustr("Transparency"), Variant::Float32(t.clamp(0.0, 1.0)))], None);
                Ok(ToolResult::json(&json!({ "transparency": t })).into())
            }
            "set_part_anchored" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let v = flag(a, "anchored", true);
                self.game.doc.set_props("Set Anchored", vec![(r, ustr("Anchored"), Variant::Bool(v))], None);
                Ok(ToolResult::json(&json!({ "anchored": v })).into())
            }
            "set_part_can_collide" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let v = flag(a, "can_collide", true);
                self.game.doc.set_props("Set CanCollide", vec![(r, ustr("CanCollide"), Variant::Bool(v))], None);
                Ok(ToolResult::json(&json!({ "can_collide": v })).into())
            }
            "translate_instances" => {
                self.mcp_writable_extra()?;
                let refs = self.mcp_resolve_paths_arg(a, "paths")?;
                let d = Vec3::from(vec3_arg(a, "delta").ok_or("missing \"delta\" [dx,dy,dz]")?);
                let mut edits = Vec::new();
                for root_r in refs {
                    for p in self.collect_baseparts(root_r, true) {
                        let mut xf = self.part_xform(p);
                        xf.pos += d;
                        edits.push((p, ustr("CFrame"), Variant::CFrame(xf.to_cframe())));
                    }
                }
                let n = edits.len();
                self.game.doc.set_props("Translate Instances", edits, None);
                Ok(ToolResult::json(&json!({ "parts_moved": n })).into())
            }
            "anchor_subtree" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let v = flag(a, "anchored", true);
                let edits: Vec<_> = self.collect_baseparts(r, true).into_iter().map(|p| (p, ustr("Anchored"), Variant::Bool(v))).collect();
                let n = edits.len();
                self.game.doc.set_props("Anchor Subtree", edits, None);
                Ok(ToolResult::json(&json!({ "parts_updated": n, "anchored": v })).into())
            }
            "collide_subtree" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let v = flag(a, "can_collide", true);
                let edits: Vec<_> = self.collect_baseparts(r, true).into_iter().map(|p| (p, ustr("CanCollide"), Variant::Bool(v))).collect();
                let n = edits.len();
                self.game.doc.set_props("Collide Subtree", edits, None);
                Ok(ToolResult::json(&json!({ "parts_updated": n, "can_collide": v })).into())
            }
            "paint_subtree" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let c = color3_arg(a, "color");
                let m = s(a, "material").and_then(material_enum);
                let mut edits = Vec::new();
                let parts = self.collect_baseparts(r, true);
                for &p in &parts {
                    if let Some(col) = c {
                        edits.push((p, ustr("Color"), Variant::Color3(col)));
                    }
                    if let Some(mat) = m {
                        edits.push((p, ustr("Material"), Variant::Enum(Enum::from_u32(mat))));
                    }
                }
                self.game.doc.set_props("Paint Subtree", edits, None);
                Ok(ToolResult::json(&json!({ "parts_updated": parts.len() })).into())
            }
            "array_clone" => {
                self.mcp_writable_extra()?;
                let src = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let count = (num(a, "count").ok_or("missing \"count\"")? as usize).clamp(1, 200);
                let step = Vec3::from(vec3_arg(a, "step").ok_or("missing \"step\" [dx,dy,dz]")?);
                let parent = match s(a, "parent") {
                    Some(p) => tree::resolve(&self.game.doc, p)?,
                    None => self.game.doc.dom.get_by_ref(src).map(|i| i.parent()).ok_or("not found")?,
                };
                let mut created = Vec::new();
                for i in 1..=count {
                    let bytes = self.game.doc.copy(&[src]).ok_or("Failed to copy instance")?;
                    let pasted = self.game.doc.paste(&bytes, parent, "Clone");
                    let c = *pasted.first().ok_or("Failed to paste instance")?;
                    let offset = step * i as f32;
                    let edits: Vec<_> = self.collect_baseparts(c, true).into_iter().map(|p| {
                        let mut xf = self.part_xform(p);
                        xf.pos += offset;
                        (p, ustr("CFrame"), Variant::CFrame(xf.to_cframe()))
                    }).collect();
                    if !edits.is_empty() {
                        self.game.doc.set_props("Array Clone", edits, None);
                    }
                    created.push(tree::path(&self.game.doc, c));
                }
                Ok(ToolResult::json(&json!({ "created": created, "count": created.len() })).into())
            }
            "circle_clone" => {
                self.mcp_writable_extra()?;
                let src = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let count = (num(a, "count").ok_or("missing \"count\"")? as usize).clamp(1, 200);
                let center = Vec3::from(vec3_arg(a, "center").ok_or("missing \"center\" [x,y,z]")?);
                let radius = num(a, "radius").ok_or("missing \"radius\"")? as f32;
                let parent = match s(a, "parent") {
                    Some(p) => tree::resolve(&self.game.doc, p)?,
                    None => self.game.doc.dom.get_by_ref(src).map(|i| i.parent()).ok_or("not found")?,
                };
                let mut created = Vec::new();
                for i in 0..count {
                    let ang = std::f32::consts::TAU * (i as f32) / (count as f32);
                    let pos = Vec3::new(center.x + radius * ang.cos(), center.y, center.z + radius * ang.sin());
                    let bytes = self.game.doc.copy(&[src]).ok_or("Failed to copy instance")?;
                    let pasted = self.game.doc.paste(&bytes, parent, "Clone");
                    let c = *pasted.first().ok_or("Failed to paste instance")?;
                    let base = self.part_xform(c).pos;
                    let delta = pos - base;
                    let edits: Vec<_> = self.collect_baseparts(c, true).into_iter().map(|p| {
                        let mut xf = self.part_xform(p);
                        xf.pos += delta;
                        (p, ustr("CFrame"), Variant::CFrame(xf.to_cframe()))
                    }).collect();
                    if !edits.is_empty() {
                        self.game.doc.set_props("Circle Clone", edits, None);
                    }
                    created.push(tree::path(&self.game.doc, c));
                }
                Ok(ToolResult::json(&json!({ "created": created, "count": created.len() })).into())
            }
            "grid_clone" => {
                self.mcp_writable_extra()?;
                let src = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let rows = (num(a, "rows").ok_or("missing \"rows\"")? as usize).clamp(1, 30);
                let cols = (num(a, "cols").ok_or("missing \"cols\"")? as usize).clamp(1, 30);
                let sp = a.get("spacing").and_then(|v| v.as_array()).ok_or("missing \"spacing\" [sx, sz]")?;
                let sx = sp.first().and_then(|v| v.as_f64()).unwrap_or(10.0) as f32;
                let sz = sp.get(1).and_then(|v| v.as_f64()).unwrap_or(sx as f64) as f32;
                let parent = match s(a, "parent") {
                    Some(p) => tree::resolve(&self.game.doc, p)?,
                    None => self.game.doc.dom.get_by_ref(src).map(|i| i.parent()).ok_or("not found")?,
                };
                let mut created = Vec::new();
                for r in 0..rows {
                    for c_idx in 0..cols {
                        if r == 0 && c_idx == 0 {
                            continue;
                        }
                        let bytes = self.game.doc.copy(&[src]).ok_or("Failed to copy instance")?;
                    let pasted = self.game.doc.paste(&bytes, parent, "Clone");
                    let c = *pasted.first().ok_or("Failed to paste instance")?;
                        let delta = Vec3::new(c_idx as f32 * sx, 0.0, r as f32 * sz);
                        let edits: Vec<_> = self.collect_baseparts(c, true).into_iter().map(|p| {
                            let mut xf = self.part_xform(p);
                            xf.pos += delta;
                            (p, ustr("CFrame"), Variant::CFrame(xf.to_cframe()))
                        }).collect();
                        if !edits.is_empty() {
                            self.game.doc.set_props("Grid Clone", edits, None);
                        }
                        created.push(tree::path(&self.game.doc, c));
                    }
                }
                Ok(ToolResult::json(&json!({ "created_count": created.len() })).into())
            }
            "get_bounding_box" => {
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let (min, max) = self.subtree_aabb(r).ok_or("No BaseParts found under path")?;
                let center = (min + max) * 0.5;
                let size = max - min;
                Ok(ToolResult::json(&json!({
                    "min": [min.x, min.y, min.z],
                    "max": [max.x, max.y, max.z],
                    "center": [center.x, center.y, center.z],
                    "size": [size.x, size.y, size.z],
                })).into())
            }
            "get_part_count" => {
                let root = match s(a, "path") {
                    Some(p) => tree::resolve(&self.game.doc, p)?,
                    None => self.mcp_service_opt("Workspace").unwrap_or_else(|| self.game.doc.dom.root_ref()),
                };
                let parts = self.collect_baseparts(root, true).len();
                let total = self.game.doc.dom.descendants_of(root).count();
                Ok(ToolResult::json(&json!({ "parts": parts, "total_instances": total })).into())
            }
            "rename_batch" => {
                self.mcp_writable_extra()?;
                let refs = self.mcp_resolve_paths_arg(a, "paths")?;
                let prefix = s(a, "prefix").unwrap_or("");
                let suffix = s(a, "suffix").unwrap_or("");
                let base = s(a, "base_name");
                let mut renamed = Vec::new();
                for (i, r) in refs.into_iter().enumerate() {
                    let old = self.game.doc.dom.get_by_ref(r).map(|x| x.name.clone()).unwrap_or_default();
                    let new_name = if let Some(b) = base {
                        format!("{prefix}{b}{}{suffix}", i + 1)
                    } else {
                        format!("{prefix}{old}{suffix}")
                    };
                    self.game.doc.rename(r, &new_name);
                    renamed.push(new_name);
                }
                Ok(ToolResult::json(&json!({ "renamed": renamed })).into())
            }
            "bulk_set_property" => {
                self.mcp_writable_extra()?;
                let refs = self.mcp_resolve_paths_arg(a, "paths")?;
                let prop = req(a, "property")?;
                let val = a.get("value").ok_or("missing \"value\"")?;
                let mut count = 0usize;
                for r in refs {
                    let v = self.json_to_simple_variant(val)?;
                    self.game.doc.set_props("Bulk Set Property", vec![(r, ustr(prop), v)], None);
                    count += 1;
                }
                Ok(ToolResult::json(&json!({ "updated": count, "property": prop })).into())
            }
            "add_tag" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let tag = req(a, "tag")?;
                let mut list: Vec<String> = match self.game.doc.prop(r, "Tags") {
                    Some(Variant::Tags(t)) => t.iter().map(str::to_string).collect(),
                    _ => Vec::new(),
                };
                if !list.iter().any(|x| x == tag) {
                    list.push(tag.to_string());
                }
                self.game.doc.set_props("Add Tag", vec![(r, ustr("Tags"), Variant::Tags(Tags::from(list.clone())))], None);
                Ok(ToolResult::json(&json!({ "tags": list })).into())
            }
            "remove_tag" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let tag = req(a, "tag")?;
                let mut list: Vec<String> = match self.game.doc.prop(r, "Tags") {
                    Some(Variant::Tags(t)) => t.iter().map(str::to_string).collect(),
                    _ => Vec::new(),
                };
                list.retain(|x| x != tag);
                self.game.doc.set_props("Remove Tag", vec![(r, ustr("Tags"), Variant::Tags(Tags::from(list.clone())))], None);
                Ok(ToolResult::json(&json!({ "tags": list })).into())
            }
            "list_tags" => {
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let list: Vec<String> = match self.game.doc.prop(r, "Tags") {
                    Some(Variant::Tags(t)) => t.iter().map(str::to_string).collect(),
                    _ => Vec::new(),
                };
                Ok(ToolResult::json(&json!({ "tags": list })).into())
            }
            "find_by_tag" => {
                let tag = req(a, "tag")?;
                let root = self.game.doc.dom.root_ref();
                let mut found = Vec::new();
                for inst in self.game.doc.dom.descendants_of(root) {
                    let r = inst.referent();
                    if let Some(Variant::Tags(t)) = self.game.doc.prop(r, "Tags") {
                        if t.iter().any(|x| x == tag) {
                            found.push(tree::path(&self.game.doc, r));
                        }
                    }
                }
                Ok(ToolResult::json(&json!({ "tag": tag, "paths": found, "count": found.len() })).into())
            }
            "set_attribute" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let name = req(a, "name")?;
                let val = self.json_to_simple_variant(a.get("value").ok_or("missing \"value\"")?)?;
                let mut attrs = match self.game.doc.prop(r, "Attributes") {
                    Some(Variant::Attributes(at)) => at.clone(),
                    _ => Attributes::new(),
                };
                attrs.insert(name.to_string(), val);
                self.game.doc.set_props("Set Attribute", vec![(r, ustr("Attributes"), Variant::Attributes(attrs))], None);
                Ok(ToolResult::json(&json!({ "ok": true, "attribute": name })).into())
            }
            "delete_attribute" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let name = req(a, "name")?;
                let mut attrs = match self.game.doc.prop(r, "Attributes") {
                    Some(Variant::Attributes(at)) => at.clone(),
                    _ => Attributes::new(),
                };
                attrs.remove(name);
                self.game.doc.set_props("Delete Attribute", vec![(r, ustr("Attributes"), Variant::Attributes(attrs))], None);
                Ok(ToolResult::json(&json!({ "ok": true, "deleted": name })).into())
            }
            "list_attributes" => {
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let mut out = serde_json::Map::new();
                if let Some(Variant::Attributes(attrs)) = self.game.doc.prop(r, "Attributes") {
                    for (k, v) in attrs.iter() {
                        out.insert(k.clone(), json!(format!("{v:?}")));
                    }
                }
                Ok(ToolResult::json(&J::Object(out)).into())
            }
            "find_by_class" => {
                let cls = req(a, "class")?;
                let start = match s(a, "path") {
                    Some(p) => tree::resolve(&self.game.doc, p)?,
                    None => self.game.doc.dom.root_ref(),
                };
                let limit = num(a, "limit").unwrap_or(500.0) as usize;
                let mut out = Vec::new();
                for inst in self.game.doc.dom.descendants_of(start) {
                    let r = inst.referent();
                    {
                        if rustudio_core::doc::is_a(inst.class.as_str(), cls) {
                            out.push(tree::path(&self.game.doc, r));
                            if out.len() >= limit {
                                break;
                            }
                        }
                    }
                }
                Ok(ToolResult::json(&json!({ "class": cls, "paths": out, "count": out.len() })).into())
            }
            "audit_place" => {
                let root = self.game.doc.dom.root_ref();
                let mut total = 0usize;
                let mut parts = 0usize;
                let mut scripts = 0usize;
                let mut clips = 0usize;
                for i in self.game.doc.dom.descendants_of(root) {
                    total += 1;
                    {
                        let c = i.class.as_str();
                        if rustudio_core::doc::is_a(c, "BasePart") {
                            parts += 1;
                        }
                        if matches!(c, "Script" | "LocalScript" | "ModuleScript") {
                            scripts += 1;
                        }
                        if matches!(c, "KeyframeSequence" | "CurveAnimation") {
                            clips += 1;
                        }
                    }
                }
                let rigs = self.mcp_anim_list_rigs()["count"].as_u64().unwrap_or(0);
                Ok(ToolResult::json(&json!({
                    "total_instances": total,
                    "parts": parts,
                    "scripts": scripts,
                    "rigs": rigs,
                    "animation_clips": clips,
                    "experience_settings": self.mcp_get_experience_settings(),
                })).into())
            }

            // ---- Lighting & Presets ----
            "get_lighting" => Ok(ToolResult::json(&self.mcp_get_lighting()).into()),
            "set_lighting" => {
                self.mcp_writable_extra()?;
                Ok(ToolResult::json(&self.mcp_set_lighting(a)).into())
            }
            "lighting_preset_day" => {
                self.mcp_writable_extra()?;
                Ok(ToolResult::json(&self.mcp_set_lighting(&json!({
                    "clock_time": 14.0, "brightness": 2.5, "ambient": [90, 95, 105], "outdoor_ambient": [135, 145, 160],
                    "global_shadows": true, "shadow_softness": 0.2, "exposure": 0.0, "fog_end": 100000.0
                }))).into())
            }
            "lighting_preset_sunset" => {
                self.mcp_writable_extra()?;
                Ok(ToolResult::json(&self.mcp_set_lighting(&json!({
                    "clock_time": 17.8, "brightness": 2.0, "ambient": [95, 65, 60], "outdoor_ambient": [165, 110, 85],
                    "global_shadows": true, "shadow_softness": 0.35, "exposure": 0.1
                }))).into())
            }
            "lighting_preset_night" => {
                self.mcp_writable_extra()?;
                Ok(ToolResult::json(&self.mcp_set_lighting(&json!({
                    "clock_time": 22.5, "brightness": 0.6, "ambient": [25, 32, 52], "outdoor_ambient": [42, 54, 88],
                    "global_shadows": true, "shadow_softness": 0.4, "exposure": -0.15
                }))).into())
            }
            "lighting_preset_dawn" => {
                self.mcp_writable_extra()?;
                Ok(ToolResult::json(&self.mcp_set_lighting(&json!({
                    "clock_time": 6.3, "brightness": 1.6, "ambient": [85, 78, 95], "outdoor_ambient": [155, 125, 120],
                    "global_shadows": true, "shadow_softness": 0.3, "exposure": 0.05
                }))).into())
            }
            "lighting_preset_horror" => {
                self.mcp_writable_extra()?;
                Ok(ToolResult::json(&self.mcp_set_lighting(&json!({
                    "clock_time": 0.5, "brightness": 0.25, "ambient": [12, 14, 18], "outdoor_ambient": [18, 22, 28],
                    "fog_start": 10.0, "fog_end": 120.0, "fog_color": [12, 14, 18], "global_shadows": true, "exposure": -0.35
                }))).into())
            }
            "lighting_preset_cyberpunk" => {
                self.mcp_writable_extra()?;
                Ok(ToolResult::json(&self.mcp_set_lighting(&json!({
                    "clock_time": 23.0, "brightness": 1.1, "ambient": [45, 22, 72], "outdoor_ambient": [35, 75, 115],
                    "fog_start": 40.0, "fog_end": 400.0, "fog_color": [24, 16, 46], "global_shadows": true, "exposure": 0.15
                }))).into())
            }
            "lighting_preset_overcast" => {
                self.mcp_writable_extra()?;
                Ok(ToolResult::json(&self.mcp_set_lighting(&json!({
                    "clock_time": 11.5, "brightness": 1.4, "ambient": [105, 110, 118], "outdoor_ambient": [130, 136, 145],
                    "fog_start": 100.0, "fog_end": 900.0, "fog_color": [165, 172, 182], "shadow_softness": 0.7
                }))).into())
            }
            "lighting_preset_studio" => {
                self.mcp_writable_extra()?;
                Ok(ToolResult::json(&self.mcp_set_lighting(&json!({
                    "clock_time": 13.5, "brightness": 2.2, "ambient": [120, 120, 125], "outdoor_ambient": [140, 140, 145],
                    "global_shadows": true, "shadow_softness": 0.25, "exposure": 0.0, "fog_end": 100000.0
                }))).into())
            }

            // ---- Camera & Selection ----
            "camera_look_at" => {
                let pos = Vec3::from(vec3_arg(a, "position").ok_or("missing \"position\"")?);
                let tgt = Vec3::from(vec3_arg(a, "target").ok_or("missing \"target\"")?);
                let dir = (tgt - pos).normalize_or_zero();
                let yaw = (-dir.x).atan2(-dir.z);
                let pitch = dir.y.clamp(-0.999, 0.999).asin();
                self.game.cam.pos = pos;
                self.game.cam.yaw = yaw;
                self.game.cam.pitch = pitch;
                self.game.cam.focus = tgt;
                if let Some(fov) = num(a, "fov") {
                    self.set_live_fov(fov as f32);
                }
                Ok(ToolResult::json(&json!({ "position": [pos.x, pos.y, pos.z], "target": [tgt.x, tgt.y, tgt.z], "fov": self.game.cam.fov_deg })).into())
            }
            "camera_set_fov" => {
                let fov = (num(a, "fov").ok_or("missing \"fov\"")? as f32).clamp(1.0, 120.0);
                self.set_live_fov(fov);
                Ok(ToolResult::json(&json!({ "fov": fov })).into())
            }
            "camera_frame_instance" => {
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let (min, max) = self.subtree_aabb(r).ok_or("No BaseParts to frame")?;
                let center = (min + max) * 0.5;
                let radius = ((max - min).length() * 0.5).max(2.0);
                self.game.cam.frame(center, radius);
                Ok(ToolResult::json(&json!({ "center": [center.x, center.y, center.z], "radius": radius })).into())
            }
            "camera_frame_selection" => {
                let sel = self.game.doc.selection.clone();
                if sel.is_empty() {
                    return Err("Nothing selected".into());
                }
                let mut min = Vec3::splat(f32::INFINITY);
                let mut max = Vec3::splat(f32::NEG_INFINITY);
                for r in sel {
                    if let Some((a_min, a_max)) = self.subtree_aabb(r) {
                        min = min.min(a_min);
                        max = max.max(a_max);
                    }
                }
                if !min.is_finite() {
                    return Err("Selection contains no BaseParts".into());
                }
                let center = (min + max) * 0.5;
                let radius = ((max - min).length() * 0.5).max(2.0);
                self.game.cam.frame(center, radius);
                Ok(ToolResult::json(&json!({ "center": [center.x, center.y, center.z], "radius": radius })).into())
            }
            "camera_preset_top" | "camera_preset_front" | "camera_preset_side" | "camera_preset_isometric" => {
                let tgt = Vec3::from(vec3_arg(a, "target").unwrap_or([0.0, 0.0, 0.0]));
                let d = num(a, "distance").unwrap_or(45.0) as f32;
                let pos = match tool {
                    "camera_preset_top" => tgt + Vec3::new(0.0, d, 0.5),
                    "camera_preset_front" => tgt + Vec3::new(0.0, d * 0.2, d),
                    "camera_preset_side" => tgt + Vec3::new(d, d * 0.2, 0.0),
                    _ => tgt + Vec3::new(d * 0.7, d * 0.65, d * 0.7),
                };
                let dir = (tgt - pos).normalize_or_zero();
                self.game.cam.pos = pos;
                self.game.cam.yaw = (-dir.x).atan2(-dir.z);
                self.game.cam.pitch = dir.y.clamp(-0.999, 0.999).asin();
                self.game.cam.focus = tgt;
                Ok(ToolResult::json(&json!({ "preset": tool, "position": [pos.x, pos.y, pos.z] })).into())
            }
            "select_children" => {
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let kids = self.game.doc.dom.get_by_ref(r).map(|i| i.children().to_vec()).unwrap_or_default();
                self.game.doc.selection = kids.clone();
                Ok(ToolResult::json(&json!({ "selected": kids.len() })).into())
            }
            "select_by_class" => {
                let cls = req(a, "class")?;
                let start = match s(a, "path") {
                    Some(p) => tree::resolve(&self.game.doc, p)?,
                    None => self.mcp_service_opt("Workspace").unwrap_or_else(|| self.game.doc.dom.root_ref()),
                };
                let hits: Vec<Ref> = self.game.doc.dom.descendants_of(start).filter(|i| {
                    rustudio_core::doc::is_a(i.class.as_str(), cls)
                }).map(|i| i.referent()).collect();
                self.game.doc.selection = hits.clone();
                Ok(ToolResult::json(&json!({ "selected": hits.len() })).into())
            }
            "select_by_tag" => {
                let tag = req(a, "tag")?;
                let root = self.game.doc.dom.root_ref();
                let hits: Vec<Ref> = self.game.doc.dom.descendants_of(root).filter(|i| {
                    matches!(self.game.doc.prop(i.referent(), "Tags"), Some(Variant::Tags(t)) if t.iter().any(|x| x == tag))
                }).map(|i| i.referent()).collect();
                self.game.doc.selection = hits.clone();
                Ok(ToolResult::json(&json!({ "selected": hits.len() })).into())
            }
            "clear_selection" => {
                self.game.doc.selection.clear();
                Ok(ToolResult::json(&json!({ "selected": 0 })).into())
            }
            "list_scripts" => {
                let root = self.game.doc.dom.root_ref();
                let mut out = Vec::new();
                for i in self.game.doc.dom.descendants_of(root) {
                    let r = i.referent();
                    if matches!(i.class.as_str(), "Script" | "LocalScript" | "ModuleScript") {
                        let line_cnt = match self.game.doc.prop(r, "Source") {
                            Some(Variant::String(s)) => s.lines().count(),
                            _ => 0,
                        };
                        out.push(json!({ "path": tree::path(&self.game.doc, r), "class": i.class.as_str(), "lines": line_cnt }));
                    }
                }
                Ok(ToolResult::json(&json!({ "scripts": out, "count": out.len() })).into())
            }
            "ensure_service" => {
                self.mcp_writable_extra()?;
                let svc = req(a, "service")?;
                let r = self.mcp_service(svc);
                Ok(ToolResult::json(&json!({ "path": tree::path(&self.game.doc, r) })).into())
            }
            "list_services" => {
                let root = self.game.doc.dom.root_ref();
                let list: Vec<J> = self.game.doc.dom.get_by_ref(root).map(|r| {
                    r.children().iter().filter_map(|&c| {
                        let i = self.game.doc.dom.get_by_ref(c)?;
                        Some(json!({ "name": i.name, "class": i.class.as_str(), "children": i.children().len() }))
                    }).collect()
                }).unwrap_or_default();
                Ok(ToolResult::json(&json!({ "services": list })).into())
            }

            // ---- Script Editing Helpers ----
            "append_source" | "prepend_source" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let code = req(a, "code")?;
                let cur = match self.game.doc.prop(r, "Source") {
                    Some(Variant::String(s)) => s.clone(),
                    _ => String::new(),
                };
                let next = if tool == "append_source" {
                    if cur.is_empty() || cur.ends_with('\n') { format!("{cur}{code}") } else { format!("{cur}\n{code}") }
                } else {
                    format!("{code}\n{cur}")
                };
                self.game.doc.set_props("Edit Script Source", vec![(r, ustr("Source"), Variant::String(next))], None);
                Ok(ToolResult::json(&json!({ "ok": true })).into())
            }
            "replace_in_source" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let find = req(a, "find")?;
                let repl = req(a, "replace")?;
                let all = flag(a, "all", true);
                let cur = match self.game.doc.prop(r, "Source") {
                    Some(Variant::String(s)) => s.clone(),
                    _ => String::new(),
                };
                let next = if all { cur.replace(find, repl) } else { cur.replacen(find, repl, 1) };
                let changed = next != cur;
                self.game.doc.set_props("Replace in Script", vec![(r, ustr("Source"), Variant::String(next))], None);
                Ok(ToolResult::json(&json!({ "changed": changed })).into())
            }
            "insert_lines" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let line_1 = (num(a, "line").ok_or("missing \"line\"")? as usize).max(1);
                let text = req(a, "text")?;
                let cur = match self.game.doc.prop(r, "Source") {
                    Some(Variant::String(s)) => s.clone(),
                    _ => String::new(),
                };
                let mut lines: Vec<String> = cur.lines().map(str::to_string).collect();
                let idx = (line_1 - 1).min(lines.len());
                lines.insert(idx, text.to_string());
                self.game.doc.set_props("Insert Script Lines", vec![(r, ustr("Source"), Variant::String(lines.join("\n")))], None);
                Ok(ToolResult::json(&json!({ "ok": true, "line_count": lines.len() })).into())
            }
            "delete_lines" => {
                self.mcp_writable_extra()?;
                let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
                let start = (num(a, "start_line").ok_or("missing \"start_line\"")? as usize).max(1);
                let end = (num(a, "end_line").ok_or("missing \"end_line\"")? as usize).max(start);
                let cur = match self.game.doc.prop(r, "Source") {
                    Some(Variant::String(s)) => s.clone(),
                    _ => String::new(),
                };
                let mut lines: Vec<String> = cur.lines().map(str::to_string).collect();
                let s_idx = (start - 1).min(lines.len());
                let e_idx = end.min(lines.len());
                if s_idx < e_idx {
                    lines.drain(s_idx..e_idx);
                }
                self.game.doc.set_props("Delete Script Lines", vec![(r, ustr("Source"), Variant::String(lines.join("\n")))], None);
                Ok(ToolResult::json(&json!({ "ok": true, "line_count": lines.len() })).into())
            }

            // ---- Terrain & UI Template ----
            "terrain_get_info" => {
                let ws = self.mcp_service_opt("Workspace");
                let tr = ws.and_then(|w| self.game.doc.find_child(w, "Terrain"));
                Ok(ToolResult::json(&json!({
                    "has_terrain": tr.is_some(),
                    "WaterTransparency": tr.and_then(|t| self.game.doc.prop(t, "WaterTransparency")).map(|v| format!("{v:?}")),
                    "WaterReflectance": tr.and_then(|t| self.game.doc.prop(t, "WaterReflectance")).map(|v| format!("{v:?}")),
                    "WaterWaveSize": tr.and_then(|t| self.game.doc.prop(t, "WaterWaveSize")).map(|v| format!("{v:?}")),
                    "WaterWaveSpeed": tr.and_then(|t| self.game.doc.prop(t, "WaterWaveSpeed")).map(|v| format!("{v:?}")),
                    "Decoration": tr.and_then(|t| self.game.doc.prop(t, "Decoration")).map(|v| format!("{v:?}")),
                })).into())
            }
            "terrain_set_water_color" => {
                self.mcp_writable_extra()?;
                let ws = self.mcp_service("Workspace");
                let tr = self.game.doc.find_child(ws, "Terrain").ok_or("Workspace.Terrain not found")?;
                let c = color3_arg(a, "color").ok_or("missing \"color\"")?;
                self.game.doc.set_props("Terrain WaterColor", vec![(tr, ustr("WaterColor"), Variant::Color3(c))], None);
                Ok(ToolResult::json(&json!({ "ok": true })).into())
            }
            "terrain_set_water_wave" => {
                self.mcp_writable_extra()?;
                let ws = self.mcp_service("Workspace");
                let tr = self.game.doc.find_child(ws, "Terrain").ok_or("Workspace.Terrain not found")?;
                let mut edits = Vec::new();
                if let Some(sz) = num(a, "size") {
                    edits.push((tr, ustr("WaterWaveSize"), Variant::Float32((sz as f32).clamp(0.0, 1.0))));
                }
                if let Some(sp) = num(a, "speed") {
                    edits.push((tr, ustr("WaterWaveSpeed"), Variant::Float32((sp as f32).clamp(0.0, 100.0))));
                }
                self.game.doc.set_props("Terrain WaterWave", edits, None);
                Ok(ToolResult::json(&json!({ "ok": true })).into())
            }
            "terrain_set_water_transparency" => {
                self.mcp_writable_extra()?;
                let ws = self.mcp_service("Workspace");
                let tr = self.game.doc.find_child(ws, "Terrain").ok_or("Workspace.Terrain not found")?;
                let mut edits = Vec::new();
                if let Some(v) = num(a, "transparency") {
                    edits.push((tr, ustr("WaterTransparency"), Variant::Float32((v as f32).clamp(0.0, 1.0))));
                }
                if let Some(v) = num(a, "reflectance") {
                    edits.push((tr, ustr("WaterReflectance"), Variant::Float32((v as f32).clamp(0.0, 1.0))));
                }
                self.game.doc.set_props("Terrain Water", edits, None);
                Ok(ToolResult::json(&json!({ "ok": true })).into())
            }
            "terrain_set_decoration" => {
                self.mcp_writable_extra()?;
                let ws = self.mcp_service("Workspace");
                let tr = self.game.doc.find_child(ws, "Terrain").ok_or("Workspace.Terrain not found")?;
                let on = flag(a, "enabled", true);
                self.game.doc.set_props("Terrain Decoration", vec![(tr, ustr("Decoration"), Variant::Bool(on))], None);
                Ok(ToolResult::json(&json!({ "Decoration": on })).into())
            }
            "create_hud_template" => {
                self.mcp_writable_extra()?;
                let sg = self.mcp_service("StarterGui");
                let name = s(a, "name").unwrap_or("MainHUD");
                let title = s(a, "title").unwrap_or("RuStudio Game");
                let gui = self.game.doc.insert(sg, InstanceBuilder::new("ScreenGui").with_name(name));
                let bar = self.game.doc.insert(gui, InstanceBuilder::new("Frame").with_name("TopBar"));
                let _ = self.game.doc.insert(bar, InstanceBuilder::new("UICorner").with_name("UICorner"));
                let _ = self.game.doc.insert(bar, InstanceBuilder::new("UIStroke").with_name("UIStroke"));
                let _ = self.game.doc.insert(bar, InstanceBuilder::new("TextLabel").with_name("Title").with_property("Text", Variant::String(title.to_string())));
                Ok(ToolResult::json(&json!({ "path": tree::path(&self.game.doc, gui) })).into())
            }
            _ => Err(format!("Unknown tool {tool}")),
        }
    }

    fn mcp_writable_extra(&self) -> R<()> {
        if self.game.play.is_some() || self.game.is_starting_play() {
            return Err("Play is running: call stop first before editing the DataModel.".into());
        }
        Ok(())
    }

    fn set_live_fov(&mut self, fov: f32) {
        let f = fov.clamp(1.0, 120.0);
        self.game.cam.fov_deg = f;
        self.plugin_ui.sync_camera_fov(f);
        if let Some(ws) = self.game.doc.workspace() {
            let cam_r = match self.game.doc.prop(ws, "CurrentCamera") {
                Some(Variant::Ref(r)) if r.is_some() => Some(r),
                _ => self.game.doc.find_child(ws, "Camera"),
            };
            if let Some(c) = cam_r {
                self.game.doc.set_props("Camera.FieldOfView", vec![(c, ustr("FieldOfView"), Variant::Float32(f))], None);
            }
        }
    }

    fn find_keyframe_near(&self, clip_r: Ref, t: f32) -> R<Ref> {
        self.game
            .doc
            .dom
            .get_by_ref(clip_r)
            .and_then(|c| {
                c.children().iter().copied().find(|&kr| {
                    self.game.doc.dom.get_by_ref(kr).is_some_and(|ki| {
                        ki.class.as_str() == "Keyframe"
                            && match self.game.doc.prop(kr, "Time") {
                                Some(Variant::Float32(kt)) => (kt - t).abs() < 0.005,
                                Some(Variant::Float64(kt)) => (kt as f32 - t).abs() < 0.005,
                                _ => false,
                            }
                    })
                })
            })
            .ok_or_else(|| format!("No Keyframe found near time {t}"))
    }

    fn mcp_resolve_paths_arg(&self, a: &J, key: &str) -> R<Vec<Ref>> {
        let arr = a.get(key).and_then(|v| v.as_array()).ok_or_else(|| format!("missing \"{key}\" array"))?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let p = item.as_str().ok_or_else(|| format!("each item in \"{key}\" must be a string path"))?;
            out.push(tree::resolve(&self.game.doc, p)?);
        }
        Ok(out)
    }

    fn part_xform(&self, r: Ref) -> Xform {
        match self.game.doc.prop(r, "CFrame") {
            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
            _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
        }
    }

    fn collect_baseparts(&self, root: Ref, recursive: bool) -> Vec<Ref> {
        let mut out = Vec::new();
        if self.game.doc.dom.get_by_ref(root).is_some_and(|i| rustudio_core::doc::is_a(i.class.as_str(), "BasePart")) {
            out.push(root);
        }
        if recursive {
            for i in self.game.doc.dom.descendants_of(root) {
                if rustudio_core::doc::is_a(i.class.as_str(), "BasePart") {
                    out.push(i.referent());
                }
            }
        }
        out
    }

    fn subtree_aabb(&self, root: Ref) -> Option<(Vec3, Vec3)> {
        let parts = self.collect_baseparts(root, true);
        if parts.is_empty() {
            return None;
        }
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        for p in parts {
            let xf = self.part_xform(p);
            let sz = match self.game.doc.prop(p, "Size") {
                Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
                _ => Vec3::splat(2.0),
            };
            let half = sz * 0.5;
            min = min.min(xf.pos - half);
            max = max.max(xf.pos + half);
        }
        Some((min, max))
    }

    fn json_to_simple_variant(&self, v: &J) -> R<Variant> {
        match v {
            J::Bool(b) => Ok(Variant::Bool(*b)),
            J::Number(n) => Ok(Variant::Float32(n.as_f64().unwrap_or(0.0) as f32)),
            J::String(s) => Ok(Variant::String(s.clone())),
            J::Array(arr) if arr.len() == 3 => {
                let x = arr[0].as_f64().unwrap_or(0.0) as f32;
                let y = arr[1].as_f64().unwrap_or(0.0) as f32;
                let z = arr[2].as_f64().unwrap_or(0.0) as f32;
                Ok(Variant::Vector3(Vector3::new(x, y, z)))
            }
            _ => Err(format!("Unsupported simple value: {v}")),
        }
    }

    fn mcp_create_typed(&mut self, cls: &str, a: &J) -> R<ToolResult> {
        let parent = self.mcp_parent_or_workspace(a)?;
        let name = s(a, "name").unwrap_or(cls);
        let mut b = InstanceBuilder::new(cls).with_name(name);
        if rustudio_core::doc::is_a(cls, "BasePart") {
            b = b.with_property("Anchored", Variant::Bool(true));
        }
        let r = self.game.doc.insert(parent, b);
        if let Some(props) = a.get("properties").and_then(|v| v.as_object()) {
            let mut edits = Vec::new();
            for (k, v) in props {
                if k == "Color" {
                    if let Some(c) = color3_arg(&json!({"c": v}), "c") {
                        edits.push((r, ustr("Color"), Variant::Color3(c)));
                    }
                } else if k == "Material" {
                    if let Some(m) = v.as_str().and_then(material_enum) {
                        edits.push((r, ustr("Material"), Variant::Enum(Enum::from_u32(m))));
                    }
                } else if k == "Position" {
                    if let Some(pos) = vec3_arg(&json!({"p": v}), "p") {
                        edits.push((r, ustr("CFrame"), xform_pos_rot(pos, [0.0, 0.0, 0.0])));
                    }
                } else if let Ok(var) = self.json_to_simple_variant(v) {
                    edits.push((r, ustr(k), var));
                }
            }
            if !edits.is_empty() {
                self.game.doc.set_props(&format!("Create {cls}"), edits, None);
            }
        }
        Ok(ToolResult::json(&json!({ "path": tree::path(&self.game.doc, r), "class": cls })))
    }

    fn mcp_apply_material(&mut self, a: &J, mat_name: &str) -> R<ToolResult> {
        let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
        let rec = flag(a, "recursive", true);
        let m = material_enum(mat_name).ok_or_else(|| format!("Unknown Material \"{mat_name}\""))?;
        let parts = self.collect_baseparts(r, rec);
        let edits: Vec<_> = parts.iter().map(|&p| (p, ustr("Material"), Variant::Enum(Enum::from_u32(m)))).collect();
        self.game.doc.set_props(&format!("Apply Material {mat_name}"), edits, None);
        Ok(ToolResult::json(&json!({ "material": mat_name, "parts_updated": parts.len() })))
    }

    fn mcp_apply_named_color(&mut self, a: &J, rgb: [u8; 3]) -> R<ToolResult> {
        let r = tree::resolve(&self.game.doc, req(a, "path")?)?;
        let rec = flag(a, "recursive", true);
        let col = Color3::new(rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0);
        let parts = self.collect_baseparts(r, rec);
        let edits: Vec<_> = parts.iter().map(|&p| (p, ustr("Color"), Variant::Color3(col))).collect();
        self.game.doc.set_props("Paint Color", edits, None);
        Ok(ToolResult::json(&json!({ "rgb": rgb, "parts_updated": parts.len() })))
    }

    fn mcp_get_experience_settings(&self) -> J {
        let hs = self.mcp_service_opt("HttpService");
        let sss = self.mcp_service_opt("ServerScriptService");
        let ws = self.mcp_service_opt("Workspace");
        let sp = self.mcp_service_opt("StarterPlayer");
        let pl = self.mcp_service_opt("Players");
        let loc = self.mcp_service_opt("LocalizationService");
        let prop_bool = |r: Option<Ref>, k: &str, def: bool| match r.and_then(|x| self.game.doc.prop(x, k)) {
            Some(Variant::Bool(b)) => b,
            _ => def,
        };
        let prop_f32 = |r: Option<Ref>, k: &str, def: f32| match r.and_then(|x| self.game.doc.prop(x, k)) {
            Some(Variant::Float32(f)) => f,
            Some(Variant::Float64(f)) => f as f32,
            _ => def,
        };
        json!({
            "http_enabled": prop_bool(hs, "HttpEnabled", false),
            "loadstring_enabled": prop_bool(sss, "LoadStringEnabled", false),
            "third_party_sales": prop_bool(ws, "AllowThirdPartySales", false),
            "streaming_enabled": prop_bool(ws, "StreamingEnabled", false),
            "gravity": prop_f32(ws, "Gravity", 196.2),
            "fallen_parts_destroy_height": prop_f32(ws, "FallenPartsDestroyHeight", -500.0),
            "walk_speed": prop_f32(sp, "CharacterWalkSpeed", 16.0),
            "jump_power": prop_f32(sp, "CharacterJumpPower", 50.0),
            "jump_height": prop_f32(sp, "CharacterJumpHeight", 7.2),
            "use_jump_power": prop_bool(sp, "CharacterUseJumpPower", true),
            "auto_jump": prop_bool(sp, "AutoJumpEnabled", true),
            "max_slope": prop_f32(sp, "CharacterMaxSlopeAngle", 89.0),
            "char_auto_loads": prop_bool(pl, "CharacterAutoLoads", true),
            "respawn_time": prop_f32(pl, "RespawnTime", 5.0),
            "auto_text_capture": prop_bool(loc, "IsTextScraperRunning", false),
            "events": self.mcp_list_experience_events(),
        })
    }

    fn mcp_set_experience_settings(&mut self, a: &J) -> J {
        if let Some(b) = a.get("http_enabled").and_then(|v| v.as_bool()) {
            let hs = self.mcp_service("HttpService");
            self.game.doc.set_props("HttpService.HttpEnabled", vec![(hs, ustr("HttpEnabled"), Variant::Bool(b))], None);
        }
        if let Some(b) = a.get("loadstring_enabled").and_then(|v| v.as_bool()) {
            let sss = self.mcp_service("ServerScriptService");
            self.game.doc.set_props("ServerScriptService.LoadStringEnabled", vec![(sss, ustr("LoadStringEnabled"), Variant::Bool(b))], None);
        }
        if let Some(b) = a.get("third_party_sales").and_then(|v| v.as_bool()) {
            let ws = self.mcp_service("Workspace");
            self.game.doc.set_props("Workspace.AllowThirdPartySales", vec![(ws, ustr("AllowThirdPartySales"), Variant::Bool(b))], None);
        }
        if let Some(b) = a.get("streaming_enabled").and_then(|v| v.as_bool()) {
            let ws = self.mcp_service("Workspace");
            self.game.doc.set_props("Workspace.StreamingEnabled", vec![(ws, ustr("StreamingEnabled"), Variant::Bool(b))], None);
        }
        if let Some(v) = num(a, "gravity") {
            let ws = self.mcp_service("Workspace");
            self.game.doc.set_props("Workspace.Gravity", vec![(ws, ustr("Gravity"), Variant::Float32(v as f32))], None);
        }
        if let Some(v) = num(a, "fallen_parts_y") {
            let ws = self.mcp_service("Workspace");
            self.game.doc.set_props("Workspace.FallenPartsDestroyHeight", vec![(ws, ustr("FallenPartsDestroyHeight"), Variant::Float32(v as f32))], None);
        }
        if let Some(v) = num(a, "walk_speed") {
            let sp = self.mcp_service("StarterPlayer");
            self.game.doc.set_props("StarterPlayer.CharacterWalkSpeed", vec![(sp, ustr("CharacterWalkSpeed"), Variant::Float32(v as f32))], None);
        }
        if let Some(v) = num(a, "jump_power") {
            let sp = self.mcp_service("StarterPlayer");
            self.game.doc.set_props("StarterPlayer.CharacterJumpPower", vec![(sp, ustr("CharacterJumpPower"), Variant::Float32(v as f32))], None);
        }
        if let Some(v) = num(a, "jump_height") {
            let sp = self.mcp_service("StarterPlayer");
            self.game.doc.set_props("StarterPlayer.CharacterJumpHeight", vec![(sp, ustr("CharacterJumpHeight"), Variant::Float32(v as f32))], None);
        }
        if let Some(b) = a.get("use_jump_power").and_then(|v| v.as_bool()) {
            let sp = self.mcp_service("StarterPlayer");
            self.game.doc.set_props("StarterPlayer.CharacterUseJumpPower", vec![(sp, ustr("CharacterUseJumpPower"), Variant::Bool(b))], None);
        }
        if let Some(b) = a.get("auto_jump").and_then(|v| v.as_bool()) {
            let sp = self.mcp_service("StarterPlayer");
            self.game.doc.set_props("StarterPlayer.AutoJumpEnabled", vec![(sp, ustr("AutoJumpEnabled"), Variant::Bool(b))], None);
        }
        if let Some(v) = num(a, "max_slope") {
            let sp = self.mcp_service("StarterPlayer");
            self.game.doc.set_props("StarterPlayer.CharacterMaxSlopeAngle", vec![(sp, ustr("CharacterMaxSlopeAngle"), Variant::Float32(v as f32))], None);
        }
        if let Some(v) = num(a, "avatar_type") {
            let sp = self.mcp_service("StarterPlayer");
            self.game.doc.set_props("StarterPlayer.GameSettingsAvatar", vec![(sp, ustr("GameSettingsAvatar"), Variant::Enum(Enum::from_u32((v as u32).min(2))))], None);
        }
        if let Some(b) = a.get("char_auto_loads").and_then(|v| v.as_bool()) {
            let pl = self.mcp_service("Players");
            self.game.doc.set_props("Players.CharacterAutoLoads", vec![(pl, ustr("CharacterAutoLoads"), Variant::Bool(b))], None);
        }
        if let Some(v) = num(a, "respawn_time") {
            let pl = self.mcp_service("Players");
            self.game.doc.set_props("Players.RespawnTime", vec![(pl, ustr("RespawnTime"), Variant::Float32(v as f32))], None);
        }
        if let Some(b) = a.get("auto_text_capture").and_then(|v| v.as_bool()) {
            let loc = self.mcp_service("LocalizationService");
            self.game.doc.set_props("LocalizationService.IsTextScraperRunning", vec![(loc, ustr("IsTextScraperRunning"), Variant::Bool(b))], None);
        }
        self.mcp_get_experience_settings()
    }

    fn mcp_list_experience_events(&self) -> J {
        let Some(rs) = self.mcp_service_opt("ReplicatedStorage") else {
            return json!([]);
        };
        let Some(folder) = self.game.doc.find_child(rs, "ExperienceEvents") else {
            return json!([]);
        };
        let list: Vec<J> = self.game.doc.dom.get_by_ref(folder).map(|f| {
            f.children().iter().filter_map(|&c| {
                let i = self.game.doc.dom.get_by_ref(c)?;
                let mut map = serde_json::Map::new();
                map.insert("title".into(), json!(i.name));
                map.insert("path".into(), json!(tree::path(&self.game.doc, c)));
                if let Some(Variant::Attributes(at)) = self.game.doc.prop(c, "Attributes") {
                    for (k, v) in at.iter() {
                        match v {
                            Variant::String(sv) => { map.insert(k.clone(), json!(sv)); }
                            Variant::Bool(bv) => { map.insert(k.clone(), json!(bv)); }
                            _ => {}
                        }
                    }
                }
                Some(J::Object(map))
            }).collect()
        }).unwrap_or_default();
        J::Array(list)
    }

    fn mcp_upsert_experience_event(&mut self, a: &J) -> R<J> {
        let title = req(a, "title")?.trim().to_string();
        let rs = self.mcp_service("ReplicatedStorage");
        let folder = self.game.doc.find_child(rs, "ExperienceEvents").unwrap_or_else(|| {
            self.game.doc.insert(rs, InstanceBuilder::new("Folder").with_name("ExperienceEvents"))
        });
        let ev = self.game.doc.find_child(folder, &title).unwrap_or_else(|| {
            self.game.doc.insert(folder, InstanceBuilder::new("Configuration").with_name(&title))
        });
        let mut attrs = match self.game.doc.prop(ev, "Attributes") {
            Some(Variant::Attributes(at)) => at.clone(),
            _ => Attributes::new(),
        };
        attrs.insert("Title".into(), Variant::String(title.clone()));
        if let Some(v) = s(a, "subtitle") { attrs.insert("Subtitle".into(), Variant::String(v.to_string())); }
        if let Some(v) = s(a, "description") { attrs.insert("Description".into(), Variant::String(v.to_string())); }
        if let Some(v) = s(a, "category") { attrs.insert("Category".into(), Variant::String(v.to_string())); }
        if let Some(v) = s(a, "start_utc") { attrs.insert("StartUtc".into(), Variant::String(v.to_string())); }
        if let Some(v) = s(a, "end_utc") { attrs.insert("EndUtc".into(), Variant::String(v.to_string())); }
        if let Some(b) = a.get("published").and_then(|v| v.as_bool()) { attrs.insert("Published".into(), Variant::Bool(b)); }
        self.game.doc.set_props("Upsert Experience Event", vec![(ev, ustr("Attributes"), Variant::Attributes(attrs))], None);
        Ok(json!({ "title": title, "path": tree::path(&self.game.doc, ev) }))
    }

    fn mcp_get_lighting(&self) -> J {
        let l = self.mcp_service_opt("Lighting");
        let f = |k: &str, def: f32| match l.and_then(|r| self.game.doc.prop(r, k)) {
            Some(Variant::Float32(v)) => v,
            Some(Variant::Float64(v)) => v as f32,
            _ => def,
        };
        json!({
            "ClockTime": f("ClockTime", 14.0),
            "Brightness": f("Brightness", 2.0),
            "FogStart": f("FogStart", 0.0),
            "FogEnd": f("FogEnd", 100000.0),
            "ShadowSoftness": f("ShadowSoftness", 0.2),
            "ExposureCompensation": f("ExposureCompensation", 0.0),
        })
    }

    fn mcp_set_lighting(&mut self, a: &J) -> J {
        let l = self.mcp_service("Lighting");
        let mut edits = Vec::new();
        if let Some(v) = num(a, "clock_time") { edits.push((l, ustr("ClockTime"), Variant::Float32(v as f32))); }
        if let Some(v) = num(a, "brightness") { edits.push((l, ustr("Brightness"), Variant::Float32(v as f32))); }
        if let Some(c) = color3_arg(a, "ambient") { edits.push((l, ustr("Ambient"), Variant::Color3(c))); }
        if let Some(c) = color3_arg(a, "outdoor_ambient") { edits.push((l, ustr("OutdoorAmbient"), Variant::Color3(c))); }
        if let Some(v) = num(a, "fog_start") { edits.push((l, ustr("FogStart"), Variant::Float32(v as f32))); }
        if let Some(v) = num(a, "fog_end") { edits.push((l, ustr("FogEnd"), Variant::Float32(v as f32))); }
        if let Some(c) = color3_arg(a, "fog_color") { edits.push((l, ustr("FogColor"), Variant::Color3(c))); }
        if let Some(b) = a.get("global_shadows").and_then(|v| v.as_bool()) { edits.push((l, ustr("GlobalShadows"), Variant::Bool(b))); }
        if let Some(v) = num(a, "shadow_softness") { edits.push((l, ustr("ShadowSoftness"), Variant::Float32(v as f32))); }
        if let Some(v) = num(a, "exposure") { edits.push((l, ustr("ExposureCompensation"), Variant::Float32(v as f32))); }
        if !edits.is_empty() {
            self.game.doc.set_props("Set Lighting", edits, None);
        }
        self.mcp_get_lighting()
    }

    fn mcp_build_rig_r6(&mut self, a: &J) -> R<J> {
        let parent = self.mcp_parent_or_workspace(a)?;
        let name = s(a, "name").unwrap_or("RigR6");
        let base = Vec3::from(vec3_arg(a, "position").unwrap_or([0.0, 3.0, 0.0]));
        let model = self.game.doc.insert(parent, InstanceBuilder::new("Model").with_name(name));
        let _ = self.game.doc.insert(model, InstanceBuilder::new("Humanoid").with_name("Humanoid"));
        let _ = self.game.doc.insert(model, InstanceBuilder::new("Folder").with_name("AnimSaves"));

        let mut mk_part = |pname: &str, sz: [f32; 3], off: [f32; 3], col: [f32; 3], anc: bool, tr: f32| -> Ref {
            self.game.doc.insert(
                model,
                InstanceBuilder::new("Part")
                    .with_name(pname)
                    .with_property("Size", Variant::Vector3(Vector3::new(sz[0], sz[1], sz[2])))
                    .with_property("CFrame", xform_pos_rot([base.x + off[0], base.y + off[1], base.z + off[2]], [0.0, 0.0, 0.0]))
                    .with_property("Color", Variant::Color3(Color3::new(col[0], col[1], col[2])))
                    .with_property("Anchored", Variant::Bool(anc))
                    .with_property("Transparency", Variant::Float32(tr)),
            )
        };
        let hrp = mk_part("HumanoidRootPart", [2.0, 2.0, 1.0], [0.0, 0.0, 0.0], [0.6, 0.6, 0.6], true, 1.0);
        let torso = mk_part("Torso", [2.0, 2.0, 1.0], [0.0, 0.0, 0.0], [0.15, 0.45, 0.85], false, 0.0);
        let head = mk_part("Head", [1.2, 1.2, 1.2], [0.0, 1.6, 0.0], [0.95, 0.82, 0.55], false, 0.0);
        let l_arm = mk_part("Left Arm", [1.0, 2.0, 1.0], [-1.5, 0.0, 0.0], [0.95, 0.82, 0.55], false, 0.0);
        let r_arm = mk_part("Right Arm", [1.0, 2.0, 1.0], [1.5, 0.0, 0.0], [0.95, 0.82, 0.55], false, 0.0);
        let l_leg = mk_part("Left Leg", [1.0, 2.0, 1.0], [-0.5, -2.0, 0.0], [0.2, 0.65, 0.35], false, 0.0);
        let r_leg = mk_part("Right Leg", [1.0, 2.0, 1.0], [0.5, -2.0, 0.0], [0.2, 0.65, 0.35], false, 0.0);
        self.game.doc.set_props("Rig PrimaryPart", vec![(model, ustr("PrimaryPart"), Variant::Ref(hrp))], None);

        let joints = [
            (hrp, hrp, torso, "RootJoint", [0.0, 0.0, 0.0], [0.0, 0.0, 0.0]),
            (torso, torso, head, "Neck", [0.0, 1.0, 0.0], [0.0, -0.6, 0.0]),
            (torso, torso, l_arm, "Left Shoulder", [-1.0, 0.5, 0.0], [0.5, 0.5, 0.0]),
            (torso, torso, r_arm, "Right Shoulder", [1.0, 0.5, 0.0], [-0.5, 0.5, 0.0]),
            (torso, torso, l_leg, "Left Hip", [-0.5, -1.0, 0.0], [0.0, 1.0, 0.0]),
            (torso, torso, r_leg, "Right Hip", [0.5, -1.0, 0.0], [0.0, 1.0, 0.0]),
        ];
        for (par, p0, p1, mname, c0, c1) in joints {
            let _ = self.game.doc.insert(
                par,
                InstanceBuilder::new("Motor6D")
                    .with_name(mname)
                    .with_property("Part0", Variant::Ref(p0))
                    .with_property("Part1", Variant::Ref(p1))
                    .with_property("C0", xform_pos_rot(c0, [0.0, 0.0, 0.0]))
                    .with_property("C1", xform_pos_rot(c1, [0.0, 0.0, 0.0])),
            );
        }
        Ok(json!({ "path": tree::path(&self.game.doc, model), "rig_type": "R6", "joints": 6 }))
    }

    fn mcp_build_rig_r15(&mut self, a: &J) -> R<J> {
        let parent = self.mcp_parent_or_workspace(a)?;
        let name = s(a, "name").unwrap_or("RigR15");
        let base = Vec3::from(vec3_arg(a, "position").unwrap_or([0.0, 3.0, 0.0]));
        let model = self.game.doc.insert(parent, InstanceBuilder::new("Model").with_name(name));
        let _ = self.game.doc.insert(model, InstanceBuilder::new("Humanoid").with_name("Humanoid"));
        let _ = self.game.doc.insert(model, InstanceBuilder::new("Folder").with_name("AnimSaves"));

        let mut mk_part = |pname: &str, sz: [f32; 3], off: [f32; 3], col: [f32; 3], anc: bool, tr: f32| -> Ref {
            self.game.doc.insert(
                model,
                InstanceBuilder::new("Part")
                    .with_name(pname)
                    .with_property("Size", Variant::Vector3(Vector3::new(sz[0], sz[1], sz[2])))
                    .with_property("CFrame", xform_pos_rot([base.x + off[0], base.y + off[1], base.z + off[2]], [0.0, 0.0, 0.0]))
                    .with_property("Color", Variant::Color3(Color3::new(col[0], col[1], col[2])))
                    .with_property("Anchored", Variant::Bool(anc))
                    .with_property("Transparency", Variant::Float32(tr)),
            )
        };
        let skin = [0.95, 0.82, 0.55];
        let shirt = [0.2, 0.48, 0.88];
        let pants = [0.22, 0.30, 0.42];
        let hrp = mk_part("HumanoidRootPart", [2.0, 2.0, 1.0], [0.0, 0.0, 0.0], [0.6, 0.6, 0.6], true, 1.0);
        let lt = mk_part("LowerTorso", [1.9, 0.65, 1.0], [0.0, -0.35, 0.0], pants, false, 0.0);
        let ut = mk_part("UpperTorso", [2.0, 1.4, 1.0], [0.0, 0.65, 0.0], shirt, false, 0.0);
        let head = mk_part("Head", [1.2, 1.2, 1.2], [0.0, 1.95, 0.0], skin, false, 0.0);
        let lua = mk_part("LeftUpperArm", [0.9, 1.0, 0.9], [-1.45, 0.85, 0.0], shirt, false, 0.0);
        let lla = mk_part("LeftLowerArm", [0.85, 0.85, 0.85], [-1.45, -0.05, 0.0], skin, false, 0.0);
        let lh = mk_part("LeftHand", [0.8, 0.35, 0.8], [-1.45, -0.65, 0.0], skin, false, 0.0);
        let rua = mk_part("RightUpperArm", [0.9, 1.0, 0.9], [1.45, 0.85, 0.0], shirt, false, 0.0);
        let rla = mk_part("RightLowerArm", [0.85, 0.85, 0.85], [1.45, -0.05, 0.0], skin, false, 0.0);
        let rh = mk_part("RightHand", [0.8, 0.35, 0.8], [1.45, -0.65, 0.0], skin, false, 0.0);
        let lul = mk_part("LeftUpperLeg", [0.95, 1.1, 0.95], [-0.5, -1.2, 0.0], pants, false, 0.0);
        let lll = mk_part("LeftLowerLeg", [0.9, 1.0, 0.9], [-0.5, -2.2, 0.0], pants, false, 0.0);
        let lf = mk_part("LeftFoot", [0.9, 0.35, 1.0], [-0.5, -2.85, 0.0], [0.15, 0.15, 0.18], false, 0.0);
        let rul = mk_part("RightUpperLeg", [0.95, 1.1, 0.95], [0.5, -1.2, 0.0], pants, false, 0.0);
        let rll = mk_part("RightLowerLeg", [0.9, 1.0, 0.9], [0.5, -2.2, 0.0], pants, false, 0.0);
        let rf = mk_part("RightFoot", [0.9, 0.35, 1.0], [0.5, -2.85, 0.0], [0.15, 0.15, 0.18], false, 0.0);
        self.game.doc.set_props("RigR15 PrimaryPart", vec![(model, ustr("PrimaryPart"), Variant::Ref(hrp))], None);

        let joints = [
            (lt, hrp, lt, "Root", [0.0, -0.35, 0.0], [0.0, 0.0, 0.0]),
            (ut, lt, ut, "Waist", [0.0, 0.32, 0.0], [0.0, -0.68, 0.0]),
            (head, ut, head, "Neck", [0.0, 0.7, 0.0], [0.0, -0.6, 0.0]),
            (lua, ut, lua, "LeftShoulder", [-1.0, 0.45, 0.0], [0.45, 0.35, 0.0]),
            (lla, lua, lla, "LeftElbow", [0.0, -0.5, 0.0], [0.0, 0.42, 0.0]),
            (lh, lla, lh, "LeftWrist", [0.0, -0.42, 0.0], [0.0, 0.17, 0.0]),
            (rua, ut, rua, "RightShoulder", [1.0, 0.45, 0.0], [-0.45, 0.35, 0.0]),
            (rla, rua, rla, "RightElbow", [0.0, -0.5, 0.0], [0.0, 0.42, 0.0]),
            (rh, rla, rh, "RightWrist", [0.0, -0.42, 0.0], [0.0, 0.17, 0.0]),
            (lul, lt, lul, "LeftHip", [-0.5, -0.32, 0.0], [0.0, 0.55, 0.0]),
            (lll, lul, lll, "LeftKnee", [0.0, -0.55, 0.0], [0.0, 0.5, 0.0]),
            (lf, lll, lf, "LeftAnkle", [0.0, -0.5, 0.0], [0.0, 0.17, 0.0]),
            (rul, lt, rul, "RightHip", [0.5, -0.32, 0.0], [0.0, 0.55, 0.0]),
            (rll, rul, rll, "RightKnee", [0.0, -0.55, 0.0], [0.0, 0.5, 0.0]),
            (rf, rll, rf, "RightAnkle", [0.0, -0.5, 0.0], [0.0, 0.17, 0.0]),
        ];
        for (par, p0, p1, mname, c0, c1) in joints {
            let _ = self.game.doc.insert(
                par,
                InstanceBuilder::new("Motor6D")
                    .with_name(mname)
                    .with_property("Part0", Variant::Ref(p0))
                    .with_property("Part1", Variant::Ref(p1))
                    .with_property("C0", xform_pos_rot(c0, [0.0, 0.0, 0.0]))
                    .with_property("C1", xform_pos_rot(c1, [0.0, 0.0, 0.0])),
            );
        }
        Ok(json!({ "path": tree::path(&self.game.doc, model), "rig_type": "R15", "joints": 15 }))
    }

    fn mcp_anim_apply_pose_preset(&mut self, tool: &str, a: &J) -> R<Step> {
        let rig_r = self.mcp_resolve_anim_rig(a)?;
        let clip_r = self.mcp_resolve_anim_clip(a)?;
        let t = self.mcp_anim_time_arg(a);
        // Pose presets supply both R6 and R15 joint names; RuANIMATOR maps matching joints cleanly.
        let preset: &[(&str, [f32; 3], [f32; 3])] = match tool {
            "anim_pose_tpose" => &[
                ("Left Arm", [0.0, 0.0, 0.0], [0.0, 0.0, 90.0]),
                ("Right Arm", [0.0, 0.0, 0.0], [0.0, 0.0, -90.0]),
                ("LeftUpperArm", [0.0, 0.0, 0.0], [0.0, 0.0, 90.0]),
                ("RightUpperArm", [0.0, 0.0, 0.0], [0.0, 0.0, -90.0]),
            ],
            "anim_pose_apose" => &[
                ("Left Arm", [0.0, 0.0, 0.0], [0.0, 0.0, 35.0]),
                ("Right Arm", [0.0, 0.0, 0.0], [0.0, 0.0, -35.0]),
                ("LeftUpperArm", [0.0, 0.0, 0.0], [0.0, 0.0, 35.0]),
                ("RightUpperArm", [0.0, 0.0, 0.0], [0.0, 0.0, -35.0]),
            ],
            "anim_pose_walk_contact_l" => &[
                ("Left Leg", [0.0, 0.0, 0.0], [30.0, 0.0, 0.0]),
                ("Right Leg", [0.0, 0.0, 0.0], [-25.0, 0.0, 0.0]),
                ("Left Arm", [0.0, 0.0, 0.0], [-22.0, 0.0, 0.0]),
                ("Right Arm", [0.0, 0.0, 0.0], [25.0, 0.0, 0.0]),
                ("LeftUpperLeg", [0.0, 0.0, 0.0], [30.0, 0.0, 0.0]),
                ("RightUpperLeg", [0.0, 0.0, 0.0], [-25.0, 0.0, 0.0]),
                ("LeftUpperArm", [0.0, 0.0, 0.0], [-22.0, 0.0, 0.0]),
                ("RightUpperArm", [0.0, 0.0, 0.0], [25.0, 0.0, 0.0]),
            ],
            "anim_pose_walk_contact_r" => &[
                ("Right Leg", [0.0, 0.0, 0.0], [30.0, 0.0, 0.0]),
                ("Left Leg", [0.0, 0.0, 0.0], [-25.0, 0.0, 0.0]),
                ("Right Arm", [0.0, 0.0, 0.0], [-22.0, 0.0, 0.0]),
                ("Left Arm", [0.0, 0.0, 0.0], [25.0, 0.0, 0.0]),
                ("RightUpperLeg", [0.0, 0.0, 0.0], [30.0, 0.0, 0.0]),
                ("LeftUpperLeg", [0.0, 0.0, 0.0], [-25.0, 0.0, 0.0]),
                ("RightUpperArm", [0.0, 0.0, 0.0], [-22.0, 0.0, 0.0]),
                ("LeftUpperArm", [0.0, 0.0, 0.0], [25.0, 0.0, 0.0]),
            ],
            "anim_pose_run_stride_l" => &[
                ("Torso", [0.0, -0.1, 0.0], [-14.0, 8.0, 0.0]),
                ("Left Leg", [0.0, 0.0, 0.0], [52.0, 0.0, 0.0]),
                ("Right Leg", [0.0, 0.0, 0.0], [-45.0, 0.0, 0.0]),
                ("Left Arm", [0.0, 0.0, 0.0], [-45.0, 0.0, 0.0]),
                ("Right Arm", [0.0, 0.0, 0.0], [55.0, 0.0, 0.0]),
                ("UpperTorso", [0.0, 0.0, 0.0], [-14.0, 8.0, 0.0]),
                ("LeftUpperLeg", [0.0, 0.0, 0.0], [52.0, 0.0, 0.0]),
                ("RightUpperLeg", [0.0, 0.0, 0.0], [-45.0, 0.0, 0.0]),
            ],
            "anim_pose_run_stride_r" => &[
                ("Torso", [0.0, -0.1, 0.0], [-14.0, -8.0, 0.0]),
                ("Right Leg", [0.0, 0.0, 0.0], [52.0, 0.0, 0.0]),
                ("Left Leg", [0.0, 0.0, 0.0], [-45.0, 0.0, 0.0]),
                ("Right Arm", [0.0, 0.0, 0.0], [-45.0, 0.0, 0.0]),
                ("Left Arm", [0.0, 0.0, 0.0], [55.0, 0.0, 0.0]),
                ("UpperTorso", [0.0, 0.0, 0.0], [-14.0, -8.0, 0.0]),
                ("RightUpperLeg", [0.0, 0.0, 0.0], [52.0, 0.0, 0.0]),
                ("LeftUpperLeg", [0.0, 0.0, 0.0], [-45.0, 0.0, 0.0]),
            ],
            "anim_pose_wave" => &[
                ("Right Arm", [0.0, 0.0, 0.0], [145.0, 0.0, -25.0]),
                ("RightUpperArm", [0.0, 0.0, 0.0], [145.0, 0.0, -25.0]),
                ("RightLowerArm", [0.0, 0.0, 0.0], [20.0, 0.0, -15.0]),
                ("Head", [0.0, 0.0, 0.0], [0.0, 0.0, 10.0]),
            ],
            "anim_pose_cheer" => &[
                ("Left Arm", [0.0, 0.0, 0.0], [155.0, 0.0, 20.0]),
                ("Right Arm", [0.0, 0.0, 0.0], [155.0, 0.0, -20.0]),
                ("LeftUpperArm", [0.0, 0.0, 0.0], [155.0, 0.0, 20.0]),
                ("RightUpperArm", [0.0, 0.0, 0.0], [155.0, 0.0, -20.0]),
            ],
            "anim_pose_crouch" | "anim_pose_jump_land" => &[
                ("Torso", [0.0, -0.75, 0.0], [-18.0, 0.0, 0.0]),
                ("LowerTorso", [0.0, -0.75, 0.0], [-10.0, 0.0, 0.0]),
                ("Left Leg", [0.0, 0.3, 0.0], [45.0, 0.0, 0.0]),
                ("Right Leg", [0.0, 0.3, 0.0], [45.0, 0.0, 0.0]),
                ("LeftUpperLeg", [0.0, 0.0, 0.0], [55.0, 0.0, 0.0]),
                ("RightUpperLeg", [0.0, 0.0, 0.0], [55.0, 0.0, 0.0]),
                ("LeftLowerLeg", [0.0, 0.0, 0.0], [-75.0, 0.0, 0.0]),
                ("RightLowerLeg", [0.0, 0.0, 0.0], [-75.0, 0.0, 0.0]),
            ],
            "anim_pose_sit" => &[
                ("Torso", [0.0, -0.8, 0.0], [0.0, 0.0, 0.0]),
                ("Left Leg", [0.0, 0.0, 0.0], [88.0, 0.0, 0.0]),
                ("Right Leg", [0.0, 0.0, 0.0], [88.0, 0.0, 0.0]),
                ("LeftUpperLeg", [0.0, 0.0, 0.0], [88.0, 0.0, 0.0]),
                ("RightUpperLeg", [0.0, 0.0, 0.0], [88.0, 0.0, 0.0]),
                ("LeftLowerLeg", [0.0, 0.0, 0.0], [-85.0, 0.0, 0.0]),
                ("RightLowerLeg", [0.0, 0.0, 0.0], [-85.0, 0.0, 0.0]),
            ],
            "anim_pose_punch_strike" | "anim_pose_sword_slash" => &[
                ("Torso", [0.0, 0.0, 0.0], [-10.0, -32.0, 0.0]),
                ("Right Arm", [0.0, 0.0, 0.0], [92.0, 10.0, 0.0]),
                ("Left Arm", [0.0, 0.0, 0.0], [-25.0, 0.0, 15.0]),
                ("UpperTorso", [0.0, 0.0, 0.0], [-10.0, -32.0, 0.0]),
                ("RightUpperArm", [0.0, 0.0, 0.0], [92.0, 10.0, 0.0]),
            ],
            _ => &[
                ("Head", [0.0, 0.0, 0.0], [4.0, 0.0, 0.0]),
                ("Left Arm", [0.0, 0.0, 0.0], [8.0, 0.0, 6.0]),
                ("Right Arm", [0.0, 0.0, 0.0], [8.0, 0.0, -6.0]),
                ("LeftUpperArm", [0.0, 0.0, 0.0], [8.0, 0.0, 6.0]),
                ("RightUpperArm", [0.0, 0.0, 0.0], [8.0, 0.0, -6.0]),
            ],
        };
        let rig_joints: Vec<String> = self.mcp_anim_list_joints(rig_r)["joints"]
            .as_array()
            .map(|arr| arr.iter().filter_map(|x| x.get("part1").and_then(|v| v.as_str()).map(str::to_string)).collect())
            .unwrap_or_default();
        let poses: Vec<_> = preset
            .iter()
            .filter(|(j, _, _)| rig_joints.is_empty() || rig_joints.iter().any(|rj| rj == j))
            .map(|(j, pos, rot)| ((*j).to_string(), *pos, *rot, None, None, Some(1.0)))
            .collect();
        let res = self.mcp_anim_set_frame_poses(rig_r, clip_r, t, &poses)?;
        Ok(ToolResult::json(&json!({ "preset": tool, "result": res })).into())
    }

    fn mcp_scene_builder(&mut self, tool: &str, a: &J) -> R<Step> {
        let parent = self.mcp_parent_or_workspace(a)?;
        let pos = vec3_arg(a, "position").unwrap_or([0.0, 2.0, 0.0]);
        let sz = vec3_arg(a, "size").unwrap_or([8.0, 4.0, 8.0]);
        let col = color3_arg(a, "color").unwrap_or(Color3::new(0.64, 0.64, 0.66));
        let default_name = tool.strip_prefix("build_").unwrap_or(tool);
        let name = s(a, "name").unwrap_or(default_name);

        let mk_part = |doc: &mut rustudio_core::doc::Document, par: Ref, pname: &str, ppos: [f32; 3], psz: [f32; 3], pcol: Color3, mat: &str| -> Ref {
            let mut b = InstanceBuilder::new("Part")
                .with_name(pname)
                .with_property("Size", Variant::Vector3(Vector3::new(psz[0], psz[1], psz[2])))
                .with_property("CFrame", xform_pos_rot(ppos, [0.0, 0.0, 0.0]))
                .with_property("Color", Variant::Color3(pcol))
                .with_property("Anchored", Variant::Bool(true));
            if let Some(m) = material_enum(mat) {
                b = b.with_property("Material", Variant::Enum(Enum::from_u32(m)));
            }
            doc.insert(par, b)
        };

        let created = match tool {
            "build_baseplate" => mk_part(&mut self.game.doc, parent, name, [pos[0], -2.0, pos[2]], [512.0, 4.0, 512.0], Color3::new(0.39, 0.39, 0.41), "Plastic"),
            "build_wall" => mk_part(&mut self.game.doc, parent, name, pos, [sz[0].max(8.0), sz[1].max(10.0), sz[2].min(2.0).max(1.0)], col, "Concrete"),
            "build_floor" => mk_part(&mut self.game.doc, parent, name, pos, [sz[0].max(12.0), 1.0, sz[2].max(12.0)], col, "SmoothPlastic"),
            "build_ramp" => self.game.doc.insert(
                parent,
                InstanceBuilder::new("WedgePart")
                    .with_name(name)
                    .with_property("Size", Variant::Vector3(Vector3::new(sz[0], sz[1], sz[2])))
                    .with_property("CFrame", xform_pos_rot(pos, [0.0, 0.0, 0.0]))
                    .with_property("Color", Variant::Color3(col))
                    .with_property("Anchored", Variant::Bool(true)),
            ),
            "build_tree_classic" | "build_tree_pine" | "build_tree_palm" => {
                let m = self.game.doc.insert(parent, InstanceBuilder::new("Model").with_name(name));
                mk_part(&mut self.game.doc, m, "Trunk", [pos[0], pos[1] + 4.0, pos[2]], [2.0, 8.0, 2.0], Color3::new(0.45, 0.28, 0.14), "Wood");
                mk_part(&mut self.game.doc, m, "Canopy", [pos[0], pos[1] + 9.5, pos[2]], [8.0, 6.0, 8.0], Color3::new(0.18, 0.56, 0.22), "Grass");
                m
            }
            "build_lamp_post" => {
                let m = self.game.doc.insert(parent, InstanceBuilder::new("Model").with_name(name));
                mk_part(&mut self.game.doc, m, "Pole", [pos[0], pos[1] + 6.0, pos[2]], [0.6, 12.0, 0.6], Color3::new(0.2, 0.22, 0.25), "Metal");
                let bulb = mk_part(&mut self.game.doc, m, "Bulb", [pos[0], pos[1] + 12.4, pos[2]], [1.4, 1.4, 1.4], Color3::new(1.0, 0.92, 0.65), "Neon");
                let _ = self.game.doc.insert(bulb, InstanceBuilder::new("PointLight").with_name("Light").with_property("Range", Variant::Float32(32.0)));
                m
            }
            "build_campfire" => {
                let m = self.game.doc.insert(parent, InstanceBuilder::new("Model").with_name(name));
                mk_part(&mut self.game.doc, m, "Logs", pos, [3.0, 0.8, 3.0], Color3::new(0.35, 0.2, 0.1), "Wood");
                let ember = mk_part(&mut self.game.doc, m, "Embers", [pos[0], pos[1] + 0.5, pos[2]], [1.8, 0.5, 1.8], Color3::new(1.0, 0.4, 0.1), "Neon");
                let _ = self.game.doc.insert(ember, InstanceBuilder::new("Fire").with_name("Fire"));
                let _ = self.game.doc.insert(ember, InstanceBuilder::new("PointLight").with_name("Light").with_property("Range", Variant::Float32(28.0)));
                m
            }
            "build_house_basic" => {
                let m = self.game.doc.insert(parent, InstanceBuilder::new("Model").with_name(name));
                mk_part(&mut self.game.doc, m, "Floor", [pos[0], pos[1], pos[2]], [18.0, 1.0, 16.0], Color3::new(0.55, 0.38, 0.24), "WoodPlanks");
                mk_part(&mut self.game.doc, m, "BackWall", [pos[0], pos[1] + 5.5, pos[2] - 7.5], [18.0, 10.0, 1.0], Color3::new(0.9, 0.86, 0.76), "Plaster");
                mk_part(&mut self.game.doc, m, "LeftWall", [pos[0] - 8.5, pos[1] + 5.5, pos[2]], [1.0, 10.0, 14.0], Color3::new(0.9, 0.86, 0.76), "Plaster");
                mk_part(&mut self.game.doc, m, "RightWall", [pos[0] + 8.5, pos[1] + 5.5, pos[2]], [1.0, 10.0, 14.0], Color3::new(0.9, 0.86, 0.76), "Plaster");
                mk_part(&mut self.game.doc, m, "Roof", [pos[0], pos[1] + 11.0, pos[2]], [20.0, 1.2, 18.0], Color3::new(0.65, 0.22, 0.18), "RoofShingles");
                m
            }
            "build_stairs" => {
                let m = self.game.doc.insert(parent, InstanceBuilder::new("Model").with_name(name));
                for step in 0..8 {
                    let y = pos[1] + step as f32 * 0.8;
                    let z = pos[2] + step as f32 * 1.4;
                    mk_part(&mut self.game.doc, m, &format!("Step_{}", step + 1), [pos[0], y, z], [6.0, 0.8, 1.4], col, "Concrete");
                }
                m
            }
            "build_kill_brick" => {
                let p = mk_part(&mut self.game.doc, parent, name, pos, sz, Color3::new(0.95, 0.12, 0.12), "Neon");
                let _ = self.game.doc.insert(
                    p,
                    InstanceBuilder::new("Script").with_name("KillScript").with_property(
                        "Source",
                        Variant::String("script.Parent.Touched:Connect(function(hit)\n\tlocal hum = hit.Parent and hit.Parent:FindFirstChildOfClass('Humanoid')\n\tif hum then hum.Health = 0 end\nend)".into()),
                    ),
                );
                p
            }
            "build_leaderstats_script" => {
                let sss = self.mcp_service("ServerScriptService");
                self.game.doc.insert(
                    sss,
                    InstanceBuilder::new("Script").with_name(name).with_property(
                        "Source",
                        Variant::String("game.Players.PlayerAdded:Connect(function(player)\n\tlocal ls = Instance.new('Folder')\n\tls.Name = 'leaderstats'\n\tls.Parent = player\n\tlocal coins = Instance.new('IntValue')\n\tcoins.Name = 'Coins'\n\tcoins.Value = 0\n\tcoins.Parent = ls\nend)".into()),
                    ),
                )
            }
            "build_day_night_script" => {
                let sss = self.mcp_service("ServerScriptService");
                self.game.doc.insert(
                    sss,
                    InstanceBuilder::new("Script").with_name(name).with_property(
                        "Source",
                        Variant::String("local Lighting = game:GetService('Lighting')\nwhile true do\n\tLighting.ClockTime = (Lighting.ClockTime + 0.05) % 24\n\ttask.wait(0.1)\nend".into()),
                    ),
                )
            }
            "build_datastore_template" => {
                let sss = self.mcp_service("ServerScriptService");
                self.game.doc.insert(
                    sss,
                    InstanceBuilder::new("Script").with_name(name).with_property(
                        "Source",
                        Variant::String("local DataStoreService = game:GetService('DataStoreService')\nlocal Players = game:GetService('Players')\nlocal store = DataStoreService:GetDataStore('PlayerData_v1')\nPlayers.PlayerAdded:Connect(function(p)\n\tlocal ok, data = pcall(function() return store:GetAsync('u_' .. p.UserId) end)\n\tif ok and data then print('Loaded', p.Name, data) end\nend)".into()),
                    ),
                )
            }
            _ => {
                let m = self.game.doc.insert(parent, InstanceBuilder::new("Model").with_name(name));
                mk_part(&mut self.game.doc, m, "Body", pos, sz, col, "SmoothPlastic");
                m
            }
        };
        Ok(ToolResult::json(&json!({ "builder": tool, "path": tree::path(&self.game.doc, created) })).into())
    }
}
