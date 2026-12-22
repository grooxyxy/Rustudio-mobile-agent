//! Play's character as Studio's Humanoid (checks/humanoid-physics SPEC.md):
//! a dynamic assembly in the physics world (physics_humanoid.rs) pushed by
//! Studio's own controller (rustudio_physics::humanoid), in Studio's frame order
//! (§0.1, gameStep Studio):
//!
//!   PreAnimation → stepHumanoid (`hum_pre`) → the Animator → Stepped →
//!   PreSimulation → the pose (`hum_pose`) → 240 Hz world steps, each
//!   with the controller's force → the body's pose written (`hum_post`) →
//!   PostSimulation → Heartbeat.
//!
//! The client owns its character: its Humanoid's values and its movers
//! count, and the one simulation of it is this one (the server's copy only
//! receives the pose). (Round 26's kinematic capsule, which this replaced, is
//! in the history before the commit that made this the only path.)

use super::*;
use rustudio_physics::humanoid::{Floor, FrameIn, Humanoid, StepIn};
use rustudio_physics::physics::hum_body::HumCtl;

/// Studio 0.747 puts a Scriptable camera's Focus this many studs ahead of its
/// CFrame before each frame's RenderStepped (`scriptable_camera_focus`).
const SCRIPTABLE_FOCUS_AHEAD: f32 = 20.0;

/// Studio 0.747 puts a Scriptable CurrentCamera's Focus 20 studs ahead of its
/// CFrame between a frame's Heartbeat and the next RenderStepped, whatever a
/// script set it to (probe T24X_focus: Focus set 10 ahead at Heartbeat reads 20
/// ahead at the next frame's first render step; CameraRelative turns the root
/// toward it, `hum_face_camera`). Other camera types keep theirs (the camera
/// scripts set it every frame).
pub(super) fn scriptable_camera_focus(cd: &mut Document) {
    let Some(ws) = cd.workspace() else { return };
    let cam = match cd.prop(ws, "CurrentCamera") {
        Some(Variant::Ref(r)) if cd.exists(r) => r,
        _ => match cd.find_child(ws, "Camera") {
            Some(c) => c,
            None => return,
        },
    };
    if rustudio_render::scene::enum_u32(cd.prop(cam, "CameraType")) != Some(6) {
        return;
    }
    let Some(cf) = rustudio_render::scene::xform_of(cd, cam) else { return };
    let f = Xform { pos: cf.pos + cf.rot * Vec3::new(0.0, 0.0, -SCRIPTABLE_FOCUS_AHEAD), rot: cf.rot };
    if let Some(inst) = cd.dom.get_by_ref_mut(cam) {
        inst.properties.insert(ustr("Focus"), Variant::CFrame(f.to_cframe()));
    }
    cd.mark_prop(cam, ustr("Focus"));
}


/// Synchronizes every `Accoutrement` (`Accessory` / `Hat`) under `model` with
/// Roblox's exact attachment and R15 automatic scaling rules:
/// 1. When `rig_type == RigType::R15` and `Humanoid.AutomaticScalingEnabled` is
///    enabled (default `true`), scales each accessory `Handle` (its `Size`,
///    `SpecialMesh` `Scale`/`Offset`, child `Attachment` positions, and legacy
///    `AttachmentPoint` position) idempotently to match its target body part's
///    scale (`Part.Size / Part.OriginalSize`, or `HeadScale` / `Body*Scale`).
/// 2. Computes the exact Roblox handle transform:
///    `handle.CFrame = character_part.CFrame * char_attachment.CFrame * handle_attachment.CFrame.inverse()`
///    (falling back to `Head.CFrame * CFrame.new(0, Head.Size.y * 0.5, 0) * Accessory.AttachmentPoint.inverse()`
///    when `Handle` has no child `Attachment` matching any character body part).
/// 3. Keeps `Handle.CFrame` and any `AccessoryWeld` `C0`/`C1` (whether
///    `Part0 = Handle, Part1 = body_part` or inverted `Part0 = body_part, Part1 = Handle`)
///    aligned so hair and accessories never float or offset.
pub(super) fn sync_character_accessories(doc: &mut Document, model: Ref, rig_type: RigType) {
    let ident = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
    let compose = |a: &Xform, b: &Xform| Xform {
        pos: a.pos + a.rot * b.pos,
        rot: a.rot * b.rot,
    };
    let cframe_of = |doc: &Document, r: Ref, prop: &str| match doc.prop(r, prop) {
        Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
        _ => ident,
    };
    let vec3_of = |doc: &Document, r: Ref, prop: &str| match doc.prop(r, prop) {
        Some(Variant::Vector3(v)) => Some(Vec3::new(v.x, v.y, v.z)),
        _ => None,
    };
    let rbx_v3 = |v: Vec3| rbx_dom_weak::types::Vector3::new(v.x, v.y, v.z);
    let child_named = |doc: &Document, parent: Ref, name: &str| -> Option<Ref> {
        doc.dom.get_by_ref(parent)?.children().iter().copied().find(|c| {
            doc.dom.get_by_ref(*c).is_some_and(|i| i.name == name)
        })
    };

    let model_children: Vec<Ref> = doc
        .dom
        .get_by_ref(model)
        .map(|m| m.children().to_vec())
        .unwrap_or_default();

    let humanoid = model_children
        .iter()
        .copied()
        .find(|c| doc.class_of(*c).is_some_and(|k| k == "Humanoid"));
    let auto_scale = rig_type == RigType::R15
        && humanoid.is_none_or(|h| {
            !matches!(doc.prop(h, "AutomaticScalingEnabled"), Some(Variant::Bool(false)))
        });
    let hum_num = |name: &str| -> f32 {
        humanoid
            .and_then(|h| child_named(doc, h, name))
            .and_then(|nv| match doc.prop(nv, "Value") {
                Some(Variant::Float64(v)) if v.is_finite() && v > 0.0 => Some(v as f32),
                Some(Variant::Float32(v)) if v.is_finite() && v > 0.0 => Some(v),
                _ => None,
            })
            .unwrap_or(1.0)
    };
    let head_scale = hum_num("HeadScale");
    let body_scale = Vec3::new(
        hum_num("BodyWidthScale"),
        hum_num("BodyHeightScale"),
        hum_num("BodyDepthScale"),
    );

    let body_parts: Vec<Ref> = model_children
        .iter()
        .copied()
        .filter(|c| doc.class_of(*c).is_some_and(|k| doc::is_a(&k, "BasePart")))
        .collect();
    let head_ref = body_parts
        .iter()
        .copied()
        .find(|p| doc.dom.get_by_ref(*p).is_some_and(|i| i.name == "Head"));

    let mut body_atts: HashMap<String, (Ref, Xform)> = HashMap::new();
    for &p in &body_parts {
        let mut stack = vec![p];
        while let Some(cur) = stack.pop() {
            let Some(inst) = doc.dom.get_by_ref(cur) else { continue };
            for &c in inst.children() {
                let Some(ci) = doc.dom.get_by_ref(c) else { continue };
                if ci.class == "Attachment" {
                    let xf = rustudio_core::attachment::in_part(doc, c, true)
                        .map(|(_, x)| x)
                        .unwrap_or_else(|| cframe_of(doc, c, "CFrame"));
                    body_atts.entry(ci.name.clone()).or_insert((p, xf));
                    stack.push(c);
                } else if ci.class == "Bone" {
                    stack.push(c);
                }
            }
        }
    }

    let part_scale = |doc: &Document, part: Ref| -> Vec3 {
        let is_head = doc.dom.get_by_ref(part).is_some_and(|i| i.name == "Head");
        if let (Some(sz), Some(orig)) = (
            vec3_of(doc, part, "Size"),
            child_named(doc, part, "OriginalSize").and_then(|o| vec3_of(doc, o, "Value")),
        ) {
            if orig.x.abs() > 1e-4 && orig.y.abs() > 1e-4 && orig.z.abs() > 1e-4 {
                return Vec3::new(sz.x / orig.x, sz.y / orig.y, sz.z / orig.z);
            }
        }
        if is_head {
            Vec3::splat(head_scale)
        } else {
            body_scale
        }
    };

    let accessories: Vec<Ref> = model_children
        .iter()
        .copied()
        .filter(|c| doc.class_of(*c).is_some_and(|k| doc::is_a(&k, "Accoutrement")))
        .collect();

    for acc in accessories {
        let Some(handle) = child_named(doc, acc, "Handle")
            .filter(|h| doc.class_of(*h).is_some_and(|k| doc::is_a(&k, "BasePart")))
        else {
            continue;
        };
        let handle_kids: Vec<Ref> = doc
            .dom
            .get_by_ref(handle)
            .map(|h| h.children().to_vec())
            .unwrap_or_default();
        let matched_att: Option<(Ref, Ref, Xform)> = handle_kids
            .iter()
            .copied()
            .filter(|c| doc.class_of(*c).is_some_and(|k| k == "Attachment"))
            .find_map(|h_att| {
                let name = doc.dom.get_by_ref(h_att)?.name.clone();
                let (part, char_att_cf) = body_atts.get(&name)?;
                Some((*part, h_att, *char_att_cf))
            });

        let target_part = matched_att.map(|(p, _, _)| p).or(head_ref);
        let Some(target_part) = target_part else {
            continue;
        };

        // 1. Apply idempotent R15 automatic scaling to the Handle, SpecialMesh,
        //    child Attachments, and legacy AttachmentPoint when the target body
        //    part is scaled.
        if auto_scale {
            let sc = part_scale(doc, target_part);
            if (sc - Vec3::ONE).abs().max_element() > 1e-4 {
                if let Some(cur_sz) = vec3_of(doc, handle, "Size") {
                    let orig_sz = match child_named(doc, handle, "OriginalSize")
                        .and_then(|o| vec3_of(doc, o, "Value"))
                    {
                        Some(v) => v,
                        None => {
                            doc.dom.insert(
                                handle,
                                rbx_dom_weak::InstanceBuilder::new("Vector3Value")
                                    .with_name("OriginalSize")
                                    .with_property("Value", Variant::Vector3(rbx_v3(cur_sz))),
                            );
                            cur_sz
                        }
                    };
                    let scaled_sz = orig_sz * sc;
                    if let Some(h) = doc.dom.get_by_ref_mut(handle) {
                        h.properties.insert(ustr("Size"), Variant::Vector3(rbx_v3(scaled_sz)));
                    }
                    doc.mark_prop(handle, ustr("Size"));
                }

                for &kid in &handle_kids {
                    let Some(kclass) = doc.class_of(kid) else { continue };
                    if kclass == "SpecialMesh" {
                        let cur_scale = vec3_of(doc, kid, "Scale").unwrap_or(Vec3::ONE);
                        let orig_scale = match child_named(doc, kid, "OriginalSize")
                            .and_then(|o| vec3_of(doc, o, "Value"))
                        {
                            Some(v) => v,
                            None => {
                                doc.dom.insert(
                                    kid,
                                    rbx_dom_weak::InstanceBuilder::new("Vector3Value")
                                        .with_name("OriginalSize")
                                        .with_property("Value", Variant::Vector3(rbx_v3(cur_scale))),
                                );
                                cur_scale
                            }
                        };
                        let new_scale = orig_scale * sc;
                        if let Some(m) = doc.dom.get_by_ref_mut(kid) {
                            m.properties.insert(ustr("Scale"), Variant::Vector3(rbx_v3(new_scale)));
                        }
                        doc.mark_prop(kid, ustr("Scale"));

                        if let Some(cur_off) = vec3_of(doc, kid, "Offset").filter(|o| o.length_squared() > 1e-8) {
                            let orig_off = match child_named(doc, kid, "OriginalOffset")
                                .and_then(|o| vec3_of(doc, o, "Value"))
                            {
                                Some(v) => v,
                                None => {
                                    doc.dom.insert(
                                        kid,
                                        rbx_dom_weak::InstanceBuilder::new("Vector3Value")
                                            .with_name("OriginalOffset")
                                            .with_property("Value", Variant::Vector3(rbx_v3(cur_off))),
                                    );
                                    cur_off
                                }
                            };
                            let new_off = orig_off * sc;
                            if let Some(m) = doc.dom.get_by_ref_mut(kid) {
                                m.properties.insert(ustr("Offset"), Variant::Vector3(rbx_v3(new_off)));
                            }
                            doc.mark_prop(kid, ustr("Offset"));
                        }
                    } else if kclass == "Attachment" {
                        let mut att_cf = cframe_of(doc, kid, "CFrame");
                        let orig_pos = match child_named(doc, kid, "OriginalPosition")
                            .and_then(|o| vec3_of(doc, o, "Value"))
                        {
                            Some(v) => v,
                            None => {
                                doc.dom.insert(
                                    kid,
                                    rbx_dom_weak::InstanceBuilder::new("Vector3Value")
                                        .with_name("OriginalPosition")
                                        .with_property("Value", Variant::Vector3(rbx_v3(att_cf.pos))),
                                );
                                att_cf.pos
                            }
                        };
                        att_cf.pos = orig_pos * sc;
                        if let Some(a) = doc.dom.get_by_ref_mut(kid) {
                            a.properties.insert(ustr("CFrame"), Variant::CFrame(att_cf.to_cframe()));
                        }
                        doc.mark_prop(kid, ustr("CFrame"));
                    }
                }

                if matched_att.is_none() {
                    let mut ap = cframe_of(doc, acc, "AttachmentPoint");
                    let orig_ap = match child_named(doc, acc, "OriginalAttachmentPos")
                        .and_then(|o| vec3_of(doc, o, "Value"))
                    {
                        Some(v) => v,
                        None => {
                            doc.dom.insert(
                                acc,
                                rbx_dom_weak::InstanceBuilder::new("Vector3Value")
                                    .with_name("OriginalAttachmentPos")
                                    .with_property("Value", Variant::Vector3(rbx_v3(ap.pos))),
                            );
                            ap.pos
                        }
                    };
                    ap.pos = orig_ap * sc;
                    if let Some(a) = doc.dom.get_by_ref_mut(acc) {
                        a.properties.insert(ustr("AttachmentPoint"), Variant::CFrame(ap.to_cframe()));
                    }
                    doc.mark_prop(acc, ustr("AttachmentPoint"));
                }
            }
        }

        // 2. Compute exact Roblox attachment transform:
        //    handle.CFrame = character_part.CFrame * char_attachment.CFrame * handle_attachment.CFrame.inverse()
        let (char_att_cf, handle_att_cf) = match matched_att {
            Some((_, h_att, c_cf)) => (c_cf, cframe_of(doc, h_att, "CFrame")),
            None => {
                let half_y = vec3_of(doc, target_part, "Size").map(|sz| sz.y * 0.5).unwrap_or(0.5);
                let c_cf = Xform { pos: Vec3::Y * half_y, rot: Mat3::IDENTITY };
                let h_cf = cframe_of(doc, acc, "AttachmentPoint");
                (c_cf, h_cf)
            }
        };

        let part_cf = cframe_of(doc, target_part, "CFrame");
        let handle_world = compose(&compose(&part_cf, &char_att_cf), &handle_att_cf.inverse());
        if let Some(h) = doc.dom.get_by_ref_mut(handle) {
            h.properties.insert(ustr("CFrame"), Variant::CFrame(handle_world.to_cframe()));
        }
        doc.mark_prop(handle, ustr("CFrame"));

        // 3. Keep AccessoryWeld C0/C1 aligned with Part0/Part1 orientation (never inverted).
        if let Some(weld) = child_named(doc, handle, "AccessoryWeld")
            .filter(|w| doc.class_of(*w).is_some_and(|k| matches!(k.as_str(), "Weld" | "ManualWeld" | "Motor6D")))
        {
            let p0 = match doc.prop(weld, "Part0") {
                Some(Variant::Ref(r)) => Some(r),
                _ => None,
            };
            let p1 = match doc.prop(weld, "Part1") {
                Some(Variant::Ref(r)) => Some(r),
                _ => None,
            };
            let (c0, c1) = if p0 == Some(target_part) && p1 == Some(handle) {
                (char_att_cf, handle_att_cf)
            } else {
                (handle_att_cf, char_att_cf)
            };
            if let Some(w) = doc.dom.get_by_ref_mut(weld) {
                w.properties.insert(ustr("C0"), Variant::CFrame(c0.to_cframe()));
                w.properties.insert(ustr("C1"), Variant::CFrame(c1.to_cframe()));
            }
            doc.mark_prop(weld, ustr("C0"));
            doc.mark_prop(weld, ustr("C1"));
        }
    }
}

