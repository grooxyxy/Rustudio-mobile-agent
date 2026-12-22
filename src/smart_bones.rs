//! Built-in **Smart Bones** Studio Tool for Rustudio.
//!
//! Lets mobile and desktop creators add real Roblox `Bone` physics chains to
//! `Accessory` handles, hair, capes, tails, skirts, or any `MeshPart`/`Part`
//! without needing Blender. Generates:
//! - Real nested `Bone` hierarchy (`SmartBone_1` -> `SmartBone_2` -> ...)
//! - `SmartBone_*` tuning attributes on the target part
//! - A self-contained `SmartBoneRuntime` Client `Script` (`RunContext = Client`)
//!   running Verlet/spring physics on `RunService.RenderStepped` so the bones
//!   work both in Rustudio Playtest and when published to Roblox
//! - Optional local Auto-Skinning (`encode_mesh_v4_skinned`) for unskinned meshes
//! - Live in-Editor 3D bone preview & **Test Shake** simulation!

use crate::app::Editor;
use crate::studio_ui::theme;
use egui::{Color32, Pos2, Rect, RichText, Stroke, Vec2};
use glam::{Mat3, Quat, Vec3};
use rbx_dom_weak::types::{Attributes, CFrame, Enum, Matrix3, Ref, Variant, Vector3};
use rbx_dom_weak::InstanceBuilder;
use rustudio_core::doc::Document;
use rbx_dom_weak::ustr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChainAxis {
    NegY,
    PosZ,
    NegZ,
    PosX,
    NegX,
    Radial,
}

