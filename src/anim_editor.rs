//! Native Animation Editor (Clip Editor & Graph Editor) and Avatar Tools:
//! - Clip Editor & Graph Editor (live Motor6D posing, timeline scrubbing,
//!   keyframe editing, Euler curve graph, and Publish Animation to Roblox)
//! - Avatar Setup & Rig Inspector (R6/R15 rig joints, Humanoid stats, Publish Model)
//! - Accessory Fitter (attach Accessory/Handle and adjust AttachmentPos/AttachmentForward)
//! - Layered Clothing / Wrap Inspector (WrapLayer / WrapTarget inspector & editor)
//! - UGC Validation (real checks on selected Model/Accessory)

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver};
use std::time::Instant;

use egui::{Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use glam::{Mat3, Quat, Vec3};
use rbx_dom_weak::types::{CFrame, Enum, Ref, Variant};
use rbx_dom_weak::{ustr, InstanceBuilder};
use rustudio_core::doc::Document;
use rustudio_core::math::{v3, Xform};
use rustudio_engine::rig::{write_pose, Rig};
use rustudio_engine::ti;

use crate::app::Editor;

#[path = "anim_editor/cache.rs"]
mod cache;
#[path = "anim_editor/ik.rs"]
mod ik;
#[path = "anim_editor/redesign_ui.rs"]
mod redesign_ui;
#[path = "anim_editor/theme_ui.rs"]
mod theme_ui;

use self::cache::{CompiledClip, TimelineDrawScratch};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimViewMode {
    Clip,
    Graph,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvatarToolPanel {
    AnimEditor,
    AvatarSetup,
    AccessoryFitter,
    AdaptiveWrap,
    UgcValidation,
    PartAttacher,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachJointMode {
    Motor6D,
    WeldConstraint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachOffsetMode {
    KeepCurrentOffset,
    SnapToLimbGrip,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PublishStatus {
    Idle,
    Uploading,
    Success(u64),
    Error(String),
    NotSignedIn,
}

struct PublishDialog {
    asset_type: &'static str,
    target_refs: Vec<Ref>,
    name: String,
    description: String,
    creator_group_id: Option<u64>,
    groups: Vec<rustudio_account::cloud::GroupInfo>,
    groups_loading: bool,
    groups_rx: Option<Receiver<Result<Vec<rustudio_account::cloud::GroupInfo>, String>>>,
    status: PublishStatus,
    rx: Option<Receiver<Result<u64, String>>>,
}

/// Serializes the selected top-level instances (e.g. a `KeyframeSequence` or `Model`)
/// into Roblox binary `.rbxm` bytes for publishing to Roblox Cloud.
pub(crate) fn build_publish_dom(doc: &Document, refs: &[Ref]) -> Result<(rbx_dom_weak::WeakDom, Vec<Ref>), String> {
    let top = doc.top_level(refs);
    if top.is_empty() {
        return Err("No valid instances to serialize.".into());
    }
    let mut temp = rbx_dom_weak::WeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel"));
    let temp_root = temp.root_ref();
    fn copy_without_package_links(
        src: &rbx_dom_weak::WeakDom,
        r: Ref,
        dst: &mut rbx_dom_weak::WeakDom,
        parent: Ref,
    ) -> Option<Ref> {
        let inst = src.get_by_ref(r)?;
        if inst.class.as_str() == "PackageLink" {
            return None;
        }
        let mut builder = rbx_dom_weak::InstanceBuilder::new(inst.class).with_name(inst.name.clone());
        for (&k, v) in &inst.properties {
            builder = builder.with_property(k, v.clone());
        }
        let nr = dst.insert(parent, builder);
        for &ch in inst.children() {
            copy_without_package_links(src, ch, dst, nr);
        }
        Some(nr)
    }
    let mut out_roots = Vec::with_capacity(top.len());
    for r in top {
        if let Some(nr) = copy_without_package_links(&doc.dom, r, &mut temp, temp_root) {
            out_roots.push(nr);
        }
    }
    if out_roots.is_empty() {
        return Err("No valid instances to serialize.".into());
    }
    Ok((temp, out_roots))
}

pub(crate) fn serialize_publish_dom(dom: &mut rbx_dom_weak::WeakDom, roots: &[Ref]) -> Result<Vec<u8>, String> {
    rustudio_core::doc::sanitize_dom_for_serialization(dom, roots);
    let mut bytes = Vec::new();
    rbx_binary::to_writer(&mut bytes, dom, roots)
        .map_err(|e| format!("Serialization failed: {e}"))?;
    Ok(bytes)
}

pub(crate) fn serialize_publish_rbxm(doc: &Document, refs: &[Ref]) -> Result<Vec<u8>, String> {
    let (mut temp, out_roots) = build_publish_dom(doc, refs)?;
    serialize_publish_dom(&mut temp, &out_roots)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckLevel {
    Pass,
    Warn,
    Fail,
}

#[derive(Debug, Clone)]
struct UgcCheckResult {
    label: String,
    detail: String,
    level: CheckLevel,
}

#[inline]
fn anim_pal() -> crate::studio_ui::theme::ThemePalette {
    crate::studio_ui::theme::current()
}

/// Semantic RX/RY/RZ/PX/PY/PZ channel colors adapted for light vs dark/Christmas themes.
fn anim_axis_colors(is_light: bool) -> [Color32; 6] {
    if is_light {
        [
            Color32::from_rgb(204, 42, 48),  // RX
            Color32::from_rgb(28, 148, 60),  // RY
            Color32::from_rgb(32, 98, 210),  // RZ
            Color32::from_rgb(196, 104, 16), // PX
            Color32::from_rgb(14, 142, 136), // PY
            Color32::from_rgb(126, 68, 204), // PZ
        ]
    } else {
        [
            Color32::from_rgb(240, 95, 95),   // RX
            Color32::from_rgb(95, 220, 115),  // RY
            Color32::from_rgb(95, 160, 250),  // RZ
            Color32::from_rgb(245, 165, 80),  // PX
            Color32::from_rgb(80, 215, 205),  // PY
            Color32::from_rgb(185, 130, 250), // PZ
        ]
    }
}

const FPS_OPTIONS: [u32; 3] = [24, 30, 60];

#[derive(Clone)]
struct KeyframeClipboard {
    poses: HashMap<String, (Xform, PoseEasingStyle, PoseEasingDirection)>,
    markers: Vec<(String, String)>,
}

#[derive(Clone)]
struct GraphDragState {
    kf_ref: Ref,
    pose_ref: Ref,
    joint_name: String,
    channel: usize, // 0..3 = RX,RY,RZ (deg), 3..6 = PX,PY,PZ (studs)
    orig_time: f32,
    cur_time: f32,
    orig_xf: Xform,
    orig_deg: Vec3,
    start_val: f32,
    start_pointer_x: f32,
    start_pointer_y: f32,
    cur_val: f32,
}

const ANIM_HISTORY_LIMIT: usize = 64;

#[derive(Clone)]
struct AnimPoseSnapshot {
    xform: Xform,
    weight: f32,
    easing_style: PoseEasingStyle,
    easing_dir: PoseEasingDirection,
}

#[derive(Clone)]
struct AnimKeyframeSnapshot {
    time: f32,
    poses: HashMap<String, AnimPoseSnapshot>,
    markers: Vec<(String, String)>,
}

#[derive(Clone)]
struct AnimClipSnapshot {
    clip_ref: Ref,
    time: f32,
    selected_kf_time: Option<f32>,
    keyframes: Vec<AnimKeyframeSnapshot>,
    cam_keyframes: Vec<CamKeyframe>,
    vfx_keyframes: Vec<VfxKeyframe>,
    extra_part_refs: Vec<Ref>,
    part_keyframes: Vec<PartKeyframe>,
}

#[derive(Clone, Debug)]
pub(crate) struct PartKeyframe {
    pub target: Ref,
    pub time: f32,
    pub size: Option<Vec3>,
    pub transparency: Option<f32>,
    pub color: Option<[f32; 3]>,
    pub easing_style: PoseEasingStyle,
    pub easing_dir: PoseEasingDirection,
}

#[derive(Clone, Debug)]
struct PartRestProps {
    part_ref: Ref,
    size: Option<rbx_dom_weak::types::Vector3>,
    transparency: Option<f32>,
    color: Option<rbx_dom_weak::types::Color3>,
}

/// Persistent UI and playback state for Animation Editor (RuANIMATOR) and Avatar Tools.
pub struct AnimEditorState {
    pub anim_open: bool,
    pub floating_moon_open: bool,
    pub plugin_popup_dismissed: bool,
    pub mode: AnimViewMode,
    pub setup_open: bool,
    pub accessory_open: bool,
    pub adaptive_open: bool,
    pub ugc_open: bool,
    pub attach_open: bool,
    focus_next: Option<AvatarToolPanel>,
    pub(crate) attach_drawer_open: bool,
    attach_source_ref: Option<Ref>,
    attach_target_limb: String,
    attach_custom_part: Option<Ref>,
    attach_joint_mode: AttachJointMode,
    attach_offset_mode: AttachOffsetMode,
    attach_reparent_into_rig: bool,
    attach_auto_weld_model_parts: bool,

    // Active rig & clip
    rig_ref: Option<Ref>,
    clip_ref: Option<Ref>,
    selected_joint: Option<String>,
    selected_kf_time: Option<f32>,
    dragging_kf: Option<(Ref, f32, f32)>,
    pose_euler_cache: Option<(String, Vec3)>,

    // Playback state
    pub playing: bool,
    looping: bool,
    ping_pong: bool,
    ping_pong_reverse: bool,
    speed: f32,
    time: f32,
    timeline_length: f32,
    last_tick: Option<Instant>,

    // RuANIMATOR Timeline, Pro Toolkit & Mobile UI state
    fps: u32,
    snap_frames: bool,
    auto_key: bool,
    pub floor_collision: bool,
    floor_y_override: Option<f32>,
    ruler_in_frames: bool,
    show_grid: bool,
    grid_density: u8,
    timeline_zoom: f32,
    timeline_pan: f32, // 0.0..=1.0 normalized pan offset when zoomed in
    tree_col_width: Option<f32>, // User-resized left joint tree width (None = responsive auto)
    pose_drawer_open: bool,
    import_bar_open: bool,
    collapsed_joints: HashSet<String>,
    locked_joints: HashSet<String>,
    muted_joints: HashSet<String>,
    pose_clipboard: Option<HashMap<String, Xform>>,
    kf_clipboard: Option<KeyframeClipboard>,
    #[allow(dead_code)]
    adding_marker_inline: bool,
    #[allow(dead_code)]
    editing_marker: Option<(Ref, String, String)>,
    graph_channels: [bool; 6],
    graph_drag: Option<GraphDragState>,

    // Pose snapshot for restoring rest pose on Stop / Close
    active_pose_rig: Option<Ref>,
    rest_root: Option<Xform>,
    saved_part_cframes: Vec<(Ref, CFrame)>,

    // Publish modal
    publish: Option<PublishDialog>,

    // Animation Events (KeyframeMarker) input fields
    #[allow(dead_code)]
    new_marker_name: String,
    #[allow(dead_code)]
    new_marker_value: String,

    // Import from Roblox (rbxassetid://)
    import_asset_input: String,
    import_status: Option<String>,
    import_rx: Option<Receiver<Result<(u64, Vec<u8>), String>>>,

    // Accessory Fitter
    accessory_target_part: usize,
    accessory_clone_on_convert: bool,

    // UGC Validation cache
    ugc_results: Vec<UgcCheckResult>,
    ugc_last_target: Option<Ref>,

    // Per-generation caches (avoid walking 30k+ DOM descendants every frame)
    cached_rigs: Option<((u64, u64), Rc<Vec<(Ref, String)>>)>,
    cached_clips: Option<((u64, u64, Option<Ref>, Vec<Ref>), Rc<Vec<(Ref, String)>>)>,
    cached_joints: Option<((u64, u64, Ref, u64), Rc<Vec<RigJointInfo>>)>,
    cached_kfs: Option<((u64, u64, u64, Ref), Rc<Vec<KeyframeData>>)>,
    cached_tree: Option<((u64, u64, Ref, u64), Rc<Vec<JointTreeRow>>)>,
    cached_sel_rig: Option<((u64, u64, Vec<Ref>), Option<Ref>)>,
    cached_floor_y: Option<((u64, u64, Ref), f32)>,
    // Camera & VFX Timeline Tracks (RuANIMATOR)
    pub(crate) cam_vfx_drawer_open: bool,
    pub(crate) cam_track_preview: bool,
    pub(crate) cam_keyframes: Vec<CamKeyframe>,
    pub(crate) vfx_selected: Option<Ref>,
    pub(crate) vfx_keyframes: Vec<VfxKeyframe>,
    pub(crate) vfx_draft_enabled: bool,
    pub(crate) vfx_draft_intensity: f32,
    pub(crate) vfx_draft_range: f32,

    // RuANIMATOR dedicated undo / redo history stack
    pub(crate) extra_part_refs: Vec<Ref>,
    pub(crate) part_keyframes: Vec<PartKeyframe>,
    saved_part_props: Vec<PartRestProps>,
    part_prop_easing_style: PoseEasingStyle,
    part_prop_easing_dir: PoseEasingDirection,
    undo_stack: Vec<AnimClipSnapshot>,
    redo_stack: Vec<AnimClipSnapshot>,
    pose_slider_undo_pushed: bool,
    pub split_view: bool,
    pub orbit_mode: bool,
    pub ik_mode: bool,
    pub fullscreen_expanded: bool,
    play_reverse: bool,
    timeline_collapsed: bool,
    split_view_prev: bool,
    pinned_ik_joints: HashSet<String>,
    ik_drag_anchor: Option<(Ref, Xform, Vec3, Xform, HashMap<Ref, Xform>)>,
    ik_last_solved: Vec<(String, Xform)>,
    cached_rig_topo: Option<((u64, u64, Ref), Rc<Rig>)>,
    cached_compiled_clip: Option<((u64, u64, u64, Ref, Ref), Rc<CompiledClip>)>,
    draw_scratch: TimelineDrawScratch,
    pan_bar_drag: Option<(u8, f32, f32, f32)>,
}

#[derive(Clone, Debug)]
pub(crate) struct CamKeyframe {
    pub time: f32,
    pub pos: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub fov: f32,
}

#[derive(Clone, Debug)]
pub(crate) struct VfxKeyframe {
    pub target: Ref,
    pub time: f32,
    pub enabled: bool,
    pub intensity: f32,
    pub range: f32,
}

impl AnimEditorState {
    /// Whether an Animation Editor blocking modal or plugin download popup is visible.
    pub fn has_modal_open(&self) -> bool {
        self.publish.is_some()
            || (!self.plugin_popup_dismissed
                && matches!(
                    rustudio_core::studio_content::download_ui_status(),
                    rustudio_core::studio_content::DownloadUiStatus::Downloading(_)
                        | rustudio_core::studio_content::DownloadUiStatus::OfflineError(_)
                ))
    }

    pub fn has_publish_dialog(&self) -> bool {
        self.publish.is_some()
    }
    pub fn active_rig_ref(&self) -> Option<Ref> {
        self.rig_ref
    }
    pub fn selected_joint_name(&self) -> Option<&str> {
        self.selected_joint.as_deref()
    }
}

impl AnimEditorState {
    /// Returns `true` when an animation rig is currently bound in RuANIMATOR.
    pub fn has_active_rig(&self) -> bool {
        self.rig_ref.is_some()
    }

    /// Releases transient timeline/rig UI caches to reduce peak RAM during Playtest startup.
    pub fn clear_transient_caches(&mut self) {
        self.cached_rigs = None;
        self.cached_clips = None;
        self.cached_joints = None;
        self.cached_kfs = None;
        self.cached_tree = None;
        self.cached_sel_rig = None;
        self.cached_floor_y = None;
        self.cached_rig_topo = None;
        self.cached_compiled_clip = None;
    }
}

impl Default for AnimEditorState {
    fn default() -> Self {
        Self {
            anim_open: false,
            floating_moon_open: false,
            plugin_popup_dismissed: false,
            mode: AnimViewMode::Clip,
            setup_open: false,
            accessory_open: false,
            adaptive_open: false,
            ugc_open: false,
            attach_open: false,
            focus_next: None,
            attach_drawer_open: false,
            attach_source_ref: None,
            attach_target_limb: "RightHand".to_string(),
            attach_custom_part: None,
            attach_joint_mode: AttachJointMode::Motor6D,
            attach_offset_mode: AttachOffsetMode::KeepCurrentOffset,
            attach_reparent_into_rig: true,
            attach_auto_weld_model_parts: true,

            rig_ref: None,
            clip_ref: None,
            selected_joint: None,
            selected_kf_time: None,
            dragging_kf: None,
            pose_euler_cache: None,

            playing: false,
            looping: true,
            ping_pong: false,
            ping_pong_reverse: false,
            speed: 1.0,
            time: 0.0,
            timeline_length: 2.0,
            last_tick: None,

            fps: 30,
            snap_frames: true,
            auto_key: true,
            floor_collision: false,
            floor_y_override: None,
            ruler_in_frames: true,
            show_grid: true,
            grid_density: 1,
            timeline_zoom: 1.0,
            timeline_pan: 0.0,
            tree_col_width: None,
            pose_drawer_open: !cfg!(target_os = "android"),
            import_bar_open: false,
            collapsed_joints: HashSet::new(),
            locked_joints: HashSet::new(),
            muted_joints: HashSet::new(),
            pose_clipboard: None,
            kf_clipboard: None,
            adding_marker_inline: false,
            editing_marker: None,
            graph_channels: [true, true, true, false, false, false],
            graph_drag: None,

            active_pose_rig: None,
            rest_root: None,
            saved_part_cframes: Vec::new(),

            publish: None,

            new_marker_name: String::new(),
            new_marker_value: String::new(),

            import_asset_input: String::new(),
            import_status: None,
            import_rx: None,

            accessory_target_part: 0,
            accessory_clone_on_convert: false,

            ugc_results: Vec::new(),
            ugc_last_target: None,

            cached_rigs: None,
            cached_clips: None,
            cached_joints: None,
            cached_kfs: None,
            cached_tree: None,
            cached_sel_rig: None,
            cached_floor_y: None,
            cam_vfx_drawer_open: false,
            cam_track_preview: true,
            cam_keyframes: Vec::new(),
            vfx_selected: None,
            vfx_keyframes: Vec::new(),
            vfx_draft_enabled: true,
            vfx_draft_intensity: 20.0,
            vfx_draft_range: 16.0,
            extra_part_refs: Vec::new(),
            part_keyframes: Vec::new(),
            saved_part_props: Vec::new(),
            part_prop_easing_style: PoseEasingStyle::Linear,
            part_prop_easing_dir: PoseEasingDirection::Out,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            pose_slider_undo_pushed: false,
            split_view: false,
            orbit_mode: true,
            ik_mode: false,
            fullscreen_expanded: false,
            play_reverse: false,
            timeline_collapsed: false,
            split_view_prev: false,
            pinned_ik_joints: HashSet::new(),
            ik_drag_anchor: None,
            ik_last_solved: Vec::new(),
            cached_rig_topo: None,
            cached_compiled_clip: None,
            draw_scratch: TimelineDrawScratch::default(),
            pan_bar_drag: None,
        }
    }
}

const SPEEDS: [f32; 5] = [0.25, 0.5, 1.0, 1.5, 2.0];

#[derive(Clone, Copy)]
struct AccessorySlotSpec {
    label: &'static str,
    attachment_name: &'static str,
    r15_part: &'static str,
    r6_part: &'static str,
    accessory_type: &'static str,
}

const ACCESSORY_ATTACH_TARGETS: &[AccessorySlotSpec] = &[
    AccessorySlotSpec {
        label: "Hat (HatAttachment)",
        attachment_name: "HatAttachment",
        r15_part: "Head",
        r6_part: "Head",
        accessory_type: "Hat",
    },
    AccessorySlotSpec {
        label: "Hair (HairAttachment)",
        attachment_name: "HairAttachment",
        r15_part: "Head",
        r6_part: "Head",
        accessory_type: "Hair",
    },
    AccessorySlotSpec {
        label: "Face Front (FaceFrontAttachment)",
        attachment_name: "FaceFrontAttachment",
        r15_part: "Head",
        r6_part: "Head",
        accessory_type: "Face",
    },
    AccessorySlotSpec {
        label: "Face Center (FaceCenterAttachment)",
        attachment_name: "FaceCenterAttachment",
        r15_part: "Head",
        r6_part: "Head",
        accessory_type: "Face",
    },
    AccessorySlotSpec {
        label: "Neck (NeckAttachment)",
        attachment_name: "NeckAttachment",
        r15_part: "UpperTorso",
        r6_part: "Torso",
        accessory_type: "Neck",
    },
    AccessorySlotSpec {
        label: "Back (BodyBackAttachment)",
        attachment_name: "BodyBackAttachment",
        r15_part: "UpperTorso",
        r6_part: "Torso",
        accessory_type: "Back",
    },
    AccessorySlotSpec {
        label: "Front (BodyFrontAttachment)",
        attachment_name: "BodyFrontAttachment",
        r15_part: "UpperTorso",
        r6_part: "Torso",
        accessory_type: "Front",
    },
    AccessorySlotSpec {
        label: "Waist Center (WaistCenterAttachment)",
        attachment_name: "WaistCenterAttachment",
        r15_part: "LowerTorso",
        r6_part: "Torso",
        accessory_type: "Waist",
    },
    AccessorySlotSpec {
        label: "Waist Front (WaistFrontAttachment)",
        attachment_name: "WaistFrontAttachment",
        r15_part: "LowerTorso",
        r6_part: "Torso",
        accessory_type: "Waist",
    },
    AccessorySlotSpec {
        label: "Waist Back (WaistBackAttachment)",
        attachment_name: "WaistBackAttachment",
        r15_part: "LowerTorso",
        r6_part: "Torso",
        accessory_type: "Waist",
    },
    AccessorySlotSpec {
        label: "Left Shoulder (LeftShoulderAttachment)",
        attachment_name: "LeftShoulderAttachment",
        r15_part: "LeftUpperArm",
        r6_part: "Left Arm",
        accessory_type: "Shoulder",
    },
    AccessorySlotSpec {
        label: "Right Shoulder (RightShoulderAttachment)",
        attachment_name: "RightShoulderAttachment",
        r15_part: "RightUpperArm",
        r6_part: "Right Arm",
        accessory_type: "Shoulder",
    },
    AccessorySlotSpec {
        label: "Left Collar (LeftCollarAttachment)",
        attachment_name: "LeftCollarAttachment",
        r15_part: "UpperTorso",
        r6_part: "Torso",
        accessory_type: "Shoulder",
    },
    AccessorySlotSpec {
        label: "Right Collar (RightCollarAttachment)",
        attachment_name: "RightCollarAttachment",
        r15_part: "UpperTorso",
        r6_part: "Torso",
        accessory_type: "Shoulder",
    },
];

// ---------------------------------------------------------------------------
// DOM Inspection Helpers
// ---------------------------------------------------------------------------

fn is_rig_controller_class(class: &str) -> bool {
    matches!(class, "Humanoid" | "AnimationController" | "Animator")
}

fn is_animatable_joint_class(class: &str) -> bool {
    matches!(class, "Motor6D" | "AnimationConstraint")
}

fn is_anim_clip_class(class: &str) -> bool {
    matches!(class, "KeyframeSequence" | "CurveAnimation")
}

/// Classes whose subtrees only hold animation data (never rig Models, Motor6Ds, or Bones).
/// Skipping these avoids traversing tens of thousands of `Pose` / `Keyframe` instances.
#[inline]
fn is_anim_data_subtree_class(class: &str) -> bool {
    matches!(
        class,
        "KeyframeSequence"
            | "CurveAnimation"
            | "Keyframe"
            | "Pose"
            | "NumberPose"
            | "KeyframeMarker"
            | "FloatCurve"
            | "EulerRotationCurve"
            | "RotationCurve"
            | "Vector3Curve"
            | "MarkerCurve"
    )
}

fn has_nested_rig_controller(doc: &Document, model_r: Ref) -> bool {
    let Some(inst) = doc.dom.get_by_ref(model_r) else {
        return false;
    };
    let mut stack: Vec<Ref> = inst.children().to_vec();
    while let Some(cur) = stack.pop() {
        let Some(sub) = doc.dom.get_by_ref(cur) else {
            continue;
        };
        if is_rig_controller_class(sub.class.as_str()) {
            return true;
        }
        if is_anim_data_subtree_class(sub.class.as_str()) || sub.class == "Bone" {
            continue;
        }
        stack.extend_from_slice(sub.children());
    }
    false
}

pub(crate) fn is_rig_model_ref(doc: &Document, r: Ref) -> bool {
    is_rig_model(doc, r)
}

fn is_rig_model(doc: &Document, r: Ref) -> bool {
    let Some(inst) = doc.dom.get_by_ref(r) else {
        return false;
    };
    if inst.class != "Model" {
        return false;
    }
    let mut stack: Vec<Ref> = inst.children().to_vec();
    while let Some(cur) = stack.pop() {
        let Some(d) = doc.dom.get_by_ref(cur) else {
            continue;
        };
        if matches!(
            d.class.as_str(),
            "Humanoid" | "AnimationController" | "Animator" | "Motor6D" | "AnimationConstraint" | "Bone"
        ) {
            return true;
        }
        if is_anim_data_subtree_class(d.class.as_str()) {
            continue;
        }
        // Stop descent at nested rig boundaries (nested Models that own a Humanoid,
        // AnimationController, or Animator) so nested rigs do not leak together.
        if d.class == "Model" && has_nested_rig_controller(doc, cur) {
            continue;
        }
        stack.extend_from_slice(d.children());
    }
    false
}

fn is_animatable_target(doc: &Document, r: Ref) -> bool {
    if is_rig_model(doc, r) {
        return true;
    }
    let Some(inst) = doc.dom.get_by_ref(r) else {
        return false;
    };
    if rustudio_core::doc::is_a(inst.class.as_str(), "BasePart") {
        return true;
    }
    if inst.class == "Model" {
        let mut stack: Vec<Ref> = inst.children().to_vec();
        while let Some(cur) = stack.pop() {
            let Some(d) = doc.dom.get_by_ref(cur) else {
                continue;
            };
            if is_anim_data_subtree_class(d.class.as_str()) {
                continue;
            }
            if rustudio_core::doc::is_a(d.class.as_str(), "BasePart") {
                return true;
            }
            stack.extend_from_slice(d.children());
        }
    }
    false
}

fn find_all_rigs(doc: &Document) -> Vec<(Ref, String)> {
    let Some(ws) = doc.workspace() else {
        return Vec::new();
    };
    let Some(ws_inst) = doc.dom.get_by_ref(ws) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut stack: Vec<Ref> = ws_inst.children().iter().rev().copied().collect();
    while let Some(r) = stack.pop() {
        let Some(inst) = doc.dom.get_by_ref(r) else {
            continue;
        };
        if is_anim_data_subtree_class(inst.class.as_str()) || inst.class == "Bone" {
            continue;
        }
        if inst.class == "Model" && is_rig_model(doc, r) {
            out.push((r, inst.name.clone()));
        }
        for &ch in inst.children().iter().rev() {
            stack.push(ch);
        }
    }
    out
}

fn detect_selected_rig(doc: &Document) -> Option<Ref> {
    for &sel in &doc.selection {
        let mut cur = sel;
        while cur.is_some() {
            if is_rig_model(doc, cur) {
                return Some(cur);
            }
            cur = doc.dom.get_by_ref(cur).map(|i| i.parent()).unwrap_or(Ref::none());
        }
    }
    for &sel in &doc.selection {
        if is_animatable_target(doc, sel) {
            return Some(sel);
        }
    }
    None
}

fn collect_clips_under(
    doc: &Document,
    root: Ref,
    suffix: Option<&str>,
    seen: &mut HashSet<Ref>,
    out: &mut Vec<(Ref, String)>,
) {
    let mut stack = vec![root];
    while let Some(r) = stack.pop() {
        let Some(inst) = doc.dom.get_by_ref(r) else {
            continue;
        };
        if is_anim_clip_class(inst.class.as_str()) {
            if seen.insert(r) {
                let label = match suffix {
                    Some(s) => format!("{} ({s})", inst.name),
                    None => inst.name.clone(),
                };
                out.push((r, label));
            }
            // Clips do not contain nested clips; skip their thousands of Keyframe/Pose children.
            continue;
        }
        if is_anim_data_subtree_class(inst.class.as_str()) || inst.class == "Bone" {
            continue;
        }
        for &ch in inst.children().iter().rev() {
            stack.push(ch);
        }
    }
}

fn find_clips(doc: &Document, rig: Option<Ref>) -> Vec<(Ref, String)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if let Some(rig_r) = rig {
        collect_clips_under(doc, rig_r, None, &mut seen, &mut out);
        // Also check siblings of rig (e.g. parent model/folder containing rig + AnimSaves)
        if let Some(parent) = doc.dom.get_by_ref(rig_r).map(|i| i.parent()) {
            if parent.is_some() && doc.workspace() != Some(parent) {
                collect_clips_under(doc, parent, None, &mut seen, &mut out);
            }
        }
    }
    if let Some(ws) = doc.workspace() {
        collect_clips_under(doc, ws, Some("Workspace"), &mut seen, &mut out);
    }
    // Also discover clips in ReplicatedStorage / ServerStorage (where File > Import Animation places clips when no rig is selected).
    let root = doc.dom.root_ref();
    for svc_name in ["ReplicatedStorage", "ServerStorage"] {
        if let Some(svc) = doc.find_child(root, svc_name) {
            collect_clips_under(doc, svc, Some(svc_name), &mut seen, &mut out);
        }
    }
    // Also discover clips under currently selected instances.
    for &sel in &doc.selection {
        if !doc.exists(sel) {
            continue;
        }
        collect_clips_under(doc, sel, None, &mut seen, &mut out);
    }
    out
}

#[derive(Clone)]
struct RigJointInfo {
    motor: Ref,
    part1: Ref,
    motor_name: String,
    part0_name: String,
    part1_name: String,
    is_bone: bool,
    is_part: bool,
    /// Additional `Bone` instances in sibling `MeshPart`s sharing `part1_name`
    /// (deduplicated from the timeline UI while kept synchronized during posing/playback).
    sibling_bones: Vec<Ref>,
    /// Precomputed normalized and prefix-stripped keys for O(1) pose lookup.
    norm_name: String,
    stripped_name: String,
    motor_norm: String,
    motor_stripped: String,
}

fn rig_joints(doc: &Document, rig_r: Ref) -> Vec<RigJointInfo> {
    rig_joints_with_extras(doc, rig_r, &[])
}

fn rig_joints_with_extras(doc: &Document, rig_r: Ref, extra_parts: &[Ref]) -> Vec<RigJointInfo> {
    let rig = Rig::read(doc, rig_r);
    let mut out = Vec::new();
    let mut seen_refs = HashSet::new();
    for j in &rig.joints {
        if !doc
            .class_of(j.motor)
            .is_some_and(|c| is_animatable_joint_class(&c))
        {
            continue;
        }
        let p0 = doc
            .dom
            .get_by_ref(j.part0)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "Part0".into());
        let p1 = doc
            .dom
            .get_by_ref(j.part1)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| j.name.clone());
        seen_refs.insert(j.motor);
        let norm_name = normalize_joint_key(&p1);
        let stripped_name = strip_rig_prefix_key(&p1);
        let motor_norm = normalize_joint_key(&j.name);
        let motor_stripped = strip_rig_prefix_key(&j.name);
        out.push(RigJointInfo {
            motor: j.motor,
            part1: j.part1,
            motor_name: j.name.clone(),
            part0_name: p0,
            part1_name: p1,
            is_bone: false,
            is_part: false,
            sibling_bones: Vec::new(),
            norm_name,
            stripped_name,
            motor_norm,
            motor_stripped,
        });
    }
    // Single iterative traversal for fallback Motor6Ds (when Rig::read found none)
    // AND deduplicated skinned Bone hierarchy (glTF/GLB/FBX multi-MeshPart rigs),
    // skipping animation data subtrees and nested rig controller boundaries.
    let need_motor_fallback = out.is_empty();
    let mut bone_name_to_idx: HashMap<String, usize> = HashMap::new();
    if let Some(root_inst) = doc.dom.get_by_ref(rig_r) {
        let mut stack: Vec<Ref> = root_inst.children().iter().rev().copied().collect();
        while let Some(cur) = stack.pop() {
            let Some(inst) = doc.dom.get_by_ref(cur) else {
                continue;
            };
            if is_anim_data_subtree_class(inst.class.as_str()) {
                continue;
            }
            if inst.class == "Model" && has_nested_rig_controller(doc, cur) {
                continue;
            }
            if need_motor_fallback
                && is_animatable_joint_class(inst.class.as_str())
                && seen_refs.insert(cur)
            {
                let p0 = match doc.prop(cur, "Part0") {
                    Some(Variant::Ref(r)) => doc.dom.get_by_ref(r).map(|i| i.name.clone()).unwrap_or_default(),
                    _ => String::new(),
                };
                let p1_ref = match doc.prop(cur, "Part1") {
                    Some(Variant::Ref(r)) => r,
                    _ => Ref::none(),
                };
                let p1 = doc
                    .dom
                    .get_by_ref(p1_ref)
                    .map(|i| i.name.clone())
                    .unwrap_or_else(|| inst.name.clone());
                let norm_name = normalize_joint_key(&p1);
                let stripped_name = strip_rig_prefix_key(&p1);
                let motor_norm = normalize_joint_key(&inst.name);
                let motor_stripped = strip_rig_prefix_key(&inst.name);
                out.push(RigJointInfo {
                    motor: cur,
                    part1: p1_ref,
                    motor_name: inst.name.clone(),
                    part0_name: p0,
                    part1_name: p1,
                    is_bone: false,
                    is_part: false,
                    sibling_bones: Vec::new(),
                    norm_name,
                    stripped_name,
                    motor_norm,
                    motor_stripped,
                });
            } else if inst.class == "Bone" && seen_refs.insert(cur) {
                if let Some(&existing_idx) = bone_name_to_idx.get(&inst.name) {
                    out[existing_idx].sibling_bones.push(cur);
                } else {
                    let p0 = doc
                        .dom
                        .get_by_ref(inst.parent())
                        .map(|i| i.name.clone())
                        .unwrap_or_default();
                    let norm_name = normalize_joint_key(&inst.name);
                    let stripped_name = strip_rig_prefix_key(&inst.name);
                    let idx = out.len();
                    bone_name_to_idx.insert(inst.name.clone(), idx);
                    out.push(RigJointInfo {
                        motor: cur,
                        part1: cur,
                        motor_name: inst.name.clone(),
                        part0_name: p0,
                        part1_name: inst.name.clone(),
                        is_bone: true,
                        is_part: false,
                        sibling_bones: Vec::new(),
                        norm_name: norm_name.clone(),
                        stripped_name: stripped_name.clone(),
                        motor_norm: norm_name,
                        motor_stripped: stripped_name,
                    });
                }
            }
            for &ch in inst.children().iter().rev() {
                stack.push(ch);
            }
        }
    }
    if out.is_empty() {
        if let Some(root_inst) = doc.dom.get_by_ref(rig_r) {
            let push_part = |out: &mut Vec<RigJointInfo>, r: Ref, name: String, part0_name: String| {
                let norm_name = normalize_joint_key(&name);
                let stripped_name = strip_rig_prefix_key(&name);
                out.push(RigJointInfo {
                    motor: r,
                    part1: r,
                    motor_name: name.clone(),
                    part0_name,
                    part1_name: name,
                    is_bone: false,
                    is_part: true,
                    sibling_bones: Vec::new(),
                    norm_name: norm_name.clone(),
                    stripped_name: stripped_name.clone(),
                    motor_norm: norm_name,
                    motor_stripped: stripped_name,
                });
            };
            if rustudio_core::doc::is_a(root_inst.class.as_str(), "BasePart") {
                if seen_refs.insert(rig_r) {
                    push_part(&mut out, rig_r, root_inst.name.clone(), String::new());
                }
                let mut stack: Vec<Ref> = root_inst.children().iter().rev().copied().collect();
                while let Some(cur) = stack.pop() {
                    let Some(inst) = doc.dom.get_by_ref(cur) else {
                        continue;
                    };
                    if is_anim_data_subtree_class(inst.class.as_str()) {
                        continue;
                    }
                    if rustudio_core::doc::is_a(inst.class.as_str(), "BasePart")
                        && seen_refs.insert(cur)
                    {
                        let p0 = doc
                            .dom
                            .get_by_ref(inst.parent())
                            .map(|i| i.name.clone())
                            .unwrap_or_else(|| root_inst.name.clone());
                        push_part(&mut out, cur, inst.name.clone(), p0);
                    }
                    for &ch in inst.children().iter().rev() {
                        stack.push(ch);
                    }
                }
            } else if root_inst.class == "Model" {
                let primary_part = match doc.prop(rig_r, "PrimaryPart") {
                    Some(Variant::Ref(pp))
                        if pp.is_some()
                            && doc.exists(pp)
                            && doc
                                .class_of(pp)
                                .is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart")) =>
                    {
                        Some(pp)
                    }
                    _ => None,
                };
                if let Some(pp) = primary_part {
                    if let Some(pp_inst) = doc.dom.get_by_ref(pp) {
                        if seen_refs.insert(pp) {
                            let p0 = doc
                                .dom
                                .get_by_ref(pp_inst.parent())
                                .map(|i| i.name.clone())
                                .unwrap_or_else(|| root_inst.name.clone());
                            push_part(&mut out, pp, pp_inst.name.clone(), p0);
                        }
                    }
                }
                let mut stack: Vec<Ref> = root_inst.children().iter().rev().copied().collect();
                while let Some(cur) = stack.pop() {
                    let Some(inst) = doc.dom.get_by_ref(cur) else {
                        continue;
                    };
                    if is_anim_data_subtree_class(inst.class.as_str()) {
                        continue;
                    }
                    if rustudio_core::doc::is_a(inst.class.as_str(), "BasePart")
                        && seen_refs.insert(cur)
                    {
                        let p0 = doc
                            .dom
                            .get_by_ref(inst.parent())
                            .map(|i| i.name.clone())
                            .unwrap_or_else(|| root_inst.name.clone());
                        push_part(&mut out, cur, inst.name.clone(), p0);
                    }
                    for &ch in inst.children().iter().rev() {
                        stack.push(ch);
                    }
                }
            }
        }
    }
    for &er in extra_parts {
        let Some(inst) = doc.dom.get_by_ref(er) else {
            continue;
        };
        let push_extra = |out: &mut Vec<RigJointInfo>, r: Ref, name: String, p0: String| {
            let norm_name = normalize_joint_key(&name);
            let stripped_name = strip_rig_prefix_key(&name);
            out.push(RigJointInfo {
                motor: r,
                part1: r,
                motor_name: name.clone(),
                part0_name: p0,
                part1_name: name,
                is_bone: false,
                is_part: true,
                sibling_bones: Vec::new(),
                norm_name: norm_name.clone(),
                stripped_name: stripped_name.clone(),
                motor_norm: norm_name,
                motor_stripped: stripped_name,
            });
        };
        if rustudio_core::doc::is_a(inst.class.as_str(), "BasePart") {
            if seen_refs.insert(er) {
                push_extra(&mut out, er, inst.name.clone(), String::new());
            }
        } else if inst.class == "Model" {
            let pp = match doc.prop(er, "PrimaryPart") {
                Some(Variant::Ref(p))
                    if p.is_some()
                        && doc.exists(p)
                        && doc.class_of(p).is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart")) =>
                {
                    Some(p)
                }
                _ => None,
            };
            if let Some(p) = pp {
                if let Some(pi) = doc.dom.get_by_ref(p) {
                    if seen_refs.insert(p) {
                        push_extra(&mut out, p, pi.name.clone(), inst.name.clone());
                    }
                }
            } else {
                let mut stack: Vec<Ref> = inst.children().iter().rev().copied().collect();
                while let Some(cur) = stack.pop() {
                    let Some(ci) = doc.dom.get_by_ref(cur) else { continue };
                    if is_anim_data_subtree_class(ci.class.as_str()) { continue; }
                    if rustudio_core::doc::is_a(ci.class.as_str(), "BasePart") && seen_refs.insert(cur) {
                        push_extra(&mut out, cur, ci.name.clone(), inst.name.clone());
                    }
                    for &ch in ci.children().iter().rev() {
                        stack.push(ch);
                    }
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PoseEasingStyle {
    Linear,
    Constant,
    Cubic,
    Elastic,
    Bounce,
    CubicV2,
}

impl PoseEasingStyle {
    const ALL: [Self; 6] = [
        Self::Linear,
        Self::Constant,
        Self::Cubic,
        Self::Elastic,
        Self::Bounce,
        Self::CubicV2,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Linear => "Linear",
            Self::Constant => "Constant",
            Self::Cubic => "Cubic",
            Self::Elastic => "Elastic",
            Self::Bounce => "Bounce",
            Self::CubicV2 => "CubicV2",
        }
    }

    fn color(self) -> Color32 {
        if anim_pal().is_light {
            match self {
                Self::Linear => Color32::from_rgb(176, 128, 12),
                Self::Constant => Color32::from_rgb(198, 46, 56),
                Self::Cubic => Color32::from_rgb(20, 114, 204),
                Self::CubicV2 => Color32::from_rgb(112, 68, 212),
                Self::Elastic => Color32::from_rgb(20, 148, 86),
                Self::Bounce => Color32::from_rgb(204, 92, 22),
            }
        } else {
            match self {
                Self::Linear => Color32::from_rgb(235, 195, 78),
                Self::Constant => Color32::from_rgb(240, 102, 108),
                Self::Cubic => Color32::from_rgb(104, 190, 255),
                Self::CubicV2 => Color32::from_rgb(162, 128, 255),
                Self::Elastic => Color32::from_rgb(94, 230, 156),
                Self::Bounce => Color32::from_rgb(255, 150, 84),
            }
        }
    }

    fn from_variant(v: Option<Variant>) -> Self {
        let code = match v {
            Some(Variant::Enum(e)) => e.to_u32(),
            Some(Variant::EnumItem(e)) => e.value,
            _ => return Self::Linear,
        };
        match code {
            1 => Self::Constant,
            2 => Self::Elastic,
            3 => Self::Cubic,
            4 => Self::Bounce,
            5 => Self::CubicV2,
            _ => Self::Linear,
        }
    }

    fn to_variant(self) -> Variant {
        let code = match self {
            Self::Linear => 0,
            Self::Constant => 1,
            Self::Elastic => 2,
            Self::Cubic => 3,
            Self::Bounce => 4,
            Self::CubicV2 => 5,
        };
        Variant::Enum(Enum::from_u32(code))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PoseEasingDirection {
    In,
    Out,
    InOut,
}

impl PoseEasingDirection {
    const ALL: [Self; 3] = [Self::In, Self::Out, Self::InOut];

    fn label(self) -> &'static str {
        match self {
            Self::In => "In",
            Self::Out => "Out",
            Self::InOut => "InOut",
        }
    }

    fn from_variant(v: Option<Variant>) -> Self {
        let code = match v {
            Some(Variant::Enum(e)) => e.to_u32(),
            Some(Variant::EnumItem(e)) => e.value,
            _ => return Self::In,
        };
        match code {
            1 => Self::Out,
            2 => Self::InOut,
            _ => Self::In,
        }
    }

    fn to_variant(self) -> Variant {
        let code = match self {
            Self::In => 0,
            Self::Out => 1,
            Self::InOut => 2,
        };
        Variant::Enum(Enum::from_u32(code))
    }
}

fn ease_in_curve(style: PoseEasingStyle, t: f32) -> f32 {
    match style {
        PoseEasingStyle::Linear => t,
        PoseEasingStyle::Constant => if t >= 1.0 { 1.0 } else { 0.0 },
        PoseEasingStyle::Cubic | PoseEasingStyle::CubicV2 => t * t * t,
        PoseEasingStyle::Elastic => {
            if t <= 0.0 || t >= 1.0 {
                return t;
            }
            -(2.0f32.powf(10.0 * (t - 1.0))) * ((t - 1.075) * std::f32::consts::TAU / 0.3).sin()
        }
        PoseEasingStyle::Bounce => {
            let mut u = 1.0 - t;
            let b = if u < 1.0 / 2.75 {
                7.5625 * u * u
            } else if u < 2.0 / 2.75 {
                u -= 1.5 / 2.75;
                7.5625 * u * u + 0.75
            } else if u < 2.5 / 2.75 {
                u -= 2.25 / 2.75;
                7.5625 * u * u + 0.9375
            } else {
                u -= 2.625 / 2.75;
                7.5625 * u * u + 0.984375
            };
            1.0 - b
        }
    }
}

fn evaluate_easing(alpha: f32, style: PoseEasingStyle, dir: PoseEasingDirection) -> f32 {
    let a = alpha.clamp(0.0, 1.0);
    match style {
        PoseEasingStyle::Linear => a,
        PoseEasingStyle::Constant => match dir {
            PoseEasingDirection::In => if a >= 1.0 { 1.0 } else { 0.0 },
            PoseEasingDirection::Out => if a <= 0.0 { 0.0 } else { 1.0 },
            PoseEasingDirection::InOut => if a >= 0.5 { 1.0 } else { 0.0 },
        },
        _ => match dir {
            PoseEasingDirection::In => ease_in_curve(style, a),
            PoseEasingDirection::Out => 1.0 - ease_in_curve(style, 1.0 - a),
            PoseEasingDirection::InOut => {
                if a < 0.5 {
                    ease_in_curve(style, a * 2.0) * 0.5
                } else {
                    1.0 - ease_in_curve(style, (1.0 - a) * 2.0) * 0.5
                }
            }
        },
    }
}

#[derive(Clone, Copy)]
struct PoseData {
    pose_ref: Ref,
    xform: Xform,
    weight: f32,
    easing_style: PoseEasingStyle,
    easing_dir: PoseEasingDirection,
}

#[derive(Clone)]
struct KeyframeMarkerData {
    marker_ref: Ref,
    name: String,
    value: String,
}

#[derive(Clone)]
struct KeyframeData {
    kf_ref: Ref,
    time: f32,
    poses: HashMap<String, PoseData>,
    markers: Vec<KeyframeMarkerData>,
    /// Precomputed normalized & prefix-stripped key indices for O(1) pose lookup.
    norm_index: HashMap<String, String>,
    stripped_index: HashMap<String, String>,
}

impl KeyframeData {
    fn new(
        kf_ref: Ref,
        time: f32,
        poses: HashMap<String, PoseData>,
        markers: Vec<KeyframeMarkerData>,
    ) -> Self {
        let mut norm_index = HashMap::with_capacity(poses.len());
        let mut stripped_index = HashMap::with_capacity(poses.len());
        for (k, p) in &poses {
            let nk = normalize_joint_key(k);
            if !nk.is_empty() {
                let insert = match norm_index.get(&nk).and_then(|ek| poses.get(ek)) {
                    Some(ex) => p.weight > 0.0 && ex.weight <= 0.0,
                    None => true,
                };
                if insert {
                    norm_index.insert(nk, k.clone());
                }
            }
            let sk = strip_rig_prefix_key(k);
            if !sk.is_empty() {
                let insert = match stripped_index.get(&sk).and_then(|ek| poses.get(ek)) {
                    Some(ex) => p.weight > 0.0 && ex.weight <= 0.0,
                    None => true,
                };
                if insert {
                    stripped_index.insert(sk, k.clone());
                }
            }
        }
        Self {
            kf_ref,
            time,
            poses,
            markers,
            norm_index,
            stripped_index,
        }
    }

    /// O(1) zero-allocation pose lookup using precomputed keys on `RigJointInfo`.
    #[inline]
    fn lookup_joint(&self, j: &RigJointInfo) -> Option<&PoseData> {
        if let Some(p) = self.poses.get(&j.part1_name) {
            return Some(p);
        }
        if j.motor_name != j.part1_name {
            if let Some(p) = self.poses.get(&j.motor_name) {
                return Some(p);
            }
        }
        if let Some(k) = self.norm_index.get(&j.norm_name) {
            return self.poses.get(k);
        }
        if j.motor_norm != j.norm_name {
            if let Some(k) = self.norm_index.get(&j.motor_norm) {
                return self.poses.get(k);
            }
        }
        if !j.stripped_name.is_empty() {
            if let Some(k) = self.stripped_index.get(&j.stripped_name) {
                return self.poses.get(k);
            }
        }
        if j.motor_stripped != j.stripped_name && !j.motor_stripped.is_empty() {
            if let Some(k) = self.stripped_index.get(&j.motor_stripped) {
                return self.poses.get(k);
            }
        }
        None
    }

    /// O(1) pose lookup by name/alias without scanning `poses`.
    fn lookup_name(&self, part1_name: &str, motor_name: Option<&str>) -> Option<&PoseData> {
        if let Some(p) = self.poses.get(part1_name) {
            return Some(p);
        }
        if let Some(m) = motor_name {
            if let Some(p) = self.poses.get(m) {
                return Some(p);
            }
        }
        let p1_norm = normalize_joint_key(part1_name);
        if let Some(k) = self.norm_index.get(&p1_norm) {
            return self.poses.get(k);
        }
        if let Some(m) = motor_name {
            let m_norm = normalize_joint_key(m);
            if let Some(k) = self.norm_index.get(&m_norm) {
                return self.poses.get(k);
            }
        }
        let p1_stripped = strip_rig_prefix_key(part1_name);
        if !p1_stripped.is_empty() {
            if let Some(k) = self.stripped_index.get(&p1_stripped) {
                return self.poses.get(k);
            }
        }
        if let Some(m) = motor_name {
            let m_stripped = strip_rig_prefix_key(m);
            if !m_stripped.is_empty() {
                if let Some(k) = self.stripped_index.get(&m_stripped) {
                    return self.poses.get(k);
                }
            }
        }
        None
    }
}

fn normalize_joint_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn strip_rig_prefix_key(s: &str) -> String {
    let mut t = s.trim();
    if let Some((_, tail)) = t.rsplit_once(':') {
        t = tail;
    }
    if let Some((_, tail)) = t.rsplit_once('|') {
        t = tail;
    }
    if let Some((_, tail)) = t.rsplit_once('/') {
        t = tail;
    }
    let lower = t.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("mixamorig") {
        let skip = rest
            .bytes()
            .take_while(|b| b.is_ascii_digit() || *b == b'_' || *b == b'-')
            .count();
        let offset = "mixamorig".len() + skip;
        if offset < t.len() {
            t = &t[offset..];
        }
    } else {
        for prefix in [
            "def-",
            "org-",
            "mch-",
            "valvebiped.bip01_",
            "bip01_",
        ] {
            if lower.starts_with(prefix) && prefix.len() < t.len() {
                t = &t[prefix.len()..];
                break;
            }
        }
    }
    normalize_joint_key(t)
}

/// Resolves a joint entry in a pose/evaluated map by `part1_name` (e.g. `"Right Arm"`),
/// falling back to `motor_name` (e.g. `"Right Shoulder"`), then case/whitespace-insensitive
/// match, then common Mixamo/Blender prefix-stripped match.
fn lookup_joint_value<'a, T>(
    map: &'a HashMap<String, T>,
    part1_name: &str,
    motor_name: Option<&str>,
) -> Option<&'a T> {
    if let Some(v) = map.get(part1_name) {
        return Some(v);
    }
    if let Some(m) = motor_name {
        if let Some(v) = map.get(m) {
            return Some(v);
        }
    }
    let p1_norm = normalize_joint_key(part1_name);
    let m_norm = motor_name.map(normalize_joint_key);
    if let Some((_, v)) = map.iter().find(|(k, _)| {
        let kn = normalize_joint_key(k);
        kn == p1_norm || m_norm.as_deref() == Some(kn.as_str())
    }) {
        return Some(v);
    }
    let p1_stripped = strip_rig_prefix_key(part1_name);
    let m_stripped = motor_name.map(strip_rig_prefix_key);
    if p1_stripped.is_empty() {
        return None;
    }
    map.iter()
        .find(|(k, _)| {
            let ks = strip_rig_prefix_key(k);
            !ks.is_empty() && (ks == p1_stripped || m_stripped.as_deref() == Some(ks.as_str()))
        })
        .map(|(_, v)| v)
}

fn read_f32_prop(doc: &Document, r: Ref, name: &str, default: f32) -> f32 {
    match doc.prop(r, name) {
        Some(Variant::Float32(v)) => v,
        Some(Variant::Float64(v)) => v as f32,
        Some(Variant::Int32(v)) => v as f32,
        Some(Variant::Int64(v)) => v as f32,
        _ => default,
    }
}

fn curve_values_and_times(doc: &Document, r: Ref) -> Option<Vec<u8>> {
    match doc.prop(r, "ValuesAndTimes") {
        Some(Variant::BinaryString(b)) => Some(AsRef::<[u8]>::as_ref(&b).to_vec()),
        Some(Variant::SharedString(s)) => Some(s.data().to_vec()),
        Some(Variant::String(s)) => Some(s.into_bytes()),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct CurveFloatKey {
    tick: i32,
    t: f32,
    mode: u8,
    v: f32,
    lt: f32,
    rt: f32,
}

fn decode_float_curve(data: &[u8]) -> Vec<CurveFloatKey> {
    if data.len() < 16 {
        return Vec::new();
    }
    let version = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    if version != 1 && version != 2 {
        return Vec::new();
    }
    let n = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let times_off = match n.checked_mul(14).and_then(|x| x.checked_add(8)) {
        Some(o) => o,
        None => return Vec::new(),
    };
    let end = match n.checked_mul(4).and_then(|x| x.checked_add(times_off + 8)) {
        Some(e) if e <= data.len() => e,
        _ => return Vec::new(),
    };
    let _ = end;
    let t_ver = u32::from_le_bytes([
        data[times_off],
        data[times_off + 1],
        data[times_off + 2],
        data[times_off + 3],
    ]);
    let t_n = u32::from_le_bytes([
        data[times_off + 4],
        data[times_off + 5],
        data[times_off + 6],
        data[times_off + 7],
    ]) as usize;
    if t_ver != 1 || t_n != n {
        return Vec::new();
    }
    let mut keys = Vec::with_capacity(n);
    for i in 0..n {
        let off = 8 + i * 14;
        let word = u16::from_le_bytes([data[off], data[off + 1]]);
        let mode = (word & 0xff) as u8;
        let v = f32::from_le_bytes([data[off + 2], data[off + 3], data[off + 4], data[off + 5]]);
        let lt = f32::from_le_bytes([data[off + 6], data[off + 7], data[off + 8], data[off + 9]]);
        let rt = f32::from_le_bytes([data[off + 10], data[off + 11], data[off + 12], data[off + 13]]);
        let toff = times_off + 8 + i * 4;
        let tick = i32::from_le_bytes([data[toff], data[toff + 1], data[toff + 2], data[toff + 3]]);
        keys.push(CurveFloatKey {
            tick,
            t: tick as f32 / 2400.0,
            mode,
            v,
            lt,
            rt,
        });
    }
    keys.sort_by_key(|k| k.tick);
    keys
}

fn eval_float_curve(keys: &[CurveFloatKey], t: f32) -> f32 {
    let Some(first) = keys.first() else {
        return 0.0;
    };
    if t <= first.t {
        return first.v;
    }
    let last = keys.last().unwrap();
    if t >= last.t {
        return last.v;
    }
    let next = keys.partition_point(|k| k.t <= t);
    let b = &keys[next.min(keys.len() - 1)];
    let a = &keys[next.saturating_sub(1)];
    if a.mode == 0 || b.t <= a.t {
        return a.v;
    }
    let dt = b.t - a.t;
    let u = (t - a.t) / dt;
    if a.mode == 1 {
        return a.v + (b.v - a.v) * u;
    }
    let rt = if a.rt.is_finite() { a.rt } else { 0.0 };
    let lt = if b.lt.is_finite() { b.lt } else { 0.0 };
    let u2 = u * u;
    let u3 = u2 * u;
    let res = (2.0 * u3 - 3.0 * u2 + 1.0) * a.v
        + (u3 - 2.0 * u2 + u) * dt * rt
        + (-2.0 * u3 + 3.0 * u2) * b.v
        + (u3 - u2) * dt * lt;
    if res.is_finite() { res } else { a.v + (b.v - a.v) * u }
}

#[derive(Clone, Copy)]
struct CurveRotKey {
    tick: i32,
    t: f32,
    mode: u8,
    q: Quat,
}

fn decode_rotation_curve(data: &[u8]) -> Vec<CurveRotKey> {
    if data.len() < 16 {
        return Vec::new();
    }
    let version = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    if version != 1 && version != 2 {
        return Vec::new();
    }
    let n = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let times_off = match n.checked_mul(25).and_then(|x| x.checked_add(8)) {
        Some(o) => o,
        None => return Vec::new(),
    };
    if n.checked_mul(4).and_then(|x| x.checked_add(times_off + 8)).is_none_or(|e| e > data.len()) {
        return Vec::new();
    }
    let t_ver = u32::from_le_bytes([
        data[times_off],
        data[times_off + 1],
        data[times_off + 2],
        data[times_off + 3],
    ]);
    let t_n = u32::from_le_bytes([
        data[times_off + 4],
        data[times_off + 5],
        data[times_off + 6],
        data[times_off + 7],
    ]) as usize;
    if t_ver != 1 || t_n != n {
        return Vec::new();
    }
    let mut keys = Vec::with_capacity(n);
    for i in 0..n {
        let off = 8 + i * 25;
        let mode = data[off] & 3;
        let x = f32::from_le_bytes([data[off + 1], data[off + 2], data[off + 3], data[off + 4]]);
        let y = f32::from_le_bytes([data[off + 5], data[off + 6], data[off + 7], data[off + 8]]);
        let z = f32::from_le_bytes([data[off + 9], data[off + 10], data[off + 11], data[off + 12]]);
        let w = f32::from_le_bytes([data[off + 13], data[off + 14], data[off + 15], data[off + 16]]);
        let q = Quat::from_xyzw(x, y, z, w);
        let q = if q.length_squared() > 1e-8 { q.normalize() } else { Quat::IDENTITY };
        let toff = times_off + 8 + i * 4;
        let tick = i32::from_le_bytes([data[toff], data[toff + 1], data[toff + 2], data[toff + 3]]);
        keys.push(CurveRotKey {
            tick,
            t: tick as f32 / 2400.0,
            mode,
            q,
        });
    }
    keys.sort_by_key(|k| k.tick);
    keys
}

fn eval_rotation_curve(keys: &[CurveRotKey], t: f32) -> Mat3 {
    let Some(first) = keys.first() else {
        return Mat3::IDENTITY;
    };
    if t <= first.t {
        return Mat3::from_quat(first.q);
    }
    let last = keys.last().unwrap();
    if t >= last.t {
        return Mat3::from_quat(last.q);
    }
    let next = keys.partition_point(|k| k.t <= t);
    let b = &keys[next.min(keys.len() - 1)];
    let a = &keys[next.saturating_sub(1)];
    if a.mode == 0 || b.t <= a.t {
        return Mat3::from_quat(a.q);
    }
    let u = ((t - a.t) / (b.t - a.t)).clamp(0.0, 1.0);
    let mut qb = b.q;
    if a.q.dot(qb) < 0.0 {
        qb = -qb;
    }
    Mat3::from_quat(a.q.slerp(qb, u).normalize())
}

fn decode_marker_curve(data: &[u8]) -> Vec<(i32, String)> {
    if data.len() < 16 {
        return Vec::new();
    }
    let version = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    if version != 1 && version != 2 {
        return Vec::new();
    }
    let n = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    if n > data.len() {
        return Vec::new();
    }
    let mut values = Vec::with_capacity(n);
    let mut pos = 8usize;
    for _ in 0..n {
        let Some(rel_nul) = data[pos..].iter().position(|&b| b == 0) else {
            return Vec::new();
        };
        values.push(String::from_utf8_lossy(&data[pos..pos + rel_nul]).into_owned());
        pos += rel_nul + 1;
    }
    if n.checked_mul(4).and_then(|x| x.checked_add(pos + 8)).is_none_or(|e| e > data.len()) {
        return Vec::new();
    }
    let t_ver = u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
    let t_n = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
    if t_ver != 1 || t_n != n {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(n);
    for (i, val) in values.into_iter().enumerate() {
        let toff = pos + 8 + i * 4;
        let tick = i32::from_le_bytes([data[toff], data[toff + 1], data[toff + 2], data[toff + 3]]);
        out.push((tick, val));
    }
    out
}

fn euler_mat_for_order(order_code: u32, xyz: [f32; 3]) -> Mat3 {
    let order = match order_code {
        1 => "XZY",
        2 => "YZX",
        3 => "YXZ",
        4 => "ZXY",
        5 => "ZYX",
        _ => "XYZ",
    };
    order.chars().fold(Mat3::IDENTITY, |m, c| {
        m * match c {
            'X' => Mat3::from_rotation_x(xyz[0]),
            'Y' => Mat3::from_rotation_y(xyz[1]),
            _ => Mat3::from_rotation_z(xyz[2]),
        }
    })
}

fn read_axis_curves(doc: &Document, curve_r: Ref) -> [Vec<CurveFloatKey>; 3] {
    let mut axes: [Vec<CurveFloatKey>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let Some(inst) = doc.dom.get_by_ref(curve_r) else {
        return axes;
    };
    for &ch in inst.children() {
        let Some(ci) = doc.dom.get_by_ref(ch) else {
            continue;
        };
        if ci.class != "FloatCurve" {
            continue;
        }
        let idx = match ci.name.as_str() {
            "X" => 0,
            "Y" => 1,
            "Z" => 2,
            _ => continue,
        };
        if let Some(bytes) = curve_values_and_times(doc, ch) {
            axes[idx] = decode_float_curve(&bytes);
        }
    }
    axes
}

struct CurveJointChannels {
    pos: Option<[Vec<CurveFloatKey>; 3]>,
    euler: Option<(u32, [Vec<CurveFloatKey>; 3])>,
    quat: Option<Vec<CurveRotKey>>,
}

fn read_curve_keyframes(doc: &Document, clip_r: Ref) -> Vec<KeyframeData> {
    let mut joint_channels: Vec<(String, CurveJointChannels)> = Vec::new();
    let mut ticks: std::collections::BTreeSet<i32> = std::collections::BTreeSet::new();
    let mut marker_map: HashMap<i32, Vec<KeyframeMarkerData>> = HashMap::new();

    for desc in doc.dom.descendants_of(clip_r) {
        let r = desc.referent();
        if r == clip_r {
            continue;
        }
        if desc.class == "MarkerCurve" {
            if let Some(bytes) = curve_values_and_times(doc, r) {
                for (tick, val) in decode_marker_curve(&bytes) {
                    ticks.insert(tick);
                    if desc.name != "NamedKeyframeEvent" {
                        marker_map.entry(tick).or_default().push(KeyframeMarkerData {
                            marker_ref: r,
                            name: desc.name.clone(),
                            value: val,
                        });
                    }
                }
            }
            continue;
        }
        if desc.class != "Folder" || desc.name == "FaceControls" {
            continue;
        }
        let mut pos = None;
        let mut euler = None;
        let mut quat = None;
        for &ch in desc.children() {
            let Some(ci) = doc.dom.get_by_ref(ch) else {
                continue;
            };
            match ci.class.as_str() {
                "Vector3Curve" => {
                    let axes = read_axis_curves(doc, ch);
                    for ax in &axes {
                        for k in ax {
                            ticks.insert(k.tick);
                        }
                    }
                    if axes.iter().any(|a| !a.is_empty()) {
                        pos = Some(axes);
                    }
                }
                "EulerRotationCurve" => {
                    let axes = read_axis_curves(doc, ch);
                    for ax in &axes {
                        for k in ax {
                            ticks.insert(k.tick);
                        }
                    }
                    let order = match doc.prop(ch, "RotationOrder") {
                        Some(Variant::Enum(e)) => e.to_u32(),
                        Some(Variant::EnumItem(e)) => e.value,
                        _ => 0,
                    };
                    if axes.iter().any(|a| !a.is_empty()) {
                        euler = Some((order, axes));
                    }
                }
                "RotationCurve" => {
                    if let Some(bytes) = curve_values_and_times(doc, ch) {
                        let keys = decode_rotation_curve(&bytes);
                        for k in &keys {
                            ticks.insert(k.tick);
                        }
                        if !keys.is_empty() {
                            quat = Some(keys);
                        }
                    }
                }
                _ => {}
            }
        }
        if pos.is_some() || euler.is_some() || quat.is_some() {
            joint_channels.push((
                desc.name.clone(),
                CurveJointChannels { pos, euler, quat },
            ));
        }
    }

    let mut kfs = Vec::with_capacity(ticks.len());
    for tick in ticks {
        let time = tick as f32 / 2400.0;
        let mut poses = HashMap::new();
        for (name, ch) in &joint_channels {
            let p = match &ch.pos {
                Some(axes) => Vec3::new(
                    eval_float_curve(&axes[0], time),
                    eval_float_curve(&axes[1], time),
                    eval_float_curve(&axes[2], time),
                ),
                None => Vec3::ZERO,
            };
            let rot = if let Some(qkeys) = &ch.quat {
                eval_rotation_curve(qkeys, time)
            } else if let Some((order, axes)) = &ch.euler {
                euler_mat_for_order(
                    *order,
                    [
                        eval_float_curve(&axes[0], time),
                        eval_float_curve(&axes[1], time),
                        eval_float_curve(&axes[2], time),
                    ],
                )
            } else {
                Mat3::IDENTITY
            };
            poses.insert(
                name.clone(),
                PoseData {
                    pose_ref: Ref::none(),
                    xform: Xform { pos: p, rot },
                    weight: 1.0,
                    easing_style: PoseEasingStyle::Linear,
                    easing_dir: PoseEasingDirection::In,
                },
            );
        }
        let markers = marker_map.remove(&tick).unwrap_or_default();
        kfs.push(KeyframeData::new(Ref::none(), time, poses, markers));
    }
    kfs
}

fn read_keyframes(doc: &Document, clip_r: Ref) -> Vec<KeyframeData> {
    let Some(clip) = doc.dom.get_by_ref(clip_r) else {
        return Vec::new();
    };
    if clip.class == "CurveAnimation" {
        return read_curve_keyframes(doc, clip_r);
    }
    let mut kfs = Vec::new();
    for &child in clip.children() {
        let Some(kf_inst) = doc.dom.get_by_ref(child) else {
            continue;
        };
        if kf_inst.class != "Keyframe" {
            continue;
        }
        let raw_time = read_f32_prop(doc, child, "Time", 0.0);
        let time = if raw_time.is_finite() { raw_time.max(0.0) } else { 0.0 };
        let mut poses: HashMap<String, PoseData> = HashMap::new();
        for desc in doc.dom.descendants_of(child) {
            if desc.class == "Pose" {
                let pr = desc.referent();
                let xf = match doc.prop(pr, "CFrame") {
                    Some(Variant::CFrame(cf)) => {
                        let raw = Xform::from_cframe(&cf);
                        Xform {
                            pos: if raw.pos.is_finite() { raw.pos } else { Vec3::ZERO },
                            rot: if raw.rot.is_finite() { raw.rot } else { Mat3::IDENTITY },
                        }
                    }
                    _ => Xform {
                        pos: Vec3::ZERO,
                        rot: Mat3::IDENTITY,
                    },
                };
                // Roblox Pose.Weight defaults to 1.0 when omitted.
                let weight = read_f32_prop(doc, pr, "Weight", 1.0);
                let easing_style = PoseEasingStyle::from_variant(doc.prop(pr, "EasingStyle"));
                let easing_dir = PoseEasingDirection::from_variant(doc.prop(pr, "EasingDirection"));
                // Never clobber an active (weight > 0) pose with a zero-weight structural pose of the same name.
                let should_insert = match poses.get(&desc.name) {
                    Some(existing) => weight > 0.0 || existing.weight <= 0.0,
                    None => true,
                };
                if should_insert {
                    poses.insert(
                        desc.name.clone(),
                        PoseData {
                            pose_ref: pr,
                            xform: xf,
                            weight,
                            easing_style,
                            easing_dir,
                        },
                    );
                }
            }
        }
        let mut markers = Vec::new();
        for &mc in kf_inst.children() {
            let Some(m_inst) = doc.dom.get_by_ref(mc) else {
                continue;
            };
            if m_inst.class == "KeyframeMarker" {
                let value = match doc.prop(mc, "Value") {
                    Some(Variant::String(s)) => s,
                    _ => String::new(),
                };
                markers.push(KeyframeMarkerData {
                    marker_ref: mc,
                    name: m_inst.name.clone(),
                    value,
                });
            }
        }
        kfs.push(KeyframeData::new(child, time, poses, markers));
    }
    kfs.sort_by(|a, b| a.time.total_cmp(&b.time));
    // Merge duplicate keyframes that share the same timestamp (e.g. an empty t=0 Keyframe
    // paired with an AI-created t=0 Keyframe) so timeline evaluation and playback are deterministic.
    let mut merged: Vec<KeyframeData> = Vec::with_capacity(kfs.len());
    for kf in kfs {
        if let Some(last) = merged.last_mut() {
            if (last.time - kf.time).abs() < 1e-4 {
                let mut poses = std::mem::take(&mut last.poses);
                for (name, pd) in kf.poses {
                    let should_insert = match poses.get(&name) {
                        Some(existing) => pd.weight > 0.0 || existing.weight <= 0.0,
                        None => true,
                    };
                    if should_insert {
                        poses.insert(name, pd);
                    }
                }
                let mut markers = std::mem::take(&mut last.markers);
                markers.extend(kf.markers);
                let keep_ref = if last.kf_ref.is_some() { last.kf_ref } else { kf.kf_ref };
                *last = KeyframeData::new(keep_ref, last.time, poses, markers);
                continue;
            }
        }
        merged.push(kf);
    }
    merged
}

fn parse_roblox_asset_id(input: &str) -> Option<u64> {
    let s = input.trim();
    if let Some(rest) = s.strip_prefix("rbxassetid://") {
        return rest.trim().parse::<u64>().ok();
    }
    if let Ok(id) = s.parse::<u64>() {
        return Some(id);
    }
    for marker in ["id=", "/assets/", "/asset/", "/library/", "/catalog/", "/animations/"] {
        if let Some(pos) = s.find(marker) {
            let tail = &s[pos + marker.len()..];
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(id) = digits.parse::<u64>() {
                return Some(id);
            }
        }
    }
    let mut best = "";
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let run = &s[start..i];
            if run.len() > best.len() {
                best = run;
            }
        } else {
            i += 1;
        }
    }
    best.parse::<u64>().ok()
}

fn clip_duration(kfs: &[KeyframeData]) -> f32 {
    kfs.iter().map(|k| k.time).fold(0.0f32, f32::max)
}

fn safe_quat_from_mat3(m: &Mat3) -> Quat {
    if !m.is_finite() {
        return Quat::IDENTITY;
    }
    // Gram-Schmidt orthonormalization prevents Quat::from_mat3 panics or mangled limbs
    // when an imported or AI-authored Pose.CFrame has scaled, skewed, or zero basis columns.
    let x_len = m.x_axis.length();
    if !x_len.is_finite() || x_len < 1e-6 {
        return Quat::IDENTITY;
    }
    let x = m.x_axis / x_len;
    let y_raw = m.y_axis - x * m.y_axis.dot(x);
    let y_len = y_raw.length();
    if !y_len.is_finite() || y_len < 1e-6 {
        return Quat::IDENTITY;
    }
    let y = y_raw / y_len;
    let z = x.cross(y);
    let ortho = Mat3::from_cols(x, y, z);
    let q = Quat::from_mat3(&ortho);
    if q.is_finite() && q.length_squared() > 1e-8 {
        q.normalize()
    } else {
        Quat::IDENTITY
    }
}

fn slerp_xform(a: Xform, b: Xform, alpha: f32) -> Xform {
    let a_pos = if a.pos.is_finite() { a.pos } else { Vec3::ZERO };
    let b_pos = if b.pos.is_finite() { b.pos } else { Vec3::ZERO };
    let pos = a_pos.lerp(b_pos, alpha);
    let qa = safe_quat_from_mat3(&a.rot);
    let mut qb = safe_quat_from_mat3(&b.rot);
    if qa.dot(qb) < 0.0 {
        qb = -qb;
    }
    let q = if (0.0..=1.0).contains(&alpha) {
        qa.slerp(qb, alpha)
    } else {
        let delta = (qa.conjugate() * qb).normalize();
        let (axis, angle) = delta.to_axis_angle();
        (qa * Quat::from_axis_angle(axis, angle * alpha)).normalize()
    };
    let q = if q.is_finite() && q.length_squared() > 1e-8 {
        q.normalize()
    } else {
        Quat::IDENTITY
    };
    Xform {
        pos: if pos.is_finite() { pos } else { Vec3::ZERO },
        rot: Mat3::from_quat(q),
    }
}

/// Evaluates the KeyframeSequence at time `t`, returning per-joint-name Xform
/// with per-keyframe PoseEasingStyle and PoseEasingDirection curves.
fn evaluate_clip(kfs: &[KeyframeData], t: f32) -> HashMap<String, Xform> {
    // Track only the bracketing keyframe pair (prev <= t, next >= t) per joint in a single pass,
    // grouping by normalized key so slight casing/spacing differences across keyframes still interpolate.
    let mut bracket: HashMap<String, (&str, Option<(f32, &PoseData)>, Option<(f32, &PoseData)>)> =
        HashMap::new();
    for kf in kfs {
        for (name, p) in &kf.poses {
            if p.weight <= 0.0 {
                continue;
            }
            let norm = normalize_joint_key(name);
            let key = if norm.is_empty() { name.clone() } else { norm };
            let entry = bracket.entry(key).or_insert((name.as_str(), None, None));
            if kf.time <= t {
                entry.1 = Some((kf.time, p));
            } else if entry.2.is_none() {
                entry.2 = Some((kf.time, p));
            }
        }
    }
    let mut out = HashMap::with_capacity(bracket.len());
    for (_, (canonical_name, prev, next)) in bracket {
        let xf = match (prev, next) {
            (Some((t0, p0)), Some((t1, p1))) => {
                let span = (t1 - t0).max(1e-5);
                let raw = (t - t0) / span;
                let eased = evaluate_easing(raw, p0.easing_style, p0.easing_dir);
                slerp_xform(p0.xform, p1.xform, eased)
            }
            (Some((_, p0)), None) => p0.xform,
            (None, Some((_, p1))) => p1.xform,
            (None, None) => continue,
        };
        out.insert(canonical_name.to_string(), xf);
    }
    out
}

/// Evaluates a single joint at time `t` in O(kfs.len()) with zero HashMap allocations.
fn evaluate_single_joint(
    kfs: &[KeyframeData],
    t: f32,
    joint_name: &str,
    motor_alias: Option<&str>,
) -> Xform {
    let mut prev: Option<(f32, &PoseData)> = None;
    let mut next: Option<(f32, &PoseData)> = None;
    for kf in kfs {
        let Some(p) = kf.lookup_name(joint_name, motor_alias) else {
            continue;
        };
        if p.weight <= 0.0 {
            continue;
        }
        if kf.time <= t {
            prev = Some((kf.time, p));
        } else if next.is_none() {
            next = Some((kf.time, p));
            break;
        }
    }
    match (prev, next) {
        (Some((t0, p0)), Some((t1, p1))) => {
            let span = (t1 - t0).max(1e-5);
            let raw = (t - t0) / span;
            let eased = evaluate_easing(raw, p0.easing_style, p0.easing_dir);
            slerp_xform(p0.xform, p1.xform, eased)
        }
        (Some((_, p0)), None) => p0.xform,
        (None, Some((_, p1))) => p1.xform,
        (None, None) => Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        },
    }
}

fn part_cframe(doc: &Document, r: Ref) -> Xform {
    match doc.prop(r, "CFrame") {
        Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
        _ => Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        },
    }
}

fn part_size(doc: &Document, r: Ref) -> Vec3 {
    match doc.prop(r, "Size").or_else(|| doc.prop(r, "size")) {
        Some(Variant::Vector3(v)) => Vec3::new(v.x.abs(), v.y.abs(), v.z.abs()),
        _ => Vec3::ONE,
    }
}

/// Exact world-space `(min_y, max_y)` bounds of an oriented bounding box.
fn obb_y_bounds(xf: &Xform, size: Vec3) -> (f32, f32) {
    let half = size.abs() * 0.5;
    let ext_y = xf.rot.x_axis.y.abs() * half.x
        + xf.rot.y_axis.y.abs() * half.y
        + xf.rot.z_axis.y.abs() * half.z;
    (xf.pos.y - ext_y, xf.pos.y + ext_y)
}

/// Exact world-space `(min_x, max_x, min_z, max_z)` bounds of an oriented bounding box.
fn obb_xz_bounds(xf: &Xform, size: Vec3) -> (f32, f32, f32, f32) {
    let half = size.abs() * 0.5;
    let ext_x = xf.rot.x_axis.x.abs() * half.x
        + xf.rot.y_axis.x.abs() * half.y
        + xf.rot.z_axis.x.abs() * half.z;
    let ext_z = xf.rot.x_axis.z.abs() * half.x
        + xf.rot.y_axis.z.abs() * half.y
        + xf.rot.z_axis.z.abs() * half.z;
    (
        xf.pos.x - ext_x,
        xf.pos.x + ext_x,
        xf.pos.z - ext_z,
        xf.pos.z + ext_z,
    )
}

/// Scans `Workspace` descendants (skipping `rig_r`'s subtree and `CanCollide == false` parts)
/// for collidable `BasePart`s supporting `(rest_root.pos.x, rest_root.pos.z)` within a 1.5-stud
/// stance margin whose `top_y <= rest_root.pos.y + 0.05`, returning the highest supporting surface
/// (e.g. `SpawnLocation` over `Baseplate`), falling back to `Workspace > Baseplate` top Y or `0.0`.
fn detect_rig_floor_y(doc: &Document, rig_r: Ref, rest_root: Xform) -> f32 {
    const STANCE_MARGIN: f32 = 1.5;
    let Some(ws) = doc.workspace() else {
        return 0.0;
    };
    let Some(ws_inst) = doc.dom.get_by_ref(ws) else {
        return 0.0;
    };

    let mut stack: Vec<Ref> = ws_inst.children().to_vec();
    let mut best_y: Option<f32> = None;
    let mut baseplate_top_y: Option<f32> = None;

    while let Some(r) = stack.pop() {
        if r == rig_r {
            continue;
        }
        let Some(inst) = doc.dom.get_by_ref(r) else {
            continue;
        };
        if !is_anim_data_subtree_class(inst.class.as_str()) {
            stack.extend_from_slice(inst.children());
        }
        if !rustudio_core::doc::is_a(inst.class.as_str(), "BasePart") {
            continue;
        }
        if matches!(doc.prop(r, "CanCollide"), Some(Variant::Bool(false))) {
            continue;
        }

        let xf = part_cframe(doc, r);
        let size = part_size(doc, r);
        let (_, top_y) = obb_y_bounds(&xf, size);
        if !top_y.is_finite() {
            continue;
        }

        if inst.parent() == ws && inst.name.eq_ignore_ascii_case("Baseplate") {
            baseplate_top_y = Some(baseplate_top_y.map_or(top_y, |cur| cur.max(top_y)));
        }

        if top_y > rest_root.pos.y + 0.05 {
            continue;
        }

        let (min_x, max_x, min_z, max_z) = obb_xz_bounds(&xf, size);
        if rest_root.pos.x >= min_x - STANCE_MARGIN
            && rest_root.pos.x <= max_x + STANCE_MARGIN
            && rest_root.pos.z >= min_z - STANCE_MARGIN
            && rest_root.pos.z <= max_z + STANCE_MARGIN
        {
            best_y = Some(best_y.map_or(top_y, |cur| cur.max(top_y)));
        }
    }

    best_y.or(baseplate_top_y).unwrap_or(0.0)
}

/// Computes the exact minimum Y across all physical `BasePart`s in `solved` + `extra_solved`
/// (excluding `root_part` when other limbs exist). If `min_y < floor_y`, uniformly lifts all
/// `solved` and `extra_solved` transforms by `floor_y - min_y` in `+Y` without mutating
/// `Motor6D.Transform` or exported `KeyframeSequence` data. Returns the applied Y lift.
fn enforce_floor_contact(
    doc: &Document,
    root_part: Ref,
    solved: &mut [(Ref, Xform)],
    extra_solved: &mut [(Ref, Xform)],
    floor_y: f32,
) -> f32 {
    if !floor_y.is_finite() {
        return 0.0;
    }
    let has_non_root_limb = solved
        .iter()
        .chain(extra_solved.iter())
        .any(|&(r, _)| {
            r != root_part
                && doc
                    .class_of(r)
                    .is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart"))
        });

    let mut min_y = f32::INFINITY;
    for &(r, xf) in solved.iter().chain(extra_solved.iter()) {
        if has_non_root_limb && r == root_part {
            continue;
        }
        if !doc
            .class_of(r)
            .is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart"))
        {
            continue;
        }
        let size = part_size(doc, r);
        let (part_min_y, _) = obb_y_bounds(&xf, size);
        if part_min_y.is_finite() {
            min_y = min_y.min(part_min_y);
        }
    }

    if min_y.is_finite() && min_y < floor_y {
        let lift = floor_y - min_y;
        for (_, xf) in solved.iter_mut() {
            xf.pos.y += lift;
        }
        for (_, xf) in extra_solved.iter_mut() {
            xf.pos.y += lift;
        }
        lift
    } else {
        0.0
    }
}

fn cframe_identity() -> CFrame {
    Xform {
        pos: Vec3::ZERO,
        rot: Mat3::IDENTITY,
    }
    .to_cframe()
}

// ---------------------------------------------------------------------------
// RuANIMATOR Pro Helpers (Snapping, Ping-Pong, Mirroring, Hierarchy, Retiming)
// ---------------------------------------------------------------------------

/// Snaps a timestamp to the nearest frame at `fps` when `snap` is enabled,
/// or rounds cleanly to 0.01s otherwise.
fn snap_time_to_fps(time: f32, fps: u32, snap: bool) -> f32 {
    let t = time.max(0.0);
    if snap && fps > 0 {
        let f = (t * fps as f32).round();
        ((f / fps as f32) * 10000.0).round() / 10000.0
    } else {
        (t * 100.0).round() / 100.0
    }
}

fn time_to_frame(time: f32, fps: u32) -> i32 {
    (time.max(0.0) * fps.max(1) as f32).round() as i32
}

/// Advances playback time with optional looping and ping-pong bounce.
/// Returns `(new_time, new_reverse_flag, still_playing)`.
fn advance_playback_time(
    time: f32,
    dt: f32,
    speed: f32,
    duration: f32,
    looping: bool,
    ping_pong: bool,
    reverse: bool,
) -> (f32, bool, bool) {
    let dur = duration.max(1e-4);
    let step = dt.max(0.0) * speed.max(0.0);
    if !ping_pong {
        let next = time + step;
        if next > dur {
            if looping {
                (next % dur, false, true)
            } else {
                (dur, false, false)
            }
        } else {
            (next.max(0.0), false, true)
        }
    } else {
        let mut t = time.clamp(0.0, dur);
        let mut rev = reverse;
        let mut rem = step;
        let mut guard = 0;
        while rem > 1e-6 && guard < 16 {
            guard += 1;
            if !rev {
                let to_end = dur - t;
                if rem >= to_end {
                    t = dur;
                    rem -= to_end;
                    rev = true;
                } else {
                    t += rem;
                    rem = 0.0;
                }
            } else {
                let to_start = t;
                if rem >= to_start {
                    t = 0.0;
                    rem -= to_start;
                    if looping {
                        rev = false;
                    } else {
                        return (0.0, false, false);
                    }
                } else {
                    t -= rem;
                    rem = 0.0;
                }
            }
        }
        (t.clamp(0.0, dur), rev, true)
    }
}

/// Mirrors a joint name between Left and Right across R6, R15, Mixamo, and Blender conventions.
/// Returns `None` for center/unpaired joints (e.g. `Head`, `Torso`, `HumanoidRootPart`).
fn mirror_joint_name(name: &str) -> Option<String> {
    // 1. Word-level Left/Right swap (case-preserving, works for R6, R15, Mixamo)
    for (a, b) in [("Left", "Right"), ("left", "right"), ("LEFT", "RIGHT")] {
        if let Some(pos) = name.find(a) {
            let mut out = String::with_capacity(name.len() + 1);
            out.push_str(&name[..pos]);
            out.push_str(b);
            out.push_str(&name[pos + a.len()..]);
            return Some(out);
        }
        if let Some(pos) = name.find(b) {
            let mut out = String::with_capacity(name.len());
            out.push_str(&name[..pos]);
            out.push_str(a);
            out.push_str(&name[pos + b.len()..]);
            return Some(out);
        }
    }
    // 2. Blender / custom suffix conventions (.L/.R, _L/_R, -L/-R, .l/.r, _l/_r, -l/-r)
    for (a, b) in [
        (".L", ".R"),
        ("_L", "_R"),
        ("-L", "-R"),
        (".l", ".r"),
        ("_l", "_r"),
        ("-l", "-r"),
    ] {
        if let Some(stem) = name.strip_suffix(a) {
            return Some(format!("{stem}{b}"));
        }
        if let Some(stem) = name.strip_suffix(b) {
            return Some(format!("{stem}{a}"));
        }
    }
    // 3. Prefix conventions (L_/R_, L./R., l_/r_)
    for (a, b) in [("L_", "R_"), ("L.", "R."), ("l_", "r_"), ("l.", "r.")] {
        if let Some(rest) = name.strip_prefix(a) {
            return Some(format!("{b}{rest}"));
        }
        if let Some(rest) = name.strip_prefix(b) {
            return Some(format!("{a}{rest}"));
        }
    }
    None
}

/// Mirrors a local joint `Xform` across the YZ sagittal plane:
/// negates X translation and negates Y and Z rotation while preserving X pitch rotation.
fn mirror_xform_lr(xf: Xform) -> Xform {
    let pos = Vec3::new(-xf.pos.x, xf.pos.y, xf.pos.z);
    let q = safe_quat_from_mat3(&xf.rot);
    let mq = Quat::from_xyzw(q.x, -q.y, -q.z, q.w);
    let mq = if mq.is_finite() && mq.length_squared() > 1e-8 {
        mq.normalize()
    } else {
        Quat::IDENTITY
    };
    Xform {
        pos,
        rot: Mat3::from_quat(mq),
    }
}

/// Mirrors an entire pose map Left <-> Right (swapping paired limb names and mirroring transforms).
fn mirror_pose_map(poses: &HashMap<String, Xform>) -> HashMap<String, Xform> {
    let mut out = HashMap::with_capacity(poses.len());
    for (name, xf) in poses {
        let target = mirror_joint_name(name).unwrap_or_else(|| name.clone());
        out.insert(target, mirror_xform_lr(*xf));
    }
    out
}

#[derive(Clone)]
struct JointTreeRow {
    joint_idx: usize,
    depth: usize,
    has_children: bool,
}

/// Builds a depth-first parent->child hierarchy for R6, R15, and Bone rigs,
/// honoring `collapsed` joint names.
fn build_joint_tree(joints: &[RigJointInfo], collapsed: &HashSet<String>) -> Vec<JointTreeRow> {
    if joints.is_empty() {
        return Vec::new();
    }
    let name_to_idx: HashMap<&str, usize> = joints
        .iter()
        .enumerate()
        .map(|(i, j)| (j.part1_name.as_str(), i))
        .collect();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); joints.len()];
    let mut roots: Vec<usize> = Vec::new();
    for (i, j) in joints.iter().enumerate() {
        if let Some(&parent_idx) = name_to_idx.get(j.part0_name.as_str()) {
            if parent_idx != i {
                children[parent_idx].push(i);
                continue;
            }
        }
        roots.push(i);
    }

    fn dfs(
        idx: usize,
        depth: usize,
        joints: &[RigJointInfo],
        children: &[Vec<usize>],
        collapsed: &HashSet<String>,
        visited: &mut [bool],
        out: &mut Vec<JointTreeRow>,
    ) {
        if visited[idx] {
            return;
        }
        visited[idx] = true;
        let has_children = !children[idx].is_empty();
        out.push(JointTreeRow {
            joint_idx: idx,
            depth,
            has_children,
        });
        if has_children && !collapsed.contains(&joints[idx].part1_name) {
            for &ch in &children[idx] {
                dfs(ch, depth + 1, joints, children, collapsed, visited, out);
            }
        }
    }

    let mut visited = vec![false; joints.len()];
    let mut out = Vec::with_capacity(joints.len());
    for r in roots {
        dfs(r, 0, joints, &children, collapsed, &mut visited, &mut out);
    }
    // Include any cyclic/orphan joints safely
    for i in 0..joints.len() {
        if !visited[i] {
            dfs(i, 0, joints, &children, collapsed, &mut visited, &mut out);
        }
    }
    out
}

/// Retimes a `Keyframe` instance in `doc` with optional FPS snapping and returns the final timestamp.
#[allow(dead_code)]
fn retime_keyframe_in_doc(
    doc: &mut Document,
    kf_r: Ref,
    new_time: f32,
    fps: u32,
    snap: bool,
) -> f32 {
    let snapped = snap_time_to_fps(new_time.max(0.0), fps, snap);
    if doc.exists(kf_r) {
        doc.set_props(
            "Retime Keyframe",
            vec![(kf_r, ustr("Time"), Variant::Float32(snapped))],
            None,
        );
    }
    snapped
}

/// Reverses all `Keyframe` timestamps in a `KeyframeSequence` around its max duration
/// in a single atomic undo step. Returns `true` if reversed.
fn reverse_clip_in_doc(doc: &mut Document, clip_r: Ref) -> bool {
    if doc.class_of(clip_r).as_deref() != Some("KeyframeSequence") {
        return false;
    }
    let kfs = read_keyframes(doc, clip_r);
    if kfs.len() < 2 {
        return false;
    }
    let max_t = clip_duration(&kfs);
    if max_t <= 1e-5 {
        return false;
    }
    let mut edits = Vec::with_capacity(kfs.len());
    for kf in &kfs {
        if kf.kf_ref.is_some() {
            let rev_t = (((max_t - kf.time).max(0.0)) * 10000.0).round() / 10000.0;
            edits.push((kf.kf_ref, ustr("Time"), Variant::Float32(rev_t)));
        }
    }
    if edits.is_empty() {
        return false;
    }
    doc.set_props("Reverse Animation Clip", edits, None);
    true
}

// ---------------------------------------------------------------------------
// Editor Integration Methods
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Real Vector Icon Helpers (Tabler Icons via rustudio_engine::ti::paint)
// ---------------------------------------------------------------------------

/// Computes the responsive or user-resized left joint-tree column width for RuANIMATOR.
/// Keeps mobile/narrow viewports compact (105..=135px by default) while allowing smooth resizing.
fn compute_tree_col_width(total_w: f32, custom: Option<f32>, is_mobile: bool) -> f32 {
    let max_w = (total_w * 0.48).max(105.0);
    if let Some(w) = custom {
        return w.clamp(105.0, max_w);
    }
    if is_mobile || total_w < 760.0 {
        (total_w * 0.25).clamp(105.0, 135.0)
    } else {
        (total_w * 0.22).clamp(135.0, 185.0)
    }
}

/// Applies a horizontal scroll/drag pixel delta to the normalized `[0.0, 1.0]` timeline pan offset.
/// Positive `scroll_delta_x` (swiping/scrolling right, revealing earlier time) decreases `pan`.
fn anim_scroll_source() -> egui::scroll_area::ScrollSource {
    egui::scroll_area::ScrollSource {
        drag: if cfg!(target_os = "android") {
            egui::scroll_area::DragScroll::Never
        } else {
            egui::scroll_area::DragScroll::OnTouch
        },
        ..Default::default()
    }
}

fn apply_timeline_pan_delta(pan: f32, scroll_delta_x: f32, max_pan_px: f32) -> f32 {
    if max_pan_px <= 0.5 || !scroll_delta_x.is_finite() {
        return pan.clamp(0.0, 1.0);
    }
    (pan - scroll_delta_x / max_pan_px).clamp(0.0, 1.0)
}

#[allow(dead_code)]
fn icon_btn(
    ui: &mut egui::Ui,
    icon: &str,
    tooltip: &str,
    active: bool,
    accent: Color32,
    enabled: bool,
    size: Vec2,
) -> egui::Response {
    let pal = anim_pal();
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    if ui.is_rect_visible(rect) {
        let hovered = enabled && resp.hovered();
        let fill = if !enabled {
            pal.panel_alt
        } else if active {
            accent
        } else if hovered {
            pal.pill_hover
        } else {
            pal.pill_bg
        };
        let stroke_col = if !enabled {
            pal.border_subtle
        } else if active {
            accent
        } else if hovered {
            pal.anim_accent
        } else {
            pal.border
        };
        let fg = if !enabled {
            pal.text_dim
        } else if active {
            pal.text_on_accent
        } else if hovered {
            pal.text
        } else {
            pal.text_muted
        };
        let p = ui.painter();
        p.rect_filled(rect, 4.0, fill);
        p.rect_stroke(rect, 4.0, Stroke::new(1.0, stroke_col), egui::StrokeKind::Inside);
        let icon_side = (size.x.min(size.y) * 0.68).clamp(12.0, 18.0);
        let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(icon_side));
        ti::paint(p, icon_rect, icon, fg);
    }
    if !tooltip.is_empty() {
        resp.on_hover_text(tooltip)
    } else {
        resp
    }
}

#[allow(dead_code)]
fn icon_label_btn(
    ui: &mut egui::Ui,
    icon: &str,
    label: &str,
    active: bool,
    accent: Color32,
    enabled: bool,
    btn_h: f32,
) -> egui::Response {
    let pal = anim_pal();
    let font = FontId::proportional(11.5);
    let fg = if !enabled {
        pal.text_dim
    } else if active {
        pal.text_on_accent
    } else {
        pal.text
    };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, fg);
    let icon_side = (btn_h * 0.60).clamp(12.0, 16.0);
    let pad_x = 6.0;
    let gap = 4.0;
    let total_w = pad_x + icon_side + gap + galley.size().x + pad_x;
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(total_w, btn_h), sense);
    if ui.is_rect_visible(rect) {
        let hovered = enabled && resp.hovered();
        let fill = if !enabled {
            pal.panel_alt
        } else if active {
            accent
        } else if hovered {
            pal.pill_hover
        } else {
            pal.pill_bg
        };
        let stroke_col = if !enabled {
            pal.border_subtle
        } else if active {
            accent
        } else if hovered {
            pal.anim_accent
        } else {
            pal.border
        };
        let p = ui.painter();
        p.rect_filled(rect, 4.0, fill);
        p.rect_stroke(rect, 4.0, Stroke::new(1.0, stroke_col), egui::StrokeKind::Inside);
        let icon_center = Pos2::new(rect.min.x + pad_x + icon_side * 0.5, rect.center().y);
        ti::paint(p, Rect::from_center_size(icon_center, Vec2::splat(icon_side)), icon, fg);
        let text_pos = Pos2::new(
            rect.min.x + pad_x + icon_side + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        p.galley(text_pos, galley, fg);
    }
    resp
}

fn inline_icon_btn(
    ui: &mut egui::Ui,
    icon: &str,
    tooltip: &str,
    color: Color32,
    size: Vec2,
) -> egui::Response {
    let pal = anim_pal();
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if resp.hovered() {
            p.rect_filled(rect, 3.0, pal.accent_soft);
        }
        let icon_side = (size.x.min(size.y) * 0.78).clamp(11.0, 16.0);
        ti::paint(p, Rect::from_center_size(rect.center(), Vec2::splat(icon_side)), icon, color);
    }
    if !tooltip.is_empty() {
        resp.on_hover_text(tooltip)
    } else {
        resp
    }
}

/// Computes the new channel value during a vertical Graph Editor drag relative to the
/// grab start point (`start_val`, `start_pointer_y`), preventing initial snap jumps and
/// 180-degree Euler-unwrap spikes.
fn graph_drag_value(
    start_val: f32,
    start_pointer_y: f32,
    cur_pointer_y: f32,
    plot_height: f32,
    is_rot: bool,
) -> f32 {
    let span = if is_rot { 360.0 } else { 10.0 };
    let dy = start_pointer_y - cur_pointer_y;
    let delta = dy * (span / plot_height.max(1.0));
    if is_rot {
        (start_val + delta).clamp(-180.0, 180.0)
    } else {
        (start_val + delta).clamp(-5.0, 5.0)
    }
}

/// Applies a single dragged channel value (`0..3` = RX/RY/RZ deg, `3..6` = PX/PY/PZ studs)
/// onto the frozen start position & Euler degrees captured when the drag began.
fn apply_graph_channel_value(
    orig_pos: Vec3,
    orig_deg: Vec3,
    channel: usize,
    new_val: f32,
) -> Xform {
    let mut deg = orig_deg;
    let mut p = orig_pos;
    match channel {
        0 => deg.x = new_val,
        1 => deg.y = new_val,
        2 => deg.z = new_val,
        3 => p.x = new_val,
        4 => p.y = new_val,
        _ => p.z = new_val,
    }
    Xform::from_orientation_deg(p, deg)
}

fn sanitize_xform(xf: Xform) -> Xform {
    Xform {
        pos: if xf.pos.is_finite() { xf.pos } else { Vec3::ZERO },
        rot: Mat3::from_quat(safe_quat_from_mat3(&xf.rot)),
    }
}

/// Evaluates `evaluated` joint transforms onto `rig_r`, writing `Motor6D.Transform` and
/// propagating `Part1.CFrame = Part0.CFrame * C0 * Transform * C1^-1` top-down through
/// both the primary `Rig::read` hierarchy and any disconnected/non-standard `Motor6D`
/// or `AnimationConstraint` chains, plus skinned `Bone.Transform` nodes.
struct EvaluatedLookup<'a> {
    exact: &'a HashMap<String, Xform>,
    norm: HashMap<String, Xform>,
    stripped: HashMap<String, Xform>,
}

impl<'a> EvaluatedLookup<'a> {
    fn new(exact: &'a HashMap<String, Xform>) -> Self {
        let mut norm = HashMap::with_capacity(exact.len());
        let mut stripped = HashMap::with_capacity(exact.len());
        for (k, &xf) in exact {
            let nk = normalize_joint_key(k);
            if !nk.is_empty() {
                norm.entry(nk).or_insert(xf);
            }
            let sk = strip_rig_prefix_key(k);
            if !sk.is_empty() {
                stripped.entry(sk).or_insert(xf);
            }
        }
        Self { exact, norm, stripped }
    }

    #[inline]
    fn get_joint(&self, j: &RigJointInfo) -> Option<Xform> {
        if let Some(&v) = self.exact.get(&j.part1_name) {
            return Some(v);
        }
        if j.motor_name != j.part1_name {
            if let Some(&v) = self.exact.get(&j.motor_name) {
                return Some(v);
            }
        }
        if let Some(&v) = self.norm.get(&j.norm_name) {
            return Some(v);
        }
        if j.motor_norm != j.norm_name {
            if let Some(&v) = self.norm.get(&j.motor_norm) {
                return Some(v);
            }
        }
        if !j.stripped_name.is_empty() {
            if let Some(&v) = self.stripped.get(&j.stripped_name) {
                return Some(v);
            }
        }
        if j.motor_stripped != j.stripped_name && !j.motor_stripped.is_empty() {
            if let Some(&v) = self.stripped.get(&j.motor_stripped) {
                return Some(v);
            }
        }
        None
    }

    fn get_name(&self, part1_name: &str, motor_name: Option<&str>) -> Option<Xform> {
        if let Some(&v) = self.exact.get(part1_name) {
            return Some(v);
        }
        if let Some(m) = motor_name {
            if let Some(&v) = self.exact.get(m) {
                return Some(v);
            }
        }
        let p1_norm = normalize_joint_key(part1_name);
        if let Some(&v) = self.norm.get(&p1_norm) {
            return Some(v);
        }
        if let Some(m) = motor_name {
            let m_norm = normalize_joint_key(m);
            if let Some(&v) = self.norm.get(&m_norm) {
                return Some(v);
            }
        }
        let p1_stripped = strip_rig_prefix_key(part1_name);
        if !p1_stripped.is_empty() {
            if let Some(&v) = self.stripped.get(&p1_stripped) {
                return Some(v);
            }
        }
        if let Some(m) = motor_name {
            let m_stripped = strip_rig_prefix_key(m);
            if !m_stripped.is_empty() {
                if let Some(&v) = self.stripped.get(&m_stripped) {
                    return Some(v);
                }
            }
        }
        None
    }
}

fn apply_pose_to_rig(
    doc: &mut Document,
    rig_r: Ref,
    evaluated: &HashMap<String, Xform>,
    muted_joints: &HashSet<String>,
    rest_root: Option<Xform>,
    floor_y: Option<f32>,
) -> usize {
    apply_pose_to_rig_with_joints(doc, rig_r, None, evaluated, muted_joints, rest_root, floor_y, &[])
}

fn apply_pose_to_rig_with_joints(
    doc: &mut Document,
    rig_r: Ref,
    cached_joints: Option<&[RigJointInfo]>,
    evaluated: &HashMap<String, Xform>,
    muted_joints: &HashSet<String>,
    rest_root: Option<Xform>,
    floor_y: Option<f32>,
    saved_part_cframes: &[(Ref, CFrame)],
) -> usize {
    let eval_idx = EvaluatedLookup::new(evaluated);
    let owned_joints;
    let joints: &[RigJointInfo] = match cached_joints {
        Some(j) => j,
        None => {
            owned_joints = rig_joints(doc, rig_r);
            &owned_joints
        }
    };
    let has_motor_joints = joints.iter().any(|j| !j.is_bone && !j.is_part);

    let mut posed_count = 0usize;
    if has_motor_joints {
        let rig = Rig::read(doc, rig_r);
        let mut transforms: HashMap<Ref, Xform> = HashMap::new();
        let mut handled_motors: HashSet<Ref> = HashSet::new();

        for j in &rig.joints {
            if !doc
                .class_of(j.motor)
                .is_some_and(|c| is_animatable_joint_class(&c))
            {
                continue;
            }
            let p1_name = doc
                .dom
                .get_by_ref(j.part1)
                .map(|i| i.name.as_str())
                .unwrap_or("");
            let raw_xf = if muted_joints.contains(p1_name) {
                Xform {
                    pos: Vec3::ZERO,
                    rot: Mat3::IDENTITY,
                }
            } else {
                eval_idx
                    .get_name(p1_name, Some(j.name.as_str()))
                    .unwrap_or(Xform {
                        pos: Vec3::ZERO,
                        rot: Mat3::IDENTITY,
                    })
            };
            let xf = sanitize_xform(raw_xf);
            transforms.insert(j.motor, xf);
            handled_motors.insert(j.motor);
            doc.set_prop_live(j.motor, ustr("Transform"), Variant::CFrame(xf.to_cframe()));
        }

        let mut world_parts: HashMap<Ref, Xform> = HashMap::new();
        let mut solved: Vec<(Ref, Xform)> = Vec::new();
        if rig.root.is_some() && !rig.joints.is_empty() {
            let root_xf = rest_root.unwrap_or_else(|| part_cframe(doc, rig.root));
            solved = rig.solve(root_xf, &transforms);
            for &(r, xf) in &solved {
                world_parts.insert(r, xf);
            }
        }

        // Fallback FK propagation for any Motor6D / AnimationConstraint under `rig_r`
        // that `Rig::read` could not chain from `rig.root`.
        let mut extra_joints: Vec<(Ref, String, Ref, Ref, Xform, Xform)> = Vec::new();
        for j in joints {
            if j.is_bone || j.is_part || handled_motors.contains(&j.motor) {
                continue;
            }
            if let Some((p0, p1, c0, c1)) = rustudio_core::body::joint_frames(doc, j.motor) {
                extra_joints.push((j.motor, j.motor_name.clone(), p0, p1, c0, c1));
            }
        }
        let mut extra_solved: Vec<(Ref, Xform)> = Vec::new();
        if !extra_joints.is_empty() {
            let mut remaining = extra_joints;
            let mut guard = 0usize;
            while !remaining.is_empty() && guard < 32 {
                guard += 1;
                let before = remaining.len();
                let mut next_remaining = Vec::new();
                for (mr, mname, p0, p1, c0, c1) in remaining {
                    let p0_xf = world_parts.get(&p0).copied().or_else(|| {
                        let is_pending_child = next_remaining.iter().any(|(_, _, _, op1, _, _)| *op1 == p0);
                        if !is_pending_child {
                            Some(part_cframe(doc, p0))
                        } else {
                            None
                        }
                    });
                    let Some(p0_xf) = p0_xf else {
                        next_remaining.push((mr, mname, p0, p1, c0, c1));
                        continue;
                    };
                    let p1_name = doc
                        .dom
                        .get_by_ref(p1)
                        .map(|i| i.name.as_str())
                        .unwrap_or("");
                    let raw_xf = if muted_joints.contains(p1_name) {
                        Xform {
                            pos: Vec3::ZERO,
                            rot: Mat3::IDENTITY,
                        }
                    } else {
                        eval_idx
                            .get_name(p1_name, Some(mname.as_str()))
                            .unwrap_or(Xform {
                                pos: Vec3::ZERO,
                                rot: Mat3::IDENTITY,
                            })
                    };
                    let xf = sanitize_xform(raw_xf);
                    doc.set_prop_live(mr, ustr("Transform"), Variant::CFrame(xf.to_cframe()));
                    let p1_xf = rustudio_engine::ltypes::cf_mul(
                        &rustudio_engine::ltypes::cf_mul(
                            &rustudio_engine::ltypes::cf_mul(&p0_xf, &c0),
                            &xf,
                        ),
                        &rustudio_engine::ltypes::cf_inv(&c1),
                    );
                    world_parts.insert(p0, p0_xf);
                    world_parts.insert(p1, p1_xf);
                    extra_solved.push((p1, p1_xf));
                }
                if next_remaining.len() == before {
                    break;
                }
                remaining = next_remaining;
            }
        }

        let mut rest_map: HashMap<Ref, Xform> = HashMap::new();
        for (r, cf) in saved_part_cframes {
            rest_map.insert(*r, Xform::from_cframe(cf));
        }
        let mut weld_edges: Vec<(Ref, Ref)> = Vec::new();
        if let Some(root_inst) = doc.dom.get_by_ref(rig_r) {
            let mut stack: Vec<Ref> = root_inst.children().to_vec();
            while let Some(cur) = stack.pop() {
                let Some(inst) = doc.dom.get_by_ref(cur) else { continue };
                if is_anim_data_subtree_class(inst.class.as_str()) { continue; }
                if inst.class == "WeldConstraint" && rustudio_core::body::joint_enabled(doc, cur) {
                    if let Some((a, b)) = rustudio_core::body::joint_parts(doc, cur) {
                        weld_edges.push((a, b));
                    }
                }
                stack.extend_from_slice(inst.children());
            }
        }
        if !weld_edges.is_empty() {
            loop {
                let mut grew = false;
                for &(a, b) in &weld_edges {
                    let (held, free) = if world_parts.contains_key(&a) && !world_parts.contains_key(&b) {
                        (a, b)
                    } else if world_parts.contains_key(&b) && !world_parts.contains_key(&a) {
                        (b, a)
                    } else {
                        continue;
                    };
                    let held_rest = rest_map.get(&held).copied().unwrap_or_else(|| part_cframe(doc, held));
                    let free_rest = rest_map.get(&free).copied().unwrap_or_else(|| part_cframe(doc, free));
                    let offset = rustudio_engine::ltypes::cf_mul(&rustudio_engine::ltypes::cf_inv(&held_rest), &free_rest);
                    let free_xf = rustudio_engine::ltypes::cf_mul(&world_parts[&held], &offset);
                    world_parts.insert(free, free_xf);
                    extra_solved.push((free, free_xf));
                    grew = true;
                }
                if !grew {
                    break;
                }
            }
        }

        if let Some(fy) = floor_y {
            enforce_floor_contact(doc, rig.root, &mut solved, &mut extra_solved, fy);
        }
        if !solved.is_empty() {
            posed_count += solved.len();
            write_pose(doc, &solved, None);
        }
        if !extra_solved.is_empty() {
            posed_count += extra_solved.len();
            write_pose(doc, &extra_solved, None);
        }
    }

    // Apply Bone.Transform for skinned Bone rigs (resolving each unique bone name ONCE and
    // synchronizing all sibling MeshPart bones sharing that name).
    let tr_prop = ustr("Transform");
    for j in joints {
        if !j.is_bone {
            continue;
        }
        let xf = if muted_joints.contains(&j.part1_name) {
            Xform {
                pos: Vec3::ZERO,
                rot: Mat3::IDENTITY,
            }
        } else {
            eval_idx.get_joint(j).unwrap_or(Xform {
                pos: Vec3::ZERO,
                rot: Mat3::IDENTITY,
            })
        };
        let safe_cf = sanitize_xform(xf).to_cframe();
        doc.set_prop_live(j.motor, tr_prop, Variant::CFrame(safe_cf));
        posed_count += 1;
        for &sb in &j.sibling_bones {
            doc.set_prop_live(sb, tr_prop, Variant::CFrame(safe_cf));
            posed_count += 1;
        }
    }

    // Apply delta CFrames for standalone BasePart / MeshPart / unrigged Model targets.
    let mut part_solved: Vec<(Ref, Xform)> = Vec::new();
    for j in joints {
        if !j.is_part || !doc.exists(j.part1) {
            continue;
        }
        let delta_xf = if muted_joints.contains(&j.part1_name) {
            Xform {
                pos: Vec3::ZERO,
                rot: Mat3::IDENTITY,
            }
        } else {
            eval_idx.get_joint(j).unwrap_or(Xform {
                pos: Vec3::ZERO,
                rot: Mat3::IDENTITY,
            })
        };
        let rest_xf = saved_part_cframes
            .iter()
            .find(|(r, _)| *r == j.part1)
            .map(|(_, cf)| Xform::from_cframe(cf))
            .unwrap_or_else(|| part_cframe(doc, j.part1));
        let world_xf = rustudio_engine::ltypes::cf_mul(&rest_xf, &sanitize_xform(delta_xf));
        part_solved.push((j.part1, world_xf));
    }
    if !part_solved.is_empty() {
        posed_count += part_solved.len();
        write_pose(doc, &part_solved, None);
    }

    posed_count
}

impl Editor {
    /// Toggle or switch the native Animation Editor (Clip or Graph mode).
    pub fn toggle_native_anim_editor(&mut self, mode: AnimViewMode) {
        if self.ui.anim.anim_open && self.ui.anim.mode == mode {
            self.stop_anim_preview();
            self.ui.anim.anim_open = false;
        } else {
            self.ui.anim.anim_open = true;
            self.ui.anim.mode = mode;
            self.ui.anim.focus_next = Some(AvatarToolPanel::AnimEditor);
            self.sync_anim_selection();
        }
    }

    pub fn toggle_avatar_tool_panel(&mut self, panel: AvatarToolPanel) {
        let flag = match panel {
            AvatarToolPanel::AnimEditor => &mut self.ui.anim.anim_open,
            AvatarToolPanel::AvatarSetup => &mut self.ui.anim.setup_open,
            AvatarToolPanel::AccessoryFitter => &mut self.ui.anim.accessory_open,
            AvatarToolPanel::AdaptiveWrap => &mut self.ui.anim.adaptive_open,
            AvatarToolPanel::UgcValidation => &mut self.ui.anim.ugc_open,
            AvatarToolPanel::PartAttacher => &mut self.ui.anim.attach_open,
        };
        *flag = !*flag;
        if *flag {
            self.ui.anim.focus_next = Some(panel);
            if panel == AvatarToolPanel::UgcValidation {
                self.run_ugc_validation();
            }
        } else if panel == AvatarToolPanel::AnimEditor {
            self.stop_anim_preview();
        }
    }

    pub fn is_avatar_tool_open(&self, panel: AvatarToolPanel) -> bool {
        match panel {
            AvatarToolPanel::AnimEditor => self.ui.anim.anim_open,
            AvatarToolPanel::AvatarSetup => self.ui.anim.setup_open,
            AvatarToolPanel::AccessoryFitter => self.ui.anim.accessory_open,
            AvatarToolPanel::AdaptiveWrap => self.ui.anim.adaptive_open,
            AvatarToolPanel::UgcValidation => self.ui.anim.ugc_open,
            AvatarToolPanel::PartAttacher => self.ui.anim.attach_open,
        }
    }

    fn anim_cached_rigs(&mut self) -> Rc<Vec<(Ref, String)>> {
        let key = (self.game.doc.id, self.game.doc.tree_revision);
        if let Some((k, v)) = &self.ui.anim.cached_rigs {
            if *k == key {
                return v.clone();
            }
        }
        let v = Rc::new(find_all_rigs(&self.game.doc));
        self.ui.anim.cached_rigs = Some((key, v.clone()));
        v
    }

    fn anim_cached_clips(&mut self, rig_r: Option<Ref>) -> Rc<Vec<(Ref, String)>> {
        let doc_id = self.game.doc.id;
        let tree_rev = self.game.doc.tree_revision;
        if let Some(((d, tr, rr, sel), v)) = &self.ui.anim.cached_clips {
            if *d == doc_id && *tr == tree_rev && *rr == rig_r && *sel == self.game.doc.selection {
                return v.clone();
            }
        }
        let v = Rc::new(find_clips(&self.game.doc, rig_r));
        self.ui.anim.cached_clips = Some(((doc_id, tree_rev, rig_r, self.game.doc.selection.clone()), v.clone()));
        v
    }

    fn anim_extra_parts_fp(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.ui.anim.extra_part_refs.len().hash(&mut h);
        for r in &self.ui.anim.extra_part_refs {
            r.hash(&mut h);
        }
        h.finish()
    }

    fn anim_cached_joints(&mut self, rig_r: Ref) -> Rc<Vec<RigJointInfo>> {
        let fp = self.anim_extra_parts_fp();
        let key = (self.game.doc.id, self.game.doc.tree_revision, rig_r, fp);
        if let Some((k, v)) = &self.ui.anim.cached_joints {
            if *k == key {
                return v.clone();
            }
        }
        let v = Rc::new(rig_joints_with_extras(&self.game.doc, rig_r, &self.ui.anim.extra_part_refs));
        self.ui.anim.cached_joints = Some((key, v.clone()));
        v
    }

    fn anim_cached_floor_y(&mut self, rig_r: Ref, rest_root: Xform) -> f32 {
        if let Some(fy) = self.ui.anim.floor_y_override {
            return fy;
        }
        let key = (self.game.doc.id, self.game.doc.tree_revision, rig_r);
        if let Some((k, fy)) = self.ui.anim.cached_floor_y {
            if k == key {
                return fy;
            }
        }
        let fy = detect_rig_floor_y(&self.game.doc, rig_r, rest_root);
        self.ui.anim.cached_floor_y = Some((key, fy));
        fy
    }

    fn anim_cached_kfs(&mut self, clip_r: Ref) -> Rc<Vec<KeyframeData>> {
        let key = (
            self.game.doc.id,
            self.game.doc.tree_revision,
            self.game.doc.journal_end(),
            clip_r,
        );
        if let Some((k, v)) = &self.ui.anim.cached_kfs {
            if *k == key {
                return v.clone();
            }
        }
        let v = Rc::new(read_keyframes(&self.game.doc, clip_r));
        self.ui.anim.cached_kfs = Some((key, v.clone()));
        v
    }

    /// Advances the cached keyframe journal watermark after live rig-only writes
    /// (`Bone.Transform`, `Motor6D.Transform`, `Part.CFrame`) that do not touch clip data.
    fn anim_cached_rig_topo(&mut self, rig_r: Ref) -> Rc<Rig> {
        let key = (self.game.doc.id, self.game.doc.tree_revision, rig_r);
        if let Some((k, v)) = &self.ui.anim.cached_rig_topo {
            if *k == key {
                return v.clone();
            }
        }
        let v = Rc::new(Rig::read(&self.game.doc, rig_r));
        self.ui.anim.cached_rig_topo = Some((key, v.clone()));
        v
    }

    fn anim_cached_compiled_clip(&mut self, rig_r: Ref, clip_r: Ref) -> Rc<CompiledClip> {
        let key = (
            self.game.doc.id,
            self.game.doc.tree_revision,
            self.game.doc.journal_end(),
            rig_r,
            clip_r,
        );
        if let Some((k, v)) = &self.ui.anim.cached_compiled_clip {
            if *k == key {
                return v.clone();
            }
        }
        let joints = self.anim_cached_joints(rig_r);
        let rig = self.anim_cached_rig_topo(rig_r);
        let kfs = self.anim_cached_kfs(clip_r);
        let mut rig_motors = HashSet::with_capacity(rig.joints.len());
        for j in &rig.joints {
            if self
                .game
                .doc
                .class_of(j.motor)
                .is_some_and(|c| is_animatable_joint_class(&c))
            {
                rig_motors.insert(j.motor);
            }
        }
        let compiled = Rc::new(CompiledClip::compile(&joints, &rig_motors, &kfs));
        self.ui.anim.cached_compiled_clip = Some((key, compiled.clone()));
        compiled
    }

    fn bump_cached_kfs_journal(&mut self) {
        let doc_id = self.game.doc.id;
        let tree_rev = self.game.doc.tree_revision;
        let journal = self.game.doc.journal_end();
        if let Some(((d, tr, j, _), _)) = &mut self.ui.anim.cached_kfs {
            if *d == doc_id && *tr == tree_rev {
                *j = journal;
            }
        }
        if let Some(((d, tr, j, _, _), _)) = &mut self.ui.anim.cached_compiled_clip {
            if *d == doc_id && *tr == tree_rev {
                *j = journal;
            }
        }
    }

    fn anim_cached_tree(&mut self, rig_r: Ref, joints: &[RigJointInfo]) -> Rc<Vec<JointTreeRow>> {
        use std::hash::{Hash, Hasher};
        let collapsed_fp = self.ui.anim.collapsed_joints.iter().fold(
            self.ui.anim.collapsed_joints.len() as u64,
            |acc, s| {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                s.hash(&mut h);
                acc ^ h.finish()
            },
        );
        let key = (self.game.doc.id, self.game.doc.tree_revision, rig_r, collapsed_fp);
        if let Some((k, v)) = &self.ui.anim.cached_tree {
            if *k == key {
                return v.clone();
            }
        }
        let v = Rc::new(build_joint_tree(joints, &self.ui.anim.collapsed_joints));
        self.ui.anim.cached_tree = Some((key, v.clone()));
        v
    }

    fn anim_detect_selected_rig_cached(&mut self) -> Option<Ref> {
        let doc_id = self.game.doc.id;
        let tree_rev = self.game.doc.tree_revision;
        if let Some(((d, tr, sel), res)) = &self.ui.anim.cached_sel_rig {
            if *d == doc_id && *tr == tree_rev && *sel == self.game.doc.selection {
                return *res;
            }
        }
        let res = detect_selected_rig(&self.game.doc);
        self.ui.anim.cached_sel_rig = Some(((doc_id, tree_rev, self.game.doc.selection.clone()), res));
        res
    }

    fn sync_anim_selection(&mut self) {
        if let Some(sel_rig) = self.anim_detect_selected_rig_cached() {
            if self.ui.anim.rig_ref != Some(sel_rig) {
                self.stop_anim_preview();
                self.ui.anim.rig_ref = Some(sel_rig);
                self.ui.anim.clip_ref = None;
                self.ui.anim.selected_joint = None;
            }
        } else if self
            .ui
            .anim
            .rig_ref
            .is_none_or(|r| !self.game.doc.exists(r) || !is_animatable_target(&self.game.doc, r))
        {
            let rigs = self.anim_cached_rigs();
            self.ui.anim.rig_ref = rigs.first().map(|(r, _)| *r);
        }

        if let Some(rig_r) = self.ui.anim.rig_ref {
            if self.ui.anim.clip_ref.is_none_or(|c| !self.game.doc.exists(c)) {
                let clips = self.anim_cached_clips(Some(rig_r));
                if let Some((c, _)) = clips.first() {
                    self.ui.anim.clip_ref = Some(*c);
                    self.sync_timeline_to_clip(*c);
                    if let Some(Variant::Bool(l)) = self.game.doc.prop(*c, "Loop") {
                        self.ui.anim.looping = l;
                    }
                }
            }
            let joints = self.anim_cached_joints(rig_r);
            // If user selected a specific limb part (or motor/bone) of the rig in the 3D viewport, focus that joint by Ref.
            if let Some(&sel) = self.game.doc.selection.first() {
                if let Some(j) = joints
                    .iter()
                    .find(|j| j.part1 == sel || j.motor == sel || j.sibling_bones.contains(&sel))
                {
                    if self.ui.anim.selected_joint.as_deref() != Some(j.part1_name.as_str()) {
                        self.ui.anim.selected_joint = Some(j.part1_name.clone());
                        self.ui.anim.pose_euler_cache = None;
                    }
                }
            }
            if self.ui.anim.selected_joint.is_none() {
                self.ui.anim.selected_joint = joints.first().map(|j| j.part1_name.clone());
            }
        }
    }

    /// Snapshot rest pose of the rig before applying live transforms.
    /// Only snapshots `BasePart` CFrames (never `Pose.CFrame` or `Bone.CFrame`).
    fn ensure_pose_snapshot(&mut self, rig_r: Ref) {
        if self.ui.anim.active_pose_rig == Some(rig_r) {
            return;
        }
        let was_playing = self.ui.anim.playing;
        let was_tick = self.ui.anim.last_tick;
        self.stop_anim_preview();
        self.ui.anim.playing = was_playing;
        self.ui.anim.last_tick = was_tick;
        let joints = self.anim_cached_joints(rig_r);
        let has_motor = joints.iter().any(|j| !j.is_bone && !j.is_part);
        let has_part = joints.iter().any(|j| j.is_part);
        let root_xf = if has_motor {
            let rig = Rig::read(&self.game.doc, rig_r);
            if rig.root.is_some() {
                part_cframe(&self.game.doc, rig.root)
            } else {
                Xform {
                    pos: Vec3::ZERO,
                    rot: Mat3::IDENTITY,
                }
            }
        } else if has_part
            && self
                .game
                .doc
                .class_of(rig_r)
                .is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart"))
        {
            part_cframe(&self.game.doc, rig_r)
        } else {
            Xform {
                pos: Vec3::ZERO,
                rot: Mat3::IDENTITY,
            }
        };
        let mut saved = Vec::new();
        let mut saved_props = Vec::new();
        let mut seen_saved = HashSet::new();
        let mut record_part = |r: Ref| {
            if !seen_saved.insert(r) {
                return;
            }
            if let Some(Variant::CFrame(cf)) = self.game.doc.prop(r, "CFrame") {
                saved.push((r, cf));
            }
            let size = match self.game.doc.prop(r, "Size") {
                Some(Variant::Vector3(v)) => Some(v),
                _ => None,
            };
            let transparency = match self.game.doc.prop(r, "Transparency") {
                Some(Variant::Float32(t)) => Some(t),
                Some(Variant::Float64(t)) => Some(t as f32),
                _ => None,
            };
            let color = match self.game.doc.prop(r, "Color") {
                Some(Variant::Color3(c)) => Some(c),
                Some(Variant::Color3uint8(c)) => Some(rbx_dom_weak::types::Color3::new(
                    c.r as f32 / 255.0,
                    c.g as f32 / 255.0,
                    c.b as f32 / 255.0,
                )),
                _ => None,
            };
            saved_props.push(PartRestProps { part_ref: r, size, transparency, color });
        };
        if has_motor || has_part {
            if let Some(root_inst) = self.game.doc.dom.get_by_ref(rig_r) {
                if rustudio_core::doc::is_a(root_inst.class.as_str(), "BasePart") {
                    record_part(rig_r);
                }
                let mut stack: Vec<Ref> = root_inst.children().to_vec();
                while let Some(cur) = stack.pop() {
                    let Some(desc) = self.game.doc.dom.get_by_ref(cur) else {
                        continue;
                    };
                    if is_anim_data_subtree_class(desc.class.as_str()) || desc.class == "Bone" {
                        continue;
                    }
                    if rustudio_core::doc::is_a(desc.class.as_str(), "BasePart") {
                        record_part(cur);
                    }
                    stack.extend_from_slice(desc.children());
                }
            }
            for j in joints.iter() {
                if j.is_part && self.game.doc.exists(j.part1) {
                    record_part(j.part1);
                }
            }
        }
        self.ui.anim.active_pose_rig = Some(rig_r);
        self.ui.anim.rest_root = Some(root_xf);
        self.ui.anim.saved_part_cframes = saved;
        self.ui.anim.saved_part_props = saved_props;
    }

    /// Returns true if `r` is the active Animation Editor rig or a descendant of it.
    pub(crate) fn is_active_rig_part(&self, r: Ref) -> bool {
        if !self.ui.anim.anim_open {
            return false;
        }
        let Some(rig_r) = self.ui.anim.rig_ref else {
            return false;
        };
        if !self.game.doc.exists(rig_r) {
            return false;
        }
        r == rig_r
            || self.game.doc.is_ancestor(rig_r, r)
            || self.ui.anim.extra_part_refs.contains(&r)
            || self.ui.anim.extra_part_refs.iter().any(|&ep| self.game.doc.is_ancestor(ep, r))
    }

    /// Finds the active rig's animatable `Motor6D`/`AnimationConstraint` joint whose `part1 == part_r`.
    pub(crate) fn active_rig_joint_for_part(
        &self,
        part_r: Ref,
    ) -> Option<(Ref, rustudio_engine::rig::Joint)> {
        if !self.ui.anim.anim_open {
            return None;
        }
        let rig_r = self.ui.anim.rig_ref?;
        if !self.game.doc.exists(rig_r) {
            return None;
        }
        thread_local! {
            static RIG_JOINT_CACHE: std::cell::RefCell<Option<((u64, u64, Ref), Vec<rustudio_engine::rig::Joint>)>> =
                const { std::cell::RefCell::new(None) };
        }
        let key = (self.game.doc.id, self.game.doc.tree_revision, rig_r);
        let joint = RIG_JOINT_CACHE.with(|c| {
            let mut borrow = c.borrow_mut();
            let list = match borrow.as_ref() {
                Some((k, v)) if *k == key => v,
                _ => {
                    let rig = Rig::read(&self.game.doc, rig_r);
                    let anim_joints: Vec<_> = rig
                        .joints
                        .into_iter()
                        .filter(|j| {
                            self.game
                                .doc
                                .class_of(j.motor)
                                .is_some_and(|cl| is_animatable_joint_class(&cl))
                        })
                        .collect();
                    *borrow = Some((key, anim_joints));
                    &borrow.as_ref().unwrap().1
                }
            };
            list.iter().find(|j| j.part1 == part_r).cloned()
        })?;
        Some((rig_r, joint))
    }

    /// Returns the world-space joint pivot (`Part0.CFrame * C0`) and joint-space axes for `part_r`.
    pub(crate) fn active_rig_joint_pivot(&self, part_r: Ref) -> Option<(Vec3, Mat3)> {
        if let Some((_rig_r, j)) = self.active_rig_joint_for_part(part_r) {
            let p0 = self
                .game
                .scene
                .get(j.part0)
                .map(|sp| sp.xf)
                .unwrap_or_else(|| part_cframe(&self.game.doc, j.part0));
            let base_pivot = rustudio_engine::ltypes::cf_mul(&p0, &j.c0);
            let tr_pos = match self.game.doc.prop(j.motor, "Transform") {
                Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf).pos,
                _ => Vec3::ZERO,
            };
            let pivot = if tr_pos.length_squared() > 1e-8 {
                rustudio_engine::ltypes::cf_mul(
                    &base_pivot,
                    &Xform {
                        pos: tr_pos,
                        rot: Mat3::IDENTITY,
                    },
                )
            } else {
                base_pivot
            };
            return Some((pivot.pos, pivot.rot));
        }
        if !self.ui.anim.anim_open || !self.is_active_rig_part(part_r) {
            return None;
        }
        let rig_r = self.ui.anim.rig_ref?;
        let key = (self.game.doc.id, self.game.doc.tree_revision, rig_r, self.anim_extra_parts_fp());
        let is_part_joint = match self.ui.anim.cached_joints.as_ref() {
            Some((k, v)) if *k == key => v.iter().any(|j| j.is_part && j.part1 == part_r),
            _ => rig_joints_with_extras(&self.game.doc, rig_r, &self.ui.anim.extra_part_refs)
                .iter()
                .any(|j| j.is_part && j.part1 == part_r),
        };
        if is_part_joint {
            let live_xf = self
                .game
                .scene
                .get(part_r)
                .map(|sp| sp.xf)
                .unwrap_or_else(|| part_cframe(&self.game.doc, part_r));
            let pivot_offset = match self.game.doc.prop(part_r, "PivotOffset") {
                Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                _ => Xform {
                    pos: Vec3::ZERO,
                    rot: Mat3::IDENTITY,
                },
            };
            let pivot = rustudio_engine::ltypes::cf_mul(&live_xf, &pivot_offset);
            return Some((pivot.pos, pivot.rot));
        }
        None
    }

    /// Syncs 3D viewport selection of a rig limb to `selected_joint` by `Ref` and auto-switches
    /// `Tool::Select -> Tool::Rotate` for immediate posing while the Animation Editor is open.
    pub(crate) fn on_viewport_select_rig_part(&mut self, r: Ref) {
        if !self.ui.anim.anim_open {
            return;
        }
        if let Some((_rig_r, j)) = self.active_rig_joint_for_part(r) {
            if let Some(p1_name) = self.game.doc.dom.get_by_ref(j.part1).map(|i| i.name.clone()) {
                if self.ui.anim.selected_joint.as_deref() != Some(p1_name.as_str()) {
                    self.ui.anim.selected_joint = Some(p1_name);
                    self.ui.anim.pose_euler_cache = None;
                }
            }
            if self.tool == crate::app::Tool::Select {
                self.tool = crate::app::Tool::Rotate;
            }
        } else if let Some(rig_r) = self.ui.anim.rig_ref {
            let joints = self.anim_cached_joints(rig_r);
            if let Some(j) = joints.iter().find(|j| j.is_part && j.part1 == r) {
                let p1_name = j.part1_name.clone();
                if self.ui.anim.selected_joint.as_deref() != Some(p1_name.as_str()) {
                    self.ui.anim.selected_joint = Some(p1_name);
                    self.ui.anim.pose_euler_cache = None;
                }
                if self.tool == crate::app::Tool::Select {
                    self.tool = crate::app::Tool::Move;
                }
            }
        }
    }

    /// Begins a joint-space 3D gizmo drag on `part_r`, returning `(rig_r, motor, part1, part1_name, start_transform, part_frames)`.
    pub(crate) fn begin_rig_joint_drag(
        &mut self,
        part_r: Ref,
    ) -> Option<(Ref, Ref, Ref, String, Xform, Option<(Xform, Xform)>)> {
        self.ui.anim.ik_last_solved.clear();
        self.ui.anim.ik_drag_anchor = None;
        if let Some((rig_r, j)) = self.active_rig_joint_for_part(part_r) {
            let p1_name = self.game.doc.dom.get_by_ref(j.part1)?.name.clone();
            self.ui.anim.playing = false;
            self.ui.anim.last_tick = None;
            self.ui.anim.pose_euler_cache = None;
            self.ensure_pose_snapshot(rig_r);
            let start_transform = match self.game.doc.prop(j.motor, "Transform") {
                Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                _ => Xform {
                    pos: Vec3::ZERO,
                    rot: Mat3::IDENTITY,
                },
            };
            if self.ui.anim.ik_mode {
                let rig = self.anim_cached_rig_topo(rig_r);
                let mut base_transforms = HashMap::with_capacity(rig.joints.len());
                for rj in &rig.joints {
                    let t = match self.game.doc.prop(rj.motor, "Transform") {
                        Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                        _ => Xform {
                            pos: Vec3::ZERO,
                            rot: Mat3::IDENTITY,
                        },
                    };
                    base_transforms.insert(rj.motor, t);
                }
                let p0_xf = self
                    .game
                    .scene
                    .get(j.part0)
                    .map(|sp| sp.xf)
                    .unwrap_or_else(|| part_cframe(&self.game.doc, j.part0));
                let p1_xf = self
                    .game
                    .scene
                    .get(j.part1)
                    .map(|sp| sp.xf)
                    .unwrap_or_else(|| part_cframe(&self.game.doc, j.part1));
                let p0_c0 = rustudio_engine::ltypes::cf_mul(&p0_xf, &j.c0);
                self.ui.anim.ik_drag_anchor =
                    Some((j.motor, p0_c0, p1_xf.pos, start_transform, base_transforms));
            }
            return Some((rig_r, j.motor, j.part1, p1_name, start_transform, None));
        }
        if !self.ui.anim.anim_open || !self.is_active_rig_part(part_r) {
            return None;
        }
        let rig_r = self.ui.anim.rig_ref?;
        let joints = self.anim_cached_joints(rig_r);
        let pj = joints.iter().find(|j| j.is_part && j.part1 == part_r)?;
        let p1_name = pj.part1_name.clone();
        self.ui.anim.playing = false;
        self.ui.anim.last_tick = None;
        self.ui.anim.pose_euler_cache = None;
        self.ensure_pose_snapshot(rig_r);
        let rest_xf = self
            .ui
            .anim
            .saved_part_cframes
            .iter()
            .find(|(r, _)| *r == part_r)
            .map(|(_, cf)| Xform::from_cframe(cf))
            .unwrap_or_else(|| part_cframe(&self.game.doc, part_r));
        let cur_xf = part_cframe(&self.game.doc, part_r);
        let start_transform =
            rustudio_engine::ltypes::cf_mul(&rustudio_engine::ltypes::cf_inv(&rest_xf), &cur_xf);
        Some((rig_r, part_r, part_r, p1_name, start_transform, Some((rest_xf, cur_xf))))
    }

    /// Updates `Motor6D.Transform` live during a 3D gizmo drag and propagates FK to all child limbs.
    pub(crate) fn apply_live_joint_transform(&mut self, rig_r: Ref, motor: Ref, xf: Xform) {
        if !self.game.doc.exists(rig_r) || !self.game.doc.exists(motor) {
            return;
        }
        self.ensure_pose_snapshot(rig_r);
        let safe_xf = Xform {
            pos: if xf.pos.is_finite() { xf.pos } else { Vec3::ZERO },
            rot: Mat3::from_quat(safe_quat_from_mat3(&xf.rot)),
        };
        if self
            .game
            .doc
            .class_of(motor)
            .is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart"))
        {
            let rest_xf = self
                .ui
                .anim
                .saved_part_cframes
                .iter()
                .find(|(r, _)| *r == motor)
                .map(|(_, cf)| Xform::from_cframe(cf))
                .unwrap_or_else(|| part_cframe(&self.game.doc, motor));
            let world_xf = rustudio_engine::ltypes::cf_mul(&rest_xf, &safe_xf);
            write_pose(&mut self.game.doc, &[(motor, world_xf)], None);
            self.game.scene.sync(&mut self.game.doc);
            return;
        }
        let safe_cf = safe_xf.to_cframe();
        self.game
            .doc
            .set_prop_live(motor, ustr("Transform"), Variant::CFrame(safe_cf));
        if self.game.doc.class_of(motor).as_deref() == Some("Bone") {
            let joints = self.anim_cached_joints(rig_r);
            if let Some(j) = joints
                .iter()
                .find(|j| j.is_bone && (j.motor == motor || j.sibling_bones.contains(&motor)))
            {
                let tr_prop = ustr("Transform");
                if j.motor != motor {
                    self.game
                        .doc
                        .set_prop_live(j.motor, tr_prop, Variant::CFrame(safe_cf));
                }
                for &sb in &j.sibling_bones {
                    if sb != motor {
                        self.game
                            .doc
                            .set_prop_live(sb, tr_prop, Variant::CFrame(safe_cf));
                    }
                }
            }
            self.bump_cached_kfs_journal();
            return;
        }
        let rig = self.anim_cached_rig_topo(rig_r);
        if self.ui.anim.ik_mode && rig.root.is_some() {
            let anchor = self
                .ui
                .anim
                .ik_drag_anchor
                .as_ref()
                .filter(|(m, _, _, _, _)| *m == motor)
                .cloned();
            if let Some((_, p0_c0, start_end_pos, start_xf, mut base_transforms)) = anchor {
                let delta_local = safe_xf.pos - start_xf.pos;
                if delta_local.length_squared() > 1e-8 {
                    let chain = ik::resolve_ik_chain(
                        &self.game.doc,
                        &rig,
                        motor,
                        &self.ui.anim.pinned_ik_joints,
                    );
                    if !chain.is_empty() {
                        let root_xf = self
                            .ui
                            .anim
                            .rest_root
                            .unwrap_or_else(|| part_cframe(&self.game.doc, rig.root));
                        let target_world = start_end_pos + p0_c0.rot * delta_local;
                        let solved_chain = ik::solve_limb_ik(
                            &rig,
                            root_xf,
                            &base_transforms,
                            &chain,
                            target_world,
                        );
                        if !solved_chain.is_empty() {
                            self.ui.anim.ik_last_solved.clear();
                            for (jm, jname, jxf) in solved_chain {
                                let sj = sanitize_xform(jxf);
                                base_transforms.insert(jm, sj);
                                self.game.doc.set_prop_live(
                                    jm,
                                    ustr("Transform"),
                                    Variant::CFrame(sj.to_cframe()),
                                );
                                self.ui.anim.ik_last_solved.push((jname, sj));
                            }
                            let mut solved = rig.solve(root_xf, &base_transforms);
                            if self.ui.anim.floor_collision {
                                let fy = self.anim_cached_floor_y(rig_r, root_xf);
                                enforce_floor_contact(
                                    &self.game.doc,
                                    rig.root,
                                    &mut solved,
                                    &mut [],
                                    fy,
                                );
                            }
                            write_pose(&mut self.game.doc, &solved, None);
                            self.bump_cached_kfs_journal();
                            self.game.scene.sync(&mut self.game.doc);
                            return;
                        }
                    }
                }
            }
        }
        let mut transforms = std::mem::take(&mut self.ui.anim.draw_scratch.eval_motors);
        transforms.clear();
        for j in &rig.joints {
            if !self
                .game
                .doc
                .class_of(j.motor)
                .is_some_and(|c| is_animatable_joint_class(&c))
            {
                continue;
            }
            let t = if j.motor == motor {
                safe_xf
            } else {
                match self.game.doc.prop(j.motor, "Transform") {
                    Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                    _ => Xform {
                        pos: Vec3::ZERO,
                        rot: Mat3::IDENTITY,
                    },
                }
            };
            transforms.insert(j.motor, t);
        }
        if rig.root.is_some() {
            let root_xf = self
                .ui
                .anim
                .rest_root
                .unwrap_or_else(|| part_cframe(&self.game.doc, rig.root));
            let mut solved = rig.solve(root_xf, &transforms);
            if self.ui.anim.floor_collision {
                let fy = self.anim_cached_floor_y(rig_r, root_xf);
                enforce_floor_contact(&self.game.doc, rig.root, &mut solved, &mut [], fy);
            }
            write_pose(&mut self.game.doc, &solved, None);
            self.bump_cached_kfs_journal();
            self.game.scene.sync(&mut self.game.doc);
        }
        self.ui.anim.draw_scratch.eval_motors = transforms;
    }

    /// Commits a clean undo step for a 3D joint gizmo pose edit, auto-creating a default clip
    /// if `clip_ref` is `None` so the rig is never permanently corrupted.
    /// Captures a complete, ref-independent snapshot of `clip_r` plus camera/VFX tracks for RuANIMATOR undo/redo.
    fn capture_anim_snapshot(&self, clip_r: Ref) -> AnimClipSnapshot {
        let kfs = read_keyframes(&self.game.doc, clip_r);
        let keyframes = kfs
            .into_iter()
            .filter(|k| k.kf_ref.is_some())
            .map(|k| {
                let poses = k
                    .poses
                    .into_iter()
                    .map(|(name, p)| {
                        (
                            name,
                            AnimPoseSnapshot {
                                xform: p.xform,
                                weight: p.weight,
                                easing_style: p.easing_style,
                                easing_dir: p.easing_dir,
                            },
                        )
                    })
                    .collect();
                let markers = k.markers.into_iter().map(|m| (m.name, m.value)).collect();
                AnimKeyframeSnapshot {
                    time: k.time,
                    poses,
                    markers,
                }
            })
            .collect();
        AnimClipSnapshot {
            clip_ref: clip_r,
            time: self.ui.anim.time,
            selected_kf_time: self.ui.anim.selected_kf_time,
            keyframes,
            cam_keyframes: self.ui.anim.cam_keyframes.clone(),
            vfx_keyframes: self.ui.anim.vfx_keyframes.clone(),
            extra_part_refs: self.ui.anim.extra_part_refs.clone(),
            part_keyframes: self.ui.anim.part_keyframes.clone(),
        }
    }

    /// Pushes the current state of `clip_r` onto RuANIMATOR's bounded undo stack and clears redo.
    fn push_anim_undo(&mut self, clip_r: Ref) {
        if !self.game.doc.exists(clip_r) {
            return;
        }
        if self
            .ui
            .anim
            .undo_stack
            .last()
            .is_some_and(|s| s.clip_ref != clip_r)
        {
            self.ui.anim.undo_stack.clear();
        }
        let snap = self.capture_anim_snapshot(clip_r);
        self.ui.anim.undo_stack.push(snap);
        if self.ui.anim.undo_stack.len() > ANIM_HISTORY_LIMIT {
            self.ui.anim.undo_stack.remove(0);
        }
        self.ui.anim.redo_stack.clear();
    }

    fn build_keyframe_builder_from_snapshot(
        &self,
        rig_r: Option<Ref>,
        snap: &AnimKeyframeSnapshot,
    ) -> InstanceBuilder {
        let mut root_name = "HumanoidRootPart".to_string();
        let mut children_map: HashMap<String, Vec<String>> = HashMap::new();
        let mut all_part1s: Vec<String> = Vec::new();
        if let Some(rr) = rig_r {
            let rig = Rig::read(&self.game.doc, rr);
            if let Some(rn) = self.game.doc.dom.get_by_ref(rig.root).map(|i| i.name.clone()) {
                root_name = rn;
            } else if let Some(rn) = self.game.doc.dom.get_by_ref(rr).map(|i| i.name.clone()) {
                root_name = rn;
            }
            for j in rig_joints(&self.game.doc, rr) {
                children_map
                    .entry(j.part0_name.clone())
                    .or_default()
                    .push(j.part1_name.clone());
                all_part1s.push(j.part1_name);
            }
        }

        fn build_pose(
            name: &str,
            children_map: &HashMap<String, Vec<String>>,
            poses: &HashMap<String, AnimPoseSnapshot>,
            visited: &mut std::collections::HashSet<String>,
        ) -> InstanceBuilder {
            visited.insert(name.to_string());
            let (xf, weight, style, dir) = match poses.get(name) {
                Some(p) => (p.xform, p.weight, p.easing_style, p.easing_dir),
                None => (
                    Xform {
                        pos: Vec3::ZERO,
                        rot: Mat3::IDENTITY,
                    },
                    0.0,
                    PoseEasingStyle::Linear,
                    PoseEasingDirection::In,
                ),
            };
            let mut b = InstanceBuilder::new("Pose")
                .with_name(name)
                .with_property("CFrame", Variant::CFrame(xf.to_cframe()))
                .with_property("Weight", Variant::Float32(weight))
                .with_property("EasingStyle", style.to_variant())
                .with_property("EasingDirection", dir.to_variant());
            if let Some(kids) = children_map.get(name) {
                for kid in kids {
                    if !visited.contains(kid) {
                        b.add_child(build_pose(kid, children_map, poses, visited));
                    }
                }
            }
            b
        }

        let mut visited = std::collections::HashSet::new();
        let mut root_pose = build_pose(&root_name, &children_map, &snap.poses, &mut visited);
        for p1 in &all_part1s {
            if !visited.contains(p1) && snap.poses.contains_key(p1) {
                root_pose.add_child(build_pose(p1, &children_map, &snap.poses, &mut visited));
            }
        }
        for name in snap.poses.keys() {
            if !visited.contains(name) {
                root_pose.add_child(build_pose(name, &children_map, &snap.poses, &mut visited));
            }
        }

        let mut kf_builder = InstanceBuilder::new("Keyframe")
            .with_name("Keyframe")
            .with_property("Time", Variant::Float32(snap.time))
            .with_child(root_pose);
        for (mname, mval) in &snap.markers {
            kf_builder.add_child(
                InstanceBuilder::new("KeyframeMarker")
                    .with_name(mname.clone())
                    .with_property("Value", Variant::String(mval.clone())),
            );
        }
        kf_builder
    }

    fn restore_anim_snapshot(&mut self, snap: &AnimClipSnapshot) -> bool {
        let clip_r = snap.clip_ref;
        if !self.game.doc.exists(clip_r) {
            return false;
        }
        let existing_kfs: Vec<Ref> = self
            .game
            .doc
            .dom
            .get_by_ref(clip_r)
            .map(|inst| {
                inst.children()
                    .iter()
                    .copied()
                    .filter(|&c| self.game.doc.class_of(c).as_deref() == Some("Keyframe"))
                    .collect()
            })
            .unwrap_or_default();
        if !existing_kfs.is_empty() {
            self.game.doc.remove(&existing_kfs);
        }
        for kf in &snap.keyframes {
            let builder = self.build_keyframe_builder_from_snapshot(self.ui.anim.rig_ref, kf);
            self.game.doc.insert(clip_r, builder);
        }
        self.ui.anim.time = snap.time;
        self.ui.anim.selected_kf_time = snap.selected_kf_time;
        self.ui.anim.cam_keyframes = snap.cam_keyframes.clone();
        self.ui.anim.vfx_keyframes = snap.vfx_keyframes.clone();
        self.ui.anim.extra_part_refs = snap.extra_part_refs.clone();
        self.ui.anim.part_keyframes = snap.part_keyframes.clone();
        self.ui.anim.cached_joints = None;
        self.ui.anim.cached_tree = None;
        self.ui.anim.dragging_kf = None;
        self.ui.anim.graph_drag = None;
        self.ui.anim.pose_euler_cache = None;
        self.ui.anim.pose_slider_undo_pushed = false;
        self.ui.anim.cached_kfs = None;
        self.ui.anim.playing = false;
        self.ui.anim.last_tick = None;
        if let Some(rig_r) = self.ui.anim.rig_ref.filter(|r| self.game.doc.exists(*r)) {
            if snap.keyframes.is_empty() && snap.part_keyframes.is_empty() {
                self.stop_anim_preview();
            } else {
                self.apply_live_pose(rig_r, clip_r);
            }
        }
        true
    }

    /// True when RuANIMATOR has an animation undo step available for the active clip.
    pub fn can_anim_undo(&self) -> bool {
        self.ui.anim.clip_ref.is_some_and(|cr| {
            self.game.doc.exists(cr)
                && self
                    .ui
                    .anim
                    .undo_stack
                    .last()
                    .is_some_and(|s| s.clip_ref == cr)
        })
    }

    /// True when RuANIMATOR has an animation redo step available for the active clip.
    pub fn can_anim_redo(&self) -> bool {
        self.ui.anim.clip_ref.is_some_and(|cr| {
            self.game.doc.exists(cr)
                && self
                    .ui
                    .anim
                    .redo_stack
                    .last()
                    .is_some_and(|s| s.clip_ref == cr)
        })
    }

    /// Undoes the last RuANIMATOR clip edit (pose, keyframe, retime, paste, mirror, etc.).
    pub fn anim_undo(&mut self) -> bool {
        let Some(clip_r) = self.ui.anim.clip_ref.filter(|r| self.game.doc.exists(*r)) else {
            return false;
        };
        if !self
            .ui
            .anim
            .undo_stack
            .last()
            .is_some_and(|s| s.clip_ref == clip_r)
        {
            return false;
        }
        let Some(prev) = self.ui.anim.undo_stack.pop() else {
            return false;
        };
        let cur = self.capture_anim_snapshot(clip_r);
        self.ui.anim.redo_stack.push(cur);
        if self.ui.anim.redo_stack.len() > ANIM_HISTORY_LIMIT {
            self.ui.anim.redo_stack.remove(0);
        }
        self.restore_anim_snapshot(&prev)
    }

    /// Redoes the last undone RuANIMATOR clip edit.
    pub fn anim_redo(&mut self) -> bool {
        let Some(clip_r) = self.ui.anim.clip_ref.filter(|r| self.game.doc.exists(*r)) else {
            return false;
        };
        if !self
            .ui
            .anim
            .redo_stack
            .last()
            .is_some_and(|s| s.clip_ref == clip_r)
        {
            return false;
        }
        let Some(next) = self.ui.anim.redo_stack.pop() else {
            return false;
        };
        let cur = self.capture_anim_snapshot(clip_r);
        self.ui.anim.undo_stack.push(cur);
        if self.ui.anim.undo_stack.len() > ANIM_HISTORY_LIMIT {
            self.ui.anim.undo_stack.remove(0);
        }
        self.restore_anim_snapshot(&next)
    }

    fn handle_anim_undo_redo_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let cs = egui::Modifiers::COMMAND | egui::Modifiers::SHIFT;
        let redo_shortcut = self.can_anim_redo()
            && ctx.input_mut(|i| {
                i.consume_shortcut(&egui::KeyboardShortcut::new(cs, egui::Key::Z))
                    || i.consume_shortcut(&egui::KeyboardShortcut::new(
                        egui::Modifiers::COMMAND,
                        egui::Key::Y,
                    ))
            });
        if redo_shortcut {
            self.anim_redo();
            ctx.request_repaint();
            return;
        }
        let undo_shortcut = self.can_anim_undo()
            && ctx.input_mut(|i| {
                i.consume_shortcut(&egui::KeyboardShortcut::new(
                    egui::Modifiers::COMMAND,
                    egui::Key::Z,
                ))
            });
        if undo_shortcut {
            self.anim_undo();
            ctx.request_repaint();
        }
    }

    pub(crate) fn commit_joint_pose_edit(&mut self, rig_r: Ref, joint_name: &str, xf: Xform) {
        self.ui.anim.ik_drag_anchor = None;
        let ik_solved = std::mem::take(&mut self.ui.anim.ik_last_solved);
        if !self.game.doc.exists(rig_r) || self.ui.anim.locked_joints.contains(joint_name) {
            return;
        }
        if self.ui.anim.clip_ref.is_none_or(|c| !self.game.doc.exists(c)) {
            self.create_new_clip(rig_r);
        }
        let Some(clip_r) = self.ui.anim.clip_ref else {
            return;
        };
        if self.ui.anim.auto_key {
            self.push_anim_undo(clip_r);
            let t = snap_time_to_fps(self.ui.anim.time, self.ui.anim.fps, self.ui.anim.snap_frames);
            if self.ui.anim.ik_mode && !ik_solved.is_empty() {
                for (jname, jxf) in &ik_solved {
                    if !self.ui.anim.locked_joints.contains(jname) {
                        self.write_joint_pose_inner(clip_r, t, jname, *jxf, false);
                    }
                }
            } else {
                self.write_joint_pose_inner(clip_r, t, joint_name, xf, false);
            }
            self.ui.anim.selected_kf_time = Some(t);
        }
        self.ui.anim.selected_joint = Some(joint_name.to_string());
        self.ui.anim.pose_euler_cache = None;
        if self.ui.anim.auto_key {
            self.apply_live_pose(rig_r, clip_r);
        }
    }

    /// Fits the timeline length to `clip_r`'s actual duration (so short 0.60s loops
    /// don't stay stretched to 2.00s and freeze at the end).
    fn sync_timeline_to_clip(&mut self, clip_r: Ref) {
        let kfs = self.anim_cached_kfs(clip_r);
        let dur = clip_duration(&kfs);
        self.ui.anim.timeline_length = if dur > 0.01 {
            dur.clamp(0.1, 120.0)
        } else {
            2.0
        };
        if self.ui.anim.time > self.ui.anim.timeline_length {
            self.ui.anim.time = 0.0;
        }
    }

    /// Selects a newly imported/inserted animation clip (KeyframeSequence or CurveAnimation),
    /// auto-binds any enclosing/sibling rig model, fits the timeline to the clip's duration,
    /// and applies its t=0 pose if the Animation Editor is open.
    pub(crate) fn select_imported_clip(&mut self, clip_r: Ref) {
        if !self.game.doc.exists(clip_r) {
            return;
        }
        // Auto-detect an enclosing rig Model (e.g. Rig/AnimSaves/Clip) or sibling rig inside a bundle.
        let mut cur = self.game.doc.dom.get_by_ref(clip_r).map(|i| i.parent()).unwrap_or(Ref::none());
        let mut owner_rig = None;
        while cur.is_some() {
            if is_rig_model(&self.game.doc, cur) {
                owner_rig = Some(cur);
                break;
            }
            cur = self.game.doc.dom.get_by_ref(cur).map(|i| i.parent()).unwrap_or(Ref::none());
        }
        if let Some(rr) = owner_rig {
            if self.ui.anim.rig_ref != Some(rr) {
                self.stop_anim_preview();
                self.ui.anim.rig_ref = Some(rr);
                self.ui.anim.selected_joint = None;
            }
        }
        self.ui.anim.clip_ref = Some(clip_r);
        self.ui.anim.time = 0.0;
        self.ui.anim.selected_kf_time = None;
        self.ui.anim.pose_euler_cache = None;
        self.sync_timeline_to_clip(clip_r);
        if let Some(Variant::Bool(l)) = self.game.doc.prop(clip_r, "Loop") {
            self.ui.anim.looping = l;
        }
        if let Some(rr) = self.ui.anim.rig_ref.filter(|r| self.game.doc.exists(*r)) {
            if self.ui.anim.selected_joint.is_none() {
                let joints = rig_joints(&self.game.doc, rr);
                let kfs = read_keyframes(&self.game.doc, clip_r);
                let first_animated = joints.iter().find(|j| {
                    kfs.iter().any(|kf| {
                        lookup_joint_value(&kf.poses, &j.part1_name, Some(j.motor_name.as_str()))
                            .is_some_and(|p| p.weight > 0.0)
                    })
                });
                self.ui.anim.selected_joint = first_animated
                    .or_else(|| joints.first())
                    .map(|j| j.part1_name.clone());
            }
            if self.ui.anim.anim_open {
                self.apply_live_pose(rr, clip_r);
            }
        }
    }

    /// Evaluates the active clip at `self.ui.anim.time` and poses the rig live in the 3D viewport
    /// (supporting both `Motor6D`/`AnimationConstraint` rigs and skinned `Bone` rigs).
    fn apply_live_pose(&mut self, rig_r: Ref, clip_r: Ref) {
        self.ensure_pose_snapshot(rig_r);
        let rig = self.anim_cached_rig_topo(rig_r);
        let compiled = self.anim_cached_compiled_clip(rig_r, clip_r);
        let mut eval_motors = std::mem::take(&mut self.ui.anim.draw_scratch.eval_motors);
        let mut eval_bones = std::mem::take(&mut self.ui.anim.draw_scratch.eval_bones);
        let mut eval_parts = std::mem::take(&mut self.ui.anim.draw_scratch.eval_parts);
        let mut eval_extra_motors = std::mem::take(&mut self.ui.anim.draw_scratch.eval_extra_motors);

        compiled.evaluate_into(
            self.ui.anim.time,
            &self.ui.anim.muted_joints,
            &mut eval_motors,
            &mut eval_bones,
            &mut eval_parts,
            &mut eval_extra_motors,
        );

        let tr_prop = ustr("Transform");
        for (&mr, &xf) in &eval_motors {
            self.game
                .doc
                .set_prop_live(mr, tr_prop, Variant::CFrame(xf.to_cframe()));
        }

        let mut solved = Vec::new();
        if rig.root.is_some() && !rig.joints.is_empty() {
            let root_xf = self
                .ui
                .anim
                .rest_root
                .unwrap_or_else(|| part_cframe(&self.game.doc, rig.root));
            solved = rig.solve(root_xf, &eval_motors);
        }

        let mut extra_solved = Vec::new();
        if !eval_extra_motors.is_empty() {
            let mut world_parts: HashMap<Ref, Xform> = solved.iter().copied().collect();
            for &(mr, xf) in &eval_extra_motors {
                self.game
                    .doc
                    .set_prop_live(mr, tr_prop, Variant::CFrame(xf.to_cframe()));
                if let Some((p0, p1, c0, c1)) = rustudio_core::body::joint_frames(&self.game.doc, mr) {
                    let p0_xf = world_parts
                        .get(&p0)
                        .copied()
                        .unwrap_or_else(|| part_cframe(&self.game.doc, p0));
                    let p1_xf = rustudio_engine::ltypes::cf_mul(
                        &rustudio_engine::ltypes::cf_mul(
                            &rustudio_engine::ltypes::cf_mul(&p0_xf, &c0),
                            &xf,
                        ),
                        &rustudio_engine::ltypes::cf_inv(&c1),
                    );
                    world_parts.insert(p1, p1_xf);
                    extra_solved.push((p1, p1_xf));
                }
            }
        }

        if self.ui.anim.floor_collision && rig.root.is_some() && (!solved.is_empty() || !extra_solved.is_empty()) {
            let rest_root = self
                .ui
                .anim
                .rest_root
                .unwrap_or_else(|| part_cframe(&self.game.doc, rig.root));
            let fy = self.anim_cached_floor_y(rig_r, rest_root);
            enforce_floor_contact(&self.game.doc, rig.root, &mut solved, &mut extra_solved, fy);
        }

        if !solved.is_empty() {
            write_pose(&mut self.game.doc, &solved, None);
        }
        if !extra_solved.is_empty() {
            write_pose(&mut self.game.doc, &extra_solved, None);
        }
        for &(br, xf) in &eval_bones {
            self.game
                .doc
                .set_prop_live(br, tr_prop, Variant::CFrame(xf.to_cframe()));
        }
        if !eval_parts.is_empty() {
            let mut part_writes = Vec::with_capacity(eval_parts.len());
            for &(pr, delta) in &eval_parts {
                let rest_xf = self
                    .ui
                    .anim
                    .saved_part_cframes
                    .iter()
                    .find(|(r, _)| *r == pr)
                    .map(|(_, cf)| Xform::from_cframe(cf))
                    .unwrap_or_else(|| part_cframe(&self.game.doc, pr));
                let world_xf = rustudio_engine::ltypes::cf_mul(&rest_xf, &delta);
                part_writes.push((pr, world_xf));
            }
            write_pose(&mut self.game.doc, &part_writes, None);
        }

        self.ui.anim.draw_scratch.eval_motors = eval_motors;
        self.ui.anim.draw_scratch.eval_bones = eval_bones;
        self.ui.anim.draw_scratch.eval_parts = eval_parts;
        self.ui.anim.draw_scratch.eval_extra_motors = eval_extra_motors;

        self.apply_cam_and_vfx_tracks();
        self.apply_part_property_tracks();
        self.bump_cached_kfs_journal();
        self.game.scene.sync(&mut self.game.doc);
    }

    /// Evaluates RuANIMATOR's Camera Track (position, yaw, pitch, FOV) and VFX Track
    /// (ParticleEmitter, Fire, Smoke, Sparkles, Beam, Trail, Lights, Highlight, Sound)
    /// at the current playhead time `self.ui.anim.time`.
    fn apply_cam_and_vfx_tracks(&mut self) {
        let t = self.ui.anim.time;
        // 1. Camera Track evaluation
        if self.ui.anim.cam_track_preview && !self.ui.anim.cam_keyframes.is_empty() {
            let keys = &self.ui.anim.cam_keyframes;
            let (pos, yaw, pitch, fov) = if keys.len() == 1 || t <= keys[0].time {
                let k = &keys[0];
                (k.pos, k.yaw, k.pitch, k.fov)
            } else if t >= keys[keys.len() - 1].time {
                let k = &keys[keys.len() - 1];
                (k.pos, k.yaw, k.pitch, k.fov)
            } else {
                let mut idx = 0;
                for i in 0..keys.len() - 1 {
                    if t >= keys[i].time && t <= keys[i + 1].time {
                        idx = i;
                        break;
                    }
                }
                let a = &keys[idx];
                let b = &keys[idx + 1];
                let span = (b.time - a.time).max(1e-5);
                let alpha = ((t - a.time) / span).clamp(0.0, 1.0);
                // Smoothstep easing for cinematic camera transitions
                let s = alpha * alpha * (3.0 - 2.0 * alpha);
                let pos = a.pos.lerp(b.pos, s);
                // Shortest-angle yaw interpolation
                let mut dyaw = (b.yaw - a.yaw) % std::f32::consts::TAU;
                if dyaw > std::f32::consts::PI { dyaw -= std::f32::consts::TAU; }
                if dyaw < -std::f32::consts::PI { dyaw += std::f32::consts::TAU; }
                let yaw = a.yaw + dyaw * s;
                let pitch = a.pitch + (b.pitch - a.pitch) * s;
                let fov = (a.fov + (b.fov - a.fov) * s).clamp(1.0, 120.0);
                (pos, yaw, pitch, fov)
            };
            self.game.cam.pos = pos;
            self.game.cam.yaw = yaw;
            self.game.cam.pitch = pitch;
            self.game.cam.fov_deg = fov;
            self.game.cam.focus = pos + self.game.cam.forward() * 16.0;
            self.plugin_ui.sync_camera_fov(fov);
        }

        // 2. VFX Track evaluation
        if !self.ui.anim.vfx_keyframes.is_empty() {
            let mut targets: Vec<Ref> = Vec::new();
            for k in &self.ui.anim.vfx_keyframes {
                if !targets.contains(&k.target) && self.game.doc.exists(k.target) {
                    targets.push(k.target);
                }
            }
            let mut edits: Vec<(Ref, rbx_dom_weak::Ustr, Variant)> = Vec::new();
            for tgt in targets {
                let Some(cls) = self.game.doc.class_of(tgt) else { continue };
                let mut klist: Vec<&VfxKeyframe> = self.ui.anim.vfx_keyframes.iter().filter(|k| k.target == tgt).collect();
                klist.sort_by(|a, b| a.time.total_cmp(&b.time));
                if klist.is_empty() { continue; }
                let (en, inten, rng) = if klist.len() == 1 || t <= klist[0].time {
                    (klist[0].enabled, klist[0].intensity, klist[0].range)
                } else if t >= klist[klist.len() - 1].time {
                    let last = klist[klist.len() - 1];
                    (last.enabled, last.intensity, last.range)
                } else {
                    let mut idx = 0;
                    for i in 0..klist.len() - 1 {
                        if t >= klist[i].time && t <= klist[i + 1].time {
                            idx = i;
                            break;
                        }
                    }
                    let a = klist[idx];
                    let b = klist[idx + 1];
                    let alpha = ((t - a.time) / (b.time - a.time).max(1e-5)).clamp(0.0, 1.0);
                    (a.enabled, a.intensity + (b.intensity - a.intensity) * alpha, a.range + (b.range - a.range) * alpha)
                };
                match cls.as_str() {
                    "ParticleEmitter" => {
                        edits.push((tgt, ustr("Enabled"), Variant::Bool(en)));
                        edits.push((tgt, ustr("Rate"), Variant::Float32(inten.max(0.0))));
                        edits.push((tgt, ustr("TimeScale"), Variant::Float32(rng.clamp(0.0, 10.0))));
                    }
                    "Fire" => {
                        edits.push((tgt, ustr("Enabled"), Variant::Bool(en)));
                        edits.push((tgt, ustr("Heat"), Variant::Float32(inten.clamp(-25.0, 25.0))));
                        edits.push((tgt, ustr("Size"), Variant::Float32(rng.clamp(2.0, 30.0))));
                    }
                    "Smoke" => {
                        edits.push((tgt, ustr("Enabled"), Variant::Bool(en)));
                        edits.push((tgt, ustr("Opacity"), Variant::Float32(inten.clamp(0.0, 1.0))));
                        edits.push((tgt, ustr("Size"), Variant::Float32(rng.clamp(0.1, 100.0))));
                    }
                    "PointLight" | "SpotLight" | "SurfaceLight" => {
                        edits.push((tgt, ustr("Enabled"), Variant::Bool(en)));
                        edits.push((tgt, ustr("Brightness"), Variant::Float32(inten.clamp(0.0, 40.0))));
                        edits.push((tgt, ustr("Range"), Variant::Float32(rng.clamp(0.0, 60.0))));
                    }
                    "Highlight" => {
                        edits.push((tgt, ustr("Enabled"), Variant::Bool(en)));
                        edits.push((tgt, ustr("FillTransparency"), Variant::Float32(inten.clamp(0.0, 1.0))));
                    }
                    "Sound" => {
                        edits.push((tgt, ustr("Playing"), Variant::Bool(en)));
                        edits.push((tgt, ustr("Volume"), Variant::Float32(inten.clamp(0.0, 10.0))));
                    }
                    _ => {
                        edits.push((tgt, ustr("Enabled"), Variant::Bool(en)));
                    }
                }
            }
            if !edits.is_empty() {
                self.game.doc.set_props("RuANIMATOR VFX Preview", edits, Some("ruanim_vfx_preview".into()));
            }
        }
    }

    /// Snapshots the active rig's rest pose before a 3D gizmo or part drag mutates any limb `CFrame`.
    pub(crate) fn snapshot_rest_pose_for_parts(&mut self, parts: &[Ref]) {
        if !self.ui.anim.anim_open || parts.is_empty() {
            return;
        }
        let Some(rig_r) = self.ui.anim.rig_ref else { return };
        if self.ui.anim.active_pose_rig == Some(rig_r) || !self.game.doc.exists(rig_r) {
            return;
        }
        let joints = self.anim_cached_joints(rig_r);
        if parts.iter().any(|p| joints.iter().any(|j| j.part1 == *p)) {
            self.ensure_pose_snapshot(rig_r);
        }
    }

    /// Captures 3D Rotate/Move edits made on rig limbs directly in the 3D viewport
    /// and saves the resulting Motor6D.Transform into the active keyframe.
    pub fn capture_3d_pose_for_parts(&mut self, moved_parts: &[Ref]) {
        if !self.ui.anim.anim_open || moved_parts.is_empty() {
            return;
        }
        let Some(rig_r) = self.ui.anim.rig_ref else { return };
        if !self.game.doc.exists(rig_r) {
            return;
        }
        if self.ui.anim.clip_ref.is_none_or(|c| !self.game.doc.exists(c)) {
            self.create_new_clip(rig_r);
        }
        let Some(clip_r) = self.ui.anim.clip_ref else { return };
        let rig = Rig::read(&self.game.doc, rig_r);
        let joints = self.anim_cached_joints(rig_r);
        let t = snap_time_to_fps(self.ui.anim.time, self.ui.anim.fps, self.ui.anim.snap_frames);
        let mut any_captured = false;
        let mut undo_pushed = false;
        for &part_r in moved_parts {
            if let Some(j) = rig.joints.iter().find(|j| {
                j.part1 == part_r
                    && self
                        .game
                        .doc
                        .class_of(j.motor)
                        .is_some_and(|c| is_animatable_joint_class(&c))
            }) {
                let Some(p1_name) = self.game.doc.dom.get_by_ref(j.part1).map(|i| i.name.clone()) else {
                    continue;
                };
                if self.ui.anim.locked_joints.contains(&p1_name) {
                    continue;
                }
                // Snapshot rest pose before mutating (if not already snapshotted)
                self.ui.anim.playing = false;
                self.ui.anim.last_tick = None;
                if self.ui.anim.active_pose_rig != Some(rig_r) {
                    self.ensure_pose_snapshot(rig_r);
                }
                // Inverse of Rig::solve: Part1 = Part0 * C0 * Transform * C1^-1
                // => Transform = (Part0 * C0)^-1 * Part1 * C1
                let p0 = part_cframe(&self.game.doc, j.part0);
                let p1 = part_cframe(&self.game.doc, j.part1);
                let p0_c0 = rustudio_engine::ltypes::cf_mul(&p0, &j.c0);
                let inv_p0_c0 = rustudio_engine::ltypes::cf_inv(&p0_c0);
                let transform = rustudio_engine::ltypes::cf_mul(
                    &rustudio_engine::ltypes::cf_mul(&inv_p0_c0, &p1),
                    &j.c1,
                );
                if !undo_pushed {
                    self.push_anim_undo(clip_r);
                    undo_pushed = true;
                }
                self.write_joint_pose_inner(clip_r, t, &p1_name, transform, false);
                self.ui.anim.selected_joint = Some(p1_name);
                any_captured = true;
            } else if let Some(pj) = joints.iter().find(|j| j.is_part && j.part1 == part_r) {
                let p1_name = pj.part1_name.clone();
                if self.ui.anim.locked_joints.contains(&p1_name) {
                    continue;
                }
                self.ui.anim.playing = false;
                self.ui.anim.last_tick = None;
                if self.ui.anim.active_pose_rig != Some(rig_r) {
                    self.ensure_pose_snapshot(rig_r);
                }
                let rest_xf = self
                    .ui
                    .anim
                    .saved_part_cframes
                    .iter()
                    .find(|(r, _)| *r == part_r)
                    .map(|(_, cf)| Xform::from_cframe(cf))
                    .unwrap_or_else(|| part_cframe(&self.game.doc, part_r));
                let cur_xf = part_cframe(&self.game.doc, part_r);
                let delta = rustudio_engine::ltypes::cf_mul(
                    &rustudio_engine::ltypes::cf_inv(&rest_xf),
                    &cur_xf,
                );
                if !undo_pushed {
                    self.push_anim_undo(clip_r);
                    undo_pushed = true;
                }
                if self.tool == crate::app::Tool::Scale {
                    if let Some(Variant::Vector3(sz)) = self.game.doc.prop(part_r, "Size") {
                        self.upsert_part_prop_keyframe(
                            part_r,
                            t,
                            Some(Vec3::new(sz.x, sz.y, sz.z)),
                            None,
                            None,
                        );
                    }
                } else {
                    self.write_joint_pose_inner(clip_r, t, &p1_name, delta, false);
                }
                self.ui.anim.selected_joint = Some(p1_name);
                any_captured = true;
            }
        }
        if any_captured {
            self.apply_live_pose(rig_r, clip_r);
        }
    }

    /// Stops playback and restores identity Motor6D.Transform + rest CFrames on the rig.
    pub fn stop_anim_preview(&mut self) {
        self.ui.anim.playing = false;
        self.ui.anim.last_tick = None;
        if let Some(rig_r) = self.ui.anim.active_pose_rig.take() {
            if self.game.doc.exists(rig_r) {
                let id_cf = cframe_identity();
                let mut motors: Vec<Ref> = Vec::new();
                if let Some(root_inst) = self.game.doc.dom.get_by_ref(rig_r) {
                    let mut stack: Vec<Ref> = root_inst.children().to_vec();
                    while let Some(cur) = stack.pop() {
                        let Some(inst) = self.game.doc.dom.get_by_ref(cur) else {
                            continue;
                        };
                        if is_anim_data_subtree_class(inst.class.as_str()) {
                            continue;
                        }
                        if matches!(inst.class.as_str(), "Motor6D" | "AnimationConstraint" | "Bone") {
                            motors.push(cur);
                        }
                        stack.extend_from_slice(inst.children());
                    }
                }
                for m in motors {
                    self.game
                        .doc
                        .set_prop_live(m, ustr("Transform"), Variant::CFrame(id_cf));
                }
                for (part_r, cf) in self.ui.anim.saved_part_cframes.drain(..) {
                    if self.game.doc.exists(part_r) {
                        self.game
                            .doc
                            .set_prop_live(part_r, ustr("CFrame"), Variant::CFrame(cf));
                    }
                }
                for rp in self.ui.anim.saved_part_props.drain(..) {
                    if self.game.doc.exists(rp.part_ref) {
                        if let Some(sz) = rp.size {
                            self.game.doc.set_prop_live(rp.part_ref, ustr("Size"), Variant::Vector3(sz));
                        }
                        if let Some(tr) = rp.transparency {
                            self.game.doc.set_prop_live(rp.part_ref, ustr("Transparency"), Variant::Float32(tr));
                        }
                        if let Some(col) = rp.color {
                            self.game.doc.set_prop_live(rp.part_ref, ustr("Color"), Variant::Color3(col));
                        }
                    }
                }
            }
        }
        self.ui.anim.rest_root = None;
        self.ui.anim.saved_part_cframes.clear();
        self.ui.anim.saved_part_props.clear();
        self.game.scene.sync(&mut self.game.doc);
    }

    /// Builds a complete `Keyframe` + nested `Pose` hierarchy in memory so it inserts in one atomic undo step.
    fn build_keyframe_builder(
        &self,
        rig_r: Option<Ref>,
        time: f32,
        poses: &HashMap<String, Xform>,
    ) -> InstanceBuilder {
        let mut root_name = "HumanoidRootPart".to_string();
        let mut children_map: HashMap<String, Vec<String>> = HashMap::new();
        let mut all_part1s: Vec<String> = Vec::new();
        if let Some(rr) = rig_r {
            let rig = Rig::read(&self.game.doc, rr);
            if let Some(rn) = self.game.doc.dom.get_by_ref(rig.root).map(|i| i.name.clone()) {
                root_name = rn;
            } else if let Some(rn) = self.game.doc.dom.get_by_ref(rr).map(|i| i.name.clone()) {
                root_name = rn;
            }
            for j in rig_joints(&self.game.doc, rr) {
                children_map
                    .entry(j.part0_name.clone())
                    .or_default()
                    .push(j.part1_name.clone());
                all_part1s.push(j.part1_name);
            }
        }

        fn build_pose(
            name: &str,
            children_map: &HashMap<String, Vec<String>>,
            poses: &HashMap<String, Xform>,
            visited: &mut std::collections::HashSet<String>,
        ) -> InstanceBuilder {
            visited.insert(name.to_string());
            let xf = poses.get(name).copied().unwrap_or(Xform {
                pos: Vec3::ZERO,
                rot: Mat3::IDENTITY,
            });
            let mut b = InstanceBuilder::new("Pose")
                .with_name(name)
                .with_property("CFrame", Variant::CFrame(xf.to_cframe()))
                .with_property("Weight", Variant::Float32(1.0));
            if let Some(kids) = children_map.get(name) {
                for kid in kids {
                    if !visited.contains(kid) {
                        b.add_child(build_pose(kid, children_map, poses, visited));
                    }
                }
            }
            b
        }

        let mut visited = std::collections::HashSet::new();
        let mut root_pose = build_pose(&root_name, &children_map, poses, &mut visited);
        for p1 in &all_part1s {
            if !visited.contains(p1) {
                root_pose.add_child(build_pose(p1, &children_map, poses, &mut visited));
            }
        }
        // Ensure any explicitly requested pose name not in the joint list is still included.
        for name in poses.keys() {
            if !visited.contains(name) {
                root_pose.add_child(build_pose(name, &children_map, poses, &mut visited));
            }
        }

        InstanceBuilder::new("Keyframe")
            .with_name("Keyframe")
            .with_property("Time", Variant::Float32(time))
            .with_child(root_pose)
    }

    fn build_single_joint_keyframe_builder(
        &self,
        rig_r: Option<Ref>,
        time: f32,
        joint_name: &str,
        xf: Xform,
    ) -> InstanceBuilder {
        let mut root_name = "HumanoidRootPart".to_string();
        let mut parent_of: HashMap<String, String> = HashMap::new();
        if let Some(rr) = rig_r {
            let rig = Rig::read(&self.game.doc, rr);
            if let Some(rn) = self.game.doc.dom.get_by_ref(rig.root).map(|i| i.name.clone()) {
                root_name = rn;
            } else if let Some(rn) = self.game.doc.dom.get_by_ref(rr).map(|i| i.name.clone()) {
                root_name = rn;
            }
            for j in rig_joints(&self.game.doc, rr) {
                parent_of.insert(j.part1_name, j.part0_name);
            }
        }
        let mut chain: Vec<String> = vec![joint_name.to_string()];
        let mut cur = joint_name.to_string();
        let mut guard = 0usize;
        while cur != root_name && guard < 64 {
            guard += 1;
            if let Some(p) = parent_of.get(&cur) {
                if chain.iter().any(|x| x == p) {
                    break;
                }
                chain.push(p.clone());
                cur = p.clone();
            } else {
                chain.push(root_name.clone());
                break;
            }
        }
        chain.reverse();
        let ident = Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        };
        let mut leaf = InstanceBuilder::new("Pose")
            .with_name(joint_name)
            .with_property("CFrame", Variant::CFrame(xf.to_cframe()))
            .with_property("Weight", Variant::Float32(1.0));
        for anc in chain.iter().rev().skip(1) {
            let mut node = InstanceBuilder::new("Pose")
                .with_name(anc.as_str())
                .with_property("CFrame", Variant::CFrame(ident.to_cframe()))
                .with_property("Weight", Variant::Float32(0.0));
            node.add_child(leaf);
            leaf = node;
        }
        InstanceBuilder::new("Keyframe")
            .with_name("Keyframe")
            .with_property("Time", Variant::Float32(time))
            .with_child(leaf)
    }

    /// Creates a new KeyframeSequence inside `AnimSaves` (creating the Folder if needed) with t = 0.0.
    fn create_new_clip(&mut self, rig_r: Ref) {
        let anim_saves = self
            .game
            .doc
            .dom
            .get_by_ref(rig_r)
            .and_then(|i| {
                i.children().iter().copied().find(|&c| {
                    self.game
                        .doc
                        .dom
                        .get_by_ref(c)
                        .is_some_and(|ci| ci.name == "AnimSaves")
                })
            })
            .unwrap_or_else(|| {
                self.game
                    .doc
                    .insert(rig_r, InstanceBuilder::new("Folder").with_name("AnimSaves"))
            });

        let existing = find_clips(&self.game.doc, Some(rig_r)).len();
        let clip_name = format!("Animation{}", existing + 1);
        let kf_builder = self.build_keyframe_builder(Some(rig_r), 0.0, &HashMap::new());
        let clip_r = self.game.doc.insert(
            anim_saves,
            InstanceBuilder::new("KeyframeSequence")
                .with_name(clip_name)
                .with_property("Loop", Variant::Bool(true))
                .with_child(kf_builder),
        );
        self.ui.anim.clip_ref = Some(clip_r);
        self.ui.anim.time = 0.0;
        self.ui.anim.selected_kf_time = Some(0.0);
        self.ui.anim.looping = true;
    }

    /// Finds an existing Keyframe near `time` or creates a new one atomically (copying current evaluated poses).
    fn ensure_keyframe_at(&mut self, clip_r: Ref, time: f32) -> Ref {
        let kfs = read_keyframes(&self.game.doc, clip_r);
        if let Some(existing) = kfs.iter().find(|k| (k.time - time).abs() < 0.01) {
            return existing.kf_ref;
        }
        let evaluated = evaluate_clip(&kfs, time);
        let kf_builder = self.build_keyframe_builder(self.ui.anim.rig_ref, time, &evaluated);
        self.game.doc.insert(clip_r, kf_builder)
    }

    /// Writes `xf` into the `Pose` named `joint_name` at `time`, creating Keyframe/Pose in a single undo step.
    fn write_joint_pose(&mut self, clip_r: Ref, time: f32, joint_name: &str, xf: Xform) {
        self.write_joint_pose_inner(clip_r, time, joint_name, xf, true);
    }

    fn write_joint_pose_inner(
        &mut self,
        clip_r: Ref,
        time: f32,
        joint_name: &str,
        xf: Xform,
        merge: bool,
    ) {
        if self.game.doc.class_of(clip_r).as_deref() == Some("CurveAnimation") {
            return;
        }
        let motor_alias = self.ui.anim.rig_ref.and_then(|rr| {
            rig_joints(&self.game.doc, rr)
                .into_iter()
                .find(|j| j.part1_name == joint_name)
                .map(|j| j.motor_name)
        });
        let kfs = read_keyframes(&self.game.doc, clip_r);
        if let Some(existing) = kfs.iter().find(|k| (k.time - time).abs() < 0.01 && k.kf_ref.is_some()) {
            let kf_r = existing.kf_ref;
            let existing_pose = self
                .game
                .doc
                .dom
                .descendants_of(kf_r)
                .find(|i| {
                    i.class == "Pose"
                        && (i.name == joint_name || motor_alias.as_deref() == Some(i.name.as_str()))
                })
                .map(|i| i.referent());
            let cf = Variant::CFrame(xf.to_cframe());
            if let Some(pr) = existing_pose {
                self.game.doc.set_props(
                    "Edit Pose",
                    vec![
                        (pr, ustr("CFrame"), cf),
                        (pr, ustr("Weight"), Variant::Float32(1.0)),
                    ],
                    if merge { Some(format!("pose:{pr:?}")) } else { None },
                );
            } else {
                let parent = self
                    .game
                    .doc
                    .dom
                    .get_by_ref(kf_r)
                    .and_then(|i| {
                        i.children()
                            .iter()
                            .copied()
                            .find(|&c| self.game.doc.class_of(c).as_deref() == Some("Pose"))
                    })
                    .unwrap_or(kf_r);
                self.game.doc.insert(
                    parent,
                    InstanceBuilder::new("Pose")
                        .with_name(joint_name)
                        .with_property("CFrame", cf)
                        .with_property("Weight", Variant::Float32(1.0)),
                );
            }
        } else {
            let kf_builder = self.build_single_joint_keyframe_builder(
                self.ui.anim.rig_ref,
                time,
                joint_name,
                xf,
            );
            self.game.doc.insert(clip_r, kf_builder);
        }
    }

    /// Starts the Roblox Publish dialog for an Animation or Model.
    pub(crate) fn open_publish_dialog(&mut self, asset_type: &'static str, refs: Vec<Ref>, default_name: String) {
        let session = self.current_account_session();
        let signed_in = session.is_some();
        let (groups, groups_loading, groups_rx) = if let Some(cached) = self.cloud.cached_groups() {
            (cached.to_vec(), false, None)
        } else if let Some(session) = session {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let api = rustudio_account::cloud::CloudApi::new(
                    session,
                    rustudio_account::cloud::Endpoints::default(),
                    None,
                );
                let res = api.groups().map_err(|e| e.0);
                let _ = tx.send(res);
            });
            (Vec::new(), true, Some(rx))
        } else {
            (Vec::new(), false, None)
        };
        self.ui.anim.publish = Some(PublishDialog {
            asset_type,
            target_refs: refs,
            name: default_name,
            description: format!("Published from Rustudio ({asset_type})"),
            creator_group_id: None,
            groups,
            groups_loading,
            groups_rx,
            status: if signed_in {
                PublishStatus::Idle
            } else {
                PublishStatus::NotSignedIn
            },
            rx: None,
        });
    }

    fn current_account_session(&self) -> Option<rustudio_account::session::Session> {
        if std::env::var_os("RUSTUDIO_NO_SESSION").is_some() {
            return None;
        }
        let shared = self.game.account.shared_client()?;
        let guard = shared.try_lock().ok()?;
        guard.as_ref().map(|c| c.session.downloader())
    }

    fn start_publish_upload(&mut self, ctx: &egui::Context) {
        let Some(session) = self.current_account_session() else {
            if let Some(pub_dlg) = self.ui.anim.publish.as_mut() {
                pub_dlg.status = PublishStatus::NotSignedIn;
            }
            return;
        };
        let (asset_type, refs, name, desc, creator_group_id) = {
            let Some(pub_dlg) = self.ui.anim.publish.as_ref() else {
                return;
            };
            (
                pub_dlg.asset_type,
                pub_dlg.target_refs.clone(),
                pub_dlg.name.trim().to_string(),
                pub_dlg.description.trim().to_string(),
                pub_dlg.creator_group_id,
            )
        };
        if name.is_empty() {
            if let Some(pub_dlg) = self.ui.anim.publish.as_mut() {
                pub_dlg.status = PublishStatus::Error("Please enter a name.".into());
            }
            return;
        }
        let (mut temp_dom, out_roots) = match build_publish_dom(&self.game.doc, &refs) {
            Ok(v) => v,
            Err(e) => {
                if let Some(pub_dlg) = self.ui.anim.publish.as_mut() {
                    pub_dlg.status = PublishStatus::Error(e);
                }
                return;
            }
        };
        let doc_dir = self
            .game
            .doc
            .path
            .as_ref()
            .and_then(|p| p.parent().map(std::path::Path::to_path_buf));

        let (tx, rx) = mpsc::channel();
        let safe_name: String = name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
            .collect();
        let filename = format!("{safe_name}.rbxm");

        let repaint_ctx = ctx.clone();
        std::thread::spawn(move || {
            let api = rustudio_account::cloud::CloudApi::new(
                session,
                rustudio_account::cloud::Endpoints::default(),
                None,
            );
            if asset_type == "Model" {
                let (uploaded_count, warnings) =
                    crate::cloud_ui::materialize_local_assets_for_publish_with_dir(
                        &api,
                        creator_group_id,
                        &mut temp_dom,
                        doc_dir.as_deref(),
                    );
                for warn in warnings {
                    log::warn!("{warn}");
                }
                if uploaded_count > 0 {
                    log::info!(
                        "Uploaded {uploaded_count} local asset(s) to Roblox before publishing Model"
                    );
                }
            }
            let res = match serialize_publish_dom(&mut temp_dom, &out_roots) {
                Ok(bytes) => api
                    .upload_asset(
                        asset_type,
                        &name,
                        &desc,
                        creator_group_id,
                        &filename,
                        "model/x-rbxm",
                        &bytes,
                    )
                    .map_err(|e| e.0),
                Err(e) => Err(e),
            };
            let _ = tx.send(res);
            repaint_ctx.request_repaint();
        });

        if let Some(pub_dlg) = self.ui.anim.publish.as_mut() {
            pub_dlg.status = PublishStatus::Uploading;
            pub_dlg.rx = Some(rx);
        }
    }

    fn start_import_animation(&mut self) {
        let Some(id) = parse_roblox_asset_id(&self.ui.anim.import_asset_input) else {
            self.ui.anim.import_status =
                Some("Invalid asset ID (use rbxassetid://12345 or numeric ID).".into());
            return;
        };
        let session = self.current_account_session();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let res = if let Some(s) = session {
                s.download_asset(id, None)
                    .map_err(|e| e.to_string())
                    .or_else(|_| {
                        rustudio_core::assets::content_blocking(&format!("rbxassetid://{id}"))
                            .map(|b| (*b).clone())
                    })
            } else {
                rustudio_core::assets::content_blocking(&format!("rbxassetid://{id}"))
                    .map(|b| (*b).clone())
            };
            let _ = tx.send(res.map(|bytes| (id, bytes)));
        });
        self.ui.anim.import_rx = Some(rx);
        self.ui.anim.import_status = Some(format!("Fetching rbxassetid://{id}..."));
    }

    fn set_keyframe_easing(
        &mut self,
        clip_r: Ref,
        time: f32,
        style: Option<PoseEasingStyle>,
        dir: Option<PoseEasingDirection>,
    ) {
        let Some(kf_r) = self
            .game
            .doc
            .dom
            .get_by_ref(clip_r)
            .and_then(|c| {
                c.children()
                    .iter()
                    .copied()
                    .filter_map(|ch| {
                        let i = self.game.doc.dom.get_by_ref(ch)?;
                        if i.class != "Keyframe" {
                            return None;
                        }
                        let t = match i.properties.get(&ustr("Time")) {
                            Some(Variant::Float32(t)) => *t,
                            Some(Variant::Float64(t)) => *t as f32,
                            _ => 0.0,
                        };
                        let dist = (t - time).abs();
                        (dist < 0.05).then_some((ch, dist))
                    })
                    .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
                    .map(|(ch, _)| ch)
            })
        else {
            return;
        };
        let sel_joint = self.ui.anim.selected_joint.as_deref();
        let motor_alias = sel_joint.and_then(|sj| {
            self.ui.anim.rig_ref.and_then(|rr| {
                rig_joints(&self.game.doc, rr)
                    .into_iter()
                    .find(|j| j.part1_name == sj)
                    .map(|j| j.motor_name)
            })
        });
        let mut pose_refs: Vec<Ref> = self
            .game
            .doc
            .dom
            .descendants_of(kf_r)
            .filter(|i| {
                i.class == "Pose"
                    && sel_joint.is_none_or(|j| {
                        i.name == j || motor_alias.as_deref() == Some(i.name.as_str())
                    })
            })
            .map(|i| i.referent())
            .collect();
        if pose_refs.is_empty() && sel_joint.is_some() {
            pose_refs = self
                .game
                .doc
                .dom
                .descendants_of(kf_r)
                .filter(|i| i.class == "Pose")
                .map(|i| i.referent())
                .collect();
        }
        let mut edits = Vec::new();
        for pr in pose_refs {
            if let Some(s) = style {
                edits.push((pr, ustr("EasingStyle"), s.to_variant()));
            }
            if let Some(d) = dir {
                edits.push((pr, ustr("EasingDirection"), d.to_variant()));
            }
        }
        if !edits.is_empty() {
            self.game.doc.set_props("Set Keyframe Easing", edits, None);
        }
    }

    // -----------------------------------------------------------------------
    // Main Per-Frame Window Entry Point (called from insert_popup_ui)
    // -----------------------------------------------------------------------

    pub fn anim_and_avatar_windows_ui(&mut self, ctx: &egui::Context) {
        self.builtin_plugins_download_popup_ui(ctx);
        // 1. Poll publish upload & creator groups background threads
        let needs_session_refresh = self
            .ui
            .anim
            .publish
            .as_ref()
            .is_some_and(|d| matches!(d.status, PublishStatus::NotSignedIn));
        if needs_session_refresh {
            if let Some(session) = self.current_account_session() {
                let cached = self.cloud.cached_groups().map(|g| g.to_vec());
                if let Some(pub_dlg) = self.ui.anim.publish.as_mut() {
                    pub_dlg.status = PublishStatus::Idle;
                    if let Some(list) = cached {
                        pub_dlg.groups = list;
                        pub_dlg.groups_loading = false;
                        pub_dlg.groups_rx = None;
                    } else if pub_dlg.groups.is_empty() && pub_dlg.groups_rx.is_none() {
                        let (tx, rx) = mpsc::channel();
                        let repaint_ctx = ctx.clone();
                        std::thread::spawn(move || {
                            let api = rustudio_account::cloud::CloudApi::new(
                                session,
                                rustudio_account::cloud::Endpoints::default(),
                                None,
                            );
                            let res = api.groups().map_err(|e| e.0);
                            let _ = tx.send(res);
                            repaint_ctx.request_repaint();
                        });
                        pub_dlg.groups_loading = true;
                        pub_dlg.groups_rx = Some(rx);
                    }
                    ctx.request_repaint();
                }
            }
        }
        if let Some(pub_dlg) = self.ui.anim.publish.as_mut() {
            if let Some(grx) = pub_dlg.groups_rx.as_ref() {
                match grx.try_recv() {
                    Ok(Ok(list)) => {
                        pub_dlg.groups = list;
                        pub_dlg.groups_loading = false;
                        pub_dlg.groups_rx = None;
                        ctx.request_repaint();
                    }
                    Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => {
                        pub_dlg.groups_loading = false;
                        pub_dlg.groups_rx = None;
                        ctx.request_repaint();
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        ctx.request_repaint_after(std::time::Duration::from_millis(80));
                    }
                }
            }
            if let Some(rx) = pub_dlg.rx.as_ref() {
                match rx.try_recv() {
                    Ok(res) => {
                        pub_dlg.rx = None;
                        match res {
                            Ok(id) => {
                                pub_dlg.status = PublishStatus::Success(id);
                                if pub_dlg.asset_type == "Animation" {
                                    let anim_id = format!("rbxassetid://{id}");
                                    if let Some(clip_r) = self.ui.anim.clip_ref.filter(|&r| pub_dlg.target_refs == [r]) {
                                        if let Some(inst) = self.game.doc.dom.get_by_ref(clip_r) {
                                            let clip_name = inst.name.clone();
                                            let existing_anim = self.ui.anim.rig_ref.and_then(|rr| {
                                                self.game.doc.dom.descendants_of(rr)
                                                    .find(|d| d.class == "Animation" && d.name == clip_name)
                                                    .map(|d| d.referent())
                                            });
                                            let val = Variant::ContentId(rbx_dom_weak::types::ContentId::from(anim_id.clone()));
                                            if let Some(ar) = existing_anim {
                                                self.game.doc.set_props("Update AnimationId", vec![(ar, ustr("AnimationId"), val)], None);
                                            } else if let Some(rr) = self.ui.anim.rig_ref {
                                                self.game.doc.insert(
                                                    rr,
                                                    InstanceBuilder::new("Animation")
                                                        .with_name(clip_name)
                                                        .with_property("AnimationId", val),
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                            Err(e) => pub_dlg.status = PublishStatus::Error(e),
                        }
                        ctx.request_repaint();
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        pub_dlg.rx = None;
                        pub_dlg.status = PublishStatus::Error("Upload thread disconnected.".into());
                        ctx.request_repaint();
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
        }

        // 1b. Poll Roblox animation import background thread
        let import_done = if let Some(rx) = self.ui.anim.import_rx.as_ref() {
            match rx.try_recv() {
                Ok(res) => Some(res),
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(80));
                    None
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Import thread disconnected.".into()))
                }
            }
        } else {
            None
        };
        if let Some(res) = import_done {
            self.ui.anim.import_rx = None;
            match res {
                Ok((id, bytes)) => {
                    let target_parent = if let Some(rig_r) = self.ui.anim.rig_ref.filter(|r| self.game.doc.exists(*r)) {
                        self.game
                            .doc
                            .dom
                            .get_by_ref(rig_r)
                            .and_then(|i| {
                                i.children().iter().copied().find(|&c| {
                                    self.game
                                        .doc
                                        .dom
                                        .get_by_ref(c)
                                        .is_some_and(|ci| ci.name == "AnimSaves")
                                })
                            })
                            .unwrap_or_else(|| {
                                self.game
                                    .doc
                                    .insert(rig_r, InstanceBuilder::new("Folder").with_name("AnimSaves"))
                            })
                    } else {
                        self.game
                            .doc
                            .workspace()
                            .unwrap_or_else(|| self.game.doc.default_parent())
                    };
                    let inserted = self.game.doc.paste(
                        &bytes,
                        target_parent,
                        &format!("Import Animation rbxassetid://{id}"),
                    );
                    let mut found_clip = None;
                    for &r in &inserted {
                        if self.game.doc.class_of(r).as_deref().is_some_and(is_anim_clip_class) {
                            found_clip = Some(r);
                            break;
                        }
                        for desc in self.game.doc.dom.descendants_of(r) {
                            if is_anim_clip_class(desc.class.as_str()) {
                                found_clip = Some(desc.referent());
                                break;
                            }
                        }
                        if found_clip.is_some() {
                            break;
                        }
                    }
                    if let Some(clip_r) = found_clip {
                        self.ui.anim.clip_ref = Some(clip_r);
                        self.ui.anim.time = 0.0;
                        self.sync_timeline_to_clip(clip_r);
                        if let Some(Variant::Bool(l)) = self.game.doc.prop(clip_r, "Loop") {
                            self.ui.anim.looping = l;
                        }
                        if let Some(rr) = self.ui.anim.rig_ref.filter(|r| self.game.doc.exists(*r)) {
                            self.apply_live_pose(rr, clip_r);
                        }
                        self.ui.anim.import_status = Some(format!("Imported rbxassetid://{id}"));
                    } else if inserted.is_empty() {
                        self.ui.anim.import_status =
                            Some(format!("Could not decode rbxassetid://{id} as Roblox animation."));
                    } else {
                        self.ui.anim.import_status =
                            Some(format!("Asset rbxassetid://{id} contains no KeyframeSequence or CurveAnimation."));
                    }
                }
                Err(e) => {
                    self.ui.anim.import_status = Some(format!("Import failed: {e}"));
                }
            }
        }

        // 2. Advance live animation playback
        if self.ui.anim.playing {
            let now = Instant::now();
            let dt = self
                .ui
                .anim
                .last_tick
                .map(|t| now.duration_since(t).as_secs_f32().min(0.1))
                .unwrap_or(0.0);
            self.ui.anim.last_tick = Some(now);

            if let (Some(rig_r), Some(clip_r)) = (self.ui.anim.rig_ref, self.ui.anim.clip_ref) {
                if self.game.doc.exists(rig_r) && self.game.doc.exists(clip_r) {
                    let kfs = self.anim_cached_kfs(clip_r);
                    let part_dur = self.ui.anim.part_keyframes.iter().map(|k| k.time).fold(0.0f32, f32::max);
                    let kfs_dur = clip_duration(&kfs).max(part_dur);
                    let dur = if kfs_dur > 0.01 {
                        kfs_dur
                    } else {
                        self.ui.anim.timeline_length
                    }
                    .max(0.05);
                    let (new_t, new_rev, still_playing) = advance_playback_time(
                        self.ui.anim.time,
                        dt,
                        self.ui.anim.speed,
                        dur,
                        self.ui.anim.looping,
                        self.ui.anim.ping_pong,
                        self.ui.anim.ping_pong_reverse,
                    );
                    self.ui.anim.time = new_t;
                    self.ui.anim.ping_pong_reverse = new_rev;
                    if !still_playing {
                        self.ui.anim.playing = false;
                        self.ui.anim.last_tick = None;
                    }
                    self.apply_live_pose(rig_r, clip_r);
                    ctx.request_repaint();
                } else {
                    self.stop_anim_preview();
                }
            } else {
                self.ui.anim.playing = false;
            }
        }

        if self.ui.anim.floating_moon_open {
            self.floating_moon_animator_ui(ctx);
        }

        // 3. Animation Editor is now hosted as a dockable Tab::AnimEditor (Bottom by default,
        // movable to Left/Right/Bottom or popped out as a floating window).
        if false && self.ui.anim.anim_open {
            let mut open = true;
            let focus = self.ui.anim.focus_next == Some(AvatarToolPanel::AnimEditor);
            if focus {
                self.ui.anim.focus_next = None;
            }
            let screen = ctx.content_rect();
            let w = (screen.width() * 0.86).clamp(320.0, 760.0);
            let h = (screen.height() * 0.44).clamp(240.0, 380.0);
            let resp = egui::Window::new("Animation Editor")
                .id(egui::Id::new("rustudio_native_anim_editor"))
                .open(&mut open)
                .default_size(Vec2::new(w, h))
                .default_pos(Pos2::new(
                    (screen.center().x - w * 0.5).max(screen.min.x + 8.0),
                    (screen.max.y - h - 28.0).max(screen.min.y + 40.0),
                ))
                .resizable(true)
                .collapsible(true)
                .show(ctx, |ui| self.anim_editor_body_ui(ui));
            if focus {
                if let Some(r) = resp {
                    ctx.move_to_top(r.response.layer_id);
                }
            }
            if !open {
                self.stop_anim_preview();
                self.ui.anim.anim_open = false;
            }
        }

        // 4. Render Avatar Setup & Rig Inspector Window
        if self.ui.anim.setup_open {
            let mut open = true;
            let focus = self.ui.anim.focus_next == Some(AvatarToolPanel::AvatarSetup);
            if focus {
                self.ui.anim.focus_next = None;
            }
            let resp = egui::Window::new("Avatar Setup & Rig Inspector")
                .id(egui::Id::new("rustudio_avatar_setup"))
                .open(&mut open)
                .default_size(Vec2::new(360.0, 420.0))
                .resizable(true)
                .collapsible(true)
                .show(ctx, |ui| self.avatar_setup_panel_ui(ui));
            if focus {
                if let Some(r) = resp {
                    ctx.move_to_top(r.response.layer_id);
                }
            }
            if !open {
                self.ui.anim.setup_open = false;
            }
        }

        // 5. Render Accessory Fitter Window
        if self.ui.anim.accessory_open {
            let mut open = true;
            let focus = self.ui.anim.focus_next == Some(AvatarToolPanel::AccessoryFitter);
            if focus {
                self.ui.anim.focus_next = None;
            }
            let resp = egui::Window::new("Accessory Fitter")
                .id(egui::Id::new("rustudio_accessory_fitter"))
                .open(&mut open)
                .default_size(Vec2::new(380.0, 480.0))
                .resizable(true)
                .collapsible(true)
                .show(ctx, |ui| self.accessory_fitter_panel_ui(ui));
            if focus {
                if let Some(r) = resp {
                    ctx.move_to_top(r.response.layer_id);
                }
            }
            if !open {
                self.ui.anim.accessory_open = false;
            }
        }

        // 6. Render Layered Clothing / Wrap Inspector Window
        if self.ui.anim.adaptive_open {
            let mut open = true;
            let focus = self.ui.anim.focus_next == Some(AvatarToolPanel::AdaptiveWrap);
            if focus {
                self.ui.anim.focus_next = None;
            }
            let resp = egui::Window::new("Layered Clothing / Wrap Inspector")
                .id(egui::Id::new("rustudio_adaptive_wrap"))
                .open(&mut open)
                .default_size(Vec2::new(380.0, 360.0))
                .resizable(true)
                .collapsible(true)
                .show(ctx, |ui| self.adaptive_wrap_panel_ui(ui));
            if focus {
                if let Some(r) = resp {
                    ctx.move_to_top(r.response.layer_id);
                }
            }
            if !open {
                self.ui.anim.adaptive_open = false;
            }
        }

        // 7. Render UGC Validation Window
        if self.ui.anim.ugc_open {
            let mut open = true;
            let focus = self.ui.anim.focus_next == Some(AvatarToolPanel::UgcValidation);
            if focus {
                self.ui.anim.focus_next = None;
            }
            let resp = egui::Window::new("UGC Validation")
                .id(egui::Id::new("rustudio_ugc_validation"))
                .open(&mut open)
                .default_size(Vec2::new(380.0, 380.0))
                .resizable(true)
                .collapsible(true)
                .show(ctx, |ui| self.ugc_validation_panel_ui(ui));
            if focus {
                if let Some(r) = resp {
                    ctx.move_to_top(r.response.layer_id);
                }
            }
            if !open {
                self.ui.anim.ugc_open = false;
            }
        }

        // 8. Render Publish to Roblox Modal
        if self.ui.anim.attach_open {
            let mut open = self.ui.anim.attach_open;
            let focus = self.ui.anim.focus_next == Some(AvatarToolPanel::PartAttacher);
            if focus {
                self.ui.anim.focus_next = None;
            }
            let resp = egui::Window::new("Attach Part to Limb / Part")
                .id(egui::Id::new("rustudio_part_attacher"))
                .open(&mut open)
                .default_size(Vec2::new(360.0, 340.0))
                .resizable(true)
                .collapsible(true)
                .show(ctx, |ui| self.attach_part_panel_ui(ui));
            if focus {
                if let Some(r) = resp {
                    ctx.move_to_top(r.response.layer_id);
                }
            }
            if !open {
                self.ui.anim.attach_open = false;
            }
        }

        self.publish_modal_ui(ctx);
    }

    // -----------------------------------------------------------------------
    // 1. RuANIMATOR — Eclipse-Inspired Mobile-Friendly Pro Animation Editor
    // -----------------------------------------------------------------------

    fn duplicate_active_clip(&mut self, rig_r: Ref, clip_r: Ref) {
        let Some(orig) = self.game.doc.dom.get_by_ref(clip_r) else {
            return;
        };
        let parent = orig.parent();
        let target_parent = if parent.is_some() && self.game.doc.exists(parent) {
            parent
        } else {
            rig_r
        };
        let mut bytes = Vec::new();
        if rbx_binary::to_writer(&mut bytes, &self.game.doc.dom, &[clip_r]).is_err() {
            return;
        }
        let orig_name = orig.name.clone();
        let inserted = self
            .game
            .doc
            .paste(&bytes, target_parent, "Duplicate Animation Clip");
        if let Some(&new_r) = inserted.first() {
            let new_name = format!("{orig_name}_Copy");
            self.game.doc.set_props(
                "Rename Duplicated Clip",
                vec![(new_r, ustr("Name"), Variant::String(new_name))],
                None,
            );
            self.ui.anim.clip_ref = Some(new_r);
            self.ui.anim.time = 0.0;
            self.sync_timeline_to_clip(new_r);
            self.apply_live_pose(rig_r, new_r);
        }
    }

    fn export_active_clip(&mut self, clip_r: Ref) {
        if !self.game.doc.exists(clip_r) {
            return;
        }
        self.game.doc.selection = vec![clip_r];
        self.save_selection();
    }

    fn save_clip_to_anim_saves(&mut self, rig_r: Ref, clip_r: Ref) {
        let Some(orig) = self.game.doc.dom.get_by_ref(clip_r) else {
            return;
        };
        let clip_name = orig.name.clone();
        let mut bytes = Vec::new();
        if rbx_binary::to_writer(&mut bytes, &self.game.doc.dom, &[clip_r]).is_err() {
            return;
        }
        let anim_saves = self
            .game
            .doc
            .dom
            .get_by_ref(rig_r)
            .and_then(|i| {
                i.children().iter().copied().find(|&c| {
                    self.game
                        .doc
                        .dom
                        .get_by_ref(c)
                        .is_some_and(|ci| ci.name == "AnimSaves")
                })
            })
            .unwrap_or_else(|| {
                self.game
                    .doc
                    .insert(rig_r, InstanceBuilder::new("Folder").with_name("AnimSaves"))
            });
        let inserted = self
            .game
            .doc
            .paste(&bytes, anim_saves, "Save Animation to AnimSaves");
        if let Some(&new_r) = inserted.first() {
            self.ui.anim.clip_ref = Some(new_r);
            self.sync_timeline_to_clip(new_r);
            self.info(format!("Saved '{clip_name}' to AnimSaves."));
        }
    }

    fn copy_current_pose(&mut self, kfs: &[KeyframeData]) {
        let evaluated = evaluate_clip(kfs, self.ui.anim.time);
        if !evaluated.is_empty() {
            self.ui.anim.pose_clipboard = Some(evaluated);
        }
    }

    fn paste_pose_at_playhead(&mut self, rig_r: Ref, clip_r: Ref, mirrored: bool) {
        let Some(clip_poses) = self.ui.anim.pose_clipboard.clone() else {
            return;
        };
        if self.game.doc.class_of(clip_r).as_deref() == Some("CurveAnimation") {
            return;
        }
        let to_apply = if mirrored {
            mirror_pose_map(&clip_poses)
        } else {
            clip_poses
        };
        self.push_anim_undo(clip_r);
        let t = snap_time_to_fps(self.ui.anim.time, self.ui.anim.fps, self.ui.anim.snap_frames);
        for (joint_name, xf) in &to_apply {
            if !self.ui.anim.locked_joints.contains(joint_name) {
                self.write_joint_pose_inner(clip_r, t, joint_name, *xf, false);
            }
        }
        self.ui.anim.selected_kf_time = Some(t);
        self.ui.anim.pose_euler_cache = None;
        self.apply_live_pose(rig_r, clip_r);
    }

    fn copy_current_keyframe(&mut self, kfs: &[KeyframeData]) {
        let nearest = kfs
            .iter()
            .filter(|k| (k.time - self.ui.anim.time).abs() < 0.05)
            .min_by(|a, b| {
                (a.time - self.ui.anim.time)
                    .abs()
                    .partial_cmp(&(b.time - self.ui.anim.time).abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        let Some(kf) = nearest else {
            return;
        };
        let poses = kf
            .poses
            .iter()
            .filter(|(_, p)| p.weight > 0.0)
            .map(|(k, p)| (k.clone(), (p.xform, p.easing_style, p.easing_dir)))
            .collect();
        let markers = kf
            .markers
            .iter()
            .map(|m| (m.name.clone(), m.value.clone()))
            .collect();
        self.ui.anim.kf_clipboard = Some(KeyframeClipboard { poses, markers });
    }

    fn paste_keyframe_at_time(&mut self, rig_r: Ref, clip_r: Ref, target_t: f32) {
        let Some(cb) = self.ui.anim.kf_clipboard.clone() else {
            return;
        };
        if self.game.doc.class_of(clip_r).as_deref() == Some("CurveAnimation") {
            return;
        }
        self.push_anim_undo(clip_r);
        let t = snap_time_to_fps(target_t, self.ui.anim.fps, self.ui.anim.snap_frames);
        let kf_r = self.ensure_keyframe_at(clip_r, t);
        for (joint_name, (xf, style, dir)) in &cb.poses {
            if self.ui.anim.locked_joints.contains(joint_name) {
                continue;
            }
            self.write_joint_pose_inner(clip_r, t, joint_name, *xf, false);
            if let Some(pr) = self
                .game
                .doc
                .dom
                .descendants_of(kf_r)
                .find(|i| i.class == "Pose" && i.name == *joint_name)
                .map(|i| i.referent())
            {
                self.game.doc.set_props(
                    "Paste Keyframe Easing",
                    vec![
                        (pr, ustr("EasingStyle"), style.to_variant()),
                        (pr, ustr("EasingDirection"), dir.to_variant()),
                    ],
                    None,
                );
            }
        }
        for (mname, mval) in &cb.markers {
            self.game.doc.insert(
                kf_r,
                InstanceBuilder::new("KeyframeMarker")
                    .with_name(mname.clone())
                    .with_property("Value", Variant::String(mval.clone())),
            );
        }
        self.ui.anim.time = t;
        self.ui.anim.selected_kf_time = Some(t);
        self.ui.anim.pose_euler_cache = None;
        self.apply_live_pose(rig_r, clip_r);
    }

    #[allow(dead_code)]
    fn duplicate_current_keyframe(&mut self, rig_r: Ref, clip_r: Ref, kfs: &[KeyframeData], duration: f32) {
        self.copy_current_keyframe(kfs);
        if self.ui.anim.kf_clipboard.is_none() {
            return;
        }
        let step = 1.0 / self.ui.anim.fps.max(1) as f32;
        let target_t = (self.ui.anim.time + step * 3.0).min(duration);
        self.paste_keyframe_at_time(rig_r, clip_r, target_t);
    }

    fn reset_all_joints_at_playhead(&mut self, rig_r: Ref, clip_r: Ref) {
        if self.game.doc.class_of(clip_r).as_deref() == Some("CurveAnimation") {
            return;
        }
        self.push_anim_undo(clip_r);
        let joints = rig_joints(&self.game.doc, rig_r);
        let t = snap_time_to_fps(self.ui.anim.time, self.ui.anim.fps, self.ui.anim.snap_frames);
        let id_xf = Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        };
        for j in &joints {
            if !self.ui.anim.locked_joints.contains(&j.part1_name) {
                self.write_joint_pose_inner(clip_r, t, &j.part1_name, id_xf, false);
            }
        }
        self.ui.anim.pose_euler_cache = None;
        self.apply_live_pose(rig_r, clip_r);
    }

    fn jump_prev_keyframe(&mut self, rig_r: Ref, clip_r: Ref, kfs: &[KeyframeData]) {
        if let Some(prev) = kfs.iter().rev().find(|k| k.time < self.ui.anim.time - 0.005) {
            self.ui.anim.time = prev.time;
            self.ui.anim.selected_kf_time = Some(prev.time);
            self.ui.anim.playing = false;
            self.ui.anim.last_tick = None;
            self.ui.anim.pose_euler_cache = None;
            self.apply_live_pose(rig_r, clip_r);
        }
    }

    fn jump_next_keyframe(&mut self, rig_r: Ref, clip_r: Ref, kfs: &[KeyframeData]) {
        if let Some(next) = kfs.iter().find(|k| k.time > self.ui.anim.time + 0.005) {
            self.ui.anim.time = next.time;
            self.ui.anim.selected_kf_time = Some(next.time);
            self.ui.anim.playing = false;
            self.ui.anim.last_tick = None;
            self.ui.anim.pose_euler_cache = None;
            self.apply_live_pose(rig_r, clip_r);
        }
    }

    /// Floating, touch-friendly Moon / Eclipse-style Animator window over the 3D viewport.
    /// Keeps the default docked RuANIMATOR available while providing large touch targets,
    /// floating timeline scrubbing, quick +Keyframe / -Delete / Copy / Paste / Reset Pose,
    /// and a compact Rig + Clip + Joint picker that never covers the whole screen.
    fn floating_moon_animator_ui(&mut self, ctx: &egui::Context) {
        self.sync_anim_selection();
        self.handle_anim_undo_redo_shortcuts(ctx);
        if self.ui.anim.playing {
            ctx.request_repaint();
        }
        let mut open = self.ui.anim.floating_moon_open;
        let screen = ctx.content_rect();
        let w = (screen.width() * 0.78).clamp(320.0, 560.0);
        let h = 236.0f32.min((screen.height() - 90.0).max(180.0));
        let pal = anim_pal();

        egui::Window::new("Animator · Floating")
            .id(egui::Id::new("rustudio_floating_moon_animator"))
            .open(&mut open)
            .default_size(Vec2::new(w, h))
            .default_pos(Pos2::new(
                (screen.center().x - w * 0.5).max(screen.min.x + 8.0),
                (screen.max.y - h - 36.0).max(screen.min.y + 44.0),
            ))
            .resizable(true)
            .collapsible(true)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("ruanim_float_moon_scroll")
                    .scroll_source(anim_scroll_source())
                    .min_scrolled_height(0.0)
                    .show(ui, |ui| {
                let rigs = self.anim_cached_rigs();
                let rig_r = self.ui.anim.rig_ref;
                let clips = self.anim_cached_clips(rig_r);
                let clip_r = self.ui.anim.clip_ref;

                // Row 1: Rig + Clip + New Clip + Auto-Key
                ui.horizontal_wrapped(|ui| {
                    let rig_entries = self.anim_rig_combo_entries(&rigs);
                    let rig_label = rig_r
                        .and_then(|r| self.game.doc.dom.get_by_ref(r))
                        .map(|i| i.name.clone())
                        .unwrap_or_else(|| "Select Rig".into());
                    egui::ComboBox::from_id_salt("float_anim_rig")
                        .selected_text(rig_label)
                        .width(108.0)
                        .show_ui(ui, |ui| {
                            for (r, name) in rig_entries.iter() {
                                if ui.selectable_label(self.ui.anim.rig_ref == Some(*r), name).clicked() {
                                    self.stop_anim_preview();
                                    self.ui.anim.rig_ref = Some(*r);
                                    self.ui.anim.clip_ref = None;
                                    self.ui.anim.selected_joint = None;
                                }
                            }
                        });

                    let clip_label = clip_r
                        .and_then(|c| self.game.doc.dom.get_by_ref(c))
                        .map(|i| i.name.clone())
                        .unwrap_or_else(|| "Select Clip".into());
                    egui::ComboBox::from_id_salt("float_anim_clip")
                        .selected_text(clip_label)
                        .width(118.0)
                        .show_ui(ui, |ui| {
                            for (c, name) in clips.iter() {
                                if ui.selectable_label(self.ui.anim.clip_ref == Some(*c), name).clicked() {
                                    self.ui.anim.clip_ref = Some(*c);
                                    self.ui.anim.time = 0.0;
                                    self.ui.anim.ping_pong_reverse = false;
                                    self.sync_timeline_to_clip(*c);
                                    if let Some(Variant::Bool(l)) = self.game.doc.prop(*c, "Loop") {
                                        self.ui.anim.looping = l;
                                    }
                                    if let Some(rr) = rig_r {
                                        self.apply_live_pose(rr, *c);
                                    }
                                }
                            }
                        });

                    if let Some(rr) = rig_r {
                        if ui.add_sized([74.0, 32.0], egui::Button::new("+ Clip")).clicked() {
                            self.create_new_clip(rr);
                        }
                    }

                    let auto_btn = egui::Button::new(if self.ui.anim.auto_key { "AutoKey: ON" } else { "AutoKey" })
                        .fill(if self.ui.anim.auto_key { pal.anim_accent } else { pal.panel });
                    if ui.add_sized([82.0, 32.0], auto_btn).clicked() {
                        self.ui.anim.auto_key = !self.ui.anim.auto_key;
                    }

                    let floor_btn = egui::Button::new(if self.ui.anim.floor_collision { "Floor: ON" } else { "Floor" })
                        .fill(if self.ui.anim.floor_collision { pal.success } else { pal.panel });
                    if ui
                        .add_sized([74.0, 32.0], floor_btn)
                        .on_hover_text("Floor Collision (keep rig feet flush with the ground)")
                        .clicked()
                    {
                        self.ui.anim.floor_collision = !self.ui.anim.floor_collision;
                        self.ui.anim.cached_floor_y = None;
                        if let (Some(rr), Some(cr)) = (rig_r, clip_r) {
                            self.apply_live_pose(rr, cr);
                        }
                    }
                });

                ui.add_space(4.0);

                // Row 2: Touch-friendly transport & keyframe actions (36px height)
                let kfs = clip_r.map(|cr| read_keyframes(&self.game.doc, cr)).unwrap_or_default();
                let dur = kfs
                    .iter()
                    .map(|k| k.time)
                    .fold(0.0f32, f32::max)
                    .max(self.ui.anim.timeline_length)
                    .max(0.1);

                ui.horizontal_wrapped(|ui| {
                    if let (Some(rr), Some(cr)) = (rig_r, clip_r) {
                        let btn_sz = Vec2::new(36.0, 36.0);
                        if theme_ui::mat_icon_pill(ui, "player-track-prev-filled", "Previous keyframe", false, pal.anim_accent, true, btn_sz).clicked() {
                            self.jump_prev_keyframe(rr, cr, &kfs);
                        }
                        let play_icon = if self.ui.anim.playing { "player-pause-filled" } else { "player-play-filled" };
                        let play_tip = if self.ui.anim.playing { "Pause" } else { "Play" };
                        if theme_ui::mat_icon_pill(ui, play_icon, play_tip, self.ui.anim.playing, pal.anim_accent, true, btn_sz).clicked() {
                            self.ui.anim.playing = !self.ui.anim.playing;
                            self.ui.anim.last_tick = if self.ui.anim.playing { Some(Instant::now()) } else { None };
                        }
                        if theme_ui::mat_icon_pill(ui, "player-stop-filled", "Stop", false, pal.anim_accent, true, btn_sz).clicked() {
                            self.stop_anim_preview();
                            self.ui.anim.time = 0.0;
                            self.apply_live_pose(rr, cr);
                        }
                        if theme_ui::mat_icon_pill(ui, "player-track-next-filled", "Next keyframe", false, pal.anim_accent, true, btn_sz).clicked() {
                            self.jump_next_keyframe(rr, cr, &kfs);
                        }

                        let can_u = self.can_anim_undo();
                        let can_r = self.can_anim_redo();
                        if theme_ui::mat_icon_pill(ui, "arrow-back-up", "Undo animation edit (Ctrl+Z)", false, pal.anim_accent, can_u, btn_sz).clicked() {
                            self.anim_undo();
                        }
                        if theme_ui::mat_icon_pill(ui, "arrow-forward-up", "Redo animation edit (Ctrl+Y / Ctrl+Shift+Z)", false, pal.anim_accent, can_r, btn_sz).clicked() {
                            self.anim_redo();
                        }

                        if theme_ui::mat_icon_pill(ui, "keyframe", "Add keyframe", true, pal.anim_accent, true, btn_sz).clicked() {
                            self.push_anim_undo(cr);
                            let t = snap_time_to_fps(self.ui.anim.time, self.ui.anim.fps, self.ui.anim.snap_frames);
                            let _ = self.ensure_keyframe_at(cr, t);
                            if let Some(jname) = self.ui.anim.selected_joint.clone() {
                                let xf = evaluate_clip(&kfs, t).get(&jname).copied().unwrap_or(Xform {
                                    pos: Vec3::ZERO,
                                    rot: Mat3::IDENTITY,
                                });
                                self.write_joint_pose_inner(cr, t, &jname, xf, false);
                            }
                            self.ui.anim.selected_kf_time = Some(t);
                            self.apply_live_pose(rr, cr);
                        }

                        if theme_ui::mat_icon_pill(ui, "trash", "Delete keyframe at playhead", false, pal.danger, true, btn_sz).clicked() {
                            let t = self.ui.anim.selected_kf_time.unwrap_or(self.ui.anim.time);
                            if let Some(kf) = kfs.iter().find(|k| (k.time - t).abs() < 0.015) {
                                self.push_anim_undo(cr);
                                let _ = self.game.doc.remove(&[kf.kf_ref]);
                                self.ui.anim.selected_kf_time = None;
                                self.apply_live_pose(rr, cr);
                            }
                        }

                        if theme_ui::mat_icon_pill(ui, "copy", "Copy keyframe", false, pal.anim_accent, true, btn_sz).clicked() {
                            self.copy_current_keyframe(&kfs);
                        }
                        if theme_ui::mat_icon_pill(ui, "clipboard", "Paste keyframe", false, pal.anim_accent, true, btn_sz).clicked() {
                            let t = self.ui.anim.time;
                            self.paste_keyframe_at_time(rr, cr, t);
                        }
                        if theme_ui::mat_icon_pill(ui, "restore", "Reset Pose", false, pal.anim_accent, true, btn_sz).clicked() {
                            self.reset_all_joints_at_playhead(rr, cr);
                        }
                    } else {
                        ui.label("Select a Rig, Part, MeshPart, or Model and a Clip to animate.");
                    }
                });

                ui.add_space(6.0);

                // Row 3: Joint picker + Loop + Length + Scrubbable Touch Timeline with Keyframe Diamonds
                if let (Some(rr), Some(cr)) = (rig_r, clip_r) {
                    let joints = rig_joints(&self.game.doc, rr);
                    ui.horizontal(|ui| {
                        let j_lbl = self.ui.anim.selected_joint.clone().unwrap_or_else(|| "All Joints".into());
                        egui::ComboBox::from_id_salt("float_anim_joint")
                            .selected_text(j_lbl)
                            .width(130.0)
                            .show_ui(ui, |ui| {
                                for j in &joints {
                                    if ui.selectable_label(self.ui.anim.selected_joint.as_deref() == Some(j.part1_name.as_str()), &j.part1_name).clicked() {
                                        self.ui.anim.selected_joint = Some(j.part1_name.clone());
                                        self.select(vec![j.motor]);
                                    }
                                }
                            });
                        let fps = self.ui.anim.fps.max(1);
                        let frame = (self.ui.anim.time * fps as f32).round() as u32;
                        ui.monospace(format!("{:.2}s (f{frame})", self.ui.anim.time));
                        if ui.checkbox(&mut self.ui.anim.looping, "Loop").changed() {
                            self.game.doc.set_props("Toggle Loop", vec![(cr, ustr("Loop"), Variant::Bool(self.ui.anim.looping))], None);
                        }
                    });

                    // Custom touch-friendly scrub bar with keyframe diamonds
                    let avail = ui.available_width().max(180.0);
                    let (track_rect, resp) = ui.allocate_exact_size(Vec2::new(avail, 36.0), egui::Sense::click_and_drag());
                    self.game.touch.zones.direct_drag.push(track_rect.expand(4.0));
                    let painter = ui.painter_at(track_rect);
                    painter.rect_filled(track_rect, 6.0, pal.panel);
                    painter.rect_stroke(track_rect, 6.0, egui::Stroke::new(1.0, pal.border), egui::StrokeKind::Inside);

                    let pad = 10.0;
                    let inner_w = (track_rect.width() - pad * 2.0).max(1.0);
                    for kf in &kfs {
                        let kx = track_rect.min.x + pad + (kf.time / dur).clamp(0.0, 1.0) * inner_w;
                        let cy = track_rect.center().y;
                        let sel = self.ui.anim.selected_kf_time.is_some_and(|st| (st - kf.time).abs() < 0.015);
                        let col = if sel { pal.text } else { pal.anim_accent };
                        let r = 6.0;
                        painter.add(egui::Shape::convex_polygon(
                            vec![
                                Pos2::new(kx, cy - r),
                                Pos2::new(kx + r, cy),
                                Pos2::new(kx, cy + r),
                                Pos2::new(kx - r, cy),
                            ],
                            col,
                            egui::Stroke::new(1.0, pal.border),
                        ));
                    }
                    let px = track_rect.min.x + pad + (self.ui.anim.time / dur).clamp(0.0, 1.0) * inner_w;
                    painter.line_segment(
                        [Pos2::new(px, track_rect.min.y + 3.0), Pos2::new(px, track_rect.max.y - 3.0)],
                        egui::Stroke::new(2.5, Color32::from_rgb(255, 195, 70)),
                    );

                    if resp.clicked() || resp.dragged() {
                        if let Some(pos) = resp.interact_pointer_pos() {
                            let u = ((pos.x - (track_rect.min.x + pad)) / inner_w).clamp(0.0, 1.0);
                            let mut t = u * dur;
                            t = snap_time_to_fps(t, self.ui.anim.fps, self.ui.anim.snap_frames);
                            self.ui.anim.time = t;
                            self.ui.anim.selected_kf_time = kfs.iter().find(|k| (k.time - t).abs() < 0.015).map(|k| k.time);
                            self.ui.anim.playing = false;
                            self.ui.anim.last_tick = None;
                            self.apply_live_pose(rr, cr);
                        }
                    }
                }
                });
            });

        self.ui.anim.floating_moon_open = open;
    }

    fn anim_rig_combo_entries(&self, rigs: &[(Ref, String)]) -> Vec<(Ref, String)> {
        let mut entries: Vec<(Ref, String)> = Vec::with_capacity(rigs.len() + 2);
        let mut seen: HashSet<Ref> = rigs.iter().map(|(r, _)| *r).collect();
        let label_for_non_rig = |r: Ref| -> Option<String> {
            if !self.game.doc.exists(r)
                || is_rig_model(&self.game.doc, r)
                || !is_animatable_target(&self.game.doc, r)
            {
                return None;
            }
            let inst = self.game.doc.dom.get_by_ref(r)?;
            if rustudio_core::doc::is_a(inst.class.as_str(), "BasePart") {
                Some(format!("{} [Part]", inst.name))
            } else if inst.class == "Model" {
                Some(format!("{} [Model]", inst.name))
            } else {
                None
            }
        };
        if let Some(bound) = self.ui.anim.rig_ref {
            if seen.insert(bound) {
                if let Some(lbl) = label_for_non_rig(bound) {
                    entries.push((bound, lbl));
                }
            }
        }
        for &sel in &self.game.doc.selection {
            if seen.insert(sel) {
                if let Some(lbl) = label_for_non_rig(sel) {
                    entries.push((sel, lbl));
                }
            }
        }
        entries.extend(rigs.iter().cloned());
        entries
    }

    fn pose_inspector_ui(
        &mut self,
        ui: &mut egui::Ui,
        rig_r: Ref,
        clip_r: Ref,
        joints: &[RigJointInfo],
        kfs: &[KeyframeData],
    ) {
        ui.horizontal(|ui| {
            let hdr = self
                .ui
                .anim
                .selected_joint
                .as_deref()
                .map(|j| format!("Pose: {j}"))
                .unwrap_or_else(|| "Pose Inspector".to_string());
            ui.label(RichText::new(hdr).strong().size(11.5).color(anim_pal().text));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if inline_icon_btn(ui, "x", "Close Pose Inspector", anim_pal().text_dim, Vec2::splat(20.0)).clicked() {
                    self.ui.anim.pose_drawer_open = false;
                }
            });
        });

        let Some(joint_name) = self.ui.anim.selected_joint.clone() else {
            ui.label(
                RichText::new("Tap a joint in the Dope Sheet or 3D viewport to edit its pose.")
                    .small()
                    .color(anim_pal().text_dim),
            );
            return;
        };

        let is_locked = self.ui.anim.locked_joints.contains(&joint_name);
        let motor_alias = joints
            .iter()
            .find(|j| j.part1_name == joint_name)
            .map(|j| j.motor_name.clone());

        if is_locked {
            ui.horizontal(|ui| {
                ui.label(RichText::new("[LOCKED]").small().color(anim_pal().warning));
                if ui.small_button("Unlock").clicked() {
                    self.ui.anim.locked_joints.remove(&joint_name);
                }
            });
        }

        let cur_xf = evaluate_single_joint(kfs, self.ui.anim.time, &joint_name, motor_alias.as_deref());
        let mut rot = match &self.ui.anim.pose_euler_cache {
            Some((cached_joint, cached_rot)) if cached_joint == &joint_name => *cached_rot,
            _ => cur_xf.orientation_deg(),
        };
        let mut pos = cur_xf.pos;
        let mut changed = false;
        let mut any_dragging = false;

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 2.0);
            if ui
                .add_enabled(!is_locked, egui::Button::new("Reset Joint").small())
                .clicked()
            {
                rot = Vec3::ZERO;
                pos = Vec3::ZERO;
                changed = true;
                self.ui.anim.pose_euler_cache = None;
            }
            if ui.add(egui::Button::new("Reset All").small()).clicked() {
                self.reset_all_joints_at_playhead(rig_r, clip_r);
            }
        });

        ui.add_space(3.0);
        let mut slider_rects: Vec<Rect> = Vec::with_capacity(6);
        let compact_drawer = ui.available_width() < 230.0;

        let mut axis_row = |ui: &mut egui::Ui,
                            label: &str,
                            col: Color32,
                            val: &mut f32,
                            range: std::ops::RangeInclusive<f32>,
                            step: f32,
                            suffix: &str,
                            dec: usize| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                ui.label(RichText::new(label).strong().small().color(col));
                let step_w = if compact_drawer { 24.0 } else { 28.0 };
                if ui
                    .add_enabled(
                        !is_locked,
                        egui::Button::new(format!("-{step}")).min_size(Vec2::new(step_w, 20.0)),
                    )
                    .clicked()
                {
                    *val -= step;
                    changed = true;
                }
                if compact_drawer {
                    ui.spacing_mut().slider_width = (ui.available_width() - step_w - 58.0).max(46.0);
                }
                let mut sl = egui::Slider::new(val, range)
                    .clamping(egui::SliderClamping::Never)
                    .fixed_decimals(dec);
                if !suffix.is_empty() {
                    sl = sl.suffix(suffix);
                }
                let r = ui.add_enabled(!is_locked, sl);
                slider_rects.push(r.rect.expand(4.0));
                if r.dragged() {
                    any_dragging = true;
                }
                if r.changed() {
                    changed = true;
                }
                if ui
                    .add_enabled(
                        !is_locked,
                        egui::Button::new(format!("+{step}")).min_size(Vec2::new(step_w, 20.0)),
                    )
                    .clicked()
                {
                    *val += step;
                    changed = true;
                }
                if ui
                    .add_enabled(
                        !is_locked,
                        egui::Button::new(if suffix.is_empty() { "0" } else { "0°" })
                            .min_size(Vec2::new(20.0, 20.0)),
                    )
                    .on_hover_text("Reset axis to 0")
                    .clicked()
                {
                    *val = 0.0;
                    changed = true;
                }
            });
        };

        let axis_cols = anim_axis_colors(anim_pal().is_light);
        ui.label(RichText::new("Rotation (deg)").small().color(anim_pal().text_dim));
        axis_row(ui, "RX", axis_cols[0], &mut rot.x, -180.0..=180.0, 15.0, "°", 1);
        axis_row(ui, "RY", axis_cols[1], &mut rot.y, -180.0..=180.0, 15.0, "°", 1);
        axis_row(ui, "RZ", axis_cols[2], &mut rot.z, -180.0..=180.0, 15.0, "°", 1);

        ui.add_space(3.0);
        ui.label(RichText::new("Position (studs)").small().color(anim_pal().text_dim));
        axis_row(ui, "PX", axis_cols[3], &mut pos.x, -5.0..=5.0, 0.25, "", 2);
        axis_row(ui, "PY", axis_cols[4], &mut pos.y, -5.0..=5.0, 0.25, "", 2);
        axis_row(ui, "PZ", axis_cols[5], &mut pos.z, -5.0..=5.0, 0.25, "", 2);

        self.game.touch.zones.direct_drag.extend(slider_rects);

        if any_dragging {
            self.ui.anim.pose_euler_cache = Some((joint_name.clone(), rot));
        } else {
            self.ui.anim.pose_euler_cache = None;
            self.ui.anim.pose_slider_undo_pushed = false;
        }

        if changed && !is_locked {
            if !any_dragging || !self.ui.anim.pose_slider_undo_pushed {
                self.push_anim_undo(clip_r);
                if any_dragging {
                    self.ui.anim.pose_slider_undo_pushed = true;
                }
            }
            let new_xf = Xform::from_orientation_deg(pos, rot);
            let t = snap_time_to_fps(self.ui.anim.time, self.ui.anim.fps, self.ui.anim.snap_frames);
            self.write_joint_pose(clip_r, t, &joint_name, new_xf);
            self.ui.anim.selected_kf_time = Some(t);
            self.apply_live_pose(rig_r, clip_r);
        }

        ui.add_space(4.0);
        ui.separator();

        // Current Keyframe Events quick list
        let current_kf = kfs
            .iter()
            .filter(|k| (k.time - self.ui.anim.time).abs() < 0.05)
            .min_by(|a, b| {
                (a.time - self.ui.anim.time)
                    .abs()
                    .partial_cmp(&(b.time - self.ui.anim.time).abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        if let Some(part_r) = joints.iter().find(|j| j.is_part && j.part1_name == joint_name).map(|j| j.part1) {
            ui.add_space(4.0);
            ui.separator();
            self.part_properties_inspector_ui(ui, rig_r, clip_r, part_r);
        }

        ui.add_space(4.0);
        ui.label(RichText::new("Keyframe Events").small().strong().color(anim_pal().anim_event));
        let mut del_m: Option<Ref> = None;
        if let Some(kf) = current_kf {
            if kf.markers.is_empty() {
                ui.label(
                    RichText::new(format!("No events at {:.2}s", kf.time))
                        .small()
                        .color(anim_pal().text_dim),
                );
            } else {
                for m in &kf.markers {
                    ui.horizontal(|ui| {
                        let txt = if m.value.is_empty() {
                            m.name.clone()
                        } else {
                            format!("{} = \"{}\"", m.name, m.value)
                        };
                        ui.label(RichText::new(txt).small().color(anim_pal().anim_event));
                        if inline_icon_btn(ui, "x", "Delete event", anim_pal().danger, Vec2::splat(18.0)).clicked() {
                            del_m = Some(m.marker_ref);
                        }
                    });
                }
            }
        }
        if let Some(mr) = del_m {
            self.push_anim_undo(clip_r);
            self.game.doc.remove(&[mr]);
        }
    }

    // -----------------------------------------------------------------------
    // Enhanced Interactive Graph Editor (Rot X/Y/Z + Pos X/Y/Z + Easing Curves + Draggable Points)
    // -----------------------------------------------------------------------

    fn graph_editor_right_ui(
        &mut self,
        ui: &mut egui::Ui,
        rig_r: Ref,
        clip_r: Ref,
        joints: &[RigJointInfo],
        kfs: &[KeyframeData],
        duration: f32,
    ) {
        let Some(joint_name) = self.ui.anim.selected_joint.clone() else {
            ui.label(
                RichText::new("Select a joint to inspect and edit its animation curves.")
                    .color(anim_pal().text_dim),
            );
            return;
        };

        let axis_cols = anim_axis_colors(anim_pal().is_light);
        let ch_meta: [(&str, Color32, bool); 6] = [
            ("RX", axis_cols[0], true),
            ("RY", axis_cols[1], true),
            ("RZ", axis_cols[2], true),
            ("PX", axis_cols[3], false),
            ("PY", axis_cols[4], false),
            ("PZ", axis_cols[5], false),
        ];

        // Compact single-line header bar: Joint selector + channel toggles
        egui::ScrollArea::horizontal()
            .id_salt("ruanim_graph_hdr_scroll")
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
            .scroll_source(anim_scroll_source())
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(3.0, 0.0);
                    egui::ComboBox::from_id_salt("graph_joint_picker")
                        .selected_text(format!("Joint: {joint_name}"))
                        .width(126.0)
                        .show_ui(ui, |ui| {
                            for j in joints {
                                if ui
                                    .selectable_label(
                                        self.ui.anim.selected_joint.as_deref() == Some(j.part1_name.as_str()),
                                        &j.part1_name,
                                    )
                                    .clicked()
                                {
                                    self.ui.anim.selected_joint = Some(j.part1_name.clone());
                                    self.ui.anim.pose_euler_cache = None;
                                }
                            }
                        });

                    for (idx, (lbl, col, _)) in ch_meta.iter().enumerate() {
                        let on = self.ui.anim.graph_channels[idx];
                        let btn = egui::Button::new(
                            RichText::new(*lbl)
                                .small()
                                .strong()
                                .color(if on { anim_pal().text_on_accent } else { *col }),
                        )
                        .fill(if on { *col } else { anim_pal().pill_bg })
                        .stroke(Stroke::new(1.0, *col))
                        .min_size(Vec2::new(26.0, 20.0));
                        if ui.add(btn).clicked() {
                            self.ui.anim.graph_channels[idx] = !self.ui.anim.graph_channels[idx];
                        }
                    }
                });
            });

        ui.add_space(2.0);

        let zoom = self.ui.anim.timeline_zoom.clamp(0.5, 16.0);
        let pan_bar_h = if zoom > 1.005 { 16.0 } else { 0.0 };
        let avail = Vec2::new(
            ui.available_width().max(180.0),
            (ui.available_height() - pan_bar_h).max(68.0),
        );
        // Empty graph canvas uses Sense::click() ONLY so touch swipes pan horizontally when zoomed in.
        let (rect, resp) = ui.allocate_exact_size(avail, Sense::click());
        let painter = ui.painter_at(rect);
        let pal = anim_pal();

        painter.rect_filled(rect, 4.0, pal.anim_bg);
        painter.rect_stroke(rect, 4.0, Stroke::new(1.0, pal.border), egui::StrokeKind::Inside);

        let any_rot = self.ui.anim.graph_channels[0]
            || self.ui.anim.graph_channels[1]
            || self.ui.anim.graph_channels[2];
        let any_pos = self.ui.anim.graph_channels[3]
            || self.ui.anim.graph_channels[4]
            || self.ui.anim.graph_channels[5];

        let pad_l = 36.0;
        let pad_r = if any_pos && any_rot { 32.0 } else { 12.0 };
        let pad_t = 14.0;
        let pad_b = 18.0;
        let plot = Rect::from_min_max(
            Pos2::new(rect.min.x + pad_l, rect.min.y + pad_t),
            Pos2::new(rect.max.x - pad_r, rect.max.y - pad_b),
        );

        let full_plot_w = plot.width().max(1.0) * zoom.max(1.0);
        let max_pan_px = (full_plot_w - plot.width().max(1.0)).max(0.0);
        self.ui.anim.timeline_pan = self.ui.anim.timeline_pan.clamp(0.0, 1.0);
        if max_pan_px > 0.5 && self.ui.anim.graph_drag.is_none() {
            if ui.rect_contains_pointer(plot) {
                let (sd, shift) = ui.input(|i| (i.smooth_scroll_delta, i.modifiers.shift));
                if shift && sd.y.abs() > 0.05 {
                    self.ui.anim.timeline_pan =
                        apply_timeline_pan_delta(self.ui.anim.timeline_pan, sd.y, max_pan_px);
                    ui.input_mut(|i| {
                        i.smooth_scroll_delta.y = 0.0;
                    });
                    ui.ctx().request_repaint();
                } else if sd.x.abs() > 0.05 && sd.x.abs() >= sd.y.abs() * 0.85 {
                    self.ui.anim.timeline_pan =
                        apply_timeline_pan_delta(self.ui.anim.timeline_pan, sd.x, max_pan_px);
                    ui.input_mut(|i| {
                        i.smooth_scroll_delta.x = 0.0;
                    });
                    ui.ctx().request_repaint();
                }
                if !cfg!(target_os = "android") {
                    let (mid_down, prim_in_plot, pd) = ui.input(|i| {
                        let prim = i.pointer.primary_down()
                            && i.pointer.press_origin().is_some_and(|p| plot.contains(p));
                        (i.pointer.middle_down(), prim, i.pointer.delta())
                    });
                    if (mid_down || (prim_in_plot && !ui.ctx().egui_is_using_pointer())) && pd.x.abs() > 0.1 {
                        self.ui.anim.timeline_pan =
                            apply_timeline_pan_delta(self.ui.anim.timeline_pan, pd.x, max_pan_px);
                        ui.ctx().request_repaint();
                    }
                }
            }
        }
        let pan_px = self.ui.anim.timeline_pan * max_pan_px;

        let t_to_x = |t: f32| plot.min.x + (t / duration).clamp(0.0, 1.0) * full_plot_w - pan_px;
        let x_to_t = |x: f32| ((x - plot.min.x + pan_px) / full_plot_w.max(1.0)).clamp(0.0, 1.0) * duration;
        let deg_to_y = |deg: f32| {
            let norm = (deg.clamp(-180.0, 180.0) + 180.0) / 360.0;
            plot.max.y - norm * plot.height().max(1.0)
        };
        let pos_to_y = |v: f32| {
            let norm = (v.clamp(-5.0, 5.0) + 5.0) / 10.0;
            plot.max.y - norm * plot.height().max(1.0)
        };

        // Top playhead scrub strip (direct_drag only on this 14px header strip)
        let scrub_strip = Rect::from_min_max(
            Pos2::new(plot.min.x, rect.min.y),
            Pos2::new(plot.max.x, plot.min.y),
        );
        let scrub_resp = ui.interact(
            scrub_strip,
            ui.id().with("ruanim_graph_scrub_strip"),
            Sense::click_and_drag(),
        );
        self.game.touch.zones.direct_drag.push(scrub_strip);
        if scrub_resp.clicked() || scrub_resp.dragged() {
            if let Some(pos) = scrub_resp.interact_pointer_pos() {
                self.ui.anim.time = x_to_t(pos.x);
                self.ui.anim.playing = false;
                self.ui.anim.last_tick = None;
                self.apply_live_pose(rig_r, clip_r);
                ui.ctx().request_repaint();
            }
        }

        // Horizontal grid lines
        for step in [-1.0f32, -0.5, 0.0, 0.5, 1.0] {
            let y = plot.max.y - ((step + 1.0) * 0.5) * plot.height();
            let col = if step == 0.0 {
                pal.border_strong
            } else {
                pal.border_subtle
            };
            painter.line_segment(
                [Pos2::new(plot.min.x, y), Pos2::new(plot.max.x, y)],
                Stroke::new(1.0, col),
            );
            if any_rot || !any_pos {
                painter.text(
                    Pos2::new(plot.min.x - 4.0, y),
                    egui::Align2::RIGHT_CENTER,
                    format!("{:.0}°", step * 180.0),
                    FontId::proportional(9.0),
                    pal.text_dim,
                );
            } else {
                painter.text(
                    Pos2::new(plot.min.x - 4.0, y),
                    egui::Align2::RIGHT_CENTER,
                    format!("{:.1}", step * 5.0),
                    FontId::proportional(9.0),
                    pal.text_dim,
                );
            }
            if any_pos && any_rot {
                painter.text(
                    Pos2::new(plot.max.x + 4.0, y),
                    egui::Align2::LEFT_CENTER,
                    format!("{:.1}", step * 5.0),
                    FontId::proportional(9.0),
                    pal.text_muted,
                );
            }
        }

        // Vertical time grid lines
        let v_steps: usize = if zoom >= 4.0 { 16 } else if zoom >= 2.0 { 8 } else { 4 };
        for i in 0..=v_steps {
            let frac = i as f32 / v_steps as f32;
            let t_tick = frac * duration;
            let x = t_to_x(t_tick);
            if x >= plot.min.x - 2.0 && x <= plot.max.x + 2.0 {
                painter.line_segment(
                    [Pos2::new(x, plot.min.y), Pos2::new(x, plot.max.y)],
                    Stroke::new(1.0, pal.border_subtle),
                );
                let lbl = if self.ui.anim.ruler_in_frames {
                    format!("F{}", time_to_frame(t_tick, self.ui.anim.fps))
                } else {
                    format!("{t_tick:.2}s")
                };
                painter.text(
                    Pos2::new(x, plot.max.y + 2.0),
                    egui::Align2::CENTER_TOP,
                    lbl,
                    FontId::proportional(9.0),
                    pal.text_dim,
                );
            }
        }

        // Gather keyframe samples for this joint
        let motor_alias = joints
            .iter()
            .find(|j| j.part1_name == joint_name)
            .map(|j| j.motor_name.clone());

        struct GraphSample {
            kf_ref: Ref,
            pose_ref: Ref,
            time: f32,
            xf: Xform,
            vals: [f32; 6],
            easing_style: PoseEasingStyle,
            easing_dir: PoseEasingDirection,
        }

        let mut samples: Vec<GraphSample> = Vec::new();
        for kf in kfs {
            if let Some(p) = kf.lookup_name(&joint_name, motor_alias.as_deref()) {
                if p.weight > 0.0 {
                    let deg = p.xform.orientation_deg();
                    samples.push(GraphSample {
                        kf_ref: kf.kf_ref,
                        pose_ref: p.pose_ref,
                        time: kf.time,
                        xf: p.xform,
                        vals: [deg.x, deg.y, deg.z, p.xform.pos.x, p.xform.pos.y, p.xform.pos.z],
                        easing_style: p.easing_style,
                        easing_dir: p.easing_dir,
                    });
                }
            }
        }

        // Render exact easing interpolation curves & per-point interactive drag handles
        let plot_painter = ui.painter_at(plot.expand(6.0));
        let hit_r = if cfg!(target_os = "android") { 15.0 } else { 10.0 };
        let is_locked = self.ui.anim.locked_joints.contains(&joint_name);
        let outline_col = if pal.is_light { pal.border_strong } else { pal.canvas };
        let mut hit_points: Vec<(Pos2, f32)> = Vec::new();
        let mut point_interacted = false;

        for ch in 0..6 {
            if !self.ui.anim.graph_channels[ch] {
                continue;
            }
            let (_, col, is_rot) = ch_meta[ch];
            let val_to_y = |v: f32| if is_rot { deg_to_y(v) } else { pos_to_y(v) };

            if samples.len() >= 2 {
                let mut curve_pts: Vec<Pos2> = Vec::new();
                for w in samples.windows(2) {
                    let a = &w[0];
                    let b = &w[1];
                    let steps = 18usize;
                    for s in 0..=steps {
                        let u = s as f32 / steps as f32;
                        let t = a.time + (b.time - a.time) * u;
                        let eased = evaluate_easing(u, a.easing_style, a.easing_dir);
                        let v = if is_rot {
                            a.vals[ch] + (b.vals[ch] - a.vals[ch]) * eased
                        } else {
                            let interp_xf = slerp_xform(a.xf, b.xf, eased);
                            [interp_xf.pos.x, interp_xf.pos.y, interp_xf.pos.z][ch - 3]
                        };
                        curve_pts.push(Pos2::new(t_to_x(t), val_to_y(v)));
                    }
                }
                if curve_pts.len() >= 2 {
                    plot_painter.add(egui::Shape::line(curve_pts, Stroke::new(2.0, col)));
                }
            }

            // Keyframe dots + per-point direct_drag hit zones
            for (s_idx, s) in samples.iter().enumerate() {
                let is_dragged = self
                    .ui
                    .anim
                    .graph_drag
                    .as_ref()
                    .is_some_and(|d| d.kf_ref == s.kf_ref && d.channel == ch);
                let display_val = if is_dragged {
                    self.ui.anim.graph_drag.as_ref().map(|d| d.cur_val).unwrap_or(s.vals[ch])
                } else {
                    s.vals[ch]
                };
                let pt = Pos2::new(t_to_x(s.time), val_to_y(display_val));
                if pt.x < plot.min.x - 8.0 || pt.x > plot.max.x + 8.0 {
                    continue;
                }
                let r = if is_dragged { 6.0 } else { 4.5 };
                plot_painter.circle_filled(pt, r, col);
                plot_painter.circle_stroke(
                    pt,
                    r,
                    Stroke::new(if is_dragged { 1.8 } else { 1.0 }, if is_dragged { pal.text } else { outline_col }),
                );
                hit_points.push((pt, s.time));

                if s.kf_ref.is_some() {
                    let pt_rect = Rect::from_center_size(pt, Vec2::splat(hit_r * 2.0)).intersect(rect);
                    if pt_rect.is_positive() {
                        let pt_resp = ui.interact(
                            pt_rect,
                            ui.id().with(("ruanim_graph_pt", ch, s_idx, s.kf_ref)),
                            Sense::click_and_drag(),
                        );
                        self.game.touch.zones.direct_drag.push(pt_rect);
                        if pt_resp.drag_started() {
                            point_interacted = true;
                            let start_pos = ui
                                .input(|i| i.pointer.press_origin())
                                .or_else(|| pt_resp.interact_pointer_pos())
                                .unwrap_or(pt);
                            if !is_locked {
                                self.push_anim_undo(clip_r);
                                self.ui.anim.graph_drag = Some(GraphDragState {
                                    kf_ref: s.kf_ref,
                                    pose_ref: s.pose_ref,
                                    joint_name: joint_name.clone(),
                                    channel: ch,
                                    orig_time: s.time,
                                    cur_time: s.time,
                                    orig_xf: s.xf,
                                    orig_deg: s.xf.orientation_deg(),
                                    start_val: s.vals[ch],
                                    start_pointer_x: start_pos.x,
                                    start_pointer_y: start_pos.y,
                                    cur_val: s.vals[ch],
                                });
                            }
                            self.ui.anim.time = s.time;
                            self.ui.anim.selected_kf_time = Some(s.time);
                            self.ui.anim.playing = false;
                            self.ui.anim.last_tick = None;
                            self.apply_live_pose(rig_r, clip_r);
                            ui.ctx().request_repaint();
                        }
                        if pt_resp.dragged() {
                            point_interacted = true;
                            if let Some(pointer) = pt_resp.interact_pointer_pos() {
                                if let Some(mut drag) = self.ui.anim.graph_drag.clone() {
                                    let new_val = graph_drag_value(
                                        drag.start_val,
                                        drag.start_pointer_y,
                                        pointer.y,
                                        plot.height(),
                                        drag.channel < 3,
                                    );
                                    let new_t = if (pointer.x - drag.start_pointer_x).abs() > 6.0 {
                                        snap_time_to_fps(
                                            x_to_t(pointer.x),
                                            self.ui.anim.fps,
                                            self.ui.anim.snap_frames,
                                        )
                                    } else {
                                        drag.orig_time
                                    };
                                    drag.cur_val = new_val;
                                    drag.cur_time = new_t;
                                    self.game
                                        .doc
                                        .set_prop_live(drag.kf_ref, ustr("Time"), Variant::Float32(new_t));

                                    let new_xf = apply_graph_channel_value(
                                        drag.orig_xf.pos,
                                        drag.orig_deg,
                                        drag.channel,
                                        new_val,
                                    );
                                    let target_pose_ref = if drag.pose_ref.is_some() && self.game.doc.exists(drag.pose_ref) {
                                        Some(drag.pose_ref)
                                    } else {
                                        self.game
                                            .doc
                                            .dom
                                            .descendants_of(drag.kf_ref)
                                            .find(|i| {
                                                i.class == "Pose"
                                                    && read_f32_prop(&self.game.doc, i.referent(), "Weight", 1.0) > 0.0
                                                    && (i.name == drag.joint_name
                                                        || motor_alias.as_deref() == Some(i.name.as_str()))
                                            })
                                            .map(|i| i.referent())
                                    };
                                    if let Some(pr) = target_pose_ref {
                                        self.game.doc.set_prop_live(
                                            pr,
                                            ustr("CFrame"),
                                            Variant::CFrame(new_xf.to_cframe()),
                                        );
                                    }
                                    self.ui.anim.time = new_t;
                                    self.ui.anim.selected_kf_time = Some(new_t);
                                    self.ui.anim.graph_drag = Some(drag);
                                    self.apply_live_pose(rig_r, clip_r);
                                    ui.ctx().request_repaint();
                                }
                            }
                        }
                        if pt_resp.clicked() {
                            point_interacted = true;
                            self.ui.anim.time = s.time;
                            self.ui.anim.selected_kf_time = Some(s.time);
                            self.ui.anim.playing = false;
                            self.ui.anim.last_tick = None;
                            self.apply_live_pose(rig_r, clip_r);
                            ui.ctx().request_repaint();
                        }
                    }
                }
            }
        }

        // Playhead line
        let px = t_to_x(self.ui.anim.time);
        if px >= plot.min.x && px <= plot.max.x {
            painter.line_segment(
                [Pos2::new(px, rect.min.y + 2.0), Pos2::new(px, plot.max.y)],
                Stroke::new(1.8, pal.anim_playhead),
            );
        }

        // Commit graph curve drag on pointer release
        if !ui.input(|i| i.pointer.primary_down()) && self.ui.anim.graph_drag.is_some() {
            if let Some(drag) = self.ui.anim.graph_drag.take() {
                let new_xf = apply_graph_channel_value(
                    drag.orig_xf.pos,
                    drag.orig_deg,
                    drag.channel,
                    drag.cur_val,
                );
                let mut records = Vec::new();
                if (drag.cur_time - drag.orig_time).abs() > 1e-4 {
                    records.push((
                        drag.kf_ref,
                        ustr("Time"),
                        Some(Variant::Float32(drag.orig_time)),
                        Variant::Float32(drag.cur_time),
                    ));
                }
                let target_pose_ref = if drag.pose_ref.is_some() && self.game.doc.exists(drag.pose_ref) {
                    Some(drag.pose_ref)
                } else {
                    self.game
                        .doc
                        .dom
                        .descendants_of(drag.kf_ref)
                        .find(|i| {
                            i.class == "Pose"
                                && read_f32_prop(&self.game.doc, i.referent(), "Weight", 1.0) > 0.0
                                && (i.name == drag.joint_name
                                    || motor_alias.as_deref() == Some(i.name.as_str()))
                        })
                        .map(|i| i.referent())
                };
                if let Some(pr) = target_pose_ref {
                    records.push((
                        pr,
                        ustr("CFrame"),
                        Some(Variant::CFrame(drag.orig_xf.to_cframe())),
                        Variant::CFrame(new_xf.to_cframe()),
                    ));
                }
                if !records.is_empty() {
                    self.game.doc.record_props("Edit Graph Curve Key", records);
                } else {
                    self.ui.anim.undo_stack.pop();
                }
                self.apply_live_pose(rig_r, clip_r);
                ui.ctx().request_repaint();
            }
        }

        if resp.clicked() && !point_interacted {
            if let Some(pointer) = resp.interact_pointer_pos() {
                let snapped = hit_points
                    .iter()
                    .find(|(pt, _)| pt.distance(pointer) <= hit_r)
                    .map(|(_, kt)| *kt);
                let new_t = snapped.unwrap_or_else(|| x_to_t(pointer.x));
                self.ui.anim.time = new_t;
                self.ui.anim.selected_kf_time = snapped;
                self.ui.anim.playing = false;
                self.ui.anim.last_tick = None;
                self.apply_live_pose(rig_r, clip_r);
                ui.ctx().request_repaint();
            }
        }

        // Live drag value badge
        if let Some(drag) = &self.ui.anim.graph_drag {
            let (lbl, col, is_rot) = ch_meta[drag.channel];
            let unit = if is_rot { "°" } else { "" };
            let txt = format!("{lbl}: {:.1}{unit} @ {:.2}s", drag.cur_val, drag.cur_time);
            painter.text(
                Pos2::new(plot.min.x + 6.0, plot.min.y + 4.0),
                egui::Align2::LEFT_TOP,
                txt,
                FontId::proportional(11.0),
                col,
            );
        }

        // Compact horizontal pan bar when zoomed in
        if max_pan_px > 1.0 {
            ui.horizontal(|ui| {
                ui.set_min_height(15.0);
                ui.add_space(pad_l);
                ui.label(RichText::new("Pan").size(9.5).color(pal.text_dim));
                ui.spacing_mut().slider_width = (plot.width() - 36.0).max(60.0);
                let sl = ui.add(
                    egui::Slider::new(&mut self.ui.anim.timeline_pan, 0.0..=1.0)
                        .show_value(false),
                );
                self.game.touch.zones.direct_drag.push(sl.rect.expand(4.0));
            });
        }
    }

    // -----------------------------------------------------------------------
    // 2. Avatar Setup & Rig Inspector
    // -----------------------------------------------------------------------

    fn avatar_setup_panel_ui(&mut self, ui: &mut egui::Ui) {
        self.sync_anim_selection();
        let rigs = self.anim_cached_rigs();

        ui.horizontal(|ui| {
            ui.label(RichText::new("Active Rig:").strong());
            let label = self
                .ui
                .anim
                .rig_ref
                .and_then(|r| self.game.doc.dom.get_by_ref(r))
                .map(|i| i.name.clone())
                .unwrap_or_else(|| "(None)".into());
            egui::ComboBox::from_id_salt("setup_rig_combo")
                .selected_text(label)
                .show_ui(ui, |ui| {
                    for (r, name) in rigs.iter() {
                        if ui.selectable_label(self.ui.anim.rig_ref == Some(*r), name).clicked() {
                            self.ui.anim.rig_ref = Some(*r);
                        }
                    }
                });
        });

        ui.separator();

        // Publish Selected Model button (works for any selected Model or the active rig)
        let publish_target = self
            .game
            .doc
            .selection
            .first()
            .copied()
            .filter(|r| self.game.doc.exists(*r))
            .or(self.ui.anim.rig_ref);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    publish_target.is_some(),
                    egui::Button::new("Publish Selected Model to Roblox"),
                )
                .clicked()
            {
                if let Some(tr) = publish_target {
                    let name = self
                        .game
                        .doc
                        .dom
                        .get_by_ref(tr)
                        .map(|i| i.name.clone())
                        .unwrap_or_else(|| "Model".into());
                    self.open_publish_dialog("Model", vec![tr], name);
                }
            }
        });

        ui.separator();

        let Some(rig_r) = self.ui.anim.rig_ref else {
            ui.label(RichText::new("No Rig selected or found in Workspace.").color(anim_pal().text_dim));
            return;
        };

        let joints = self.anim_cached_joints(rig_r);
        let has_upper_torso = self.game.doc.find_named(rig_r, "UpperTorso").is_some();
        let has_torso = self.game.doc.find_named(rig_r, "Torso").is_some();
        let detected_type = if has_upper_torso {
            "R15"
        } else if has_torso {
            "R6"
        } else {
            "Custom"
        };

        ui.label(RichText::new(format!("Detected Rig Type: {detected_type} ({} joints)", joints.len())).strong());

        // Humanoid stats
        if let Some(hum_r) = self.game.doc.find_child(rig_r, "Humanoid") {
            ui.add_space(4.0);
            ui.label(RichText::new("Humanoid Stats").strong());
            let read_f32 = |prop: &str, def: f32| match self.game.doc.prop(hum_r, prop) {
                Some(Variant::Float32(v)) => v,
                Some(Variant::Float64(v)) => v as f32,
                _ => def,
            };
            let mut walk_speed = read_f32("WalkSpeed", 16.0);
            let mut jump_power = read_f32("JumpPower", 50.0);
            let mut hip_height = read_f32("HipHeight", 0.0);
            let mut max_health = read_f32("MaxHealth", 100.0);

            egui::Grid::new("avatar_setup_hum_grid")
                .num_columns(2)
                .spacing([8.0, 4.0])
                .show(ui, |ui| {
                    ui.label("WalkSpeed");
                    if ui.add(egui::DragValue::new(&mut walk_speed).speed(0.5).range(0.0..=200.0)).changed() {
                        self.game.doc.set_props("Edit WalkSpeed", vec![(hum_r, ustr("WalkSpeed"), Variant::Float32(walk_speed))], Some(format!("hum_ws:{hum_r:?}")));
                    }
                    ui.end_row();

                    ui.label("JumpPower");
                    if ui.add(egui::DragValue::new(&mut jump_power).speed(0.5).range(0.0..=300.0)).changed() {
                        self.game.doc.set_props("Edit JumpPower", vec![(hum_r, ustr("JumpPower"), Variant::Float32(jump_power))], Some(format!("hum_jp:{hum_r:?}")));
                    }
                    ui.end_row();

                    ui.label("HipHeight");
                    if ui.add(egui::DragValue::new(&mut hip_height).speed(0.05).range(-5.0..=20.0)).changed() {
                        self.game.doc.set_props("Edit HipHeight", vec![(hum_r, ustr("HipHeight"), Variant::Float32(hip_height))], Some(format!("hum_hh:{hum_r:?}")));
                    }
                    ui.end_row();

                    ui.label("MaxHealth");
                    if ui.add(egui::DragValue::new(&mut max_health).speed(1.0).range(1.0..=10000.0)).changed() {
                        self.game.doc.set_props("Edit MaxHealth", vec![(hum_r, ustr("MaxHealth"), Variant::Float32(max_health))], Some(format!("hum_mh:{hum_r:?}")));
                    }
                    ui.end_row();
                });
        } else {
            ui.label(RichText::new("No Humanoid child found on this rig.").color(anim_pal().warning));
        }

        ui.add_space(6.0);
        ui.label(RichText::new("Rig Joints (Motor6D / Bone)").strong());
        egui::ScrollArea::vertical().scroll_source(anim_scroll_source()).max_height(180.0).show(ui, |ui| {
            for j in joints.iter() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&j.motor_name).strong());
                    ui.label(
                        RichText::new(format!("{} -> {}", j.part0_name, j.part1_name))
                            .color(anim_pal().text_dim)
                            .small(),
                    );
                });
            }
        });
    }

    // -----------------------------------------------------------------------
    // 3. Accessory Fitter (3D Interactive Fitting + Conversion + WrapLayer)
    // -----------------------------------------------------------------------

    /// Spawns a blocky R15 preview dummy in Workspace (standing at y = 3.0)
    /// and binds it as the active rig for accessory fitting.
    fn spawn_accessory_preview_dummy(&mut self, near_xz: Option<Vec3>) -> Option<Ref> {
        let ws = self.game.doc.workspace()?;
        let humanoid = InstanceBuilder::new("Humanoid").with_name("Humanoid");
        let builder = rustudio_engine::rig::build_default(
            "AccessoryDummy",
            rustudio_engine::rig::RigType::R15,
            &rustudio_engine::rig::BodyColors::default(),
            &rustudio_engine::rig::Scales::default(),
            humanoid,
        );
        let rig_r = self.game.doc.insert(ws, builder);
        let shift = match near_xz {
            Some(p) => Vec3::new(p.x, 3.0, p.z),
            None => Vec3::new(0.0, 3.0, 0.0),
        };
        let mut updates = Vec::new();
        let parts: Vec<Ref> = self
            .game
            .doc
            .dom
            .descendants_of(rig_r)
            .filter(|i| rustudio_core::doc::is_a(&i.class, "BasePart"))
            .map(|i| i.referent())
            .collect();
        for p in parts {
            let mut xf = part_cframe(&self.game.doc, p);
            xf.pos += shift;
            updates.push((p, ustr("CFrame"), Variant::CFrame(xf.to_cframe())));
        }
        if !updates.is_empty() {
            self.game.doc.set_props("Position Preview Dummy", updates, None);
        }
        self.ui.anim.rig_ref = Some(rig_r);
        self.info("Spawned R15 AccessoryDummy rig for fitting preview.");
        Some(rig_r)
    }

    /// Resolves `(body_part_ref, Option<body_attachment_ref>)` on `rig_r` for a given slot.
    fn resolve_accessory_body_target(
        &self,
        rig_r: Ref,
        slot: &AccessorySlotSpec,
    ) -> Option<(Ref, Option<Ref>)> {
        let body_part = self
            .game
            .doc
            .find_named(rig_r, slot.r15_part)
            .or_else(|| self.game.doc.find_named(rig_r, slot.r6_part))
            .or_else(|| self.game.doc.find_named(rig_r, "Head"))?;
        let body_att = self
            .game
            .doc
            .dom
            .get_by_ref(body_part)
            .and_then(|bp| {
                bp.children().iter().copied().find(|&c| {
                    self.game.doc.dom.get_by_ref(c).is_some_and(|ci| {
                        ci.class == "Attachment" && ci.name == slot.attachment_name
                    })
                })
            });
        Some((body_part, body_att))
    }

    /// Finds `(handle_att_ref, body_part_ref, c0, c1, weld_ref)` for an attached Accessory's Handle.
    fn find_accessory_binding(
        &self,
        acc_r: Ref,
        handle_r: Ref,
    ) -> Option<(Option<Ref>, Ref, Xform, Xform, Option<Ref>)> {
        let ident = Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        };
        let handle_inst = self.game.doc.dom.get_by_ref(handle_r)?;
        let handle_kids: Vec<Ref> = handle_inst.children().to_vec();

        // Check existing AccessoryWeld first
        let weld_r = handle_kids.iter().copied().find(|&c| {
            self.game.doc.dom.get_by_ref(c).is_some_and(|i| {
                i.name == "AccessoryWeld" && rustudio_core::doc::is_a(&i.class, "JointInstance")
            })
        });
        if let Some(wr) = weld_r {
            let p0 = match self.game.doc.prop(wr, "Part0") {
                Some(Variant::Ref(r)) if r.is_some() => Some(r),
                _ => None,
            };
            let p1 = match self.game.doc.prop(wr, "Part1") {
                Some(Variant::Ref(r)) if r.is_some() => Some(r),
                _ => None,
            };
            let (body_part, c0_key, c1_key) = if p0 == Some(handle_r) {
                (p1, "C0", "C1")
            } else if p1 == Some(handle_r) {
                (p0, "C1", "C0")
            } else {
                (None, "C0", "C1")
            };
            if let Some(bp) = body_part.filter(|&r| self.game.doc.exists(r)) {
                let c0 = match self.game.doc.prop(wr, c0_key) {
                    Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                    _ => ident,
                };
                let c1 = match self.game.doc.prop(wr, c1_key) {
                    Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                    _ => ident,
                };
                // Match handle attachment by name against body part's attachments
                let handle_att = handle_kids
                    .iter()
                    .copied()
                    .find(|&a| {
                        self.game.doc.dom.get_by_ref(a).is_some_and(|ai| {
                            ai.class == "Attachment"
                                && self.game.doc.dom.get_by_ref(bp).is_some_and(|bpi| {
                                    bpi.children().iter().any(|&bc| {
                                        self.game.doc.dom.get_by_ref(bc).is_some_and(|bci| {
                                            bci.class == "Attachment" && bci.name == ai.name
                                        })
                                    })
                                })
                        })
                    })
                    .or_else(|| {
                        handle_kids.iter().copied().find(|&a| {
                            self.game.doc.class_of(a).as_deref() == Some("Attachment")
                        })
                    });
                return Some((handle_att, bp, c0, c1, Some(wr)));
            }
        }

        // Fall back to matching Attachment names between Handle and parent rig Model
        let rig_r = self
            .game
            .doc
            .dom
            .get_by_ref(acc_r)
            .map(|i| i.parent())
            .filter(|&p| {
                p.is_some() && self.game.doc.class_of(p).as_deref() == Some("Model")
            })
            .or(self.ui.anim.rig_ref)?;

        let body_parts: Vec<Ref> = self
            .game
            .doc
            .dom
            .get_by_ref(rig_r)?
            .children()
            .iter()
            .copied()
            .filter(|&c| {
                c != handle_r
                    && self
                        .game
                        .doc
                        .class_of(c)
                        .is_some_and(|cl| rustudio_core::doc::is_a(&cl, "BasePart"))
            })
            .collect();

        for &ha in &handle_kids {
            let Some(hi) = self.game.doc.dom.get_by_ref(ha) else {
                continue;
            };
            if hi.class != "Attachment" {
                continue;
            }
            let att_name = hi.name.as_str();
            for &bp in &body_parts {
                let Some(bpi) = self.game.doc.dom.get_by_ref(bp) else {
                    continue;
                };
                if let Some(&ba) = bpi.children().iter().find(|&&c| {
                    self.game
                        .doc
                        .dom
                        .get_by_ref(c)
                        .is_some_and(|ci| ci.class == "Attachment" && ci.name == att_name)
                }) {
                    let c0 = part_cframe(&self.game.doc, ha);
                    let c1 = part_cframe(&self.game.doc, ba);
                    return Some((Some(ha), bp, c0, c1, None));
                }
            }
        }
        None
    }

    /// Attaches and welds `acc_r` onto `rig_r` at the chosen `slot_idx`,
    /// creating/updating the matching `Attachment` and `AccessoryWeld`, positioning `Handle`,
    /// and selecting `Handle` with Move gizmo ready.
    fn attach_and_weld_accessory(&mut self, acc_r: Ref, rig_r: Ref, slot_idx: usize) {
        let Some(handle_r) = self.game.doc.find_named(acc_r, "Handle") else {
            return;
        };
        let slot = ACCESSORY_ATTACH_TARGETS[slot_idx.min(ACCESSORY_ATTACH_TARGETS.len() - 1)];
        let ident = Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        };

        // Ensure matching Attachment exists inside Handle
        let handle_att = self
            .game
            .doc
            .dom
            .get_by_ref(handle_r)
            .and_then(|hi| {
                hi.children().iter().copied().find(|&c| {
                    self.game.doc.dom.get_by_ref(c).is_some_and(|ci| {
                        ci.class == "Attachment" && ci.name == slot.attachment_name
                    })
                })
            })
            .unwrap_or_else(|| {
                self.game.doc.insert(
                    handle_r,
                    InstanceBuilder::new("Attachment")
                        .with_name(slot.attachment_name)
                        .with_property("CFrame", Variant::CFrame(ident.to_cframe())),
                )
            });

        // Set AccessoryType enum on Accessory
        if let Some(ty_val) =
            rustudio_core::doc::enum_item_value("AccessoryType", slot.accessory_type)
        {
            self.game.doc.set_props(
                "Set AccessoryType",
                vec![(
                    acc_r,
                    ustr("AccessoryType"),
                    Variant::Enum(Enum::from_u32(ty_val)),
                )],
                None,
            );
        }

        // Reparent Accessory into the target rig if not already a child
        let cur_parent = self.game.doc.dom.get_by_ref(acc_r).map(|i| i.parent());
        if cur_parent != Some(rig_r) {
            self.game.doc.reparent(&[acc_r], rig_r);
        }

        // Resolve target body part & body Attachment (create body Attachment if missing on custom rig)
        if let Some((body_part, existing_body_att)) =
            self.resolve_accessory_body_target(rig_r, &slot)
        {
            let body_att = existing_body_att.unwrap_or_else(|| {
                let default_off = if slot.attachment_name.contains("Hat")
                    || slot.attachment_name.contains("Hair")
                {
                    Vec3::new(0.0, 0.6, 0.0)
                } else {
                    Vec3::ZERO
                };
                self.game.doc.insert(
                    body_part,
                    InstanceBuilder::new("Attachment")
                        .with_name(slot.attachment_name)
                        .with_property(
                            "CFrame",
                            Variant::CFrame(
                                Xform {
                                    pos: default_off,
                                    rot: Mat3::IDENTITY,
                                }
                                .to_cframe(),
                            ),
                        ),
                )
            });

            let c0 = part_cframe(&self.game.doc, handle_att);
            let c1 = part_cframe(&self.game.doc, body_att);
            let body_cf = part_cframe(&self.game.doc, body_part);
            let placed = rustudio_core::math::cf_mul(
                &rustudio_core::math::cf_mul(&body_cf, &c1),
                &c0.inverse(),
            );

            // Create or update AccessoryWeld inside Handle
            let existing_weld = self.game.doc.find_named(handle_r, "AccessoryWeld");
            if let Some(wr) = existing_weld {
                self.game.doc.set_props(
                    "Attach Accessory",
                    vec![
                        (handle_r, ustr("CFrame"), Variant::CFrame(placed.to_cframe())),
                        (acc_r, ustr("AttachmentPoint"), Variant::CFrame(c0.to_cframe())),
                        (wr, ustr("Part0"), Variant::Ref(handle_r)),
                        (wr, ustr("Part1"), Variant::Ref(body_part)),
                        (wr, ustr("C0"), Variant::CFrame(c0.to_cframe())),
                        (wr, ustr("C1"), Variant::CFrame(c1.to_cframe())),
                    ],
                    None,
                );
            } else {
                self.game.doc.set_props(
                    "Attach Accessory",
                    vec![
                        (handle_r, ustr("CFrame"), Variant::CFrame(placed.to_cframe())),
                        (acc_r, ustr("AttachmentPoint"), Variant::CFrame(c0.to_cframe())),
                    ],
                    None,
                );
                self.game.doc.insert(
                    handle_r,
                    InstanceBuilder::new("Weld")
                        .with_name("AccessoryWeld")
                        .with_property("Part0", Variant::Ref(handle_r))
                        .with_property("Part1", Variant::Ref(body_part))
                        .with_property("C0", Variant::CFrame(c0.to_cframe()))
                        .with_property("C1", Variant::CFrame(c1.to_cframe())),
                );
            }
        }

        self.game.doc.selection = vec![handle_r];
        if matches!(self.tool, crate::app::Tool::None | crate::app::Tool::Select) {
            self.tool = crate::app::Tool::Move;
        }
    }

    /// One-click conversion of a selected `MeshPart` / `Part` into a proper `Accessory`
    /// with `Handle`, matching `Attachment`, and `AccessoryWeld` on the target rig
    /// (spawning an R15 preview dummy automatically if no rig is active).
    fn convert_part_to_accessory(
        &mut self,
        part_r: Ref,
        slot_idx: usize,
        clone_part: bool,
    ) -> Option<Ref> {
        let part_pos = part_cframe(&self.game.doc, part_r).pos;
        let rig_r = match self.ui.anim.rig_ref {
            Some(r) if self.game.doc.exists(r) => r,
            _ => self.spawn_accessory_preview_dummy(Some(part_pos))?,
        };
        let slot = ACCESSORY_ATTACH_TARGETS[slot_idx.min(ACCESSORY_ATTACH_TARGETS.len() - 1)];
        let orig_name = self
            .game
            .doc
            .dom
            .get_by_ref(part_r)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "Accessory".into());
        let acc_name = if matches!(orig_name.as_str(), "Part" | "MeshPart" | "Handle") {
            format!("{}Accessory", slot.accessory_type)
        } else {
            orig_name
        };

        let mut acc_builder = InstanceBuilder::new("Accessory").with_name(acc_name.clone());
        if let Some(ty_val) =
            rustudio_core::doc::enum_item_value("AccessoryType", slot.accessory_type)
        {
            acc_builder =
                acc_builder.with_property("AccessoryType", Variant::Enum(Enum::from_u32(ty_val)));
        }
        let acc_r = self.game.doc.insert(rig_r, acc_builder);

        let handle_r = if clone_part {
            let dupes = self.game.doc.duplicate(&[part_r]);
            let Some(&cloned) = dupes.first() else {
                return Some(acc_r);
            };
            self.game.doc.reparent(&[cloned], acc_r);
            cloned
        } else {
            self.game.doc.reparent(&[part_r], acc_r);
            part_r
        };

        self.game.doc.rename(handle_r, "Handle");
        self.game.doc.set_props(
            "Prepare Accessory Handle",
            vec![
                (handle_r, ustr("CanCollide"), Variant::Bool(false)),
                (handle_r, ustr("Anchored"), Variant::Bool(false)),
            ],
            None,
        );

        self.attach_and_weld_accessory(acc_r, rig_r, slot_idx);
        self.info(format!(
            "Converted '{acc_name}' to Accessory ({}) and attached to rig.",
            slot.attachment_name
        ));
        Some(acc_r)
    }

    /// Called by the 3D viewport when a Handle is moved/rotated/scaled with 3D gizmos
    /// so `Attachment.CFrame`, `AccessoryWeld.C0`, and `Accessory.AttachmentPoint` stay live-synced.
    pub(crate) fn sync_accessory_from_handle_live(&mut self, moved_parts: &[Ref]) {
        for &hr in moved_parts {
            let Some((acc_r, is_handle)) = self.game.doc.dom.get_by_ref(hr).map(|hi| {
                let parent = hi.parent();
                let is_acc = parent.is_some()
                    && self.game.doc.class_of(parent).as_deref() == Some("Accessory");
                (parent, is_acc && hi.name == "Handle")
            }) else {
                continue;
            };
            if !is_handle {
                continue;
            }
            let Some((handle_att, body_part, _old_c0, c1, weld_r)) =
                self.find_accessory_binding(acc_r, hr)
            else {
                continue;
            };
            let handle_cf = part_cframe(&self.game.doc, hr);
            let body_cf = part_cframe(&self.game.doc, body_part);
            let att_world = rustudio_core::math::cf_mul(&body_cf, &c1);
            let new_c0 = rustudio_core::math::cf_mul(
                &rustudio_core::math::cf_inv(&handle_cf),
                &att_world,
            );
            let new_c0_val = Variant::CFrame(new_c0.to_cframe());

            if let Some(ha) = handle_att {
                self.game
                    .doc
                    .set_prop_live(ha, ustr("CFrame"), new_c0_val.clone());
            }
            self.game
                .doc
                .set_prop_live(acc_r, ustr("AttachmentPoint"), new_c0_val.clone());
            if let Some(wr) = weld_r {
                let p0 = match self.game.doc.prop(wr, "Part0") {
                    Some(Variant::Ref(r)) => Some(r),
                    _ => None,
                };
                let key = if p0 == Some(hr) { ustr("C0") } else { ustr("C1") };
                self.game.doc.set_prop_live(wr, key, new_c0_val);
            }
        }
    }

    /// Called by the 3D viewport when an Accessory Handle's `Attachment` is dragged directly
    /// with 3D Move/Rotate gizmos so `Handle.CFrame`, `AccessoryWeld`, and `AttachmentPoint` update live.
    pub(crate) fn sync_accessory_from_attachment_live(&mut self, att_r: Ref) {
        let Some(handle_r) = self
            .game
            .doc
            .dom
            .get_by_ref(att_r)
            .map(|i| i.parent())
            .filter(|&p| p.is_some())
        else {
            return;
        };
        let Some((acc_r, is_handle)) = self.game.doc.dom.get_by_ref(handle_r).map(|hi| {
            let parent = hi.parent();
            let is_acc = parent.is_some()
                && self.game.doc.class_of(parent).as_deref() == Some("Accessory");
            (parent, is_acc && hi.name == "Handle")
        }) else {
            return;
        };
        if !is_handle {
            return;
        }
        let Some((_ha, body_part, _old_c0, c1, weld_r)) =
            self.find_accessory_binding(acc_r, handle_r)
        else {
            return;
        };
        let new_c0 = part_cframe(&self.game.doc, att_r);
        let body_cf = part_cframe(&self.game.doc, body_part);
        let placed = rustudio_core::math::cf_mul(
            &rustudio_core::math::cf_mul(&body_cf, &c1),
            &new_c0.inverse(),
        );
        self.game
            .doc
            .set_prop_live(handle_r, ustr("CFrame"), Variant::CFrame(placed.to_cframe()));
        self.game
            .doc
            .set_prop_live(acc_r, ustr("AttachmentPoint"), Variant::CFrame(new_c0.to_cframe()));
        if let Some(wr) = weld_r {
            let p0 = match self.game.doc.prop(wr, "Part0") {
                Some(Variant::Ref(r)) => Some(r),
                _ => None,
            };
            let key = if p0 == Some(handle_r) { ustr("C0") } else { ustr("C1") };
            self.game
                .doc
                .set_prop_live(wr, key, Variant::CFrame(new_c0.to_cframe()));
        }
    }

    /// World position and name of the active Accessory's attachment point for 3D viewport overlay.
    pub(crate) fn active_accessory_attachment_world_pos(&self) -> Option<(Vec3, String)> {
        let acc_r = self
            .game
            .doc
            .selection
            .iter()
            .copied()
            .find_map(|sel| {
                let mut cur = sel;
                while cur.is_some() {
                    if self.game.doc.class_of(cur).as_deref() == Some("Accessory") {
                        return Some(cur);
                    }
                    cur = self
                        .game
                        .doc
                        .dom
                        .get_by_ref(cur)
                        .map(|i| i.parent())
                        .unwrap_or(Ref::none());
                }
                None
            })?;
        let handle_r = self.game.doc.find_named(acc_r, "Handle")?;
        let handle_cf = part_cframe(&self.game.doc, handle_r);
        let handle_att = self.game.doc.dom.get_by_ref(handle_r).and_then(|hi| {
            hi.children()
                .iter()
                .copied()
                .find(|&c| self.game.doc.class_of(c).as_deref() == Some("Attachment"))
        });
        let (local_cf, label) = if let Some(att_r) = handle_att {
            let name = self
                .game
                .doc
                .dom
                .get_by_ref(att_r)
                .map(|i| i.name.clone())
                .unwrap_or_else(|| "Attachment".into());
            (part_cframe(&self.game.doc, att_r), name)
        } else {
            let ap = match self.game.doc.prop(acc_r, "AttachmentPoint") {
                Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                _ => Xform {
                    pos: Vec3::ZERO,
                    rot: Mat3::IDENTITY,
                },
            };
            (ap, "AttachmentPoint".into())
        };
        let world = rustudio_core::math::cf_mul(&handle_cf, &local_cf);
        Some((world.pos, label))
    }

    fn accessory_fitter_panel_ui(&mut self, ui: &mut egui::Ui) {
        self.sync_anim_selection();

        egui::ScrollArea::vertical()
            .scroll_source(anim_scroll_source())
            .show(ui, |ui| {
                // --- 1. Target Rig Bar ---
                let rig_name = self
                    .ui
                    .anim
                    .rig_ref
                    .and_then(|r| self.game.doc.dom.get_by_ref(r))
                    .map(|i| i.name.clone());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Target Rig:").strong());
                    ui.label(
                        RichText::new(rig_name.as_deref().unwrap_or("None (auto-spawns R15)"))
                            .color(if rig_name.is_some() {
                                anim_pal().accent
                            } else {
                                anim_pal().text_dim
                            }),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("+ R15 Dummy").clicked() {
                            let near = self
                                .game
                                .doc
                                .selection
                                .first()
                                .copied()
                                .filter(|&r| {
                                    self.game
                                        .doc
                                        .class_of(r)
                                        .is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart"))
                                })
                                .map(|r| part_cframe(&self.game.doc, r).pos + Vec3::new(3.0, 0.0, 0.0));
                            self.spawn_accessory_preview_dummy(near);
                        }
                    });
                });

                // --- 2. Slot Selector ---
                let slot_idx = self
                    .ui
                    .anim
                    .accessory_target_part
                    .min(ACCESSORY_ATTACH_TARGETS.len() - 1);
                self.ui.anim.accessory_target_part = slot_idx;
                ui.horizontal(|ui| {
                    ui.label("Slot:");
                    egui::ComboBox::from_id_salt("acc_attach_combo")
                        .width(235.0)
                        .selected_text(ACCESSORY_ATTACH_TARGETS[slot_idx].label)
                        .show_ui(ui, |ui| {
                            for (idx, spec) in ACCESSORY_ATTACH_TARGETS.iter().enumerate() {
                                ui.selectable_value(
                                    &mut self.ui.anim.accessory_target_part,
                                    idx,
                                    spec.label,
                                );
                            }
                        });
                });

                // --- 3. One-Click MeshPart / Part -> Accessory Conversion ---
                let convertible_part = self.game.doc.selection.iter().copied().find(|&sel| {
                    let is_bp = self
                        .game
                        .doc
                        .class_of(sel)
                        .is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart"));
                    if !is_bp {
                        return false;
                    }
                    // Exclude parts already inside an Accessory or direct limbs of the active rig
                    let mut cur = sel;
                    while cur.is_some() {
                        if self.game.doc.class_of(cur).as_deref() == Some("Accessory") {
                            return false;
                        }
                        if Some(cur) == self.ui.anim.rig_ref {
                            return false;
                        }
                        cur = self
                            .game
                            .doc
                            .dom
                            .get_by_ref(cur)
                            .map(|i| i.parent())
                            .unwrap_or(Ref::none());
                    }
                    true
                });

                if let Some(part_r) = convertible_part {
                    let part_name = self
                        .game
                        .doc
                        .dom
                        .get_by_ref(part_r)
                        .map(|i| i.name.clone())
                        .unwrap_or_else(|| "Part".into());
                    let part_class = self
                        .game
                        .doc
                        .class_of(part_r)
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "Part".into());
                    ui.separator();
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.label(
                            RichText::new(format!(
                                "Convert {part_class} '{part_name}' to Accessory"
                            ))
                            .strong(),
                        );
                        ui.checkbox(
                            &mut self.ui.anim.accessory_clone_on_convert,
                            "Clone part (keep original in Workspace)",
                        );
                        if ui
                            .button(format!(
                                "Convert & Fit to {}",
                                ACCESSORY_ATTACH_TARGETS[self.ui.anim.accessory_target_part]
                                    .attachment_name
                            ))
                            .clicked()
                        {
                            let idx = self.ui.anim.accessory_target_part;
                            let clone_it = self.ui.anim.accessory_clone_on_convert;
                            self.convert_part_to_accessory(part_r, idx, clone_it);
                        }
                    });
                }

                // --- 4. Find Active Accessory ---
                let selected_acc = self
                    .game
                    .doc
                    .selection
                    .iter()
                    .copied()
                    .find_map(|sel| {
                        let mut cur = sel;
                        while cur.is_some() {
                            if self.game.doc.class_of(cur).as_deref() == Some("Accessory") {
                                return Some(cur);
                            }
                            cur = self
                                .game
                                .doc
                                .dom
                                .get_by_ref(cur)
                                .map(|i| i.parent())
                                .unwrap_or(Ref::none());
                        }
                        None
                    })
                    .or_else(|| {
                        let ws = self.game.doc.workspace()?;
                        self.game
                            .doc
                            .dom
                            .descendants_of(ws)
                            .find(|i| i.class == "Accessory")
                            .map(|i| i.referent())
                    });

                let Some(acc_r) = selected_acc else {
                    ui.separator();
                    ui.label(
                        RichText::new(
                            "Select a MeshPart/Part above to convert it into an Accessory, or select an existing Accessory to fit it.",
                        )
                        .color(anim_pal().text_dim),
                    );
                    return;
                };

                let acc_name = self
                    .game
                    .doc
                    .dom
                    .get_by_ref(acc_r)
                    .map(|i| i.name.clone())
                    .unwrap_or_else(|| "Accessory".into());
                let handle_r = self.game.doc.find_named(acc_r, "Handle");

                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("Accessory: {acc_name}")).strong());
                    ui.label(
                        RichText::new(if handle_r.is_some() {
                            "[Handle OK]"
                        } else {
                            "[Missing Handle]"
                        })
                        .color(if handle_r.is_some() {
                            anim_pal().accent
                        } else {
                            anim_pal().warning
                        })
                        .small(),
                    );
                });

                // Attach / Re-Weld to active rig (or spawn dummy)
                if ui
                    .add_enabled(
                        handle_r.is_some(),
                        egui::Button::new("Attach & Weld to Rig"),
                    )
                    .clicked()
                {
                    let idx = self.ui.anim.accessory_target_part;
                    let rig_r = match self.ui.anim.rig_ref {
                        Some(r) if self.game.doc.exists(r) => Some(r),
                        _ => self.spawn_accessory_preview_dummy(None),
                    };
                    if let Some(rig_r) = rig_r {
                        self.attach_and_weld_accessory(acc_r, rig_r, idx);
                        let att = ACCESSORY_ATTACH_TARGETS[idx].attachment_name;
                        self.info(format!("Attached & welded '{acc_name}' ({att})."));
                    }
                }

                // --- 5. Live 3D Viewport Gizmo Integration ---
                let binding = handle_r.and_then(|hr| self.find_accessory_binding(acc_r, hr));
                let handle_att = binding.as_ref().and_then(|b| b.0).or_else(|| {
                    handle_r.and_then(|hr| {
                        self.game.doc.dom.get_by_ref(hr).and_then(|hi| {
                            hi.children().iter().copied().find(|&c| {
                                self.game.doc.class_of(c).as_deref() == Some("Attachment")
                            })
                        })
                    })
                });

                if let Some(hr) = handle_r {
                    ui.separator();
                    ui.label(RichText::new("3D Viewport Gizmo Target").strong());
                    ui.horizontal(|ui| {
                        let handle_sel = self.game.doc.selection == vec![hr];
                        if ui.selectable_label(handle_sel, "Select Handle").clicked() {
                            self.game.doc.selection = vec![hr];
                            if matches!(
                                self.tool,
                                crate::app::Tool::None | crate::app::Tool::Select
                            ) {
                                self.tool = crate::app::Tool::Move;
                            }
                        }
                        if let Some(att_r) = handle_att {
                            let att_sel = self.game.doc.selection == vec![att_r];
                            if ui.selectable_label(att_sel, "Select Attachment").clicked() {
                                self.game.doc.selection = vec![att_r];
                                if !matches!(
                                    self.tool,
                                    crate::app::Tool::Move | crate::app::Tool::Rotate
                                ) {
                                    self.tool = crate::app::Tool::Move;
                                }
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Gizmo:");
                        for (lbl, t) in [
                            ("Move", crate::app::Tool::Move),
                            ("Rotate", crate::app::Tool::Rotate),
                            ("Scale", crate::app::Tool::Scale),
                        ] {
                            if ui.selectable_label(self.tool == t, lbl).clicked() {
                                self.tool = t;
                                if t == crate::app::Tool::Scale
                                    && self.game.doc.selection != vec![hr]
                                {
                                    self.game.doc.selection = vec![hr];
                                }
                            }
                        }
                    });
                }

                // --- 6. Live Offset, Rotation & Handle Size Sliders ---
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Attachment Offset & Handle Scale").strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Reset Offset").clicked() {
                            let ident_cf = Variant::CFrame(
                                Xform {
                                    pos: Vec3::ZERO,
                                    rot: Mat3::IDENTITY,
                                }
                                .to_cframe(),
                            );
                            let mut changes =
                                vec![(acc_r, ustr("AttachmentPoint"), ident_cf.clone())];
                            if let Some(att_r) = handle_att {
                                changes.push((att_r, ustr("CFrame"), ident_cf.clone()));
                            }
                            if let Some((_, bp, _, c1, weld_r)) = binding {
                                if let Some(wr) = weld_r {
                                    changes.push((wr, ustr("C0"), ident_cf));
                                }
                                if let Some(hr) = handle_r {
                                    let placed = rustudio_core::math::cf_mul(
                                        &part_cframe(&self.game.doc, bp),
                                        &c1,
                                    );
                                    changes.push((
                                        hr,
                                        ustr("CFrame"),
                                        Variant::CFrame(placed.to_cframe()),
                                    ));
                                }
                            }
                            self.game.doc.set_props("Reset Accessory Offset", changes, None);
                        }
                    });
                });

                let ap = if let Some(att_r) = handle_att {
                    part_cframe(&self.game.doc, att_r)
                } else {
                    match self.game.doc.prop(acc_r, "AttachmentPoint") {
                        Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                        _ => Xform {
                            pos: Vec3::ZERO,
                            rot: Mat3::IDENTITY,
                        },
                    }
                };
                let mut pos = ap.pos;
                let mut rot_deg = ap.orientation_deg();
                let mut changed_cf = false;

                egui::Grid::new("acc_fit_grid")
                    .num_columns(2)
                    .spacing([8.0, 4.0])
                    .show(ui, |ui| {
                        ui.label("Offset X");
                        changed_cf |= ui
                            .add(egui::Slider::new(&mut pos.x, -4.0..=4.0).fixed_decimals(2))
                            .changed();
                        ui.end_row();
                        ui.label("Offset Y");
                        changed_cf |= ui
                            .add(egui::Slider::new(&mut pos.y, -4.0..=4.0).fixed_decimals(2))
                            .changed();
                        ui.end_row();
                        ui.label("Offset Z");
                        changed_cf |= ui
                            .add(egui::Slider::new(&mut pos.z, -4.0..=4.0).fixed_decimals(2))
                            .changed();
                        ui.end_row();

                        ui.label("Rot X (°)");
                        changed_cf |= ui
                            .add(egui::Slider::new(&mut rot_deg.x, -180.0..=180.0).fixed_decimals(1))
                            .changed();
                        ui.end_row();
                        ui.label("Rot Y (°)");
                        changed_cf |= ui
                            .add(egui::Slider::new(&mut rot_deg.y, -180.0..=180.0).fixed_decimals(1))
                            .changed();
                        ui.end_row();
                        ui.label("Rot Z (°)");
                        changed_cf |= ui
                            .add(egui::Slider::new(&mut rot_deg.z, -180.0..=180.0).fixed_decimals(1))
                            .changed();
                        ui.end_row();
                    });

                if changed_cf {
                    let new_c0 = Xform::from_orientation_deg(pos, rot_deg);
                    let new_c0_val = Variant::CFrame(new_c0.to_cframe());
                    let mut changes = vec![(acc_r, ustr("AttachmentPoint"), new_c0_val.clone())];
                    if let Some(att_r) = handle_att {
                        changes.push((att_r, ustr("CFrame"), new_c0_val.clone()));
                    }
                    if let Some((_, bp, _, c1, weld_r)) = binding {
                        if let Some(wr) = weld_r {
                            let p0 = match self.game.doc.prop(wr, "Part0") {
                                Some(Variant::Ref(r)) => Some(r),
                                _ => None,
                            };
                            let key = if p0 == handle_r { ustr("C0") } else { ustr("C1") };
                            changes.push((wr, key, new_c0_val));
                        }
                        if let Some(hr) = handle_r {
                            let body_cf = part_cframe(&self.game.doc, bp);
                            let placed = rustudio_core::math::cf_mul(
                                &rustudio_core::math::cf_mul(&body_cf, &c1),
                                &new_c0.inverse(),
                            );
                            changes.push((hr, ustr("CFrame"), Variant::CFrame(placed.to_cframe())));
                        }
                    }
                    self.game.doc.set_props(
                        "Edit Accessory Offset",
                        changes,
                        Some(format!("acc_ap:{acc_r:?}")),
                    );
                }

                // Live Handle.Size sliders (synced with 3D Scale gizmo)
                if let Some(hr) = handle_r {
                    let mut sz = part_size(&self.game.doc, hr);
                    let mut changed_sz = false;
                    egui::Grid::new("acc_size_grid")
                        .num_columns(2)
                        .spacing([8.0, 4.0])
                        .show(ui, |ui| {
                            ui.label("Size X");
                            changed_sz |= ui
                                .add(egui::Slider::new(&mut sz.x, 0.05..=10.0).fixed_decimals(2))
                                .changed();
                            ui.end_row();
                            ui.label("Size Y");
                            changed_sz |= ui
                                .add(egui::Slider::new(&mut sz.y, 0.05..=10.0).fixed_decimals(2))
                                .changed();
                            ui.end_row();
                            ui.label("Size Z");
                            changed_sz |= ui
                                .add(egui::Slider::new(&mut sz.z, 0.05..=10.0).fixed_decimals(2))
                                .changed();
                            ui.end_row();
                        });
                    if changed_sz {
                        self.game.doc.set_props(
                            "Resize Accessory Handle",
                            vec![(
                                hr,
                                ustr("Size"),
                                Variant::Vector3(rustudio_core::math::rv3(sz)),
                            )],
                            Some(format!("acc_sz:{hr:?}")),
                        );
                    }
                }

                // --- 7. Live WrapLayer / Layered Clothing Support ---
                if let Some(hr) = handle_r {
                    ui.separator();
                    ui.label(RichText::new("Layered Clothing (WrapLayer)").strong());
                    let wrap_r = self.game.doc.dom.get_by_ref(hr).and_then(|hi| {
                        hi.children()
                            .iter()
                            .copied()
                            .find(|&c| self.game.doc.class_of(c).as_deref() == Some("WrapLayer"))
                    });

                    if let Some(wr) = wrap_r {
                        let mut enabled = !matches!(
                            self.game.doc.prop(wr, "Enabled"),
                            Some(Variant::Bool(false))
                        );
                        ui.horizontal(|ui| {
                            if ui.checkbox(&mut enabled, "Layered Clothing Enabled").changed() {
                                self.game.doc.set_props(
                                    "Toggle WrapLayer",
                                    vec![(wr, ustr("Enabled"), Variant::Bool(enabled))],
                                    None,
                                );
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.small_button("Remove").clicked() {
                                        self.game.doc.remove(&[wr]);
                                    }
                                },
                            );
                        });

                        let mut order = match self.game.doc.prop(wr, "Order") {
                            Some(Variant::Int32(v)) => v,
                            Some(Variant::Int64(v)) => v as i32,
                            _ => 1,
                        };
                        let mut puff = match self.game.doc.prop(wr, "Puffiness") {
                            Some(Variant::Float32(v)) => v,
                            _ => 1.0,
                        };
                        let mut bind_xf = match self.game.doc.prop(wr, "BindOffset") {
                            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                            _ => Xform {
                                pos: Vec3::ZERO,
                                rot: Mat3::IDENTITY,
                            },
                        };
                        let mut cage_xf = match self.game.doc.prop(wr, "CageOrigin") {
                            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
                            _ => Xform {
                                pos: Vec3::ZERO,
                                rot: Mat3::IDENTITY,
                            },
                        };

                        let mut changed_bind = false;
                        let mut changed_cage = false;

                        egui::Grid::new("acc_wrap_grid")
                            .num_columns(2)
                            .spacing([8.0, 4.0])
                            .show(ui, |ui| {
                                ui.label("Order");
                                if ui
                                    .add(egui::DragValue::new(&mut order).range(0..=100))
                                    .changed()
                                {
                                    self.game.doc.set_props(
                                        "Edit WrapLayer Order",
                                        vec![(wr, ustr("Order"), Variant::Int32(order))],
                                        Some(format!("acc_wrap_ord:{wr:?}")),
                                    );
                                }
                                ui.end_row();

                                ui.label("Puffiness");
                                if ui
                                    .add(
                                        egui::Slider::new(&mut puff, -1.0..=2.0)
                                            .fixed_decimals(2),
                                    )
                                    .changed()
                                {
                                    self.game.doc.set_props(
                                        "Edit WrapLayer Puffiness",
                                        vec![(wr, ustr("Puffiness"), Variant::Float32(puff))],
                                        Some(format!("acc_wrap_puff:{wr:?}")),
                                    );
                                }
                                ui.end_row();

                                ui.label("BindOffset X");
                                changed_bind |= ui
                                    .add(
                                        egui::Slider::new(&mut bind_xf.pos.x, -4.0..=4.0)
                                            .fixed_decimals(2),
                                    )
                                    .changed();
                                ui.end_row();
                                ui.label("BindOffset Y");
                                changed_bind |= ui
                                    .add(
                                        egui::Slider::new(&mut bind_xf.pos.y, -4.0..=4.0)
                                            .fixed_decimals(2),
                                    )
                                    .changed();
                                ui.end_row();
                                ui.label("BindOffset Z");
                                changed_bind |= ui
                                    .add(
                                        egui::Slider::new(&mut bind_xf.pos.z, -4.0..=4.0)
                                            .fixed_decimals(2),
                                    )
                                    .changed();
                                ui.end_row();

                                ui.label("CageOrigin X");
                                changed_cage |= ui
                                    .add(
                                        egui::Slider::new(&mut cage_xf.pos.x, -4.0..=4.0)
                                            .fixed_decimals(2),
                                    )
                                    .changed();
                                ui.end_row();
                                ui.label("CageOrigin Y");
                                changed_cage |= ui
                                    .add(
                                        egui::Slider::new(&mut cage_xf.pos.y, -4.0..=4.0)
                                            .fixed_decimals(2),
                                    )
                                    .changed();
                                ui.end_row();
                                ui.label("CageOrigin Z");
                                changed_cage |= ui
                                    .add(
                                        egui::Slider::new(&mut cage_xf.pos.z, -4.0..=4.0)
                                            .fixed_decimals(2),
                                    )
                                    .changed();
                                ui.end_row();
                            });

                        if changed_bind {
                            self.game.doc.set_props(
                                "Edit WrapLayer BindOffset",
                                vec![(
                                    wr,
                                    ustr("BindOffset"),
                                    Variant::CFrame(bind_xf.to_cframe()),
                                )],
                                Some(format!("acc_wrap_bind:{wr:?}")),
                            );
                        }
                        if changed_cage {
                            self.game.doc.set_props(
                                "Edit WrapLayer CageOrigin",
                                vec![(
                                    wr,
                                    ustr("CageOrigin"),
                                    Variant::CFrame(cage_xf.to_cframe()),
                                )],
                                Some(format!("acc_wrap_cage:{wr:?}")),
                            );
                        }
                    } else if ui.button("+ Add WrapLayer (Layered Clothing)").clicked() {
                        let ident = Xform {
                            pos: Vec3::ZERO,
                            rot: Mat3::IDENTITY,
                        };
                        self.game.doc.insert(
                            hr,
                            InstanceBuilder::new("WrapLayer")
                                .with_name("WrapLayer")
                                .with_property("Enabled", Variant::Bool(true))
                                .with_property("Order", Variant::Int32(1))
                                .with_property("Puffiness", Variant::Float32(1.0))
                                .with_property("BindOffset", Variant::CFrame(ident.to_cframe()))
                                .with_property("CageOrigin", Variant::CFrame(ident.to_cframe())),
                        );
                        self.info(format!("Added WrapLayer to '{acc_name}' Handle."));
                    }
                }
            });
    }

    // -----------------------------------------------------------------------
    // 4. Layered Clothing / Wrap Inspector
    // -----------------------------------------------------------------------

    fn adaptive_wrap_panel_ui(&mut self, ui: &mut egui::Ui) {
        self.sync_anim_selection();
        let root_r = self.ui.anim.rig_ref.or_else(|| self.game.doc.workspace());

        let Some(root_r) = root_r else {
            ui.label(RichText::new("No Rig or Workspace available.").color(anim_pal().text_dim));
            return;
        };

        let root_name = self
            .game
            .doc
            .dom
            .get_by_ref(root_r)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "Workspace".into());
        ui.label(RichText::new(format!("Inspecting WrapLayer & WrapTarget in: {root_name}")).strong());
        ui.separator();

        let wraps: Vec<(Ref, String, String, String)> = self
            .game
            .doc
            .dom
            .descendants_of(root_r)
            .filter(|i| matches!(i.class.as_str(), "WrapLayer" | "WrapTarget"))
            .map(|i| {
                let parent_name = self
                    .game
                    .doc
                    .dom
                    .get_by_ref(i.parent())
                    .map(|p| p.name.clone())
                    .unwrap_or_default();
                (i.referent(), i.name.clone(), i.class.to_string(), parent_name)
            })
            .collect();

        if wraps.is_empty() {
            ui.label(
                RichText::new("No WrapLayer or WrapTarget instances found on the selected rig.")
                    .color(anim_pal().text_dim),
            );
            return;
        }

        egui::ScrollArea::vertical().scroll_source(anim_scroll_source()).show(ui, |ui| {
            for (wr, name, class, parent_name) in wraps {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&name).strong());
                        ui.label(RichText::new(format!("[{class}]")).color(anim_pal().accent).small());
                        ui.label(RichText::new(format!("on {parent_name}")).color(anim_pal().text_dim).small());
                    });
                    if class == "WrapLayer" {
                        let mut order = match self.game.doc.prop(wr, "Order") {
                            Some(Variant::Int32(v)) => v,
                            _ => 1,
                        };
                        let mut puff = match self.game.doc.prop(wr, "Puffiness") {
                            Some(Variant::Float32(v)) => v,
                            _ => 1.0,
                        };
                        ui.horizontal(|ui| {
                            ui.label("Order:");
                            if ui.add(egui::DragValue::new(&mut order).range(0..=100)).changed() {
                                self.game.doc.set_props("Edit WrapLayer Order", vec![(wr, ustr("Order"), Variant::Int32(order))], Some(format!("wrap_ord:{wr:?}")));
                            }
                            ui.label("Puffiness:");
                            if ui.add(egui::Slider::new(&mut puff, 0.0..=2.0).fixed_decimals(2)).changed() {
                                self.game.doc.set_props("Edit WrapLayer Puffiness", vec![(wr, ustr("Puffiness"), Variant::Float32(puff))], Some(format!("wrap_puff:{wr:?}")));
                            }
                        });
                    } else if class == "WrapTarget" {
                        let mut stiffness = match self.game.doc.prop(wr, "Stiffness") {
                            Some(Variant::Float32(v)) => v,
                            _ => 0.0,
                        };
                        ui.horizontal(|ui| {
                            ui.label("Stiffness:");
                            if ui.add(egui::Slider::new(&mut stiffness, 0.0..=1.0).fixed_decimals(2)).changed() {
                                self.game.doc.set_props("Edit WrapTarget Stiffness", vec![(wr, ustr("Stiffness"), Variant::Float32(stiffness))], Some(format!("wrap_stiff:{wr:?}")));
                            }
                        });
                    }
                });
            }
        });
    }

    // -----------------------------------------------------------------------
    // 5. UGC Validation Panel
    // -----------------------------------------------------------------------

    fn run_ugc_validation(&mut self) {
        let target = self
            .game
            .doc
            .selection
            .first()
            .copied()
            .filter(|r| self.game.doc.exists(*r))
            .or(self.ui.anim.rig_ref);

        self.ui.anim.ugc_last_target = target;
        self.ui.anim.ugc_results.clear();

        let Some(tr) = target else {
            self.ui.anim.ugc_results.push(UgcCheckResult {
                label: "Selection".into(),
                detail: "No Model or Accessory selected.".into(),
                level: CheckLevel::Fail,
            });
            return;
        };

        let Some(inst) = self.game.doc.dom.get_by_ref(tr) else {
            return;
        };
        let class = inst.class.to_string();
        let is_acc = class == "Accessory";
        let is_model = class == "Model";

        // 1. Class check
        self.ui.anim.ugc_results.push(UgcCheckResult {
            label: "Root Class".into(),
            detail: format!("Selected '{}' ({class})", inst.name),
            level: if is_acc || is_model {
                CheckLevel::Pass
            } else {
                CheckLevel::Warn
            },
        });

        // Gather descendants
        let mut part_count = 0usize;
        let mut mesh_count = 0usize;
        let mut attachment_count = 0usize;
        let mut script_count = 0usize;
        let mut min_pt = Vec3::splat(f32::INFINITY);
        let mut max_pt = Vec3::splat(f32::NEG_INFINITY);

        for d in self.game.doc.dom.descendants_of(tr) {
            let c = d.class.as_str();
            if rustudio_core::doc::is_a(c, "BasePart") {
                part_count += 1;
                let xf = part_cframe(&self.game.doc, d.referent());
                let sz = match self.game.doc.prop(d.referent(), "Size") {
                    Some(Variant::Vector3(v)) => v3(v),
                    _ => Vec3::ONE,
                };
                let half = sz * 0.5;
                for sx in [-1.0, 1.0] {
                    for sy in [-1.0, 1.0] {
                        for sz_s in [-1.0, 1.0] {
                            let corner = xf.apply(Vec3::new(sx * half.x, sy * half.y, sz_s * half.z));
                            min_pt = min_pt.min(corner);
                            max_pt = max_pt.max(corner);
                        }
                    }
                }
            }
            if matches!(c, "MeshPart" | "SpecialMesh" | "FileMesh") {
                mesh_count += 1;
            }
            if c == "Attachment" {
                attachment_count += 1;
            }
            if matches!(c, "Script" | "LocalScript" | "ModuleScript") {
                script_count += 1;
            }
        }

        // 2. Handle & Attachment check
        if is_acc {
            let has_handle = self.game.doc.find_named(tr, "Handle").is_some();
            self.ui.anim.ugc_results.push(UgcCheckResult {
                label: "Handle Part".into(),
                detail: if has_handle {
                    "Handle found inside Accessory.".into()
                } else {
                    "Accessory must contain a 'Handle' BasePart.".into()
                },
                level: if has_handle { CheckLevel::Pass } else { CheckLevel::Fail },
            });
        }
        self.ui.anim.ugc_results.push(UgcCheckResult {
            label: "Attachments".into(),
            detail: format!("{attachment_count} Attachment(s) found."),
            level: if attachment_count > 0 {
                CheckLevel::Pass
            } else if is_acc {
                CheckLevel::Fail
            } else {
                CheckLevel::Warn
            },
        });

        // 3. Part count check
        let part_level = if part_count == 0 {
            CheckLevel::Fail
        } else if is_acc && part_count > 1 {
            CheckLevel::Warn
        } else if part_count > 50 {
            CheckLevel::Warn
        } else {
            CheckLevel::Pass
        };
        self.ui.anim.ugc_results.push(UgcCheckResult {
            label: "Part Count".into(),
            detail: format!("{part_count} BasePart(s)"),
            level: part_level,
        });

        // 4. Bounding box size check
        if part_count > 0 && min_pt.is_finite() && max_pt.is_finite() {
            let ext = max_pt - min_pt;
            let limit = if is_acc { 4.0 } else { 12.0 };
            let ok = ext.x <= limit && ext.y <= limit && ext.z <= limit;
            self.ui.anim.ugc_results.push(UgcCheckResult {
                label: "Bounding Box".into(),
                detail: format!("{:.2} x {:.2} x {:.2} studs (limit {limit:.0})", ext.x, ext.y, ext.z),
                level: if ok { CheckLevel::Pass } else { CheckLevel::Warn },
            });
        }

        // 5. Mesh presence check
        self.ui.anim.ugc_results.push(UgcCheckResult {
            label: "Mesh Geometry".into(),
            detail: format!("{mesh_count} MeshPart / SpecialMesh instance(s)"),
            level: if mesh_count > 0 {
                CheckLevel::Pass
            } else {
                CheckLevel::Warn
            },
        });

        // 6. Disallowed scripts check
        self.ui.anim.ugc_results.push(UgcCheckResult {
            label: "No Scripts".into(),
            detail: if script_count == 0 {
                "No scripts found (UGC compliant).".into()
            } else {
                format!("{script_count} script(s) found — remove before UGC upload.")
            },
            level: if script_count == 0 {
                CheckLevel::Pass
            } else {
                CheckLevel::Fail
            },
        });
    }

    fn ugc_validation_panel_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Run UGC Validation").clicked() {
                self.run_ugc_validation();
            }
            if let Some(tr) = self.ui.anim.ugc_last_target {
                if let Some(inst) = self.game.doc.dom.get_by_ref(tr) {
                    ui.label(RichText::new(format!("Target: {}", inst.name)).color(anim_pal().text_dim));
                }
            }
        });
        ui.separator();

        if self.ui.anim.ugc_results.is_empty() {
            self.run_ugc_validation();
        }

        let passes = self.ui.anim.ugc_results.iter().filter(|r| r.level == CheckLevel::Pass).count();
        let warns = self.ui.anim.ugc_results.iter().filter(|r| r.level == CheckLevel::Warn).count();
        let fails = self.ui.anim.ugc_results.iter().filter(|r| r.level == CheckLevel::Fail).count();
        ui.label(
            RichText::new(format!("Summary: {passes} Pass | {warns} Warn | {fails} Fail")).strong(),
        );
        ui.add_space(4.0);

        egui::ScrollArea::vertical().scroll_source(anim_scroll_source()).show(ui, |ui| {
            for res in &self.ui.anim.ugc_results {
                let (badge, col) = match res.level {
                    CheckLevel::Pass => ("PASS", anim_pal().success),
                    CheckLevel::Warn => ("WARN", anim_pal().warning),
                    CheckLevel::Fail => ("FAIL", anim_pal().danger),
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("[{badge}]")).color(col).strong());
                    ui.label(RichText::new(&res.label).strong());
                    ui.label(RichText::new(&res.detail).color(anim_pal().text_dim));
                });
            }
        });
    }

    // -----------------------------------------------------------------------
    // 6. Publish Animation / Model to Roblox Modal
    // -----------------------------------------------------------------------

    fn publish_modal_ui(&mut self, ctx: &egui::Context) {
        if self.ui.anim.publish.is_none() {
            return;
        }
        let mut open = true;
        let mut do_upload = false;
        let mut do_sign_in = false;
        let mut copy_id: Option<u64> = None;

        let title = {
            let d = self.ui.anim.publish.as_ref().unwrap();
            format!("Publish {} to Roblox", d.asset_type)
        };

        egui::Window::new(title)
            .id(egui::Id::new("rustudio_publish_asset_modal"))
            .order(egui::Order::Foreground)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(360.0)
            .show(ctx, |ui| {
            if !rustudio_core::studio_content::builtin_plugins_installed() {
                if self.ui.anim.publish.as_ref().is_some_and(|d| d.asset_type == "Animation") {
                egui::Frame::new()
                    .fill(anim_pal().card)
                    .corner_radius(4.0)
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new("Built-in Animation Editor (official Roblox plugin not downloaded — get online to download).")
                                    .small()
                                    .color(anim_pal().warning),
                            );
                            if ui.small_button("Download Official").clicked() {
                                self.ui.anim.plugin_popup_dismissed = false;
                                rustudio_core::studio_content::retry_background_install();
                            }
                        });
                    });
                ui.add_space(4.0);
                }
            }

                let d = self.ui.anim.publish.as_mut().unwrap();
                let is_uploading = matches!(d.status, PublishStatus::Uploading);
                ui.add_enabled_ui(!is_uploading, |ui| {
                    ui.label("Name:");
                    ui.text_edit_singleline(&mut d.name);
                    ui.add_space(4.0);
                    ui.label("Description:");
                    ui.text_edit_multiline(&mut d.description);
                    ui.add_space(4.0);
                    ui.label("Creator:");
                    let selected_creator = match d.creator_group_id {
                        None => "Me (Personal)".to_string(),
                        Some(gid) => d
                            .groups
                            .iter()
                            .find(|g| g.id == gid)
                            .map(|g| format!("{} (Group)", g.name))
                            .unwrap_or_else(|| format!("Group {gid}")),
                    };
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt("publish_asset_creator_combo")
                            .selected_text(selected_creator)
                            .width(240.0)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut d.creator_group_id, None, "Me (Personal)");
                                for g in &d.groups {
                                    let label = if g.role.is_empty() {
                                        g.name.clone()
                                    } else {
                                        format!("{} ({})", g.name, g.role)
                                    };
                                    ui.selectable_value(&mut d.creator_group_id, Some(g.id), label);
                                }
                            });
                        if d.groups_loading {
                            ui.spinner();
                        }
                    });
                });
                ui.add_space(8.0);

                match &d.status {
                    PublishStatus::Idle => {
                        if ui.button(format!("Upload {} to Roblox", d.asset_type)).clicked() {
                            do_upload = true;
                        }
                    }
                    PublishStatus::Uploading => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Serializing .rbxm and uploading to Roblox Cloud...");
                        });
                    }
                    PublishStatus::Success(id) => {
                        let id_val = *id;
                        ui.label(
                            RichText::new("Published!")
                                .color(anim_pal().success)
                                .strong(),
                        );
                        let mut asset_uri = format!("rbxassetid://{id_val}");
                        ui.add(
                            egui::TextEdit::singleline(&mut asset_uri)
                                .desired_width(f32::INFINITY),
                        );
                        ui.horizontal(|ui| {
                            let pal = anim_pal();
                            let copy_btn = egui::Button::new(
                                RichText::new("Copy ID").strong().color(pal.text_on_accent),
                            )
                            .fill(pal.accent);
                            if ui.add(copy_btn).clicked() {
                                copy_id = Some(id_val);
                            }
                            if ui.button("Upload Again").clicked() {
                                do_upload = true;
                            }
                        });
                    }
                    PublishStatus::Error(err) => {
                        ui.label(RichText::new(format!("Upload failed: {err}")).color(anim_pal().danger));
                        if ui.button("Retry Upload").clicked() {
                            do_upload = true;
                        }
                    }
                    PublishStatus::NotSignedIn => {
                        ui.label(
                            RichText::new("You are not signed in to a Roblox account. Sign in first to publish.")
                                .color(anim_pal().warning),
                        );
                        if ui.button("Sign In with Browser").clicked() {
                            do_sign_in = true;
                        }
                    }
                }
            });

        if let Some(id) = copy_id {
            ctx.copy_text(format!("rbxassetid://{id}"));
            self.info(format!("Copied rbxassetid://{id} to clipboard."));
        }
        if do_sign_in {
            self.game.account.browser_sign_in();
        }
        if do_upload {
            self.start_publish_upload(ctx);
        }
        if !open {
            self.ui.anim.publish = None;
        }
    }
}


impl Editor {
    fn builtin_plugins_download_popup_ui(&mut self, ctx: &egui::Context) {
        use rustudio_core::studio_content::{self, DownloadUiStatus};
        if self.ui.anim.plugin_popup_dismissed {
            return;
        }
        let status = studio_content::download_ui_status();
        match status {
            DownloadUiStatus::Idle | DownloadUiStatus::Ready => return,
            DownloadUiStatus::Downloading(msg) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(120));
                egui::Window::new("Downloading Official Roblox Plugins")
                    .order(egui::Order::Foreground)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                    .fixed_size(egui::vec2(380.0, 130.0))
                    .show(ctx, |ui| {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(egui::RichText::new("Fetching official Roblox Studio plugins...").strong());
                        });
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new(msg).small().color(anim_pal().text_dim));
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new("Once complete, restart or reopen Clip Editor to use the official plugin. You can also continue offline with the built-in editor.")
                                .small()
                                .color(anim_pal().text_dim),
                        );
                        ui.add_space(8.0);
                        if ui.button("Continue in Background").clicked() {
                            self.ui.anim.plugin_popup_dismissed = true;
                        }
                    });
            }
            DownloadUiStatus::OfflineError(err) => {
                egui::Window::new("Official Roblox Plugins Offline")
                    .order(egui::Order::Foreground)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                    .fixed_size(egui::vec2(400.0, 155.0))
                    .show(ctx, |ui| {
                        ui.label(
                            egui::RichText::new("Could not download official Roblox Studio plugins (you appear to be offline).")
                                .strong(),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new("Rustudio will use its built-in Animation Editor & Avatar tools for now. Connect to the internet and tap Retry to download the official plugins.")
                                .small()
                                .color(anim_pal().text_dim),
                        );
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new(format!("Details: {err}")).small().color(anim_pal().danger));
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("Retry Download").clicked() {
                                studio_content::retry_background_install();
                            }
                            if ui.button("Use Built-In (Offline)").clicked() {
                                self.ui.anim.plugin_popup_dismissed = true;
                            }
                        });
                    });
            }
        }
    }
}


impl Editor {
    /// Renders the collapsible Camera & VFX animation track editor inside RuANIMATOR.
    fn cam_and_vfx_drawer_ui(&mut self, ui: &mut egui::Ui) {
        let pal = anim_pal();
        let cur_t = self.ui.anim.time;
        let fps = self.ui.anim.fps;

        egui::Frame::new()
            .fill(pal.anim_bg)
            .stroke(Stroke::new(1.0, pal.border))
            .corner_radius(6.0)
            .inner_margin(egui::Margin::symmetric(8, 6))
            .show(ui, |ui| {
                ui.columns(2, |cols| {
                    // Left column: Camera Animation Track
                    cols[0].vertical(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Camera Track").strong().size(12.5).color(pal.text));
                            ui.checkbox(&mut self.ui.anim.cam_track_preview, "Preview");
                            if ui.small_button("+ Key Cam").on_hover_text("Capture current viewport Camera position, rotation & FOV at playhead").clicked() {
                                if let Some(cr) = self.ui.anim.clip_ref {
                                    self.push_anim_undo(cr);
                                }
                                let kf = CamKeyframe {
                                    time: cur_t,
                                    pos: self.game.cam.pos,
                                    yaw: self.game.cam.yaw,
                                    pitch: self.game.cam.pitch,
                                    fov: self.game.cam.fov_deg,
                                };
                                if let Some(existing) = self.ui.anim.cam_keyframes.iter_mut().find(|k| (k.time - cur_t).abs() < 0.015) {
                                    *existing = kf;
                                } else {
                                    self.ui.anim.cam_keyframes.push(kf);
                                    self.ui.anim.cam_keyframes.sort_by(|a, b| a.time.total_cmp(&b.time));
                                }
                            }
                            if ui.small_button("Import Shakify").on_hover_text("Import baked frames from ReplicatedStorage.CameraShakifyTrack").clicked() {
                                let root = self.game.doc.dom.root_ref();
                                let rs = self.game.doc.dom.get_by_ref(root).and_then(|r| {
                                    r.children().iter().copied().find(|&c| self.game.doc.dom.get_by_ref(c).is_some_and(|i| i.class.as_str() == "ReplicatedStorage"))
                                });
                                if let Some(track) = rs.and_then(|r| self.game.doc.find_child(r, "CameraShakifyTrack")) {
                                    let mut imported = Vec::new();
                                    let kids: Vec<Ref> = self.game.doc.dom.get_by_ref(track).map(|i| i.children().to_vec()).unwrap_or_default();
                                    for (idx, kr) in kids.into_iter().enumerate() {
                                        let Some(Variant::CFrame(cf)) = self.game.doc.prop(kr, "Value") else { continue };
                                        let xf = rustudio_core::math::Xform::from_cframe(&cf);
                                        let fwd = (-xf.rot.z_axis).normalize_or_zero();
                                        let yaw = (-fwd.x).atan2(-fwd.z);
                                        let pitch = fwd.y.clamp(-0.999, 0.999).asin();
                                        let mut kt = idx as f32 / fps.max(1) as f32;
                                        let mut fov = 70.0_f32;
                                        if let Some(Variant::Attributes(at)) = self.game.doc.prop(kr, "Attributes") {
                                            if let Some(Variant::Float64(v)) = at.get("Time") { kt = *v as f32; }
                                            if let Some(Variant::Float32(v)) = at.get("Time") { kt = *v; }
                                            if let Some(Variant::Float64(v)) = at.get("FieldOfView") { fov = (*v as f32).clamp(1.0, 120.0); }
                                            if let Some(Variant::Float32(v)) = at.get("FieldOfView") { fov = v.clamp(1.0, 120.0); }
                                        }
                                        imported.push(CamKeyframe { time: kt, pos: xf.pos, yaw, pitch, fov });
                                    }
                                    if !imported.is_empty() {
                                        imported.sort_by(|a, b| a.time.total_cmp(&b.time));
                                        self.ui.anim.cam_keyframes = imported;
                                        self.ui.anim.cam_track_preview = true;
                                    }
                                }
                            }
                            if !self.ui.anim.cam_keyframes.is_empty() && ui.small_button("Clear").clicked() {
                                if let Some(cr) = self.ui.anim.clip_ref {
                                    self.push_anim_undo(cr);
                                }
                                self.ui.anim.cam_keyframes.clear();
                            }
                        });
                        if self.ui.anim.cam_keyframes.is_empty() {
                            ui.label(RichText::new("Move viewport camera & tap '+ Key Cam' to animate camera CFrame + FOV.").small().color(pal.text_muted));
                        } else {
                            let mut jump_t: Option<f32> = None;
                            let mut del_idx: Option<usize> = None;
                            egui::ScrollArea::horizontal().id_salt("ruanim_cam_kf_strip").show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    for (i, k) in self.ui.anim.cam_keyframes.iter().enumerate() {
                                        let f = time_to_frame(k.time, fps);
                                        if ui.small_button(format!("F{f} ({:.1}°)", k.fov)).clicked() {
                                            jump_t = Some(k.time);
                                        }
                                        if ui.small_button("x").on_hover_text("Delete camera keyframe").clicked() {
                                            del_idx = Some(i);
                                        }
                                    }
                                });
                            });
                            if let Some(di) = del_idx {
                                if let Some(cr) = self.ui.anim.clip_ref {
                                    self.push_anim_undo(cr);
                                }
                                self.ui.anim.cam_keyframes.remove(di);
                            }
                            if let Some(jt) = jump_t {
                                self.ui.anim.time = jt;
                                self.ui.anim.playing = false;
                                self.apply_cam_and_vfx_tracks();
                            }
                        }
                    });

                    // Right column: VFX Animation Track
                    cols[1].vertical(|ui| {
                        let root = self.game.doc.dom.root_ref();
                        let mut vfx_items: Vec<(Ref, String)> = Vec::new();
                        for inst in self.game.doc.dom.descendants_of(root) {
                            if matches!(
                                inst.class.as_str(),
                                "ParticleEmitter" | "Fire" | "Smoke" | "Sparkles" | "Beam" | "Trail"
                                    | "PointLight" | "SpotLight" | "SurfaceLight" | "Highlight" | "Sound"
                            ) {
                                vfx_items.push((inst.referent(), format!("{} ({})", inst.name, inst.class.as_str())));
                            }
                        }
                        if self.ui.anim.vfx_selected.is_none_or(|r| !self.game.doc.exists(r)) {
                            self.ui.anim.vfx_selected = vfx_items.first().map(|(r, _)| *r);
                        }
                        let cur_vfx_lbl = self.ui.anim.vfx_selected
                            .and_then(|r| vfx_items.iter().find(|(vr, _)| *vr == r).map(|(_, l)| l.clone()))
                            .unwrap_or_else(|| "No VFX in place".into());

                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("VFX Track").strong().size(12.5).color(pal.text));
                            egui::ComboBox::from_id_salt("ruanim_vfx_picker")
                                .selected_text(cur_vfx_lbl)
                                .width(135.0)
                                .show_ui(ui, |ui| {
                                    for (vr, lbl) in &vfx_items {
                                        if ui.selectable_label(self.ui.anim.vfx_selected == Some(*vr), lbl).clicked() {
                                            self.ui.anim.vfx_selected = Some(*vr);
                                        }
                                    }
                                });
                            if let Some(tgt) = self.ui.anim.vfx_selected {
                                if ui.small_button("+ Key VFX").on_hover_text("Keyframe Enabled, Rate/Brightness & Range/Size at playhead").clicked() {
                                    if let Some(cr) = self.ui.anim.clip_ref {
                                        self.push_anim_undo(cr);
                                    }
                                    let kf = VfxKeyframe {
                                        target: tgt,
                                        time: cur_t,
                                        enabled: self.ui.anim.vfx_draft_enabled,
                                        intensity: self.ui.anim.vfx_draft_intensity,
                                        range: self.ui.anim.vfx_draft_range,
                                    };
                                    if let Some(existing) = self.ui.anim.vfx_keyframes.iter_mut().find(|k| k.target == tgt && (k.time - cur_t).abs() < 0.015) {
                                        *existing = kf;
                                    } else {
                                        self.ui.anim.vfx_keyframes.push(kf);
                                        self.ui.anim.vfx_keyframes.sort_by(|a, b| a.time.total_cmp(&b.time));
                                    }
                                    self.apply_cam_and_vfx_tracks();
                                }
                            }
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(&mut self.ui.anim.vfx_draft_enabled, "Enabled");
                            ui.label("Rate/Val:");
                            ui.add(egui::DragValue::new(&mut self.ui.anim.vfx_draft_intensity).speed(0.25).range(-25.0..=500.0));
                            ui.label("Range/Size:");
                            ui.add(egui::DragValue::new(&mut self.ui.anim.vfx_draft_range).speed(0.25).range(0.0..=100.0));
                        });
                        if let Some(tgt) = self.ui.anim.vfx_selected {
                            let mut jump_t: Option<f32> = None;
                            let mut del_kf: Option<(Ref, f32)> = None;
                            egui::ScrollArea::horizontal().id_salt("ruanim_vfx_kf_strip").show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    for k in self.ui.anim.vfx_keyframes.iter().filter(|k| k.target == tgt) {
                                        let f = time_to_frame(k.time, fps);
                                        let state_s = if k.enabled { "ON" } else { "OFF" };
                                        if ui.small_button(format!("F{f} {state_s} {:.1}", k.intensity)).clicked() {
                                            jump_t = Some(k.time);
                                        }
                                        if ui.small_button("x").clicked() {
                                            del_kf = Some((k.target, k.time));
                                        }
                                    }
                                });
                            });
                            if let Some((dr, dt)) = del_kf {
                                if let Some(cr) = self.ui.anim.clip_ref {
                                    self.push_anim_undo(cr);
                                }
                                self.ui.anim.vfx_keyframes.retain(|k| !(k.target == dr && (k.time - dt).abs() < 1e-4));
                            }
                            if let Some(jt) = jump_t {
                                self.ui.anim.time = jt;
                                self.ui.anim.playing = false;
                                self.apply_cam_and_vfx_tracks();
                            }
                        }
                    });
                });
            });
    }

    /// Renders RuANIMATOR inside a dockable/floating `Tab::AnimEditor`
    /// with pinned top toolbars and synchronized multi-track timeline scrolling.
    pub fn anim_editor_panel_ui(&mut self, ui: &mut egui::Ui) {
        self.ui.anim.anim_open = true;
        self.anim_editor_body_ui(ui);
    }
}

#[derive(Clone, Debug)]
pub(crate) struct McpPoseSpec {
    pub joint: String,
    pub pos: [f32; 3],
    pub rot_deg: [f32; 3],
    pub easing_style: Option<u32>,
    pub easing_direction: Option<u32>,
    pub weight: Option<f32>,
}

#[derive(Clone, Debug)]
pub(crate) struct McpKeyframeSpec {
    pub time: f32,
    pub poses: Vec<McpPoseSpec>,
    pub markers: Vec<(String, String)>,
}

/// Resolves a user/AI-supplied joint identifier (`part1_name`, `motor_name`, normalized key,
/// or prefix-stripped key) to the canonical `part1_name` on the target rig.
fn resolve_rig_joint_canonical_name(joints: &[RigJointInfo], raw_name: &str) -> Option<String> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(j) = joints.iter().find(|j| j.part1_name == trimmed) {
        return Some(j.part1_name.clone());
    }
    if let Some(j) = joints.iter().find(|j| j.motor_name == trimmed) {
        return Some(j.part1_name.clone());
    }
    let norm = normalize_joint_key(trimmed);
    if !norm.is_empty() {
        if let Some(j) = joints.iter().find(|j| j.norm_name == norm || j.motor_norm == norm) {
            return Some(j.part1_name.clone());
        }
    }
    let stripped = strip_rig_prefix_key(trimmed);
    if !stripped.is_empty() {
        if let Some(j) = joints
            .iter()
            .find(|j| j.stripped_name == stripped || j.motor_stripped == stripped)
        {
            return Some(j.part1_name.clone());
        }
    }
    None
}

impl Editor {
    pub(crate) fn mcp_anim_rig_ref(&self) -> Option<Ref> {
        self.ui.anim.rig_ref
    }

    pub(crate) fn mcp_anim_clip_ref(&self) -> Option<Ref> {
        self.ui.anim.clip_ref
    }

    pub(crate) fn mcp_anim_fps(&self) -> u32 {
        self.ui.anim.fps
    }

    pub(crate) fn mcp_anim_time(&self) -> f32 {
        self.ui.anim.time
    }

    /// Walks up `clip_r`'s ancestors to locate an enclosing rig Model or animatable target.
    fn mcp_find_enclosing_rig(&self, clip_r: Ref) -> Option<Ref> {
        let mut cur = self
            .game
            .doc
            .dom
            .get_by_ref(clip_r)
            .map(|i| i.parent())
            .unwrap_or(Ref::none());
        while cur.is_some() {
            if is_rig_model(&self.game.doc, cur) {
                return Some(cur);
            }
            cur = self
                .game
                .doc
                .dom
                .get_by_ref(cur)
                .map(|i| i.parent())
                .unwrap_or(Ref::none());
        }
        None
    }

    /// Locks RuANIMATOR and Editor selection onto `rig_r` so `sync_anim_selection` never
    /// hijacks playback back to an unrelated selected BasePart (e.g. Baseplate) on the next UI frame.
    fn mcp_bind_anim_rig(&mut self, rig_r: Ref) {
        if self.ui.anim.rig_ref != Some(rig_r) {
            self.stop_anim_preview();
            self.ui.anim.rig_ref = Some(rig_r);
            self.ui.anim.selected_joint = None;
        }
        self.game.doc.selection = vec![rig_r];
        self.ui.anim.cached_sel_rig = None;
        self.ui.anim.anim_open = true;
    }

    /// Steps live RuANIMATOR playback by `dt` seconds and applies the interpolated pose.
    /// Returns `true` if playback is still active after stepping.
    pub(crate) fn step_anim_playback(&mut self, dt: f32) -> bool {
        if !self.ui.anim.playing {
            return false;
        }
        let (Some(rig_r), Some(clip_r)) = (self.ui.anim.rig_ref, self.ui.anim.clip_ref) else {
            self.ui.anim.playing = false;
            self.ui.anim.last_tick = None;
            return false;
        };
        if !self.game.doc.exists(rig_r) || !self.game.doc.exists(clip_r) {
            self.stop_anim_preview();
            return false;
        }
        let kfs = self.anim_cached_kfs(clip_r);
        let part_dur = self.ui.anim.part_keyframes.iter().map(|k| k.time).fold(0.0f32, f32::max);
        let kfs_dur = clip_duration(&kfs).max(part_dur);
        let dur = if kfs_dur > 0.01 {
            kfs_dur
        } else {
            self.ui.anim.timeline_length
        }
        .max(0.05);
        let (new_t, new_rev, still_playing) = if self.ui.anim.play_reverse {
            let next = self.ui.anim.time - dt.max(0.0) * self.ui.anim.speed.max(0.0);
            if next < 0.0 {
                if self.ui.anim.looping {
                    let wrapped = dur - ((-next) % dur);
                    (wrapped.clamp(0.0, dur), false, true)
                } else {
                    (0.0, false, false)
                }
            } else {
                (next.clamp(0.0, dur), false, true)
            }
        } else {
            advance_playback_time(
                self.ui.anim.time,
                dt,
                self.ui.anim.speed,
                dur,
                self.ui.anim.looping,
                self.ui.anim.ping_pong,
                self.ui.anim.ping_pong_reverse,
            )
        };
        self.ui.anim.time = new_t;
        self.ui.anim.ping_pong_reverse = new_rev;
        if !still_playing {
            self.ui.anim.playing = false;
            self.ui.anim.last_tick = None;
        }
        self.apply_live_pose(rig_r, clip_r);
        still_playing
    }

    /// MCP: Discover all rigs in the DataModel (Models containing Motor6D/Bone joints).
    pub(crate) fn mcp_anim_list_rigs(&self) -> serde_json::Value {
        let mut rigs = Vec::new();
        let root = self.game.doc.dom.root_ref();
        for inst in self.game.doc.dom.descendants_of(root) {
            if inst.class.as_str() != "Model" {
                continue;
            }
            let r = inst.referent();
            if !is_rig_model(&self.game.doc, r) {
                continue;
            }
            let joints = rig_joints(&self.game.doc, r);
            if joints.is_empty() {
                continue;
            }
            let path = crate::mcp::tree::path(&self.game.doc, r);
            let joint_names: Vec<String> = joints.iter().map(|j| j.part1_name.clone()).collect();
            rigs.push(serde_json::json!({
                "path": path,
                "name": inst.name,
                "joint_count": joints.len(),
                "joints": joint_names,
                "is_active": self.ui.anim.rig_ref == Some(r),
            }));
        }
        serde_json::json!({ "rigs": rigs, "count": rigs.len() })
    }

    /// MCP: Inspect a rig in detail — exact canonical joint/part names, hierarchy, rig type,
    /// rest C0/C1 transforms, part sizes, and existing clips — so AI generates valid local poses.
    pub(crate) fn mcp_anim_inspect_rig(&mut self, rig_r: Ref) -> serde_json::Value {
        let joints = self.anim_cached_joints(rig_r);
        let rig = Rig::read(&self.game.doc, rig_r);
        let root_name = self
            .game
            .doc
            .dom
            .get_by_ref(rig.root)
            .or_else(|| self.game.doc.dom.get_by_ref(rig_r))
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "HumanoidRootPart".into());

        let has_upper_torso = joints.iter().any(|j| j.part1_name == "UpperTorso");
        let has_r6_torso = joints.iter().any(|j| j.part1_name == "Torso");
        let rig_type = if joints.iter().any(|j| j.is_bone) {
            "Bone"
        } else if joints.iter().all(|j| j.is_part) && !joints.is_empty() {
            "Part"
        } else if has_upper_torso {
            "R15"
        } else if has_r6_torso {
            "R6"
        } else {
            "Motor6D"
        };

        let mut joint_list = Vec::with_capacity(joints.len());
        let mut valid_joint_names = Vec::with_capacity(joints.len());
        for j in joints.iter() {
            valid_joint_names.push(j.part1_name.clone());
            let kind = if j.is_bone {
                "Bone"
            } else if j.is_part {
                "Part"
            } else {
                "Motor6D"
            };
            let mut obj = serde_json::json!({
                "name": j.part1_name,
                "motor": j.motor_name,
                "parent": j.part0_name,
                "kind": kind,
            });
            if !j.is_bone && !j.is_part {
                if let Some((_, _, c0, c1)) = rustudio_core::body::joint_frames(&self.game.doc, j.motor) {
                    let c0_deg = c0.orientation_deg();
                    let c1_deg = c1.orientation_deg();
                    obj["c0_pos"] = serde_json::json!([c0.pos.x, c0.pos.y, c0.pos.z]);
                    obj["c0_rot_deg"] = serde_json::json!([c0_deg.x, c0_deg.y, c0_deg.z]);
                    obj["c1_pos"] = serde_json::json!([c1.pos.x, c1.pos.y, c1.pos.z]);
                    obj["c1_rot_deg"] = serde_json::json!([c1_deg.x, c1_deg.y, c1_deg.z]);
                }
            }
            if self.game.doc.exists(j.part1)
                && self
                    .game
                    .doc
                    .class_of(j.part1)
                    .is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart"))
            {
                let sz = part_size(&self.game.doc, j.part1);
                obj["part_size"] = serde_json::json!([sz.x, sz.y, sz.z]);
            }
            joint_list.push(obj);
        }

        let clips = self.mcp_anim_list_clips(Some(rig_r));
        let rig_name = self
            .game
            .doc
            .dom
            .get_by_ref(rig_r)
            .map(|i| i.name.clone())
            .unwrap_or_default();

        serde_json::json!({
            "rig": crate::mcp::tree::path(&self.game.doc, rig_r),
            "name": rig_name,
            "rig_type": rig_type,
            "root_part": root_name,
            "joint_count": joint_list.len(),
            "valid_joint_names": valid_joint_names,
            "joints": joint_list,
            "clips": clips["clips"],
            "pose_convention": "Pass joint names from `valid_joint_names` with LOCAL joint Euler rotations `rot_deg: [rx, ry, rz]` (degrees, YXZ order) and optional LOCAL position offset `pos: [px, py, pz]` (studs) to `anim_create`. Do NOT pass world-space CFrames.",
        })
    }

    /// MCP: List all Motor6D/Bone joints of a rig.
    pub(crate) fn mcp_anim_list_joints(&mut self, rig_r: Ref) -> serde_json::Value {
        let joints = self.anim_cached_joints(rig_r);
        let list: Vec<serde_json::Value> = joints
            .iter()
            .map(|j| {
                serde_json::json!({
                    "motor": j.motor_name,
                    "part0": j.part0_name,
                    "part1": j.part1_name,
                    "is_bone": j.is_bone,
                    "is_part": j.is_part,
                })
            })
            .collect();
        serde_json::json!({
            "rig": crate::mcp::tree::path(&self.game.doc, rig_r),
            "joints": list,
            "count": list.len(),
        })
    }

    /// MCP: List all KeyframeSequence / CurveAnimation clips in the place or under a rig.
    pub(crate) fn mcp_anim_list_clips(&self, scope: Option<Ref>) -> serde_json::Value {
        let root = scope.unwrap_or_else(|| self.game.doc.dom.root_ref());
        let mut clips = Vec::new();
        for inst in self.game.doc.dom.descendants_of(root) {
            if matches!(inst.class.as_str(), "KeyframeSequence" | "CurveAnimation") {
                let r = inst.referent();
                let looped = matches!(self.game.doc.prop(r, "Loop"), Some(Variant::Bool(true)));
                clips.push(serde_json::json!({
                    "path": crate::mcp::tree::path(&self.game.doc, r),
                    "name": inst.name,
                    "class": inst.class.as_str(),
                    "loop": looped,
                    "is_active": self.ui.anim.clip_ref == Some(r),
                }));
            }
        }
        serde_json::json!({ "clips": clips, "count": clips.len() })
    }

    /// MCP: Bind RuANIMATOR to a rig and/or clip and apply the live pose preview.
    pub(crate) fn mcp_anim_select(&mut self, rig_r: Option<Ref>, clip_r: Option<Ref>) -> serde_json::Value {
        let resolved_rig = rig_r
            .or_else(|| clip_r.and_then(|cr| self.mcp_find_enclosing_rig(cr)))
            .or_else(|| self.ui.anim.rig_ref.filter(|r| self.game.doc.exists(*r)))
            .or_else(|| find_all_rigs(&self.game.doc).first().map(|(r, _)| *r));
        if let Some(rr) = resolved_rig {
            self.mcp_bind_anim_rig(rr);
        }
        if let Some(cr) = clip_r {
            self.ui.anim.clip_ref = Some(cr);
            self.ui.anim.anim_open = true;
            self.sync_timeline_to_clip(cr);
            if let Some(Variant::Bool(l)) = self.game.doc.prop(cr, "Loop") {
                self.ui.anim.looping = l;
            }
        }
        if let (Some(rr), Some(cr)) = (self.ui.anim.rig_ref, self.ui.anim.clip_ref) {
            if self.game.doc.exists(rr) && self.game.doc.exists(cr) {
                self.apply_live_pose(rr, cr);
            }
        }
        self.mcp_anim_get_state()
    }

    /// MCP: Create a new KeyframeSequence clip under rig.AnimSaves and bind it to RuANIMATOR.
    pub(crate) fn mcp_anim_create_clip(&mut self, rig_r: Ref, name: &str, duration: f32, looped: bool, priority: Option<u32>) -> serde_json::Value {
        let saves = self.game.doc.find_child(rig_r, "AnimSaves").unwrap_or_else(|| {
            self.game.doc.insert(rig_r, InstanceBuilder::new("Folder").with_name("AnimSaves"))
        });
        let prio = priority.unwrap_or(2); // Default Enum.AnimationPriority.Action (2)
        let builder = InstanceBuilder::new("KeyframeSequence")
            .with_name(name)
            .with_property("Loop", Variant::Bool(looped))
            .with_property("Priority", Variant::Enum(rbx_dom_weak::types::Enum::from_u32(prio)));
        let clip_r = self.game.doc.insert(saves, builder);
        let _ = self.game.doc.insert(
            clip_r,
            InstanceBuilder::new("Keyframe")
                .with_name("Keyframe")
                .with_property("Time", Variant::Float32(0.0)),
        );
        self.mcp_bind_anim_rig(rig_r);
        self.ui.anim.clip_ref = Some(clip_r);
        self.ui.anim.time = 0.0;
        self.ui.anim.looping = looped;
        self.ui.anim.timeline_length = duration.clamp(0.1, 120.0);
        self.apply_live_pose(rig_r, clip_r);
        serde_json::json!({
            "clip": crate::mcp::tree::path(&self.game.doc, clip_r),
            "rig": crate::mcp::tree::path(&self.game.doc, rig_r),
            "duration": self.ui.anim.timeline_length,
            "loop": looped,
            "priority": prio,
        })
    }

    /// MCP: Create a complete, validated `KeyframeSequence` under `rig.AnimSaves` in one atomic
    /// call from local Euler/offset keyframes, bind it into RuANIMATOR, and optionally start playback.
    pub(crate) fn mcp_anim_create(
        &mut self,
        rig_r: Ref,
        name: &str,
        keyframes: &[McpKeyframeSpec],
        looped: bool,
        priority: u32,
        fps: Option<u32>,
        auto_play: bool,
        overwrite: bool,
    ) -> Result<serde_json::Value, String> {
        if keyframes.is_empty() {
            return Err("`keyframes` must contain at least one keyframe.".into());
        }
        let joints = self.anim_cached_joints(rig_r);
        if joints.is_empty() {
            return Err(format!(
                "Rig '{}' has no animatable Motor6D, Bone, or BasePart joints.",
                crate::mcp::tree::path(&self.game.doc, rig_r)
            ));
        }

        // Validate and canonicalize every joint name BEFORE mutating the DOM.
        let valid_names: Vec<&str> = joints.iter().map(|j| j.part1_name.as_str()).collect();
        let mut normalized_kfs: Vec<(f32, Vec<(String, &McpPoseSpec)>, &[(String, String)])> =
            Vec::with_capacity(keyframes.len());
        let mut invalid_joints: Vec<String> = Vec::new();
        for kf in keyframes {
            let t = if kf.time.is_finite() { kf.time.max(0.0) } else { 0.0 };
            let mut resolved_poses = Vec::with_capacity(kf.poses.len());
            for ps in &kf.poses {
                if let Some(canon) = resolve_rig_joint_canonical_name(&joints, &ps.joint) {
                    resolved_poses.push((canon, ps));
                } else if !invalid_joints.contains(&ps.joint) {
                    invalid_joints.push(ps.joint.clone());
                }
            }
            normalized_kfs.push((t, resolved_poses, &kf.markers));
        }
        if !invalid_joints.is_empty() {
            return Err(format!(
                "Unknown joint name(s) for rig '{}': {:?}. Valid joint names are: {:?}. Call `anim_inspect_rig` first to inspect exact joint names.",
                crate::mcp::tree::path(&self.game.doc, rig_r),
                invalid_joints,
                valid_names
            ));
        }

        // Sort keyframes chronologically.
        normalized_kfs.sort_by(|a, b| a.0.total_cmp(&b.0));

        // Build parent map for proper nested Roblox Pose hierarchy.
        let rig = Rig::read(&self.game.doc, rig_r);
        let root_name = self
            .game
            .doc
            .dom
            .get_by_ref(rig.root)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "HumanoidRootPart".into());
        let mut parent_map: HashMap<String, String> = HashMap::new();
        for j in joints.iter() {
            if !j.part0_name.is_empty() && !j.part1_name.is_empty() && j.part0_name != j.part1_name {
                parent_map.insert(j.part1_name.clone(), j.part0_name.clone());
            }
        }

        let saves = self.game.doc.find_child(rig_r, "AnimSaves").unwrap_or_else(|| {
            self.game.doc.insert(rig_r, InstanceBuilder::new("Folder").with_name("AnimSaves"))
        });
        if overwrite {
            if let Some(existing) = self.game.doc.find_child(saves, name) {
                if self.ui.anim.clip_ref == Some(existing) {
                    self.stop_anim_preview();
                    self.ui.anim.clip_ref = None;
                }
                self.game.doc.remove(&[existing]);
            }
        }

        // Build the entire KeyframeSequence subtree in memory for one atomic insert.
        let mut seq_builder = InstanceBuilder::new("KeyframeSequence")
            .with_name(name)
            .with_property("Loop", Variant::Bool(looped))
            .with_property("Priority", Variant::Enum(rbx_dom_weak::types::Enum::from_u32(priority)));

        // Merge keyframes with matching timestamps (< 1e-4s) while preserving order.
        let mut merged_kfs: Vec<(f32, HashMap<String, &McpPoseSpec>, Vec<(String, String)>)> = Vec::new();
        for (t, poses, markers) in normalized_kfs {
            if let Some(last) = merged_kfs.last_mut() {
                if (last.0 - t).abs() < 1e-4 {
                    for (canon, ps) in poses {
                        last.1.insert(canon, ps);
                    }
                    last.2.extend(markers.iter().cloned());
                    continue;
                }
            }
            let mut pmap = HashMap::new();
            for (canon, ps) in poses {
                pmap.insert(canon, ps);
            }
            merged_kfs.push((t, pmap, markers.to_vec()));
        }

        // Build nested Pose tree for each keyframe: structural unkeyed ancestors get Weight = 0.0,
        // keyed joints get Weight = 1.0 (or explicit weight) and local Euler/offset CFrame.
        for (t, pmap, markers) in &merged_kfs {
            // Collect all nodes needed (keyed joints + their ancestors up to root).
            let mut needed: HashSet<String> = HashSet::new();
            let mut children_of: HashMap<String, Vec<String>> = HashMap::new();
            let mut top_level: Vec<String> = Vec::new();

            let mut pose_names: Vec<&String> = pmap.keys().collect();
            pose_names.sort();
            for jname in pose_names {
                let mut chain = vec![jname.clone()];
                let mut cur = jname.clone();
                let mut guard = 0;
                while let Some(par) = parent_map.get(&cur) {
                    if chain.contains(par) || guard > 32 {
                        break;
                    }
                    chain.push(par.clone());
                    cur = par.clone();
                    guard += 1;
                }
                chain.reverse();
                for (idx, node) in chain.iter().enumerate() {
                    if needed.insert(node.clone()) {
                        if idx == 0 {
                            top_level.push(node.clone());
                        } else {
                            children_of
                                .entry(chain[idx - 1].clone())
                                .or_default()
                                .push(node.clone());
                        }
                    }
                }
            }

            fn build_pose_node(
                name: &str,
                pmap: &HashMap<String, &McpPoseSpec>,
                children_of: &HashMap<String, Vec<String>>,
                visited: &mut HashSet<String>,
            ) -> InstanceBuilder {
                visited.insert(name.to_string());
                let mut b = if let Some(ps) = pmap.get(name) {
                    let rot = glam::Mat3::from_euler(
                        glam::EulerRot::YXZ,
                        ps.rot_deg[1].to_radians(),
                        ps.rot_deg[0].to_radians(),
                        ps.rot_deg[2].to_radians(),
                    );
                    let xf = sanitize_xform(Xform {
                        pos: glam::Vec3::new(ps.pos[0], ps.pos[1], ps.pos[2]),
                        rot,
                    });
                    let w = ps.weight.unwrap_or(1.0).clamp(0.0, 1.0);
                    let mut pb = InstanceBuilder::new("Pose")
                        .with_name(name)
                        .with_property("CFrame", Variant::CFrame(xf.to_cframe()))
                        .with_property("Weight", Variant::Float32(w));
                    if let Some(es) = ps.easing_style {
                        pb = pb.with_property(
                            "EasingStyle",
                            Variant::Enum(rbx_dom_weak::types::Enum::from_u32(es)),
                        );
                    }
                    if let Some(ed) = ps.easing_direction {
                        pb = pb.with_property(
                            "EasingDirection",
                            Variant::Enum(rbx_dom_weak::types::Enum::from_u32(ed)),
                        );
                    }
                    pb
                } else {
                    // Structural ancestor pose: Weight = 0.0 so evaluate_clip does NOT override
                    // unkeyed ancestor joints with identity CFrame!
                    InstanceBuilder::new("Pose")
                        .with_name(name)
                        .with_property("CFrame", Variant::CFrame(cframe_identity()))
                        .with_property("Weight", Variant::Float32(0.0))
                };
                if let Some(kids) = children_of.get(name) {
                    for kid in kids {
                        if !visited.contains(kid) {
                            b.add_child(build_pose_node(kid, pmap, children_of, visited));
                        }
                    }
                }
                b
            }

            let mut kf_builder = InstanceBuilder::new("Keyframe")
                .with_name("Keyframe")
                .with_property("Time", Variant::Float32(*t));
            let mut visited = HashSet::new();
            if top_level.is_empty() {
                // Empty keyframe still gets a structural root pose.
                kf_builder.add_child(
                    InstanceBuilder::new("Pose")
                        .with_name(&root_name)
                        .with_property("CFrame", Variant::CFrame(cframe_identity()))
                        .with_property("Weight", Variant::Float32(0.0)),
                );
            } else {
                for top in &top_level {
                    if !visited.contains(top) {
                        kf_builder.add_child(build_pose_node(top, pmap, &children_of, &mut visited));
                    }
                }
            }
            for (mname, mval) in markers {
                kf_builder.add_child(
                    InstanceBuilder::new("KeyframeMarker")
                        .with_name(mname)
                        .with_property("Value", Variant::String(mval.clone())),
                );
            }
            seq_builder.add_child(kf_builder);
        }

        let clip_r = self.game.doc.insert(saves, seq_builder);

        if let Some(f) = fps {
            self.ui.anim.fps = f.clamp(1, 240);
        }
        self.mcp_bind_anim_rig(rig_r);
        self.ui.anim.clip_ref = Some(clip_r);
        self.ui.anim.time = 0.0;
        self.ui.anim.looping = looped;
        self.ui.anim.ping_pong_reverse = false;
        self.sync_timeline_to_clip(clip_r);
        if auto_play {
            self.ui.anim.playing = true;
            self.ui.anim.last_tick = Some(Instant::now());
        } else {
            self.ui.anim.playing = false;
            self.ui.anim.last_tick = None;
        }
        self.apply_live_pose(rig_r, clip_r);

        let total_poses: usize = merged_kfs.iter().map(|(_, pm, _)| pm.len()).sum();
        Ok(serde_json::json!({
            "clip": crate::mcp::tree::path(&self.game.doc, clip_r),
            "rig": crate::mcp::tree::path(&self.game.doc, rig_r),
            "name": name,
            "keyframe_count": merged_kfs.len(),
            "pose_count": total_poses,
            "duration": self.ui.anim.timeline_length,
            "loop": looped,
            "priority": priority,
            "playing": self.ui.anim.playing,
            "loaded_in_ruanimator": true,
        }))
    }

    /// MCP: Return full RuANIMATOR state.
    pub(crate) fn mcp_anim_get_state(&mut self) -> serde_json::Value {
        let rig_path = self.ui.anim.rig_ref.filter(|r| self.game.doc.exists(*r)).map(|r| crate::mcp::tree::path(&self.game.doc, r));
        let clip_path = self.ui.anim.clip_ref.filter(|r| self.game.doc.exists(*r)).map(|r| crate::mcp::tree::path(&self.game.doc, r));
        let kf_count = self.ui.anim.clip_ref.filter(|r| self.game.doc.exists(*r)).map(|cr| self.anim_cached_kfs(cr).len()).unwrap_or(0);
        serde_json::json!({
            "rig": rig_path,
            "clip": clip_path,
            "time": self.ui.anim.time,
            "frame": (self.ui.anim.time * self.ui.anim.fps as f32).round() as i32,
            "fps": self.ui.anim.fps,
            "duration": self.ui.anim.timeline_length,
            "playing": self.ui.anim.playing,
            "looping": self.ui.anim.looping,
            "speed": self.ui.anim.speed,
            "ping_pong": self.ui.anim.ping_pong,
            "keyframe_count": kf_count,
            "anim_open": self.ui.anim.anim_open,
        })
    }

    /// MCP: Seek playhead to exact time (seconds) and apply live pose to the active rig.
    pub(crate) fn mcp_anim_set_time(&mut self, time: f32) -> Result<serde_json::Value, String> {
        let rig_r = self.ui.anim.rig_ref.filter(|r| self.game.doc.exists(*r)).ok_or("No active rig selected in RuANIMATOR (call anim_select_rig first)")?;
        let clip_r = self.ui.anim.clip_ref.filter(|r| self.game.doc.exists(*r)).ok_or("No active clip selected in RuANIMATOR (call anim_select_clip or anim_create first)")?;
        self.mcp_bind_anim_rig(rig_r);
        self.ui.anim.playing = false;
        self.ui.anim.last_tick = None;
        self.ui.anim.time = time.max(0.0);
        if self.ui.anim.time > self.ui.anim.timeline_length {
            self.ui.anim.timeline_length = self.ui.anim.time;
        }
        self.apply_live_pose(rig_r, clip_r);
        Ok(self.mcp_anim_get_state())
    }

    /// MCP: Control RuANIMATOR playback (play / pause / stop / scrub / loop / speed / fps).
    pub(crate) fn mcp_anim_playback(
        &mut self,
        playing: Option<bool>,
        stop: bool,
        looping: Option<bool>,
        speed: Option<f32>,
        fps: Option<u32>,
    ) -> serde_json::Value {
        self.mcp_anim_playback_full(None, None, playing, stop, None, looping, speed, fps)
            .unwrap_or_else(|_| self.mcp_anim_get_state())
    }

    /// MCP: Full playback control with optional rig/clip binding and scrub time.
    pub(crate) fn mcp_anim_playback_full(
        &mut self,
        rig_override: Option<Ref>,
        clip_override: Option<Ref>,
        playing: Option<bool>,
        stop: bool,
        scrub_time: Option<f32>,
        looping: Option<bool>,
        speed: Option<f32>,
        fps: Option<u32>,
    ) -> Result<serde_json::Value, String> {
        // Resolve rig and clip if provided or missing.
        if let Some(rr) = rig_override {
            self.mcp_bind_anim_rig(rr);
        }
        if let Some(cr) = clip_override {
            if self.ui.anim.rig_ref.is_none_or(|r| !self.game.doc.exists(r)) {
                if let Some(enclosing) = self.mcp_find_enclosing_rig(cr) {
                    self.mcp_bind_anim_rig(enclosing);
                }
            }
            self.ui.anim.clip_ref = Some(cr);
            self.sync_timeline_to_clip(cr);
            if let Some(Variant::Bool(l)) = self.game.doc.prop(cr, "Loop") {
                self.ui.anim.looping = l;
            }
        }
        if self.ui.anim.rig_ref.is_none_or(|r| !self.game.doc.exists(r)) {
            if let Some((rr, _)) = find_all_rigs(&self.game.doc).first() {
                self.mcp_bind_anim_rig(*rr);
            }
        }
        if self.ui.anim.clip_ref.is_none_or(|c| !self.game.doc.exists(c)) {
            if let Some(rr) = self.ui.anim.rig_ref {
                if let Some((cr, _)) = find_clips(&self.game.doc, Some(rr)).first() {
                    self.ui.anim.clip_ref = Some(*cr);
                    self.sync_timeline_to_clip(*cr);
                }
            }
        }

        if let Some(l) = looping {
            self.ui.anim.looping = l;
            if let Some(cr) = self.ui.anim.clip_ref.filter(|r| self.game.doc.exists(*r)) {
                self.game.doc.set_props("Set Animation Loop", vec![(cr, ustr("Loop"), Variant::Bool(l))], None);
            }
        }
        if let Some(s) = speed {
            self.ui.anim.speed = s.clamp(0.05, 8.0);
        }
        if let Some(f) = fps {
            self.ui.anim.fps = f.clamp(1, 240);
        }

        if stop {
            self.stop_anim_preview();
            self.ui.anim.time = 0.0;
            return Ok(self.mcp_anim_get_state());
        }

        if let Some(t) = scrub_time {
            let rig_r = self
                .ui
                .anim
                .rig_ref
                .filter(|r| self.game.doc.exists(*r))
                .ok_or("No active rig in RuANIMATOR (pass `rig` or call `anim_create` first)")?;
            let clip_r = self
                .ui
                .anim
                .clip_ref
                .filter(|r| self.game.doc.exists(*r))
                .ok_or("No active clip in RuANIMATOR (pass `clip` or call `anim_create` first)")?;
            self.mcp_bind_anim_rig(rig_r);
            self.ui.anim.time = t.max(0.0);
            if self.ui.anim.time > self.ui.anim.timeline_length {
                self.ui.anim.timeline_length = self.ui.anim.time;
            }
            if playing != Some(true) {
                self.ui.anim.playing = false;
                self.ui.anim.last_tick = None;
                self.apply_live_pose(rig_r, clip_r);
                return Ok(self.mcp_anim_get_state());
            }
        }

        if let Some(p) = playing {
            if p {
                let rig_r = self
                    .ui
                    .anim
                    .rig_ref
                    .filter(|r| self.game.doc.exists(*r))
                    .ok_or("Cannot play: no active rig in RuANIMATOR (pass `rig` or call `anim_create` first)")?;
                let clip_r = self
                    .ui
                    .anim
                    .clip_ref
                    .filter(|r| self.game.doc.exists(*r))
                    .ok_or("Cannot play: no active clip in RuANIMATOR (pass `clip` or call `anim_create` first)")?;
                self.mcp_bind_anim_rig(rig_r);
                self.sync_timeline_to_clip(clip_r);
                let kfs = self.anim_cached_kfs(clip_r);
                let kfs_dur = clip_duration(&kfs);
                let dur = if kfs_dur > 0.01 { kfs_dur } else { self.ui.anim.timeline_length }.max(0.05);
                // Rewind if playhead is already sitting at/past the end (e.g. right after writing the last keyframe).
                if scrub_time.is_none() && self.ui.anim.time >= dur - 1e-4 {
                    self.ui.anim.time = 0.0;
                }
                self.ui.anim.ping_pong_reverse = false;
                self.ui.anim.playing = true;
                self.ui.anim.last_tick = Some(Instant::now());
                self.apply_live_pose(rig_r, clip_r);
            } else {
                self.ui.anim.playing = false;
                self.ui.anim.last_tick = None;
                if let (Some(rig_r), Some(clip_r)) = (
                    self.ui.anim.rig_ref.filter(|r| self.game.doc.exists(*r)),
                    self.ui.anim.clip_ref.filter(|r| self.game.doc.exists(*r)),
                ) {
                    self.apply_live_pose(rig_r, clip_r);
                }
            }
        }
        Ok(self.mcp_anim_get_state())
    }

    /// MCP: List all keyframes and their posed joints in a clip.
    pub(crate) fn mcp_anim_list_keyframes(&mut self, clip_r: Ref) -> serde_json::Value {
        let kfs = self.anim_cached_kfs(clip_r);
        let list: Vec<serde_json::Value> = kfs
            .iter()
            .map(|k| {
                let kf_name = self.game.doc.dom.get_by_ref(k.kf_ref).map(|i| i.name.clone()).unwrap_or_else(|| "Keyframe".into());
                let poses: Vec<serde_json::Value> = k
                    .poses
                    .iter()
                    .map(|(jname, pd)| {
                        let (ry, rx, rz) = pd.xform.rot.to_euler(glam::EulerRot::YXZ);
                        serde_json::json!({
                            "joint": jname,
                            "pos": [pd.xform.pos.x, pd.xform.pos.y, pd.xform.pos.z],
                            "rot_deg": [rx.to_degrees(), ry.to_degrees(), rz.to_degrees()],
                            "weight": pd.weight,
                            "easing_style": format!("{:?}", pd.easing_style),
                            "easing_direction": format!("{:?}", pd.easing_dir),
                        })
                    })
                    .collect();
                serde_json::json!({
                    "time": k.time,
                    "frame": (k.time * self.ui.anim.fps as f32).round() as i32,
                    "name": kf_name,
                    "pose_count": poses.len(),
                    "poses": poses,
                })
            })
            .collect();
        serde_json::json!({ "keyframes": list, "count": list.len() })
    }

    /// MCP: Set one or more joint poses at a specific timestamp (or frame) in one atomic step,
    /// building the exact Roblox Keyframe -> root Pose -> child Pose hierarchy and updating live preview.
    pub(crate) fn mcp_anim_set_frame_poses(
        &mut self,
        rig_r: Ref,
        clip_r: Ref,
        time: f32,
        poses: &[(String, [f32; 3], [f32; 3], Option<u32>, Option<u32>, Option<f32>)],
    ) -> Result<serde_json::Value, String> {
        let t = time.max(0.0);
        let joints = self.anim_cached_joints(rig_r);

        // Validate and canonicalize joint names against the rig so aliases (e.g. Motor6D name)
        // map to exact `part1_name` and typos fail loudly with valid joint names.
        let mut canonical_poses = Vec::with_capacity(poses.len());
        if !joints.is_empty() {
            let mut invalid = Vec::new();
            for (jname, pos, rot_deg, style, dir, weight) in poses {
                if let Some(canon) = resolve_rig_joint_canonical_name(&joints, jname) {
                    canonical_poses.push((canon, *pos, *rot_deg, *style, *dir, *weight));
                } else {
                    invalid.push(jname.clone());
                }
            }
            if !invalid.is_empty() {
                let valid: Vec<&str> = joints.iter().map(|j| j.part1_name.as_str()).collect();
                return Err(format!(
                    "Unknown joint name(s): {:?}. Valid joint names on '{}': {:?}",
                    invalid,
                    crate::mcp::tree::path(&self.game.doc, rig_r),
                    valid
                ));
            }
        } else {
            for (jname, pos, rot_deg, style, dir, weight) in poses {
                canonical_poses.push((jname.clone(), *pos, *rot_deg, *style, *dir, *weight));
            }
        }

        let kf_r = self
            .game
            .doc
            .dom
            .get_by_ref(clip_r)
            .and_then(|c| {
                c.children().iter().copied().find(|&kr| {
                    self.game.doc.dom.get_by_ref(kr).is_some_and(|ki| {
                        ki.class.as_str() == "Keyframe"
                            && match self.game.doc.prop(kr, "Time") {
                                Some(Variant::Float32(kt)) => (kt - t).abs() < 0.002,
                                Some(Variant::Float64(kt)) => (kt as f32 - t).abs() < 0.002,
                                _ => false,
                            }
                    })
                })
            })
            .unwrap_or_else(|| {
                self.game.doc.insert(
                    clip_r,
                    InstanceBuilder::new("Keyframe")
                        .with_name("Keyframe")
                        .with_property("Time", Variant::Float32(t)),
                )
            });

        let mut parent_map: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        for j in joints.iter() {
            if !j.part0_name.is_empty() && !j.part1_name.is_empty() && j.part0_name != j.part1_name {
                parent_map.insert(j.part1_name.clone(), j.part0_name.clone());
            }
        }

        let ensure_pose = |doc: &mut rustudio_core::doc::Document, joint_name: &str| -> Ref {
            for inst in doc.dom.descendants_of(kf_r) {
                if inst.class.as_str() == "Pose" && inst.name == joint_name {
                    return inst.referent();
                }
            }
            let mut chain = vec![joint_name.to_string()];
            let mut cur = joint_name.to_string();
            let mut guard = 0;
            while let Some(par) = parent_map.get(&cur) {
                if chain.contains(par) || guard > 32 {
                    break;
                }
                chain.push(par.clone());
                cur = par.clone();
                guard += 1;
            }
            chain.reverse();
            let last_idx = chain.len().saturating_sub(1);
            let mut parent_ref = kf_r;
            for (idx, node_name) in chain.into_iter().enumerate() {
                let existing = doc.dom.get_by_ref(parent_ref).and_then(|p| {
                    p.children().iter().copied().find(|&c| {
                        doc.dom.get_by_ref(c).is_some_and(|ci| ci.class.as_str() == "Pose" && ci.name == node_name)
                    })
                });
                let is_target = idx == last_idx;
                parent_ref = existing.unwrap_or_else(|| {
                    // Structural ancestor Poses MUST default to Weight = 0.0 so they do not
                    // override unkeyed ancestor joints with identity CFrame during interpolation!
                    doc.insert(
                        parent_ref,
                        InstanceBuilder::new("Pose")
                            .with_name(&node_name)
                            .with_property("CFrame", Variant::CFrame(cframe_identity()))
                            .with_property("Weight", Variant::Float32(if is_target { 1.0 } else { 0.0 })),
                    )
                });
            }
            parent_ref
        };

        let mut edits = Vec::new();
        for (jname, pos, rot_deg, style, dir, weight) in &canonical_poses {
            let pose_r = ensure_pose(&mut self.game.doc, jname);
            let rot = glam::Mat3::from_euler(
                glam::EulerRot::YXZ,
                rot_deg[1].to_radians(),
                rot_deg[0].to_radians(),
                rot_deg[2].to_radians(),
            );
            let xf = sanitize_xform(rustudio_core::math::Xform {
                pos: glam::Vec3::new(pos[0], pos[1], pos[2]),
                rot,
            });
            edits.push((pose_r, ustr("CFrame"), Variant::CFrame(xf.to_cframe())));
            edits.push((pose_r, ustr("Weight"), Variant::Float32(weight.unwrap_or(1.0).clamp(0.0, 1.0))));
            if let Some(es) = style {
                edits.push((pose_r, ustr("EasingStyle"), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(*es))));
            }
            if let Some(ed) = dir {
                edits.push((pose_r, ustr("EasingDirection"), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(*ed))));
            }
        }
        if !edits.is_empty() {
            self.game.doc.set_props("RuANIMATOR Set Frame Poses", edits, None);
        }
        self.mcp_bind_anim_rig(rig_r);
        self.ui.anim.clip_ref = Some(clip_r);
        self.ui.anim.time = t;
        if t > self.ui.anim.timeline_length {
            self.ui.anim.timeline_length = t;
        }
        self.apply_live_pose(rig_r, clip_r);
        Ok(serde_json::json!({
            "time": t,
            "frame": (t * self.ui.anim.fps as f32).round() as i32,
            "poses_written": canonical_poses.len(),
            "keyframe_path": crate::mcp::tree::path(&self.game.doc, kf_r),
        }))
    }

    /// MCP: Delete a keyframe at timestamp `time`.
    pub(crate) fn mcp_anim_delete_keyframe(&mut self, clip_r: Ref, time: f32) -> Result<serde_json::Value, String> {
        let target = self.game.doc.dom.get_by_ref(clip_r).and_then(|c| {
            c.children().iter().copied().find(|&kr| {
                self.game.doc.dom.get_by_ref(kr).is_some_and(|ki| {
                    ki.class.as_str() == "Keyframe"
                        && match self.game.doc.prop(kr, "Time") {
                            Some(Variant::Float32(kt)) => (kt - time).abs() < 0.005,
                            Some(Variant::Float64(kt)) => (kt as f32 - time).abs() < 0.005,
                            _ => false,
                        }
                })
            })
        }).ok_or_else(|| format!("No keyframe found near time {time}"))?;
        self.game.doc.remove(&[target]);
        if let Some(rr) = self.ui.anim.rig_ref.filter(|r| self.game.doc.exists(*r)) {
            self.apply_live_pose(rr, clip_r);
        }
        Ok(serde_json::json!({ "deleted_time": time }))
    }

    /// MCP: Open RuANIMATOR's Roblox Publish Animation dialog for a clip.
    pub(crate) fn mcp_anim_open_publish(&mut self, clip_r: Ref, title: Option<&str>) -> serde_json::Value {
        self.ui.anim.clip_ref = Some(clip_r);
        let clip_name = title
            .map(str::to_string)
            .or_else(|| self.game.doc.dom.get_by_ref(clip_r).map(|i| i.name.clone()))
            .unwrap_or_else(|| "Animation".into());
        self.ui.anim.publish = Some(PublishDialog {
            asset_type: "Animation",
            target_refs: vec![clip_r],
            name: clip_name.clone(),
            description: String::new(),
            creator_group_id: None,
            groups: Vec::new(),
            groups_loading: false,
            groups_rx: None,
            status: PublishStatus::Idle,
            rx: None,
        });
        serde_json::json!({
            "opened_publish_dialog": true,
            "clip": crate::mcp::tree::path(&self.game.doc, clip_r),
            "title": clip_name,
        })
    }

    /// MCP: Import a Roblox animation by numeric asset ID into RuANIMATOR.
    pub(crate) fn mcp_anim_import_asset(&mut self, asset_id: u64, rig_r: Option<Ref>) -> serde_json::Value {
        if let Some(rr) = rig_r {
            self.mcp_bind_anim_rig(rr);
        }
        self.ui.anim.import_asset_input = asset_id.to_string();
        self.start_import_animation();
        serde_json::json!({
            "import_started": true,
            "asset_id": asset_id,
            "status": self.ui.anim.import_status,
        })
    }

    /// MCP: List all parts/props attached to a rig via Motor6D or WeldConstraint.
    pub(crate) fn mcp_anim_list_attached_parts(&self, rig_r: Ref) -> serde_json::Value {
        let attached = self.find_attached_parts(rig_r);
        let items: Vec<serde_json::Value> = attached
            .into_iter()
            .map(|(joint_r, p1_name, p0_name, kind)| {
                let (p0_path, p1_path) = rustudio_core::body::joint_parts(&self.game.doc, joint_r)
                    .map(|(a, b)| (crate::mcp::tree::path(&self.game.doc, a), crate::mcp::tree::path(&self.game.doc, b)))
                    .unwrap_or_default();
                let joint_name = self.game.doc.dom.get_by_ref(joint_r).map(|i| i.name.clone()).unwrap_or_default();
                serde_json::json!({
                    "joint_path": crate::mcp::tree::path(&self.game.doc, joint_r),
                    "joint_name": joint_name,
                    "joint_class": kind,
                    "part0_name": p0_name,
                    "part0_path": p0_path,
                    "part1_name": p1_name,
                    "part1_path": p1_path,
                })
            })
            .collect();
        serde_json::json!({
            "rig": crate::mcp::tree::path(&self.game.doc, rig_r),
            "count": items.len(),
            "attached_parts": items,
        })
    }

    /// MCP: Attach a BasePart, Model, Tool, or Accessory to a rig limb via Motor6D or WeldConstraint.
    pub(crate) fn mcp_anim_attach_part(
        &mut self,
        rig_r: Ref,
        source_ref: Ref,
        target_part_spec: &str,
        joint_mode: AttachJointMode,
        offset_mode: AttachOffsetMode,
        reparent_into_rig: bool,
        auto_weld_model: bool,
    ) -> Result<serde_json::Value, String> {
        let target_part = crate::mcp::tree::resolve(&self.game.doc, target_part_spec)
            .ok()
            .filter(|&r| self.game.doc.exists(r))
            .or_else(|| {
                self.game.doc.subtree(rig_r).into_iter().find(|&r| {
                    self.game.doc.dom.get_by_ref(r).is_some_and(|i| {
                        i.name.eq_ignore_ascii_case(target_part_spec)
                            && rustudio_core::doc::is_a(i.class.as_str(), "BasePart")
                    })
                })
            })
            .ok_or_else(|| format!("Target limb/part not found on rig: {target_part_spec}"))?;
        let joint_r = self.attach_part_to_rig(
            rig_r,
            source_ref,
            target_part,
            joint_mode,
            offset_mode,
            reparent_into_rig,
            auto_weld_model,
        )?;
        Ok(serde_json::json!({
            "attached": true,
            "rig": crate::mcp::tree::path(&self.game.doc, rig_r),
            "source": crate::mcp::tree::path(&self.game.doc, source_ref),
            "target_part": crate::mcp::tree::path(&self.game.doc, target_part),
            "joint_path": crate::mcp::tree::path(&self.game.doc, joint_r),
            "joint_mode": match joint_mode { AttachJointMode::Motor6D => "motor6d", AttachJointMode::WeldConstraint => "weld" },
        }))
    }

    /// MCP: Detach one attached part (by joint or part path/name) or all attached parts from a rig.
    pub(crate) fn mcp_anim_detach_part(
        &mut self,
        rig_r: Ref,
        joint_spec: Option<&str>,
        part_spec: Option<&str>,
        detach_all: bool,
        reparent_to_workspace: bool,
    ) -> Result<serde_json::Value, String> {
        let attached = self.find_attached_parts(rig_r);
        let mut to_detach: Vec<(Ref, String, String)> = Vec::new();
        if detach_all {
            for (jr, p1_name, p0_name, _) in attached {
                to_detach.push((jr, p1_name, p0_name));
            }
        } else if let Some(js) = joint_spec {
            let resolved = crate::mcp::tree::resolve(&self.game.doc, js).ok();
            for (jr, p1_name, p0_name, _) in attached {
                let jname = self.game.doc.dom.get_by_ref(jr).map(|i| i.name.as_str()).unwrap_or("");
                if resolved == Some(jr) || jname.eq_ignore_ascii_case(js) {
                    to_detach.push((jr, p1_name, p0_name));
                }
            }
        } else if let Some(ps) = part_spec {
            let resolved = crate::mcp::tree::resolve(&self.game.doc, ps).ok();
            for (jr, p1_name, p0_name, _) in attached {
                let p1_ref = rustudio_core::body::joint_parts(&self.game.doc, jr).map(|(_, b)| b);
                let matches_ref = resolved.is_some() && (resolved == p1_ref || p1_ref.is_some_and(|p1| resolved.is_some_and(|rr| self.game.doc.is_ancestor(rr, p1))));
                if matches_ref || p1_name.eq_ignore_ascii_case(ps) {
                    to_detach.push((jr, p1_name, p0_name));
                }
            }
        } else {
            return Err("Provide `joint`, `part`, or `all`: true".into());
        }
        if to_detach.is_empty() && !detach_all {
            return Err("No matching attached part found on rig.".into());
        }
        let mut detached = Vec::with_capacity(to_detach.len());
        for (jr, p1_name, p0_name) in to_detach {
            let jpath = crate::mcp::tree::path(&self.game.doc, jr);
            self.detach_attached_part(rig_r, jr, reparent_to_workspace);
            detached.push(serde_json::json!({
                "joint_path": jpath,
                "part": p1_name,
                "from_limb": p0_name,
            }));
        }
        Ok(serde_json::json!({
            "rig": crate::mcp::tree::path(&self.game.doc, rig_r),
            "detached_count": detached.len(),
            "reparented_to_workspace": reparent_to_workspace,
            "detached": detached,
        }))
    }

    /// MCP: List all extra standalone parts tracked in RuANIMATOR, their property keyframes, and attached parts.
    pub(crate) fn mcp_anim_list_parts(&self, rig_r: Option<Ref>) -> serde_json::Value {
        let extra: Vec<serde_json::Value> = self
            .ui
            .anim
            .extra_part_refs
            .iter()
            .copied()
            .filter(|&r| self.game.doc.exists(r))
            .map(|r| {
                let name = self.game.doc.dom.get_by_ref(r).map(|i| i.name.clone()).unwrap_or_default();
                let class = self.game.doc.class_of(r).unwrap_or_default();
                serde_json::json!({
                    "path": crate::mcp::tree::path(&self.game.doc, r),
                    "name": name,
                    "class": class,
                    "muted": self.ui.anim.muted_joints.contains(&name),
                })
            })
            .collect();
        let keyframes: Vec<serde_json::Value> = self
            .ui
            .anim
            .part_keyframes
            .iter()
            .filter(|k| self.game.doc.exists(k.target))
            .map(|k| {
                serde_json::json!({
                    "part": crate::mcp::tree::path(&self.game.doc, k.target),
                    "time": k.time,
                    "size": k.size.map(|v| [v.x, v.y, v.z]),
                    "transparency": k.transparency,
                    "color": k.color,
                    "easing_style": k.easing_style.label(),
                    "easing_direction": k.easing_dir.label(),
                })
            })
            .collect();
        let attached = rig_r
            .or(self.ui.anim.rig_ref)
            .filter(|&r| self.game.doc.exists(r))
            .map(|r| self.mcp_anim_list_attached_parts(r)["attached_parts"].clone())
            .unwrap_or_else(|| serde_json::json!([]));
        serde_json::json!({
            "extra_parts": extra,
            "part_keyframes": keyframes,
            "attached_parts": attached,
            "muted_joints": self.ui.anim.muted_joints.iter().cloned().collect::<Vec<_>>(),
        })
    }

    /// MCP: Add standalone BasePart/Model refs to RuANIMATOR extra part tracks.
    pub(crate) fn mcp_anim_add_parts(&mut self, part_refs: &[Ref]) -> serde_json::Value {
        let rig_r = self.ui.anim.rig_ref;
        let mut added = Vec::new();
        for &r in part_refs {
            if !self.game.doc.exists(r) {
                continue;
            }
            if rig_r.is_some_and(|rr| r == rr || self.game.doc.is_ancestor(rr, r)) {
                continue;
            }
            let is_part_or_model = self.game.doc.class_of(r).is_some_and(|c| {
                rustudio_core::doc::is_a(&c, "BasePart") || c == "Model"
            });
            if !is_part_or_model {
                continue;
            }
            if !self.ui.anim.extra_part_refs.contains(&r) {
                self.ui.anim.extra_part_refs.push(r);
            }
            self.snapshot_part_rest_if_missing(r);
            added.push(crate::mcp::tree::path(&self.game.doc, r));
        }
        if !added.is_empty() {
            self.ui.anim.cached_joints = None;
            self.ui.anim.cached_tree = None;
        }
        serde_json::json!({
            "added_count": added.len(),
            "added": added,
            "total_extra_parts": self.ui.anim.extra_part_refs.len(),
        })
    }

    /// MCP: Remove one or all standalone parts from RuANIMATOR extra part tracks.
    pub(crate) fn mcp_anim_remove_parts(
        &mut self,
        target: Option<Ref>,
        remove_all: bool,
        restore_rest: bool,
        clear_keyframes: bool,
    ) -> serde_json::Value {
        let targets: Vec<Ref> = if remove_all {
            self.ui.anim.extra_part_refs.clone()
        } else {
            target.into_iter().collect()
        };
        let mut removed = Vec::new();
        for r in targets {
            let had = self.ui.anim.extra_part_refs.iter().any(|&x| x == r);
            self.ui.anim.extra_part_refs.retain(|&x| x != r);
            if clear_keyframes {
                self.ui.anim.part_keyframes.retain(|k| k.target != r);
            }
            if restore_rest && self.game.doc.exists(r) {
                if let Some(pos) = self.ui.anim.saved_part_cframes.iter().position(|(pr, _)| *pr == r) {
                    let (_, cf) = self.ui.anim.saved_part_cframes.remove(pos);
                    self.game.doc.set_prop_live(r, ustr("CFrame"), Variant::CFrame(cf));
                }
                if let Some(pos) = self.ui.anim.saved_part_props.iter().position(|p| p.part_ref == r) {
                    let rest = self.ui.anim.saved_part_props.remove(pos);
                    if let Some(sz) = rest.size {
                        self.game.doc.set_prop_live(r, ustr("Size"), Variant::Vector3(sz));
                    }
                    if let Some(tr) = rest.transparency {
                        self.game.doc.set_prop_live(r, ustr("Transparency"), Variant::Float32(tr));
                    }
                    if let Some(col) = rest.color {
                        self.game.doc.set_prop_live(r, ustr("Color"), Variant::Color3(col));
                    }
                }
            }
            if had || clear_keyframes {
                removed.push(crate::mcp::tree::path(&self.game.doc, r));
            }
        }
        self.ui.anim.cached_joints = None;
        self.ui.anim.cached_tree = None;
        serde_json::json!({
            "removed_count": removed.len(),
            "removed": removed,
            "remaining_extra_parts": self.ui.anim.extra_part_refs.len(),
        })
    }

    /// MCP: Upsert a RuANIMATOR part property keyframe (Size, Transparency, Color, Easing) and apply live preview.
    pub(crate) fn mcp_anim_set_part_keyframe(
        &mut self,
        target: Ref,
        time: f32,
        size: Option<[f32; 3]>,
        transparency: Option<f32>,
        color: Option<[f32; 3]>,
        easing_style: Option<u32>,
        easing_dir: Option<u32>,
    ) -> Result<serde_json::Value, String> {
        if !self.game.doc.exists(target) {
            return Err("Target part does not exist.".into());
        }
        if self.ui.anim.rig_ref.is_none_or(|rr| target != rr && !self.game.doc.is_ancestor(rr, target))
            && !self.ui.anim.extra_part_refs.contains(&target)
        {
            self.ui.anim.extra_part_refs.push(target);
            self.ui.anim.cached_joints = None;
            self.ui.anim.cached_tree = None;
        }
        self.snapshot_part_rest_if_missing(target);
        if let Some(code) = easing_style {
            self.ui.anim.part_prop_easing_style = match code {
                0 => PoseEasingStyle::Linear,
                1 => PoseEasingStyle::Constant,
                2 => PoseEasingStyle::Elastic,
                3 => PoseEasingStyle::Cubic,
                4 => PoseEasingStyle::Bounce,
                5 => PoseEasingStyle::CubicV2,
                _ => PoseEasingStyle::Linear,
            };
        }
        if let Some(code) = easing_dir {
            self.ui.anim.part_prop_easing_dir = match code {
                0 => PoseEasingDirection::In,
                1 => PoseEasingDirection::Out,
                _ => PoseEasingDirection::InOut,
            };
        }
        let t = time.max(0.0);
        self.upsert_part_prop_keyframe(
            target,
            t,
            size.map(|v| Vec3::new(v[0], v[1], v[2])),
            transparency.map(|v| v.clamp(0.0, 1.0)),
            color.map(|c| [c[0].clamp(0.0, 1.0), c[1].clamp(0.0, 1.0), c[2].clamp(0.0, 1.0)]),
        );
        self.ui.anim.time = t;
        self.apply_part_property_tracks();
        Ok(serde_json::json!({
            "part": crate::mcp::tree::path(&self.game.doc, target),
            "time": t,
            "size": size,
            "transparency": transparency,
            "color": color,
            "total_part_keyframes": self.ui.anim.part_keyframes.len(),
        }))
    }

    /// MCP: Delete part property keyframe(s) for a target part.
    pub(crate) fn mcp_anim_delete_part_keyframe(
        &mut self,
        target: Ref,
        time: Option<f32>,
        delete_all: bool,
    ) -> serde_json::Value {
        let before = self.ui.anim.part_keyframes.len();
        if delete_all {
            self.ui.anim.part_keyframes.retain(|k| k.target != target);
        } else if let Some(t) = time {
            self.ui.anim.part_keyframes.retain(|k| !(k.target == target && (k.time - t).abs() < 0.01));
        }
        let removed = before.saturating_sub(self.ui.anim.part_keyframes.len());
        self.apply_part_property_tracks();
        serde_json::json!({
            "part": crate::mcp::tree::path(&self.game.doc, target),
            "deleted_count": removed,
            "remaining_part_keyframes": self.ui.anim.part_keyframes.len(),
        })
    }

    /// MCP: Save current part property tracks into rig.AnimSaves.<clip>_PartTrack.
    pub(crate) fn mcp_anim_save_part_tracks(&mut self, rig_r: Ref, clip_r: Ref) -> serde_json::Value {
        self.save_part_track_folder(rig_r, clip_r);
        let saved_path = self.game.doc.selection.first().copied().map(|r| crate::mcp::tree::path(&self.game.doc, r));
        serde_json::json!({
            "saved": true,
            "folder_path": saved_path,
            "keyframe_count": self.ui.anim.part_keyframes.len(),
        })
    }

    /// MCP: Configure RuANIMATOR editor state (open, split_view, ik_mode, reverse, mute/unmute joints, focus).
    pub(crate) fn mcp_anim_configure(
        &mut self,
        open: Option<bool>,
        split_view: Option<bool>,
        ik_mode: Option<bool>,
        reverse: Option<bool>,
        mute_joints: &[String],
        unmute_joints: &[String],
        focus_target: bool,
    ) -> serde_json::Value {
        if let Some(o) = open {
            if o {
                self.ui.anim.anim_open = true;
                self.ui.anim.focus_next = Some(AvatarToolPanel::AnimEditor);
            } else {
                self.stop_anim_preview();
                self.ui.anim.anim_open = false;
            }
        }
        if let Some(sv) = split_view {
            self.ui.anim.split_view = sv;
        }
        if let Some(ik) = ik_mode {
            self.ui.anim.ik_mode = ik;
        }
        if let Some(rev) = reverse {
            self.ui.anim.play_reverse = rev;
        }
        for j in mute_joints {
            self.ui.anim.muted_joints.insert(j.clone());
        }
        for j in unmute_joints {
            self.ui.anim.muted_joints.remove(j);
        }
        if !mute_joints.is_empty() || !unmute_joints.is_empty() {
            if let (Some(rr), Some(cr)) = (self.ui.anim.rig_ref, self.ui.anim.clip_ref) {
                if self.game.doc.exists(rr) && self.game.doc.exists(cr) {
                    self.apply_live_pose(rr, cr);
                }
            }
        }
        if focus_target {
            self.focus_anim_target();
        }
        serde_json::json!({
            "open": self.ui.anim.anim_open,
            "split_view": self.ui.anim.split_view,
            "ik_mode": self.ui.anim.ik_mode,
            "reverse": self.ui.anim.play_reverse,
            "muted_joints": self.ui.anim.muted_joints.iter().cloned().collect::<Vec<_>>(),
            "can_undo": self.can_anim_undo(),
            "can_redo": self.can_anim_redo(),
        })
    }

    /// MCP: Run RuANIMATOR dedicated undo or redo.
    pub(crate) fn mcp_anim_history(&mut self, undo: bool) -> serde_json::Value {
        let applied = if undo { self.anim_undo() } else { self.anim_redo() };
        serde_json::json!({
            "action": if undo { "undo" } else { "redo" },
            "applied": applied,
            "can_undo": self.can_anim_undo(),
            "can_redo": self.can_anim_redo(),
        })
    }
}
impl Editor {
    fn snapshot_part_rest_if_missing(&mut self, part_r: Ref) {
        if self.ui.anim.saved_part_props.iter().any(|p| p.part_ref == part_r) {
            return;
        }
        if let Some(Variant::CFrame(cf)) = self.game.doc.prop(part_r, "CFrame") {
            if !self.ui.anim.saved_part_cframes.iter().any(|(r, _)| *r == part_r) {
                self.ui.anim.saved_part_cframes.push((part_r, cf));
            }
        }
        let size = match self.game.doc.prop(part_r, "Size") {
            Some(Variant::Vector3(v)) => Some(v),
            _ => None,
        };
        let transparency = match self.game.doc.prop(part_r, "Transparency") {
            Some(Variant::Float32(t)) => Some(t),
            Some(Variant::Float64(t)) => Some(t as f32),
            _ => None,
        };
        let color = match self.game.doc.prop(part_r, "Color") {
            Some(Variant::Color3(c)) => Some(c),
            Some(Variant::Color3uint8(c)) => Some(rbx_dom_weak::types::Color3::new(
                c.r as f32 / 255.0,
                c.g as f32 / 255.0,
                c.b as f32 / 255.0,
            )),
            _ => None,
        };
        self.ui.anim.saved_part_props.push(PartRestProps { part_ref: part_r, size, transparency, color });
    }

    pub(crate) fn add_selected_parts_to_anim(&mut self) {
        let Some(rig_r) = self.ui.anim.rig_ref else { return; };
        let sel = self.game.doc.selection.clone();
        let mut added = 0usize;
        for r in sel {
            if r == rig_r || self.game.doc.is_ancestor(rig_r, r) || self.ui.anim.extra_part_refs.contains(&r) {
                continue;
            }
            let is_part_or_model = self.game.doc.class_of(r).is_some_and(|c| {
                rustudio_core::doc::is_a(&c, "BasePart") || c == "Model"
            });
            if is_part_or_model {
                self.ui.anim.extra_part_refs.push(r);
                self.snapshot_part_rest_if_missing(r);
                added += 1;
            }
        }
        if added > 0 {
            self.ui.anim.cached_joints = None;
            self.ui.anim.cached_tree = None;
            self.info(format!("Added {added} part(s) to animation."));
        } else {
            self.warn("Select a BasePart or Model in Workspace (outside the active rig) to add.");
        }
    }

    fn upsert_part_prop_keyframe(
        &mut self,
        target: Ref,
        time: f32,
        size: Option<Vec3>,
        transparency: Option<f32>,
        color: Option<[f32; 3]>,
    ) {
        let style = self.ui.anim.part_prop_easing_style;
        let dir = self.ui.anim.part_prop_easing_dir;
        if let Some(existing) = self
            .ui
            .anim
            .part_keyframes
            .iter_mut()
            .find(|k| k.target == target && (k.time - time).abs() < 0.005)
        {
            if let Some(sz) = size { existing.size = Some(sz); }
            if let Some(tr) = transparency { existing.transparency = Some(tr); }
            if let Some(c) = color { existing.color = Some(c); }
            existing.easing_style = style;
            existing.easing_dir = dir;
        } else {
            self.ui.anim.part_keyframes.push(PartKeyframe {
                target,
                time,
                size,
                transparency,
                color,
                easing_style: style,
                easing_dir: dir,
            });
            self.ui.anim.part_keyframes.sort_by(|a, b| {
                a.time.partial_cmp(&b.time).unwrap_or(std::cmp::Ordering::Equal)
            });
        }
    }

    fn apply_part_property_tracks(&mut self) {
        if self.ui.anim.part_keyframes.is_empty() {
            return;
        }
        let t = self.ui.anim.time;
        let mut targets: Vec<Ref> = Vec::new();
        for k in &self.ui.anim.part_keyframes {
            if self.game.doc.exists(k.target) && !targets.contains(&k.target) {
                targets.push(k.target);
            }
        }
        for target in targets {
            if let Some(name) = self.game.doc.dom.get_by_ref(target).map(|i| &i.name) {
                if self.ui.anim.muted_joints.contains(name) {
                    continue;
                }
            }
            let mut size_kfs: Vec<(f32, Vec3, PoseEasingStyle, PoseEasingDirection)> = Vec::new();
            let mut trans_kfs: Vec<(f32, f32, PoseEasingStyle, PoseEasingDirection)> = Vec::new();
            let mut col_kfs: Vec<(f32, [f32; 3], PoseEasingStyle, PoseEasingDirection)> = Vec::new();
            for k in &self.ui.anim.part_keyframes {
                if k.target != target { continue; }
                if let Some(sz) = k.size { size_kfs.push((k.time, sz, k.easing_style, k.easing_dir)); }
                if let Some(tr) = k.transparency { trans_kfs.push((k.time, tr, k.easing_style, k.easing_dir)); }
                if let Some(c) = k.color { col_kfs.push((k.time, c, k.easing_style, k.easing_dir)); }
            }
            if !size_kfs.is_empty() {
                let val = eval_channel(&size_kfs, t, |a, b, s| a.lerp(b, s));
                self.game.doc.set_prop_live(
                    target,
                    ustr("Size"),
                    Variant::Vector3(rbx_dom_weak::types::Vector3::new(val.x, val.y, val.z)),
                );
            }
            if !trans_kfs.is_empty() {
                let val = eval_channel(&trans_kfs, t, |a, b, s| a + (b - a) * s).clamp(0.0, 1.0);
                self.game.doc.set_prop_live(target, ustr("Transparency"), Variant::Float32(val));
            }
            if !col_kfs.is_empty() {
                let val = eval_channel(&col_kfs, t, |a, b, s| [
                    (a[0] + (b[0] - a[0]) * s).clamp(0.0, 1.0),
                    (a[1] + (b[1] - a[1]) * s).clamp(0.0, 1.0),
                    (a[2] + (b[2] - a[2]) * s).clamp(0.0, 1.0),
                ]);
                self.game.doc.set_prop_live(
                    target,
                    ustr("Color"),
                    Variant::Color3(rbx_dom_weak::types::Color3::new(val[0], val[1], val[2])),
                );
            }
        }
    }

    fn part_properties_inspector_ui(&mut self, ui: &mut egui::Ui, rig_r: Ref, clip_r: Ref, part_r: Ref) {
        if !self.game.doc.exists(part_r) {
            return;
        }
        ui.label(RichText::new("Part Properties").small().strong().color(anim_pal().anim_accent));
        let mut sz = match self.game.doc.prop(part_r, "Size") {
            Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
            _ => Vec3::ONE,
        };
        let mut tr = match self.game.doc.prop(part_r, "Transparency") {
            Some(Variant::Float32(t)) => t,
            Some(Variant::Float64(t)) => t as f32,
            _ => 0.0,
        };
        let mut col = match self.game.doc.prop(part_r, "Color") {
            Some(Variant::Color3(c)) => [c.r, c.g, c.b],
            Some(Variant::Color3uint8(c)) => [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0],
            _ => [0.64, 0.64, 0.65],
        };
        let mut edited_sz = false;
        let mut edited_tr = false;
        let mut edited_col = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Size").small());
            edited_sz |= ui.add(egui::DragValue::new(&mut sz.x).speed(0.05).range(0.05..=2048.0).prefix("X ")).changed();
            edited_sz |= ui.add(egui::DragValue::new(&mut sz.y).speed(0.05).range(0.05..=2048.0).prefix("Y ")).changed();
            edited_sz |= ui.add(egui::DragValue::new(&mut sz.z).speed(0.05).range(0.05..=2048.0).prefix("Z ")).changed();
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("Transp").small());
            edited_tr |= ui.add(egui::Slider::new(&mut tr, 0.0..=1.0)).changed();
            ui.label(RichText::new("Color").small());
            edited_col |= ui.color_edit_button_rgb(&mut col).changed();
        });
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("part_prop_ease_style")
                .selected_text(self.ui.anim.part_prop_easing_style.label())
                .width(78.0)
                .show_ui(ui, |ui| {
                    for st in PoseEasingStyle::ALL {
                        ui.selectable_value(&mut self.ui.anim.part_prop_easing_style, st, st.label());
                    }
                });
            egui::ComboBox::from_id_salt("part_prop_ease_dir")
                .selected_text(self.ui.anim.part_prop_easing_dir.label())
                .width(64.0)
                .show_ui(ui, |ui| {
                    for d in PoseEasingDirection::ALL {
                        ui.selectable_value(&mut self.ui.anim.part_prop_easing_dir, d, d.label());
                    }
                });
            if ui.small_button("+ Key Props").clicked() {
                self.ensure_pose_snapshot(rig_r);
                self.push_anim_undo(clip_r);
                let t = snap_time_to_fps(self.ui.anim.time, self.ui.anim.fps, self.ui.anim.snap_frames);
                self.upsert_part_prop_keyframe(part_r, t, Some(sz), Some(tr), Some(col));
                self.apply_live_pose(rig_r, clip_r);
            }
        });
        if edited_sz || edited_tr || edited_col {
            self.ensure_pose_snapshot(rig_r);
            if edited_sz {
                self.game.doc.set_prop_live(part_r, ustr("Size"), Variant::Vector3(rbx_dom_weak::types::Vector3::new(sz.x, sz.y, sz.z)));
            }
            if edited_tr {
                self.game.doc.set_prop_live(part_r, ustr("Transparency"), Variant::Float32(tr));
            }
            if edited_col {
                self.game.doc.set_prop_live(part_r, ustr("Color"), Variant::Color3(rbx_dom_weak::types::Color3::new(col[0], col[1], col[2])));
            }
            if self.ui.anim.auto_key {
                let t = snap_time_to_fps(self.ui.anim.time, self.ui.anim.fps, self.ui.anim.snap_frames);
                self.upsert_part_prop_keyframe(
                    part_r,
                    t,
                    edited_sz.then_some(sz),
                    edited_tr.then_some(tr),
                    edited_col.then_some(col),
                );
            }
            self.game.scene.sync(&mut self.game.doc);
        }
    }

    fn export_part_anim_luau_script(&mut self, rig_r: Ref, clip_r: Ref) {
        let cname = self
            .game
            .doc
            .dom
            .get_by_ref(clip_r)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "PartAnimation".into());
        let joints = self.anim_cached_joints(rig_r);
        let kfs = self.anim_cached_kfs(clip_r);
        let mut lines = vec![
            r#"local TweenService = game:GetService("TweenService")"#.to_string(),
            "local model = script.Parent".to_string(),
            format!("local looping = {}", if self.ui.anim.looping { "true" } else { "false" }),
            "local function findPart(name)".to_string(),
            "	return model:FindFirstChild(name, true)".to_string(),
            "end".to_string(),
            "local function playOnce()".to_string(),
        ];
        let mut times: Vec<f32> = kfs.iter().map(|k| k.time).collect();
        for pk in &self.ui.anim.part_keyframes {
            if !times.iter().any(|&t| (t - pk.time).abs() < 0.002) {
                times.push(pk.time);
            }
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let mut prev_t = 0.0f32;
        for t in times {
            let dt = (t - prev_t).max(0.01);
            prev_t = t;
            let mut emitted = false;
            for j in joints.iter().filter(|j| j.is_part) {
                let name = &j.part1_name;
                let pk = self.ui.anim.part_keyframes.iter().find(|k| k.target == j.part1 && (k.time - t).abs() < 0.005);
                let pose = kfs.iter().find(|k| (k.time - t).abs() < 0.005).and_then(|k| k.poses.get(name));
                if pk.is_none() && pose.is_none() {
                    continue;
                }
                let mut props = Vec::new();
                if let Some(p) = pose {
                    let rest = self.ui.anim.saved_part_cframes.iter().find(|(r, _)| *r == j.part1).map(|(_, cf)| Xform::from_cframe(cf)).unwrap_or_else(|| part_cframe(&self.game.doc, j.part1));
                    let wf = rustudio_engine::ltypes::cf_mul(&rest, &p.xform);
                    let (ax, ay, az) = wf.rot.to_euler(glam::EulerRot::YXZ);
                    props.push(format!("CFrame = CFrame.new({:.3}, {:.3}, {:.3}) * CFrame.Angles({:.4}, {:.4}, {:.4})", wf.pos.x, wf.pos.y, wf.pos.z, ay, ax, az));
                }
                if let Some(k) = pk {
                    if let Some(sz) = k.size {
                        props.push(format!("Size = Vector3.new({:.3}, {:.3}, {:.3})", sz.x, sz.y, sz.z));
                    }
                    if let Some(tr) = k.transparency {
                        props.push(format!("Transparency = {:.3}", tr));
                    }
                    if let Some(c) = k.color {
                        props.push(format!("Color = Color3.new({:.3}, {:.3}, {:.3})", c[0], c[1], c[2]));
                    }
                }
                if !props.is_empty() {
                    let (st, dr) = pk.map(|k| (k.easing_style.label(), k.easing_dir.label())).unwrap_or(("Linear", "Out"));
                    lines.push(format!(
                        "	do local p = findPart({:?}); if p then TweenService:Create(p, TweenInfo.new({:.3}, Enum.EasingStyle.{}, Enum.EasingDirection.{}), {{ {} }}):Play() end end",
                        name, dt, st, dr, props.join(", ")
                    ));
                    emitted = true;
                }
            }
            if emitted {
                lines.push(format!("	task.wait({:.3})", dt));
            }
        }
        lines.push("end".to_string());
        lines.push("if looping then while model.Parent do playOnce() end else playOnce() end".to_string());
        let parent = self.game.doc.dom.get_by_ref(rig_r).map(|i| i.parent()).filter(|p| p.is_some()).unwrap_or(rig_r);
        let script_r = self.game.doc.insert(
            rig_r,
            InstanceBuilder::new("Script")
                .with_name(format!("{cname}_PartPlayback"))
                .with_property("Source", Variant::String(lines.join("\n")))
                .with_property("ScriptGuid", Variant::String(rustudio_core::doc::new_script_guid())),
        );
        let _ = parent;
        self.game.doc.selection = vec![script_r];
        self.info(format!("Exported Luau Part Animation script ({cname}_PartPlayback)."));
    }

    fn save_part_track_folder(&mut self, rig_r: Ref, clip_r: Ref) {
        let cname = self
            .game
            .doc
            .dom
            .get_by_ref(clip_r)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "PartAnimation".into());
        let saves = self.game.doc.find_child(rig_r, "AnimSaves").unwrap_or_else(|| {
            self.game.doc.insert(rig_r, InstanceBuilder::new("Folder").with_name("AnimSaves"))
        });
        let root_folder = self.game.doc.insert(saves, InstanceBuilder::new("Folder").with_name(format!("{cname}_PartTrack")));
        let mut by_target: HashMap<Ref, Vec<PartKeyframe>> = HashMap::new();
        for pk in &self.ui.anim.part_keyframes {
            by_target.entry(pk.target).or_default().push(pk.clone());
        }
        for (target, kfs) in by_target {
            let tname = self.game.doc.dom.get_by_ref(target).map(|i| i.name.clone()).unwrap_or_else(|| "Part".into());
            let pf = self.game.doc.insert(root_folder, InstanceBuilder::new("Folder").with_name(tname));
            self.game.doc.insert(pf, InstanceBuilder::new("ObjectValue").with_name("Target").with_property("Value", Variant::Ref(target)));
            for (idx, k) in kfs.into_iter().enumerate() {
                let mut attrs = rbx_dom_weak::types::Attributes::new();
                attrs.insert("Time".into(), Variant::Float64(k.time as f64));
                attrs.insert("EasingStyle".into(), Variant::String(k.easing_style.label().into()));
                attrs.insert("EasingDirection".into(), Variant::String(k.easing_dir.label().into()));
                if let Some(sz) = k.size {
                    attrs.insert("Size".into(), Variant::Vector3(rbx_dom_weak::types::Vector3::new(sz.x, sz.y, sz.z)));
                }
                if let Some(tr) = k.transparency {
                    attrs.insert("Transparency".into(), Variant::Float64(tr as f64));
                }
                if let Some(c) = k.color {
                    attrs.insert("Color".into(), Variant::Color3(rbx_dom_weak::types::Color3::new(c[0], c[1], c[2])));
                }
                self.game.doc.insert(pf, InstanceBuilder::new("Configuration").with_name(format!("Key_{idx}")).with_property("Attributes", Variant::Attributes(attrs)));
            }
        }
        self.game.doc.selection = vec![root_folder];
        self.info(format!("Saved Part Track Folder under AnimSaves ({cname}_PartTrack)."));
    }

    fn resolve_attach_handle(&self, source_ref: Ref) -> Option<Ref> {
        let inst = self.game.doc.dom.get_by_ref(source_ref)?;
        if rustudio_core::doc::is_a(inst.class.as_str(), "BasePart") {
            return Some(source_ref);
        }
        if let Some(Variant::Ref(pp)) = self.game.doc.prop(source_ref, "PrimaryPart") {
            if pp.is_some() && self.game.doc.exists(pp) && self.game.doc.class_of(pp).is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart")) {
                return Some(pp);
            }
        }
        if let Some(h) = self.game.doc.find_named(source_ref, "Handle") {
            if self.game.doc.class_of(h).is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart")) {
                return Some(h);
            }
        }
        for d in self.game.doc.subtree(source_ref) {
            if d != source_ref && self.game.doc.class_of(d).is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart")) {
                return Some(d);
            }
        }
        None
    }

    fn resolve_limb_grip_xform(&self, target_part: Ref, handle_part: Ref, limb_name: &str) -> (Xform, Xform) {
        let att_name = match limb_name {
            "RightHand" | "Right Arm" => Some("RightGripAttachment"),
            "LeftHand" | "Left Arm" => Some("LeftGripAttachment"),
            "Head" => Some("HatAttachment"),
            "UpperTorso" | "Torso" => Some("BodyBackAttachment"),
            "HumanoidRootPart" => Some("RootAttachment"),
            _ => None,
        };
        let p0_local = att_name
            .and_then(|an| self.game.doc.find_child(target_part, an))
            .map(|a| part_cframe(&self.game.doc, a))
            .unwrap_or_else(|| match limb_name {
                "RightHand" | "LeftHand" => Xform { pos: Vec3::new(0.0, -0.15, 0.0), rot: Mat3::IDENTITY },
                "Right Arm" | "Left Arm" => Xform { pos: Vec3::new(0.0, -1.0, 0.0), rot: Mat3::IDENTITY },
                _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
            });
        let p1_local = att_name
            .and_then(|an| self.game.doc.find_child(handle_part, an))
            .or_else(|| self.game.doc.find_child(handle_part, "GripAttachment"))
            .map(|a| part_cframe(&self.game.doc, a))
            .unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
        (p0_local, p1_local)
    }

    fn find_attached_parts(&self, rig_r: Ref) -> Vec<(Ref, String, String, &'static str)> {
        let core_body = [
            "HumanoidRootPart", "Torso", "UpperTorso", "LowerTorso", "Head",
            "Left Arm", "Right Arm", "Left Leg", "Right Leg",
            "LeftUpperArm", "LeftLowerArm", "LeftHand",
            "RightUpperArm", "RightLowerArm", "RightHand",
            "LeftUpperLeg", "LeftLowerLeg", "LeftFoot",
            "RightUpperLeg", "RightLowerLeg", "RightFoot",
        ];
        let mut out = Vec::new();
        let Some(root_inst) = self.game.doc.dom.get_by_ref(rig_r) else { return out; };
        let mut stack = root_inst.children().to_vec();
        while let Some(cur) = stack.pop() {
            let Some(inst) = self.game.doc.dom.get_by_ref(cur) else { continue };
            if is_anim_data_subtree_class(inst.class.as_str()) { continue; }
            if matches!(inst.class.as_str(), "Motor6D" | "WeldConstraint") {
                if let Some((p0, p1)) = rustudio_core::body::joint_parts(&self.game.doc, cur) {
                    let p0_name = self.game.doc.dom.get_by_ref(p0).map(|i| i.name.clone()).unwrap_or_default();
                    let p1_name = self.game.doc.dom.get_by_ref(p1).map(|i| i.name.clone()).unwrap_or_default();
                    if inst.class == "WeldConstraint" || !core_body.contains(&p1_name.as_str()) {
                        let kind = if inst.class == "Motor6D" { "Motor6D" } else { "WeldConstraint" };
                        out.push((cur, p1_name, p0_name, kind));
                    }
                }
            }
            stack.extend_from_slice(inst.children());
        }
        out
    }

    pub(crate) fn attach_part_to_rig(
        &mut self,
        rig_r: Ref,
        source_ref: Ref,
        target_part: Ref,
        joint_mode: AttachJointMode,
        offset_mode: AttachOffsetMode,
        reparent_into_rig: bool,
        auto_weld_model: bool,
    ) -> Result<Ref, String> {
        if !self.game.doc.exists(rig_r) || !self.game.doc.exists(source_ref) || !self.game.doc.exists(target_part) {
            return Err("Missing rig, source, or target part.".into());
        }
        if source_ref == rig_r || source_ref == target_part || self.game.doc.is_ancestor(source_ref, target_part) {
            return Err("Cannot attach a rig or ancestor to its own descendant.".into());
        }
        let handle_part = self.resolve_attach_handle(source_ref).ok_or_else(|| "Selected item has no BasePart handle.".to_string())?;
        if self.ui.anim.active_pose_rig == Some(rig_r) {
            self.stop_anim_preview();
        }
        let p0_xf = part_cframe(&self.game.doc, target_part);
        let p1_xf = part_cframe(&self.game.doc, handle_part);
        let target_name = self.game.doc.dom.get_by_ref(target_part).map(|i| i.name.clone()).unwrap_or_else(|| "Part".into());
        let handle_name = self.game.doc.dom.get_by_ref(handle_part).map(|i| i.name.clone()).unwrap_or_else(|| "Prop".into());

        let (c0, c1) = match offset_mode {
            AttachOffsetMode::SnapToLimbGrip => {
                let (l0, l1) = self.resolve_limb_grip_xform(target_part, handle_part, &target_name);
                let desired_p1 = rustudio_engine::ltypes::cf_mul(&rustudio_engine::ltypes::cf_mul(&p0_xf, &l0), &rustudio_engine::ltypes::cf_inv(&l1));
                let delta = rustudio_engine::ltypes::cf_mul(&desired_p1, &rustudio_engine::ltypes::cf_inv(&p1_xf));
                let mut changes = Vec::new();
                for d in self.game.doc.subtree(source_ref) {
                    if self.game.doc.class_of(d).is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart")) {
                        let xf = part_cframe(&self.game.doc, d);
                        let moved = if d == handle_part { desired_p1 } else { rustudio_engine::ltypes::cf_mul(&delta, &xf) };
                        changes.push((d, ustr("CFrame"), Variant::CFrame(moved.to_cframe())));
                    }
                }
                self.game.doc.set_props("Snap Part to Limb", changes, None);
                (l0, l1)
            }
            AttachOffsetMode::KeepCurrentOffset => {
                let c0 = rustudio_engine::ltypes::cf_mul(&rustudio_engine::ltypes::cf_inv(&p0_xf), &p1_xf);
                (c0, Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY })
            }
        };

        let mut unanchor = Vec::new();
        let mut sub_parts = Vec::new();
        for d in self.game.doc.subtree(source_ref) {
            if self.game.doc.class_of(d).is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart")) {
                unanchor.push((d, ustr("Anchored"), Variant::Bool(false)));
                if d != handle_part {
                    sub_parts.push(d);
                }
            }
        }
        if !unanchor.is_empty() {
            self.game.doc.set_props("Unanchor Attached Part", unanchor, None);
        }
        if auto_weld_model {
            for sp in sub_parts {
                let already_joined = self.game.doc.dom.get_by_ref(handle_part).is_some_and(|hi| {
                    hi.children().iter().any(|&c| {
                        self.game.doc.class_of(c).is_some_and(|k| rustudio_core::body::is_rigid_joint(&k))
                            && rustudio_core::body::joint_parts(&self.game.doc, c)
                                .is_some_and(|(a, b)| (a == handle_part && b == sp) || (a == sp && b == handle_part))
                    })
                });
                if !already_joined {
                    self.game.doc.insert(
                        handle_part,
                        InstanceBuilder::new("WeldConstraint")
                            .with_name("PartWeld")
                            .with_property("Part0", Variant::Ref(handle_part))
                            .with_property("Part1", Variant::Ref(sp)),
                    );
                }
            }
        }

        if reparent_into_rig && !self.game.doc.is_ancestor(rig_r, source_ref) {
            self.game.doc.reparent(&[source_ref], rig_r);
        }

        let joint_r = match joint_mode {
            AttachJointMode::Motor6D => {
                let mut to_remove = Vec::new();
                for d in self.game.doc.subtree(rig_r) {
                    if self.game.doc.class_of(d).is_some_and(|k| k == "Motor6D") {
                        if let Some((_, b)) = rustudio_core::body::joint_parts(&self.game.doc, d) {
                            if b == handle_part {
                                to_remove.push(d);
                            }
                        }
                    }
                }
                if !to_remove.is_empty() {
                    self.game.doc.remove(&to_remove);
                }
                self.game.doc.insert(
                    target_part,
                    InstanceBuilder::new("Motor6D")
                        .with_name(format!("{target_name}_{handle_name}"))
                        .with_property("Part0", Variant::Ref(target_part))
                        .with_property("Part1", Variant::Ref(handle_part))
                        .with_property("C0", Variant::CFrame(c0.to_cframe()))
                        .with_property("C1", Variant::CFrame(c1.to_cframe())),
                )
            }
            AttachJointMode::WeldConstraint => {
                self.game.doc.insert(
                    target_part,
                    InstanceBuilder::new("WeldConstraint")
                        .with_name(format!("Weld_{handle_name}"))
                        .with_property("Part0", Variant::Ref(target_part))
                        .with_property("Part1", Variant::Ref(handle_part)),
                )
            }
        };

        self.ui.anim.cached_joints = None;
        self.ui.anim.cached_tree = None;
        self.ui.anim.cached_floor_y = None;
        self.ui.anim.active_pose_rig = None;
        if joint_mode == AttachJointMode::Motor6D {
            self.ui.anim.selected_joint = Some(handle_name.clone());
            self.ui.anim.pose_euler_cache = None;
        }
        if let Some(clip_r) = self.ui.anim.clip_ref {
            if self.game.doc.exists(clip_r) {
                self.apply_live_pose(rig_r, clip_r);
            }
        }
        self.info(format!("Attached {handle_name} to {target_name}."));
        Ok(joint_r)
    }

    pub(crate) fn detach_attached_part(&mut self, rig_r: Ref, joint_r: Ref, reparent_to_workspace: bool) {
        if self.ui.anim.active_pose_rig == Some(rig_r) {
            self.stop_anim_preview();
        }
        let p1 = rustudio_core::body::joint_parts(&self.game.doc, joint_r).map(|(_, b)| b);
        self.game.doc.remove(&[joint_r]);
        if reparent_to_workspace {
            if let (Some(part_r), Some(ws)) = (p1, self.game.doc.workspace()) {
                let mut move_root = part_r;
                if let Some(parent) = self.game.doc.dom.get_by_ref(part_r).map(|i| i.parent()) {
                    if parent != rig_r && self.game.doc.dom.get_by_ref(parent).is_some_and(|pi| pi.parent() == rig_r && matches!(pi.class.as_str(), "Model" | "Tool" | "Accessory")) {
                        move_root = parent;
                    }
                }
                if self.game.doc.exists(move_root) {
                    self.game.doc.reparent(&[move_root], ws);
                }
            }
        }
        self.ui.anim.cached_joints = None;
        self.ui.anim.cached_tree = None;
        self.ui.anim.cached_floor_y = None;
        if let Some(part_r) = p1 {
            if let Some(name) = self.game.doc.dom.get_by_ref(part_r).map(|i| &i.name) {
                if self.ui.anim.selected_joint.as_deref() == Some(name.as_str()) {
                    self.ui.anim.selected_joint = None;
                }
            }
        }
        if let Some(clip_r) = self.ui.anim.clip_ref {
            if self.game.doc.exists(clip_r) {
                self.apply_live_pose(rig_r, clip_r);
            }
        }
        self.info("Detached part from rig.");
    }

    fn attach_part_panel_ui(&mut self, ui: &mut egui::Ui) {
        let rigs = self.anim_cached_rigs();
        let rig_r = self.ui.anim.rig_ref.or_else(|| rigs.first().map(|(r, _)| *r));
        let Some(rig_r) = rig_r.filter(|r| self.game.doc.exists(*r)) else {
            ui.label(RichText::new("Select or spawn a character rig first.").small().color(anim_pal().text_dim));
            return;
        };

        let sel_candidate = self.game.doc.selection.iter().copied().find(|&r| {
            r != rig_r
                && !self.game.doc.is_ancestor(rig_r, r)
                && self.game.doc.class_of(r).is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart") || matches!(c.as_str(), "Model" | "Tool" | "Accessory"))
        });
        if self.ui.anim.attach_source_ref.is_none_or(|r| !self.game.doc.exists(r)) {
            self.ui.anim.attach_source_ref = sel_candidate;
        }

        ui.horizontal_wrapped(|ui| {
            let src_name = self.ui.anim.attach_source_ref.and_then(|r| self.game.doc.dom.get_by_ref(r)).map(|i| i.name.clone()).unwrap_or_else(|| "(Select Part/Weapon)".into());
            ui.label(RichText::new(format!("Part: {src_name}")).small().strong());
            if ui.add_enabled(sel_candidate.is_some(), egui::Button::new("Use Selected").small()).clicked() {
                self.ui.anim.attach_source_ref = sel_candidate;
            }
        });

        let is_r15 = self.game.doc.find_named(rig_r, "UpperTorso").is_some();
        let limbs: &[&str] = if is_r15 {
            &["RightHand", "LeftHand", "Head", "UpperTorso", "LowerTorso", "HumanoidRootPart"]
        } else {
            &["Right Arm", "Left Arm", "Head", "Torso", "HumanoidRootPart"]
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Target:").small());
            for &limb in limbs {
                if ui.selectable_label(self.ui.anim.attach_custom_part.is_none() && self.ui.anim.attach_target_limb == limb, limb).clicked() {
                    self.ui.anim.attach_target_limb = limb.to_string();
                    self.ui.anim.attach_custom_part = None;
                }
            }
            if let Some(custom_p) = self.game.doc.selection.iter().copied().find(|&r| self.game.doc.class_of(r).is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart"))) {
                if ui.small_button("Pick Selected Target").clicked() {
                    self.ui.anim.attach_custom_part = Some(custom_p);
                }
            }
        });

        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.ui.anim.attach_joint_mode, AttachJointMode::Motor6D, "Motor6D (Animatable)");
            ui.selectable_value(&mut self.ui.anim.attach_joint_mode, AttachJointMode::WeldConstraint, "WeldConstraint (Rigid)");
            ui.selectable_value(&mut self.ui.anim.attach_offset_mode, AttachOffsetMode::KeepCurrentOffset, "Keep Offset");
            ui.selectable_value(&mut self.ui.anim.attach_offset_mode, AttachOffsetMode::SnapToLimbGrip, "Snap to Grip");
        });

        let target_part = self.ui.anim.attach_custom_part.filter(|r| self.game.doc.exists(*r))
            .or_else(|| self.game.doc.find_named(rig_r, &self.ui.anim.attach_target_limb));
        let can_attach = self.ui.anim.attach_source_ref.is_some() && target_part.is_some();
        ui.horizontal(|ui| {
            if ui.add_enabled(can_attach, egui::Button::new("Attach to Limb / Part")).clicked() {
                if let (Some(src), Some(tgt)) = (self.ui.anim.attach_source_ref, target_part) {
                    if let Err(e) = self.attach_part_to_rig(
                        rig_r,
                        src,
                        tgt,
                        self.ui.anim.attach_joint_mode,
                        self.ui.anim.attach_offset_mode,
                        self.ui.anim.attach_reparent_into_rig,
                        self.ui.anim.attach_auto_weld_model_parts,
                    ) {
                        self.warn(e);
                    }
                }
            }
        });

        let attached = self.find_attached_parts(rig_r);
        if !attached.is_empty() {
            ui.separator();
            for (jr, p1, p0, kind) in attached {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{p1} -> {p0} ({kind})")).small());
                    if ui.small_button("Detach").clicked() {
                        self.detach_attached_part(rig_r, jr, true);
                    }
                });
            }
        }
    }
}

fn eval_channel<T: Copy>(kfs: &[(f32, T, PoseEasingStyle, PoseEasingDirection)], t: f32, lerp_fn: impl Fn(T, T, f32) -> T) -> T {
    if kfs.len() == 1 || t <= kfs[0].0 {
        return kfs[0].1;
    }
    let last = kfs.len() - 1;
    if t >= kfs[last].0 {
        return kfs[last].1;
    }
    for w in kfs.windows(2) {
        let (t0, v0, st, dr) = w[0];
        let (t1, v1, _, _) = w[1];
        if t >= t0 && t <= t1 {
            let span = (t1 - t0).max(1e-5);
            let alpha = ((t - t0) / span).clamp(0.0, 1.0);
            let s = evaluate_easing(alpha, st, dr);
            return lerp_fn(v0, v1, s);
        }
    }
    kfs[last].1
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::BinaryString;
    use rbx_dom_weak::WeakDom;

    fn encode_float_curve(keys: &[(f32, f32, u8)]) -> Variant {
        let n = keys.len() as u32;
        let mut buf = Vec::with_capacity(16 + keys.len() * 18);
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&n.to_le_bytes());
        for &(_, v, mode) in keys {
            buf.extend_from_slice(&(mode as u16).to_le_bytes());
            buf.extend_from_slice(&v.to_le_bytes());
            buf.extend_from_slice(&0.0f32.to_le_bytes());
            buf.extend_from_slice(&0.0f32.to_le_bytes());
        }
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&n.to_le_bytes());
        for &(t, _, _) in keys {
            let tick = (t * 2400.0).round() as i32;
            buf.extend_from_slice(&tick.to_le_bytes());
        }
        Variant::BinaryString(BinaryString::from(buf))
    }

    fn encode_rotation_curve(keys: &[(f32, Quat, u8)]) -> Variant {
        let n = keys.len() as u32;
        let mut buf = Vec::with_capacity(16 + keys.len() * 29);
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&n.to_le_bytes());
        for &(_, q, mode) in keys {
            buf.push((mode & 3) | 12);
            buf.extend_from_slice(&q.x.to_le_bytes());
            buf.extend_from_slice(&q.y.to_le_bytes());
            buf.extend_from_slice(&q.z.to_le_bytes());
            buf.extend_from_slice(&q.w.to_le_bytes());
            buf.extend_from_slice(&0.0f32.to_le_bytes());
            buf.extend_from_slice(&0.0f32.to_le_bytes());
        }
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&n.to_le_bytes());
        for &(t, _, _) in keys {
            let tick = (t * 2400.0).round() as i32;
            buf.extend_from_slice(&tick.to_le_bytes());
        }
        Variant::BinaryString(BinaryString::from(buf))
    }

    fn encode_marker_curve(markers: &[(f32, &str)]) -> Variant {
        let n = markers.len() as u32;
        let mut buf = Vec::new();
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&n.to_le_bytes());
        for &(_, val) in markers {
            buf.extend_from_slice(val.as_bytes());
            buf.push(0);
        }
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&n.to_le_bytes());
        for &(t, _) in markers {
            let tick = (t * 2400.0).round() as i32;
            buf.extend_from_slice(&tick.to_le_bytes());
        }
        Variant::BinaryString(BinaryString::from(buf))
    }

    fn test_doc() -> (Document, Ref) {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let ws = dom.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace"));
        let doc = Document::from_play_dom(dom, String::new());
        (doc, ws)
    }

    #[test]
    fn nested_r6_pose_extraction_and_joint_aliases() {
        let (mut doc, ws) = test_doc();
        let kfs = doc.dom.insert(ws, InstanceBuilder::new("KeyframeSequence").with_name("BestWalkAnimR6"));

        let kf0 = doc.dom.insert(
            kfs,
            InstanceBuilder::new("Keyframe")
                .with_name("Keyframe")
                .with_property("Time", Variant::Float32(0.0)),
        );
        // HumanoidRootPart has Weight = 0.0 (structural passthrough)
        let hrp0 = doc.dom.insert(
            kf0,
            InstanceBuilder::new("Pose")
                .with_name("HumanoidRootPart")
                .with_property("Weight", Variant::Float32(0.0)),
        );
        // Torso has Weight omitted (must default to 1.0)
        let torso0 = doc.dom.insert(
            hrp0,
            InstanceBuilder::new("Pose")
                .with_name("Torso")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(0.0, 0.2, 0.0), Vec3::new(5.0, 0.0, 0.0)).to_cframe())),
        );
        for (name, deg) in [
            ("Head", Vec3::new(2.0, 0.0, 0.0)),
            ("Left Arm", Vec3::new(-30.0, 0.0, 0.0)),
            ("Right Arm", Vec3::new(30.0, 0.0, 0.0)),
            ("Left Leg", Vec3::new(25.0, 0.0, 0.0)),
            ("Right Leg", Vec3::new(-25.0, 0.0, 0.0)),
        ] {
            doc.dom.insert(
                torso0,
                InstanceBuilder::new("Pose")
                    .with_name(name)
                    .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::ZERO, deg).to_cframe())),
            );
        }
        // Duplicate Weight = 0.0 pose of same name must not clobber active Right Arm pose
        doc.dom.insert(
            torso0,
            InstanceBuilder::new("Pose")
                .with_name("Right Arm")
                .with_property("Weight", Variant::Float32(0.0)),
        );

        let kf1 = doc.dom.insert(
            kfs,
            InstanceBuilder::new("Keyframe")
                .with_name("Keyframe")
                .with_property("Time", Variant::Float32(0.5)),
        );
        let hrp1 = doc.dom.insert(kf1, InstanceBuilder::new("Pose").with_name("HumanoidRootPart").with_property("Weight", Variant::Float32(0.0)));
        let torso1 = doc.dom.insert(hrp1, InstanceBuilder::new("Pose").with_name("Torso"));
        // Also test Motor6D name ("Right Shoulder") matching Part1 name ("Right Arm")
        doc.dom.insert(
            torso1,
            InstanceBuilder::new("Pose")
                .with_name("Right Shoulder")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::ZERO, Vec3::new(-45.0, 0.0, 0.0)).to_cframe())),
        );

        let frames = read_keyframes(&doc, kfs);
        assert_eq!(frames.len(), 2);
        for name in ["Torso", "Head", "Left Arm", "Right Arm", "Left Leg", "Right Leg"] {
            let p = frames[0].poses.get(name).unwrap_or_else(|| panic!("missing pose {name}"));
            assert!(p.weight > 0.0, "{name} should default to Weight 1.0");
        }
        assert_eq!(frames[0].poses["HumanoidRootPart"].weight, 0.0);
        assert!((frames[0].poses["Right Arm"].xform.orientation_deg().x - 30.0).abs() < 0.1);

        // Motor6D alias lookup resolves "Right Shoulder" when querying Part1 "Right Arm"
        let p_alias = lookup_joint_value(&frames[1].poses, "Right Arm", Some("Right Shoulder")).unwrap();
        assert!((p_alias.xform.orientation_deg().x - (-45.0)).abs() < 0.1);
    }

    #[test]
    fn nested_r15_pose_extraction() {
        let (mut doc, ws) = test_doc();
        let kfs = doc.dom.insert(ws, InstanceBuilder::new("KeyframeSequence").with_name("WalkR15"));
        let kf = doc.dom.insert(kfs, InstanceBuilder::new("Keyframe").with_property("Time", Variant::Float32(0.25)));
        let hrp = doc.dom.insert(kf, InstanceBuilder::new("Pose").with_name("HumanoidRootPart").with_property("Weight", Variant::Float32(0.0)));
        let lt = doc.dom.insert(hrp, InstanceBuilder::new("Pose").with_name("LowerTorso"));
        let ut = doc.dom.insert(lt, InstanceBuilder::new("Pose").with_name("UpperTorso"));
        let lua = doc.dom.insert(ut, InstanceBuilder::new("Pose").with_name("LeftUpperArm"));
        let lla = doc.dom.insert(lua, InstanceBuilder::new("Pose").with_name("LeftLowerArm"));
        doc.dom.insert(
            lla,
            InstanceBuilder::new("Pose")
                .with_name("LeftHand")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::ZERO, Vec3::new(0.0, 20.0, 0.0)).to_cframe())),
        );

        let frames = read_keyframes(&doc, kfs);
        assert_eq!(frames.len(), 1);
        for limb in ["LowerTorso", "UpperTorso", "LeftUpperArm", "LeftLowerArm", "LeftHand"] {
            assert!(frames[0].poses.contains_key(limb), "missing R15 limb {limb}");
        }
        assert!((frames[0].poses["LeftHand"].xform.orientation_deg().y - 20.0).abs() < 0.1);
    }


    #[test]
    fn bone_rig_discovery_and_mixamo_prefix_lookup() {
        let (mut doc, ws) = test_doc();
        let root = doc.dom.root_ref();
        let rep = doc.dom.insert(root, InstanceBuilder::new("ReplicatedStorage").with_name("ReplicatedStorage"));

        // Skinned GLB-style Bone rig (no Motor6D, only MeshPart -> Bone hierarchy)
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Granny"));
        let mesh = doc.dom.insert(model, InstanceBuilder::new("MeshPart").with_name("Body"));
        let hips = doc.dom.insert(mesh, InstanceBuilder::new("Bone").with_name("mixamorig:Hips"));
        let spine = doc.dom.insert(hips, InstanceBuilder::new("Bone").with_name("mixamorig:Spine"));
        let head = doc.dom.insert(spine, InstanceBuilder::new("Bone").with_name("mixamorig:Head"));

        assert!(is_rig_model(&doc, model), "Bone-only skinned rig must be recognized");
        let joints = rig_joints(&doc, model);
        assert_eq!(joints.len(), 3, "rig_joints must discover all 3 Bones");
        assert!(joints.iter().all(|j| j.is_bone));
        assert_eq!(joints[0].motor, hips);
        assert_eq!(joints[0].part0_name, "Body");
        assert_eq!(joints[1].motor, spine);
        assert_eq!(joints[1].part0_name, "mixamorig:Hips");
        assert_eq!(joints[2].motor, head);
        assert_eq!(joints[2].part0_name, "mixamorig:Spine");

        // Clip stored in ReplicatedStorage must still be discovered by find_clips
        let kfs = doc.dom.insert(rep, InstanceBuilder::new("KeyframeSequence").with_name("GrannyWalk"));
        let kf0 = doc.dom.insert(kfs, InstanceBuilder::new("Keyframe").with_property("Time", Variant::Float32(0.0)));
        doc.dom.insert(
            kf0,
            InstanceBuilder::new("Pose")
                .with_name("Head")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::ZERO, Vec3::new(15.0, 0.0, 0.0)).to_cframe())),
        );
        let clips = find_clips(&doc, Some(model));
        assert!(clips.iter().any(|(r, _)| *r == kfs), "find_clips must discover clips in ReplicatedStorage");

        let frames = read_keyframes(&doc, kfs);
        let eval = evaluate_clip(&frames, 0.0);
        // Prefix-stripped fallback matches "mixamorig:Head" against "Head"
        let head_xf = lookup_joint_value(&eval, "mixamorig:Head", None).expect("prefix-stripped match");
        assert!((head_xf.orientation_deg().x - 15.0).abs() < 0.2);
    }

    #[test]
    fn curve_animation_v2_rotation_and_nan_safety() {
        // Version 2 RotationCurve must decode cleanly (not be dropped)
        let q = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        let mut buf = Vec::new();
        buf.extend_from_slice(&2u32.to_le_bytes()); // version 2
        buf.extend_from_slice(&1u32.to_le_bytes()); // count 1
        buf.push(1 | 12);
        buf.extend_from_slice(&q.x.to_le_bytes());
        buf.extend_from_slice(&q.y.to_le_bytes());
        buf.extend_from_slice(&q.z.to_le_bytes());
        buf.extend_from_slice(&q.w.to_le_bytes());
        buf.extend_from_slice(&0.0f32.to_le_bytes());
        buf.extend_from_slice(&0.0f32.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&1200i32.to_le_bytes());
        let keys = decode_rotation_curve(&buf);
        assert_eq!(keys.len(), 1);
        assert!((keys[0].t - 0.5).abs() < 1e-4);

        // NaN pose sanitization in slerp_xform must never propagate NaN
        let bad = Xform {
            pos: Vec3::splat(f32::NAN),
            rot: Mat3::from_cols_array(&[f32::NAN; 9]),
        };
        let good = Xform {
            pos: Vec3::new(1.0, 2.0, 3.0),
            rot: Mat3::IDENTITY,
        };
        let res = slerp_xform(bad, good, 0.5);
        assert!(res.pos.is_finite());
        assert!(res.rot.is_finite());
    }

    #[test]
    fn curve_animation_discovery_and_evaluation() {
        let (mut doc, ws) = test_doc();
        let folder = doc.dom.insert(ws, InstanceBuilder::new("Folder").with_name("BestRunAnimR6"));
        let ca = doc.dom.insert(folder, InstanceBuilder::new("CurveAnimation").with_name("RunCurve"));

        let hrp = doc.dom.insert(ca, InstanceBuilder::new("Folder").with_name("HumanoidRootPart"));
        let torso = doc.dom.insert(hrp, InstanceBuilder::new("Folder").with_name("Torso"));
        let pos_curve = doc.dom.insert(torso, InstanceBuilder::new("Vector3Curve").with_name("Position"));
        doc.dom.insert(
            pos_curve,
            InstanceBuilder::new("FloatCurve")
                .with_name("Y")
                .with_property("ValuesAndTimes", encode_float_curve(&[(0.0, 0.0, 1), (0.5, 1.0, 1)])),
        );
        let rot_curve = doc.dom.insert(
            torso,
            InstanceBuilder::new("EulerRotationCurve")
                .with_name("Rotation")
                .with_property("RotationOrder", Variant::Enum(Enum::from_u32(0))),
        );
        doc.dom.insert(
            rot_curve,
            InstanceBuilder::new("FloatCurve")
                .with_name("X")
                .with_property(
                    "ValuesAndTimes",
                    encode_float_curve(&[(0.0, 0.0, 1), (0.5, std::f32::consts::FRAC_PI_2, 1)]),
                ),
        );

        let rarm = doc.dom.insert(torso, InstanceBuilder::new("Folder").with_name("Right Arm"));
        doc.dom.insert(
            rarm,
            InstanceBuilder::new("RotationCurve")
                .with_name("Rotation")
                .with_property(
                    "ValuesAndTimes",
                    encode_rotation_curve(&[
                        (0.0, Quat::IDENTITY, 1),
                        (0.5, Quat::from_rotation_x(std::f32::consts::FRAC_PI_4), 1),
                    ]),
                ),
        );

        doc.dom.insert(
            ca,
            InstanceBuilder::new("MarkerCurve")
                .with_name("Footstep")
                .with_property("ValuesAndTimes", encode_marker_curve(&[(0.5, "Right")])),
        );

        let clips = find_clips(&doc, None);
        assert!(clips.iter().any(|(r, _)| *r == ca), "find_clips must discover CurveAnimation");

        let frames = read_keyframes(&doc, ca);
        assert_eq!(frames.len(), 2);
        assert!((frames[0].time - 0.0).abs() < 1e-4);
        assert!((frames[1].time - 0.5).abs() < 1e-4);
        assert!((frames[1].poses["Torso"].xform.pos.y - 1.0).abs() < 1e-4);
        assert!((frames[1].poses["Torso"].xform.orientation_deg().x - 90.0).abs() < 0.2);
        assert!((frames[1].poses["Right Arm"].xform.orientation_deg().x - 45.0).abs() < 0.2);
        assert_eq!(frames[1].markers.len(), 1);
        assert_eq!(frames[1].markers[0].name, "Footstep");
        assert_eq!(frames[1].markers[0].value, "Right");

        let mid = evaluate_clip(&frames, 0.25);
        assert!((mid["Torso"].pos.y - 0.5).abs() < 1e-3);
        assert!((mid["Right Arm"].orientation_deg().x - 22.5).abs() < 0.5);
    }

    #[test]
    fn pose_mirror_joint_names_and_xform_math() {
        // R6 naming
        assert_eq!(mirror_joint_name("Left Arm").as_deref(), Some("Right Arm"));
        assert_eq!(mirror_joint_name("Right Arm").as_deref(), Some("Left Arm"));
        assert_eq!(mirror_joint_name("Left Leg").as_deref(), Some("Right Leg"));
        assert_eq!(mirror_joint_name("Right Shoulder").as_deref(), Some("Left Shoulder"));
        // R15 naming
        assert_eq!(mirror_joint_name("LeftUpperArm").as_deref(), Some("RightUpperArm"));
        assert_eq!(mirror_joint_name("RightHand").as_deref(), Some("LeftHand"));
        assert_eq!(mirror_joint_name("LeftFoot").as_deref(), Some("RightFoot"));
        // Mixamo / Blender naming
        assert_eq!(mirror_joint_name("mixamorig:LeftForeArm").as_deref(), Some("mixamorig:RightForeArm"));
        assert_eq!(mirror_joint_name("Hand.L").as_deref(), Some("Hand.R"));
        assert_eq!(mirror_joint_name("Thigh_R").as_deref(), Some("Thigh_L"));
        assert_eq!(mirror_joint_name("L_Shoulder").as_deref(), Some("R_Shoulder"));
        // Center joints return None
        assert_eq!(mirror_joint_name("Head"), None);
        assert_eq!(mirror_joint_name("Torso"), None);
        assert_eq!(mirror_joint_name("HumanoidRootPart"), None);

        // Xform mirroring: X pos negated, Y/Z pos preserved; X rot preserved, Y/Z rot negated
        let orig = Xform::from_orientation_deg(
            Vec3::new(1.5, -0.5, 2.0),
            Vec3::new(30.0, 20.0, -15.0),
        );
        let mir = mirror_xform_lr(orig);
        assert!((mir.pos.x - (-1.5)).abs() < 1e-4);
        assert!((mir.pos.y - (-0.5)).abs() < 1e-4);
        assert!((mir.pos.z - 2.0).abs() < 1e-4);
        // Check pure-axis rotations cleanly
        let rx = mirror_xform_lr(Xform::from_orientation_deg(Vec3::ZERO, Vec3::new(40.0, 0.0, 0.0)));
        assert!((rx.orientation_deg().x - 40.0).abs() < 0.2);
        let ry = mirror_xform_lr(Xform::from_orientation_deg(Vec3::ZERO, Vec3::new(0.0, 35.0, 0.0)));
        assert!((ry.orientation_deg().y - (-35.0)).abs() < 0.2);
        let rz = mirror_xform_lr(Xform::from_orientation_deg(Vec3::ZERO, Vec3::new(0.0, 0.0, -25.0)));
        assert!((rz.orientation_deg().z - 25.0).abs() < 0.2);

        // Full pose map swap (Left Arm <-> Right Arm + Head mirrored in place)
        let mut poses = HashMap::new();
        poses.insert("Left Arm".to_string(), Xform::from_orientation_deg(Vec3::new(1.0, 0.0, 0.0), Vec3::new(45.0, 10.0, 0.0)));
        poses.insert("Head".to_string(), Xform::from_orientation_deg(Vec3::ZERO, Vec3::new(0.0, 25.0, 0.0)));
        let mirrored_map = mirror_pose_map(&poses);
        assert!(mirrored_map.contains_key("Right Arm"));
        assert!(!mirrored_map.contains_key("Left Arm"));
        assert!((mirrored_map["Right Arm"].pos.x - (-1.0)).abs() < 1e-4);
        assert!((mirrored_map["Head"].orientation_deg().y - (-25.0)).abs() < 0.2);
    }

    #[test]
    fn keyframe_retiming_snap_and_reverse_clip() {
        let (mut doc, ws) = test_doc();
        let kfs = doc.dom.insert(ws, InstanceBuilder::new("KeyframeSequence").with_name("TestSeq"));
        let kf0 = doc.dom.insert(
            kfs,
            InstanceBuilder::new("Keyframe").with_property("Time", Variant::Float32(0.0)),
        );
        doc.dom.insert(
            kf0,
            InstanceBuilder::new("Pose")
                .with_name("Head")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::ZERO, Vec3::new(10.0, 0.0, 0.0)).to_cframe())),
        );
        let kf1 = doc.dom.insert(
            kfs,
            InstanceBuilder::new("Keyframe").with_property("Time", Variant::Float32(0.5)),
        );
        doc.dom.insert(
            kf1,
            InstanceBuilder::new("Pose")
                .with_name("Head")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::ZERO, Vec3::new(40.0, 0.0, 0.0)).to_cframe())),
        );
        let kf2 = doc.dom.insert(
            kfs,
            InstanceBuilder::new("Keyframe").with_property("Time", Variant::Float32(1.0)),
        );
        doc.dom.insert(
            kf2,
            InstanceBuilder::new("Pose")
                .with_name("Head")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::ZERO, Vec3::new(80.0, 0.0, 0.0)).to_cframe())),
        );

        // Retime kf1 to 0.34s with 30 FPS snap -> frame 10 -> 10/30 = 0.3333s
        let snapped = retime_keyframe_in_doc(&mut doc, kf1, 0.34, 30, true);
        assert!((snapped - (10.0 / 30.0)).abs() < 1e-3);
        let after_retime = read_keyframes(&doc, kfs);
        assert!((after_retime[1].time - snapped).abs() < 1e-3);

        // Reverse clip: 0.0 -> 1.0, 0.3333 -> 0.6667, 1.0 -> 0.0
        assert!(reverse_clip_in_doc(&mut doc, kfs));
        let rev = read_keyframes(&doc, kfs);
        assert_eq!(rev.len(), 3);
        assert!((rev[0].time - 0.0).abs() < 1e-3);
        assert!((rev[0].poses["Head"].xform.orientation_deg().x - 80.0).abs() < 0.2);
        assert!((rev[1].time - (1.0 - snapped)).abs() < 1e-3);
        assert!((rev[1].poses["Head"].xform.orientation_deg().x - 40.0).abs() < 0.2);
        assert!((rev[2].time - 1.0).abs() < 1e-3);
        assert!((rev[2].poses["Head"].xform.orientation_deg().x - 10.0).abs() < 0.2);
    }

    #[test]
    fn ping_pong_playback_and_fps_frame_snapping() {
        // FPS frame snapping
        assert!((snap_time_to_fps(0.51, 30, true) - 0.5).abs() < 1e-3);
        assert!((snap_time_to_fps(0.251, 60, true) - 0.25).abs() < 1e-3);
        assert!((snap_time_to_fps(0.514, 30, false) - 0.51).abs() < 1e-4);
        assert_eq!(time_to_frame(0.5, 30), 15);
        assert_eq!(time_to_frame(1.0, 60), 60);
        assert_eq!(time_to_frame(0.5, 24), 12);

        // Normal forward loop wraps around
        let (t, rev, playing) = advance_playback_time(0.9, 0.2, 1.0, 1.0, true, false, false);
        assert!((t - 0.1).abs() < 1e-4 && !rev && playing);

        // Normal non-loop stops at duration
        let (t, rev, playing) = advance_playback_time(0.9, 0.2, 1.0, 1.0, false, false, false);
        assert!((t - 1.0).abs() < 1e-4 && !rev && !playing);

        // Ping-pong bounces at duration and reverses
        let (t, rev, playing) = advance_playback_time(0.85, 0.25, 1.0, 1.0, true, true, false);
        assert!((t - 0.9).abs() < 1e-4 && rev && playing);

        // Ping-pong with loop bounces back at 0.0
        let (t, rev, playing) = advance_playback_time(0.1, 0.25, 1.0, 1.0, true, true, true);
        assert!((t - 0.15).abs() < 1e-4 && !rev && playing);

        // Ping-pong without loop stops cleanly at 0.0
        let (t, rev, playing) = advance_playback_time(0.1, 0.25, 1.0, 1.0, false, true, true);
        assert!((t - 0.0).abs() < 1e-4 && !rev && !playing);
    }

    #[test]
    fn bone_alias_lookup_and_evaluation_preserves_rest_cframe() {
        let mut evaluated: HashMap<String, Xform> = HashMap::new();
        let rot45 = Xform::from_orientation_deg(Vec3::new(0.1, 0.2, 0.3), Vec3::new(0.0, 45.0, 0.0));
        evaluated.insert("mixamorig1:Hips".to_string(), rot45);
        evaluated.insert("Armature|Spine".to_string(), rot45);
        evaluated.insert("Armature/Head".to_string(), rot45);
        evaluated.insert("DEF-thigh.L".to_string(), rot45);

        assert!(lookup_joint_value(&evaluated, "Hips", None).is_some());
        assert!(lookup_joint_value(&evaluated, "MixamoRig_Hips", None).is_some());
        assert!(lookup_joint_value(&evaluated, "Spine", None).is_some());
        assert!(lookup_joint_value(&evaluated, "Head", None).is_some());
        assert!(lookup_joint_value(&evaluated, "thigh.L", None).is_some());

        // Verify Bone rig discovery + KeyframeSequence evaluation writes only Bone.Transform
        // and leaves Bone.CFrame rest pose completely intact.
        let mut doc = Document::empty();
        let root = doc.dom.root_ref();
        let ws = doc.dom.insert(root, InstanceBuilder::new("Workspace"));
        let rig = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("GrannyMesh"));
        let mp = doc.dom.insert(rig, InstanceBuilder::new("MeshPart").with_name("GrannyBody"));
        let rest_cf = Xform::from_orientation_deg(Vec3::new(0.0, 1.5, 0.0), Vec3::new(90.0, 0.0, 0.0)).to_cframe();
        let bone = doc.dom.insert(
            mp,
            InstanceBuilder::new("Bone")
                .with_name("Hips")
                .with_property("CFrame", Variant::CFrame(rest_cf)),
        );
        let kfs = doc.dom.insert(rig, InstanceBuilder::new("KeyframeSequence").with_name("Walk"));
        let kf0 = doc.dom.insert(kfs, InstanceBuilder::new("Keyframe").with_property("Time", Variant::Float32(0.0)));
        let pose_cf = rot45.to_cframe();
        doc.dom.insert(
            kf0,
            InstanceBuilder::new("Pose")
                .with_name("mixamorig:Hips")
                .with_property("CFrame", Variant::CFrame(pose_cf))
                .with_property("Weight", Variant::Float32(1.0)),
        );

        let joints = rig_joints(&doc, rig);
        assert_eq!(joints.len(), 1);
        assert!(joints[0].is_bone && joints[0].motor == bone);
        let kfs_data = read_keyframes(&doc, kfs);
        let eval = evaluate_clip(&kfs_data, 0.0);
        let resolved = lookup_joint_value(&eval, &joints[0].part1_name, None).copied().unwrap();
        doc.set_prop_live(bone, ustr("Transform"), Variant::CFrame(resolved.to_cframe()));

        // Bone.CFrame must be untouched; Bone.Transform must equal resolved pose.
        let Some(Variant::CFrame(cf_after)) = doc.prop(bone, "CFrame") else {
            panic!("missing Bone.CFrame");
        };
        let Some(Variant::CFrame(tr_after)) = doc.prop(bone, "Transform") else {
            panic!("missing Bone.Transform");
        };
        assert!((cf_after.position.y - 1.5).abs() < 1e-4);
        assert!((tr_after.position.x - 0.1).abs() < 1e-4);
        assert!((tr_after.position.y - 0.2).abs() < 1e-4);
        assert!((tr_after.position.z - 0.3).abs() < 1e-4);
    }

    #[test]
    fn playback_apply_pose_updates_r6_part1_cframes_across_frames() {
        let (mut doc, ws) = test_doc();
        let rig = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Rig R6"));
        doc.dom.insert(rig, InstanceBuilder::new("Humanoid").with_name("Humanoid"));

        let hrp = doc.dom.insert(
            rig,
            InstanceBuilder::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(0.0, 3.0, 0.0), Vec3::ZERO).to_cframe())),
        );
        let torso = doc.dom.insert(
            rig,
            InstanceBuilder::new("Part")
                .with_name("Torso")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(0.0, 3.0, 0.0), Vec3::ZERO).to_cframe())),
        );
        let head = doc.dom.insert(
            rig,
            InstanceBuilder::new("Part")
                .with_name("Head")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(0.0, 4.5, 0.0), Vec3::ZERO).to_cframe())),
        );
        let r_arm = doc.dom.insert(
            rig,
            InstanceBuilder::new("Part")
                .with_name("Right Arm")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(1.5, 3.0, 0.0), Vec3::ZERO).to_cframe())),
        );
        let l_arm = doc.dom.insert(
            rig,
            InstanceBuilder::new("Part")
                .with_name("Left Arm")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(-1.5, 3.0, 0.0), Vec3::ZERO).to_cframe())),
        );
        let r_leg = doc.dom.insert(
            rig,
            InstanceBuilder::new("Part")
                .with_name("Right Leg")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(0.5, 1.0, 0.0), Vec3::ZERO).to_cframe())),
        );
        let l_leg = doc.dom.insert(
            rig,
            InstanceBuilder::new("Part")
                .with_name("Left Leg")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(-0.5, 1.0, 0.0), Vec3::ZERO).to_cframe())),
        );

        let add_motor = |doc: &mut Document, parent: Ref, name: &str, p0: Ref, p1: Ref, c0: Vec3, c1: Vec3| {
            doc.dom.insert(
                parent,
                InstanceBuilder::new("Motor6D")
                    .with_name(name)
                    .with_property("Part0", Variant::Ref(p0))
                    .with_property("Part1", Variant::Ref(p1))
                    .with_property("C0", Variant::CFrame(Xform::from_orientation_deg(c0, Vec3::ZERO).to_cframe()))
                    .with_property("C1", Variant::CFrame(Xform::from_orientation_deg(c1, Vec3::ZERO).to_cframe())),
            )
        };
        add_motor(&mut doc, hrp, "RootJoint", hrp, torso, Vec3::ZERO, Vec3::ZERO);
        add_motor(&mut doc, torso, "Neck", torso, head, Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, -0.5, 0.0));
        add_motor(&mut doc, torso, "Right Shoulder", torso, r_arm, Vec3::new(1.5, 0.5, 0.0), Vec3::new(0.0, 0.5, 0.0));
        add_motor(&mut doc, torso, "Left Shoulder", torso, l_arm, Vec3::new(-1.5, 0.5, 0.0), Vec3::new(0.0, 0.5, 0.0));
        add_motor(&mut doc, torso, "Right Hip", torso, r_leg, Vec3::new(0.5, -1.0, 0.0), Vec3::new(0.0, 1.0, 0.0));
        add_motor(&mut doc, torso, "Left Hip", torso, l_leg, Vec3::new(-0.5, -1.0, 0.0), Vec3::new(0.0, 1.0, 0.0));

        // 2-keyframe walk cycle
        let kfs = doc.dom.insert(rig, InstanceBuilder::new("KeyframeSequence").with_name("WalkTest"));
        let kf0 = doc.dom.insert(kfs, InstanceBuilder::new("Keyframe").with_property("Time", Variant::Float32(0.0)));
        let kf1 = doc.dom.insert(kfs, InstanceBuilder::new("Keyframe").with_property("Time", Variant::Float32(0.5)));
        for (kf, sign) in [(kf0, 1.0f32), (kf1, -1.0f32)] {
            for (limb, deg) in [
                ("Torso", Vec3::new(0.0, 10.0 * sign, 0.0)),
                ("Head", Vec3::new(12.0 * sign, 0.0, 0.0)),
                ("Right Arm", Vec3::new(45.0 * sign, 0.0, 0.0)),
                ("Left Arm", Vec3::new(-45.0 * sign, 0.0, 0.0)),
                ("Right Leg", Vec3::new(-35.0 * sign, 0.0, 0.0)),
                ("Left Leg", Vec3::new(35.0 * sign, 0.0, 0.0)),
            ] {
                doc.dom.insert(
                    kf,
                    InstanceBuilder::new("Pose")
                        .with_name(limb)
                        .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::ZERO, deg).to_cframe()))
                        .with_property("Weight", Variant::Float32(1.0)),
                );
            }
        }

        let frames = read_keyframes(&doc, kfs);
        let muted = HashSet::new();
        let rest_root = Some(part_cframe(&doc, hrp));

        let eval0 = evaluate_clip(&frames, 0.0);
        let count0 = apply_pose_to_rig(&mut doc, rig, &eval0, &muted, rest_root, None);
        assert!(count0 >= 7, "all R6 parts should be posed");

        let limbs = [("Torso", torso), ("Head", head), ("Right Arm", r_arm), ("Left Arm", l_arm), ("Right Leg", r_leg), ("Left Leg", l_leg)];
        let cframes_t0: Vec<Xform> = limbs.iter().map(|&(_, r)| part_cframe(&doc, r)).collect();

        // Advance cursor to t = 0.5s
        let eval1 = evaluate_clip(&frames, 0.5);
        apply_pose_to_rig(&mut doc, rig, &eval1, &muted, rest_root, None);
        let cframes_t1: Vec<Xform> = limbs.iter().map(|&(_, r)| part_cframe(&doc, r)).collect();

        for (i, &(name, _)) in limbs.iter().enumerate() {
            let rot_diff = (cframes_t0[i].orientation_deg() - cframes_t1[i].orientation_deg()).length();
            let pos_diff = (cframes_t0[i].pos - cframes_t1[i].pos).length();
            assert!(
                rot_diff > 5.0 || pos_diff > 0.05,
                "Limb {name} Part1.CFrame did not move between t=0 and t=0.5 (rot_diff={rot_diff}, pos_diff={pos_diff})"
            );
        }
    }

    #[test]
    fn graph_editor_drag_math_smooth_no_180_snap() {
        let plot_h = 180.0;
        let start_y = 100.0;
        // Small upward drag of 15px on a 180px plot (360 deg span) -> +30.0 deg, never snapping to 180!
        let v_up = graph_drag_value(0.0, start_y, start_y - 15.0, plot_h, true);
        assert!((v_up - 30.0).abs() < 1e-3, "expected +30 deg, got {v_up}");
        // Small downward drag of 10px from 25 deg -> +5.0 deg
        let v_down = graph_drag_value(25.0, start_y, start_y + 10.0, plot_h, true);
        assert!((v_down - 5.0).abs() < 1e-3, "expected +5 deg, got {v_down}");
        // Zero movement stays exact (no initial snap jump)
        let v_same = graph_drag_value(-42.5, start_y, start_y, plot_h, true);
        assert!((v_same - (-42.5)).abs() < 1e-4);

        // Apply RX, RY, RZ smoothly without corrupting other axes
        let orig_deg = Vec3::new(10.0, -20.0, 15.0);
        let xf_rx = apply_graph_channel_value(Vec3::ZERO, orig_deg, 0, v_up);
        let out_rx = xf_rx.orientation_deg();
        assert!((out_rx.x - 30.0).abs() < 0.2);
        assert!((out_rx.y - (-20.0)).abs() < 0.2);
        assert!((out_rx.z - 15.0).abs() < 0.2);

        let xf_ry = apply_graph_channel_value(Vec3::ZERO, orig_deg, 1, 45.0);
        assert!((xf_ry.orientation_deg().y - 45.0).abs() < 0.2);

        let xf_rz = apply_graph_channel_value(Vec3::ZERO, orig_deg, 2, -60.0);
        assert!((xf_rz.orientation_deg().z - (-60.0)).abs() < 0.2);
    }

    #[test]
    fn compact_tree_column_and_horizontal_pan_math() {
        // Phone landscape width (~640px) keeps left joint tree compact (105..=135px)
        let w_phone = compute_tree_col_width(640.0, None, true);
        assert!(
            (105.0..=135.0).contains(&w_phone),
            "expected compact phone tree width in 105..=135px, got {w_phone}"
        );
        // Very narrow viewport still stays >= 105px
        let w_narrow = compute_tree_col_width(360.0, None, true);
        assert!((105.0..=135.0).contains(&w_narrow), "got {w_narrow}");
        // User-resized width clamps safely within bounds
        assert_eq!(compute_tree_col_width(640.0, Some(50.0), true), 105.0);
        assert_eq!(compute_tree_col_width(640.0, Some(145.0), true), 145.0);
        assert!(compute_tree_col_width(640.0, Some(999.0), true) <= 640.0 * 0.48 + 0.1);

        // Horizontal timeline panning: swiping left (negative delta_x) advances pan toward 1.0
        let p1 = apply_timeline_pan_delta(0.0, -100.0, 400.0);
        assert!((p1 - 0.25).abs() < 1e-5, "expected 0.25, got {p1}");
        // Swiping right (positive delta_x) pans back toward 0.0 and clamps
        let p2 = apply_timeline_pan_delta(p1, 200.0, 400.0);
        assert_eq!(p2, 0.0);
        // Zero max_pan_px is a no-op
        assert_eq!(apply_timeline_pan_delta(0.0, -50.0, 0.0), 0.0);
    }

    #[test]
    fn touch_scrolling_and_theme_invariants_in_anim_editor() {
        let source = include_str!("anim_editor.rs");
        let prod = source.split("#[cfg(test)]").next().unwrap_or(source);
        // Every dope-sheet / pose / toolbar ScrollArea must enable ScrollSource::ALL for touch drag-to-scroll
        assert!(
            prod.contains("anim_scroll_source()"),
            "anim_editor.rs must enable anim_scroll_source() on ScrollAreas for touch & mouse scrolling"
        );
        // Empty per-joint lanes must NOT be pushed wholesale into direct_drag (which blocks Android touch scrolling)
        assert!(
            !prod.contains("direct_drag.push(lane_rect"),
            "whole lane_rect must not be pushed to direct_drag; only individual keyframe diamond hit rects should be"
        );
        // No hardcoded Color32::BLACK / Color32::WHITE regressions in production UI
        assert!(
            !prod.contains("Color32::BLACK") && !prod.contains("Color32::WHITE"),
            "anim_editor.rs should use anim_pal() semantic theme colors instead of hardcoded Color32::BLACK/WHITE"
        );
    }

    #[test]
    fn no_tofu_unicode_glyphs_in_anim_editor_ui() {
        let source = include_str!("anim_editor.rs");
        // Only inspect production code before `#[cfg(test)]`
        let prod = source.split("#[cfg(test)]").next().unwrap_or(source);
        let forbidden = ['\u{25B6}', '\u{275A}', '\u{25A0}', '\u{25C6}', '\u{21C4}', '\u{25CF}', '\u{2691}', '\u{25B8}', '\u{25BE}', '\u{2026}'];
        for (idx, line) in prod.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            for ch in forbidden {
                assert!(
                    !line.contains(ch),
                    "Forbidden tofu Unicode glyph {:?} found in anim_editor.rs line {}: {}",
                    ch,
                    idx + 1,
                    trimmed
                );
            }
        }
        // Verify all Tabler vector icons used in RuANIMATOR exist in the bundled font
        for icon in [
            "plus", "link-plus", "code", "copy", "download", "device-floppy", "cloud-upload", "folder",
            "timeline", "chart-line", "adjustments",
            "rotate-360", "arrows-move", "axis-x", "world",
            "player-skip-back-filled", "player-track-prev-filled",
            "player-play-filled", "player-pause-filled", "player-stop-filled",
            "player-track-next-filled", "player-skip-forward-filled",
            "repeat", "arrows-exchange", "player-record-filled", "magnet", "arrow-bar-to-down",
            "keyframe-filled", "clipboard", "flip-horizontal", "arrows-left-right",
            "trash", "zoom-out", "zoom-in", "arrows-maximize",
            "flag", "diamond-filled", "chevron-right", "chevron-down",
            "eye", "eye-off", "lock", "lock-open", "x",
        ] {
            assert!(ti::has(icon), "Missing Tabler vector icon: {icon}");
        }
    }

    #[test]
    fn skinned_multi_meshpart_bone_dedup_sibling_sync_and_virtualization() {
        let (mut doc, ws) = test_doc();
        let rig = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("granny_7"));
        let anim_saves = doc.dom.insert(rig, InstanceBuilder::new("Folder").with_name("AnimSaves"));

        // 11 MeshParts x 68 Bones = 748 Bone instances sharing 68 bone names
        let mut hips_refs = Vec::new();
        let mut head_refs = Vec::new();
        for m in 0..11 {
            let mp = doc.dom.insert(
                rig,
                InstanceBuilder::new("MeshPart").with_name(format!("MeshPart_{m}")),
            );
            let hips = doc.dom.insert(mp, InstanceBuilder::new("Bone").with_name("mixamorig:Hips"));
            hips_refs.push(hips);
            let mut parent = hips;
            for b in 1..67 {
                parent = doc.dom.insert(
                    parent,
                    InstanceBuilder::new("Bone").with_name(format!("mixamorig:Bone_{b}")),
                );
            }
            let head = doc.dom.insert(parent, InstanceBuilder::new("Bone").with_name("mixamorig:Head"));
            head_refs.push(head);
        }

        // 9 KeyframeSequences under AnimSaves
        let mut first_clip = Ref::none();
        for c in 0..9 {
            let kfs = doc.dom.insert(
                anim_saves,
                InstanceBuilder::new("KeyframeSequence").with_name(format!("Clip_{c}")),
            );
            if c == 0 {
                first_clip = kfs;
            }
            let kf0 = doc.dom.insert(kfs, InstanceBuilder::new("Keyframe").with_property("Time", Variant::Float32(0.0)));
            let kf1 = doc.dom.insert(kfs, InstanceBuilder::new("Keyframe").with_property("Time", Variant::Float32(1.0)));
            doc.dom.insert(
                kf0,
                InstanceBuilder::new("Pose")
                    .with_name("Head")
                    .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(0.0, 0.5, 0.0), Vec3::new(0.0, 0.0, 0.0)).to_cframe())),
            );
            doc.dom.insert(
                kf1,
                InstanceBuilder::new("Pose")
                    .with_name("Head")
                    .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(0.0, 1.5, 0.0), Vec3::new(0.0, 40.0, 0.0)).to_cframe())),
            );
        }

        let rigs = find_all_rigs(&doc);
        assert_eq!(rigs.len(), 1);
        assert_eq!(rigs[0].0, rig);

        let clips = find_clips(&doc, Some(rig));
        assert_eq!(clips.len(), 9);

        let joints = rig_joints(&doc, rig);
        assert_eq!(joints.len(), 68, "748 sibling MeshPart bones must deduplicate to 68 unique tracks");
        for j in &joints {
            assert!(j.is_bone);
            assert_eq!(j.sibling_bones.len(), 10, "each deduplicated bone must track its 10 sibling MeshPart bones");
        }

        let kfs = read_keyframes(&doc, first_clip);
        assert_eq!(kfs.len(), 2);
        let head_joint = joints.iter().find(|j| j.part1_name == "mixamorig:Head").unwrap();
        assert!(kfs[0].lookup_joint(head_joint).is_some(), "O(1) lookup_joint must match prefix-stripped Pose");

        let eval = evaluate_clip(&kfs, 0.5);
        let single = evaluate_single_joint(&kfs, 0.5, "mixamorig:Head", None);
        assert!((single.pos.y - 1.0).abs() < 1e-3);
        assert!((single.orientation_deg().y - 20.0).abs() < 0.5);

        let posed = apply_pose_to_rig_with_joints(&mut doc, rig, Some(&joints), &eval, &HashSet::new(), None, None, &[]);
        assert_eq!(posed, 748, "all 748 Bone instances across 11 MeshParts must be posed");
        for &hr in &head_refs {
            let Some(Variant::CFrame(cf)) = doc.prop(hr, "Transform") else {
                panic!("missing Bone.Transform on sibling Head bone");
            };
            assert!((cf.position.y - 1.0).abs() < 1e-3, "every sibling MeshPart Head bone must stay synchronized");
        }

        // Verify dope sheet uses virtualized show_rows
        let source = include_str!("anim_editor.rs");
        let prod = source.split("#[cfg(test)]").next().unwrap_or(source);
        assert!(
            prod.contains(".show_rows(ui, row_h, tree_rows.len()"),
            "eclipse_dope_sheet_ui must use show_rows vertical virtualization"
        );
    }

    #[test]
    fn keyframe_sequence_rbxm_publish_round_trip() {
        let (mut doc, ws) = test_doc();
        let rig = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Dummy"));
        let anim_saves = doc.dom.insert(rig, InstanceBuilder::new("Folder").with_name("AnimSaves"));
        let clip_r = doc.dom.insert(
            anim_saves,
            InstanceBuilder::new("KeyframeSequence")
                .with_name("SlashCombo")
                .with_property("Loop", Variant::Bool(true))
                .with_property("Priority", Variant::Enum(Enum::from_u32(2))),
        );

        let kf0 = doc.dom.insert(
            clip_r,
            InstanceBuilder::new("Keyframe")
                .with_name("Keyframe")
                .with_property("Time", Variant::Float32(0.0)),
        );
        let root_pose0 = doc.dom.insert(
            kf0,
            InstanceBuilder::new("Pose")
                .with_name("HumanoidRootPart")
                .with_property("CFrame", Variant::CFrame(Xform { pos: glam::Vec3::ZERO, rot: glam::Mat3::IDENTITY }.to_cframe())),
        );
        doc.dom.insert(
            root_pose0,
            InstanceBuilder::new("Pose")
                .with_name("RightUpperArm")
                .with_property(
                    "CFrame",
                    Variant::CFrame(
                        Xform::from_orientation_deg(Vec3::new(0.0, 0.25, 0.0), Vec3::new(10.0, 0.0, 0.0))
                            .to_cframe(),
                    ),
                )
                .with_property("EasingStyle", PoseEasingStyle::Cubic.to_variant())
                .with_property("EasingDirection", PoseEasingDirection::InOut.to_variant()),
        );

        let kf1 = doc.dom.insert(
            clip_r,
            InstanceBuilder::new("Keyframe")
                .with_name("Keyframe")
                .with_property("Time", Variant::Float32(0.75)),
        );
        let root_pose1 = doc.dom.insert(
            kf1,
            InstanceBuilder::new("Pose")
                .with_name("HumanoidRootPart")
                .with_property("CFrame", Variant::CFrame(Xform { pos: glam::Vec3::ZERO, rot: glam::Mat3::IDENTITY }.to_cframe())),
        );
        doc.dom.insert(
            root_pose1,
            InstanceBuilder::new("Pose")
                .with_name("RightUpperArm")
                .with_property(
                    "CFrame",
                    Variant::CFrame(
                        Xform::from_orientation_deg(Vec3::new(0.0, 1.25, 0.0), Vec3::new(90.0, 0.0, 0.0))
                            .to_cframe(),
                    ),
                ),
        );
        doc.dom.insert(
            kf1,
            InstanceBuilder::new("KeyframeMarker")
                .with_name("HitFrame")
                .with_property("Value", Variant::String("Swing".into())),
        );

        // Empty selection must fail cleanly
        assert!(serialize_publish_rbxm(&doc, &[]).is_err());

        // Serialize via the exact production publish path
        let bytes = serialize_publish_rbxm(&doc, &[clip_r]).expect("serialize KeyframeSequence to .rbxm");
        assert!(bytes.starts_with(b"<roblox!"), "must produce valid binary .rbxm header");

        // Deserialize and verify structure, properties, keyframes, poses, and markers
        let round_dom = rbx_binary::from_reader(bytes.as_slice()).expect("deserialize .rbxm");
        let root_children = round_dom.root().children();
        assert_eq!(root_children.len(), 1);
        let rt_clip_r = root_children[0];
        let rt_clip = round_dom.get_by_ref(rt_clip_r).expect("round-tripped KeyframeSequence");
        assert_eq!(rt_clip.class, "KeyframeSequence");
        assert_eq!(rt_clip.name, "SlashCombo");
        assert_eq!(rt_clip.properties.get(&ustr("Loop")), Some(&Variant::Bool(true)));
        assert_eq!(
            rt_clip.properties.get(&ustr("Priority")),
            Some(&Variant::Enum(Enum::from_u32(2)))
        );

        let rt_doc = Document::from_play_dom(round_dom, String::new());
        let rt_kfs = read_keyframes(&rt_doc, rt_clip_r);
        assert_eq!(rt_kfs.len(), 2);
        assert!((rt_kfs[0].time - 0.0).abs() < 1e-4);
        assert!((rt_kfs[1].time - 0.75).abs() < 1e-4);
        assert!(rt_kfs[0].poses.contains_key("RightUpperArm"));
        assert!(rt_kfs[1].poses.contains_key("RightUpperArm"));
        assert!(
            rt_kfs[1]
                .markers
                .iter()
                .any(|m| m.name == "HitFrame" && m.value == "Swing"),
            "KeyframeMarker must survive .rbxm publish round-trip"
        );

        let eval = evaluate_clip(&rt_kfs, 0.75);
        let arm = eval.get("RightUpperArm").expect("evaluated RightUpperArm pose");
        assert!((arm.pos.y - 1.25).abs() < 1e-3);
        assert!((arm.orientation_deg().x - 90.0).abs() < 0.5);
    }
    fn build_floor_test_rig(doc: &mut Document, ws: Ref, root_y: f32) -> (Ref, Ref, Ref, Ref, Ref, Ref) {
        let rig = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("FloorRig"));
        let make_part = |doc: &mut Document, name: &str, pos: Vec3, size: Vec3| {
            doc.dom.insert(
                rig,
                InstanceBuilder::new("Part")
                    .with_name(name)
                    .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(pos, Vec3::ZERO).to_cframe()))
                    .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(size.x, size.y, size.z))),
            )
        };
        let hrp = make_part(doc, "HumanoidRootPart", Vec3::new(0.0, root_y, 0.0), Vec3::new(2.0, 2.0, 1.0));
        let torso = make_part(doc, "Torso", Vec3::new(0.0, root_y, 0.0), Vec3::new(2.0, 2.0, 1.0));
        let l_leg = make_part(doc, "Left Leg", Vec3::new(-0.5, root_y - 2.0, 0.0), Vec3::new(1.0, 2.0, 1.0));
        let r_leg = make_part(doc, "Right Leg", Vec3::new(0.5, root_y - 2.0, 0.0), Vec3::new(1.0, 2.0, 1.0));

        let add_motor = |doc: &mut Document, parent: Ref, name: &str, p0: Ref, p1: Ref, c0: Vec3, c1: Vec3| {
            doc.dom.insert(
                parent,
                InstanceBuilder::new("Motor6D")
                    .with_name(name)
                    .with_property("Part0", Variant::Ref(p0))
                    .with_property("Part1", Variant::Ref(p1))
                    .with_property("C0", Variant::CFrame(Xform::from_orientation_deg(c0, Vec3::ZERO).to_cframe()))
                    .with_property("C1", Variant::CFrame(Xform::from_orientation_deg(c1, Vec3::ZERO).to_cframe())),
            )
        };
        let root_joint = add_motor(doc, hrp, "RootJoint", hrp, torso, Vec3::ZERO, Vec3::ZERO);
        add_motor(doc, torso, "Left Hip", torso, l_leg, Vec3::new(-0.5, -1.0, 0.0), Vec3::new(0.0, 1.0, 0.0));
        add_motor(doc, torso, "Right Hip", torso, r_leg, Vec3::new(0.5, -1.0, 0.0), Vec3::new(0.0, 1.0, 0.0));
        (rig, hrp, torso, l_leg, r_leg, root_joint)
    }

    #[test]
    fn floor_detection_prefers_spawn_location_over_baseplate() {
        let (mut doc, ws) = test_doc();
        // Baseplate top at y = 0.0
        doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Baseplate")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(0.0, -2.0, 0.0), Vec3::ZERO).to_cframe()))
                .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(512.0, 4.0, 512.0))),
        );
        // SpawnLocation top at y = 1.0
        doc.dom.insert(
            ws,
            InstanceBuilder::new("SpawnLocation")
                .with_name("SpawnLocation")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(0.0, 0.5, 0.0), Vec3::ZERO).to_cframe()))
                .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(6.0, 1.0, 6.0))),
        );
        // Non-collidable trigger volume above SpawnLocation (top at y = 2.5) must be ignored
        doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("TriggerZone")
                .with_property("CanCollide", Variant::Bool(false))
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(0.0, 2.0, 0.0), Vec3::ZERO).to_cframe()))
                .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(6.0, 1.0, 6.0))),
        );
        let (rig, _, _, _, _, _) = build_floor_test_rig(&mut doc, ws, 4.0);

        let over_spawn = Xform::from_orientation_deg(Vec3::new(0.0, 4.0, 0.0), Vec3::ZERO);
        let fy_spawn = detect_rig_floor_y(&doc, rig, over_spawn);
        assert!((fy_spawn - 1.0).abs() < 1e-4, "expected SpawnLocation top 1.0, got {fy_spawn}");

        let over_baseplate = Xform::from_orientation_deg(Vec3::new(50.0, 4.0, 50.0), Vec3::ZERO);
        let fy_base = detect_rig_floor_y(&doc, rig, over_baseplate);
        assert!((fy_base - 0.0).abs() < 1e-4, "expected Baseplate top 0.0, got {fy_base}");

        let off_edge = Xform::from_orientation_deg(Vec3::new(1000.0, 4.0, 1000.0), Vec3::ZERO);
        let fy_fallback = detect_rig_floor_y(&doc, rig, off_edge);
        assert!((fy_fallback - 0.0).abs() < 1e-4, "expected Baseplate fallback 0.0, got {fy_fallback}");
    }

    #[test]
    fn floor_collision_lifts_dipping_foot_flush_to_floor_without_mutating_motor_transform() {
        let (mut doc, ws) = test_doc();
        let (rig, hrp, torso, l_leg, r_leg, root_joint) = build_floor_test_rig(&mut doc, ws, 3.0);
        let rest_root = part_cframe(&doc, hrp);

        let mut eval = HashMap::new();
        eval.insert(
            "Torso".to_string(),
            Xform::from_orientation_deg(Vec3::new(0.0, -0.75, 0.0), Vec3::ZERO),
        );
        let muted = HashSet::new();

        apply_pose_to_rig(&mut doc, rig, &eval, &muted, Some(rest_root), Some(0.0));

        let min_y = [torso, l_leg, r_leg]
            .iter()
            .map(|&r| obb_y_bounds(&part_cframe(&doc, r), part_size(&doc, r)).0)
            .fold(f32::INFINITY, f32::min);
        assert!((min_y - 0.0).abs() < 1e-3, "lowest limb must sit flush on floor y=0.0, got {min_y}");

        let lifted_hrp_y = part_cframe(&doc, hrp).pos.y;
        assert!((lifted_hrp_y - 3.75).abs() < 1e-3, "root must lift uniformly by +0.75 to 3.75, got {lifted_hrp_y}");

        let Some(Variant::CFrame(motor_tr)) = doc.prop(root_joint, "Transform") else {
            panic!("RootJoint Transform missing");
        };
        assert!(
            (motor_tr.position.y - (-0.75)).abs() < 1e-4,
            "Motor6D.Transform must remain unmutated (-0.75), got {}",
            motor_tr.position.y
        );
    }

    #[test]
    fn floor_collision_noop_when_rig_is_airborne() {
        let (mut doc, ws) = test_doc();
        let (rig, hrp, _, l_leg, _, _) = build_floor_test_rig(&mut doc, ws, 10.0);
        let rest_root = part_cframe(&doc, hrp);

        let mut eval = HashMap::new();
        eval.insert(
            "Torso".to_string(),
            Xform::from_orientation_deg(Vec3::new(0.0, -0.5, 0.0), Vec3::ZERO),
        );
        let muted = HashSet::new();

        apply_pose_to_rig(&mut doc, rig, &eval, &muted, Some(rest_root), Some(0.0));

        assert!((part_cframe(&doc, hrp).pos.y - 10.0).abs() < 1e-4, "airborne rig must not be shifted");
        let foot_min_y = obb_y_bounds(&part_cframe(&doc, l_leg), part_size(&doc, l_leg)).0;
        assert!((foot_min_y - 6.5).abs() < 1e-3, "expected airborne foot bottom at 6.5, got {foot_min_y}");
    }

    #[test]
    fn floor_collision_off_allows_original_unclamped_pose() {
        let (mut doc, ws) = test_doc();
        let (rig, hrp, _, l_leg, _, _) = build_floor_test_rig(&mut doc, ws, 3.0);
        let rest_root = part_cframe(&doc, hrp);

        let mut eval = HashMap::new();
        eval.insert(
            "Torso".to_string(),
            Xform::from_orientation_deg(Vec3::new(0.0, -0.75, 0.0), Vec3::ZERO),
        );
        let muted = HashSet::new();

        apply_pose_to_rig(&mut doc, rig, &eval, &muted, Some(rest_root), None);

        assert!((part_cframe(&doc, hrp).pos.y - 3.0).abs() < 1e-4, "root should stay at rest y=3.0 when floor collision is off");
        let foot_min_y = obb_y_bounds(&part_cframe(&doc, l_leg), part_size(&doc, l_leg)).0;
        assert!((foot_min_y - (-0.75)).abs() < 1e-3, "unclamped foot should dip to -0.75, got {foot_min_y}");
    }

    #[test]
    fn obb_y_bounds_matches_8_corner_brute_force() {
        let cases = [
            (Vec3::new(0.0, 2.0, 0.0), Vec3::ZERO, Vec3::new(1.0, 2.0, 1.0)),
            (Vec3::new(1.5, -0.5, 3.2), Vec3::new(45.0, 0.0, 0.0), Vec3::new(1.0, 2.0, 1.0)),
            (Vec3::new(-4.0, 5.25, 2.75), Vec3::new(30.0, 60.0, -25.0), Vec3::new(4.5, 0.7, 2.3)),
            (Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 15.0, 90.0), Vec3::new(6.0, 1.0, 2.0)),
        ];
        for (pos, deg, size) in cases {
            let xf = Xform::from_orientation_deg(pos, deg);
            let (min_y, max_y) = obb_y_bounds(&xf, size);
            let (min_x, max_x, min_z, max_z) = obb_xz_bounds(&xf, size);
            let half = size * 0.5;
            let mut bmin = Vec3::splat(f32::INFINITY);
            let mut bmax = Vec3::splat(f32::NEG_INFINITY);
            for sx in [-1.0f32, 1.0] {
                for sy in [-1.0f32, 1.0] {
                    for sz in [-1.0f32, 1.0] {
                        let c = xf.apply(Vec3::new(sx * half.x, sy * half.y, sz * half.z));
                        bmin = bmin.min(c);
                        bmax = bmax.max(c);
                    }
                }
            }
            assert!((min_y - bmin.y).abs() < 1e-5, "min_y mismatch: {min_y} vs {}", bmin.y);
            assert!((max_y - bmax.y).abs() < 1e-5, "max_y mismatch: {max_y} vs {}", bmax.y);
            assert!((min_x - bmin.x).abs() < 1e-5, "min_x mismatch: {min_x} vs {}", bmin.x);
            assert!((max_x - bmax.x).abs() < 1e-5, "max_x mismatch: {max_x} vs {}", bmax.x);
            assert!((min_z - bmin.z).abs() < 1e-5, "min_z mismatch: {min_z} vs {}", bmin.z);
            assert!((max_z - bmax.z).abs() < 1e-5, "max_z mismatch: {max_z} vs {}", bmax.z);
        }
    }

    #[test]
    fn standalone_part_is_animatable_target_but_not_rig_model() {
        let (mut doc, ws) = test_doc();
        let part = doc.dom.insert(ws, InstanceBuilder::new("Part").with_name("Crate"));
        let mesh = doc.dom.insert(ws, InstanceBuilder::new("MeshPart").with_name("Sword"));
        let prop_model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("PropModel"));
        doc.dom.insert(prop_model, InstanceBuilder::new("Part").with_name("Blade"));
        let empty_model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("EmptyModel"));

        assert!(!is_rig_model(&doc, part));
        assert!(is_animatable_target(&doc, part));
        assert!(!is_rig_model(&doc, mesh));
        assert!(is_animatable_target(&doc, mesh));
        assert!(!is_rig_model(&doc, prop_model));
        assert!(is_animatable_target(&doc, prop_model));
        assert!(!is_rig_model(&doc, empty_model));
        assert!(!is_animatable_target(&doc, empty_model));
    }

    #[test]
    fn rig_joints_emits_is_part_for_meshpart_and_unrigged_model() {
        let (mut doc, ws) = test_doc();
        let mesh = doc.dom.insert(ws, InstanceBuilder::new("MeshPart").with_name("HoverBoard"));
        let thruster = doc.dom.insert(mesh, InstanceBuilder::new("Part").with_name("Thruster"));

        let mp_joints = rig_joints(&doc, mesh);
        assert_eq!(mp_joints.len(), 2);
        assert!(mp_joints[0].is_part && !mp_joints[0].is_bone);
        assert_eq!(mp_joints[0].part1, mesh);
        assert_eq!(mp_joints[0].part1_name, "HoverBoard");
        assert!(mp_joints[1].is_part && !mp_joints[1].is_bone);
        assert_eq!(mp_joints[1].part1, thruster);
        assert_eq!(mp_joints[1].part0_name, "HoverBoard");

        let door_model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("DoorModel"));
        let frame = doc.dom.insert(door_model, InstanceBuilder::new("Part").with_name("Frame"));
        let leaf = doc.dom.insert(door_model, InstanceBuilder::new("Part").with_name("DoorLeaf"));
        doc.set_prop_live(door_model, ustr("PrimaryPart"), Variant::Ref(leaf));

        let model_joints = rig_joints(&doc, door_model);
        assert_eq!(model_joints.len(), 2);
        assert!(model_joints.iter().all(|j| j.is_part && !j.is_bone));
        assert_eq!(model_joints[0].part1, leaf, "PrimaryPart must be emitted first");
        assert_eq!(model_joints[1].part1, frame);
    }

    #[test]
    fn apply_pose_to_rig_with_joints_moves_standalone_part_by_delta() {
        let (mut doc, ws) = test_doc();
        let rest_xf = Xform::from_orientation_deg(Vec3::new(2.0, 5.0, -3.0), Vec3::new(0.0, 90.0, 0.0));
        let rest_cf = rest_xf.to_cframe();
        let orb = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("FloatingOrb")
                .with_property("CFrame", Variant::CFrame(rest_cf)),
        );

        let delta_xf = Xform::from_orientation_deg(Vec3::new(0.0, 3.0, 1.0), Vec3::new(0.0, 0.0, 45.0));
        let mut eval = HashMap::new();
        eval.insert("FloatingOrb".to_string(), delta_xf);
        let muted = HashSet::new();
        let saved = vec![(orb, rest_cf)];

        let posed = apply_pose_to_rig_with_joints(&mut doc, orb, None, &eval, &muted, None, None, &saved);
        assert_eq!(posed, 1);

        let expected = rustudio_engine::ltypes::cf_mul(&rest_xf, &delta_xf);
        let actual = part_cframe(&doc, orb);
        assert!(
            (actual.pos - expected.pos).length() < 1e-4,
            "expected pos {:?}, got {:?}",
            expected.pos,
            actual.pos
        );
        assert!(
            (actual.orientation_deg() - expected.orientation_deg()).length() < 0.25,
            "expected orientation {:?}, got {:?}",
            expected.orientation_deg(),
            actual.orientation_deg()
        );
    }

    #[test]
    fn ai_keyframe_sequence_flat_and_nested_omitted_weight_and_unsorted_plays_smoothly() {
        let (mut doc, ws) = test_doc();
        let (rig, hrp, torso, _l_leg, _r_leg, _root_motor) = build_floor_test_rig(&mut doc, ws, 3.0);
        let r_arm = doc.dom.insert(
            rig,
            InstanceBuilder::new("Part")
                .with_name("Right Arm")
                .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(1.0, 2.0, 1.0)))
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(1.5, 3.0, 0.0), Vec3::ZERO).to_cframe())),
        );
        let r_shoulder = doc.dom.insert(
            torso,
            InstanceBuilder::new("Motor6D")
                .with_name("Right Shoulder")
                .with_property("Part0", Variant::Ref(torso))
                .with_property("Part1", Variant::Ref(r_arm))
                .with_property("C0", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(1.0, 0.5, 0.0), Vec3::ZERO).to_cframe()))
                .with_property("C1", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(-0.5, 0.5, 0.0), Vec3::ZERO).to_cframe())),
        );

        let saves = doc.dom.insert(rig, InstanceBuilder::new("Folder").with_name("AnimSaves"));
        let clip = doc.dom.insert(
            saves,
            InstanceBuilder::new("KeyframeSequence")
                .with_name("AIGeneratedWave")
                .with_property("Loop", Variant::Bool(true)),
        );

        // Intentionally unsorted: t=0.5 inserted BEFORE t=0.0, plus an empty duplicate t=0.0 keyframe.
        let kf_mid = doc.dom.insert(
            clip,
            InstanceBuilder::new("Keyframe")
                .with_name("Keyframe")
                .with_property("Time", Variant::Float32(0.5)),
        );
        // Flat Pose (no HumanoidRootPart parent) with omitted Weight (must default to 1.0)
        // and slightly scaled non-orthonormal rotation matrix to test Gram-Schmidt recovery.
        let mut scaled_rot = Mat3::from_euler(glam::EulerRot::YXZ, 0.0, 90.0f32.to_radians(), 0.0);
        scaled_rot.x_axis *= 2.0;
        scaled_rot.y_axis *= 2.0;
        let bad_cf = Xform { pos: Vec3::ZERO, rot: scaled_rot }.to_cframe();
        doc.dom.insert(
            kf_mid,
            InstanceBuilder::new("Pose")
                .with_name("Right Arm")
                .with_property("CFrame", Variant::CFrame(bad_cf)),
        );

        // Empty duplicate t=0.0 keyframe
        doc.dom.insert(
            clip,
            InstanceBuilder::new("Keyframe")
                .with_name("Empty0")
                .with_property("Time", Variant::Float32(0.0)),
        );

        // Nested Pose at t=0.0 with structural HumanoidRootPart (Weight=0) -> Torso -> Right Arm (omitted Weight)
        let kf_start = doc.dom.insert(
            clip,
            InstanceBuilder::new("Keyframe")
                .with_name("Start")
                .with_property("Time", Variant::Float32(0.0)),
        );
        let p_hrp = doc.dom.insert(
            kf_start,
            InstanceBuilder::new("Pose")
                .with_name("HumanoidRootPart")
                .with_property("Weight", Variant::Float32(0.0)),
        );
        let p_torso = doc.dom.insert(
            p_hrp,
            InstanceBuilder::new("Pose")
                .with_name("Torso")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::ZERO, Vec3::new(0.0, 20.0, 0.0)).to_cframe())),
        );
        doc.dom.insert(
            p_torso,
            InstanceBuilder::new("Pose")
                .with_name("Right Arm")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::ZERO, Vec3::ZERO).to_cframe())),
        );

        let kfs = read_keyframes(&doc, clip);
        assert_eq!(kfs.len(), 2, "duplicate t=0.0 keyframes should merge cleanly");
        assert!((kfs[0].time - 0.0).abs() < 1e-5 && (kfs[1].time - 0.5).abs() < 1e-5, "keyframes must be sorted");

        let rest_root = part_cframe(&doc, hrp);
        let muted = HashSet::new();

        // Step playback at t=0.25 (halfway between 0° and 90° on Right Arm; Torso holds 20°)
        let eval_mid = evaluate_clip(&kfs, 0.25);
        let posed = apply_pose_to_rig(&mut doc, rig, &eval_mid, &muted, Some(rest_root), None);
        assert!(posed >= 3);

        let tr_mid = match doc.prop(r_shoulder, "Transform") {
            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
            other => panic!("expected CFrame Transform on Right Shoulder, got {other:?}"),
        };
        assert!(tr_mid.pos.is_finite() && tr_mid.rot.is_finite());
        let deg_mid = tr_mid.orientation_deg();
        assert!(
            (deg_mid.x - 45.0).abs() < 1.0,
            "Right Shoulder should interpolate smoothly to ~45 deg X at t=0.25, got {deg_mid:?}"
        );
    }

    #[test]
    fn mcp_anim_inspect_rig_create_and_playback_workflow() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::interactive(),
            false,
        );
        let ed = &mut app.ed;

        // Helper to run an MCP tool and extract parsed JSON response.
        let run_tool = |ed: &mut crate::app::Editor, name: &str, args: serde_json::Value| -> (bool, serde_json::Value) {
            match ed.mcp_call(name, &args) {
                crate::mcp::Step::Done(res) => {
                    let txt = res.summary();
                    let val = serde_json::from_str(&txt).unwrap_or(serde_json::Value::String(txt));
                    (res.is_error, val)
                }
                _ => panic!("expected immediate Step::Done for {name}"),
            }
        };

        // 1. Create an R6 rig and also select an unrelated part (Baseplate) to ensure MCP
        //    animation calls lock selection onto the rig instead of letting sync_anim_selection hijack it.
        let (err, rig_res) = run_tool(ed, "create_rig_r6", serde_json::json!({ "name": "TestDummy" }));
        assert!(!err, "create_rig_r6 failed: {rig_res}");
        let rig_path = rig_res["path"].as_str().unwrap().to_string();
        if let Some(ws) = ed.game.doc.workspace() {
            let bp = ed.game.doc.insert(ws, InstanceBuilder::new("Part").with_name("UnrelatedPart"));
            ed.game.doc.selection = vec![bp];
        }

        // 2. Inspect rig via anim_inspect_rig
        let (err, insp) = run_tool(ed, "anim_inspect_rig", serde_json::json!({ "rig": rig_path }));
        assert!(!err, "anim_inspect_rig failed: {insp}");
        assert_eq!(insp["rig_type"], "R6");
        assert_eq!(insp["joint_count"], 6);
        let valid_names: Vec<&str> = insp["valid_joint_names"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(valid_names.contains(&"Right Arm") && valid_names.contains(&"Torso"));

        // 3. Reject invalid joint name clearly
        let (err, bad_res) = run_tool(
            ed,
            "anim_create",
            serde_json::json!({
                "rig": rig_path,
                "name": "BadAnim",
                "keyframes": [
                    { "time": 0.0, "poses": [{ "joint": "NonExistentLimb", "rot_deg": [45, 0, 0] }] }
                ]
            }),
        );
        assert!(err, "anim_create should reject unknown joint names");
        assert!(bad_res.as_str().unwrap_or("").contains("NonExistentLimb"));

        // 4. Create valid animation using canonical + motor alias ("Right Shoulder" -> "Right Arm").
        //    Key Torso at t=0.0 and t=1.0 (30° Y), and key ONLY Right Arm at t=0.5 (90° X)
        //    to verify structural ancestor Torso at t=0.5 has Weight=0 and does NOT snap to 0°!
        let (err, created) = run_tool(
            ed,
            "anim_create",
            serde_json::json!({
                "rig": rig_path,
                "name": "WaveClip",
                "loop": true,
                "priority": "Action",
                "keyframes": [
                    {
                        "time": 0.0,
                        "poses": [
                            { "joint": "Torso", "rot_deg": [0, 30, 0] },
                            { "joint": "Right Shoulder", "rot_deg": [0, 0, 0] }
                        ]
                    },
                    {
                        "time": 0.5,
                        "poses": [
                            { "joint": "Right Arm", "rot_deg": [90, 0, 0], "easing_style": "Linear" }
                        ]
                    },
                    {
                        "time": 1.0,
                        "poses": [
                            { "joint": "Torso", "rot_deg": [0, 30, 0] },
                            { "joint": "Right Arm", "rot_deg": [0, 0, 0] }
                        ]
                    }
                ]
            }),
        );
        assert!(!err, "anim_create failed: {created}");
        assert_eq!(created["loaded_in_ruanimator"], true);
        assert_eq!(created["keyframe_count"], 3);

        // Verify sync_anim_selection does NOT hijack rig/clip after anim_create
        ed.sync_anim_selection();
        assert!(ed.mcp_anim_rig_ref().is_some());
        assert!(ed.mcp_anim_clip_ref().is_some());

        // 5. Play via anim_playback and step deterministically to t=0.5
        let (err, play_res) = run_tool(ed, "anim_playback", serde_json::json!({ "action": "play" }));
        assert!(!err, "anim_playback play failed: {play_res}");
        assert_eq!(play_res["playing"], true);

        let still_playing = ed.step_anim_playback(0.5);
        assert!(still_playing, "looping clip should remain playing after 0.5s");

        let rig_r = ed.mcp_anim_rig_ref().unwrap();
        let joints = rig_joints(&ed.game.doc, rig_r);
        let r_arm_motor = joints.iter().find(|j| j.part1_name == "Right Arm").unwrap().motor;
        let torso_motor = joints.iter().find(|j| j.part1_name == "Torso").unwrap().motor;

        let arm_tr = match ed.game.doc.prop(r_arm_motor, "Transform") {
            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
            other => panic!("expected CFrame on Right Arm motor, got {other:?}"),
        };
        let torso_tr = match ed.game.doc.prop(torso_motor, "Transform") {
            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
            other => panic!("expected CFrame on Torso motor, got {other:?}"),
        };
        assert!(
            (arm_tr.orientation_deg().x - 90.0).abs() < 1.0,
            "Right Arm should be at 90° X at t=0.5, got {:?}",
            arm_tr.orientation_deg()
        );
        assert!(
            (torso_tr.orientation_deg().y - 30.0).abs() < 1.0,
            "Torso must stay at 30° Y at t=0.5 (structural ancestor Weight=0), got {:?}",
            torso_tr.orientation_deg()
        );

        // 6. Pause, scrub, and stop via anim_playback
        let (err, pause_res) = run_tool(ed, "anim_playback", serde_json::json!({ "action": "pause" }));
        assert!(!err && pause_res["playing"] == false);

        let (err, scrub_res) = run_tool(ed, "anim_playback", serde_json::json!({ "action": "scrub", "time": 0.25 }));
        assert!(!err && (scrub_res["time"].as_f64().unwrap() - 0.25).abs() < 1e-4);

        let (err, stop_res) = run_tool(ed, "anim_playback", serde_json::json!({ "action": "stop" }));
        assert!(!err && stop_res["playing"] == false && (stop_res["time"].as_f64().unwrap()).abs() < 1e-4);
    }

    #[test]
    fn mcp_anim_set_frame_poses_rewinds_non_looping_clip_on_play() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::interactive(),
            false,
        );
        let ed = &mut app.ed;

        let run_tool = |ed: &mut crate::app::Editor, name: &str, args: serde_json::Value| -> (bool, serde_json::Value) {
            match ed.mcp_call(name, &args) {
                crate::mcp::Step::Done(res) => {
                    let txt = res.summary();
                    let val = serde_json::from_str(&txt).unwrap_or(serde_json::Value::String(txt));
                    (res.is_error, val)
                }
                _ => panic!("expected immediate Step::Done for {name}"),
            }
        };

        let (err, rig_res) = run_tool(ed, "create_rig_r6", serde_json::json!({ "name": "PlayDummy" }));
        assert!(!err);
        let rig_path = rig_res["path"].as_str().unwrap().to_string();

        let (err, _) = run_tool(
            ed,
            "anim_create_clip",
            serde_json::json!({ "rig": rig_path, "name": "OneShot", "duration": 1.0, "loop": false }),
        );
        assert!(!err);
        let (err, _) = run_tool(
            ed,
            "anim_set_frame_poses",
            serde_json::json!({ "time": 0.0, "poses": [{ "joint": "Right Arm", "rot_deg": [0, 0, 0] }] }),
        );
        assert!(!err);
        let (err, _) = run_tool(
            ed,
            "anim_set_frame_poses",
            serde_json::json!({ "time": 1.0, "poses": [{ "joint": "Right Arm", "rot_deg": [80, 0, 0] }] }),
        );
        assert!(!err);
        // Playhead is now sitting at the end (t=1.0). Calling anim_play must rewind to 0.0 and play!
        let (err, play_res) = run_tool(ed, "anim_play", serde_json::json!({ "loop": false }));
        assert!(!err);
        assert_eq!(play_res["playing"], true);
        assert!(play_res["time"].as_f64().unwrap() < 0.01, "anim_play should rewind from clip end to t=0.0");
        assert!(ed.step_anim_playback(0.5), "non-looping clip should still be playing halfway through");
    }

    #[test]
    fn ruanimator_undo_redo_restores_poses_keyframes_and_bounds_history() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::interactive(),
            false,
        );
        let ed = &mut app.ed;

        let rig_r = match ed.mcp_call("create_rig_r6", &serde_json::json!({ "name": "UndoDummy" })) {
            crate::mcp::Step::Done(res) => {
                assert!(!res.is_error, "{}", res.summary());
                find_all_rigs(&ed.game.doc)
                    .into_iter()
                    .find(|(_, n)| n == "UndoDummy")
                    .map(|(r, _)| r)
                    .expect("UndoDummy rig created")
            }
            _ => panic!("expected immediate Step::Done"),
        };

        ed.ui.anim.anim_open = true;
        ed.ui.anim.rig_ref = Some(rig_r);
        ed.ui.anim.auto_key = true;
        ed.create_new_clip(rig_r);
        let clip_r = ed.ui.anim.clip_ref.expect("clip created");

        assert!(!ed.can_anim_undo(), "fresh clip starts with empty undo stack");
        assert!(!ed.can_anim_redo(), "fresh clip starts with empty redo stack");

        // Edit 1: pose Right Arm to 45 deg X at t=0.0
        ed.ui.anim.time = 0.0;
        let pose_45 = Xform::from_orientation_deg(Vec3::ZERO, Vec3::new(45.0, 0.0, 0.0));
        ed.commit_joint_pose_edit(rig_r, "Right Arm", pose_45);
        assert!(ed.can_anim_undo());
        assert!(!ed.can_anim_redo());

        // Edit 2: pose Right Arm to 90 deg X at t=0.5 (adds a second keyframe)
        ed.ui.anim.time = 0.5;
        let pose_90 = Xform::from_orientation_deg(Vec3::ZERO, Vec3::new(90.0, 0.0, 0.0));
        ed.commit_joint_pose_edit(rig_r, "Right Arm", pose_90);
        let kfs_after_2 = read_keyframes(&ed.game.doc, clip_r);
        assert_eq!(kfs_after_2.len(), 2, "expected 2 keyframes after second pose edit");

        // Undo Edit 2 -> back to 1 keyframe and t=0.5 (playhead captured before Edit 2) with 45 deg pose
        assert!(ed.anim_undo(), "first undo should succeed");
        assert!(ed.can_anim_undo(), "one undo step should remain");
        assert!(ed.can_anim_redo(), "redo should now be available");
        let kfs_undo1 = read_keyframes(&ed.game.doc, clip_r);
        assert_eq!(kfs_undo1.len(), 1, "undoing t=0.5 edit should remove the second keyframe");
        let eval_after_u1 = evaluate_single_joint(&kfs_undo1, 0.0, "Right Arm", Some("Right Shoulder"));
        assert!(
            (eval_after_u1.orientation_deg().x - 45.0).abs() < 1.0,
            "expected Right Arm restored to 45 deg after first undo, got {:?}",
            eval_after_u1.orientation_deg()
        );

        // Undo Edit 1 -> back to rest pose (0 deg)
        assert!(ed.anim_undo(), "second undo should succeed");
        assert!(!ed.can_anim_undo(), "undo stack should now be empty");
        assert!(ed.can_anim_redo(), "redo stack should have 2 entries");
        let kfs_undo2 = read_keyframes(&ed.game.doc, clip_r);
        let eval_after_u2 = evaluate_single_joint(&kfs_undo2, 0.0, "Right Arm", Some("Right Shoulder"));
        assert!(
            eval_after_u2.orientation_deg().length() < 1.0,
            "expected Right Arm restored to 0 deg after second undo, got {:?}",
            eval_after_u2.orientation_deg()
        );

        // Redo Edit 1 -> 45 deg restored
        assert!(ed.anim_redo(), "first redo should succeed");
        let kfs_redo1 = read_keyframes(&ed.game.doc, clip_r);
        let eval_after_r1 = evaluate_single_joint(&kfs_redo1, 0.0, "Right Arm", Some("Right Shoulder"));
        assert!(
            (eval_after_r1.orientation_deg().x - 45.0).abs() < 1.0,
            "expected Right Arm restored to 45 deg after redo, got {:?}",
            eval_after_r1.orientation_deg()
        );

        // A new edit clears redo_stack
        let pose_30 = Xform::from_orientation_deg(Vec3::ZERO, Vec3::new(30.0, 0.0, 0.0));
        ed.commit_joint_pose_edit(rig_r, "Right Arm", pose_30);
        assert!(!ed.can_anim_redo(), "new edit must clear redo stack");

        // Bounded history limit
        for i in 0..(ANIM_HISTORY_LIMIT + 10) {
            let p = Xform::from_orientation_deg(Vec3::ZERO, Vec3::new((i % 90) as f32, 0.0, 0.0));
            ed.commit_joint_pose_edit(rig_r, "Right Arm", p);
        }
        assert!(
            ed.ui.anim.undo_stack.len() <= ANIM_HISTORY_LIMIT,
            "undo stack ({}) must be bounded by ANIM_HISTORY_LIMIT ({})",
            ed.ui.anim.undo_stack.len(),
            ANIM_HISTORY_LIMIT
        );
    }

    #[test]
    fn part_animation_property_tracks_interpolate_and_restore_on_stop() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::interactive(),
            false,
        );
        let ed = &mut app.ed;
        let ws = ed.game.doc.workspace().unwrap();
        let part = ed.game.doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("AnimBox")
                .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(2.0, 2.0, 2.0)))
                .with_property("Transparency", Variant::Float32(0.0))
                .with_property("Color", Variant::Color3(rbx_dom_weak::types::Color3::new(1.0, 0.0, 0.0))),
        );
        ed.ui.anim.anim_open = true;
        ed.ui.anim.rig_ref = Some(part);
        ed.create_new_clip(part);
        let clip = ed.ui.anim.clip_ref.unwrap();
        ed.ensure_pose_snapshot(part);
        ed.upsert_part_prop_keyframe(part, 0.0, Some(Vec3::new(2.0, 2.0, 2.0)), Some(0.0), Some([1.0, 0.0, 0.0]));
        ed.upsert_part_prop_keyframe(part, 1.0, Some(Vec3::new(6.0, 4.0, 2.0)), Some(0.8), Some([0.0, 1.0, 0.0]));
        ed.ui.anim.time = 0.5;
        ed.apply_live_pose(part, clip);

        let Variant::Vector3(sz) = ed.game.doc.prop(part, "Size").unwrap() else { panic!("size") };
        assert!((sz.x - 4.0).abs() < 0.05 && (sz.y - 3.0).abs() < 0.05);
        let Variant::Float32(tr) = ed.game.doc.prop(part, "Transparency").unwrap() else { panic!("transp") };
        assert!((tr - 0.4).abs() < 0.05);
        let Variant::Color3(col) = ed.game.doc.prop(part, "Color").unwrap() else { panic!("color") };
        assert!((col.r - 0.5).abs() < 0.05 && (col.g - 0.5).abs() < 0.05);

        ed.stop_anim_preview();
        let Variant::Vector3(rsz) = ed.game.doc.prop(part, "Size").unwrap() else { panic!("rsize") };
        assert!((rsz.x - 2.0).abs() < 1e-4);
    }

    #[test]
    fn attach_motor6d_and_weld_to_hand_refreshes_joints_and_detaches() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::interactive(),
            false,
        );
        let ed = &mut app.ed;
        let ws = ed.game.doc.workspace().unwrap();
        let rig = ed.game.doc.insert(ws, InstanceBuilder::new("Model").with_name("Dummy"));
        ed.game.doc.insert(rig, InstanceBuilder::new("Humanoid"));
        let hrp = ed.game.doc.insert(rig, InstanceBuilder::new("Part").with_name("HumanoidRootPart"));
        let hand = ed.game.doc.insert(rig, InstanceBuilder::new("Part").with_name("RightHand"));
        ed.game.doc.insert(
            hand,
            InstanceBuilder::new("Attachment")
                .with_name("RightGripAttachment")
                .with_property("CFrame", Variant::CFrame(CFrame::new(rbx_dom_weak::types::Vector3::new(0.0, -0.15, 0.0), rbx_dom_weak::types::Matrix3::identity()))),
        );
        ed.game.doc.insert(
            rig,
            InstanceBuilder::new("Motor6D")
                .with_name("RightWrist")
                .with_property("Part0", Variant::Ref(hrp))
                .with_property("Part1", Variant::Ref(hand)),
        );
        let sword = ed.game.doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Sword")
                .with_property("Anchored", Variant::Bool(true)),
        );
        ed.ui.anim.rig_ref = Some(rig);

        let j = ed
            .attach_part_to_rig(
                rig,
                sword,
                hand,
                AttachJointMode::Motor6D,
                AttachOffsetMode::SnapToLimbGrip,
                true,
                true,
            )
            .expect("attach sword");
        assert_eq!(ed.game.doc.prop(sword, "Anchored"), Some(Variant::Bool(false)));
        let joints = ed.anim_cached_joints(rig);
        assert!(joints.iter().any(|info| info.part1 == sword), "attached sword must appear in rig joints");

        ed.detach_attached_part(rig, j, true);
        let joints_after = ed.anim_cached_joints(rig);
        assert!(!joints_after.iter().any(|info| info.part1 == sword));
        assert_eq!(ed.game.doc.dom.get_by_ref(sword).unwrap().parent(), ws);
    }

    #[test]
    fn animated_part_and_motor_pivots_follow_moved_part() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::interactive(),
            false,
        );
        let ed = &mut app.ed;
        let ws = ed.game.doc.workspace().unwrap();

        // 1. Standalone animated BasePart with a non-zero PivotOffset.
        let part = ed.game.doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("AnimBox")
                .with_property(
                    "CFrame",
                    Variant::CFrame(CFrame::new(
                        rbx_dom_weak::types::Vector3::new(0.0, 2.0, 0.0),
                        rbx_dom_weak::types::Matrix3::identity(),
                    )),
                )
                .with_property(
                    "PivotOffset",
                    Variant::CFrame(CFrame::new(
                        rbx_dom_weak::types::Vector3::new(0.0, -1.0, 0.0),
                        rbx_dom_weak::types::Matrix3::identity(),
                    )),
                ),
        );
        ed.game.scene.sync(&mut ed.game.doc);
        ed.ui.anim.anim_open = true;
        ed.ui.anim.rig_ref = Some(part);
        ed.ensure_pose_snapshot(part);

        let (p0, _) = ed.active_rig_joint_pivot(part).expect("part pivot before move");
        assert!((p0 - Vec3::new(0.0, 1.0, 0.0)).length() < 1e-4, "p0={p0:?}");

        ed.apply_live_joint_transform(
            part,
            part,
            Xform {
                pos: Vec3::new(5.0, 0.0, -3.0),
                rot: Mat3::IDENTITY,
            },
        );
        let (p1, _) = ed.active_rig_joint_pivot(part).expect("part pivot after move");
        assert!((p1 - Vec3::new(5.0, 1.0, -3.0)).length() < 1e-4, "p1={p1:?}");

        let (_, _, _, _, _, part_frames) = ed.begin_rig_joint_drag(part).expect("begin part drag");
        let (rest_xf, start_world) = part_frames.expect("part_frames for is_part");
        assert!((rest_xf.pos - Vec3::new(0.0, 2.0, 0.0)).length() < 1e-4);
        assert!((start_world.pos - Vec3::new(5.0, 2.0, -3.0)).length() < 1e-4);

        // 2. Rigged Motor6D limb: both active_rig_joint_pivot and rig_overlay_joint_pivot follow Transform.pos.
        ed.stop_anim_preview();
        let rig = ed.game.doc.insert(ws, InstanceBuilder::new("Model").with_name("PivotRig"));
        ed.game.doc.insert(rig, InstanceBuilder::new("Humanoid"));
        let hrp = ed.game.doc.insert(
            rig,
            InstanceBuilder::new("Part").with_name("HumanoidRootPart").with_property(
                "CFrame",
                Variant::CFrame(CFrame::new(
                    rbx_dom_weak::types::Vector3::new(1.0, 3.0, 0.0),
                    rbx_dom_weak::types::Matrix3::identity(),
                )),
            ),
        );
        let arm = ed.game.doc.insert(
            rig,
            InstanceBuilder::new("Part").with_name("RightArm").with_property(
                "CFrame",
                Variant::CFrame(CFrame::new(
                    rbx_dom_weak::types::Vector3::new(2.0, 3.0, 0.0),
                    rbx_dom_weak::types::Matrix3::identity(),
                )),
            ),
        );
        let c0 = Xform {
            pos: Vec3::new(1.0, 0.5, 0.0),
            rot: Mat3::IDENTITY,
        };
        let motor = ed.game.doc.insert(
            hrp,
            InstanceBuilder::new("Motor6D")
                .with_name("RightShoulder")
                .with_property("Part0", Variant::Ref(hrp))
                .with_property("Part1", Variant::Ref(arm))
                .with_property("C0", Variant::CFrame(c0.to_cframe())),
        );
        ed.game.scene.sync(&mut ed.game.doc);
        ed.ui.anim.rig_ref = Some(rig);
        ed.ensure_pose_snapshot(rig);

        ed.apply_live_joint_transform(
            rig,
            motor,
            Xform {
                pos: Vec3::new(4.0, -1.0, 2.0),
                rot: Mat3::IDENTITY,
            },
        );
        let (mp, _) = ed.active_rig_joint_pivot(arm).expect("motor pivot after move");
        let p0_xf = ed.game.scene.get(hrp).unwrap().xf;
        let overlay_p = ed.rig_overlay_joint_pivot(motor, p0_xf, &c0);
        let expected = Vec3::new(6.0, 2.5, 2.0);
        assert!((mp - expected).length() < 1e-4, "mp={mp:?}");
        assert!((overlay_p - expected).length() < 1e-4, "overlay_p={overlay_p:?}");
    }
}