/// The controller's state between frames (also kept in the physics world's
/// copy while the body exists; the world can be rebuilt under it).
pub(crate) struct HumDyn {
    pub hum: Humanoid,
    pub had_floor: bool,
    pub floor_part: Option<Ref>,
    /// Joint transforms used for this frame's pose.
    pub(super) transforms: HashMap<Ref, Xform>,
    /// Swimming's vertical speed (the measured swim law).
    swim_vy: Option<f32>,
    /// A seat this character began to touch and the frames left until the
    /// server's SeatWeld is back on the client (`SEAT_TOUCH_FRAMES`).
    pub seat_wait: Option<(Ref, u8)>,
    pub seat_by_weld: bool,
    /// The seat this character left last (it alone is refused during the
    /// re-sit cooldown).
    pub seat_left: Option<Ref>,
    /// The root's CFrame on the server and on the client as the world's step
    /// starts (`hum_roots_seen`): a side that differs at the publish (`hum_post`)
    /// had a script move it while the world stepped.
    roots_seen: Option<(Option<Xform>, Option<Xform>)>,
    /// Where a script put the root while the batch ran (`hum_script_moves`),
    /// and on which side.
    script_root: Option<(Xform, Side)>,
    /// A server CFrame / PivotTo of the root waiting for the next frame's
    /// Humanoid step (`hum_server_root`): the server copy holds it meanwhile.
    deferred_server_root: Option<Xform>,
    /// Last WalkToPart ref observed so changing it resets the MoveTo timeout.
    last_walk_to_part: Option<Ref>,
    /// Part-local offset computed when MoveTo(world_pos, part) is called, so
    /// world-space WalkToPoint is not double-transformed while tracking moving parts.
    pub(super) walk_to_local: Option<Vec3>,
    /// Reusable per-frame scratch maps for `hum_sync_collide` and `hum_pose`.
    scratch_collide: HashMap<Ref, bool>,
    scratch_local: HashMap<Ref, Xform>,
    scratch_rest: HashMap<Ref, Xform>,
    empty_transforms: HashMap<Ref, Xform>,
}

/// Frames from a character part entering a Seat to the Humanoid being
/// Seated: the client's pose goes to the server, the server's touch makes
/// the SeatWeld, the weld comes back. Studio 0.747 Play (local server), a
/// walking character: its leg's box enters a seat in the frame sampled at
/// 0.300 s and it is Seated at 0.350; an arm at 0.267 → 0.317 (3 frames);
/// T12: the hand passes the seat's face at 0.15, Seated at 0.2125–0.2333.
pub(crate) const SEAT_TOUCH_FRAMES: u8 = 3;

impl Default for HumDyn {
    /// A new character is in the air (it spawns above its SpawnLocation).
    fn default() -> Self {
        let hum = Humanoid { state: State::Freefall, bal_p: rustudio_physics::humanoid::BAL_P_FREEFALL, ..Default::default() };
        HumDyn { hum, had_floor: false, floor_part: None, transforms: HashMap::new(), swim_vy: None, seat_wait: None, seat_by_weld: false, seat_left: None, roots_seen: None, script_root: None, deferred_server_root: None, last_walk_to_part: None, walk_to_local: None, scratch_collide: HashMap::new(), scratch_local: HashMap::new(), scratch_rest: HashMap::new(), empty_transforms: HashMap::new() }
    }
}

/// What a frame of the character produced for the events Lua sees.
pub(super) struct HumFrameOut {
    pub humanoid: Ref,
    pub touches: Option<rustc_hash::FxHashSet<(Ref, Ref)>>,
    pub state_change: Option<(State, State)>,
    pub seat_change: Option<SeatChange>,
    pub move_event: Option<(&'static str, f32)>,
    pub running_speed: Option<f32>,
    pub floor_changed: Option<u32>,
    /// A state change: the Humanoid sets its limbs' CanCollide false again.
    pub limbs_off: bool,
    /// This batch advances a local movement or jump request.
    pub active_input: bool,
}

impl Default for HumFrameOut {
    fn default() -> Self {
        HumFrameOut {
            humanoid: Ref::none(),
            touches: None,
            state_change: None,
            seat_change: None,
            move_event: None,
            running_speed: None,
            floor_changed: None,
            limbs_off: false,
            active_input: false,
        }
    }
}

/// States whose transition row tests the floor (events 11 / 12 / 13): the
/// floor sensor runs only in them.
fn senses_floor(s: State) -> bool {
    matches!(s, State::Jumping | State::Freefall | State::Landed | State::Running | State::Climbing)
}

/// States whose row has a ladder event (9 / 10): the ladder sensor runs in
/// them.
fn senses_ladder(s: State) -> bool {
    matches!(s, State::Running | State::Freefall | State::Climbing)
}

impl Game {
    /// The Lua side of the frame before the world steps (Studio's order):
    /// PreAnimation, then (after stepHumanoid, `hum_pre`) the Animator,
    /// Stepped and PreSimulation. `phase` 0 = PreAnimation (the client's
    /// RenderStepped / PreRender first), 1 = the Animator + Stepped +
    /// PreSimulation.
    pub(super) fn lua_pre_physics(&mut self, mode: RunMode, dt: f32, phase: u8) {
        let time = self.play.as_ref().map(|s| s.time).unwrap_or(0.0);
        let root = self.doc.dom.root_ref();
        let srs = self.doc.find_child(root, "RunService");
        let d = Value::Number(dt as f64);
        self.with_side(Side::Server, |rt, _, _| {
            let Some(rs) = srs else { return };
            if phase == 0 {
                rt.fire_bare(rs, "PreAnimation", vec![d.clone()]);
            } else {
                rt.queue_frame_hook(rs, "PreAnimation", dt as f64);
                rt.fire(rs, "Stepped", vec![Value::Number(time), d.clone()]);
                rt.fire(rs, "PreSimulation", vec![d.clone()]);
            }
            rt.dispatch();
        });
        if mode != RunMode::Play {
            return;
        }
        let n_clients = self.play.as_ref().map(|s| s.clients.len()).unwrap_or(0);
        let saved_loaded = self.play.as_ref().map(|s| s.loaded_client).unwrap_or(0);
        for idx in 0..n_clients {
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(idx);
            }
            let crs = self.play.as_ref().and_then(|s| s.other_doc.as_ref()).and_then(|cd| {
                let r = cd.dom.root_ref();
                cd.find_child(r, "RunService")
            });
            self.with_side(Side::Client, |rt, _, _| {
                let Some(rs) = crs else { return };
                if phase == 0 {
                    // (RenderStepped / PreRender fire at the end of the tick,
                    // just before the frame is drawn: Studio draws what the
                    // world was when RenderStepped ended, so the camera a script
                    // placed there and the character it followed are one frame.
                    // Fired before the world steps, the drawn character was one
                    // frame of motion ahead of its camera: feel/README.md.)
                    rt.fire_bare(rs, "PreAnimation", vec![d.clone()]);
                } else {
                    rt.queue_frame_hook(rs, "PreAnimation", dt as f64);
                    rt.fire(rs, "Stepped", vec![Value::Number(time), d.clone()]);
                    rt.fire(rs, "PreSimulation", vec![d.clone()]);
                }
                rt.dispatch();
            });
        }
        if let Some(s) = self.play.as_mut() {
            s.swap_loaded_client(saved_loaded);
        }
    }

    /// The owning client's writes to its character that the world steps take:
    /// AssemblyLinearVelocity / AssemblyAngularVelocity a client script set (Place A's own
    /// jump), and the client's movers on the character (Place A's LinearVelocity and
    /// AlignOrientation) plus what else the player owns. Read in `hum_pre` and again
    /// after Stepped / PreSimulation (play.rs): Studio solves a value a script wrote
    /// there in that frame's world steps (probe T26_presim_echo: PostSimulation reads
    /// the PreSimulation write back the same frame). Read only before PreSimulation,
    /// Place A' Movement (pmove from AssemblyLinearVelocity each PreSimulation into a
    /// planar LinearVelocity) got every value one frame late: each speed showed on two
    /// frames and friction stopped the player at half rate (T26_presim_pmove: below 20
    /// u/s 0.55 s after release where Studio takes 0.27).
    pub(super) fn hum_client_writes(&mut self, model: Ref) {
        let s = self.play.as_mut().expect("playing");
        if s.server_authority {
            // Server Authority: discard client velocity/angular-velocity writes and
            // skip applying client-owned movers to server character/assemblies.
            if let Some(w) = s.client.as_mut().and_then(|c| c.world.as_mut()) {
                w.velocity_requests.retain(|(r, _)| {
                    !s.map.c2s.get(r).is_some_and(|sr| s.physics.hums.of_part.get(sr) == Some(&model))
                });
            }
            if let Some(cid) = s.other_doc.as_ref().map(|d| d.id) {
                let _ = rustudio_physics::physics::live::take_spin_sets_of(cid, |r| {
                    s.map.c2s.get(&r).is_some_and(|sr| s.physics.hums.of_part.get(sr) == Some(&model))
                });
            }
            return;
        }
        let model_c = s.map.s2c.get(&model).copied();
        let reqs: Vec<(Ref, Vec3)> = match s.client.as_mut().and_then(|c| c.world.as_mut()) {
            Some(w) => {
                let mine: Vec<(Ref, Vec3)> = w
                    .velocity_requests
                    .iter()
                    .filter(|(r, _)| s.map.c2s.get(r).is_some_and(|sr| s.physics.hums.of_part.get(sr) == Some(&model)))
                    .copied()
                    .collect();
                w.velocity_requests.retain(|(r, _)| !s.map.c2s.get(r).is_some_and(|sr| s.physics.hums.of_part.get(sr) == Some(&model)));
                mine
            }
            None => Vec::new(),
        };
        if let Some((_, v)) = reqs.last() {
            s.physics.set_humanoid_velocity(model, Some(*v), None);
        }
        // … and AssemblyAngularVelocity (T16: a Ragdoll given a spin).
        if let Some(cid) = s.other_doc.as_ref().map(|d| d.id) {
            let spins = rustudio_physics::physics::live::take_spin_sets_of(cid, |r| {
                s.map.c2s.get(&r).is_some_and(|sr| s.physics.hums.of_part.get(sr) == Some(&model))
            });
            if let Some((_, w)) = spins.last() {
                s.physics.set_humanoid_velocity(model, None, Some(*w));
            }
        }
        // Movers on client-owned assemblies and on the player's character
        // (both client-created and client-edited replicated movers like
        // VectorForce on HumanoidRootPart).
        if let (Some(cd), Some(mc)) = (s.other_doc.as_ref(), model_c) {
            let mut owned = rustudio_engine::runtime::domains::world::part::player_owned_roots(self.doc.id);
            owned.extend(s.character.as_ref().and_then(|c| c.seat));
            s.physics.set_owned_movers(&self.doc, cd, &s.map.s2c, &s.map.c2s, &owned);
            s.physics.set_client_movers(cd, &s.map.c2s, mc);
        }
    }