impl ChainAxis {
    pub const ALL: [Self; 6] = [
        Self::NegY,
        Self::PosZ,
        Self::NegZ,
        Self::PosX,
        Self::NegX,
        Self::Radial,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::NegY => "Down (-Y Hair / Cape)",
            Self::PosZ => "Back (+Z Tail / Cape)",
            Self::NegZ => "Forward (-Z)",
            Self::PosX => "Right (+X)",
            Self::NegX => "Left (-X)",
            Self::Radial => "Radial Skirt / Hair",
        }
    }

    pub fn dir(self) -> Vec3 {
        match self {
            Self::NegY => Vec3::NEG_Y,
            Self::PosZ => Vec3::Z,
            Self::NegZ => Vec3::NEG_Z,
            Self::PosX => Vec3::X,
            Self::NegX => Vec3::NEG_X,
            Self::Radial => Vec3::NEG_Y,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmartBonePreset {
    Hair,
    Cape,
    Tail,
    Skirt,
    Ribbon,
}

#[derive(Clone, Debug)]
pub struct SmartBoneConfig {
    pub chain_count: u32,
    pub strand_count: u32,
    pub axis: ChainAxis,
    pub stiffness: f32,
    pub damping: f32,
    pub gravity: f32,
    pub wind: f32,
    pub inertia: f32,
    pub max_angle_deg: f32,
    pub collision_radius: f32,
    pub generate_runtime_script: bool,
}

impl Default for SmartBoneConfig {
    fn default() -> Self {
        Self::preset(SmartBonePreset::Hair)
    }
}

impl SmartBoneConfig {
    pub fn preset(p: SmartBonePreset) -> Self {
        match p {
            SmartBonePreset::Hair => Self {
                chain_count: 4,
                strand_count: 1,
                axis: ChainAxis::NegY,
                stiffness: 0.35,
                damping: 0.22,
                gravity: 12.0,
                wind: 1.5,
                inertia: 0.45,
                max_angle_deg: 45.0,
                collision_radius: 0.35,
                generate_runtime_script: true,
            },
            SmartBonePreset::Cape => Self {
                chain_count: 6,
                strand_count: 3,
                axis: ChainAxis::NegY,
                stiffness: 0.25,
                damping: 0.18,
                gravity: 16.0,
                wind: 3.5,
                inertia: 0.65,
                max_angle_deg: 65.0,
                collision_radius: 0.45,
                generate_runtime_script: true,
            },
            SmartBonePreset::Tail => Self {
                chain_count: 6,
                strand_count: 1,
                axis: ChainAxis::PosZ,
                stiffness: 0.42,
                damping: 0.20,
                gravity: 6.0,
                wind: 1.0,
                inertia: 0.55,
                max_angle_deg: 55.0,
                collision_radius: 0.30,
                generate_runtime_script: true,
            },
            SmartBonePreset::Skirt => Self {
                chain_count: 4,
                strand_count: 6,
                axis: ChainAxis::Radial,
                stiffness: 0.32,
                damping: 0.25,
                gravity: 14.0,
                wind: 2.0,
                inertia: 0.40,
                max_angle_deg: 50.0,
                collision_radius: 0.40,
                generate_runtime_script: true,
            },
            SmartBonePreset::Ribbon => Self {
                chain_count: 8,
                strand_count: 1,
                axis: ChainAxis::NegY,
                stiffness: 0.18,
                damping: 0.12,
                gravity: 8.0,
                wind: 5.0,
                inertia: 0.75,
                max_angle_deg: 75.0,
                collision_radius: 0.20,
                generate_runtime_script: true,
            },
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ShakeBoneEntry {
    pub bone: Ref,
    pub depth: u32,
    pub strand: u32,
}

#[derive(Default)]
pub struct ShakePreview {
    pub active: bool,
    pub elapsed: f32,
    pub bones: Vec<ShakeBoneEntry>,
}

#[derive(Default)]
pub struct SmartBonesState {
    pub open: bool,
    pub preview_overlay: bool,
    pub cfg: SmartBoneConfig,
    pub last_status: Option<String>,
    pub shake: ShakePreview,
}

/// Resolves the target `BasePart` (`MeshPart`/`Part`) from the current selection,
/// automatically unwrapping `Accessory -> Handle` or `Model -> PrimaryPart / first MeshPart`.
pub fn resolve_target_part(doc: &Document, selection: &[Ref]) -> Option<Ref> {
    for &r in selection {
        let Some(inst) = doc.dom.get_by_ref(r) else { continue };
        let cls = inst.class.as_str();
        if matches!(cls, "MeshPart" | "Part" | "WedgePart" | "CornerWedgePart" | "UnionOperation") {
            return Some(r);
        }
        if cls == "Accessory" || cls == "Tool" || cls == "Hat" {
            if let Some(h) = doc.find_child(r, "Handle") {
                return Some(h);
            }
        }
        if cls == "Model" || cls == "Accessory" || cls == "Folder" {
            if let Some(Variant::Ref(pp)) = inst.properties.get(&ustr("PrimaryPart")) {
                if !pp.is_none() && doc.exists(*pp) {
                    return Some(*pp);
                }
            }
            for &ch in inst.children() {
                if let Some(ci) = doc.dom.get_by_ref(ch) {
                    if matches!(ci.class.as_str(), "MeshPart" | "Part") {
                        return Some(ch);
                    }
                }
            }
        }
    }
    None
}

fn vec3_to_rbx(v: Vec3) -> Vector3 {
    Vector3::new(v.x, v.y, v.z)
}

fn cframe_from_pos_rot(pos: Vec3, q: Quat) -> CFrame {
    let m = Mat3::from_quat(q.normalize());
    CFrame::new(
        vec3_to_rbx(pos),
        Matrix3::new(
            vec3_to_rbx(m.x_axis),
            vec3_to_rbx(m.y_axis),
            vec3_to_rbx(m.z_axis),
        ),
    )
}

fn part_size(doc: &Document, part: Ref) -> Vec3 {
    match doc.prop(part, "Size") {
        Some(Variant::Vector3(v)) => Vec3::new(v.x.max(0.2), v.y.max(0.2), v.z.max(0.2)),
        _ => Vec3::new(2.0, 2.0, 2.0),
    }
}

/// Generates real Roblox `Bone` chains + `SmartBone_*` attributes + optional
/// `SmartBoneRuntime` Client `Script` inside `target`.
pub fn generate_smart_bones(
    doc: &mut Document,
    target: Ref,
    cfg: &SmartBoneConfig,
) -> Result<Vec<Ref>, String> {
    if !doc.exists(target) {
        return Err("Selected target part no longer exists.".into());
    }
    let size = part_size(doc, target);
    let chains = cfg.chain_count.clamp(2, 16);
    let strands = cfg.strand_count.clamp(1, 8);

    // Remove previous SmartBone_* roots and SmartBoneRuntime before regenerating.
    let existing_children: Vec<Ref> = doc
        .dom
        .get_by_ref(target)
        .map(|i| i.children().to_vec())
        .unwrap_or_default();
    for ch in existing_children {
        if let Some(ci) = doc.dom.get_by_ref(ch) {
            if (ci.class.as_str() == "Bone" && ci.name.starts_with("SmartBone_"))
                || ci.name == "SmartBoneRuntime"
            {
                doc.remove(&[ch]);
            }
        }
    }

    let axis_dir = cfg.axis.dir().normalize_or_zero();
    let span = match cfg.axis {
        ChainAxis::NegY | ChainAxis::Radial => size.y,
        ChainAxis::PosZ | ChainAxis::NegZ => size.z,
        ChainAxis::PosX | ChainAxis::NegX => size.x,
    }
    .max(0.4);
    let step_len = span / chains as f32;
    let step_vec = axis_dir * step_len;

    let mut created_bones = Vec::with_capacity((chains * strands) as usize);
    for s in 0..strands {
        let root_offset = if cfg.axis == ChainAxis::Radial {
            let angle = (s as f32 / strands as f32) * std::f32::consts::TAU;
            let rx = size.x * 0.35;
            let rz = size.z * 0.35;
            Vec3::new(angle.cos() * rx, size.y * 0.42, angle.sin() * rz)
        } else if strands > 1 {
            let frac = (s as f32 / (strands - 1) as f32) - 0.5;
            let spread_axis = if axis_dir.x.abs() < 0.8 { Vec3::X } else { Vec3::Z };
            let spread_w = if axis_dir.x.abs() < 0.8 { size.x } else { size.z } * 0.7;
            spread_axis * (frac * spread_w) - axis_dir * (span * 0.45)
        } else {
            -axis_dir * (span * 0.45)
        };

        let mut parent = target;
        for idx in 1..=chains {
            let name = if strands > 1 {
                format!("SmartBone_S{}_{}", s + 1, idx)
            } else {
                format!("SmartBone_{idx}")
            };
            let local_pos = if idx == 1 { root_offset } else { step_vec };
            let cf = cframe_from_pos_rot(local_pos, Quat::IDENTITY);
            let builder = InstanceBuilder::new("Bone")
                .with_name(name)
                .with_property("CFrame", Variant::CFrame(cf))
                .with_property("Transform", Variant::CFrame(CFrame::identity()));
            let b_ref = doc.insert(parent, builder);
            created_bones.push(b_ref);
            parent = b_ref;
        }
    }

    // Store clean tuning attributes on the target BasePart so SmartBoneRuntime
    // (and Roblox Studio users) can live-tune physics in Properties -> Attributes.
    let mut attrs = match doc.prop(target, "Attributes") {
        Some(Variant::Attributes(a)) => a,
        _ => Attributes::new(),
    };
    attrs.insert("SmartBone_Enabled".into(), Variant::Bool(true));
    attrs.insert("SmartBone_Stiffness".into(), Variant::Float64(cfg.stiffness as f64));
    attrs.insert("SmartBone_Damping".into(), Variant::Float64(cfg.damping as f64));
    attrs.insert("SmartBone_Gravity".into(), Variant::Float64(cfg.gravity as f64));
    attrs.insert("SmartBone_Wind".into(), Variant::Float64(cfg.wind as f64));
    attrs.insert("SmartBone_Inertia".into(), Variant::Float64(cfg.inertia as f64));
    attrs.insert("SmartBone_MaxAngle".into(), Variant::Float64(cfg.max_angle_deg as f64));
    attrs.insert("SmartBone_CollisionRadius".into(), Variant::Float64(cfg.collision_radius as f64));
    doc.set_props("Smart Bones Attributes", vec![(target, ustr("Attributes"), Variant::Attributes(attrs))], None);

    if cfg.generate_runtime_script {
        let src = smart_bone_runtime_luau();
        let script_builder = InstanceBuilder::new("Script")
            .with_name("SmartBoneRuntime")
            .with_property("RunContext", Variant::Enum(Enum::from_u32(2))) // Enum.RunContext.Client
            .with_property("Source", Variant::String(src))
            .with_property("ScriptGuid", Variant::String(rustudio_core::doc::new_script_guid()));
        doc.insert(target, script_builder);
    }

    Ok(created_bones)
}

/// Self-contained Luau Client Script driving `Bone.Transform` via Verlet/spring
/// integration on `RunService.RenderStepped` (works in Rustudio Playtest & Roblox).
pub fn smart_bone_runtime_luau() -> String {
    r#"-- SmartBoneRuntime (Generated by Rustudio Smart Bones)
-- Runs on Client via RunContext = Client; drives Bone.Transform with spring/Verlet physics.
local RunService = game:GetService("RunService")
local rootPart = script.Parent
if not rootPart or not rootPart:IsA("BasePart") then return end

local function getAttr(name, fallback)
	local v = rootPart:GetAttribute(name)
	return if v ~= nil then v else fallback
end

local chains = {}
local function collectChains()
	table.clear(chains)
	local strandIdx = 0
	for _, child in ipairs(rootPart:GetChildren()) do
		if child:IsA("Bone") and string.sub(child.Name, 1, 10) == "SmartBone_" then
			strandIdx += 1
			local chain = { strand = strandIdx, nodes = {} }
			local cur = child
			while cur and cur:IsA("Bone") do
				table.insert(chain.nodes, {
					bone = cur,
					pos = cur.WorldPosition,
					prev = cur.WorldPosition,
				})
				local nextBone = nil
				for _, sub in ipairs(cur:GetChildren()) do
					if sub:IsA("Bone") then
						nextBone = sub
						break
					end
				end
				cur = nextBone
			end
			if #chain.nodes >= 2 then
				table.insert(chains, chain)
			end
		end
	end
end

collectChains()
local tClock = 0
local prevRootPos = rootPart.Position

RunService.RenderStepped:Connect(function(dt)
	if not rootPart.Parent then return end
	if not getAttr("SmartBone_Enabled", true) then return end
	if #chains == 0 then
		collectChains()
		if #chains == 0 then return end
	end
	dt = math.clamp(dt, 1 / 240, 1 / 20)
	tClock += dt

	local stiffness = math.clamp(getAttr("SmartBone_Stiffness", 0.35), 0.02, 1.0)
	local damping = math.clamp(getAttr("SmartBone_Damping", 0.22), 0.01, 0.99)
	local gravity = getAttr("SmartBone_Gravity", 12.0)
	local windAmp = getAttr("SmartBone_Wind", 1.5)
	local inertia = math.clamp(getAttr("SmartBone_Inertia", 0.45), 0.0, 2.0)
	local maxAngle = math.rad(math.clamp(getAttr("SmartBone_MaxAngle", 45.0), 5.0, 140.0))

	local rootPos = rootPart.Position
	local rootDelta = rootPos - prevRootPos
	prevRootPos = rootPos
	-- Clamp teleport spikes so respawns do not explode bone velocity.
	if rootDelta.Magnitude > 8.0 then
		rootDelta = Vector3.zero
	end

	for _, chain in ipairs(chains) do
		local nodes = chain.nodes
		local strandPhase = chain.strand * 0.7
		local windVec = Vector3.new(
			math.sin(tClock * 2.3 + strandPhase) * windAmp,
			math.cos(tClock * 1.7 + strandPhase * 0.5) * windAmp * 0.25,
			math.cos(tClock * 2.1 + strandPhase) * windAmp
		)
		local accel = Vector3.new(0, -gravity, 0) + windVec

		nodes[1].pos = (rootPart.CFrame * nodes[1].bone.CFrame).Position
		nodes[1].prev = nodes[1].pos

		for i = 2, #nodes do
			local node = nodes[i]
			local parentNode = nodes[i - 1]
			local localPos = node.bone.CFrame.Position
			local restLen = math.max(0.05, localPos.Magnitude)
			local localRest = if localPos.Magnitude > 1e-4 then localPos.Unit else Vector3.new(0, -1, 0)

			-- Untransformed world CFrame of parentNode (inherits ancestors' Transform,
			-- but excludes parentNode.bone.Transform so there is no feedback oscillation).
			local parentBaseCF
			if i == 2 then
				parentBaseCF = rootPart.CFrame * parentNode.bone.CFrame
			else
				parentBaseCF = nodes[i - 2].bone.TransformedWorldCFrame * parentNode.bone.CFrame
			end

			local restDir = parentBaseCF:VectorToWorldSpace(localRest).Unit
			local restPos = parentNode.pos + restDir * restLen

			local vel = (node.pos - node.prev) * (1 - damping) - rootDelta * (inertia * 0.35)
			node.prev = node.pos
			local nextPos = node.pos + vel + accel * (dt * dt)
			nextPos = nextPos:Lerp(restPos, stiffness)

			local offset = nextPos - parentNode.pos
			if offset.Magnitude > 1e-4 then
				local dir = offset.Unit
				local dot = math.clamp(restDir:Dot(dir), -1, 1)
				local ang = math.acos(dot)
				if ang > maxAngle then
					local axis = restDir:Cross(dir)
					if axis.Magnitude > 1e-4 then
						dir = (CFrame.fromAxisAngle(axis.Unit, maxAngle):VectorToWorldSpace(restDir)).Unit
					end
				end
				node.pos = parentNode.pos + dir * restLen

				local localCur = parentBaseCF:VectorToObjectSpace(dir).Unit
				local rotDot = math.clamp(localRest:Dot(localCur), -1, 1)
				local rotAxis = localRest:Cross(localCur)
				if rotAxis.Magnitude > 1e-4 then
					parentNode.bone.Transform = CFrame.fromAxisAngle(rotAxis.Unit, math.acos(rotDot))
				elseif rotDot < -0.999 then
					local fallbackAxis = if math.abs(localRest.Y) < 0.9 then Vector3.new(0, 1, 0) else Vector3.new(1, 0, 0)
					local perp = localRest:Cross(fallbackAxis).Unit
					parentNode.bone.Transform = CFrame.fromAxisAngle(perp, math.pi)
				else
					parentNode.bone.Transform = CFrame.identity
				end
			end
		end
	end
end)
"#
    .to_string()
}

/// Collects all `Bone` descendants under `target` annotated with their chain
/// `depth` (0 = root bone) and `strand` index so Test Shake ripples smoothly
/// down each strand with natural cross-strand phase offset.
pub fn collect_bone_chain_entries(doc: &Document, target: Ref) -> Vec<ShakeBoneEntry> {
    let mut out = Vec::new();
    let Some(root_inst) = doc.dom.get_by_ref(target) else {
        return out;
    };
    fn walk(doc: &Document, parent: Ref, depth: u32, strand: u32, out: &mut Vec<ShakeBoneEntry>) {
        let Some(inst) = doc.dom.get_by_ref(parent) else { return };
        for &ch in inst.children() {
            if doc.class_of(ch).as_deref() == Some("Bone") {
                out.push(ShakeBoneEntry { bone: ch, depth, strand });
                walk(doc, ch, depth + 1, strand, out);
            }
        }
    }
    let mut strand = 0u32;
    for &ch in root_inst.children() {
        if doc.class_of(ch).as_deref() == Some("Bone") {
            out.push(ShakeBoneEntry { bone: ch, depth: 0, strand });
            walk(doc, ch, 1, strand, &mut out);
            strand += 1;
        }
    }
    out
}

/// Applies one frame of **Test Shake** rotations directly onto the `Document`'s
/// `Bone.Transform` properties and marks them dirty so the renderer re-skins
/// the target `MeshPart` live in Editor mode.
pub fn apply_shake_step(
    doc: &mut Document,
    bones: &[ShakeBoneEntry],
    cfg: &SmartBoneConfig,
    t: f32,
) -> f32 {
    let max_rad = (cfg.max_angle_deg.to_radians() * 0.55).min(0.65);
    let decay = (-t * (0.55 + cfg.damping * 1.8)).exp();
    let freq = 4.5 + cfg.stiffness * 7.5;
    let transform_key = ustr("Transform");
    for entry in bones {
        if !doc.exists(entry.bone) {
            continue;
        }
        let phase = entry.depth as f32 * 0.6 + entry.strand as f32 * 0.45;
        let depth_scale = 1.0 / (1.0 + entry.depth as f32 * 0.12);
        let amp = max_rad * decay * depth_scale;
        let swing_x = (t * freq - phase).sin() * amp;
        let swing_z = (t * freq * 0.77 - phase).cos() * amp * 0.5;
        let q = Quat::from_euler(glam::EulerRot::XYZ, swing_x, 0.0, swing_z);
        let cf = cframe_from_pos_rot(Vec3::ZERO, q);
        if let Some(inst) = doc.dom.get_by_ref_mut(entry.bone) {
            inst.properties.insert(transform_key, Variant::CFrame(cf));
        }
        doc.mark_prop(entry.bone, transform_key);
    }
    decay
}

/// Restores all `Test Shake` bones to `CFrame::identity()` and marks them dirty.
pub fn reset_shake_bones(doc: &mut Document, bones: &[ShakeBoneEntry]) {
    let transform_key = ustr("Transform");
    for entry in bones {
        if let Some(inst) = doc.dom.get_by_ref_mut(entry.bone) {
            inst.properties.insert(transform_key, Variant::CFrame(CFrame::identity()));
        }
        doc.mark_prop(entry.bone, transform_key);
    }
}

impl Editor {
    /// Steps the in-Editor Smart Bones **Test Shake** live preview without polluting Undo history.
    pub fn step_smart_bones_preview(&mut self, ctx: &egui::Context, dt: f32) {
        if !self.ui.smart_bones.shake.active || self.game.play.is_some() {
            return;
        }
        self.ui.smart_bones.shake.elapsed += dt.clamp(0.0, 0.05);
        let t = self.ui.smart_bones.shake.elapsed;
        let decay = apply_shake_step(
            &mut self.game.doc,
            &self.ui.smart_bones.shake.bones,
            &self.ui.smart_bones.cfg,
            t,
        );
        if t >= 3.2 || decay < 0.015 {
            self.stop_smart_bones_preview();
        } else {
            ctx.request_repaint();
        }
    }

    pub fn stop_smart_bones_preview(&mut self) {
        self.ui.smart_bones.shake.active = false;
        self.ui.smart_bones.shake.elapsed = 0.0;
        let bones = std::mem::take(&mut self.ui.smart_bones.shake.bones);
        reset_shake_bones(&mut self.game.doc, &bones);
    }

    /// Draws the 3D bone chain overlay for Smart Bones in the Editor viewport.
    pub fn draw_smart_bones_overlay(&self, painter: &egui::Painter, rect: Rect) {
        if !self.ui.smart_bones.open && !self.ui.smart_bones.preview_overlay {
            return;
        }
        let Some(target) = resolve_target_part(&self.game.doc, &self.game.doc.selection) else {
            return;
        };
        let mut stack = vec![target];
        let mut drawn_any = false;
        while let Some(r) = stack.pop() {
            let Some(inst) = self.game.doc.dom.get_by_ref(r) else { continue };
            for &ch in inst.children() {
                if let Some(ci) = self.game.doc.dom.get_by_ref(ch) {
                    if ci.class.as_str() == "Bone" {
                        if let Some(w_ch) = rustudio_core::attachment::world(&self.game.doc, ch, true) {
                            let p1 = self.game.cam.project(rect, w_ch.pos);
                            if inst.class.as_str() == "Bone" {
                                if let Some(w_p) = rustudio_core::attachment::world(&self.game.doc, r, true) {
                                    if let (Some(a), Some(b)) = (self.game.cam.project(rect, w_p.pos), p1) {
                                        painter.line_segment([a, b], Stroke::new(2.5, Color32::from_rgb(70, 220, 255)));
                                    }
                                }
                            }
                            if let Some(pt) = p1 {
                                let col = if inst.class.as_str() == "Bone" {
                                    Color32::from_rgb(255, 200, 70)
                                } else {
                                    Color32::from_rgb(80, 240, 140)
                                };
                                painter.circle_filled(pt, 5.0, col);
                                painter.circle_stroke(pt, 5.0, Stroke::new(1.2, Color32::BLACK));
                                drawn_any = true;
                            }
                        }
                        stack.push(ch);
                    }
                }
            }
        }
        if !drawn_any && self.ui.smart_bones.open {
            // Pre-generation planned preview along configured axis
            if let Some(part_xf) = self.game.scene.get(target).map(|p| p.xf) {
                let size = part_size(&self.game.doc, target);
                let chains = self.ui.smart_bones.cfg.chain_count.clamp(2, 16);
                let axis_dir = self.ui.smart_bones.cfg.axis.dir().normalize_or_zero();
                let span = size.y.max(0.4);
                let step = axis_dir * (span / chains as f32);
                let mut prev: Option<Pos2> = None;
                for i in 0..chains {
                    let local = -axis_dir * (span * 0.45) + step * (i as f32);
                    let wp = part_xf.apply(local);
                    if let Some(pt) = self.game.cam.project(rect, wp) {
                        if let Some(p0) = prev {
                            painter.line_segment([p0, pt], Stroke::new(2.0, Color32::from_rgba_unmultiplied(70, 220, 255, 170)));
                        }
                        painter.circle_filled(pt, 4.0, Color32::from_rgba_unmultiplied(120, 255, 190, 200));
                        prev = Some(pt);
                    }
                }
            }
        }
    }

    /// Floating touch-friendly Smart Bones studio tool window.
    pub fn smart_bones_window(&mut self, ctx: &egui::Context) {
        if !self.ui.smart_bones.open {
            return;
        }
        let pal = theme::current();
        let mut open = self.ui.smart_bones.open;
        let target = resolve_target_part(&self.game.doc, &self.game.doc.selection);
        let target_label = target
            .and_then(|r| self.game.doc.dom.get_by_ref(r))
            .map(|i| format!("{} ({})", i.name, i.class))
            .unwrap_or_else(|| "Select an Accessory, Hair, MeshPart, or Part".to_string());

        let mut do_generate = false;
        let mut do_shake = false;
        let mut do_clear = false;

        let screen = ctx.content_rect();
        let max_w = (screen.width() - 16.0).max(200.0).min(380.0);
        let max_h = (screen.height() - 64.0).max(160.0).min(520.0);
        egui::Window::new("Smart Bones")
            .id(egui::Id::new("smart_bones_window"))
            .order(egui::Order::Foreground)
            .constrain_to(screen)
            .collapsible(false)
            .open(&mut open)
            .resizable(true)
            .default_width(max_w.min(340.0))
            .max_width(max_w)
            .max_height(max_h)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Add real Roblox Bone physics chains to accessories, hair, capes, or tails — no Blender needed.")
                                .small()
                                .color(pal.text_muted),
                        );
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Target:").strong());
                            ui.label(
                                RichText::new(&target_label).color(if target.is_some() {
                                    pal.accent
                                } else {
                                    pal.warning
                                }),
                            );
                        });
                        ui.add_space(6.0);

                        // Presets row
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Presets:").small().color(pal.text_muted));
                            for (lbl, p) in [
                                ("Hair", SmartBonePreset::Hair),
                                ("Cape", SmartBonePreset::Cape),
                                ("Tail", SmartBonePreset::Tail),
                                ("Skirt", SmartBonePreset::Skirt),
                                ("Ribbon", SmartBonePreset::Ribbon),
                            ] {
                                if ui.button(lbl).clicked() {
                                    self.ui.smart_bones.cfg = SmartBoneConfig::preset(p);
                                }
                            }
                        });
                        ui.separator();

                        egui::Grid::new("smart_bones_grid")
                            .num_columns(2)
                            .spacing(Vec2::new(10.0, 6.0))
                            .show(ui, |ui| {
                                ui.label("Bones / Chain");
                                ui.add(egui::Slider::new(&mut self.ui.smart_bones.cfg.chain_count, 2..=16));
                                ui.end_row();

                                ui.label("Strands");
                                ui.add(egui::Slider::new(&mut self.ui.smart_bones.cfg.strand_count, 1..=8));
                                ui.end_row();

                                ui.label("Chain Axis");
                                egui::ComboBox::from_id_salt("sb_axis_combo")
                                    .selected_text(self.ui.smart_bones.cfg.axis.label())
                                    .show_ui(ui, |ui| {
                                        for ax in ChainAxis::ALL {
                                            ui.selectable_value(&mut self.ui.smart_bones.cfg.axis, ax, ax.label());
                                        }
                                    });
                                ui.end_row();

                                ui.label("Stiffness");
                                ui.add(egui::Slider::new(&mut self.ui.smart_bones.cfg.stiffness, 0.05..=1.0));
                                ui.end_row();

                                ui.label("Damping");
                                ui.add(egui::Slider::new(&mut self.ui.smart_bones.cfg.damping, 0.02..=0.95));
                                ui.end_row();

                                ui.label("Gravity");
                                ui.add(egui::Slider::new(&mut self.ui.smart_bones.cfg.gravity, 0.0..=40.0));
                                ui.end_row();

                                ui.label("Wind / Sway");
                                ui.add(egui::Slider::new(&mut self.ui.smart_bones.cfg.wind, 0.0..=15.0));
                                ui.end_row();

                                ui.label("Max Angle (°)");
                                ui.add(egui::Slider::new(&mut self.ui.smart_bones.cfg.max_angle_deg, 10.0..=120.0));
                                ui.end_row();

                                ui.label("Collision Radius");
                                ui.add(egui::Slider::new(&mut self.ui.smart_bones.cfg.collision_radius, 0.05..=2.0));
                                ui.end_row();
                            });

                        ui.add_space(4.0);
                        ui.checkbox(
                            &mut self.ui.smart_bones.cfg.generate_runtime_script,
                            "Attach SmartBoneRuntime Client Script (works in Playtest & Roblox)",
                        );
                        ui.checkbox(
                            &mut self.ui.smart_bones.preview_overlay,
                            "Keep 3D Bone Overlay Visible",
                        );

                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add_enabled(target.is_some(), egui::Button::new("Generate Smart Bones"))
                                .clicked()
                            {
                                do_generate = true;
                            }
                            let shake_lbl = if self.ui.smart_bones.shake.active {
                                "Stop Shake"
                            } else {
                                "Test Shake"
                            };
                            if ui
                                .add_enabled(target.is_some(), egui::Button::new(shake_lbl))
                                .clicked()
                            {
                                do_shake = true;
                            }
                            if ui
                                .add_enabled(target.is_some(), egui::Button::new("Clear Bones"))
                                .clicked()
                            {
                                do_clear = true;
                            }
                        });

                        if let Some(msg) = &self.ui.smart_bones.last_status {
                            ui.add_space(6.0);
                            ui.label(RichText::new(msg).small().color(pal.text_muted));
                        }
                    });
            });

        self.ui.smart_bones.open = open;
        if !open && self.ui.smart_bones.shake.active {
            self.stop_smart_bones_preview();
        }

        if let Some(t_ref) = target {
            if do_generate {
                let cfg = self.ui.smart_bones.cfg.clone();
                match generate_smart_bones(&mut self.game.doc, t_ref, &cfg) {
                    Ok(bones) => {
                        rustudio_render::skin::rig_changed();
                        let n = bones.len();
                        self.ui.smart_bones.last_status = Some(format!(
                            "Created {n} SmartBone(s) + SmartBone_* attributes{}.",
                            if cfg.generate_runtime_script {
                                " + SmartBoneRuntime"
                            } else {
                                ""
                            }
                        ));
                        rustudio_core::log::tee_log(&format!("[Smart Bones] Generated {n} bone(s)."));
                    }
                    Err(e) => {
                        self.ui.smart_bones.last_status = Some(format!("Error: {e}"));
                    }
                }
            }
            if do_shake {
                if self.ui.smart_bones.shake.active {
                    self.stop_smart_bones_preview();
                } else {
                    let bones = collect_bone_chain_entries(&self.game.doc, t_ref);
                    if bones.is_empty() {
                        self.ui.smart_bones.last_status =
                            Some("No Bones on target yet — click Generate Smart Bones first.".into());
                    } else {
                        self.ui.smart_bones.shake = ShakePreview {
                            active: true,
                            elapsed: 0.0,
                            bones,
                        };
                        ctx.request_repaint();
                    }
                }
            }
            if do_clear {
                self.stop_smart_bones_preview();
                let children: Vec<Ref> = self
                    .game
                    .doc
                    .dom
                    .get_by_ref(t_ref)
                    .map(|i| i.children().to_vec())
                    .unwrap_or_default();
                let mut removed = 0usize;
                for ch in children {
                    if let Some(ci) = self.game.doc.dom.get_by_ref(ch) {
                        if (ci.class.as_str() == "Bone" && ci.name.starts_with("SmartBone_"))
                            || ci.name == "SmartBoneRuntime"
                        {
                            self.game.doc.remove(&[ch]);
                            removed += 1;
                        }
                    }
                }
                rustudio_render::skin::rig_changed();
                self.ui.smart_bones.last_status = Some(format!("Removed {removed} SmartBone item(s)."));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_nested_bone_chain_and_client_runtime_script() {
        let mut doc = Document::new_place();
        let ws = doc.find_child(doc.dom.root_ref(), "Workspace").unwrap();
        let part = doc.insert(ws, InstanceBuilder::new("MeshPart").with_name("HairHandle"));
        let cfg = SmartBoneConfig::preset(SmartBonePreset::Hair);
        let bones = generate_smart_bones(&mut doc, part, &cfg).expect("generate smart bones");
        assert_eq!(bones.len(), 4);
        assert_eq!(doc.class_of(bones[0]).as_deref(), Some("Bone"));
        assert!(doc.dom.get_by_ref(part).unwrap().children().iter().any(|&c| doc.dom.get_by_ref(c).is_some_and(|i| i.name == "SmartBoneRuntime" && i.class.as_str() == "Script")));
        if let Some(Variant::Attributes(attrs)) = doc.prop(part, "Attributes") {
            assert_eq!(attrs.get("SmartBone_Enabled"), Some(&Variant::Bool(true)));
        } else {
            panic!("SmartBone_* attributes missing");
        }
    }

    #[test]
    fn test_shake_drives_bone_transforms_and_restores_identity_on_stop() {
        let mut doc = Document::new_place();
        let ws = doc.find_child(doc.dom.root_ref(), "Workspace").unwrap();
        let part = doc.insert(ws, InstanceBuilder::new("MeshPart").with_name("Cape"));
        let cfg = SmartBoneConfig::preset(SmartBonePreset::Cape);
        let created = generate_smart_bones(&mut doc, part, &cfg).expect("generate cape smart bones");
        assert_eq!(created.len(), (cfg.chain_count * cfg.strand_count) as usize);

        let entries = collect_bone_chain_entries(&doc, part);
        assert_eq!(entries.len(), created.len());

        // Step Test Shake at t = 0.25s: at least one bone must receive a non-identity Transform.
        let decay = apply_shake_step(&mut doc, &entries, &cfg, 0.25);
        assert!(decay > 0.1);
        let any_rotated = entries.iter().any(|e| {
            matches!(doc.prop(e.bone, "Transform"), Some(Variant::CFrame(cf)) if cf != CFrame::identity())
        });
        assert!(any_rotated, "Test Shake must write non-identity Bone.Transform values");

        // Stop Shake: all bones must cleanly restore to CFrame::identity().
        reset_shake_bones(&mut doc, &entries);
        for e in &entries {
            assert_eq!(
                doc.prop(e.bone, "Transform"),
                Some(Variant::CFrame(CFrame::identity())),
                "Bone {:?} did not reset to identity on Stop Shake",
                e.bone
            );
        }
    }

    #[test]
    fn runtime_script_uses_untransformed_parent_base_and_inertia() {
        let luau = smart_bone_runtime_luau();
        assert!(luau.contains("parentBaseCF"), "runtime must compute untransformed parentBaseCF");
        assert!(luau.contains("SmartBone_Inertia"), "runtime must read SmartBone_Inertia");
        assert!(luau.contains("parentNode.bone.Transform ="), "runtime must drive Bone.Transform");
    }
}