    /// RotationType CameraRelative (shift lock, first person): the root
    /// faces the camera's way, at once. Measured in Studio 0.747
    /// (checks/humanoid-physics/feel/traces/studio-yaw.log, studio-yaw2.log;
    /// probes T24X_*): once a frame, after RenderStepped and before PreAnimation,
    /// the root's yaw is set to the heading from Camera.CFrame's position to
    /// Camera.Focus as they are when RenderStepped has ended (a camera script that
    /// sets both, as the PlayerModule does, gets its look; a Scriptable camera's
    /// Focus is the engine's, 20 studs ahead of the CFrame the frame began with,
    /// `scriptable_camera_focus`: T24X_far / _at / _stand / _walk / _strafe lag
    /// 1.0 / 1.0 / 0.5 / 0.492 / 0.232 of the frame's camera turn, T24X_focus 0);
    /// its tilt and angular velocity are left alone; with AutoRotate off or Sit
    /// on it isn't turned; it is in Running, Freefall, PlatformStanding, Physics,
    /// with an anchored root and in first person alike. No servo is involved:
    /// the turn is a pose write. It comes before the frame is drawn, so the drawn
    /// character faces the drawn camera's way (done at the start of the next
    /// frame, every drawn frame showed the root one frame of camera turn behind,
    /// plus whatever the world steps turned it by, e.g. Freefall's air yaw toward
    /// a strafe: 0.13 rad a 60 Hz frame, probe T24_shiftlock_strafe_*).
    /// RUSTUDIO_SOLVER=studio: called right after the client's RenderStepped /
    /// PreRender (play.rs), with the Focus heading; the rapier path keeps the old
    /// call at the start of the next frame with the view camera's look.
    pub(super) fn hum_face_camera(&mut self) {
        let Some((humanoid, model)) = self.play.as_ref().and_then(|s| {
            let c = s.character.as_ref()?;
            (s.camera_relative && !c.dead && c.seat.is_none()).then_some((c.humanoid, c.model))
        }) else {
            return;
        };
        let (_, auto_rotate) = self.client_move_request(humanoid);
        let sit = matches!(self.owned_humanoid_prop(humanoid, "Sit"), Some(Variant::Bool(true)));
        if !auto_rotate || sit {
            return;
        }
        // (rapier path: the view camera's look, as before)
        let look = if rustudio_physics::solver::kind() != rustudio_physics::solver::SolverKind::Rapier {
            self.client_camera_heading().unwrap_or_else(|| self.cam.forward())
        } else {
            self.cam.forward()
        };
        if look.x.abs() + look.z.abs() < 1e-4 {
            return;
        }
        let cam_yaw = rustudio_physics::humanoid::yaw_of_look(look);
        let Some(s) = self.play.as_mut() else { return };
        let Some((root_xf, _, _)) = s.physics.humanoid_root(model) else { return };
        // Replication and the client render callbacks run after the body's
        // last step. Turn the newest script pose, using the same precedence
        // as the next physics step.
        let (script_root, server_root) = match Self::hum_written_root(&self.doc, s) {
            Some((xf, Side::Client)) => (Some(xf), None),
            Some((xf, _)) => (None, Some(xf)),
            None => (None, None),
        };
        let root_xf = script_root.unwrap_or(root_xf);
        let facing = -root_xf.rot.z_axis;
        if facing.x.abs() + facing.z.abs() < 1e-4 {
            return;
        }
        let delta = rustudio_physics::humanoid::wrap(cam_yaw - rustudio_physics::humanoid::yaw_of_look(facing));
        if delta.abs() < 1e-7 {
            return;
        }
        let xf = Xform { pos: root_xf.pos, rot: Mat3::from_rotation_y(delta) * root_xf.rot };
        if let Some(root) = script_root {
            s.physics.teleport_humanoid(model, &root);
        }
        s.physics.turn_humanoid(model, delta);
        let Some(ch) = s.character.as_mut() else { return };
        ch.last_root = Some(xf);
        ch.yaw = cam_yaw;
        // (a server write waits for the next frame's step, `hum_server_root`;
        // the server copy keeps it)
        if server_root.is_some() {
            ch.dynamic.deferred_server_root = server_root;
        }
        ch.rig.refresh_bone_attachments(&self.doc);
        let mut pose = ch.rig.solve(xf, &ch.dynamic.transforms);
        let server_pose = server_root.map(|xf| ch.rig.solve(xf, &ch.dynamic.transforms));
        pose.extend(self.tool_pose(&pose));
        let server_pose = server_pose.map(|mut p| {
            p.extend(self.tool_pose(&p));
            p
        });
        let client_tool = self.client_tool_pose(&pose);
        if let Some(s) = self.play.as_mut() {
            s.write_pose_all_clients(&pose);
            if let Some(cdoc) = s.other_doc.as_mut() {
                rig::write_pose(cdoc, &client_tool, None);
            }
        }
        rig::write_pose(&mut self.doc, server_pose.as_ref().unwrap_or(&pose), None);
    }

    /// The client's CurrentCamera: its CFrame and Focus.
    fn client_camera(&self) -> Option<(Xform, Option<Xform>)> {
        let cd = self.play.as_ref()?.other_doc.as_ref()?;
        let ws = cd.workspace()?;
        let cam = match cd.prop(ws, "CurrentCamera") {
            Some(Variant::Ref(r)) if cd.exists(r) => r,
            _ => cd.find_child(ws, "Camera")?,
        };
        let cf = rustudio_render::scene::xform_of(cd, cam)?;
        let focus = match cd.prop(cam, "Focus") {
            Some(Variant::CFrame(f)) => Some(Xform::from_cframe(&f)),
            _ => None,
        };
        Some((cf, focus))
    }

    /// The heading CameraRelative turns the root to (`hum_face_camera`): from the
    /// client camera's position to its Focus, else its look.
    fn client_camera_heading(&self) -> Option<Vec3> {
        let (cf, focus) = self.client_camera()?;
        let d = focus.map(|f| f.pos - cf.pos).filter(|d| d.x.abs() + d.z.abs() > 1e-4);
        Some(d.unwrap_or(-cf.rot.z_axis))
    }

    /// The root scripts put on either side since the last published pose,
    /// and the side that wrote it (the server's write first).
    /// Studio drops owner poses older than a server CFrame write until the
    /// client acknowledges it.
    fn hum_written_root(doc: &Document, s: &PlaySession) -> Option<(Xform, Side)> {
        let ch = s.character.as_ref()?;
        let last = ch.last_root?;
        let root = ch.rig.root;
        let server = rustudio_render::scene::xform_of(doc, root);
        let client = || rustudio_render::scene::xform_of(s.other_doc.as_ref()?, *s.map.s2c.get(&root)?);
        let changed = |xf: &Xform| {
            (xf.pos - last.pos).length() > 1e-4 || !(xf.rot - last.rot).abs_diff_eq(Mat3::ZERO, 1e-4)
        };
        let next = server
            .filter(changed)
            .map(|xf| (xf, Side::Server))
            .or_else(|| {
                (!s.server_authority)
                    .then(|| client().filter(changed).map(|xf| (xf, Side::Client)))
                    .flatten()
            });
        if let Some((xf, side)) = next {
            if rustudio_physics::physics::hum_debug() {
                eprintln!("HUMDBG teleport from {:?} to {:?} by the {side:?} (client {:?} server {:?})",
                    last.pos, xf.pos, client().map(|c| c.pos), server.map(|c| c.pos));
            }
        }
        next
    }

    /// Where a script's root write moves the body, and when. The owning
    /// client's write: at once. The server's: at the next frame's Humanoid
    /// step, the server copy holding it meanwhile (`hum_post`). Roblox's owner
    /// applies a server CFrame when the server's packet arrives, behind the
    /// remote events the server fired before it (the next frame here,
    /// `deliver_remotes`): LBG's Savage Fangs lands the character with a
    /// FireClient that ends its client BodyPosition and then a server
    /// `PrimaryPart.CFrame =` to the ground, 30 studs down. The body moved
    /// at once, the BodyPosition still on it for that frame's step: the
    /// mover's spring, 30 studs from its goal, threw the character 15 studs
    /// up again.
    fn hum_server_root(ch: &mut Character, physics: &mut PlayPhysics, xf: Xform, side: Side) {
        if side == Side::Server {
            ch.dynamic.deferred_server_root = Some(xf);
        } else {
            physics.teleport_humanoid(ch.model, &xf);
            ch.last_root = Some(xf);
        }
    }

    /// stepHumanoid: the body, the sensors, the
    /// timers, the transition table and the state's update.
    pub(super) fn hum_pre(&mut self, dt: f32) -> HumFrameOut {
        let mut out = HumFrameOut::default();
        let Some((humanoid, model, root, rig_type)) = self
            .play
            .as_ref()
            .and_then(|s| s.character.as_ref())
            .map(|c| (c.humanoid, c.model, c.rig.root, c.rig_type))
        else {
            return out;
        };
        out.humanoid = humanoid;
        {
            let _scope = rustudio_core::bench::scope("hum_body_refresh");
            self.ensure_hum_body(model, root);
        }
        // A script moved the root (PivotTo, CFrame, either side): the body
        // goes there (Roblox moves the whole assembly); the server's write of
        // the last frame now, a new one at the next (`hum_server_root`).
        {
            let s = self.play.as_mut().expect("playing");
            let script_root = Self::hum_written_root(&self.doc, s);
            let server_now = rustudio_render::scene::xform_of(&self.doc, root);
            let ch = s.character.as_mut().expect("character");
            let prev_last_root = ch.last_root;
            if ch.dynamic.deferred_server_root.take().is_some() {
                // (the latest the server put there)
                if let Some(xf) = server_now {
                    s.physics.teleport_humanoid(model, &xf);
                    ch.last_root = Some(xf);
                }
            } else if let Some((xf, side)) = script_root {
                Self::hum_server_root(ch, &mut s.physics, xf, side);
            }
            // An Anchored root (either side) or a root rigidly welded to an
            // Anchored part (e.g. Motor6D to a moving anchored craft) holds the
            // body where its root is; seated characters use seat_humanoid.
            let unseated = ch.seat.is_none();
            let anchored = |d: &doc::Document, r: Ref| {
                matches!(d.prop(r, "Anchored"), Some(Variant::Bool(true)))
                    || (unseated && rustudio_engine::runtime::domains::world::part::with_graph(d, |g| g.grounded(d, r)))
            };
            let server_held = anchored(&self.doc, root);
            let client_root = s.map.s2c.get(&root).copied();
            let client_held = !s.server_authority
                && client_root.is_some_and(|c| s.other_doc.as_ref().is_some_and(|cd| anchored(cd, c)));
            let server_at = server_held
                .then(|| rustudio_render::scene::xform_of(&self.doc, root))
                .flatten();
            let client_at = client_held
                .then(|| {
                    client_root.and_then(|c| {
                        s.other_doc
                            .as_ref()
                            .and_then(|cd| rustudio_render::scene::xform_of(cd, c))
                    })
                })
                .flatten();
            let moved_from_last = |xf: Xform| {
                prev_last_root
                    .is_none_or(|was| (xf.pos - was.pos).length_squared() > 1e-6)
            };
            let at = if let Some(sf) = server_at.filter(|xf| moved_from_last(*xf)) {
                Some(sf)
            } else if client_held {
                client_at.or(server_at).or(ch.last_root)
            } else if server_held {
                server_at.or(ch.last_root)
            } else {
                None
            };
            if let Some(xf) = at {
                ch.last_root = Some(xf);
            }
            s.physics.anchor_humanoid(model, at);
        }
        // What the client's PreAnimation / RenderStepped wrote (again after PreSimulation:
        // `hum_client_writes`).
        self.hum_client_writes(model);
        // The client's Humanoid values (it owns the character).
        let speed = self.owned_humanoid_f32(humanoid, "WalkSpeed", mech::WALK_SPEED);
        let use_power = matches!(self.owned_humanoid_prop(humanoid, "UseJumpPower"), Some(Variant::Bool(true)));
        let gravity = self.play.as_ref().map(|s| s.physics.gravity).unwrap_or(mech::GRAVITY);
        // GetJumpVelocity.
        let jump_velocity = if use_power {
            self.owned_humanoid_f32(humanoid, "JumpPower", mech::JUMP_POWER)
        } else {
            ((2.0 * gravity * self.owned_humanoid_f32(humanoid, "JumpHeight", mech::JUMP_HEIGHT)).max(0.0).sqrt()
                / mech::JUMP_TAKEOFF_FACTOR)
                .clamp(0.0, mech::JUMP_SPEED_MAX)
        };
        let max_slope = self.owned_humanoid_f32(humanoid, "MaxSlopeAngle", mech::MAX_SLOPE_DEG);
        let (move_dir, auto_rotate) = self.client_move_request(humanoid);
        let (target, jump_req, at) = self
            .play
            .as_mut()
            .map(|s| {
                (
                    s.game.move_target,
                    std::mem::take(&mut s.game.jump),
                    s.character.as_ref().and_then(|c| c.last_root).map(|x| x.pos).unwrap_or(Vec3::ZERO),
                )
            })
            .unwrap_or((None, false, Vec3::ZERO));
        // Support WalkToPart: when the Humanoid has a valid WalkToPart ref on doc,
        // compute its world-space target from WalkToPart's current world CFrame * WalkToPoint
        // so MoveTo(pos, part) tracks moving parts.
        let walk_to_part: Option<Ref> = match self.doc.prop(humanoid, "WalkToPart") {
            Some(Variant::Ref(r)) if r.is_some() && self.doc.exists(r) => Some(r),
            _ => self.play.as_ref().and_then(|s| {
                let ch = s.map.s2c.get(&humanoid).copied()?;
                let cd = s.other_doc.as_ref()?;
                match cd.prop(ch, "WalkToPart") {
                    Some(Variant::Ref(cr)) if cr.is_some() => {
                        let sr = s.map.c2s.get(&cr).copied()?;
                        self.doc.exists(sr).then_some(sr)
                    }
                    _ => None,
                }
            }),
        };
        if let Some(s) = self.play.as_mut() {
            if let Some(ch) = s.character.as_mut() {
                if walk_to_part != ch.dynamic.last_walk_to_part {
                    if walk_to_part.is_some() {
                        s.game.move_target_elapsed = 0.0;
                    }
                    ch.dynamic.walk_to_local = None;
                }
                ch.dynamic.last_walk_to_part = walk_to_part;
            }
        }
        let effective_target: Option<Vec3> = if let Some(part) = walk_to_part {
            if let Some(part_xf) = rustudio_render::scene::xform_of(&self.doc, part) {
                if let Some(world_t) = target {
                    // MoveTo(world_pos, part) stores world_pos in WalkToPoint and
                    // move_target: convert to part-local once so we track moving
                    // parts without double-transforming the world point.
                    let local = self
                        .play
                        .as_mut()
                        .and_then(|s| s.character.as_mut())
                        .map(|ch| {
                            *ch.dynamic
                                .walk_to_local
                                .get_or_insert_with(|| part_xf.rot.transpose() * (world_t - part_xf.pos))
                        })
                        .unwrap_or_else(|| part_xf.rot.transpose() * (world_t - part_xf.pos));
                    Some(part_xf.pos + part_xf.rot * local)
                } else {
                    let local = rustudio_render::scene::vec3_of(
                        self.owned_humanoid_prop(humanoid, "WalkToPoint")
                            .or_else(|| self.doc.prop(humanoid, "WalkToPoint")),
                    )
                    .unwrap_or(Vec3::ZERO);
                    Some(part_xf.pos + part_xf.rot * local)
                }
            } else {
                target
            }
        } else {
            target
        };
        // MoveDirection (H), else Humanoid:MoveTo's (H) with 8-second timeout.
        let mut dir = move_dir;
        let mut mag = move_dir.length().min(1.0);
        if Vec3::new(dir.x, 0.0, dir.z) != Vec3::ZERO {
            if let Some(s) = self.play.as_mut() {
                s.game.move_target = None;
                s.game.move_target_elapsed = 0.0;
                if let Some(ch) = s.character.as_mut() {
                    ch.dynamic.last_walk_to_part = None;
                    ch.dynamic.walk_to_local = None;
                }
            }
            if walk_to_part.is_some() {
                self.clear_walk_to_part(humanoid);
            }
        } else if let Some(t) = effective_target {
            let mut to = t - at;
            to.y = 0.0;
            if to.length() < mech::MOVE_TO_REACHED {
                if let Some(s) = self.play.as_mut() {
                    s.game.move_target = None;
                    s.game.move_target_elapsed = 0.0;
                    if let Some(ch) = s.character.as_mut() {
                        ch.dynamic.last_walk_to_part = None;
                        ch.dynamic.walk_to_local = None;
                    }
                }
                if walk_to_part.is_some() {
                    self.clear_walk_to_part(humanoid);
                }
                self.with_side(Side::Server, |rt, _, _| rt.fire(humanoid, "MoveToFinished", vec![Value::Boolean(true)]));
                if let Some(ch_hum) = self.client_of(humanoid) {
                    self.with_side(Side::Client, |rt, _, _| rt.fire(ch_hum, "MoveToFinished", vec![Value::Boolean(true)]));
                }
                dir = Vec3::ZERO;
                mag = 0.0;
            } else {
                let timed_out = self
                    .play
                    .as_mut()
                    .map(|s| {
                        s.game.move_target_elapsed += dt;
                        s.game.move_target_elapsed >= mech::MOVE_TO_TIMEOUT_S
                    })
                    .unwrap_or(false);
                if timed_out {
                    if let Some(s) = self.play.as_mut() {
                        s.game.move_target = None;
                        s.game.move_target_elapsed = 0.0;
                        if let Some(ch) = s.character.as_mut() {
                            ch.dynamic.last_walk_to_part = None;
                            ch.dynamic.walk_to_local = None;
                        }
                    }
                    if walk_to_part.is_some() {
                        self.clear_walk_to_part(humanoid);
                    }
                    self.with_side(Side::Server, |rt, _, _| rt.fire(humanoid, "MoveToFinished", vec![Value::Boolean(false)]));
                    if let Some(ch_hum) = self.client_of(humanoid) {
                        self.with_side(Side::Client, |rt, _, _| rt.fire(ch_hum, "MoveToFinished", vec![Value::Boolean(false)]));
                    }
                    dir = Vec3::ZERO;
                    mag = 0.0;
                } else {
                    dir = to.normalize();
                    mag = 1.0;
                }
            }
        } else if let Some(s) = self.play.as_mut() {
            s.game.move_target_elapsed = 0.0;
        }
        // ChangeState from scripts.
        let (forced_req, states_off) = {
            let s = self.play.as_mut().expect("playing");
            (s.game.forced_state.take(), s.game.states_off.clone())
        };
        // Seats (SeatWeld made / removed by the server library, as before).
        let seated_state = self.play.as_ref().and_then(|s| s.character.as_ref()).is_some_and(|c| c.state == State::Seated);
        // The SeatPart as the frame starts (the server takes the SeatWeld
        // away 7–23 ms after a jump: measure/seat-jump.md; the jump predicate
        // still sees the seat).
        let had_seat = self.play.as_ref().and_then(|s| s.character.as_ref()).is_some_and(|c| c.seat.is_some());
        out.seat_change = self.update_seat(humanoid, jump_req && seated_state, dt);
        let seat_root = self.seat_root_xform();
        if out.seat_change.as_ref().is_some_and(|sc| sc.active) {
            if let (Some(xf), Some(ch)) = (seat_root, self.play.as_mut().and_then(|s| s.character.as_mut())) {
                ch.last_root = Some(xf);
            }
        }
        let sit = matches!(self.owned_humanoid_prop(humanoid, "Sit"), Some(Variant::Bool(true)));
        let platform = matches!(self.owned_humanoid_prop(humanoid, "PlatformStand"), Some(Variant::Bool(true)));
        let evaluate_state_machine = !matches!(
            self.owned_humanoid_prop(humanoid, "EvaluateStateMachine")
                .or_else(|| self.doc.prop(humanoid, "EvaluateStateMachine")),
            Some(Variant::Bool(false))
        );
        // The owner's Health (a LocalScript setting Health = 0 kills its
        // character, as in Studio's T14 probe).
        let health = self.owned_humanoid_f32(humanoid, "Health", 100.0).min(self.humanoid_f32(humanoid, "Health", 100.0));
        let camera_relative = {
            let s = self.play.as_ref().expect("playing");
            s.camera_relative.then(|| {
                let look = self.cam.forward();
                rustudio_physics::humanoid::yaw_of_look(look)
            })
        };
        // The character collides as its HumanoidRootPart's CollisionGroup.
        {
            let s = self.play.as_mut().expect("playing");
            let from = |d: &Document, r: Ref| match d.prop(r, "CollisionGroup") {
                Some(Variant::String(g)) if !g.is_empty() => Some(g),
                _ => None,
            };
            let g = s
                .map
                .s2c
                .get(&root)
                .and_then(|c| s.other_doc.as_ref().and_then(|cd| from(cd, *c)))
                .filter(|g| g != rustudio_core::collision_groups::DEFAULT)
                .or_else(|| from(&self.doc, root))
                .unwrap_or_else(|| rustudio_core::collision_groups::DEFAULT.to_string());
            s.physics.char_group = g;
        }
        let own: HashSet<Ref> = self
            .doc
            .dom
            .descendants_of(model)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .map(|i| i.referent())
            .collect();
        // The ladder reach scales with the character Model's scale
        // (Studio: Humanoid = its parent, a Model:), not
        // with the head. Studio 0.747, default R15 (Head.Size.Y 1.182): a
        // part's face is climbed from a root centre up to 1.1994 studs away
        // (1.2 × scale 1), a TrussPart from 1.8001 (the broad query).
        let head_y = rustudio_render::scene::f32_of(self.doc.prop(model, "Scale")).unwrap_or(1.0);
        let is_anchored = |d: &doc::Document, r: Ref| {
            matches!(d.prop(r, "Anchored"), Some(Variant::Bool(true)))
                || (!seated_state
                    && !had_seat
                    && seat_root.is_none()
                    && rustudio_engine::runtime::domains::world::part::with_graph(d, |g| g.grounded(d, r)))
        };
        let anchored = is_anchored(&self.doc, root)
            || self.play.as_ref().is_some_and(|s| {
                s.map
                    .s2c
                    .get(&root)
                    .is_some_and(|c| s.other_doc.as_ref().is_some_and(|cd| is_anchored(cd, *c)))
            });
        let hip_height = self.owned_humanoid_f32(humanoid, "HipHeight", 0.0);
        let legs = if rig_type == RigType::R6 {
            ["Left Leg", "Right Leg"]
                .iter()
                .filter_map(|n| self.doc.find_named(model, n))
                .filter_map(|r| rustudio_render::scene::vec3_of(self.doc.prop(r, "Size")))
                .map(|s| s.y)
                .fold(0.0f32, f32::max)
        } else {
            0.0
        };
        let s = self.play.as_mut().expect("playing");
        s.physics.sync_gravity(&self.doc);
        let doc = &self.doc;
        let ch = s.character.as_mut().expect("character");
        let Some((root_xf, root_v, root_w)) = s.physics.humanoid_root(model) else { return out };
        let mut shape = ch.shape;
        shape.hip = legs + hip_height;
        let mut hd = std::mem::take(&mut ch.dynamic);
        if let Some(c) = s.physics.humanoid_ctl(model) {
            hd.hum = c.hum.clone();
        }
        // Sensors (Studio, per frame): the floor rays, the ladder.
        let state = hd.hum.state;
        let rot = glam::Quat::from_mat3(&root_xf.rot);
        let sensors = rustudio_core::bench::scope("hum_sensors");
        let floor: Option<(Floor, Option<Ref>)> = if senses_floor(state) {
            s.physics.humanoid_floor(doc, model, root_xf.pos, rot, &shape, hd.had_floor, &own)
        } else {
            None
        };
        hd.had_floor = floor.is_some();
        hd.floor_part = floor.and_then(|f| f.1);
        if rustudio_physics::physics::hum_debug() {
            eprintln!("HUMFRAME root={:.4},{:.4},{:.4} floor={:?}", root_xf.pos.x, root_xf.pos.y, root_xf.pos.z, floor.map(|f| (f.0.y, f.0.normal, f.0.point)));
        }
        let facing = -root_xf.rot.z_axis;
        let facing = Vec3::new(facing.x, 0.0, facing.z).normalize_or(Vec3::NEG_Z);
        if !senses_ladder(state) {
            ch.ladder_wait = 0;
        } else if ch.ladder_wait > 0 {
            ch.ladder_wait -= 1;
        } else {
            ch.ladder = s.physics.ladder_normal_scaled(
                doc,
                root_xf.pos,
                facing,
                shape.hip + shape.root_size.y * 0.5,
                (if shape.r6 { mech::CLIMB_REACH } else { mech::CLIMB_REACH_R15 }) * head_y,
                &own,
            );
            ch.ladder_wait = ladder_interval(state);
            if rustudio_physics::physics::hum_debug() && ch.ladder.is_some() {
                eprintln!("HUMLADDER root={:.3},{:.3},{:.3} facing={:?} height={:.3} reach={:.3} -> {:?}", root_xf.pos.x, root_xf.pos.y, root_xf.pos.z, facing, shape.hip + shape.root_size.y * 0.5, (if shape.r6 { mech::CLIMB_REACH } else { mech::CLIMB_REACH_R15 }) * head_y, ch.ladder);
            }
        }
        let ladder = senses_ladder(state) && ch.ladder.is_some() && !states_off.contains("Climbing");
        let in_water = !states_off.contains("Swimming") && s.physics.water_at(root_xf.pos) > mech::SWIM_ENTER_WATER;
        drop(sensors);
        // The full hip: ½ root.Size.Y, R6's longer leg, HipHeight.
        let full_hip = shape.root_size.y * 0.5 + legs + hip_height;
        let inp = FrameIn {
            dt,
            move_dir: dir,
            move_mag: mag,
            walk_speed: speed,
            auto_rotate,
            camera_relative,
            jump: jump_req,
            jump_velocity,
            sit,
            has_seat: had_seat || seat_root.is_some(),
            platform_stand: platform,
            dead: health <= 0.0,
            anchored,
            floor: floor.map(|f| f.0),
            full_hip,
            cos_max_slope: max_slope.to_radians().cos(),
            ladder,
            in_water,
            root_rot: root_xf.rot,
            root_pos: root_xf.pos,
            root_v,
            root_w,
            torso_up: Some(root_xf.rot.y_axis),
        };
        out.active_input = !anchored && health > 0.0 && (mag > 0.0 || jump_req);
        let controller = rustudio_core::bench::scope("hum_controller");
        // A forced state (ChangeState) replaces this frame's transition.
        // When EvaluateStateMachine is explicitly false, skip automatic state
        // machine transitions/stepping (explicit ChangeState still updates state).
        let forced = forced_req.filter(|n| !states_off.contains(n)).and_then(|n| State::from_name(&n));
        let change = if !evaluate_state_machine {
            match forced {
                Some(State::Dead) => None,
                Some(st) => hd.hum.force_state(st, &inp),
                None => None,
            }
        } else {
            match forced {
                Some(State::Dead) => None,
                Some(st) => {
                    // ChangeState swaps the state when it is called; the frame's
                    // step then runs on the new state (its update, Studio).
                    let forced = hd.hum.force_state(st, &inp);
                    let o = hd.hum.frame(&inp);
                    match (forced, o.changed) {
                        (Some((from, _)), Some((_, to))) => Some((from, to)),
                        (f, c) => f.or(c),
                    }
                }
                None => {
                    // A state a script disabled (SetStateEnabled false) is never entered.
                    let before = hd.hum.clone();
                    let o = hd.hum.frame(&inp);
                    match o.changed {
                        Some((_, to)) if states_off.contains(to.enum_name()) => {
                            hd.hum = before;
                            hd.hum.timer -= dt;
                            hd.hum.air += dt;
                            None
                        }
                        c => c,
                    }
                }
            }
        };
        drop(controller);
        out.state_change = change;
        if change.is_some() {
            out.limbs_off = true;
        }
        // The timestep arbiter answers for the state this
        // frame ends up in and for this frame's targets (H..0x3c0,
        // written by Studio before the state step). Measured in Studio:
        // the frame PlatformStand begins falls 10·g·h² in 4 ticks (a level-2
        // pair: 12·g·h²), a take-off frame's ticks are single ones, and a
        // 180° turn (target 8π > 17 rad/s) is at level 1 from its first tick
        // (probe T3_turn180_cap10: yaw −1.5283 after 16 ticks; level 2 for
        // that frame gives −1.5675).
        let level = match s.physics.humanoid_body(model) {
            Some(b) => hd.hum.level(
                &b,
                s.physics.floor_static(hd.floor_part),
                s.physics.humanoid_touching_moving(model),
                camera_relative.is_some() && auto_rotate,
            ),
            None => 1,
        };
        if let Some((_, to)) = change {
            ch.state = to;
            ch.ladder_wait = 0;
            // A new state's first speed is always told (Studio fires
            // Running(0) in the frame Landed → Running: feel/traces/studio.log).
            ch.last_speed = -1.0;
        }
        // Humanoid.Running / Swimming / Climbing (Studio, called once a
        // frame from the Humanoid's step Studio after the state step,
        // with the velocity the frame started with): Running (state 8) tells
        // the horizontal speed, Swimming (4) the speed, Climbing (12) the
        // signed vertical velocity. A speed under 0.5 (.rdata Studio) is
        // 0; the signal fires when it left the last told value's ±5 % band
        // (< 0.95 × or > 1.05 ×, .rdata Studio) or changed
        // sign, and that value (H, one for all three) is then the last.
        {
            let sp = match hd.hum.state {
                State::Running => Some(Vec3::new(root_v.x, 0.0, root_v.z).length()),
                State::Swimming => Some(root_v.length()),
                State::Climbing => Some(root_v.y),
                _ => None,
            };
            if let Some(sp) = sp {
                let sp = if sp.abs() < 0.5 { 0.0 } else { sp };
                let last = ch.last_speed;
                let sign = (last < 0.0 && sp > 0.0) || (last > 0.0 && sp < 0.0);
                if sp.abs() < last.abs() * 0.95 || last.abs() * 1.05 < sp.abs() || sign {
                    ch.last_speed = sp;
                    if hd.hum.state == State::Running {
                        out.running_speed = Some(sp);
                    } else {
                        out.move_event = Some((hd.hum.state.enum_name(), sp));
                    }
                }
            }
        }
        let ceiling = hd.hum.state == State::Jumping && {
            let head = doc.find_named(model, "Head").and_then(|h| rustudio_render::scene::vec3_of(doc.prop(h, "Size"))).map(|v| v.y);
            s.physics.jump_ceiling(root_xf.pos, rot, shape.root_size, head, &own)
        };
        let step = StepIn {
            floor: floor.map(|f| f.0),
            full_hip,
            cos_max_slope: inp.cos_max_slope,
            ladder,
            jump_velocity,
            accel_scale: 1.0,
            ceiling,
        };
        // Swimming: round 26's measured swim law (SWIM_* in mech.rs, Studio
        // movement_probe water) on the body; rustudio's water has no
        // buoyancy for the swim force Studio to work against.
        let swim = (hd.hum.state == State::Swimming).then(|| {
            if hd.swim_vy.is_none() {
                hd.swim_vy = Some(root_v.y);
            }
            let flat = Vec3::new(move_dir.x, 0.0, move_dir.z);
            let swim_move = (move_dir.y.abs() * mech::SWIM_FLAT_RATIO >= flat.length() && move_dir.y.abs() > 1e-3)
                .then_some(move_dir * speed);
            let mut walk = match swim_move {
                Some(m) => Vec3::new(m.x, 0.0, m.z),
                None if flat.length() > 1e-4 => flat.normalize() * move_dir.length().max(flat.length()) * speed,
                None => Vec3::ZERO,
            };
            let float = s
                .physics
                .water_top(root_xf.pos)
                .map(|top| ((top - mech::SWIM_SURFACE_GAP - root_xf.pos.y) / mech::SWIM_SURFACE_FADE).clamp(0.0, 1.0))
                .unwrap_or(0.0);
            let drag = mech::WATER_DRAG_PER_PART * shape.parts as f32 / shape.mass.max(1.0);
            let drag_k = mech::SWIM_GAIN / (mech::SWIM_GAIN + drag);
            let jump_v = jump_velocity * mech::JUMP_TAKEOFF_FACTOR;
            let target = if jump_req {
                jump_v
            } else if let Some(m) = swim_move {
                m.y * drag_k
            } else if rig_type == RigType::R6 {
                mech::SWIM_FLOAT_SPEED_R6 * float
            } else {
                mech::SWIM_FLOAT_SPEED * float
            };
            let vy = hd.swim_vy.unwrap_or(0.0);
            let dv = (target - vy) * (1.0 - (-mech::SWIM_GAIN * dt).exp());
            let m = shape.mass.max(1.0);
            let vy = vy + if jump_req { dv } else { dv.clamp(-mech::SWIM_FORCE_MAX / m * dt, mech::SWIM_FORCE_UP_MAX / m * dt) };
            hd.swim_vy = Some(vy);
            walk *= drag_k;
            Vec3::new(walk.x, vy, walk.z)
        });
        if swim.is_none() {
            hd.swim_vy = None;
        }
        if evaluate_state_machine {
            let ctl = HumCtl { hum: hd.hum.clone(), step, floor_part: hd.floor_part, hrp: root, last: Default::default(), level, swim };
            s.physics.set_humanoid_ctl(model, Some(ctl));
        } else {
            s.physics.set_humanoid_ctl(model, None);
        }
        // Freefall's contact friction rule: Head and RootPart.
        let air_parts: Vec<Ref> = [doc.find_named(model, "Head"), Some(root)].into_iter().flatten().collect();
        s.physics.humanoid_air_friction(model, &air_parts, hd.hum.state == State::Freefall);
        // Sitting is a weld into the seat's assembly.
        s.physics.seat_humanoid(model, ch.seat.zip(seat_root));
        let died = matches!(change, Some((_, State::Dead)));
        ch.dynamic = hd;
        if died {
            // Dead (event 0): the server's Health follows and the assembly
            // splits (BreakJointsOnDeath).
            // Set the way a script would on the server, so its HealthChanged and Died
            // fire there too (Studio: the server's Humanoid dies about two frames after
            // the owner's, probe T14srv_parts, lane DEATH).
            let set = self
                .with_side(Side::Server, |rt, _, _| {
                    rt.apply_prop(humanoid, "Health", Variant::Float32(0.0));
                    rt.dispatch();
                })
                .is_some();
            if !set {
                if let Some(inst) = self.doc.dom.get_by_ref_mut(humanoid) {
                    inst.properties.insert(ustr("Health"), Variant::Float32(0.0));
                }
                self.doc.mark_prop(humanoid, ustr("Health"));
            }
            self.record(RepOp::Prop(humanoid, "Health".into()));
            self.kill_character();
            return out;
        }
        if out.limbs_off {
            self.hum_limbs_off(model);
        }
        self.hum_sync_collide(model);
        out
    }

    /// Clears Humanoid.WalkToPart on server and client docs when MoveTo ends or is overridden.
    fn clear_walk_to_part(&mut self, humanoid: Ref) {
        if matches!(self.doc.prop(humanoid, "WalkToPart"), Some(Variant::Ref(r)) if r.is_some()) {
            let set = self
                .with_side(Side::Server, |rt, _, _| {
                    rt.apply_prop(humanoid, "WalkToPart", Variant::Ref(Ref::none()));
                    rt.dispatch();
                })
                .is_some();
            if !set {
                if let Some(inst) = self.doc.dom.get_by_ref_mut(humanoid) {
                    inst.properties.insert(ustr("WalkToPart"), Variant::Ref(Ref::none()));
                }
                self.doc.mark_prop(humanoid, ustr("WalkToPart"));
            }
        }
        let client_ref = self.play.as_ref().and_then(|s| {
            let c = s.map.s2c.get(&humanoid).copied()?;
            let cd = s.other_doc.as_ref()?;
            matches!(cd.prop(c, "WalkToPart"), Some(Variant::Ref(r)) if r.is_some()).then_some(c)
        });
        if let Some(c) = client_ref {
            let set = self
                .with_side(Side::Client, |rt, _, _| {
                    rt.apply_prop(c, "WalkToPart", Variant::Ref(Ref::none()));
                    rt.dispatch();
                })
                .is_some();
            if !set {
                if let Some(cd) = self.play.as_mut().and_then(|s| s.other_doc.as_mut()) {
                    if let Some(inst) = cd.dom.get_by_ref_mut(c) {
                        inst.properties.insert(ustr("WalkToPart"), Variant::Ref(Ref::none()));
                    }
                    cd.mark_prop(c, ustr("WalkToPart"));
                }
            }
        }
    }

    /// On a state change the Humanoid sets its limbs CanCollide false (Studio
    /// probe T17: a limb a script made collide stays so until the next
    /// state change, then is false that frame; the HumanoidRootPart is never
    /// reset), on both copies.
    fn hum_limbs_off(&mut self, model: Ref) {
        let limbs: Vec<Ref> = self
            .doc
            .dom
            .descendants_of(model)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .filter(|i| !matches!(i.name.as_str(), "HumanoidRootPart" | "Head" | "Torso" | "UpperTorso" | "LowerTorso"))
            .filter(|i| rustudio_core::body::is_body_part_name(&i.name))
            .map(|i| i.referent())
            .collect();
        let server_limbs: Vec<Ref> = limbs
            .iter()
            .copied()
            .filter(|&r| matches!(self.doc.prop(r, "CanCollide"), Some(Variant::Bool(true))))
            .collect();
        if !server_limbs.is_empty() {
            let set = self
                .with_side(Side::Server, |rt, _, _| {
                    for &r in &server_limbs {
                        rt.apply_prop(r, "CanCollide", Variant::Bool(false));
                    }
                    rt.dispatch();
                })
                .is_some();
            if !set {
                for r in server_limbs {
                    if let Some(inst) = self.doc.dom.get_by_ref_mut(r) {
                        inst.properties.insert(ustr("CanCollide"), Variant::Bool(false));
                    }
                    self.doc.mark_prop(r, ustr("CanCollide"));
                }
            }
        }
        let client_limbs: Vec<Ref> = self
            .play
            .as_ref()
            .and_then(|s| {
                let cd = s.other_doc.as_ref()?;
                Some(
                    limbs
                        .iter()
                        .filter_map(|r| s.map.s2c.get(r).copied())
                        .filter(|&c| matches!(cd.prop(c, "CanCollide"), Some(Variant::Bool(true))))
                        .collect(),
                )
            })
            .unwrap_or_default();
        if !client_limbs.is_empty() {
            let set = self
                .with_side(Side::Client, |rt, _, _| {
                    for &c in &client_limbs {
                        rt.apply_prop(c, "CanCollide", Variant::Bool(false));
                    }
                    rt.dispatch();
                })
                .is_some();
            if !set {
                if let Some(cd) = self.play.as_mut().and_then(|s| s.other_doc.as_mut()) {
                    for c in client_limbs {
                        if let Some(inst) = cd.dom.get_by_ref_mut(c) {
                            inst.properties.insert(ustr("CanCollide"), Variant::Bool(false));
                        }
                        cd.mark_prop(c, ustr("CanCollide"));
                    }
                }
            }
        }
    }

    /// The colliders follow each part's CanCollide (the owning client's copy).
    fn hum_sync_collide(&mut self, model: Ref) {
        let Some(s) = self.play.as_mut() else { return };
        let mut collide = s
            .character
            .as_mut()
            .map(|ch| std::mem::take(&mut ch.dynamic.scratch_collide))
            .unwrap_or_default();
        collide.clear();
        for i in self.doc.dom.descendants_of(model) {
            if !doc::is_a(&i.class, "BasePart") {
                continue;
            }
            let r = i.referent();
            let client = s.map.s2c.get(&r).and_then(|c| s.other_doc.as_ref().and_then(|cd| cd.prop(*c, "CanCollide")));
            let v = client.or_else(|| self.doc.prop(r, "CanCollide"));
            collide.insert(r, !matches!(v, Some(Variant::Bool(false))));
        }
        s.physics.sync_humanoid_collide(model, &collide);
        collide.clear();
        if let Some(ch) = s.character.as_mut() {
            ch.dynamic.scratch_collide = collide;
        }
    }

    /// Where the SeatWeld holds the root: seat · C0 · C1⁻¹.
    pub(super) fn seat_root_xform(&self) -> Option<Xform> {
        let seat = self.play.as_ref()?.character.as_ref()?.seat?;
        let xf = rustudio_render::scene::xform_of(&self.doc, seat)?;
        let weld = self.doc.find_named(seat, "SeatWeld")?;
        let cf = |k: &str| match self.doc.prop(weld, k) {
            Some(Variant::CFrame(c)) => Xform::from_cframe(&c),
            _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
        };
        use rustudio_engine::ltypes::{cf_inv, cf_mul};
        Some(cf_mul(&cf_mul(&xf, &cf("C0")), &cf_inv(&cf("C1"))))
    }

    /// Builds the character's body when it has none (spawn, a rebuilt world).
    fn ensure_hum_body(&mut self, model: Ref, root: Ref) {
        let mut parts: Vec<(Ref, Xform)> = self
            .doc
            .dom
            .descendants_of(model)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .filter_map(|i| rustudio_render::scene::xform_of(&self.doc, i.referent()).map(|x| (i.referent(), x)))
            .collect();
        // A tool equipped since the last frame still has its parts where they were
        // (Backpack, ReplicatedStorage…): built there, its handle would sit far off
        // the body and drag the centre of mass (and the turn) with it.
        let held: HashMap<Ref, Xform> = self.tool_pose(&parts).into_iter().collect();
        for (r, x) in parts.iter_mut() {
            if let Some(h) = held.get(r) {
                *x = *h;
            }
        }
        let acc_count = self
            .doc
            .dom
            .get_by_ref(model)
            .map(|m| {
                m.children()
                    .iter()
                    .filter(|&&c| self.doc.class_of(c).is_some_and(|k| doc::is_a(&k, "Accoutrement")))
                    .count()
            })
            .unwrap_or(0);
        let needs_acc_sync = self.play.as_ref().is_some_and(|s| {
            let has_late = parts.iter().any(|(r, _)| !s.physics.skip.contains(r));
            let acc_changed = s.character.as_ref().is_some_and(|ch| ch.accessories_seen != acc_count);
            has_late || acc_changed
        });
        if needs_acc_sync {
            let rig_type = self
                .play
                .as_ref()
                .and_then(|s| s.character.as_ref())
                .map(|ch| ch.rig_type)
                .unwrap_or(RigType::R15);
            sync_character_accessories(&mut self.doc, model, rig_type);
            for (r, x) in parts.iter_mut() {
                if let Some(updated) = rustudio_render::scene::xform_of(&self.doc, *r) {
                    if !held.contains_key(r) {
                        *x = updated;
                    }
                }
            }
        }
        let Some(s) = self.play.as_mut() else { return };
        // Claim late descendants before the physics sync. Otherwise the
        // character body can collide with a duplicate in the loose world.
        let late: Vec<Ref> = parts.iter().map(|(r, _)| *r).filter(|r| !s.physics.skip.contains(r)).collect();
        if !late.is_empty() {
            s.physics.skip.extend(late.iter().copied());
            if let Some(ch) = s.character.as_mut() {
                ch.carried.extend(late.iter().copied());
                ch.rig.refresh_attached(&self.doc, model);
                ch.accessories_seen = acc_count;
            }
            s.physics.refresh(late);
        } else if let Some(ch) = s.character.as_mut() {
            if ch.accessories_seen != acc_count {
                ch.rig.refresh_attached(&self.doc, model);
                ch.accessories_seen = acc_count;
            }
        }
        if s.physics.has_humanoid(model) {
            s.physics.refresh_humanoid(&self.doc, model, root, &parts);
            return;
        }
        s.physics.add_humanoid(&self.doc, model, root, &parts);
        if let Some(ch) = s.character.as_mut() {
            ch.last_root = rustudio_render::scene::xform_of(&self.doc, root);
        }
    }

    /// A script's root CFrame / PivotTo written since `hum_pre` read the roots:
    /// in an Animator marker or KeyframeReached handler (Studio steps the
    /// Animator after PreAnimation), in Stepped or PreSimulation, on either side.
    /// The body goes there before the world steps, as a write before the frame
    /// does in `hum_pre`; left alone, `hum_post` wrote the stepped pose over it
    /// and the write was lost: LBG's Savage Fangs puts the character on the ground
    /// from its Land marker (a server `PrimaryPart.CFrame =` as its client
    /// BodyPosition ends), and the character fell the 33 studs instead.
    /// (Each side against its own root as `hum_pre` left it, `hum_roots_seen`:
    /// the client's copy has the server's write only after the frame.)
    pub(super) fn hum_stepped_root(&mut self) {
        let Some((xf, side)) = self.hum_root_moved_since_seen() else { return };
        let Some(s) = self.play.as_mut() else { return };
        let Some(ch) = s.character.as_mut() else { return };
        Self::hum_server_root(ch, &mut s.physics, xf, side);
    }

    /// The root a script moved since `hum_roots_seen` (either side, the
    /// server's write first), and the snapshot taken.
    fn hum_root_moved_since_seen(&mut self) -> Option<(Xform, Side)> {
        let s = self.play.as_mut()?;
        let ch = s.character.as_mut()?;
        let (server_was, client_was) = ch.dynamic.roots_seen.take()?;
        let root = ch.rig.root;
        let client = s.map.s2c.get(&root).and_then(|c| s.other_doc.as_ref().and_then(|cd| rustudio_render::scene::xform_of(cd, *c)));
        let server = rustudio_render::scene::xform_of(&self.doc, root);
        let moved = |now: Option<Xform>, was: Option<Xform>| match (now, was) {
            (Some(n), Some(w)) => ((n.pos - w.pos).length() > 1e-4 || !(n.rot - w.rot).abs_diff_eq(Mat3::ZERO, 1e-4)).then_some(n),
            _ => None,
        };
        // (The body may have just moved to a server write the client copy hasn't
        // had yet: each side against its own value; the server's write first.)
        moved(server, server_was)
            .map(|xf| (xf, Side::Server))
            .or_else(|| {
                (!s.server_authority)
                    .then(|| moved(client, client_was).map(|xf| (xf, Side::Client)))
                    .flatten()
            })
    }

    /// Just before the world steps (after Stepped / PreSimulation's writes reached
    /// it): each side's root as the step starts from. `hum_post` honours a script
    /// write made after this, while the batch is in flight.
    pub(super) fn hum_roots_seen(&mut self) {
        let Some(s) = self.play.as_mut() else { return };
        let Some(ch) = s.character.as_mut() else { return };
        let root = ch.rig.root;
        let client = s.map.s2c.get(&root).and_then(|c| s.other_doc.as_ref().and_then(|cd| rustudio_render::scene::xform_of(cd, *c)));
        let server = rustudio_render::scene::xform_of(&self.doc, root);
        ch.dynamic.roots_seen = Some((server, client));
    }

    /// A frame's batch ran on the solver's workers (scripts and the harness ran
    /// meanwhile) and is about to land: a side whose root differs from what the
    /// step started from (`hum_roots_seen`) had a script move it; `hum_post` puts
    /// the body there. (Before the batch's own poses are written: a character
    /// welded to a seat is moved by the world itself. A step on the calling thread
    /// leaves no such window and never gets here.)
    pub(super) fn hum_script_moves(&mut self) {
        let moved = self.hum_root_moved_since_seen();
        let Some(s) = self.play.as_mut() else { return };
        let Some(ch) = s.character.as_mut() else { return };
        ch.dynamic.script_root = moved;
    }

    /// After the Animator and Stepped: the colliders follow the animated
    /// pose (no sweep, no velocity: SPEC §1.4).
    pub(super) fn hum_pose(&mut self) {
        let transforms = self.joint_transforms();
        let ident = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
        // The equipped tool's parts ride the hand (the RightGrip weld): their
        // colliders follow it relative to the root like the rig's, at rest too,
        // so the assembly's mass and centre of mass count the tool where it is
        // held, not where its parts were before it was equipped.
        let (mut local_map, mut rest_map) = match self.play.as_mut().and_then(|s| s.character.as_mut()) {
            Some(ch) => (
                std::mem::take(&mut ch.dynamic.scratch_local),
                std::mem::take(&mut ch.dynamic.scratch_rest),
            ),
            None => return,
        };
        local_map.clear();
        rest_map.clear();
        {
            let Some(ch) = self.play.as_ref().and_then(|s| s.character.as_ref()) else { return };
            let mut local = ch.rig.solve(ident, &transforms);
            let mut rest = ch.rig.solve(ident, &ch.dynamic.empty_transforms);
            local.extend(self.tool_pose(&local));
            rest.extend(self.tool_pose(&rest));
            local_map.extend(local);
            rest_map.extend(rest);
        }
        let Some(s) = self.play.as_mut() else { return };
        let Some(ch) = s.character.as_mut() else { return };
        s.physics.set_humanoid_pose(ch.model, &local_map, &rest_map);
        local_map.clear();
        rest_map.clear();
        ch.dynamic.scratch_local = local_map;
        ch.dynamic.scratch_rest = rest_map;
        ch.dynamic.transforms = transforms;
    }

    /// After the world steps: the body's pose written to both DataModels,
    /// FloorMaterial, the Running / Climbing / Swimming speed events.
    pub(super) fn hum_post(&mut self, out: &mut HumFrameOut) {
        let Some(s) = self.play.as_mut() else { return };
        let Some(ch) = s.character.as_mut() else { return };
        let model = ch.model;
        if let Some(c) = s.physics.humanoid_ctl(model) {
            ch.dynamic.hum = c.hum.clone();
        }
        let Some((mut root_xf, v, _w)) = s.physics.humanoid_root(model) else { return };
        // A script moved the root while the world stepped (a server Script or
        // LocalScript resumed between stepHumanoid and the publish, the
        // harness's --luau): its CFrame wins and the body goes there instead of
        // the stepped pose being written over it. Studio keeps a server CFrame /
        // PivotTo of the player's character on both sides: the server tracks the        // CFrame revision it sent, the client acks it and owner poses older than        // the ack are dropped before they reach the body. The server's write is checked first for the same reason.
        ch.dynamic.roots_seen = None;
        if let Some((xf, side)) = ch.dynamic.script_root.take() {
            if side == Side::Client {
                if !s.server_authority {
                    s.physics.teleport_humanoid(model, &xf);
                    root_xf = xf;
                }
            } else {
                ch.dynamic.deferred_server_root = Some(xf);
            }
        }
        ch.rig.refresh_bone_attachments(&self.doc);
        let pose = ch.rig.solve(root_xf, &ch.dynamic.transforms);
        // (the server copy keeps a server write until the body has gone there,
        // `hum_server_root`; the stepped pose is the client's)
        let server_pose = ch.dynamic.deferred_server_root.map(|xf| ch.rig.solve(xf, &ch.dynamic.transforms));
        ch.last_root = Some(root_xf);
        ch.body.pos = root_xf.pos - Vec3::Y * ch.root_lift;
        ch.yaw = rustudio_physics::humanoid::yaw_of_look(-root_xf.rot.z_axis);
        ch.velocity = s.physics.humanoid_com_velocity(model).unwrap_or(v);
        ch.body.grounded = ch.dynamic.had_floor;
        let state = ch.state;
        // Humanoid.FloorMaterial: the floor's material in the floor states,
        // else Air (Seated, PlatformStanding, FallingDown…).
        let floor = match ch.dynamic.floor_part.filter(|_| senses_floor(state) && ch.dynamic.had_floor) {
            None => mech::MATERIAL_AIR,
            Some(p) if self.doc.class_of(p).is_some_and(|k| k == "Terrain") => s
                .physics
                .terrain_material_under(root_xf.pos - Vec3::Y * (ch.shape.hip + ch.shape.root_size.y * 0.5) + Vec3::Y * 0.1)
                .and_then(|m| rustudio_engine::ltypes::LEnumItem::from_name("Material", rustudio_core::terrain::material_name(m)))
                .map(|e| e.value)
                .unwrap_or(256),
            // (A part only the client has: its document's.)
            Some(p) => rustudio_render::scene::enum_u32(self.doc.prop(p, "Material"))
                .or_else(|| s.other_doc.as_ref().and_then(|cd| rustudio_render::scene::enum_u32(cd.prop(p, "Material"))))
                .unwrap_or(256),
        };
        if floor != ch.floor_material {
            ch.floor_material = floor;
            out.floor_changed = Some(floor);
        }
        out.touches = Some(s.physics.humanoid_touching(model));
        let fell = root_xf.pos.y < s.physics.fallen_height;
        let mut pose = pose;
        pose.extend(self.tool_pose(&pose));
        let server_pose = server_pose.map(|mut p| {
            p.extend(self.tool_pose(&p));
            p
        });
        let client_tool = self.client_tool_pose(&pose);
        if let Some(s) = self.play.as_mut() {
            s.write_pose_all_clients(&pose);
            if let Some(cdoc) = s.other_doc.as_mut() {
                rig::write_pose(cdoc, &client_tool, None);
            }
        }
        rig::write_pose(&mut self.doc, server_pose.as_ref().unwrap_or(&pose), None);
        let humanoid = out.humanoid;
        if let Some(m) = out.floor_changed {
            let v = Variant::Enum(rbx_dom_weak::types::Enum::from_u32(m));
            let set = self
                .with_side(Side::Server, |rt, _, _| {
                    rt.apply_prop(humanoid, "FloorMaterial", v.clone());
                    rt.dispatch();
                })
                .is_some();
            if !set {
                if let Some(inst) = self.doc.dom.get_by_ref_mut(humanoid) {
                    inst.properties.insert(ustr("FloorMaterial"), v.clone());
                }
                self.doc.mark_prop(humanoid, ustr("FloorMaterial"));
            }
            self.record(RepOp::Prop(humanoid, "FloorMaterial".into()));
            let n_clients = self.play.as_ref().map(|p| p.clients.len()).unwrap_or(0);
            let saved_loaded = self.play.as_ref().map(|p| p.loaded_client).unwrap_or(0);
            for idx in 0..n_clients {
                if let Some(s) = self.play.as_mut() {
                    s.swap_loaded_client(idx);
                }
                let ch = self.play.as_ref().and_then(|s| s.map.s2c.get(&humanoid).copied());
                if let Some(c) = ch {
                    let cset = self
                        .with_side(Side::Client, |rt, _, _| {
                            rt.apply_prop(c, "FloorMaterial", v.clone());
                            rt.dispatch();
                        })
                        .is_some();
                    if !cset {
                        if let Some(cdoc) = self.play.as_mut().and_then(|s| s.other_doc.as_mut()) {
                            if let Some(inst) = cdoc.dom.get_by_ref_mut(c) {
                                inst.properties.insert(ustr("FloorMaterial"), v.clone());
                            }
                            cdoc.mark_prop(c, ustr("FloorMaterial"));
                        }
                    }
                }
            }
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(saved_loaded);
            }
        }
        if fell {
            self.with_side(Side::Server, |rt, _, _| {
                rt.apply_prop(humanoid, "Health", Variant::Float32(0.0));
                rt.dispatch();
            });
            self.record(RepOp::Prop(humanoid, "Health".into()));
            self.kill_character();
        }
    }
}

#[cfg(test)]
mod anchored_root_tests {
    use crate::game::Game;
    use rustudio_engine::runtime::{RunMode, Side};

    /// Studio 0.747: a server PivotTo of the player's character with its
    /// HumanoidRootPart Anchored stays where it was put (5 studs up, in
    /// Freefall) while anchored; unanchored it falls back to the floor. The
    /// controller used to drop it (and walk it) regardless of Anchored.
    #[test]
    fn anchored_root_holds_the_character() {
        let mut game = Game::new(None);
        game.start_play(RunMode::Play, &mut (), false, None);
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr, "no player")
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 120);
        let found = game.run_luau(Side::Server, r#"
            local plr = game:GetService("Players"):GetPlayers()[1]
            local ch = plr and plr.Character
            assert(ch and ch:FindFirstChild("HumanoidRootPart"), "no character")
            local root = ch.HumanoidRootPart
            _G.anch = { root = root, y0 = root.Position.Y }
            root.Anchored = true
            ch:PivotTo(root.CFrame + Vector3.new(30, 5, 0))
            _G.anch.y1 = root.Position.Y
        "#);
        assert_eq!(found, None);
        tick(&mut game, 90);
        assert_eq!(
            game.run_luau(Side::Server, "local a = _G.anch; assert(math.abs(a.root.Position.Y - a.y1) < 1e-3, 'moved to ' .. a.root.Position.Y)"),
            None
        );
        assert_eq!(game.run_luau(Side::Server, "_G.anch.root.Anchored = false"), None);
        tick(&mut game, 120);
        assert_eq!(
            game.run_luau(Side::Server, "local a = _G.anch; assert(a.root.Position.Y < a.y1 - 4, 'stayed at ' .. a.root.Position.Y)"),
            None
        );
    }

    /// A character welded by a Motor6D to a moving Anchored part stays locked
    /// to that part (no gravity drop) and begins falling once the weld is destroyed.
    #[test]
    fn welded_to_anchored_part_holds_the_character() {
        let mut game = Game::new(None);
        game.start_play(RunMode::Play, &mut (), false, None);
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 60);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                local root = plr.Character.HumanoidRootPart
                local craft = Instance.new("Part")
                craft.Name = "Craft"
                craft.Anchored = true
                craft.CanCollide = false
                craft.Size = Vector3.new(10, 4, 10)
                craft.CFrame = CFrame.new(100, 400, 100)
                craft.Parent = workspace
                root.CFrame = craft.CFrame
                local w = Instance.new("Motor6D")
                w.Name = "CraftWeld"
                w.Part0 = craft
                w.Part1 = root
                w.Parent = root
                _G.craft = { craft = craft, root = root, weld = w }
            "#),
            None
        );
        for step in 1..=60 {
            let x = 100.0 + step as f32 * 2.0;
            assert_eq!(
                game.run_luau(Side::Server, &format!("_G.craft.craft.CFrame = CFrame.new({x}, 400, 100)")),
                None
            );
            tick(&mut game, 1);
        }
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local d = (_G.craft.root.Position - _G.craft.craft.Position).Magnitude
                assert(d < 0.1, "drifted from anchored craft: " .. d .. " pos=" .. tostring(_G.craft.root.Position))
                _G.craft.weld:Destroy()
            "#),
            None
        );
        tick(&mut game, 60);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                assert(_G.craft.root.Position.Y < 380, "did not fall after weld destroyed: " .. _G.craft.root.Position.Y)
            "#),
            None
        );
    }

    /// A LocalScript mutating a replicated VectorForce on its own character
    /// (e.g. skydiving FlightForce) drives the character's velocity, matching Studio.
    #[test]
    fn client_edits_to_replicated_character_vector_force_act() {
        let mut game = Game::new(None);
        game.start_play(RunMode::Play, &mut (), false, None);
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                local att = Instance.new("Attachment"); att.Name = "Center"; att.Parent = root
                local vf = Instance.new("VectorForce")
                vf.Name = "FlightForce"
                vf.Attachment0 = att
                vf.RelativeTo = Enum.ActuatorRelativeTo.World
                vf.Force = Vector3.new(0, 0, 0)
                vf.Enabled = true
                vf.Parent = root
                root.CFrame = CFrame.new(0, 500, 0)
                _G.root = root
            "#),
            None
        );
        tick(&mut game, 5);
        // Client sets upward VectorForce countering gravity with +50 studs/s^2 net upward accel.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local root = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart
                local vf = root:WaitForChild("FlightForce")
                local mass = root.AssemblyMass
                vf.Force = Vector3.new(0, mass * workspace.Gravity + mass * 50, 0)
            "#),
            None
        );
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local vy = _G.root.AssemblyLinearVelocity.Y
                assert(vy > 5, "client VectorForce did not reverse freefall: vy=" .. vy)
            "#),
            None
        );
    }
}

#[cfg(test)]
mod presim_mover_tests {
    use crate::game::Game;
    use rustudio_engine::runtime::{RunMode, Side};

    /// Studio (probe T26_presim_echo, Studio 2026-11-19): a client's LinearVelocity on
    /// its character, set in RunService.PreSimulation, is solved in that frame's world
    /// steps: PostSimulation reads the write back (6 / 12 on alternate frames, 12.2 /
    /// 6.15 with the Humanoid's floor forces). rustudio read the client's movers before
    /// PreSimulation fired, so it solved the frame before's write (12 → 6.35, 6 →
    /// 11.65), which made Place A' pmove friction act at half rate.
    #[test]
    fn presimulation_mover_write_is_solved_that_frame() {
        let mut game = Game::new(None);
        game.start_play(RunMode::Play, &mut (), false, None);
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr, "no player")
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 120);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local RunService = game:GetService("RunService")
                local ch = game:GetService("Players").LocalPlayer.Character
                assert(ch and ch:FindFirstChild("HumanoidRootPart"), "no character")
                local root = ch.HumanoidRootPart
                ch:FindFirstChildOfClass("Humanoid").WalkSpeed = 0
                local att = Instance.new("Attachment")
                att.Parent = root
                local lv = Instance.new("LinearVelocity")
                lv.Attachment0 = att
                lv.RelativeTo = Enum.ActuatorRelativeTo.World
                lv.VelocityConstraintMode = Enum.VelocityConstraintMode.Plane
                lv.PrimaryTangentAxis = Vector3.xAxis
                lv.SecondaryTangentAxis = Vector3.zAxis
                lv.ForceLimitsEnabled = false
                lv.Parent = root
                local k, wrote = 0, 0
                _G.echo = {}
                RunService.PreSimulation:Connect(function()
                    k += 1
                    wrote = if k % 2 == 0 then 12 else 6
                    lv.PlaneVelocity = Vector2.new(0, -wrote)
                end)
                RunService.PostSimulation:Connect(function()
                    if k > 0 then
                        table.insert(_G.echo, { k, wrote, -root.AssemblyLinearVelocity.Z })
                    end
                end)
            "#),
            None
        );
        tick(&mut game, 40);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local rows = _G.echo
                assert(#rows >= 30, "only " .. #rows .. " frames")
                local near, bad = 0, {}
                for i = 2, #rows do
                    local w, prev, got = rows[i][2], rows[i - 1][2], rows[i][3]
                    if math.abs(got - w) < math.abs(got - prev) and math.abs(got - w) < 1 then
                        near += 1
                    elseif #bad < 4 then
                        table.insert(bad, string.format("frame %d wrote %g read %.3f", rows[i][1], w, got))
                    end
                end
                assert(near == #rows - 1, near .. " / " .. (#rows - 1) .. " frames read their own write; " .. table.concat(bad, ", "))
            "#),
            None
        );
    }
}

#[cfg(test)]
mod script_moves_player_character_tests {
    use crate::game::Game;
    use rustudio_engine::runtime::{RunMode, Side};

    fn playing() -> (Game, egui::Context) {
        let mut game = Game::new(None);
        game.start_play(RunMode::Play, &mut (), false, None);
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        (game, ctx)
    }

    fn tick(game: &mut Game, ctx: &egui::Context, n: usize) {
        for _ in 0..n {
            game.play_tick(ctx, 1.0 / 60.0, &mut (), true, false);
        }
    }

    /// Studio 0.748 (a test place): a server `HumanoidRootPart.CFrame =`
    /// on the player's character stays where it was put on the server and the
    /// owning client. A write that landed
    /// while the world's batch was in flight was overwritten by the stepped pose
    /// (`hum_post`): the character snapped back to where it stood.
    #[test]
    fn server_cframe_of_the_player_character_sticks() {
        let (mut game, ctx) = playing();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr, "no player")
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 120);
        // Enough falling loose parts that the world steps on the solver's workers
        // (`Physics::step_pool`): the write below lands while that batch is in flight.
        assert_eq!(
            game.run_luau(Side::Server, r#"
                for i = 0, 99 do
                    local p = Instance.new("Part")
                    p.Size = Vector3.new(1, 1, 1)
                    p.Position = Vector3.new(-200 + (i % 10) * 8, 300, -200 + (i // 10) * 8)
                    p.Parent = workspace
                end
            "#),
            None
        );
        tick(&mut game, &ctx, 5);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                _G.tp = Vector3.new(40, root.Position.Y, 40)
                root.CFrame = CFrame.new(_G.tp)
            "#),
            None
        );
        // The server keeps it every frame; the client copy has it once the frame
        // in flight is published (an idle direct step skips a display while its
        // batch runs, so how many ticks that takes depends on the machine), and
        // keeps it from then on.
        // Ticks don't wait for the workers: on a slow, busy machine (CI's
        // macOS Intel runner) 120 back-to-back ticks can all run before the
        // batch is published, so wait in wall-clock time (up to ~10 s) and
        // then check 60 more frames.
        let mut client_since = None;
        let mut n = 0;
        while client_since.map_or(n < 2000, |s| n < s + 60) {
            n += 1;
            tick(&mut game, &ctx, 1);
            if client_since.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(
                game.run_luau(Side::Server, r#"
                    local p = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart.Position
                    local d = (p - _G.tp) * Vector3.new(1, 0, 1)
                    assert(d.Magnitude < 0.5, "server root at " .. tostring(p) .. ", put at " .. tostring(_G.tp))
                "#),
                None,
                "server after {n} frames"
            );
            let client = game.run_luau(Side::Client, r#"
                local p = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart.Position
                local d = (p - Vector3.new(40, 0, 40)) * Vector3.new(1, 0, 1)
                assert(d.Magnitude < 0.5, "client root at " .. tostring(p))
            "#);
            match (client, client_since) {
                (None, None) => client_since = Some(n),
                (Some(e), Some(since)) => panic!("client lost it after {n} frames (had it from {since}): {e}"),
                _ => {}
            }
        }
        assert!(client_since.is_some(), "the client never had the server's CFrame");
    }

    /// Roblox (LBG's Savage Fangs, a client-side cutscene over an R6 character):
    /// a BodyPosition with P 160, D 22, MaxForce 1e5 that the owning client puts
    /// in its HumanoidRootPart lifts the character 33 studs in about a third of a
    /// second (a PD controller on the assembly's acceleration), and the server's
    /// view follows; a server `PrimaryPart.CFrame =` while that client mover is
    /// gone again drops the character to the ground at once on both sides, and
    /// a later server CFrame write while a client BodyVelocity drives the
    /// character forward is kept too (the move's teleports on a miss / grab).
    #[test]
    fn client_body_position_lifts_the_character_quickly_and_server_cframes_stick() {
        let (mut game, ctx) = playing();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr, "no player")
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 150);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local RunService = game:GetService("RunService")
                local ch = game:GetService("Players").LocalPlayer.Character
                assert(ch and ch:FindFirstChild("HumanoidRootPart"), "no character")
                local root = ch.HumanoidRootPart
                _G.y0 = root.Position.Y
                _G.ys = {}
                local bp = Instance.new("BodyPosition")
                bp.D = 22
                bp.P = 160
                bp.MaxForce = Vector3.new(1e5, 1e5, 1e5)
                bp.Position = (root.CFrame * CFrame.new(0, 33, 0)).Position
                bp.Parent = root
                _G.bp = bp
                RunService.Heartbeat:Connect(function()
                    table.insert(_G.ys, root.Position.Y - _G.y0)
                end)
            "#),
            None
        );
        // 0.5 s: Roblox is at the goal (a hair of overshoot) after ~0.35 s.
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ys = _G.ys
                local rows = {}
                for i = 1, #ys, 3 do table.insert(rows, string.format("%.1f", ys[i])) end
                local at20 = ys[20] or 0
                assert(at20 > 28 and at20 < 38, "client rose " .. string.format("%.1f", at20) .. " studs in 20 frames; per 3 frames: " .. table.concat(rows, " "))
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                _G.hi = root.Position.Y
            "#),
            None
        );
        // the server's copy of the client-owned character is up there too
        let mut server_up = false;
        for _ in 0..30 {
            tick(&mut game, &ctx, 1);
            if game.run_luau(Side::Server, r#"
                local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                assert(root.Position.Y > _G.hi - 1 and root.Position.Y > 20, "server sees Y " .. root.Position.Y)
            "#).is_none() {
                server_up = true;
                break;
            }
        }
        assert!(server_up, "the server never saw the character up");
        // Land marker: the client removes its BodyPosition, the server puts the
        // character on the ground in the same frame (Utils.SetCFrame, server set).
        assert_eq!(game.run_luau(Side::Client, "_G.bp:Destroy() _G.bp = nil"), None);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local ch = game:GetService("Players"):GetPlayers()[1].Character
                local root = ch.HumanoidRootPart
                _G.ground = Vector3.new(root.Position.X + 10, 3.5, root.Position.Z + 10)
                ch.PrimaryPart.CFrame = CFrame.new(_G.ground)
            "#),
            None
        );
        for n in 1..=12 {
            tick(&mut game, &ctx, 1);
            assert_eq!(
                game.run_luau(Side::Server, r#"
                    local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                    assert((root.Position - _G.ground).Magnitude < 2, "server root at " .. tostring(root.Position) .. ", put at " .. tostring(_G.ground))
                "#),
                None,
                "server {n} frames after the drop"
            );
        }
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local root = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart
                assert(root.Position.Y < _G.y0 + 2, "client root still at Y " .. root.Position.Y .. " 12 frames after the server dropped it to the ground")
            "#),
            None
        );
        // Grab marker: a client BodyVelocity (MaxForce 85000, 44 studs/s forward),
        // then the server teleports the character 30 studs ahead on a miss.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local root = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart
                local bv = Instance.new("BodyVelocity")
                bv.MaxForce = Vector3.new(85000, 85000, 85000)
                bv.Velocity = root.CFrame.LookVector * 44
                bv.Parent = root
                _G.bv = bv
            "#),
            None
        );
        tick(&mut game, &ctx, 20);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local root = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart
                local v = root.AssemblyLinearVelocity * Vector3.new(1, 0, 1)
                assert(v.Magnitude > 35, "client drives at " .. v.Magnitude .. " studs/s under a 44 studs/s BodyVelocity")
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local ch = game:GetService("Players"):GetPlayers()[1].Character
                local root = ch.HumanoidRootPart
                _G.tp = (root.CFrame * CFrame.new(0, 0, -30)).Position
                ch.PrimaryPart.CFrame = CFrame.new(_G.tp) * root.CFrame.Rotation
            "#),
            None
        );
        assert_eq!(game.run_luau(Side::Client, "_G.bv:Destroy() _G.bv = nil"), None);
        let mut client_there = false;
        for n in 1..=12 {
            tick(&mut game, &ctx, 1);
            assert_eq!(
                game.run_luau(Side::Server, r#"
                    local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                    assert((root.Position - _G.tp).Magnitude < 6, "server root at " .. tostring(root.Position) .. ", teleported to " .. tostring(_G.tp))
                "#),
                None,
                "server {n} frames after the teleport"
            );
            if !client_there {
                // (the client reads the server's goal through an attribute)
                assert_eq!(game.run_luau(Side::Server, r#"workspace:SetAttribute("tp", _G.tp)"#), None);
                client_there = game.run_luau(Side::Client, r#"
                    local root = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart
                    local tp = workspace:GetAttribute("tp")
                    assert(tp and (root.Position - tp).Magnitude < 6, "client root at " .. tostring(root.Position) .. ", server teleported to " .. tostring(tp))
                "#).is_none();
            }
        }
        assert!(client_there, "the client never arrived at the server's teleport");
    }

    /// Roblox: a server `PrimaryPart.CFrame =` on the player's character made
    /// from a RunService.Stepped handler (or an AnimationTrack marker, which the
    /// Animator fires in the same place of the frame: LBG's Savage Fangs lands the
    /// character from its Land marker) holds, like one made before the frame.
    /// The write came after the Humanoid step had read the root and before the
    /// world stepped: the stepped pose was written over it and the character
    /// stayed where it was (33 studs up, falling from there).
    #[test]
    fn server_cframe_from_a_stepped_handler_sticks() {
        let (mut game, ctx) = playing();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr, "no player")
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 120);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local ch = game:GetService("Players"):GetPlayers()[1].Character
                local root = ch.HumanoidRootPart
                _G.tp = Vector3.new(root.Position.X + 25, root.Position.Y, root.Position.Z + 25)
                game:GetService("RunService").Stepped:Once(function()
                    ch.PrimaryPart.CFrame = CFrame.new(_G.tp)
                    _G.wrote = true
                end)
            "#),
            None
        );
        let mut client_there = false;
        for n in 1..=15 {
            tick(&mut game, &ctx, 1);
            assert_eq!(
                game.run_luau(Side::Server, r#"
                    assert(_G.wrote, "Stepped never fired")
                    local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                    local d = (root.Position - _G.tp) * Vector3.new(1, 0, 1)
                    assert(d.Magnitude < 0.5, "server root at " .. tostring(root.Position) .. ", put at " .. tostring(_G.tp))
                "#),
                None,
                "server {n} frames after the Stepped write"
            );
            if !client_there {
                assert_eq!(game.run_luau(Side::Server, r#"workspace:SetAttribute("tp", _G.tp)"#), None);
                client_there = game.run_luau(Side::Client, r#"
                    local root = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart
                    local tp = workspace:GetAttribute("tp")
                    local d = (root.Position - tp) * Vector3.new(1, 0, 1)
                    assert(tp and d.Magnitude < 0.5, "client root at " .. tostring(root.Position) .. ", server put it at " .. tostring(tp))
                "#).is_none();
            }
        }
        assert!(client_there, "the client never had the server's CFrame");
    }

    /// Roblox (LBG's Savage Fangs' Land marker): the server fires the client
    /// a RemoteEvent on which it destroys the BodyPosition holding its
    /// character 30 studs up, then (same handler) sets the character's CFrame
    /// to the ground. The owner gets both in that order: the character is on
    /// the ground from then on. The body went to the server's CFrame before
    /// the client had the event, with the BodyPosition still on it for one
    /// step: 30 studs from its goal, it threw the character back up.
    #[test]
    fn server_cframe_behind_a_fire_client_lands_the_character_for_good() {
        let (mut game, ctx) = playing();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr, "no player")
                if not plr.Character then plr:LoadCharacter() end
                local re = Instance.new("RemoteEvent")
                re.Name = "SF"
                re.Parent = game:GetService("ReplicatedStorage")
            "#),
            None
        );
        tick(&mut game, &ctx, 120);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local root = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart
                local bp = Instance.new("BodyPosition")
                bp.D = 22
                bp.P = 160
                bp.MaxForce = Vector3.new(1e5, 1e5, 1e5)
                bp.Position = root.Position + Vector3.new(0, 30, 0)
                bp.Parent = root
                _G.y0 = root.Position.Y
                _G.ymax_after = nil
                game:GetService("ReplicatedStorage"):WaitForChild("SF").OnClientEvent:Connect(function()
                    bp:Destroy()
                    _G.ended = true
                end)
                game:GetService("RunService").Heartbeat:Connect(function()
                    if _G.ended then
                        _G.ymax_after = math.max(_G.ymax_after or 0, root.Position.Y)
                    end
                end)
            "#),
            None
        );
        tick(&mut game, &ctx, 40);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local root = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart
                assert(root.Position.Y > _G.y0 + 25, "client only rose to " .. root.Position.Y - _G.y0)
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                local ch = plr.Character
                _G.ground = Vector3.new(ch.HumanoidRootPart.Position.X, 3.5, ch.HumanoidRootPart.Position.Z)
                game:GetService("RunService").Stepped:Once(function()
                    game:GetService("ReplicatedStorage").SF:FireClient(plr)
                    ch.PrimaryPart.CFrame = CFrame.new(_G.ground)
                end)
            "#),
            None
        );
        for n in 1..=30 {
            tick(&mut game, &ctx, 1);
            assert_eq!(
                game.run_luau(Side::Server, r#"
                    local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                    assert((root.Position - _G.ground).Magnitude < 2.5, "server root at " .. tostring(root.Position) .. ", put at " .. tostring(_G.ground))
                "#),
                None,
                "server {n} frames after the landing"
            );
        }
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local root = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart
                assert(_G.ended, "the client never got the event")
                assert(root.Position.Y < _G.y0 + 1.5, "client root at Y " .. root.Position.Y .. " half a second after the landing (stood at " .. _G.y0 .. ")")
                assert(_G.ymax_after < _G.y0 + 8, "the client went back up to Y " .. _G.ymax_after .. " after the landing (stood at " .. _G.y0 .. ")")
            "#),
            None
        );
    }

    #[test]
    fn local_character_falls_through_a_streamed_out_floor() {
        use rbx_dom_weak::types::{Enum, Variant};
        use rbx_dom_weak::ustr;

        let mut game = Game::new(None);
        let ws = game.doc.workspace().unwrap();
        let props = &mut game.doc.dom.get_by_ref_mut(ws).unwrap().properties;
        props.insert(ustr("StreamingEnabled"), Variant::Bool(true));
        props.insert(ustr("StreamingMinRadius"), Variant::Int32(64));
        props.insert(ustr("StreamingTargetRadius"), Variant::Int32(128));
        props.insert(ustr("StreamOutBehavior"), Variant::Enum(Enum::from_u32(2)));
        game.start_play(RunMode::Play, &mut (), false, None);
        let ctx = egui::Context::default();
        tick(&mut game, &ctx, 120);
        assert_eq!(game.run_luau(Side::Client, r#"
            assert(workspace.Baseplate)
            assert(game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Y > 0)
        "#), None);
        assert_eq!(game.run_luau(Side::Server, r#"
            local focus = Instance.new("Part")
            focus.Anchored = true
            focus.Position = Vector3.new(4096, 5, 0)
            focus.Parent = workspace
            game.Players:GetPlayers()[1].ReplicationFocus = focus
        "#), None);
        tick(&mut game, &ctx, 350);
        assert_eq!(game.run_luau(Side::Client, r#"
            assert(not workspace:FindFirstChild("Baseplate"))
            assert(game.Players.LocalPlayer.Character.HumanoidRootPart.Position.Y < -10)
        "#), None);
        assert_eq!(game.run_luau(Side::Server, "assert(workspace.Baseplate.CanCollide)"), None);
    }

    /// Studio 0.748 (a test place's dungeon door: the server fires a RemoteEvent and
    /// the player's LocalScript sets the door's CanCollide false for 2 s): the
    /// player walks through the door, which the server still has solid. The owning
    /// client simulates its character against its own copy of the world.
    /// rustudio's character stopped against the server's door.
    #[test]
    fn client_cancollide_false_lets_the_player_through() {
        let (mut game, ctx) = playing();
        tick(&mut game, &ctx, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, &ctx, 120);
        // A wall 12 studs ahead (+X), solid on the server.
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local root = game:GetService("Players"):GetPlayers()[1].Character.HumanoidRootPart
                local wall = Instance.new("Part")
                wall.Name = "Door"
                wall.Anchored = true
                wall.Size = Vector3.new(1, 20, 30)
                wall.CFrame = CFrame.new(root.Position + Vector3.new(12, 5, 0))
                wall.Parent = workspace
            "#),
            None
        );
        tick(&mut game, &ctx, 10);
        let walk = r#"
            local ch = game:GetService("Players").LocalPlayer.Character
            ch.Humanoid:MoveTo(workspace.Door.Position * Vector3.new(1, 0, 1) + Vector3.new(15, ch.HumanoidRootPart.Position.Y, 0))
        "#;
        let past = r#"
            local x = game:GetService("Players").LocalPlayer.Character.HumanoidRootPart.Position.X
            return x > workspace.Door.Position.X + 1
        "#;
        // Solid on both sides: it stops at the wall.
        assert_eq!(game.run_luau(Side::Client, walk), None);
        tick(&mut game, &ctx, 90);
        assert_eq!(
            game.run_luau(Side::Client, &format!("assert(not (function() {past} end)(), 'walked through a solid wall')")),
            None
        );
        // The client opens it: through.
        assert_eq!(game.run_luau(Side::Client, &format!("workspace.Door.CanCollide = false {walk}")), None);
        tick(&mut game, &ctx, 90);
        assert_eq!(
            game.run_luau(Side::Client, &format!("assert((function() {past} end)(), 'stopped at the door the client opened')")),
            None
        );
        // The server still has it solid.
        assert_eq!(game.run_luau(Side::Server, "assert(workspace.Door.CanCollide)"), None);
    }
}

#[cfg(test)]
mod accessory_placement_tests {
    use super::*;
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    fn cf_xf(pos: Vec3, rot: Mat3) -> Variant {
        Variant::CFrame(Xform { pos, rot }.to_cframe())
    }

    fn xf_mul(a: &Xform, b: &Xform) -> Xform {
        Xform { pos: a.pos + a.rot * b.pos, rot: a.rot * b.rot }
    }

    #[test]
    fn hair_attachment_exact_world_placement_and_r15_head_scale() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let ws = dom.insert(root, InstanceBuilder::new("Workspace"));
        let model = dom.insert(ws, InstanceBuilder::new("Model").with_name("Avatar"));
        let hum = dom.insert(
            model,
            InstanceBuilder::new("Humanoid")
                .with_name("Humanoid")
                .with_property("AutomaticScalingEnabled", Variant::Bool(true)),
        );
        dom.insert(
            hum,
            InstanceBuilder::new("NumberValue")
                .with_name("HeadScale")
                .with_property("Value", Variant::Float64(1.5)),
        );

        let head_rot = Mat3::from_rotation_y(std::f32::consts::FRAC_PI_4);
        let head_xf = Xform { pos: Vec3::new(2.0, 5.0, -3.0), rot: head_rot };
        // Head already scaled 1.5x from OriginalSize (1.2, 1.2, 1.2) -> (1.8, 1.8, 1.8),
        // with HairAttachment scaled 1.5x to (0, 0.9, 0).
        let head = dom.insert(
            model,
            InstanceBuilder::new("MeshPart")
                .with_name("Head")
                .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(1.8, 1.8, 1.8)))
                .with_property("CFrame", Variant::CFrame(head_xf.to_cframe())),
        );
        dom.insert(
            head,
            InstanceBuilder::new("Vector3Value")
                .with_name("OriginalSize")
                .with_property("Value", Variant::Vector3(rbx_dom_weak::types::Vector3::new(1.2, 1.2, 1.2))),
        );
        let char_hair_att_xf = Xform {
            pos: Vec3::new(0.0, 0.9, 0.0),
            rot: Mat3::from_rotation_x(0.1),
        };
        dom.insert(
            head,
            InstanceBuilder::new("Attachment")
                .with_name("HairAttachment")
                .with_property("CFrame", Variant::CFrame(char_hair_att_xf.to_cframe())),
        );

        // Unscaled Hair Accessory with Handle + HairAttachment + inverted AccessoryWeld.
        let acc = dom.insert(model, InstanceBuilder::new("Accessory").with_name("TestHair"));
        let handle = dom.insert(
            acc,
            InstanceBuilder::new("MeshPart")
                .with_name("Handle")
                .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(2.0, 2.0, 2.0)))
                .with_property("CFrame", cf_xf(Vec3::ZERO, Mat3::IDENTITY)),
        );
        let handle_att_rot = Mat3::from_rotation_z(-0.2);
        let handle_att = dom.insert(
            handle,
            InstanceBuilder::new("Attachment")
                .with_name("HairAttachment")
                .with_property("CFrame", cf_xf(Vec3::new(0.0, 0.4, 0.1), handle_att_rot)),
        );
        // Simulate an inverted AccessoryWeld (Part0 = Head, Part1 = Handle) with stale C0/C1.
        let weld = dom.insert(
            handle,
            InstanceBuilder::new("Weld")
                .with_name("AccessoryWeld")
                .with_property("Part0", Variant::Ref(head))
                .with_property("Part1", Variant::Ref(handle))
                .with_property("C0", cf_xf(Vec3::ZERO, Mat3::IDENTITY))
                .with_property("C1", cf_xf(Vec3::ZERO, Mat3::IDENTITY)),
        );

        let mut doc = Document::empty();
        doc.dom = dom;
        sync_character_accessories(&mut doc, model, RigType::R15);
        // Calling a second time must be idempotent (no double-scaling).
        sync_character_accessories(&mut doc, model, RigType::R15);

        let scaled_sz = rustudio_render::scene::vec3_of(doc.prop(handle, "Size")).unwrap();
        assert!((scaled_sz - Vec3::new(3.0, 3.0, 3.0)).length() < 1e-4, "Handle.Size should scale 1.5x, got {scaled_sz:?}");

        let scaled_h_att = match doc.prop(handle_att, "CFrame") {
            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
            _ => panic!("missing Handle.HairAttachment.CFrame"),
        };
        assert!(
            (scaled_h_att.pos - Vec3::new(0.0, 0.6, 0.15)).length() < 1e-4,
            "Handle.HairAttachment.Position should scale 1.5x, got {:?}",
            scaled_h_att.pos
        );

        // Verify exact Roblox formula: handle.CFrame = head.CFrame * char_att.CFrame * handle_att.CFrame.inverse()
        let got_handle = rustudio_render::scene::xform_of(&doc, handle).unwrap();
        let want_handle = xf_mul(&xf_mul(&head_xf, &char_hair_att_xf), &scaled_h_att.inverse());
        assert!(
            (got_handle.pos - want_handle.pos).length() < 1e-4,
            "Handle world pos {:?} != expected {:?}",
            got_handle.pos,
            want_handle.pos
        );
        // And the two HairAttachments must coincide in world space!
        let handle_att_world = xf_mul(&got_handle, &scaled_h_att);
        let head_att_world = xf_mul(&head_xf, &char_hair_att_xf);
        assert!(
            (handle_att_world.pos - head_att_world.pos).length() < 1e-4,
            "HairAttachment world positions diverged: {:?} vs {:?}",
            handle_att_world.pos,
            head_att_world.pos
        );
        // Verify inverted AccessoryWeld (Part0 = Head, Part1 = Handle) got C0 = char_att, C1 = handle_att.
        let w_c0 = match doc.prop(weld, "C0") { Some(Variant::CFrame(c)) => Xform::from_cframe(&c), _ => panic!() };
        let w_c1 = match doc.prop(weld, "C1") { Some(Variant::CFrame(c)) => Xform::from_cframe(&c), _ => panic!() };
        assert!((w_c0.pos - char_hair_att_xf.pos).length() < 1e-4);
        assert!((w_c1.pos - scaled_h_att.pos).length() < 1e-4);
    }

    #[test]
    fn legacy_attachment_point_fallback_places_handle_on_head_top() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let ws = dom.insert(root, InstanceBuilder::new("Workspace"));
        let model = dom.insert(ws, InstanceBuilder::new("Model").with_name("R6Avatar"));
        let head_xf = Xform { pos: Vec3::new(0.0, 4.5, 0.0), rot: Mat3::IDENTITY };
        dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("Head")
                .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(2.0, 1.0, 1.0)))
                .with_property("CFrame", Variant::CFrame(head_xf.to_cframe())),
        );
        let ap = Xform { pos: Vec3::new(0.0, -0.25, 0.1), rot: Mat3::IDENTITY };
        let acc = dom.insert(
            model,
            InstanceBuilder::new("Accessory")
                .with_name("LegacyHair")
                .with_property("AttachmentPoint", Variant::CFrame(ap.to_cframe())),
        );
        let handle = dom.insert(
            acc,
            InstanceBuilder::new("Part")
                .with_name("Handle")
                .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(1.0, 1.0, 1.0)))
                .with_property("CFrame", cf_xf(Vec3::ZERO, Mat3::IDENTITY)),
        );

        let mut doc = Document::empty();
        doc.dom = dom;
        sync_character_accessories(&mut doc, model, RigType::R6);

        let got = rustudio_render::scene::xform_of(&doc, handle).unwrap();
        // Head top is (0, 4.5 + 0.5, 0) = (0, 5.0, 0); ap.inverse().pos = (0, 0.25, -0.1)
        // => handle world pos = (0, 5.25, -0.1).
        let want = Vec3::new(0.0, 5.25, -0.1);
        assert!((got.pos - want).length() < 1e-4, "got {:?}, want {:?}", got.pos, want);
    }
}
