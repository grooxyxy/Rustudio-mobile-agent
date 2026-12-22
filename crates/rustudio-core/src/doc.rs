//! The open document: a Roblox DOM plus undo/redo, selection and the edit
//! operations every panel and tool goes through.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use glam::Vec3;
use rbx_dom_weak::types::{CFrame, Color3uint8, Enum, Ref, Variant, Vector3};
use rbx_dom_weak::{ustr, InstanceBuilder, Ustr, WeakDom};
use rbx_reflection::ClassTag;

use crate::mech;
use crate::math::Xform;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocKind {
    /// `.rbxl` / `.rbxlx`: the root is the DataModel.
    Place,
    /// `.rbxm` / `.rbxmx`: the root's children are the model's top-level items.
    Model,
}

#[derive(Debug, Clone)]
pub enum Change {
    Prop {
        r: Ref,
        name: Ustr,
        old: Option<Variant>,
        new: Option<Variant>,
    },
    Name {
        r: Ref,
        old: String,
        new: String,
    },
    Parent {
        r: Ref,
        old: Ref,
        new: Ref,
    },
    /// Forward: the instance lives in the DOM under `parent`.
    Create {
        r: Ref,
        parent: Ref,
    },
    /// Forward: the instance lives in limbo.
    Remove {
        r: Ref,
        parent: Ref,
    },
    /// A script moved an instance from outside the DataModel (`old`, none
    /// for a parentless one) into it (doc_history.rs): undo takes it out
    /// again, keeping it alive for the script.
    Enter {
        r: Ref,
        old: Ref,
        new: Ref,
    },
    /// A script destroyed the instance: the step has it, but nothing can
    /// bring it back (Studio's undo leaves Parent nil and locked).
    Destroy {
        r: Ref,
    },
}

/// One entry in a document's change journal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mark {
    /// A property (or the Name) of an instance changed.
    Prop(Ref, Ustr),
    /// An instance was created, reparented, removed or destroyed: its whole
    /// subtree must be re-checked.
    Tree(Ref),
}

/// Who reads a journal (each keeps its own position).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reader {
    Scene = 0,
    Physics = 1,
    /// Script world queries (raycasts, region queries).
    Query = 2,
    /// A project folder's file write-back (src/project.rs).
    Project = 3,
    /// The client's own joints (crates/rustudio-physics/src/client_joints.rs).
    ClientJoints = 4,
    /// The SurfaceGuis / BillboardGuis under Workspace (crates/rustudio-engine/src/gui_input.rs).
    Gui = 5,
    /// FindFirstChild's name index (crates/rustudio-engine/src/runtime.rs).
    Children = 6,
    /// The lights under Workspace (crates/rustudio-render/src/lighting.rs).
    Lights = 7,
    /// The client DataModel's anchored parts its LocalScripts move
    /// (crates/rustudio-physics/src/physics.rs follow_client).
    ClientPhysics = 8,
    /// ParticleEmitters, Beams and Trails under Workspace (crates/rustudio-render/src/effects.rs).
    Effects = 9,
    /// Outgoing Team Create edits.
    TeamCreate = 10,
    /// CollectionService's tag index (crates/rustudio-engine/src/runtime_ext.rs GetTagged).
    Tags = 11,
    /// Sounds, audio / video instances and Wires (crates/rustudio-engine/src/domains/media.rs).
    Media = 12,
    /// Motors and IKControls (crates/rustudio-engine/src/domains/anim.rs).
    Anim = 13,
    /// GUI boxes scripts listen to (runtime_ext::fire_layout_changes).
    Layout = 14,
    /// The studio solver's connector descriptions (physics_joints.rs studio_constraints).
    SolverJoints = 15,
    /// Parts inside drawn ViewportFrames (scene.rs `Scene::viewport_frames`).
    VfScene = 16,
    /// The edit-mode plugin runtime's view of edits made outside it
    /// (src/plugin_host/edit_sync.rs).
    Plugins = 17,
    /// The plugins' GUIs: dock widgets and CoreGui in the edit viewport
    /// (src/plugin_host/widgets_ui.rs).
    PluginGui = 18,
    /// The Highlights the editor's 3D view draws (src/viewport.rs).
    Highlights = 19,
    /// The Humanoids Play drives besides the player's (src/play_npc.rs).
    Npcs = 20,
    /// The Play worker's presentation document (rustudio-render/src/snapshot.rs).
    RenderSnapshot = 21,
    /// Animator bindings to joints and bones in a rig.
    AnimatorBindings = 22,
    /// Server-side anchored / AnimationController rigs posed from Motor6D.Transform.
    ServerJoints = 23,
    /// Edit-mode Sound preview playback and on-demand Sound loading
    /// (crates/rustudio-player/src/edit_audio.rs).
    EditAudio = 24,
}

const JOURNAL_READERS: usize = Reader::EditAudio as usize + 1;

/// What a reader gets back: everything changed (rebuild), or the new marks.
pub enum Marks {
    All,
    Some(Vec<Mark>),
}

/// Change journal: lets the scene and physics update only what changed.
struct Journal {
    /// Sequence number of `marks[0]`.
    base: u64,
    marks: Vec<Mark>,
    /// Spatial queries can be idle through many unrelated UI or script
    /// changes. Retain only marks the query cache consumes until its next
    /// read. None means its next read must rebuild.
    query: Option<Vec<Mark>>,
    /// Selector inputs can outlive the general journal between GUI steps.
    styles: Option<Vec<Mark>>,
    /// Next sequence number each reader wants; None = hasn't read yet.
    read: [Option<u64>; JOURNAL_READERS],
    /// The joint graph's position (crates/rustudio-engine/src/domains/world_part.rs), read through
    /// `&self`: 0 = not reading, else the next sequence number + 1.
    graph_pos: std::sync::atomic::AtomicU64,
}

static NEXT_DOC_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct Command {
    pub label: String,
    pub changes: Vec<Change>,
    merge_key: Option<String>,
    at: Instant,
    /// Selection when the command was made; undo restores it.
    sel_before: Vec<Ref>,
    /// Selection right before it was undone; redo restores it.
    sel_after: Vec<Ref>,
    /// A ChangeHistoryService recording's display name (the editor shows it).
    display: Option<String>,
}

pub struct Document {
    pub dom: WeakDom,
    /// Removed instances wait here so undo can bring them back with the same refs.
    limbo: WeakDom,
    pub kind: DocKind,
    pub path: Option<PathBuf>,
    pub title: String,
    /// The place on Roblox this document is (opened from Roblox, round 27):
    /// Ctrl+S saves a new version there, Play reports its ids.
    pub cloud: Option<rustudio_account::CloudOrigin>,
    undo: Vec<Command>,
    redo: Vec<Command>,
    /// Bumped on every change; the renderer and panels cache against it.
    pub revision: u64,
    saved_revision: u64,
    pub selection: Vec<Ref>,
    /// Unique per document (a play copy gets a new one).
    pub id: u64,
    /// Bumped when instances are added, moved, removed or renamed.
    pub tree_revision: u64,
    /// Bumped when tree structure or style-relevant properties (Name, Tags,
    /// Attributes, Selector, Priority, StyleSheet) change.
    pub style_revision: u64,
    journal: Journal,
    /// ChangeHistoryService's state (doc_history.rs).
    history: history::History,
}

#[path = "doc_history.rs"]
mod history;
pub use history::{studio_step_name, FinishOp, HistoryEvent};

/// Studio's default for a property missing from a place file, where it
/// isn't the reflection database's: Lighting.Brightness reads 1 in Studio and
/// 1.981 from the database (round 21, terrain corpus place: its sun was twice
/// Studio's).
/// The Name a new instance of `class` gets: the name each class's
/// constructor gives it (Studio 0.748: the post effects pass
/// it to their shared base constructor Studio, e.g. Studio passes
/// "DepthOfField"; the rest by the same scan of creatable constructors),
/// else the class name. Team Create leaves Name out when it is this, and
/// `Instance.new` and Insert Object give it (a place saved from Studio
/// agrees: 1,069 of its 1,076 SpecialMeshes are "Mesh", so `part.Mesh`
/// finds the mesh a script made with `Instance.new("SpecialMesh")`).
/// Services stay as their class: RunService's real Name is "Run Service",
/// but `game.RunService` resolves by child name (runtime.rs `index_routed`
/// has no class fallback); `game["Run Service"]` finds it through
/// mech::service_class_for_name. The same table is in rustudio_net::model
/// (that crate can't depend on this one; src/live_sync.rs keeps the two
/// equal).
pub fn default_instance_name(class: &str) -> &str {
    match class {
        "BindableEvent" => "Event",
        "BindableFunction" => "Function",
        "WedgePart" => "Wedge",
        "CornerWedgePart" => "CornerWedge",
        "UnionOperation" => "Union",
        "BloomEffect" => "Bloom",
        "BlurEffect" => "Blur",
        "ColorCorrectionEffect" => "ColorCorrection",
        "ColorGradingEffect" => "ColorGrading",
        "DepthOfFieldEffect" => "DepthOfField",
        "SunRaysEffect" => "SunRays",
        "TouchTransmitter" => "TouchInterest",
        // Measured 2026-11-21: Instance.new(class).Name in Studio for every
        // creatable class (measured in Studio).
        "AnimationGraphDefinition" | "AnimationNodeDefinition" | "AnimationValueNodeDefinition" |
        "AnimationValueOutputDefinition" | "Annotation" | "AudioSearchParams" |
        "BubbleChatMessageProperties" | "CompositeValueCurve" | "CurveAnimation" |
        "DataStoreGetOptions" | "DataStoreIncrementOptions" | "DataStoreOptions" |
        "DataStoreSetOptions" | "EulerRotationCurve" | "ExperienceInviteOptions" | "FloatCurve" |
        "GetTextBoundsParams" | "HiddenSurfaceRemovalAsset" | "HumanoidController" | "MarkerCurve" |
        "PartOperationAsset" | "PluginAction" | "ReflectionMetadata" | "ReflectionMetadataCallbacks" |
        "ReflectionMetadataClass" | "ReflectionMetadataClasses" | "ReflectionMetadataEnum" |
        "ReflectionMetadataEnumItem" | "ReflectionMetadataEnums" | "ReflectionMetadataEvents" |
        "ReflectionMetadataFunctions" | "ReflectionMetadataMember" | "ReflectionMetadataProperties" |
        "ReflectionMetadataYieldFunctions" | "RotationCurve" | "StateMachineTransitionDefinition" |
        "TeleportOptions" | "TextChatMessageProperties" | "ValueCurve" | "Vector3Curve" |
        "VehicleController" | "VisualizationMode" | "VisualizationModeCategory" | "WorkspaceAnnotation" => "Instance",
        "BinaryStringValue" | "BoolValue" | "BrickColorValue" | "CFrameValue" | "Color3Value" |
        "IntValue" | "NumberValue" | "ObjectValue" | "RayValue" | "StringValue" | "Vector3Value" => "Value",
        "BlockMesh" | "FileMesh" | "SpecialMesh" => "Mesh",
        "Pants" | "Shirt" => "Clothing",
        "BodyColors" => "Body Colors",
        "GeneratedFolder" => "Folder",
        "IntersectOperation" => "Intersection",
        "NegateOperation" => "NegativePart",
        "NumberPose" => "Pose",
        "ShirtGraphic" => "Shirt Graphic",
        "TrussPart" => "Truss",
        _ => class,
    }
}

/// The attribute Studio leaves on Lighting once it has turned a place's
/// Technology into LightingStyle / PrioritizeLightingQuality (its unified
/// lighting migration); with it set, nothing is derived again.
pub const LIGHTING_MIGRATED_ATTRIBUTE: &str = "RBX_LightingTechnologyUnifiedMigration";

/// Lighting's LightingStyle (0 Realistic, 1 Soft) and
/// PrioritizeLightingQuality when the instance stores none. Already migrated
/// (LIGHTING_MIGRATED_ATTRIBUTE true, as every Team Create server's Lighting
/// is): the constructor's values, Realistic and true (0.744 Studio
/// stores 0 at and 1 at, the fields getters Studio and
/// Studio read). Not migrated (older files): Studio's migration from
/// Technology: Future → Realistic, true; ShadowMap → Soft, true; anything
/// else → Soft, false (measured too: MECHANICS.md "LightingStyle default").
pub fn lighting_style_default(inst: &rbx_dom_weak::Instance) -> (u32, bool) {
    let migrated = match inst.properties.get(&ustr("Attributes")) {
        Some(Variant::Attributes(a)) => matches!(a.get(LIGHTING_MIGRATED_ATTRIBUTE), Some(Variant::Bool(true))),
        _ => false,
    };
    if migrated {
        return (0, true);
    }
    let tech = match inst.properties.get(&ustr("Technology")) {
        Some(Variant::Enum(e)) => e.to_u32(),
        _ => crate::mech::TECHNOLOGY_SOFT[1],
    };
    (u32::from(crate::mech::TECHNOLOGY_SOFT.contains(&tech)), crate::mech::TECHNOLOGY_QUALITY.contains(&tech))
}

pub fn studio_default(class: &str, name: &str) -> Option<Variant> {
    if let Some(v) = constructor_default(class, name) {
        return Some(v);
    }
    match (class, name) {
        ("Workspace", "AuthorityMode") => Some(Variant::Enum(Enum::from_u32(1))),
        ("Lighting", "Brightness") => Some(Variant::Float32(crate::mech::LIGHTING_BRIGHTNESS_DEFAULT)),
        // Roblox Studio defaults for Lighting post-processing effects, sky/clouds, and light sources.
        ("BloomEffect", "Enabled") => Some(Variant::Bool(true)),
        ("BloomEffect", "Intensity") => Some(Variant::Float32(0.4)),
        ("BloomEffect", "Size") => Some(Variant::Float32(24.0)),
        ("BloomEffect", "Threshold") => Some(Variant::Float32(0.95)),
        ("BlurEffect", "Enabled") => Some(Variant::Bool(true)),
        ("BlurEffect", "Size") => Some(Variant::Float32(24.0)),
        ("ColorCorrectionEffect", "Enabled") => Some(Variant::Bool(true)),
        ("ColorCorrectionEffect", "Brightness") => Some(Variant::Float32(0.0)),
        ("ColorCorrectionEffect", "Contrast") => Some(Variant::Float32(0.0)),
        ("ColorCorrectionEffect", "Saturation") => Some(Variant::Float32(0.0)),
        ("ColorCorrectionEffect", "TintColor") => Some(Variant::Color3(rbx_dom_weak::types::Color3::new(1.0, 1.0, 1.0))),
        ("DepthOfFieldEffect", "Enabled") => Some(Variant::Bool(true)),
        ("DepthOfFieldEffect", "FarIntensity") => Some(Variant::Float32(0.75)),
        ("DepthOfFieldEffect", "FocusDistance") => Some(Variant::Float32(0.05)),
        ("DepthOfFieldEffect", "InFocusRadius") => Some(Variant::Float32(10.0)),
        ("DepthOfFieldEffect", "NearIntensity") => Some(Variant::Float32(0.75)),
        ("SunRaysEffect", "Enabled") => Some(Variant::Bool(true)),
        ("SunRaysEffect", "Intensity") => Some(Variant::Float32(0.25)),
        ("SunRaysEffect", "Spread") => Some(Variant::Float32(1.0)),
        ("Atmosphere", "Density") => Some(Variant::Float32(0.395)),
        ("Atmosphere", "Offset") => Some(Variant::Float32(0.0)),
        ("Atmosphere", "Glare") => Some(Variant::Float32(0.0)),
        ("Atmosphere", "Haze") => Some(Variant::Float32(0.0)),
        ("Atmosphere", "Color") => Some(Variant::Color3(rbx_dom_weak::types::Color3::new(199.0 / 255.0, 170.0 / 255.0, 107.0 / 255.0))),
        ("Atmosphere", "Decay") => Some(Variant::Color3(rbx_dom_weak::types::Color3::new(92.0 / 255.0, 60.0 / 255.0, 13.0 / 255.0))),
        ("Clouds", "Enabled") => Some(Variant::Bool(true)),
        ("Clouds", "Cover") => Some(Variant::Float32(0.5)),
        ("Clouds", "Density") => Some(Variant::Float32(0.7)),
        ("Highlight", "Enabled") => Some(Variant::Bool(true)),
        ("Highlight", "FillColor") => Some(Variant::Color3(rbx_dom_weak::types::Color3::new(1.0, 0.0, 0.0))),
        ("Highlight", "FillTransparency") => Some(Variant::Float32(0.5)),
        ("Highlight", "OutlineColor") => Some(Variant::Color3(rbx_dom_weak::types::Color3::new(1.0, 1.0, 1.0))),
        ("Highlight", "OutlineTransparency") => Some(Variant::Float32(0.0)),
        ("Highlight", "DepthMode") => Some(Variant::Enum(rbx_dom_weak::types::Enum::from_u32(0))),
        ("Clouds", "Color") => Some(Variant::Color3(rbx_dom_weak::types::Color3::new(1.0, 1.0, 1.0))),
        ("PointLight", "Enabled") => Some(Variant::Bool(true)),
        ("PointLight", "Brightness") => Some(Variant::Float32(1.0)),
        ("PointLight", "Range") => Some(Variant::Float32(8.0)),
        ("PointLight", "Color") => Some(Variant::Color3(rbx_dom_weak::types::Color3::new(1.0, 1.0, 1.0))),
        ("SpotLight", "Enabled") => Some(Variant::Bool(true)),
        ("SpotLight", "Brightness") => Some(Variant::Float32(1.0)),
        ("SpotLight", "Range") => Some(Variant::Float32(16.0)),
        ("SpotLight", "Angle") => Some(Variant::Float32(90.0)),
        ("SpotLight", "Color") => Some(Variant::Color3(rbx_dom_weak::types::Color3::new(1.0, 1.0, 1.0))),
        ("SurfaceLight", "Enabled") => Some(Variant::Bool(true)),
        ("SurfaceLight", "Brightness") => Some(Variant::Float32(1.0)),
        ("SurfaceLight", "Range") => Some(Variant::Float32(16.0)),
        ("SurfaceLight", "Angle") => Some(Variant::Float32(90.0)),
        ("SurfaceLight", "Color") => Some(Variant::Color3(rbx_dom_weak::types::Color3::new(1.0, 1.0, 1.0))),
        ("Sky", "CelestialBodiesShown") => Some(Variant::Bool(true)),
        ("Sky", "MoonAngularSize") => Some(Variant::Float32(11.0)),
        ("Sky", "SunAngularSize") => Some(Variant::Float32(21.0)),
        ("Sky", "StarCount") => Some(Variant::Int32(3000)),
        // Studio's UICorner default; the reflection database has none, and
        // files saved at the default leave it out (Place B's index UI).
        ("UICorner", "CornerRadius") => Some(Variant::UDim(rbx_dom_weak::types::UDim::new(0.0, 8))),
        ("UIBlur", "Enabled") => Some(Variant::Bool(true)),
        ("UIBlur", "Color") => Some(Variant::Color3(rbx_dom_weak::types::Color3::new(1.0, 1.0, 1.0))),
        ("UIBlur", "Strength") => Some(Variant::Enum(rbx_dom_weak::types::Enum::from_u32(2))),
        ("UIBlur", "Transparency") => Some(Variant::Float32(0.0)),
        ("UIShadow", "Enabled") => Some(Variant::Bool(true)),
        ("UIShadow", "ShowBehindParent") => Some(Variant::Bool(true)),
        ("UIShadow", "Transparency") => Some(Variant::Float32(0.5)),
        ("UIShadow", "Color") => Some(Variant::Color3(rbx_dom_weak::types::Color3::new(0.0, 0.0, 0.0))),
        ("UIShadow", "BlurRadius") => Some(Variant::UDim(rbx_dom_weak::types::UDim::new(0.0, 8))),
        ("UIShadow", "Offset") => Some(Variant::UDim2(rbx_dom_weak::types::UDim2::new(rbx_dom_weak::types::UDim::new(0.0, 0), rbx_dom_weak::types::UDim::new(0.0, 4)))),
        ("UIShadow", "Spread") => Some(Variant::UDim2(rbx_dom_weak::types::UDim2::new(rbx_dom_weak::types::UDim::new(0.0, 0), rbx_dom_weak::types::UDim::new(0.0, 0)))),
        ("Path2D", "Visible") => Some(Variant::Bool(true)),
        ("Path2D", "Thickness") => Some(Variant::Float32(1.0)),
        ("Path2D", "Color3") => Some(Variant::Color3(rbx_dom_weak::types::Color3::new(0.0, 0.0, 0.0))),
        ("Path2D", "ZIndex") => Some(Variant::Int32(1)),
        ("Path2D", "Closed") => Some(Variant::Bool(false)),
        ("UIDragDetector", "Selectable") => Some(Variant::Bool(true)),
        ("UIGradient", "Scale") => Some(Variant::Float32(1.0)),
        ("Model", "Scale") => Some(Variant::Float32(1.0)),
        (c, "Scale") if is_a(c, "Model") => Some(Variant::Float32(1.0)),
        ("UIGradient", "Type") => Some(Variant::Enum(rbx_dom_weak::types::Enum::from_u32(0))),
        ("UIGradient", "TileMode") => Some(Variant::Enum(rbx_dom_weak::types::Enum::from_u32(0))),
        // Every instance's (a plugin reads false: ); the
        // reflection database has no default.
        (_, "RobloxLocked") => Some(Variant::Bool(false)),
        // Every instance's: the empty set (Studio reads an empty
        // SecurityCapabilities; the reflection database has no default).
        (_, "Capabilities") => Some(Variant::SecurityCapabilities(rbx_dom_weak::types::SecurityCapabilities::from_bits(0))),
        // The other BaseParts are Smooth on every face from the constructor
        // (measured: MeshPart, CornerWedgePart, UnionOperation …; Part and
        // its kin are in constructor_default); the reflection database still
        // has the old Studs top / Inlet bottom. TrussPart keeps its own.
        (
            c,
            "TopSurface" | "BottomSurface" | "FrontSurface" | "BackSurface" | "LeftSurface" | "RightSurface",
        ) if c != "TrussPart" && is_a(c, "BasePart") => {
            Some(Variant::Enum(rbx_dom_weak::types::Enum::from_u32(0)))
        }
        _ => None,
    }
}

/// A property's class default, as `Document::prop` reads a missing one
/// (Studio's measured values first, then the reflection database's, its
/// serialized name followed). It is also what a Team Create server leaves out
/// of a record.
pub fn class_default(class: &str, name: &str) -> Option<Variant> {
    prop_plan(ustr(class), ustr(name)).and_then(|p| p.fixed.clone())
}

/// What `Instance.new(class)` reads in Studio where the reflection
/// database's default (or, for classes newer than it, the API stubs') is
/// wrong. A Team Create server leaves a property out of a record when it
/// equals this value, so the live model reads the same through it.
/// Measured 2026-11-21 in Studio for every creatable class, compared with a
/// bare rustudio instance (measuring Studio lists any
/// difference left); services (Lighting, Terrain) from the Team Create mass
/// test: values the server omitted that Studio reads.
pub fn constructor_default(class: &str, name: &str) -> Option<Variant> {
    use rbx_dom_weak::types::{Content, ContentId, Enum};
    const SMOOTH: u32 = 0;
    const STUDS: u32 = 3;
    const INLET: u32 = 4;
    let id = |s: &str| Some(Variant::ContentId(ContentId::from(s.to_string())));
    match (class, name) {
        // The Part constructor's Studs top / Inlet bottom (Insert Part makes
        // them Smooth: new_part); WedgePart has an Inlet bottom only.
        ("Part" | "Seat" | "SpawnLocation" | "VehicleSeat" | "Terrain", "TopSurface") => Some(Variant::Enum(Enum::from_u32(STUDS))),
        ("WedgePart", "TopSurface") => Some(Variant::Enum(Enum::from_u32(SMOOTH))),
        ("Part" | "Seat" | "SpawnLocation" | "VehicleSeat" | "Terrain" | "WedgePart", "BottomSurface") => {
            Some(Variant::Enum(Enum::from_u32(INLET)))
        }
        // The constructor's (and the reflection database's) false; Studio's
        // new-place template turns it on (Document::new_place does too).
        ("Lighting", "GlobalShadows") => Some(Variant::Bool(false)),
        ("AdGui", "Active" | "AutoLocalize" | "EnableVideoAds" | "Enabled" | "ResetOnSpawn") => Some(Variant::Bool(true)),
        ("AdGui", "Face") => Some(Variant::Enum(Enum::from_u32(5))), // Front
        ("AdGui", "FallbackImageContent") => Some(Variant::Content(Content::none())),
        ("AudioDeviceInput", "Active") => Some(Variant::Bool(false)),
        ("AudioSearchParams", "MaxDuration") => Some(Variant::Int32(i32::MAX)),
        ("AvatarAccessoryRules", n) if n.ends_with("AccessoryOverride") => Some(Variant::Int64(-1)),
        ("AvatarAnimationRules", n) if n.ends_with("AnimationOverride") => Some(Variant::Int64(-1)),
        ("AvatarBodyRules", n) if n.ends_with("Override") => Some(Variant::Int64(-1)),
        // (Not the Classic* / *Shoes ones: Studio can't read those.)
        (
            "AvatarClothingRules",
            "DressSkirtAccessoryOverride" | "JacketAccessoryOverride" | "PantsAccessoryOverride" | "ShirtAccessoryOverride"
            | "ShortsAccessoryOverride" | "SweaterAccessoryOverride" | "TShirtAccessoryOverride",
        ) => Some(Variant::Int64(-1)),
        ("Camera" | "ViewportCamera", "OrthographicSize") => Some(Variant::Float32(35.0)),
        ("ViewportCamera", "ViewStretch") => Some(Variant::Float32(1.0)),
        // An asset number, not a content id.
        ("CharacterMesh", "MeshId" | "BaseTextureId" | "OverlayTextureId") => Some(Variant::Int64(0)),
        ("DataStoreGetOptions", "UseCache") => Some(Variant::Bool(true)),
        ("DebuggerWatch", "Expression") => Some(Variant::String(String::new())),
        ("GetTextBoundsParams", "Size") => Some(Variant::Float32(20.0)),
        ("ScrollingFrame", "TopImage") => id("rbxasset://textures/ui/Scroll/scroll-top.png"),
        ("ScrollingFrame", "MidImage") => id("rbxasset://textures/ui/Scroll/scroll-middle.png"),
        ("ScrollingFrame", "BottomImage") => id("rbxasset://textures/ui/Scroll/scroll-bottom.png"),
        ("SurfaceAppearance", "SurfaceSlot") => Some(Variant::Int32(-1)),
        _ => None,
    }
}

/// The instance-independent part of `Document::prop`'s fallback chain.
struct PropPlan {
    stored_as: Option<Ustr>,
    twin: Option<Ustr>,
    /// Studio's or the reflection database's default (or the empty id of a
    /// content property): returned before the XML twin is looked at.
    fixed: Option<Variant>,
    xml: Ustr,
    xml_default: Option<Variant>,
    upper: Option<String>,
}

/// None when the class isn't in the reflection database (prop gives None).
fn prop_plan(class: Ustr, key: Ustr) -> Option<std::rc::Rc<PropPlan>> {
    thread_local! {
        static PLANS: std::cell::RefCell<rustc_hash::FxHashMap<(Ustr, Ustr), Option<std::rc::Rc<PropPlan>>>> =
            Default::default();
    }
    if let Some(p) = PLANS.with(|m| m.borrow().get(&(class, key)).cloned()) {
        return p;
    }
    let name = key.as_str();
    let plan = (|| {
        let db = db();
        let Some(c) = db.classes.get(class.as_str()) else {
            // Newer than the reflection database: only a measured default.
            return Some(std::rc::Rc::new(PropPlan {
                stored_as: None,
                twin: None,
                fixed: Some(studio_default(class.as_str(), name)?),
                xml: ustr(&format!("{name}_XML")),
                xml_default: None,
                upper: None,
            }));
        };
        let stored_as = db.superclasses_iter(c).find_map(|c| match &c.properties.get(name)?.kind {
            rbx_reflection::PropertyKind::Canonical {
                serialization: rbx_reflection::PropertySerialization::SerializesAs(alt),
            } => Some(alt.to_string()),
            _ => None,
        });
        let twin = content_twin(name);
        let fixed = studio_default(class.as_str(), name)
            .or_else(|| {
                db.find_default_property(c, name)
                    .or_else(|| stored_as.as_deref().and_then(|alt| db.find_default_property(c, alt)))
                    .cloned()
            })
            .or_else(|| {
                // The legacy name of a Content twin with no default of its
                // own: the twin's (Sky.MoonTextureId reads the constructor's
                // rbxasset://sky/moon.jpg: 0.748 Studio).
                let t = twin?;
                match db.find_default_property(c, t)? {
                    Variant::Content(content) => content
                        .as_uri()
                        .map(|u| Variant::ContentId(rbx_dom_weak::types::ContentId::from(u.to_string()))),
                    _ => None,
                }
            })
            .or_else(|| {
                // A content property the class has but nothing set: the
                // empty id (MeshPart.TextureID reads "" in Roblox, not nil).
                // (Only a content property: CharacterMesh.MeshId is an asset
                // number, and reads 0.)
                let content = db.superclasses_iter(c).find_map(|c| c.properties.get(name)).is_some_and(|p| {
                    matches!(p.data_type, rbx_reflection::DataType::Value(rbx_dom_weak::types::VariantType::ContentId))
                });
                (twin.is_some() && content)
                    .then(|| Variant::ContentId(rbx_dom_weak::types::ContentId::from(String::new())))
            });
        let xml = format!("{name}_XML");
        let xml_default = db.find_default_property(c, &xml).cloned();
        let mut chars = name.chars();
        let upper = match chars.next() {
            Some(ch) if ch.is_ascii_lowercase() => Some(ch.to_ascii_uppercase().to_string() + chars.as_str()),
            _ => None,
        };
        Some(std::rc::Rc::new(PropPlan {
            stored_as: stored_as.map(|s| ustr(&s)),
            twin: twin.map(ustr),
            fixed,
            xml: ustr(&xml),
            xml_default,
            upper,
        }))
    })();
    PLANS.with(|m| m.borrow_mut().insert((class, key), plan.clone()));
    plan
}

pub fn db() -> &'static rbx_reflection::ReflectionDatabase<'static> {
    rbx_reflection_database::get().unwrap_or_else(|_| rbx_reflection_database::get_bundled())
}

/// Coerces mismatched string/content property variants to the type expected by
/// the reflection database so `rbx_binary::to_writer` / `rbx_xml::to_writer_default`
/// do not fail on Toolbox/legacy models (e.g. `PackageLink.PackageContent` stored
/// as `Variant::String` when reflection expects `VariantType::Content`).
fn coerce_property_for_serialization(class: &str, name: &str, value: &Variant) -> Option<Variant> {
    use rbx_dom_weak::types::{BinaryString, Color3, Color3uint8, Content, ContentId, SharedString, VariantType};
    let database = db();
    let class_desc = database.classes.get(class)?;
    let prop_desc = database
        .superclasses_iter(class_desc)
        .find_map(|c| c.properties.get(name))?;
    let target_desc = match &prop_desc.kind {
        rbx_reflection::PropertyKind::Canonical {
            serialization: rbx_reflection::PropertySerialization::SerializesAs(alt),
        } => database
            .superclasses_iter(class_desc)
            .find_map(|c| c.properties.get(alt as &str))
            .unwrap_or(prop_desc),
        _ => prop_desc,
    };
    let rbx_reflection::DataType::Value(expected) = target_desc.data_type else {
        return None;
    };
    if value.ty() == expected {
        return match value {
            Variant::ColorSequence(cs) => normalize_color_sequence_variant(cs).map(Variant::ColorSequence),
            Variant::NumberSequence(ns) => normalize_number_sequence_variant(ns).map(Variant::NumberSequence),
            _ => None,
        };
    }
    match (expected, value) {
        (VariantType::Content, Variant::String(s)) => Some(Variant::Content(if s.is_empty() {
            Content::none()
        } else {
            Content::from_uri(s.clone())
        })),
        (VariantType::Content, Variant::ContentId(c)) => {
            let s = c.as_str();
            Some(Variant::Content(if s.is_empty() {
                Content::none()
            } else {
                Content::from_uri(s.to_string())
            }))
        }
        (VariantType::ContentId, Variant::String(s)) => {
            Some(Variant::ContentId(ContentId::from(s.clone())))
        }
        (VariantType::ContentId, Variant::Content(c)) => {
            Some(Variant::ContentId(ContentId::from(c.as_uri().unwrap_or("").to_string())))
        }
        (VariantType::String, Variant::ContentId(c)) => {
            Some(Variant::String(c.as_str().to_string()))
        }
        (VariantType::String, Variant::Content(c)) => {
            Some(Variant::String(c.as_uri().unwrap_or("").to_string()))
        }
        (VariantType::BinaryString, Variant::String(s)) => {
            Some(Variant::BinaryString(BinaryString::from(s.as_bytes().to_vec())))
        }
        (VariantType::BinaryString, Variant::ContentId(c)) => {
            Some(Variant::BinaryString(BinaryString::from(c.as_str().as_bytes().to_vec())))
        }
        (VariantType::SharedString, Variant::String(s)) => {
            Some(Variant::SharedString(SharedString::new(s.as_bytes().to_vec())))
        }
        (VariantType::SharedString, Variant::BinaryString(b)) => {
            Some(Variant::SharedString(SharedString::new(AsRef::<[u8]>::as_ref(b).to_vec())))
        }
        (VariantType::Color3uint8, Variant::Color3(c)) => Some(Variant::Color3uint8(Color3uint8::new(
            (c.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (c.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (c.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        ))),
        (VariantType::Color3, Variant::Color3uint8(c)) => Some(Variant::Color3(Color3::new(
            c.r as f32 / 255.0,
            c.g as f32 / 255.0,
            c.b as f32 / 255.0,
        ))),
        (VariantType::Float32, Variant::Float64(v)) => Some(Variant::Float32(*v as f32)),
        (VariantType::Float32, Variant::Int32(v)) => Some(Variant::Float32(*v as f32)),
        (VariantType::Float32, Variant::Int64(v)) => Some(Variant::Float32(*v as f32)),
        (VariantType::Float64, Variant::Float32(v)) => Some(Variant::Float64(f64::from(*v))),
        (VariantType::Float64, Variant::Int32(v)) => Some(Variant::Float64(f64::from(*v))),
        (VariantType::Int32, Variant::Int64(v)) => i32::try_from(*v).ok().map(Variant::Int32),
        (VariantType::Int64, Variant::Int32(v)) => Some(Variant::Int64(i64::from(*v))),
        _ => None,
    }
}

fn normalize_color_sequence_variant(cs: &rbx_dom_weak::types::ColorSequence) -> Option<rbx_dom_weak::types::ColorSequence> {
    use rbx_dom_weak::types::{Color3, ColorSequence, ColorSequenceKeypoint};
    let mut kps: Vec<ColorSequenceKeypoint> = cs
        .keypoints
        .iter()
        .map(|k| {
            let t = if k.time.is_finite() { k.time.clamp(0.0, 1.0) } else { 0.0 };
            let c = Color3::new(
                if k.color.r.is_finite() { k.color.r.clamp(0.0, 1.0) } else { 1.0 },
                if k.color.g.is_finite() { k.color.g.clamp(0.0, 1.0) } else { 1.0 },
                if k.color.b.is_finite() { k.color.b.clamp(0.0, 1.0) } else { 1.0 },
            );
            ColorSequenceKeypoint::new(t, c)
        })
        .collect();
    kps.sort_by(|a, b| a.time.total_cmp(&b.time));
    if kps.is_empty() {
        let white = Color3::new(1.0, 1.0, 1.0);
        kps.push(ColorSequenceKeypoint::new(0.0, white));
        kps.push(ColorSequenceKeypoint::new(1.0, white));
    } else {
        if kps[0].time > 0.0 {
            let first = kps[0];
            kps.insert(0, ColorSequenceKeypoint::new(0.0, first.color));
        } else {
            kps[0].time = 0.0;
        }
        if kps.last().unwrap().time < 1.0 {
            let last = *kps.last().unwrap();
            kps.push(ColorSequenceKeypoint::new(1.0, last.color));
        } else {
            kps.last_mut().unwrap().time = 1.0;
        }
    }
    let normalized = ColorSequence { keypoints: kps };
    (normalized != *cs).then_some(normalized)
}

fn normalize_number_sequence_variant(ns: &rbx_dom_weak::types::NumberSequence) -> Option<rbx_dom_weak::types::NumberSequence> {
    use rbx_dom_weak::types::{NumberSequence, NumberSequenceKeypoint};
    let mut kps: Vec<NumberSequenceKeypoint> = ns
        .keypoints
        .iter()
        .map(|k| {
            let t = if k.time.is_finite() { k.time.clamp(0.0, 1.0) } else { 0.0 };
            let v = if k.value.is_finite() { k.value } else { 0.0 };
            let e = if k.envelope.is_finite() { k.envelope.max(0.0) } else { 0.0 };
            NumberSequenceKeypoint::new(t, v, e)
        })
        .collect();
    kps.sort_by(|a, b| a.time.total_cmp(&b.time));
    if kps.is_empty() {
        kps.push(NumberSequenceKeypoint::new(0.0, 0.0, 0.0));
        kps.push(NumberSequenceKeypoint::new(1.0, 0.0, 0.0));
    } else {
        if kps[0].time > 0.0 {
            let first = kps[0];
            kps.insert(0, NumberSequenceKeypoint::new(0.0, first.value, first.envelope));
        } else {
            kps[0].time = 0.0;
        }
        if kps.last().unwrap().time < 1.0 {
            let last = *kps.last().unwrap();
            kps.push(NumberSequenceKeypoint::new(1.0, last.value, last.envelope));
        } else {
            kps.last_mut().unwrap().time = 1.0;
        }
    }
    let normalized = NumberSequence { keypoints: kps };
    (normalized != *ns).then_some(normalized)
}

fn dom_needs_serialization_sanitization(dom: &WeakDom, roots: &[Ref]) -> bool {
    let mut stack: Vec<Ref> = roots.to_vec();
    while let Some(r) = stack.pop() {
        let Some(inst) = dom.get_by_ref(r) else {
            continue;
        };
        if matches!(inst.class.as_str(), "TextLabel" | "TextButton" | "TextBox")
            && matches!(inst.properties.get(&ustr("TextScaled")), Some(Variant::Bool(true)))
            && !matches!(inst.properties.get(&ustr("TextWrapped")), Some(Variant::Bool(true)))
        {
            return true;
        }
        for (name, val) in &inst.properties {
            if coerce_property_for_serialization(inst.class.as_str(), name.as_str(), val).is_some() {
                return true;
            }
        }
        stack.extend_from_slice(inst.children());
    }
    false
}

/// Sanitizes all instances reachable from `roots` in `dom` so mismatched
/// `Content` / `ContentId` / `String` properties match the reflection database
/// before `rbx_binary::to_writer` / `rbx_xml::to_writer_default` export.
pub fn sanitize_dom_for_serialization(dom: &mut WeakDom, roots: &[Ref]) {
    let mut stack: Vec<Ref> = roots.to_vec();
    while let Some(r) = stack.pop() {
        let Some(inst) = dom.get_by_ref_mut(r) else {
            continue;
        };
        let class = inst.class;
        let updates: Vec<(Ustr, Variant)> = inst
            .properties
            .iter()
            .filter_map(|(name, val)| {
                coerce_property_for_serialization(class.as_str(), name.as_str(), val)
                    .map(|fixed| (*name, fixed))
            })
            .collect();
        for (name, fixed) in updates {
            inst.properties.insert(name, fixed);
        }
        if matches!(class.as_str(), "TextLabel" | "TextButton" | "TextBox")
            && matches!(inst.properties.get(&ustr("TextScaled")), Some(Variant::Bool(true)))
            && !matches!(inst.properties.get(&ustr("TextWrapped")), Some(Variant::Bool(true)))
        {
            inst.properties.insert(ustr("TextWrapped"), Variant::Bool(true));
        }
        if class.as_str() == "Sound" {
            if let Some(pitch) = inst.properties.remove(&ustr("Pitch")) {
                let speed_is_default = match inst.properties.get(&ustr("PlaybackSpeed")) {
                    None => true,
                    Some(Variant::Float32(v)) => (*v - 1.0).abs() < 1e-6,
                    Some(Variant::Float64(v)) => (*v - 1.0).abs() < 1e-6,
                    _ => false,
                };
                if speed_is_default {
                    inst.properties.insert(ustr("PlaybackSpeed"), pitch);
                }
            }
        }
        stack.extend_from_slice(inst.children());
    }
}

/// Services Studio keeps for the session only (never saved with the place):
/// the plugin host puts plugin widgets and plugin GUI in them.
pub const UNSAVED_SERVICES: &[&str] = &[
    "PluginGuiService",
    "RobloxPluginGuiService",
    "CoreGui",
    "StudioService",
    "PluginDebugService",
    "ScriptEditorService",
];

/// Whether `r` is in (or is) one of the UNSAVED_SERVICES.
pub fn in_unsaved_service(d: &Document, r: Ref) -> bool {
    let root = d.dom.root_ref();
    let mut cur = r;
    while let Some(i) = d.dom.get_by_ref(cur) {
        if i.parent() == root {
            // (A service itself appearing, as GetService makes one a file
            // left out, isn't an edit of the place either: Studio has them all.)
            return UNSAVED_SERVICES.contains(&i.class.as_str()) || (cur == r && is_service(i.class.as_str()));
        }
        cur = i.parent();
    }
    // (Removed: no longer anywhere; limbo instances count as the place's.)
    false
}

// ------------------------------------------- property readers (shared)

#[inline]
pub fn f32_of(v: Option<Variant>) -> Option<f32> {
    match v? {
        Variant::Float32(f) => Some(f),
        Variant::Float64(f) => Some(f as f32),
        Variant::Int32(i) => Some(i as f32),
        _ => None,
    }
}

#[inline]
pub fn vec3_of(v: Option<Variant>) -> Option<Vec3> {
    match v? {
        Variant::Vector3(v) => Some(Vec3::new(v.x, v.y, v.z)),
        _ => None,
    }
}

#[inline]
pub fn xform_of(doc: &Document, r: Ref) -> Option<Xform> {
    let key = crate::ukey!("CFrame");
    let inst = doc.dom.get_by_ref(r)?;
    // The pose journal normally points to a saved CFrame. Read the borrowed
    // value directly; older parts can still need the property fallback.
    let xf = match inst.properties.get(&key) {
        Some(Variant::CFrame(cf)) => Xform::from_cframe(cf),
        Some(_) => return None,
        None => match doc.prop_key(r, key)? {
            Variant::CFrame(cf) => Xform::from_cframe(&cf),
            _ => return None,
        },
    };
    // Old places can hold slightly skewed rotations.
    Some(xf.orthonormalized())
}

/// `Instance:IsA` against the reflection database.
pub fn is_a(class: &str, base: &str) -> bool {
    if class == base {
        return true;
    }
    // Memoized: engine code asks this per part per frame in places, and
    // every script property read or method call asks it many times (each
    // engine domain checks the class). Keyed by the strings themselves,
    // base first: interning both names for the key (two locked, hashed
    // lookups in the global string table) was the single largest cost of
    // a property read from Luau (Ustr::from: 10-14 % of a Play frame).
    thread_local! {
        static CACHE: std::cell::RefCell<rustc_hash::FxHashMap<Box<str>, rustc_hash::FxHashMap<Box<str>, bool>>> =
            Default::default();
    }
    if let Some(v) = CACHE.with(|c| c.borrow().get(base).and_then(|m| m.get(class).copied())) {
        return v;
    }
    let db = db();
    let v = match db.classes.get(class) {
        Some(c) => db.superclasses_iter(c).any(|d| d.name == base),
        // Classes newer than the reflection database (UIBlur,
        // ParticleEmitter2D…): the API dump's hierarchy.
        None => {
            crate::api::get().is_some_and(|a| a.is_a(class, base))
                || (matches!(base, "Instance" | "Object") && crate::mech::DATAMODEL_SERVICES.contains(&class))
        }
    };
    CACHE.with(|c| c.borrow_mut().entry(base.into()).or_default().insert(class.into(), v));
    v
}

pub fn is_service(class: &str) -> bool {
    db().classes
        .get(class)
        .is_some_and(|c| c.tags.contains(&ClassTag::Service))
}

/// Returns `true` for non-service classes tagged `NotReplicated` (direct or
/// inherited, e.g. `Camera` / `ViewportCamera`), while preserving Team Create
/// server services (`ServerScriptService`, `ServerStorage`, `Chat`, etc.).
pub fn is_non_replicated_non_service(class: &str) -> bool {
    if is_service(class) {
        return false;
    }
    if class == "Camera" || class == "ViewportCamera" {
        return true;
    }
    let classes = &db().classes;
    let mut cur: Option<&str> = Some(class);
    let mut guard = 0usize;
    while let Some(c) = cur {
        guard += 1;
        if guard > 32 || matches!(c, "Object" | "Instance" | "<<<ROOT>>>") {
            break;
        }
        if let Some(info) = classes.get(c) {
            if info.tags.contains(&ClassTag::Service) {
                return false;
            }
            if info.tags.contains(&ClassTag::NotReplicated) {
                return true;
            }
            cur = info.superclass.as_deref();
        } else {
            break;
        }
    }
    if let Some(api) = crate::api::get() {
        let mut cur_api: Option<&str> = Some(class);
        let mut guard_api = 0usize;
        while let Some(c) = cur_api {
            guard_api += 1;
            if guard_api > 32 || matches!(c, "Object" | "Instance" | "<<<ROOT>>>") {
                break;
            }
            if let Some(info) = api.classes.get(c) {
                if info.service {
                    return false;
                }
                if info.not_replicated {
                    return true;
                }
                cur_api = info.superclass.as_deref();
            } else {
                break;
            }
        }
    }
    false
}

pub fn is_creatable(class: &str) -> bool {
    if !is_script_creatable(class) {
        return false;
    }
    match db().classes.get(class) {
        Some(c) => !c.tags.contains(&ClassTag::Deprecated),
        None => crate::api::get()
            .and_then(|a| a.classes.get(class))
            .is_some_and(|c| c.creatable && !c.service),
    }
}

/// What `Instance.new` accepts: Studio creates deprecated classes too
/// (FunctionalTest, Hint, Message); only the Insert Object list hides them.
pub fn is_script_creatable(class: &str) -> bool {
    match db().classes.get(class) {
        Some(c) => !c.tags.contains(&ClassTag::NotCreatable) && !c.tags.contains(&ClassTag::Service),
        // Newer than the reflection database: as the API dump says.
        None => crate::api::get()
            .and_then(|a| a.classes.get(class))
            .is_some_and(|c| c.creatable && !c.service),
    }
}

/// A property's enum item as its value (`Variant::Enum` / `Variant::EnumItem`).
pub fn enum_u32(v: Option<Variant>) -> Option<u32> {
    match v? {
        Variant::Enum(e) => Some(e.to_u32()),
        Variant::EnumItem(e) => Some(e.value),
        _ => None,
    }
}

/// The MaterialVariant a part is drawn with: its MaterialVariant name, else
/// MaterialService's `<Material>Name` override for its Material; the variant
/// (in MaterialService, same BaseMaterial) gives its ColorMap and StudsPerTile.
/// MaterialService.Use2022Materials (absent: false, the pre-2022 table,
/// which is what Studio draws for a place without the setting).
pub fn use_2022_materials(doc: &Document) -> bool {
    doc.find_child(doc.dom.root_ref(), "MaterialService")
        .and_then(|ms| {
            // Consult serialized values before reflection defaults: the API
            // property can default false while the XML property stores true.
            ["Use2022Materials", "Use2022MaterialsXml"]
                .iter()
                .find_map(|k| match doc.dom.get_by_ref(ms)?.properties.get(&rbx_dom_weak::ustr(k)).cloned() {
                    Some(Variant::Bool(b)) => Some(b),
                    _ => None,
                })
        })
        .unwrap_or(false)
}

/// A Content property's id as a string (an EditableImage / EditableMesh
/// resolves to its current generated id), trimmed; None when empty.
pub fn content_string(v: Option<Variant>) -> Option<String> {
    match v? {
        Variant::ContentId(c) => Some(c.as_str().to_string()),
        Variant::Content(c) => c.as_uri().map(str::to_string).or_else(|| {
            c.as_object().and_then(|o| crate::editable_source::content_uri(o, None))
        }),
        Variant::String(s) => Some(s),
        _ => None,
    }
    // Roblox reads content ids trimmed (Place B has "…?id=125882923   ").
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty())
}

/// Built-in fallback enums that may predate the bundled reflection database
/// or API dump (e.g. `Enum.AuthorityMode` for Server Authority).
pub const BUILTIN_ENUMS: &[(&str, &[(&str, u32)])] = &[
    ("AuthorityMode", &[("Server", 0), ("Automatic", 1)]),
];

/// Items for a built-in fallback enum, if `enum_type` is registered.
pub fn builtin_enum_items(enum_type: &str) -> Option<&'static [(&'static str, u32)]> {
    BUILTIN_ENUMS
        .iter()
        .find(|(name, _)| *name == enum_type)
        .map(|(_, items)| *items)
}

/// `Enum.<enum_type>.<name>`'s value, from the reflection database (else the
/// API dump or built-in fallback); a legacy name is the item it became (the
/// dump's LegacyNames).
pub fn enum_item_value(enum_type: &str, name: &str) -> Option<u32> {
    enum_item_by_name(enum_type, name).map(|(_, value)| value)
}

/// The canonical name and value, preserving reflection's exact-name and
/// legacy-name precedence before falling back to a dump-only or built-in enum.
pub fn enum_item_by_name(enum_type: &str, name: &str) -> Option<(&'static str, u32)> {
    match db().enums.get(enum_type) {
        Some(e) => {
            let (name, value) = e.items.get_key_value(name).or_else(|| {
                let now = crate::api::get()?.legacy_enum_items.get(&(enum_type.to_string(), name.to_string()))?;
                e.items.get_key_value(now.as_str())
            })?;
            Some((*name, *value))
        }
        None => crate::api::get()
            .and_then(|api| api.enums.get(enum_type))
            .and_then(|items| items.iter().find(|(n, _)| n == name).map(|(n, v)| (n.as_str(), *v)))
            .or_else(|| {
                builtin_enum_items(enum_type)?
                    .iter()
                    .find(|(n, _)| *n == name)
                    .copied()
            }),
    }
}

/// The name of `Enum.<enum_type>`'s item `value` (the reflection database,
/// else the API dump or built-in fallback).
pub fn enum_item_name(enum_type: &str, value: u32) -> Option<String> {
    match db().enums.get(enum_type) {
        Some(e) => e.items.iter().find(|(_, v)| **v == value).map(|(k, _)| k.to_string()),
        None => crate::api::get()
            .and_then(|api| api.enums.get(enum_type))
            .and_then(|items| items.iter().find(|(_, v)| *v == value).map(|(n, _)| n.clone()))
            .or_else(|| {
                builtin_enum_items(enum_type)?
                    .iter()
                    .find(|(_, v)| *v == value)
                    .map(|(n, _)| (*n).to_string())
            }),
    }
}

fn server_authority_docs() -> &'static std::sync::Mutex<std::collections::HashSet<u64>> {
    static DOCS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<u64>>> =
        std::sync::OnceLock::new();
    DOCS.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

/// Records whether `doc_id` currently has `Workspace.AuthorityMode == Server`
/// so callers that only hold a `doc_id` (such as `player_owned_roots`) can
/// enforce Server Authority without a `&Document`.
pub fn sync_doc_server_authority(doc_id: u64, enabled: bool) {
    if let Ok(mut set) = server_authority_docs().lock() {
        if enabled {
            set.insert(doc_id);
        } else {
            set.remove(&doc_id);
        }
    }
}

/// Whether `doc_id` was last observed with `Workspace.AuthorityMode == Server`.
pub fn doc_id_server_authority(doc_id: u64) -> bool {
    server_authority_docs()
        .lock()
        .is_ok_and(|set| set.contains(&doc_id))
}

/// Whether `Workspace.AuthorityMode` is set to `Enum.AuthorityMode.Server` (`Enum(0)`).
pub fn workspace_server_authority(d: &Document) -> bool {
    let enabled = d.workspace().is_some_and(|ws| {
        matches!(
            d.prop(ws, "AuthorityMode"),
            Some(Variant::Enum(e)) if e.to_u32() == 0
        )
    });
    sync_doc_server_authority(d.id, enabled);
    enabled
}

fn limbo_dom() -> WeakDom {
    WeakDom::new(InstanceBuilder::new("Folder").with_name("Limbo"))
}

fn estimate_variant_bytes(v: &Variant) -> usize {
    match v {
        Variant::BinaryString(b) => AsRef::<[u8]>::as_ref(b).len() + 32,
        Variant::SharedString(s) => s.data().len() + 32,
        Variant::String(s) => s.len() + 24,
        Variant::Attributes(a) => {
            a.iter()
                .map(|(k, val)| k.len() + 24 + estimate_variant_bytes(val))
                .sum::<usize>()
                + 32
        }
        _ => std::mem::size_of::<Variant>(),
    }
}

fn estimate_change_bytes(c: &Change) -> usize {
    let base = std::mem::size_of::<Change>();
    match c {
        Change::Prop { old, new, .. } => {
            base + old.as_ref().map_or(0, estimate_variant_bytes)
                + new.as_ref().map_or(0, estimate_variant_bytes)
        }
        Change::Name { old, new, .. } => base + old.len() + new.len(),
        _ => base,
    }
}

fn estimate_command_bytes(cmd: &Command) -> usize {
    std::mem::size_of::<Command>()
        + cmd.label.len()
        + cmd.merge_key.as_ref().map_or(0, |k| k.len())
        + cmd.display.as_ref().map_or(0, |d| d.len())
        + (cmd.sel_before.len() + cmd.sel_after.len()) * std::mem::size_of::<Ref>()
        + cmd.changes.iter().map(estimate_change_bytes).sum::<usize>()
}

pub fn new_part(
    name: &str,
    shape: u32,
    pos: glam::Vec3,
    size: glam::Vec3,
    color: [u8; 3],
) -> InstanceBuilder {
    let mut b = InstanceBuilder::new("Part")
        .with_name(name)
        .with_property("Anchored", true)
        .with_property("Size", Vector3::new(size.x, size.y, size.z))
        .with_property(
            "CFrame",
            CFrame::new(
                Vector3::new(pos.x, pos.y, pos.z),
                CFrame::identity().orientation,
            ),
        )
        .with_property("Color", Color3uint8::new(color[0], color[1], color[2]))
        // Insert Part's smooth faces: the constructor's are a Studs top and
        // an Inlet bottom (constructor_default).
        .with_property("TopSurface", Enum::from_u32(0))
        .with_property("BottomSurface", Enum::from_u32(0));
    // Block is the default shape; wedge classes have no Shape property at all.
    if shape != 1 {
        b.add_property("Shape", Enum::from_u32(shape));
    }
    b
}

impl Document {
    fn from_dom(mut dom: WeakDom, kind: DocKind, path: Option<PathBuf>, title: String) -> Self {
        // Instances of a class share their common property values from here
        // on (rbx_dom_weak's PropMap): ~1 GB less on a 180 000 instance place.
        // RUSTUDIO_NO_SHARE_PROPS=1 leaves every instance with its own
        // values, to rule the sharing in or out of a property bug.
        static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*OFF.get_or_init(|| std::env::var_os("RUSTUDIO_NO_SHARE_PROPS").is_some()) {
            // (a place's worth: the full-size maps the file was read into
            // are free now, and go back to the system)
            if dom.share_properties() >= 10_000 {
                crate::heap::trim();
            }
        }
        Document {
            dom,
            limbo: limbo_dom(),
            kind,
            path,
            title,
            cloud: None,
            undo: Vec::new(),
            redo: Vec::new(),
            revision: 1,
            saved_revision: 1,
            selection: Vec::new(),
            id: NEXT_DOC_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            tree_revision: 0,
            style_revision: 0,
            journal: Journal {
                base: 0,
                marks: Vec::new(),
                query: None,
                styles: None,
                read: [None; JOURNAL_READERS],
                graph_pos: std::sync::atomic::AtomicU64::new(0),
            },
            history: Default::default(),
        }
    }

    // -------------------------------------------------------------- journal

    /// Notes a property change (and bumps the revision).
    pub fn mark_prop(&mut self, r: Ref, name: Ustr) {
        self.revision += 1;
        let s = name.as_str();
        if s == "Name" {
            self.tree_revision += 1;
        }
        let mark = Mark::Prop(r, name);
        if matches!(s, "Name" | "Tags" | "Attributes" | "Selector" | "Priority" | "StyleSheet" | "Interactable" | "ConditionsSerialize" | "PropertiesSerialize" | "MinSize" | "MaxSize" | "AspectRatioRange" | "PreferredInput" | "PreferredTextSize" | "ReducedMotionEnabled" | "ViewportDisplaySize") {
            self.push_style_mark(mark);
        }
        self.push_mark(mark);
    }

    /// Notes that `r`'s subtree was created, moved or removed.
    pub fn mark_tree(&mut self, r: Ref) {
        self.revision += 1;
        self.tree_revision += 1;
        let mark = Mark::Tree(r);
        self.push_style_mark(mark);
        self.push_mark(mark);
    }

    /// Everything may have changed: readers rebuild.
    pub fn mark_all(&mut self) {
        self.journal.query = None;
        self.journal.styles = None;
        self.style_revision += 1;
        self.reset_general_marks();
    }

    fn reset_general_marks(&mut self) {
        self.revision += 1;
        self.tree_revision += 1;
        let j = &mut self.journal;
        j.base += j.marks.len() as u64 + 1;
        j.marks.clear();
    }

    fn push_style_mark(&mut self, mark: Mark) {
        self.style_revision += 1;
        if let Some(marks) = self.journal.styles.as_mut() {
            if marks.len() >= mech::JOURNAL_READER_LAG {
                self.journal.styles = None;
            } else {
                marks.push(mark);
            }
        }
    }

    /// Reads the style selector changes independently of spatial readers.
    pub fn take_style_marks(&mut self) -> Marks {
        self.journal.styles.replace(Vec::new()).map_or(Marks::All, Marks::Some)
    }

    fn push_mark(&mut self, m: Mark) {
        let j = &mut self.journal;
        if let Some(query) = &mut j.query {
            let relevant = match m {
                Mark::Tree(_) => true,
                Mark::Prop(_, name) => matches!(
                    name.as_str(), "CFrame" | "Size" | "CanCollide" | "CanQuery" | "SmoothGrid" | "Shape"
                ),
            };
            if relevant {
                if query.len() >= mech::JOURNAL_READER_LAG {
                    j.query = None;
                } else {
                    query.push(m);
                }
            }
        }
        if j.marks.len() >= mech::JOURNAL_LIMIT {
            // General readers rebuild. Spatial queries still have their
            // relevant marks, including the one that overflowed this list.
            self.reset_general_marks();
            return;
        }
        j.marks.push(m);
    }

    /// The marks `reader` hasn't seen yet (All on its first call, or when it
    /// fell too far behind). Marks every reader has seen are dropped.
    pub fn marks_for(&mut self, reader: Reader) -> Marks {
        let j = &mut self.journal;
        let out = if reader == Reader::Query {
            j.query.replace(Vec::new()).map_or(Marks::All, Marks::Some)
        } else {
            match j.read[reader as usize] {
                Some(pos) if pos >= j.base => Marks::Some(j.marks[(pos - j.base) as usize..].to_vec()),
                _ => Marks::All,
            }
        };
        self.advance_mark_reader(reader);
        out
    }

    /// Advance past changes already known to a reader, such as its own writes.
    pub fn discard_marks_for(&mut self, reader: Reader) {
        if reader == Reader::Query {
            self.journal.query.get_or_insert_with(Vec::new).clear();
        }
        self.advance_mark_reader(reader);
    }

    fn advance_mark_reader(&mut self, reader: Reader) {
        let j = &mut self.journal;
        let end = j.base + j.marks.len() as u64;
        j.read[reader as usize] = Some(end);
        // A reader that stopped reading doesn't hold the journal back: it
        // rebuilds from scratch if it comes back.
        for r in j.read.iter_mut() {
            if r.is_some_and(|p| end - p > mech::JOURNAL_READER_LAG as u64) {
                *r = None;
            }
        }
        use std::sync::atomic::Ordering::Relaxed;
        let gp = j.graph_pos.load(Relaxed);
        if gp > 0 && end - (gp - 1) > mech::JOURNAL_READER_LAG as u64 {
            j.graph_pos.store(0, Relaxed);
        }
        let gp = j.graph_pos.load(Relaxed).checked_sub(1);
        let keep_from = j.read.iter().flatten().copied().chain(gp).min().unwrap_or(end);
        if keep_from > j.base {
            let n = ((keep_from - j.base) as usize).min(j.marks.len());
            j.marks.drain(..n);
            j.base += n as u64;
        }
    }

    /// The journal's end: what the next mark's sequence number will be.
    pub fn journal_end(&self) -> u64 {
        self.journal.base + self.journal.marks.len() as u64
    }

    /// The marks from sequence number `pos` on, without moving any reader;
    /// None when they were dropped already (or everything was marked).
    pub fn marks_since(&self, pos: u64) -> Option<&[Mark]> {
        let j = &self.journal;
        (pos >= j.base).then(|| &j.marks[((pos - j.base) as usize).min(j.marks.len())..])
    }

    /// The marks since the joint graph last looked (All the first time or
    /// after it fell behind). Works through `&self` so property reads can
    /// keep the graph current without a mutable document.
    pub fn graph_marks(&self) -> Marks {
        use std::sync::atomic::Ordering::Relaxed;
        let j = &self.journal;
        let end = j.base + j.marks.len() as u64;
        let out = match j.graph_pos.load(Relaxed).checked_sub(1) {
            Some(pos) if pos >= j.base => Marks::Some(j.marks[(pos - j.base) as usize..].to_vec()),
            _ => Marks::All,
        };
        j.graph_pos.store(end + 1, Relaxed);
        out
    }

    /// Lends a removed instance (and its subtree) from the undo limbo back
    /// to the DOM, parentless, so code reacting to its removal can still read
    /// it (the plugin host's edit sync). `relimbo` takes it back.
    pub fn unlimbo(&mut self, r: Ref) -> bool {
        if self.limbo.get_by_ref(r).is_some() && r != self.limbo.root_ref() {
            // (transfer needs a parent: in under the root, then out.)
            let root = self.dom.root_ref();
            self.limbo.transfer(r, &mut self.dom, root);
            self.dom.transfer_within(r, Ref::none());
            true
        } else {
            false
        }
    }

    /// Returns an instance `unlimbo` lent, if it is still parentless (a
    /// script that parented it somewhere keeps it there). (The plugin host
    /// no longer returns them: a plugin may keep reading an instance the
    /// person deleted, as in Studio, and undo / redo find it either way.)
    pub fn relimbo(&mut self, r: Ref) {
        if self.dom.get_by_ref(r).is_some_and(|i| i.parent().is_none()) && r != self.dom.root_ref() {
            let lr = self.limbo.root_ref();
            self.dom.transfer(r, &mut self.limbo, lr);
        }
    }

    /// `r` and its descendants, whether in the DOM or removed (in limbo).
    pub fn subtree(&self, r: Ref) -> Vec<Ref> {
        let dom = if self.dom.get_by_ref(r).is_some() {
            &self.dom
        } else {
            &self.limbo
        };
        if dom.get_by_ref(r).is_none() {
            return vec![r];
        }
        dom.descendants_of(r).map(|i| i.referent()).collect()
    }

    /// A fresh place like the starter "Baseplate" template.
    pub fn new_place() -> Self {
        let bp = mech::BASEPLATE_SIZE;
        let workspace = InstanceBuilder::new("Workspace")
            .with_name("Workspace")
            .with_child(InstanceBuilder::new("Camera").with_name("Camera"))
            .with_child(
                new_part(
                    "Baseplate",
                    1,
                    glam::Vec3::new(0.0, -bp[1] / 2.0, 0.0),
                    glam::Vec3::from(bp),
                    mech::BASEPLATE_COLOR,
                )
                .with_property("Locked", true),
            )
            .with_child(
                InstanceBuilder::new("SpawnLocation")
                    .with_name("SpawnLocation")
                    .with_property("Anchored", true)
                    .with_property("Size", Vector3::new(12.0, 1.0, 12.0))
                    .with_property(
                        "CFrame",
                        CFrame::new(Vector3::new(0.0, 0.5, 0.0), CFrame::identity().orientation),
                    )
                    .with_property("Color", Color3uint8::new(163, 162, 165))
                    .with_property("TopSurface", rbx_dom_weak::types::Enum::from_u32(0))
                    .with_property("BottomSurface", rbx_dom_weak::types::Enum::from_u32(0)),
            );
        let lighting = InstanceBuilder::new("Lighting")
            .with_name("Lighting")
            .with_property("ClockTime", mech::CLOCK_TIME)
            .with_property("Brightness", mech::LIGHT_BRIGHTNESS)
            // On in Studio's templates (the constructor's is off).
            .with_property("GlobalShadows", true)
            // Studio's Baseplate template is lit by Future (Realistic).
            .with_property(
                "Technology",
                rbx_dom_weak::types::Enum::from_u32(mech::TECHNOLOGY_FUTURE),
            );
        let player = InstanceBuilder::new("StarterPlayer")
            .with_name("StarterPlayer")
            .with_child(
                InstanceBuilder::new("StarterPlayerScripts").with_name("StarterPlayerScripts"),
            )
            .with_child(
                InstanceBuilder::new("StarterCharacterScripts")
                    .with_name("StarterCharacterScripts"),
            );
        let mut root = InstanceBuilder::new("DataModel").with_name("Game");
        root.add_child(workspace);
        root.add_child(InstanceBuilder::new("Players").with_name("Players"));
        root.add_child(lighting);
        for class in [
            "ReplicatedFirst",
            "ReplicatedStorage",
            "ServerScriptService",
            "ServerStorage",
            "StarterGui",
            "StarterPack",
        ] {
            root.add_child(InstanceBuilder::new(class).with_name(class));
        }
        root.add_child(player);
        for class in ["Teams", "SoundService"] {
            root.add_child(InstanceBuilder::new(class).with_name(class));
        }
        // Studio's new places start with TextChatService (Enum.ChatVersion.TextChatService = 1).
        root.add_child(
            InstanceBuilder::new("TextChatService")
                .with_name("TextChatService")
                .with_property("ChatVersion", Variant::Enum(rbx_dom_weak::types::Enum::from_u32(1))),
        );
        let mut doc = Self::from_dom(
            WeakDom::new(root),
            DocKind::Place,
            None,
            "Untitled place".into(),
        );
        // What every Studio place has (Terrain, the Camera, the services),
        // the same as an opened file gets.
        doc.ensure_services();
        doc
    }

    /// A throwaway document (used while the real one is lent to Lua).
    /// Wraps a DOM built for a play session (the client's copy).
    pub fn from_play_dom(dom: WeakDom, title: String) -> Self {
        Self::from_dom(dom, DocKind::Place, None, title)
    }

    /// A placeholder while the real document is lent to a script world: its two
    /// roots take refs outside the creation counter (RUSTUDIO_DETERMINISTIC), since how
    /// many a frame makes depends on the frame's work.
    pub fn placeholder() -> Self {
        rbx_dom_weak::with_scratch_refs(Self::empty)
    }

    pub fn empty() -> Self {
        Self::from_dom(
            WeakDom::new(InstanceBuilder::new("DataModel")),
            DocKind::Place,
            None,
            String::new(),
        )
    }

    /// A deep copy of the whole DataModel for a play session (new refs; Ref
    /// properties inside the copy point at the copied instances).
    pub fn clone_for_play(&self, title: String) -> Self {
        let root = self.dom.root();
        // (Play's DataModels are "Game" whatever the edit one is called:
        // .)
        let mut builder = InstanceBuilder::new(root.class).with_name("Game");
        for (k, v) in &root.properties {
            builder.add_property(*k, v.clone());
        }
        let mut dom = WeakDom::new(builder);
        let kids = root.children().to_vec();
        let copies = self.dom.clone_multiple_into_external(&kids, &mut dom);
        let new_root = dom.root_ref();
        for c in copies {
            dom.transfer_within(c, new_root);
        }
        let mut doc = Self::from_dom(dom, DocKind::Place, self.path.clone(), title);
        doc.cloud = self.cloud.clone();
        doc
    }

    pub fn kind_for(path: &Path) -> Option<(DocKind, bool)> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "rbxl" => Some((DocKind::Place, false)),
            "rbxlx" => Some((DocKind::Place, true)),
            "rbxm" => Some((DocKind::Model, false)),
            "rbxmx" => Some((DocKind::Model, true)),
            _ => None,
        }
    }

    /// Decodes a Roblox XML place/model (`.rbxlx` / `.rbxmx`) with automatic
    /// fallback sanitization for malformed entities, unescaped `&`/`<`, illegal
    /// XML 1.0 control characters, non-UTF-8 bytes, malformed comments, trailing
    /// junk, sparse/reordered composite property tags, and newer/unknown properties.
    pub fn decode_xml(bytes: &[u8]) -> Result<WeakDom, String> {
        let trimmed = strip_bom_and_leading_ws(bytes);
        let clean = strip_invalid_xml_char_refs(trimmed);
        let read_unknown_opts = || {
            rbx_xml::DecodeOptions::new()
                .property_behavior(rbx_xml::DecodePropertyBehavior::ReadUnknown)
        };
        match rbx_xml::from_reader(Cursor::new(clean.as_ref()), read_unknown_opts()) {
            Ok(dom) => Ok(dom),
            Err(first_err) => {
                if let Some(fixed) = normalize_roblox_xml(clean.as_ref()) {
                    rbx_xml::from_reader(Cursor::new(&fixed), read_unknown_opts())
                        .map_err(|e| e.to_string())
                } else {
                    Err(first_err.to_string())
                }
            }
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<WeakDom, String> {
        let trimmed = strip_bom_and_leading_ws(bytes);
        let xml = !trimmed.starts_with(b"<roblox!")
            && (trimmed.starts_with(b"<roblox")
                || trimmed.starts_with(b"<?xml")
                || trimmed.starts_with(b"<!--"));
        if xml {
            Self::decode_xml(trimmed)
        } else {
            let bin_slice = trimmed;
            match rbx_binary::from_reader(Cursor::new(bin_slice)) {
                Ok(dom) => Ok(dom),
                Err(first_err) => {
                    if let Some(salvaged) = salvage_binary_chunks(bin_slice) {
                        if let Ok(dom) = rbx_binary::from_reader(Cursor::new(&salvaged.bytes)) {
                            log::warn!(
                                "Binary decode salvage succeeded (skipped {} unknown chunk(s), {} unsupported PROP chunk(s), {} duplicate referent(s) remapped, {} PRNT fix(es){})",
                                salvaged.skipped_unknown,
                                salvaged.skipped_props,
                                salvaged.remapped_referents,
                                salvaged.sanitized_prnt,
                                if salvaged.synthesized_end { ", synthesized END chunk" } else { "" }
                            );
                            return Ok(dom);
                        }
                        if let Some((dom, dropped)) = bisect_drop_failing_props(&salvaged.bytes) {
                            log::warn!(
                                "Binary decode salvage recovered after dropping {} failing PROP chunk(s)",
                                dropped
                            );
                            return Ok(dom);
                        }
                    } else if let Some((dom, dropped)) = bisect_drop_failing_props(bin_slice) {
                        log::warn!(
                            "Binary decode recovered after dropping {} failing PROP chunk(s)",
                            dropped
                        );
                        return Ok(dom);
                    }
                    Err(first_err.to_string())
                }
            }
        }
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let ext_info = Self::kind_for(path);
        let kind_from_ext = ext_info.map(|(k, _)| k);
        let is_rbxlx = ext_info == Some((DocKind::Place, true));
        if kind_from_ext.is_none() {
            use std::io::Read;
            let mut file = std::fs::File::open(path)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            let mut head = [0u8; 256];
            let n = file
                .read(&mut head)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            if sniff_roblox_magic(&head[..n]).is_none() {
                return Err("unsupported file type (use .rbxl, .rbxlx, .rbxm or .rbxmx)".into());
            }
        }
        let dom = if is_rbxlx {
            use std::io::{BufRead, BufReader};
            let file = std::fs::File::open(path)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            let file_len = file.metadata().map(|m| m.len()).unwrap_or(0);
            let mut reader = BufReader::new(file);
            if let Ok(buf) = reader.fill_buf() {
                if buf.starts_with(&[0xEF, 0xBB, 0xBF]) {
                    reader.consume(3);
                }
            }
            let opts = rbx_xml::DecodeOptions::new()
                .property_behavior(rbx_xml::DecodePropertyBehavior::ReadUnknown);
            match rbx_xml::from_reader(reader, opts) {
                Ok(dom) => {
                    crate::load_trace::mark(&format!(
                        "place streamed ({:.1} MB)",
                        file_len as f64 / 1e6
                    ));
                    dom
                }
                Err(_) => {
                    let bytes =
                        std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
                    crate::load_trace::mark(&format!(
                        "place read ({:.1} MB)",
                        bytes.len() as f64 / 1e6
                    ));
                    if strip_bom_and_leading_ws(&bytes).starts_with(b"<roblox!") {
                        Self::decode(&bytes)?
                    } else {
                        Self::decode_xml(&bytes)?
                    }
                }
            }
        } else {
            let streamed = std::fs::File::open(path)
                .ok()
                .and_then(|file| rbx_binary::from_reader(std::io::BufReader::new(file)).ok());
            match streamed {
                Some(dom) => {
                    crate::load_trace::mark("place streamed (binary)");
                    dom
                }
                None => {
                    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
                    crate::load_trace::mark(&format!("place read ({:.1} MB)", bytes.len() as f64 / 1e6));
                    Self::decode(&bytes)?
                }
            }
        };
        crate::load_trace::mark("place parsed");
        let kind = kind_from_ext.unwrap_or_else(|| infer_doc_kind(&dom));
        let title = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if kind == DocKind::Place {
            crate::assets::note_opened_place(path);
        }
        let mut doc = Self::from_dom(dom, kind, Some(path.to_path_buf()), title);
        doc.ensure_services();
        Ok(doc)
    }

    /// A new, unsaved place from a DataModel built in memory (the Start
    /// Page's built-in templates), with what every place has.
    pub fn from_template_dom(dom: WeakDom, title: String) -> Self {
        let mut doc = Self::from_dom(dom, DocKind::Place, None, title);
        doc.ensure_services();
        doc
    }

    pub fn from_place_bytes(bytes: &[u8], title: String) -> Result<Self, String> {
        let mut doc = Self::from_dom(Self::decode(bytes)?, DocKind::Place, None, title);
        doc.ensure_services();
        Ok(doc)
    }

    /// Every Roblox DataModel has these services, whatever the file lists
    /// (a place file may hold only a few, e.g. ReplicatedStorage,
    /// ServerScriptService and StarterPlayer): Studio makes the missing ones
    /// when it loads the place, and Workspace always has a Terrain and a
    /// Camera that is its CurrentCamera. Returns the services added.
    pub fn ensure_services(&mut self) -> Vec<&'static str> {
        if self.kind != DocKind::Place {
            return Vec::new();
        }
        let root = self.dom.root_ref();
        let mut added = Vec::new();
        for svc in mech::ALWAYS_SERVICES {
            if self.find_child(root, svc).is_none() {
                self.dom
                    .insert(root, InstanceBuilder::new(*svc).with_name(*svc));
                added.push(*svc);
            }
        }
        if let Some(sp) = self.find_child(root, "StarterPlayer") {
            for svc in ["StarterPlayerScripts", "StarterCharacterScripts"] {
                if self.find_child(sp, svc).is_none() {
                    self.dom.insert(sp, InstanceBuilder::new(svc).with_name(svc));
                }
            }
        }
        if let Some(ws) = self.workspace() {
            if self.find_child(ws, "Terrain").is_none() {
                self.dom
                    .insert(ws, InstanceBuilder::new("Terrain").with_name("Terrain"));
            }
        }
        self.ensure_current_camera();
        // A place saved without LightingStyle: Studio takes it from
        // Technology (tools/fidelity: Place A, which saves neither, reads Soft
        // with PrioritizeLightingQuality false; the control place, Future,
        // reads Realistic with it true; Place B, ShadowMap, Soft with it true).
        if let Some(l) = self.find_child(root, "Lighting") {
            if let Some(i) = self.dom.get_by_ref_mut(l) {
                let key = |k: &str| rbx_dom_weak::ustr(k);
                if !i.properties.contains_key(&key("LightingStyle")) {
                    // Neither saved (Place A: its chapel is built at run time)
                    // reads Soft too; a place Studio already migrated keeps
                    // the constructor's (lighting_style_default).
                    let (style, quality) = lighting_style_default(i);
                    i.properties.insert(key("LightingStyle"), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(style)));
                    if !i.properties.contains_key(&key("PrioritizeLightingQuality")) {
                        i.properties.insert(key("PrioritizeLightingQuality"), Variant::Bool(quality));
                    }
                }
            }
        }
        added
    }

    /// Workspace.CurrentCamera: Studio makes the edit camera itself, in every
    /// DataModel (a Team Create server never sends one: the 2026-11-20 FTF
    /// [DEV] join has no Camera record). Made in place, not as an edit.
    pub fn ensure_current_camera(&mut self) -> Option<Ref> {
        let ws = self.workspace()?;
        if let Some(Variant::Ref(c)) = self.prop(ws, "CurrentCamera") {
            if self.exists(c) {
                return Some(c);
            }
        }
        let cam = self.find_child(ws, "Camera").unwrap_or_else(|| {
            self.dom.insert(
                ws,
                InstanceBuilder::new("Camera").with_name("Camera").with_property("FieldOfView", mech::FOV_DEG),
            )
        });
        if let Some(i) = self.dom.get_by_ref_mut(ws) {
            i.properties.insert(rbx_dom_weak::ustr("CurrentCamera"), Variant::Ref(cam));
        }
        Some(cam)
    }

    pub fn encode(&self, refs: &[Ref], xml: bool) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        if dom_needs_serialization_sanitization(&self.dom, refs) {
            let mut tmp = WeakDom::new(InstanceBuilder::new("DataModel"));
            let tmp_roots = self.dom.clone_multiple_into_external(refs, &mut tmp);
            sanitize_dom_for_serialization(&mut tmp, &tmp_roots);
            if xml {
                rbx_xml::to_writer_default(&mut out, &tmp, &tmp_roots).map_err(|e| e.to_string())?;
            } else {
                rbx_binary::to_writer(&mut out, &tmp, &tmp_roots).map_err(|e| e.to_string())?;
            }
        } else if xml {
            rbx_xml::to_writer_default(&mut out, &self.dom, refs).map_err(|e| e.to_string())?;
        } else {
            rbx_binary::to_writer(&mut out, &self.dom, refs).map_err(|e| e.to_string())?;
        }
        Ok(out)
    }

    /// The whole document in its file format (place or model). Studio's
    /// session services that plugins fill (PluginGuiService's widgets,
    /// CoreGui) aren't saved, as in Studio.
    pub fn encode_all(&self, xml: bool) -> Result<Vec<u8>, String> {
        self.encode(&self.save_roots(), xml)
    }

    /// Copies the saveable tree so background serialization sees the revision
    /// that was submitted, while the editor keeps working on the original.
    pub fn save_snapshot(&self) -> (WeakDom, Vec<Ref>) {
        let (mut dom, roots) = self.save_snapshot_raw();
        sanitize_dom_for_serialization(&mut dom, &roots);
        (dom, roots)
    }

    /// Clones the saveable tree without running serialization sanitization on the caller's thread.
    pub fn save_snapshot_raw(&self) -> (WeakDom, Vec<Ref>) {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let roots = self.dom.clone_multiple_into_external(&self.save_roots(), &mut dom);
        (dom, roots)
    }

    fn save_roots(&self) -> Vec<Ref> {
        self.dom
            .root()
            .children()
            .iter()
            .copied()
            .filter(|c| !self.dom.get_by_ref(*c).is_some_and(|i| UNSAVED_SERVICES.contains(&i.class.as_str())))
            .collect()
    }

    pub fn save_to(&mut self, path: &Path) -> Result<(), String> {
        let (kind, xml) = Self::kind_for(path).ok_or("save as .rbxl, .rbxlx, .rbxm or .rbxmx")?;
        let bytes = self.encode_all(xml)?;
        write_atomic(path, &bytes)?;
        self.kind = kind;
        self.path = Some(path.to_path_buf());
        self.title = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.saved_revision = self.revision;
        Ok(())
    }

    /// Writes only the given instances as a model file.
    pub fn save_selection_to(&self, refs: &[Ref], path: &Path) -> Result<(), String> {
        let is_lua = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lua") || e.eq_ignore_ascii_case("luau"));
        if is_lua {
            let top = self.top_level(refs);
            if let Some(&r) = top.first() {
                if let Some(inst) = self.dom.get_by_ref(r) {
                    if matches!(inst.class.as_str(), "Script" | "LocalScript" | "ModuleScript") {
                        let src = match inst.properties.get(&ustr("Source")) {
                            Some(Variant::String(s)) => s.as_bytes(),
                            _ => b"",
                        };
                        return write_atomic(path, src);
                    }
                }
            }
        }
        let xml = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("rbxmx"));
        let bytes = self.encode(&self.top_level(refs), xml)?;
        write_atomic(path, &bytes)
    }

    pub fn dirty(&self) -> bool {
        self.revision != self.saved_revision
    }

    /// Marks the document saved as of `revision` (a save that ran in the
    /// background: edits made since stay unsaved).
    pub fn mark_saved_at(&mut self, revision: u64) {
        self.saved_revision = revision;
    }

    // ---------------------------------------------------------------- queries

    pub fn find_child(&self, parent: Ref, class: &str) -> Option<Ref> {
        let p = self.dom.get_by_ref(parent)?;
        p.children()
            .iter()
            .copied()
            .find(|c| self.dom.get_by_ref(*c).is_some_and(|i| i.class == class))
    }

    /// First descendant of `ancestor` with this name.
    pub fn find_named(&self, ancestor: Ref, name: &str) -> Option<Ref> {
        // (A ref from the other DataModel, or a removed one: nothing here.)
        self.dom.get_by_ref(ancestor)?;
        self.dom
            .descendants_of(ancestor)
            .find(|i| i.referent() != ancestor && i.name == name)
            .map(|i| i.referent())
    }

    pub fn workspace(&self) -> Option<Ref> {
        self.find_child(self.dom.root_ref(), "Workspace")
    }

    /// Finds the `AvatarBodyRules` instance under the `AvatarSettings` service,
    /// preferring one whose parent has class `AvatarRules` (e.g.
    /// `AvatarSettings > DefaultAvatarRules > AvatarBodyRules`) and falling
    /// back to any direct child `AvatarBodyRules` of `AvatarSettings`.
    pub fn find_avatar_body_rules(&self) -> Option<Ref> {
        let settings = self.find_child(self.dom.root_ref(), "AvatarSettings")?;
        let mut direct_child = None;
        for inst in self.dom.descendants_of(settings) {
            if inst.referent() == settings || inst.class != "AvatarBodyRules" {
                continue;
            }
            let parent = inst.parent();
            if self.dom.get_by_ref(parent).is_some_and(|p| p.class == "AvatarRules") {
                return Some(inst.referent());
            }
            if parent == settings && direct_child.is_none() {
                direct_child = Some(inst.referent());
            }
        }
        direct_child
    }

    /// Where new objects go: Workspace for places, the root for models.
    pub fn default_parent(&self) -> Ref {
        match self.kind {
            DocKind::Place => self.workspace().unwrap_or_else(|| self.dom.root_ref()),
            DocKind::Model => self.dom.root_ref(),
        }
    }

    #[inline]
    pub fn instance_or_limbo(&self, r: Ref) -> Option<&rbx_dom_weak::Instance> {
        self.dom.get_by_ref(r).or_else(|| self.limbo.get_by_ref(r))
    }

    pub fn exists(&self, r: Ref) -> bool {
        self.dom.get_by_ref(r).is_some()
    }

    /// Whether `r` is in the 3D world under Workspace `ws`: a descendant
    /// not inside a ViewportFrame (whose parts, lights and effects are its
    /// own, vf_render.rs, even on a SurfaceGui under Workspace).
    pub fn in_world(&self, ws: Ref, r: Ref) -> bool {
        let mut cur = self.dom.get_by_ref(r).map(|i| i.parent());
        while let Some(p) = cur {
            if p.is_none() {
                return false;
            }
            if p == ws {
                return true;
            }
            let i = self.dom.get_by_ref(p);
            if i.is_some_and(|i| i.class == "ViewportFrame") {
                return false;
            }
            cur = i.map(|i| i.parent());
        }
        false
    }

    pub fn is_ancestor(&self, ancestor: Ref, of: Ref) -> bool {
        let mut cur = self.dom.get_by_ref(of).map(|i| i.parent());
        while let Some(p) = cur {
            if p.is_none() {
                return false;
            }
            if p == ancestor {
                return true;
            }
            cur = self.dom.get_by_ref(p).map(|i| i.parent());
        }
        false
    }

    /// Drops refs whose ancestor is also in the list (for copy/move/delete).
    pub fn top_level(&self, refs: &[Ref]) -> Vec<Ref> {
        refs.iter()
            .copied()
            .filter(|r| self.exists(*r) && !refs.iter().any(|a| a != r && self.is_ancestor(*a, *r)))
            .collect()
    }

    #[inline]
    pub fn class_of(&self, r: Ref) -> Option<Ustr> {
        self.dom.get_by_ref(r).map(|i| i.class)
    }

    /// `class_of`, also for an instance removed to limbo.
    pub fn class_any(&self, r: Ref) -> Option<Ustr> {
        self.dom.get_by_ref(r).or_else(|| self.limbo.get_by_ref(r)).map(|i| i.class)
    }

    /// Reads a property, falling back to the class default.
    #[inline]
    pub fn prop(&self, r: Ref, name: &str) -> Option<Variant> {
        self.prop_key(r, ustr(name))
    }

    /// `prop` by an already interned name (the runtime's member routes).
    pub fn prop_key(&self, r: Ref, key: rbx_dom_weak::Ustr) -> Option<Variant> {
        let name = key.as_str();
        let inst = self.dom.get_by_ref(r)?;
        if inst.class == "ScreenGui" && matches!(name, "IgnoreGuiInset" | "ScreenInsets") {
            return Some(screen_insets_read(inst, name));
        }
        if let Some(v) = inst.properties.get(&key) {
            return Some(v.clone());
        }
        // Reflection's Terrain.MaterialColors default describes the legacy
        // palette. A modern place with no saved blob uses the 2022 tints.
        if inst.class == "Terrain" && name == "MaterialColors" && use_2022_materials(self) {
            return Some(Variant::MaterialColors(crate::terrain_mat::default_colors_2022()));
        }
        if inst.class == "Lighting" && matches!(name, "LightingStyle" | "PrioritizeLightingQuality") {
            let (style, quality) = lighting_style_default(inst);
            return Some(if name == "LightingStyle" {
                Variant::Enum(rbx_dom_weak::types::Enum::from_u32(style))
            } else {
                Variant::Bool(quality)
            });
        }
        // What doesn't depend on the instance (aliases, class defaults) is
        // worked out once per (class, name): the reflection walks it takes
        // were ~50 µs a part when a 50k-part map was cloned in.
        let plan = prop_plan(inst.class, key)?;
        if let Some(alt) = plan.stored_as {
            if let Some(v) = inst.properties.get(&alt) {
                return Some(v.clone());
            }
        }
        // Newer files keep asset ids in Content twins (MeshId → MeshContent …);
        // a saved twin wins over any class default.
        match plan.twin.and_then(|t| inst.properties.get(&t)) {
            Some(Variant::Content(c)) => {
                if let Some(uri) = c.as_uri() {
                    return Some(Variant::ContentId(rbx_dom_weak::types::ContentId::from(
                        uri.to_string(),
                    )));
                }
                // An EditableImage / EditableMesh (runtime/editable.rs): its
                // current generated id; this instance redraws on its writes.
                if let Some(uri) = c
                    .as_object()
                    .and_then(|o| crate::editable_source::content_uri(o, Some((r, name))))
                {
                    return Some(Variant::ContentId(rbx_dom_weak::types::ContentId::from(uri)));
                }
                // Stored empty (Team Create sends SunTextureContent ""): the
                // empty id, not the constructor's texture.
                if c.as_object().is_none() {
                    return Some(Variant::ContentId(rbx_dom_weak::types::ContentId::from(String::new())));
                }
            }
            // Team Create's live stream gives Content twins as plain strings.
            Some(Variant::String(uri)) => {
                return Some(Variant::ContentId(rbx_dom_weak::types::ContentId::from(
                    uri.clone(),
                )));
            }
            _ => {}
        }
        if let Some(v) = &plan.fixed {
            return Some(v.clone());
        }
        // Not serialised itself: the value lives in its XML twin
        // (Humanoid.Health → Health_XML) or, for deprecated lowercase names,
        // in the current property (maxHealth → MaxHealth).
        if let Some(v) = inst.properties.get(&plan.xml) {
            return Some(v.clone());
        }
        if let Some(v) = &plan.xml_default {
            return Some(v.clone());
        }
        match &plan.upper {
            Some(u) => self.prop(r, u),
            None => None,
        }
    }

    pub fn can_edit_structure(&self, r: Ref) -> bool {
        r != self.dom.root_ref()
            && self
                .class_of(r)
                .is_some_and(|c| c.as_str() != "Terrain" && !is_service(&c))
    }

    // ----------------------------------------------------------- undo / redo

    fn mark_change(&mut self, c: &Change) {
        match c {
            Change::Prop { r, name, .. } => self.mark_prop(*r, *name),
            Change::Name { r, .. } => self.mark_prop(*r, ustr("Name")),
            Change::Parent { r, .. }
            | Change::Create { r, .. }
            | Change::Remove { r, .. }
            | Change::Enter { r, .. }
            | Change::Destroy { r } => self.mark_tree(*r),
        }
    }

    fn apply(&mut self, c: &Change, forward: bool) {
        if self.apply_inner(c, forward) {
            self.mark_change(c);
        }
    }

    fn apply_inner(&mut self, c: &Change, forward: bool) -> bool {
        match c {
            Change::Prop { r, name, old, new } => {
                let v = if forward { new } else { old };
                if let Some(inst) = self.dom.get_by_ref_mut(*r) {
                    match v {
                        Some(v) => {
                            inst.properties.insert(*name, v.clone());
                        }
                        None => {
                            inst.properties.remove(name);
                        }
                    }
                    true
                } else {
                    false
                }
            }
            Change::Name { r, old, new } => {
                if let Some(inst) = self.dom.get_by_ref_mut(*r) {
                    inst.name = if forward { new.clone() } else { old.clone() };
                    true
                } else {
                    false
                }
            }
            Change::Parent { r, old, new } | Change::Enter { r, old, new } => {
                let mut to = if forward { *new } else { *old };
                // Undoing an arrival whose old (orphan) parent is gone leaves
                // the DataModel parentless: Brushtool brushes clones through a
                // temporary Model it destroys right after.
                if !forward && matches!(c, Change::Enter { .. }) && to.is_some() && !self.exists(to) {
                    to = Ref::none();
                }
                // (A script's instance can go back to no parent at all.)
                if self.exists(*r) && (self.exists(to) || to.is_none()) && !(to.is_some() && self.is_ancestor(*r, to)) {
                    self.dom.transfer_within(*r, to);
                    true
                } else {
                    false
                }
            }
            Change::Destroy { .. } => false,
            Change::Create { r, parent } | Change::Remove { r, parent } => {
                let into_dom = matches!(c, Change::Create { .. }) == forward;
                if into_dom {
                    if self.limbo.get_by_ref(*r).is_some() && self.exists(*parent) {
                        self.limbo.transfer(*r, &mut self.dom, *parent);
                        true
                    } else if self.exists(*r) && self.exists(*parent) && !self.is_ancestor(*r, *parent) {
                        // (Lent back to the document, parentless, because a
                        // plugin still holds it: plugin_host/edit_sync.rs.)
                        self.dom.transfer_within(*r, *parent);
                        true
                    } else {
                        false
                    }
                } else if self.exists(*r) {
                    let lr = self.limbo.root_ref();
                    self.dom.transfer(*r, &mut self.limbo, lr);
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Records an already-applied command. Commands with the same merge key
    /// within a short window fold together (dragging a number, typing).
    fn push(&mut self, label: impl Into<String>, changes: Vec<Change>, merge_key: Option<String>) {
        if changes.is_empty() {
            return;
        }
        for c in &changes {
            self.mark_change(c);
        }
        // What scripts changed since their last waypoint joins the
        // person's step (Studio: Ctrl+Z after a plugin's change and a
        // Delete reverts both).
        let mut changes = changes;
        let pending = self.take_pending_for_step();
        if !pending.is_empty() {
            changes.splice(0..0, pending);
        }
        let had_redo = !self.redo.is_empty();
        self.redo.clear();
        let now = Instant::now();
        if let (Some(key), Some(last)) = (&merge_key, self.undo.last_mut()) {
            if last.merge_key.as_ref() == Some(key)
                && now.duration_since(last.at) < Duration::from_millis(mech::UNDO_MERGE_MS)
            {
                for c in changes {
                    if let Change::Prop { r, name, new, .. } = &c {
                        if let Some(Change::Prop { new: n, .. }) = last.changes.iter_mut().find(|e| matches!(e, Change::Prop { r: r2, name: n2, .. } if r2 == r && n2 == name)) {
                            *n = new.clone();
                            continue;
                        }
                    }
                    last.changes.push(c);
                }
                last.at = now;
                self.enforce_history_budget(had_redo);
                return;
            }
        }
        let sel_before = self.selection.clone();
        self.undo.push(Command {
            label: label.into(),
            changes,
            merge_key,
            at: now,
            sel_before,
            sel_after: Vec::new(),
            display: None,
        });
        self.enforce_history_budget(had_redo);
    }

    /// Destroys every direct child of `self.limbo` whose subtree contains no
    /// `Ref` still referenced by undo, redo, pending, or active recording history.
    pub fn gc_limbo(&mut self) {
        let root = self.limbo.root_ref();
        let children: Vec<Ref> = match self.limbo.get_by_ref(root) {
            Some(inst) => inst.children().to_vec(),
            None => return,
        };
        if children.is_empty() {
            return;
        }
        let keep = self.history_refs();
        let mut stack = Vec::new();
        for child in children {
            stack.clear();
            stack.push(child);
            let mut referenced = false;
            while let Some(r) = stack.pop() {
                if keep.contains(&r) {
                    referenced = true;
                    break;
                }
                if let Some(inst) = self.limbo.get_by_ref(r) {
                    stack.extend_from_slice(inst.children());
                }
            }
            if !referenced {
                self.limbo.destroy(child);
            }
        }
    }

    fn limbo_subtree_bytes(&self, r: Ref) -> usize {
        let mut total = 0usize;
        let mut stack = vec![r];
        while let Some(cur) = stack.pop() {
            if let Some(inst) = self.limbo.get_by_ref(cur) {
                total = total
                    .saturating_add(std::mem::size_of::<rbx_dom_weak::Instance>())
                    .saturating_add(inst.name.len());
                for (k, v) in &inst.properties {
                    total = total
                        .saturating_add(k.len())
                        .saturating_add(estimate_variant_bytes(v));
                }
                stack.extend_from_slice(inst.children());
            }
        }
        total
    }

    fn command_bytes(&self, cmd: &Command) -> usize {
        let mut bytes = estimate_command_bytes(cmd);
        let mut seen = std::collections::HashSet::new();
        for c in &cmd.changes {
            let r = match c {
                Change::Create { r, .. }
                | Change::Remove { r, .. }
                | Change::Destroy { r } => *r,
                _ => continue,
            };
            if seen.insert(r) && self.limbo.get_by_ref(r).is_some() {
                bytes = bytes.saturating_add(self.limbo_subtree_bytes(r));
            }
        }
        bytes
    }

    pub(super) fn enforce_history_budget(&mut self, force_gc: bool) {
        let mut evicted = false;
        while self.undo.len() > mech::UNDO_LIMIT {
            self.undo.remove(0);
            evicted = true;
        }
        let mut total_bytes: usize = self
            .undo
            .iter()
            .chain(self.redo.iter())
            .map(|c| self.command_bytes(c))
            .sum();
        while total_bytes > mech::UNDO_BYTE_BUDGET && self.undo.len() > 1 {
            let removed = self.undo.remove(0);
            total_bytes = total_bytes.saturating_sub(self.command_bytes(&removed));
            evicted = true;
        }
        while total_bytes > mech::UNDO_BYTE_BUDGET && !self.redo.is_empty() {
            let removed = self.redo.remove(0);
            total_bytes = total_bytes.saturating_sub(self.command_bytes(&removed));
            evicted = true;
        }
        if evicted || force_gc {
            self.gc_limbo();
        }
    }

    pub fn trim_history_emergency(&mut self) {
        const MAX_STEPS: usize = 20;
        const MAX_BYTES: usize = 16 * 1024 * 1024;
        self.redo.clear();
        if self.undo.len() > MAX_STEPS {
            let drop_count = self.undo.len() - MAX_STEPS;
            self.undo.drain(0..drop_count);
        }
        let mut total_bytes: usize = self.undo.iter().map(|c| self.command_bytes(c)).sum();
        while total_bytes > MAX_BYTES && !self.undo.is_empty() {
            let removed = self.undo.remove(0);
            total_bytes = total_bytes.saturating_sub(self.command_bytes(&removed));
        }
        self.gc_limbo();
    }

    /// How many undo steps there are.
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    pub fn can_undo(&self) -> Option<&str> {
        self.undo.last().map(|c| c.label.as_str())
    }

    pub fn can_redo(&self) -> Option<&str> {
        self.redo.last().map(|c| c.label.as_str())
    }

    pub fn undo(&mut self) -> Option<String> {
        self.history_undo_begin();
        let mut cmd = self.undo.pop()?;
        cmd.sel_after = self.selection.clone();
        for c in cmd.changes.iter().rev() {
            self.apply(c, false);
        }
        self.revision += 1;
        self.selection = cmd.sel_before.clone();
        self.prune_selection();
        let label = cmd.display.clone().unwrap_or_else(|| cmd.label.clone());
        self.history_after(true, &cmd);
        self.redo.push(cmd);
        Some(label)
    }

    pub fn redo(&mut self) -> Option<String> {
        let mut cmd = self.redo.pop()?;
        for c in cmd.changes.iter() {
            self.apply(c, true);
        }
        self.revision += 1;
        self.selection = cmd.sel_after.clone();
        self.prune_selection();
        let label = cmd.display.clone().unwrap_or_else(|| cmd.label.clone());
        cmd.merge_key = None;
        self.history_after(false, &cmd);
        self.undo.push(cmd);
        Some(label)
    }

    /// Forgets undo history and marks the document unchanged.
    pub fn clear_history(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.chs_reset();
        self.limbo = limbo_dom();
        self.saved_revision = self.revision;
    }

    fn prune_selection(&mut self) {
        let sel = std::mem::take(&mut self.selection);
        self.selection = sel
            .into_iter()
            .filter(|r| self.dom.get_by_ref(*r).is_some())
            .collect();
    }

    // ---------------------------------------------------------------- edits

    /// Sets properties on many instances as one undo step.
    pub fn set_props(
        &mut self,
        label: &str,
        edits: Vec<(Ref, Ustr, Variant)>,
        merge_key: Option<String>,
    ) {
        let mut changes = Vec::new();
        let mut edits = edits;
        let twins: Vec<_> = edits
            .iter()
            .filter_map(|(r, name, value)| {
                let class = self.dom.get_by_ref(*r)?.class;
                screen_insets_twin(class.as_str(), name.as_str(), value)
                    .or_else(|| lighting_time_twin(class.as_str(), name.as_str(), value))
                    .or_else(|| text_scaled_twin(class.as_str(), name.as_str(), value))
                    .or_else(|| {
                        let twin = content_twin(name.as_str())?;
                        let v = match value {
                            Variant::ContentId(c) => {
                                let s = c.as_str();
                                if s.is_empty() {
                                    Variant::Content(rbx_dom_weak::types::Content::none())
                                } else {
                                    Variant::Content(rbx_dom_weak::types::Content::from_uri(s.to_string()))
                                }
                            }
                            Variant::String(s) => {
                                if s.is_empty() {
                                    Variant::Content(rbx_dom_weak::types::Content::none())
                                } else {
                                    Variant::Content(rbx_dom_weak::types::Content::from_uri(s.clone()))
                                }
                            }
                            _ => return None,
                        };
                        Some((twin, v))
                    })
                    .or_else(|| {
                        let Variant::Content(c) = value else { return None };
                        let uri = match c.value() {
                            rbx_dom_weak::types::ContentType::Uri(u) => u.clone(),
                            _ => String::new(),
                        };
                        let leg = content_legacy_names(name.as_str())
                            .into_iter()
                            .find(|l| has_prop(class.as_str(), l))?;
                        Some((leg, Variant::ContentId(rbx_dom_weak::types::ContentId::from(uri))))
                    })
                    .map(|(n, v)| (*r, ustr(n), v))
            })
            .collect();
        edits.extend(twins);
        for (r, name, value) in edits {
            let Some(inst) = self.dom.get_by_ref_mut(r) else {
                continue;
            };
            let old = inst.properties.insert(name, value.clone());
            if old.as_ref() != Some(&value) {
                changes.push(Change::Prop {
                    r,
                    name,
                    old,
                    new: Some(value),
                });
            }
        }
        self.push(label, changes, merge_key);
    }

    /// Records property values that were already changed live (gizmo drags).
    pub fn record_props(
        &mut self,
        label: &str,
        changes: Vec<(Ref, Ustr, Option<Variant>, Variant)>,
    ) {
        let changes = changes
            .into_iter()
            .filter(|(_, _, old, new)| old.as_ref() != Some(new))
            .map(|(r, name, old, new)| Change::Prop {
                r,
                name,
                old,
                new: Some(new),
            })
            .collect();
        self.push(label, changes, None);
    }

    /// Records a drag as one step: property values already changed live and
    /// instances already inserted (`(instance, parent)`, e.g. Join Surfaces welds).
    pub fn record_drag(
        &mut self,
        label: &str,
        changes: Vec<(Ref, Ustr, Option<Variant>, Variant)>,
        created: Vec<(Ref, Ref)>,
    ) {
        let mut all: Vec<Change> = changes
            .into_iter()
            .filter(|(_, _, old, new)| old.as_ref() != Some(new))
            .map(|(r, name, old, new)| Change::Prop { r, name, old, new: Some(new) })
            .collect();
        all.extend(created.into_iter().map(|(r, parent)| Change::Create { r, parent }));
        self.push(label, all, None);
    }

    /// Changes a property without recording undo (live preview while dragging).
    pub fn set_prop_live(&mut self, r: Ref, name: Ustr, value: Variant) {
        let twin = self.dom.get_by_ref(r).and_then(|inst| {
            let class = inst.class.as_str();
            screen_insets_twin(class, name.as_str(), &value)
                .or_else(|| lighting_time_twin(class, name.as_str(), &value))
                .or_else(|| text_scaled_twin(class, name.as_str(), &value))
                .or_else(|| {
                    let twin = content_twin(name.as_str())?;
                    let v = match &value {
                        Variant::ContentId(c) => {
                            let s = c.as_str();
                            if s.is_empty() {
                                Variant::Content(rbx_dom_weak::types::Content::none())
                            } else {
                                Variant::Content(rbx_dom_weak::types::Content::from_uri(s.to_string()))
                            }
                        }
                        Variant::String(s) => {
                            if s.is_empty() {
                                Variant::Content(rbx_dom_weak::types::Content::none())
                            } else {
                                Variant::Content(rbx_dom_weak::types::Content::from_uri(s.clone()))
                            }
                        }
                        _ => return None,
                    };
                    Some((twin, v))
                })
        });
        if let Some(inst) = self.dom.get_by_ref_mut(r) {
            if inst.properties.get(&name) != Some(&value) {
                inst.properties.insert(name, value);
                self.mark_prop(r, name);
            }
        }
        if let Some((twin_name, twin_val)) = twin {
            let twin_ustr = ustr(twin_name);
            if let Some(inst) = self.dom.get_by_ref_mut(r) {
                if inst.properties.get(&twin_ustr) != Some(&twin_val) {
                    inst.properties.insert(twin_ustr, twin_val);
                    self.mark_prop(r, twin_ustr);
                }
            }
        }
    }

    pub fn rename(&mut self, r: Ref, name: &str) {
        self.rename_many(&[r], name);
    }

    pub fn rename_many(&mut self, refs: &[Ref], name: &str) {
        let mut changes = Vec::new();
        for &r in refs {
            let Some(inst) = self.dom.get_by_ref_mut(r) else {
                continue;
            };
            if inst.name == name {
                continue;
            }
            let old = std::mem::replace(&mut inst.name, name.to_string());
            changes.push(Change::Name {
                r,
                old,
                new: name.into(),
            });
        }
        if !changes.is_empty() {
            self.push(format!("Rename to {name}"), changes, None);
        }
    }

    /// Moves instances under a new parent. Refuses cycles, services and the root.
    pub fn reparent(&mut self, refs: &[Ref], new_parent: Ref) -> usize {
        if !self.exists(new_parent) {
            return 0;
        }
        let mut changes = Vec::new();
        for r in self.top_level(refs) {
            if r == new_parent || self.is_ancestor(r, new_parent) || !self.can_edit_structure(r) {
                continue;
            }
            let old = self
                .dom
                .get_by_ref(r)
                .map(|i| i.parent())
                .unwrap_or_else(Ref::none);
            if old == new_parent {
                continue;
            }
            self.dom.transfer_within(r, new_parent);
            changes.push(Change::Parent {
                r,
                old,
                new: new_parent,
            });
        }
        let n = changes.len();
        self.push("Reparent", changes, None);
        n
    }

    pub fn insert(&mut self, parent: Ref, builder: InstanceBuilder) -> Ref {
        let parent = if self.exists(parent) {
            parent
        } else {
            self.default_parent()
        };
        let r = self.dom.insert(parent, builder);
        let class = self.class_of(r).map(|c| c.to_string()).unwrap_or_default();
        self.push(
            format!("Insert {class}"),
            vec![Change::Create { r, parent }],
            None,
        );
        r
    }

    pub fn remove(&mut self, refs: &[Ref]) -> usize {
        let mut changes = Vec::new();
        for r in self.top_level(refs) {
            if !self.can_edit_structure(r) {
                continue;
            }
            let parent = self
                .dom
                .get_by_ref(r)
                .map(|i| i.parent())
                .unwrap_or_else(Ref::none);
            let lr = self.limbo.root_ref();
            self.dom.transfer(r, &mut self.limbo, lr);
            changes.push(Change::Remove { r, parent });
        }
        let n = changes.len();
        self.push("Delete", changes, None);
        self.prune_selection();
        n
    }

    /// Serialises instances into clipboard bytes (binary model format).
    pub fn copy(&self, refs: &[Ref]) -> Option<Vec<u8>> {
        let top: Vec<Ref> = self
            .top_level(refs)
            .into_iter()
            .filter(|r| self.can_edit_structure(*r))
            .collect();
        if top.is_empty() {
            return None;
        }
        self.encode(&top, false).ok()
    }

    /// Gives every script in these subtrees a new ScriptGuid, as Studio does
    /// for a paste, duplicate or insert (Studio parity; tools that track
    /// scripts by ScriptGuid need them unique).
    pub fn renew_script_guids(&mut self, roots: &[Ref]) {
        let mut targets = Vec::new();
        for &root in roots {
            for r in self.subtree(root) {
                let is_script = self.dom.get_by_ref(r).is_some_and(|i| {
                    matches!(i.class.as_str(), "Script" | "LocalScript" | "ModuleScript")
                        || matches!(i.properties.get(&Ustr::from("ScriptGuid")), Some(Variant::String(g)) if !g.is_empty())
                });
                if is_script {
                    targets.push(r);
                }
            }
        }
        for r in targets {
            if let Some(i) = self.dom.get_by_ref_mut(r) {
                i.properties.insert("ScriptGuid".into(), Variant::String(new_script_guid()));
            }
        }
    }

    /// Removes pre-existing `Sky` / `Atmosphere` children of `Lighting` when
    /// incoming instances include a replacement of the same singleton class,
    /// recording `Change::Remove` in the caller's undo batch.
    fn replace_lighting_singletons(
        &mut self,
        lighting_ref: Ref,
        incoming_classes: &[&str],
        changes: &mut Vec<Change>,
    ) {
        if !self.dom.get_by_ref(lighting_ref).is_some_and(|i| i.class == "Lighting") {
            return;
        }
        let want_sky = incoming_classes.iter().any(|c| *c == "Sky" || is_a(c, "Sky"));
        let want_atmo = incoming_classes
            .iter()
            .any(|c| *c == "Atmosphere" || is_a(c, "Atmosphere"));
        if !want_sky && !want_atmo {
            return;
        }
        let existing: Vec<Ref> = self
            .dom
            .get_by_ref(lighting_ref)
            .map(|l| {
                l.children()
                    .iter()
                    .copied()
                    .filter(|ch| {
                        self.dom.get_by_ref(*ch).is_some_and(|c| {
                            (want_sky && (c.class == "Sky" || is_a(c.class.as_str(), "Sky")))
                                || (want_atmo
                                    && (c.class == "Atmosphere"
                                        || is_a(c.class.as_str(), "Atmosphere")))
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        for old in existing {
            let lr = self.limbo.root_ref();
            self.dom.transfer(old, &mut self.limbo, lr);
            changes.push(Change::Remove {
                r: old,
                parent: lighting_ref,
            });
        }
    }

    /// Shared unpacking/insertion core used by `paste`, `paste_groups`, and `paste_dom_groups`.
    fn paste_decoded(
        &mut self,
        mut tmp: WeakDom,
        parent: Ref,
        changes: &mut Vec<Change>,
        inserted: &mut Vec<Ref>,
    ) {
        let roots = tmp.root().children().to_vec();
        self.paste_dom_refs(&mut tmp, roots, parent, changes, inserted);
    }

    /// Transfers `roots` from `tmp` into `self.dom` under `parent`, unpacking
    /// services, replacing Lighting singletons, and recording undo changes.
    fn paste_dom_refs(
        &mut self,
        tmp: &mut WeakDom,
        roots: Vec<Ref>,
        parent: Ref,
        changes: &mut Vec<Change>,
        inserted: &mut Vec<Ref>,
    ) {
        let parent = if self.exists(parent) {
            parent
        } else {
            self.default_parent()
        };
        let has_service = roots.iter().any(|r| {
            tmp.get_by_ref(*r).is_some_and(|i| is_service(i.class.as_str()))
        });
        if has_service {
            let doc_root = self.dom.root_ref();
            for r in roots {
                let Some(cls) = tmp.get_by_ref(r).map(|i| i.class.as_str().to_owned()) else {
                    continue;
                };
                if UNSAVED_SERVICES.contains(&cls.as_str()) {
                    continue;
                }
                if is_service(&cls) {
                    let children = tmp
                        .get_by_ref(r)
                        .map(|i| i.children().to_vec())
                        .unwrap_or_default();
                    let props: Vec<(Ustr, Variant)> = tmp
                        .get_by_ref(r)
                        .map(|i| {
                            i.properties
                                .iter()
                                .filter(|(k, v)| k.as_str() != "SourceAssetId" && !matches!(v, Variant::Ref(_)))
                                .map(|(k, v)| (*k, v.clone()))
                                .collect()
                        })
                        .unwrap_or_default();
                    if children.is_empty() && props.is_empty() {
                        continue;
                    }
                    let target_svc = self.find_child(doc_root, &cls).unwrap_or_else(|| {
                        let new_svc = self
                            .dom
                            .insert(doc_root, InstanceBuilder::new(&cls).with_name(&cls));
                        changes.push(Change::Create {
                            r: new_svc,
                            parent: doc_root,
                        });
                        new_svc
                    });
                    if !props.is_empty() {
                        let mut merged = Vec::with_capacity(props.len());
                        for (k, v) in &props {
                            if let Some((twin_k, twin_v)) = lighting_time_twin(&cls, k.as_str(), v) {
                                if !props.iter().any(|(pk, _)| pk.as_str() == twin_k) {
                                    merged.push((ustr(twin_k), twin_v));
                                }
                            }
                            merged.push((*k, v.clone()));
                        }
                        for (k, v) in merged {
                            if let Some(svc) = self.dom.get_by_ref_mut(target_svc) {
                                let old = svc.properties.insert(k, v.clone());
                                if old.as_ref() != Some(&v) {
                                    changes.push(Change::Prop {
                                        r: target_svc,
                                        name: k,
                                        old,
                                        new: Some(v),
                                    });
                                }
                            }
                        }
                    }
                    if cls == "Lighting" {
                        let incoming: Vec<String> = children
                            .iter()
                            .filter_map(|ch| tmp.get_by_ref(*ch).map(|c| c.class.as_str().to_owned()))
                            .collect();
                        let incoming_refs: Vec<&str> = incoming.iter().map(String::as_str).collect();
                        self.replace_lighting_singletons(target_svc, &incoming_refs, changes);
                    }
                    // When unpacking Workspace, skip Terrain and only skip the default
                    // CurrentCamera when the target Workspace already has a Camera,
                    // preserving any custom Camera instances.
                    let skip_cam: Option<Ref> = if cls == "Workspace"
                        && self.find_child(target_svc, "Camera").is_some()
                    {
                        match tmp
                            .get_by_ref(r)
                            .and_then(|w| w.properties.get(&ustr("CurrentCamera")))
                        {
                            Some(Variant::Ref(c)) if c.is_some() => Some(*c),
                            _ => children.iter().copied().find(|ch| {
                                tmp.get_by_ref(*ch)
                                    .is_some_and(|c| c.class == "Camera" && c.name == "Camera")
                            }),
                        }
                    } else {
                        None
                    };
                    for ch in children {
                        if tmp.get_by_ref(ch).is_none() {
                            continue;
                        }
                        if cls == "Workspace" {
                            if tmp.get_by_ref(ch).is_some_and(|c| c.class == "Terrain") {
                                continue;
                            }
                            if skip_cam == Some(ch) {
                                continue;
                            }
                        }
                        tmp.transfer(ch, &mut self.dom, target_svc);
                        changes.push(Change::Create {
                            r: ch,
                            parent: target_svc,
                        });
                        inserted.push(ch);
                    }
                } else {
                    if tmp.get_by_ref(r).is_none() {
                        continue;
                    }
                    self.replace_lighting_singletons(parent, &[cls.as_str()], changes);
                    tmp.transfer(r, &mut self.dom, parent);
                    changes.push(Change::Create { r, parent });
                    inserted.push(r);
                }
            }
        } else {
            let incoming: Vec<String> = roots
                .iter()
                .filter_map(|r| tmp.get_by_ref(*r).map(|i| i.class.as_str().to_owned()))
                .collect();
            let incoming_refs: Vec<&str> = incoming.iter().map(String::as_str).collect();
            self.replace_lighting_singletons(parent, &incoming_refs, changes);
            for r in roots {
                if tmp.get_by_ref(r).is_none() {
                    continue;
                }
                tmp.transfer(r, &mut self.dom, parent);
                changes.push(Change::Create { r, parent });
                inserted.push(r);
            }
        }
    }

    /// Inserts clipboard bytes under `parent`; returns the new top-level refs.
    pub fn paste(&mut self, bytes: &[u8], parent: Ref, label: &str) -> Vec<Ref> {
        let Ok(tmp) = Self::decode(bytes) else {
            return Vec::new();
        };
        let mut inserted = Vec::new();
        let mut changes = Vec::new();
        self.paste_decoded(tmp, parent, &mut changes, &mut inserted);
        self.renew_script_guids(&inserted);
        self.push(label, changes, None);
        inserted
    }

    /// Inserts several groups of model bytes, each under its own parent,
    /// as one undo step (the Toolbox's insert: a Sky goes to Lighting, the
    /// rest to Workspace, one waypoint). Returns the new top-level refs.
    pub fn paste_groups(&mut self, groups: Vec<(Vec<u8>, Ref)>, label: &str) -> Vec<Ref> {
        let mut changes = Vec::new();
        let mut out = Vec::new();
        for (bytes, parent) in groups {
            let Ok(tmp) = Self::decode(&bytes) else { continue };
            self.paste_decoded(tmp, parent, &mut changes, &mut out);
        }
        self.renew_script_guids(&out);
        self.push(label, changes, None);
        out
    }

    /// Transfers groups of instance refs directly from `dom` into `self.dom`
    /// under each group's target parent as one undo step, preserving
    /// cross-group `Variant::Ref` links and avoiding binary re-encode/re-decode.
    pub fn paste_dom_groups(
        &mut self,
        mut dom: WeakDom,
        groups: Vec<(Vec<Ref>, Ref)>,
        label: &str,
    ) -> Vec<Ref> {
        let mut changes = Vec::new();
        let mut out = Vec::new();
        for (refs, parent) in groups {
            let valid_refs: Vec<Ref> = refs
                .into_iter()
                .filter(|r| dom.get_by_ref(*r).is_some())
                .collect();
            if valid_refs.is_empty() {
                continue;
            }
            self.paste_dom_refs(&mut dom, valid_refs, parent, &mut changes, &mut out);
        }
        self.renew_script_guids(&out);
        self.push(label, changes, None);
        out
    }

    /// Duplicates each instance next to the original.
    pub fn duplicate(&mut self, refs: &[Ref]) -> Vec<Ref> {
        let mut out = Vec::new();
        let mut changes = Vec::new();
        let mut editable = Vec::new();
        let mut parents = Vec::new();
        for r in self.top_level(refs) {
            if !self.can_edit_structure(r) {
                continue;
            }
            let parent = self
                .dom
                .get_by_ref(r)
                .map(|i| i.parent())
                .unwrap_or_else(Ref::none);
            editable.push(r);
            parents.push(parent);
        }
        if !editable.is_empty() {
            if let Ok(bytes) = self.encode(&editable, false) {
                if let Ok(mut tmp) = Self::decode(&bytes) {
                    let children = tmp.root().children().to_vec();
                    for (idx, nr) in children.into_iter().enumerate() {
                        let parent = parents.get(idx).copied().unwrap_or_else(Ref::none);
                        if self.exists(parent) {
                            tmp.transfer(nr, &mut self.dom, parent);
                            changes.push(Change::Create { r: nr, parent });
                            out.push(nr);
                        }
                    }
                }
            }
        }
        self.renew_script_guids(&out);
        self.push("Duplicate", changes, None);
        out
    }

    /// Wraps the instances in a new Model under their first common parent.
    pub fn group(&mut self, refs: &[Ref]) -> Option<Ref> {
        self.group_as(refs, "Model")
    }

    /// Groups into a new `class` (Model, or Folder: Studio's Group as Folder).
    pub fn group_as(&mut self, refs: &[Ref], class: &str) -> Option<Ref> {
        let top: Vec<Ref> = self
            .top_level(refs)
            .into_iter()
            .filter(|r| self.can_edit_structure(*r))
            .collect();
        let first = *top.first()?;
        let parent = self.dom.get_by_ref(first)?.parent();
        let model = self
            .dom
            .insert(parent, InstanceBuilder::new(class).with_name(class));
        let mut changes = vec![Change::Create { r: model, parent }];
        for r in top {
            let old = self
                .dom
                .get_by_ref(r)
                .map(|i| i.parent())
                .unwrap_or_else(Ref::none);
            self.dom.transfer_within(r, model);
            changes.push(Change::Parent { r, old, new: model });
        }
        self.push("Group", changes, None);
        Some(model)
    }

    /// Moves a Model/Folder's children up and removes it.
    pub fn ungroup(&mut self, refs: &[Ref]) -> Vec<Ref> {
        let mut out = Vec::new();
        let mut changes = Vec::new();
        for r in self.top_level(refs) {
            let Some(class) = self.class_of(r) else {
                continue;
            };
            if !(class == "Model" || class == "Folder") || !self.can_edit_structure(r) {
                continue;
            }
            let parent = self
                .dom
                .get_by_ref(r)
                .map(|i| i.parent())
                .unwrap_or_else(Ref::none);
            for c in self
                .dom
                .get_by_ref(r)
                .map(|i| i.children().to_vec())
                .unwrap_or_default()
            {
                self.dom.transfer_within(c, parent);
                changes.push(Change::Parent {
                    r: c,
                    old: r,
                    new: parent,
                });
                out.push(c);
            }
            let lr = self.limbo.root_ref();
            self.dom.transfer(r, &mut self.limbo, lr);
            changes.push(Change::Remove { r, parent });
        }
        self.push("Ungroup", changes, None);
        out
    }

    /// Counts instances of a class (IsA) in the whole document.
    /// Sources of scripts whose full name contains `pattern`.
    /// (full name, source) of every script (development: --dump-scripts).
    pub fn all_script_sources(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for i in self.dom.descendants() {
            if !matches!(i.class.as_str(), "Script" | "LocalScript" | "ModuleScript") {
                continue;
            }
            let mut path = Vec::new();
            let mut cur = i.referent();
            while let Some(x) = self.dom.get_by_ref(cur) {
                if x.parent().is_none() {
                    break;
                }
                path.push(x.name.replace(['/', '\\'], "_"));
                cur = x.parent();
            }
            path.reverse();
            if let Some(Variant::String(src)) = i.properties.get(&ustr("Source")) {
                out.push((path.join("."), src.clone()));
            }
        }
        out
    }

    pub fn script_sources(&self, pattern: &str) -> String {
        let mut out = String::new();
        for i in self.dom.descendants() {
            if !matches!(i.class.as_str(), "Script" | "LocalScript" | "ModuleScript") {
                continue;
            }
            let mut path = Vec::new();
            let mut cur = i.referent();
            while let Some(x) = self.dom.get_by_ref(cur) {
                if x.parent().is_none() {
                    break;
                }
                path.push(x.name.clone());
                cur = x.parent();
            }
            path.reverse();
            let full = path.join(".");
            if !full.contains(pattern) {
                continue;
            }
            let src = match i.properties.get(&ustr("Source")) {
                Some(Variant::String(s)) => s.clone(),
                _ => String::new(),
            };
            out.push_str(&format!("==== {full} ({})\n", i.class));
            for (n, line) in src.lines().enumerate().take(60) {
                out.push_str(&format!("{:4} {line}\n", n + 1));
            }
        }
        out
    }

    /// A text summary of the place: instance counts by class and part flags.
    pub fn stats(&self) -> String {
        let mut by_class: std::collections::HashMap<String, usize> = Default::default();
        let (mut parts, mut anchored, mut collide_off, mut in_ws) = (0, 0, 0, 0);
        let ws = self.workspace();
        for i in self.dom.descendants() {
            *by_class.entry(i.class.to_string()).or_default() += 1;
            if is_a(&i.class, "BasePart") {
                parts += 1;
                if matches!(
                    self.prop(i.referent(), "Anchored"),
                    Some(Variant::Bool(true))
                ) {
                    anchored += 1;
                }
                if matches!(
                    self.prop(i.referent(), "CanCollide"),
                    Some(Variant::Bool(false))
                ) {
                    collide_off += 1;
                }
                if ws.is_some_and(|w| self.is_ancestor(w, i.referent())) {
                    in_ws += 1;
                }
            }
        }
        let mut v: Vec<_> = by_class.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        let mut out = format!("parts {parts} (in Workspace {in_ws}, anchored {anchored}, CanCollide off {collide_off})\n");
        for (c, n) in v.iter().take(60) {
            out.push_str(&format!("{n:>8} {c}\n"));
        }
        out
    }

    pub fn count_class(&self, base: &str) -> usize {
        self.dom
            .descendants()
            .filter(|i| is_a(&i.class, base))
            .count()
    }
}


/// XML-aware normalizer for Roblox XML (`.rbxlx` / `.rbxmx`) files.
///
/// Rewrites composite Roblox XML property blocks into `rbx_xml 3.0.1`'s exact
/// canonical child-element order, supplying Roblox defaults for omitted child
/// elements, handling attributes on child tags and self-closing `<X/>` tags,
/// and ignoring XML comments inside composite blocks.
///
/// Preserves `<![CDATA[...]]>`, `<ProtectedString>`, `<string>`,
/// `<BinaryString>`, and `<!-- ... -->` comments completely untouched.
fn is_valid_xml_char(cp: u32) -> bool {
    matches!(cp, 0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF)
}

fn html_entity_to_numeric(name: &str) -> Option<&'static str> {
    match name {
        "nbsp" => Some("&#160;"),
        "copy" => Some("&#169;"),
        "reg" => Some("&#174;"),
        "trade" => Some("&#8482;"),
        "mdash" => Some("&#8212;"),
        "ndash" => Some("&#8211;"),
        "hellip" => Some("&#8230;"),
        "lsquo" => Some("&#8216;"),
        "rsquo" => Some("&#8217;"),
        "ldquo" => Some("&#8220;"),
        "rdquo" => Some("&#8221;"),
        "bull" => Some("&#8226;"),
        "deg" => Some("&#176;"),
        "times" => Some("&#215;"),
        "divide" => Some("&#247;"),
        "laquo" => Some("&#171;"),
        "raquo" => Some("&#187;"),
        "middot" => Some("&#183;"),
        "plusmn" => Some("&#177;"),
        _ => None,
    }
}

/// Sanitizes XML text (or attribute text) by:
/// - stripping illegal XML 1.0 control characters,
/// - escaping bare/malformed `&` sequences into `&amp;`,
/// - converting common HTML named entities into valid numeric XML entities,
/// - dropping illegal numeric character references (e.g. `&#0;`, `&#x1;`) and
///   replacing UTF-16 surrogates with U+FFFD,
/// - optionally escaping stray `<` into `&lt;`.
fn sanitize_xml_text_into(src: &str, escape_lt: bool, out: &mut String, changed: &mut bool) {
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'&' {
            let rem = &src[i + 1..];
            let semi_rel = rem.as_bytes().iter().take(16).position(|&c| c == b';');
            if let Some(semi) = semi_rel {
                let ent = &rem[..semi];
                let full_len = 1 + semi + 1;
                if matches!(ent, "amp" | "lt" | "gt" | "quot" | "apos") {
                    out.push_str(&src[i..i + full_len]);
                    i += full_len;
                    continue;
                }
                if let Some(num) = ent.strip_prefix('#') {
                    let parsed = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                        (!hex.is_empty() && hex.bytes().all(|c| c.is_ascii_hexdigit()))
                            .then(|| u32::from_str_radix(hex, 16).ok())
                            .flatten()
                    } else {
                        (!num.is_empty() && num.bytes().all(|c| c.is_ascii_digit()))
                            .then(|| num.parse::<u32>().ok())
                            .flatten()
                    };
                    if let Some(cp) = parsed {
                        if is_valid_xml_char(cp) {
                            out.push_str(&src[i..i + full_len]);
                        } else if (0xD800..=0xDFFF).contains(&cp) {
                            out.push('\u{FFFD}');
                            *changed = true;
                        } else {
                            *changed = true;
                        }
                        i += full_len;
                        continue;
                    }
                }
                if let Some(mapped) = html_entity_to_numeric(ent) {
                    out.push_str(mapped);
                    *changed = true;
                    i += full_len;
                    continue;
                }
            }
            out.push_str("&amp;");
            *changed = true;
            i += 1;
            continue;
        }
        if escape_lt && b == b'<' {
            out.push_str("&lt;");
            *changed = true;
            i += 1;
            continue;
        }
        if (b >= 0x20 && b < 0x7F) || matches!(b, b'\t' | b'\n' | b'\r') {
            out.push(b as char);
            i += 1;
            continue;
        }
        if b < 0x20 {
            *changed = true;
            i += 1;
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        if is_valid_xml_char(ch as u32) {
            out.push(ch);
        } else {
            *changed = true;
        }
        i += ch_len;
    }
}

/// Sanitizes quoted attribute values inside an opening/self-closing tag `<tag a="..." b='...'>`.
fn sanitize_tag_attrs_into(tag: &str, out: &mut String, changed: &mut bool) {
    let bytes = tag.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            let q = b;
            out.push(q as char);
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != q {
                end += 1;
            }
            sanitize_xml_text_into(&tag[start..end], true, out, changed);
            if end < bytes.len() {
                out.push(q as char);
                i = end + 1;
            } else {
                i = end;
            }
        } else if b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r') {
            *changed = true;
            i += 1;
        } else if b < 0x80 {
            out.push(b as char);
            i += 1;
        } else {
            let ch = tag[i..].chars().next().unwrap();
            if is_valid_xml_char(ch as u32) {
                out.push(ch);
            } else {
                *changed = true;
            }
            i += ch.len_utf8();
        }
    }
}

/// Sanitizes an XML comment `<!-- ... -->` so internal `--` and illegal control chars
/// never fail `xml-rs`.
fn sanitize_comment_into(comment: &str, out: &mut String, changed: &mut bool) {
    let body = comment
        .strip_prefix("<!--")
        .and_then(|s| s.strip_suffix("-->"))
        .unwrap_or("");
    out.push_str("<!--");
    let mut prev_dash = false;
    for ch in body.chars() {
        if !is_valid_xml_char(ch as u32) {
            *changed = true;
            continue;
        }
        if ch == '-' && prev_dash {
            out.push(' ');
            *changed = true;
        }
        out.push(ch);
        prev_dash = ch == '-';
    }
    if prev_dash {
        out.push(' ');
        *changed = true;
    }
    out.push_str("-->");
}

/// Strips illegal XML 1.0 control characters from a `<![CDATA[...]]>` block.
fn sanitize_cdata_into(cdata: &str, out: &mut String, changed: &mut bool) {
    let body = cdata
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
        .unwrap_or("");
    out.push_str("<![CDATA[");
    for ch in body.chars() {
        if is_valid_xml_char(ch as u32) {
            out.push(ch);
        } else {
            *changed = true;
        }
    }
    out.push_str("]]>");
}

/// Finds the closing `</tag_name>` for an opaque leaf element (`string`, `ProtectedString`,
/// `BinaryString`, `url`), skipping `<![CDATA[...]]>` sections while ignoring raw `<`
/// characters in script/string text (such as `if a < b then`).
fn find_leaf_close_tag(text: &str, start: usize, tag_name: &str) -> Option<(usize, usize)> {
    let mut pos = start;
    while pos < text.len() {
        let rel = text[pos..].find('<')?;
        let lt = pos + rel;
        let rest = &text[lt..];
        if rest.starts_with("<![CDATA[") {
            pos = rest.find("]]>").map_or(text.len(), |i| lt + i + 3);
            continue;
        }
        if rest.starts_with("</") {
            let after = &rest[2..];
            let trimmed = after.trim_start();
            let ws_len = after.len() - trimmed.len();
            if trimmed.len() >= tag_name.len()
                && trimmed[..tag_name.len()].eq_ignore_ascii_case(tag_name)
            {
                let after_name = &trimmed[tag_name.len()..];
                let after_ws = after_name.trim_start();
                if after_ws.starts_with('>') {
                    let close_end =
                        lt + 2 + ws_len + tag_name.len() + (after_name.len() - after_ws.len()) + 1;
                    return Some((lt, close_end));
                }
            }
        }
        pos = lt + 1;
    }
    None
}

/// Sanitizes the inner content of a leaf string/script/binary/url element,
/// preserving `<![CDATA[...]]>` blocks (minus illegal control chars) and
/// escaping malformed `&` / `<` outside CDATA.
fn sanitize_leaf_body_into(inner: &str, out: &mut String, changed: &mut bool) {
    let mut pos = 0;
    while pos < inner.len() {
        if let Some(rel) = inner[pos..].find("<![CDATA[") {
            let cd_start = pos + rel;
            if cd_start > pos {
                sanitize_xml_text_into(&inner[pos..cd_start], true, out, changed);
            }
            if let Some(rel_end) = inner[cd_start + 9..].find("]]>") {
                let cd_end = cd_start + 9 + rel_end + 3;
                sanitize_cdata_into(&inner[cd_start..cd_end], out, changed);
                pos = cd_end;
            } else {
                sanitize_xml_text_into(&inner[cd_start..], true, out, changed);
                break;
            }
        } else {
            sanitize_xml_text_into(&inner[pos..], true, out, changed);
            break;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum XmlScope {
    Roblox,
    Item,
    Properties,
    SharedStrings,
    Other,
}

/// Finds the byte range `(val_start, val_end)` of an attribute's value inside
/// an opening or self-closing XML tag `<tag attr="val" ...>`.
fn parse_open_tag_attr_span(open_tag: &str, attr_name: &str) -> Option<(usize, usize)> {
    let bytes = open_tag.as_bytes();
    if !bytes.starts_with(b"<") {
        return None;
    }
    let mut i = 1;
    // Skip tag name.
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' && bytes[i] != b'>' {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'/' || bytes[i] == b'>' {
            break;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' && bytes[i] != b'>' {
            i += 1;
        }
        let name = &open_tag[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let q = bytes[i];
        if q == b'"' || q == b'\'' {
            let val_start = i + 1;
            let mut val_end = val_start;
            while val_end < bytes.len() && bytes[val_end] != q {
                val_end += 1;
            }
            if name == attr_name {
                return Some((val_start, val_end));
            }
            i = if val_end < bytes.len() { val_end + 1 } else { val_end };
        } else {
            let val_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' && bytes[i] != b'>' {
                i += 1;
            }
            if name == attr_name {
                return Some((val_start, i));
            }
        }
    }
    None
}

fn tag_has_attr(open_tag: &str, attr_name: &str) -> bool {
    parse_open_tag_attr_span(open_tag, attr_name).is_some()
}

/// Strips the trailing `/` from a self-closing tag `<Tag a="b" />` -> `<Tag a="b">`.
fn strip_self_close_slash(open_tag: &str) -> String {
    let without_gt = open_tag.strip_suffix('>').unwrap_or(open_tag).trim_end();
    let without_slash = without_gt.strip_suffix('/').unwrap_or(without_gt).trim_end();
    let mut s = String::with_capacity(without_slash.len() + 1);
    s.push_str(without_slash);
    s.push('>');
    s
}

/// Emits an opening tag with sanitized attributes, ensuring `attr_name` is
/// present (and optionally forced to `required_val`).
fn emit_open_tag_with_attr(
    open_tag: &str,
    attr_name: &str,
    required_val: &str,
    force_val: bool,
    out: &mut String,
    changed: &mut bool,
) {
    if let Some((vs, ve)) = parse_open_tag_attr_span(open_tag, attr_name) {
        if force_val && &open_tag[vs..ve] != required_val {
            let mut patched = String::with_capacity(open_tag.len() + required_val.len());
            patched.push_str(&open_tag[..vs]);
            patched.push_str(required_val);
            patched.push_str(&open_tag[ve..]);
            sanitize_tag_attrs_into(&patched, out, changed);
            *changed = true;
        } else {
            sanitize_tag_attrs_into(open_tag, out, changed);
        }
    } else {
        let without_gt = open_tag.strip_suffix('>').unwrap_or(open_tag);
        let trimmed = without_gt.trim_end();
        let (prefix, suffix) = if let Some(before_slash) = trimmed.strip_suffix('/') {
            (before_slash.trim_end(), "/>")
        } else {
            (trimmed, ">")
        };
        let mut patched = String::with_capacity(open_tag.len() + attr_name.len() + required_val.len() + 4);
        patched.push_str(prefix);
        patched.push(' ');
        patched.push_str(attr_name);
        patched.push_str("=\"");
        patched.push_str(required_val);
        patched.push('"');
        patched.push_str(suffix);
        sanitize_tag_attrs_into(&patched, out, changed);
        *changed = true;
    }
}

fn normalize_bool_str(raw: &str) -> &'static str {
    let s = clean_scalar(raw);
    if s.eq_ignore_ascii_case("true") || s == "1" {
        "true"
    } else {
        "false"
    }
}

fn normalize_float_str(raw: &str, default: &str) -> String {
    let s = clean_scalar(raw);
    if s.is_empty() {
        return default.to_owned();
    }
    if s.eq_ignore_ascii_case("inf")
        || s.eq_ignore_ascii_case("+inf")
        || s.eq_ignore_ascii_case("infinity")
        || s.eq_ignore_ascii_case("+infinity")
        || s.eq_ignore_ascii_case("1.#inf")
        || s.eq_ignore_ascii_case("+1.#inf")
    {
        return "INF".to_owned();
    }
    if s.eq_ignore_ascii_case("-inf")
        || s.eq_ignore_ascii_case("-infinity")
        || s.eq_ignore_ascii_case("-1.#inf")
    {
        return "-INF".to_owned();
    }
    if s.eq_ignore_ascii_case("nan")
        || s.eq_ignore_ascii_case("-nan")
        || s.eq_ignore_ascii_case("+nan")
        || s.eq_ignore_ascii_case("1.#ind")
        || s.eq_ignore_ascii_case("-1.#ind")
        || s.eq_ignore_ascii_case("1.#qnan")
        || s.eq_ignore_ascii_case("-1.#qnan")
        || s.eq_ignore_ascii_case("nan(ind)")
        || s.eq_ignore_ascii_case("-nan(ind)")
    {
        return "NAN".to_owned();
    }
    let trimmed = s.strip_suffix('f').or_else(|| s.strip_suffix('F')).unwrap_or(&s);
    if trimmed.parse::<f64>().is_ok() {
        trimmed.to_owned()
    } else {
        default.to_owned()
    }
}

fn normalize_i32_str(raw: &str, default: &str) -> String {
    let s = clean_scalar(raw);
    if s.parse::<i32>().is_ok() {
        return s;
    }
    if let Ok(f) = s.parse::<f64>() {
        if f.is_finite() {
            return (f.clamp(i32::MIN as f64, i32::MAX as f64) as i32).to_string();
        }
    }
    default.to_owned()
}

fn normalize_i64_str(raw: &str, default: &str) -> String {
    let s = clean_scalar(raw);
    if s.parse::<i64>().is_ok() {
        return s;
    }
    if let Ok(f) = s.parse::<f64>() {
        if f.is_finite() {
            return (f.clamp(i64::MIN as f64, i64::MAX as f64) as i64).to_string();
        }
    }
    default.to_owned()
}

fn normalize_i16_str(raw: &str, default: &str) -> String {
    let s = clean_scalar(raw);
    if s.parse::<i16>().is_ok() {
        return s;
    }
    if let Ok(f) = s.parse::<f64>() {
        if f.is_finite() {
            return (f.clamp(i16::MIN as f64, i16::MAX as f64) as i16).to_string();
        }
    }
    default.to_owned()
}

fn normalize_u16_str(raw: &str, default: &str) -> String {
    let s = clean_scalar(raw);
    if s.parse::<u16>().is_ok() {
        return s;
    }
    if let Ok(f) = s.parse::<f64>() {
        if f.is_finite() && f >= 0.0 {
            return (f.min(u16::MAX as f64) as u16).to_string();
        }
    }
    default.to_owned()
}

fn normalize_u32_str(raw: &str, default: &str, allow_signed_bitcast: bool) -> String {
    let s = clean_scalar(raw);
    if s.parse::<u32>().is_ok() {
        return s;
    }
    if allow_signed_bitcast {
        if let Ok(i) = s.parse::<i32>() {
            return (i as u32).to_string();
        }
    }
    if let Ok(f) = s.parse::<f64>() {
        if f.is_finite() && f >= 0.0 {
            return (f.min(u32::MAX as f64) as u32).to_string();
        }
    }
    default.to_owned()
}

fn normalize_u64_str(raw: &str, default: &str) -> String {
    let s = clean_scalar(raw);
    if s.parse::<u64>().is_ok() {
        return s;
    }
    if let Ok(i) = s.parse::<i64>() {
        return (i as u64).to_string();
    }
    default.to_owned()
}

fn normalize_unique_id_str(raw: &str) -> String {
    let cleaned = clean_scalar(raw);
    let compact: String = cleaned
        .chars()
        .filter(|&c| c != '-' && c != '{' && c != '}')
        .collect();
    if compact.len() == 32 && compact.bytes().all(|b| b.is_ascii_hexdigit()) {
        // rbx_types::UniqueId::from_str parses the first 16 hex chars as signed i64,
        // which overflows if bit 63 is set (>= 0x8000_0000_0000_0000).
        if i64::from_str_radix(&compact[0..16], 16).is_ok() {
            return compact;
        }
        if let Ok(hi) = u64::from_str_radix(&compact[0..16], 16) {
            return format!("{:016x}{}", hi & 0x7FFF_FFFF_FFFF_FFFF, &compact[16..32]);
        }
    }
    "00000000000000000000000000000000".to_owned()
}

fn normalize_font_weight(raw: &str) -> String {
    let s = clean_scalar(raw);
    match s.to_ascii_lowercase().as_str() {
        "thin" => "100".to_owned(),
        "extralight" => "200".to_owned(),
        "light" => "300".to_owned(),
        "regular" | "normal" => "400".to_owned(),
        "medium" => "500".to_owned(),
        "semibold" => "600".to_owned(),
        "bold" => "700".to_owned(),
        "extrabold" => "800".to_owned(),
        "heavy" | "black" => "900".to_owned(),
        _ => normalize_u16_str(&s, "400"),
    }
}

fn normalize_number_range(raw: &str) -> String {
    let cleaned = clean_scalar(raw);
    let vals: Vec<String> = cleaned
        .split_whitespace()
        .map(|tok| normalize_float_str(tok, "0"))
        .collect();
    match vals.len() {
        0 => "0 0 ".to_owned(),
        1 => format!("{} {} ", vals[0], vals[0]),
        _ => format!("{} {} ", vals[0], vals[1]),
    }
}

fn normalize_number_sequence(raw: &str) -> String {
    let cleaned = clean_scalar(raw);
    let vals: Vec<String> = cleaned
        .split_whitespace()
        .map(|tok| normalize_float_str(tok, "0"))
        .collect();
    let count = vals.len() / 3;
    match count {
        0 => "0 0 0 1 0 0 ".to_owned(),
        1 => format!("0 {} {} 1 {} {} ", vals[1], vals[2], vals[1], vals[2]),
        _ => {
            let mut out = String::with_capacity(count * 12);
            for chunk in vals[..count * 3].chunks_exact(3) {
                out.push_str(&chunk[0]);
                out.push(' ');
                out.push_str(&chunk[1]);
                out.push(' ');
                out.push_str(&chunk[2]);
                out.push(' ');
            }
            out
        }
    }
}

fn normalize_color_sequence(raw: &str) -> String {
    let cleaned = clean_scalar(raw);
    let vals: Vec<String> = cleaned
        .split_whitespace()
        .map(|tok| normalize_float_str(tok, "0"))
        .collect();
    let count = vals.len() / 5;
    match count {
        0 => "0 1 1 1 0 1 1 1 1 0 ".to_owned(),
        1 => format!(
            "0 {} {} {} {} 1 {} {} {} {} ",
            vals[1], vals[2], vals[3], vals[4], vals[1], vals[2], vals[3], vals[4]
        ),
        _ => {
            let mut out = String::with_capacity(count * 20);
            for chunk in vals[..count * 5].chunks_exact(5) {
                for v in chunk {
                    out.push_str(v);
                    out.push(' ');
                }
            }
            out
        }
    }
}

/// Validates base64 content inside `<BinaryString>` / `<SharedString md5="...">`.
/// Returns `None` if already valid (preserving CDATA & whitespace), or `Some(fixed)`
/// with repaired alphabet/padding when malformed.
fn sanitize_base64_body(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let payload = if let Some(inner) = trimmed
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
    {
        if !inner.contains("]]>") {
            inner
        } else {
            raw
        }
    } else {
        raw
    };

    let has_illegal_xml = raw.chars().any(|c| !is_valid_xml_char(c as u32));
    let mut valid_standard = !has_illegal_xml;
    let mut non_ws_len = 0usize;
    let mut pad_count = 0usize;
    if valid_standard {
        for b in payload.bytes() {
            if b.is_ascii_whitespace() {
                continue;
            }
            if b == b'=' {
                pad_count += 1;
                non_ws_len += 1;
            } else if pad_count == 0
                && (b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
            {
                non_ws_len += 1;
            } else {
                valid_standard = false;
                break;
            }
        }
        if non_ws_len % 4 != 0 || pad_count > 2 {
            valid_standard = false;
        }
    }
    if valid_standard {
        return None;
    }

    let mut clean = String::with_capacity(payload.len() + 4);
    for b in payload.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' => clean.push(b as char),
            b'-' => clean.push('+'),
            b'_' => clean.push('/'),
            _ => {}
        }
    }
    if clean.len() % 4 == 1 {
        clean.pop();
    }
    while clean.len() % 4 != 0 {
        clean.push('=');
    }
    Some(clean)
}

/// Normalizes `<Content>` or `<ContentId>` inner XML.
/// Note: `rbx_xml 3.0.1`'s `ContentId` ONLY accepts `<null>` or `<url>` (not `<uri>`),
/// while `Content` accepts `<null>`, `<url>`, or `<uri>` (and rejects `<object>` or empty).
fn normalize_content_inner(is_content_id: bool, inner: &str) -> String {
    if inner.trim().is_empty() {
        return "<null></null>".to_owned();
    }
    if inner.contains('<') {
        if let Some(children) = parse_child_elements(inner) {
            for &(name, raw) in &children {
                if name.eq_ignore_ascii_case("url") {
                    let mut body = String::with_capacity(raw.len());
                    let mut dummy = false;
                    sanitize_leaf_body_into(raw, &mut body, &mut dummy);
                    return format!("<url>{body}</url>");
                }
                if name.eq_ignore_ascii_case("uri") {
                    let mut body = String::with_capacity(raw.len());
                    let mut dummy = false;
                    sanitize_leaf_body_into(raw, &mut body, &mut dummy);
                    return if is_content_id {
                        format!("<url>{body}</url>")
                    } else {
                        format!("<uri>{body}</uri>")
                    };
                }
            }
            return "<null></null>".to_owned();
        }
        return "<null></null>".to_owned();
    }
    let mut body = String::with_capacity(inner.len());
    let mut dummy = false;
    sanitize_xml_text_into(inner.trim(), true, &mut body, &mut dummy);
    if body.is_empty() {
        "<null></null>".to_owned()
    } else if is_content_id {
        format!("<url>{body}</url>")
    } else {
        format!("<uri>{body}</uri>")
    }
}

/// Normalizes `<Family>` or `<CachedFaceId>` inside `<Font>`.
/// `rbx_xml 3.0.1`'s `font.rs` ONLY accepts `<null>` or `<url>` (not `<uri>` or bare text).
fn normalize_font_content(raw: &str) -> String {
    normalize_content_inner(true, raw)
}

fn normalize_bitflags(inner: &str, child_tag: &str, mask: u32) -> String {
    let raw_val = if inner.contains('<') {
        parse_child_elements(inner)
            .and_then(|children| {
                children
                    .into_iter()
                    .find(|&(name, _)| name.eq_ignore_ascii_case(child_tag))
                    .map(|(_, v)| v)
            })
            .unwrap_or("")
    } else {
        inner
    };
    let s = clean_scalar(raw_val);
    let bits = s
        .parse::<i64>()
        .map(|v| (v as u32) & mask)
        .unwrap_or(0);
    format!("<{child_tag}>{bits}</{child_tag}>")
}

fn normalize_scalar_property(tag_name: &str, inner: &str) -> Option<String> {
    match tag_name {
        "bool" => Some(normalize_bool_str(inner).to_owned()),
        "float" | "double" => Some(normalize_float_str(inner, "0")),
        "int" => Some(normalize_i32_str(inner, "0")),
        "int64" => Some(normalize_i64_str(inner, "0")),
        "token" => Some(normalize_u32_str(inner, "0", false)),
        "Color3uint8" => Some(normalize_u32_str(inner, "4294967295", true)),
        "SecurityCapabilities" => Some(normalize_u64_str(inner, "0")),
        "UniqueId" => Some(normalize_unique_id_str(inner)),
        "NumberRange" => Some(normalize_number_range(inner)),
        "NumberSequence" => Some(normalize_number_sequence(inner)),
        "ColorSequence" => Some(normalize_color_sequence(inner)),
        "Axes" => Some(normalize_bitflags(inner, "axes", 0x07)),
        "Faces" => Some(normalize_bitflags(inner, "faces", 0x3F)),
        "Content" => Some(normalize_content_inner(false, inner)),
        "ContentId" => Some(normalize_content_inner(true, inner)),
        _ => None,
    }
}

fn is_scalar_property_tag(tag: &str) -> bool {
    matches!(
        tag,
        "bool"
            | "float"
            | "double"
            | "int"
            | "int64"
            | "token"
            | "Color3uint8"
            | "SecurityCapabilities"
            | "UniqueId"
            | "NumberRange"
            | "NumberSequence"
            | "ColorSequence"
            | "Axes"
            | "Faces"
            | "Content"
            | "ContentId"
    )
}

fn normalize_roblox_xml(bytes: &[u8]) -> Option<Vec<u8>> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let (cow, utf8_fixed) = match std::str::from_utf8(bytes) {
        Ok(s) => (std::borrow::Cow::Borrowed(s), false),
        Err(_) => (String::from_utf8_lossy(bytes), true),
    };
    let mut text: &str = cow.as_ref();
    let mut changed = utf8_fixed;

    // Strip any leading junk before the first XML tag (`<?xml`, `<!--`, `<roblox`).
    if let Some(first_lt) = text.find('<') {
        if !text[..first_lt].trim().is_empty() {
            text = &text[first_lt..];
            changed = true;
        }
    }

    if let Some(last_close) = text.rfind("</roblox>") {
        let end = last_close + "</roblox>".len();
        if !text[end..].trim().is_empty() {
            text = &text[..end];
            changed = true;
        }
    }

    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len() + 64);
    let mut pos = 0;
    let mut scope_stack: Vec<XmlScope> = Vec::with_capacity(16);

    while pos < b.len() {
        let Some(rel_lt) = text[pos..].find('<') else {
            sanitize_xml_text_into(&text[pos..], false, &mut out, &mut changed);
            break;
        };
        let lt = pos + rel_lt;
        if lt > pos {
            sanitize_xml_text_into(&text[pos..lt], false, &mut out, &mut changed);
        }

        let rest = &text[lt..];
        if rest.starts_with("<!--") {
            let end = rest.find("-->").map_or(b.len(), |i| lt + i + 3);
            sanitize_comment_into(&text[lt..end], &mut out, &mut changed);
            pos = end;
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let end = rest.find("]]>").map_or(b.len(), |i| lt + i + 3);
            sanitize_cdata_into(&text[lt..end], &mut out, &mut changed);
            pos = end;
            continue;
        }
        if rest.starts_with("<?") {
            let end = rest.find("?>").map_or(b.len(), |i| lt + i + 2);
            out.push_str(&text[lt..end]);
            pos = end;
            continue;
        }
        if rest.starts_with("<!") {
            let end = find_tag_end(text, lt).map_or(b.len(), |i| i + 1);
            out.push_str(&text[lt..end]);
            pos = end;
            continue;
        }
        if rest.starts_with("</") {
            let end = find_tag_end(text, lt).map_or(b.len(), |i| i + 1);
            let close_name = parse_tag_name(text[lt + 2..end.saturating_sub(1)].trim_start());
            let close_scope = match close_name {
                "roblox" => XmlScope::Roblox,
                "Item" => XmlScope::Item,
                "Properties" => XmlScope::Properties,
                "SharedStrings" => XmlScope::SharedStrings,
                _ => XmlScope::Other,
            };
            if let Some(idx) = scope_stack.iter().rposition(|&s| s == close_scope) {
                scope_stack.truncate(idx);
            }
            out.push_str(&text[lt..end]);
            pos = end;
            continue;
        }

        let Some(gt) = find_tag_end(text, lt) else {
            sanitize_xml_text_into(rest, true, &mut out, &mut changed);
            break;
        };
        let open_end = gt + 1;
        let open_slice = &text[lt..open_end];
        let tag_name = parse_tag_name(&text[lt + 1..gt]);
        let self_closing = text[lt..gt].trim_end().ends_with('/');

        if tag_name.is_empty() {
            sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
            pos = open_end;
            continue;
        }

        let parent_scope = scope_stack.last().copied();

        // Root <roblox> element: enforce version="4".
        if tag_name == "roblox" {
            emit_open_tag_with_attr(open_slice, "version", "4", true, &mut out, &mut changed);
            if !self_closing {
                scope_stack.push(XmlScope::Roblox);
            }
            pos = open_end;
            continue;
        }

        // Structural validation inside <roblox>: only Item, External, Meta, SharedStrings are valid.
        if parent_scope == Some(XmlScope::Roblox) {
            match tag_name {
                "Item" => {
                    emit_open_tag_with_attr(open_slice, "class", "Folder", false, &mut out, &mut changed);
                    if !self_closing {
                        scope_stack.push(XmlScope::Item);
                    }
                    pos = open_end;
                    continue;
                }
                "SharedStrings" => {
                    sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                    if !self_closing {
                        scope_stack.push(XmlScope::SharedStrings);
                    }
                    pos = open_end;
                    continue;
                }
                "External" => {
                    sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                    if !self_closing {
                        scope_stack.push(XmlScope::Other);
                    }
                    pos = open_end;
                    continue;
                }
                "Meta" => {
                    if !tag_has_attr(open_slice, "name") {
                        changed = true;
                        pos = if self_closing {
                            open_end
                        } else {
                            find_matching_close_tag(text, open_end, tag_name)
                                .map_or(open_end, |(_, ce)| ce)
                        };
                        continue;
                    }
                    if self_closing {
                        sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                        pos = open_end;
                    } else if let Some((inner_end, close_end)) =
                        find_leaf_close_tag(text, open_end, tag_name)
                    {
                        sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                        sanitize_leaf_body_into(&text[open_end..inner_end], &mut out, &mut changed);
                        out.push_str(&text[inner_end..close_end]);
                        pos = close_end;
                    } else {
                        sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                        scope_stack.push(XmlScope::Other);
                        pos = open_end;
                    }
                    continue;
                }
                _ => {
                    // Drop unknown root-level tag that rbx_xml would reject with UnexpectedXmlEvent.
                    changed = true;
                    pos = if self_closing {
                        open_end
                    } else {
                        find_matching_close_tag(text, open_end, tag_name)
                            .map_or(open_end, |(_, ce)| ce)
                    };
                    continue;
                }
            }
        }

        // Structural validation inside <SharedStrings>: only <SharedString md5="..."> is valid.
        if parent_scope == Some(XmlScope::SharedStrings) {
            if tag_name != "SharedString" || !tag_has_attr(open_slice, "md5") {
                changed = true;
                pos = if self_closing {
                    open_end
                } else {
                    find_matching_close_tag(text, open_end, tag_name)
                        .map_or(open_end, |(_, ce)| ce)
                };
                continue;
            }
            if self_closing {
                sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                pos = open_end;
            } else if let Some((inner_end, close_end)) =
                find_leaf_close_tag(text, open_end, tag_name)
            {
                let inner = &text[open_end..inner_end];
                sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                if let Some(fixed_b64) = sanitize_base64_body(inner) {
                    out.push_str(&fixed_b64);
                    changed = true;
                } else {
                    out.push_str(inner);
                }
                out.push_str(&text[inner_end..close_end]);
                pos = close_end;
            } else {
                sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                scope_stack.push(XmlScope::Other);
                pos = open_end;
            }
            continue;
        }

        // Structural validation inside <Item>: only <Properties> and <Item> are valid.
        if parent_scope == Some(XmlScope::Item) {
            match tag_name {
                "Properties" => {
                    sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                    if !self_closing {
                        scope_stack.push(XmlScope::Properties);
                    }
                    pos = open_end;
                    continue;
                }
                "Item" => {
                    emit_open_tag_with_attr(open_slice, "class", "Folder", false, &mut out, &mut changed);
                    if !self_closing {
                        scope_stack.push(XmlScope::Item);
                    }
                    pos = open_end;
                    continue;
                }
                _ => {
                    changed = true;
                    pos = if self_closing {
                        open_end
                    } else {
                        find_matching_close_tag(text, open_end, tag_name)
                            .map_or(open_end, |(_, ce)| ce)
                    };
                    continue;
                }
            }
        }

        // Inside <Properties>, every property element MUST have a `name` attribute.
        if parent_scope == Some(XmlScope::Properties) && !tag_has_attr(open_slice, "name") {
            changed = true;
            pos = if self_closing {
                open_end
            } else {
                find_matching_close_tag(text, open_end, tag_name)
                    .map_or(open_end, |(_, ce)| ce)
            };
            continue;
        }

        // Opaque leaf string / script / ref / hash tags.
        if matches!(
            tag_name,
            "ProtectedString" | "string" | "url" | "Ref" | "SharedString" | "NetAssetRef"
        ) {
            if self_closing {
                sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                pos = open_end;
            } else if let Some((inner_end, close_end)) =
                find_leaf_close_tag(text, open_end, tag_name)
            {
                sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                sanitize_leaf_body_into(&text[open_end..inner_end], &mut out, &mut changed);
                out.push_str(&text[inner_end..close_end]);
                pos = close_end;
            } else {
                sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                scope_stack.push(XmlScope::Other);
                pos = open_end;
            }
            continue;
        }

        // BinaryString: preserve valid base64/CDATA, repair malformed base64.
        if tag_name == "BinaryString" {
            if self_closing {
                sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                pos = open_end;
            } else if let Some((inner_end, close_end)) =
                find_leaf_close_tag(text, open_end, tag_name)
            {
                let inner = &text[open_end..inner_end];
                sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                if let Some(fixed_b64) = sanitize_base64_body(inner) {
                    out.push_str(&fixed_b64);
                    changed = true;
                } else {
                    out.push_str(inner);
                }
                out.push_str(&text[inner_end..close_end]);
                pos = close_end;
            } else {
                sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                scope_stack.push(XmlScope::Other);
                pos = open_end;
            }
            continue;
        }

        // Scalar, sequence, bitflag, and Content/ContentId property tags (both self-closing and open).
        if is_scalar_property_tag(tag_name) {
            if self_closing {
                if let Some(norm) = normalize_scalar_property(tag_name, "") {
                    let expanded_open = strip_self_close_slash(open_slice);
                    sanitize_tag_attrs_into(&expanded_open, &mut out, &mut changed);
                    out.push_str(&norm);
                    out.push_str("</");
                    out.push_str(tag_name);
                    out.push('>');
                    changed = true;
                } else {
                    sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                }
                pos = open_end;
                continue;
            }
            if let Some((inner_end, close_end)) =
                find_matching_close_tag(text, open_end, tag_name)
            {
                let inner = &text[open_end..inner_end];
                if let Some(norm) = normalize_scalar_property(tag_name, inner) {
                    if norm != inner {
                        sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                        out.push_str(&norm);
                        out.push_str("</");
                        out.push_str(tag_name);
                        out.push('>');
                        changed = true;
                        pos = close_end;
                        continue;
                    }
                }
                sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                sanitize_xml_text_into(inner, false, &mut out, &mut changed);
                out.push_str(&text[inner_end..close_end]);
                pos = close_end;
                continue;
            }
        }

        // Composite Roblox property tags (both self-closing and open).
        if is_composite_roblox_tag(tag_name) {
            if self_closing {
                if let Some(norm) = normalize_composite_inner(tag_name, "") {
                    if !norm.is_empty() {
                        let expanded_open = strip_self_close_slash(open_slice);
                        sanitize_tag_attrs_into(&expanded_open, &mut out, &mut changed);
                        out.push_str(&norm);
                        out.push_str("</");
                        out.push_str(tag_name);
                        out.push('>');
                        changed = true;
                    } else {
                        sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                    }
                } else {
                    sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                }
                pos = open_end;
                continue;
            }
            if let Some((inner_end, close_end)) =
                find_matching_close_tag(text, open_end, tag_name)
            {
                let inner = &text[open_end..inner_end];
                if let Some(norm) = normalize_composite_inner(tag_name, inner) {
                    if norm != inner {
                        sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                        out.push_str(&norm);
                        out.push_str("</");
                        out.push_str(tag_name);
                        out.push('>');
                        changed = true;
                        pos = close_end;
                        continue;
                    }
                }
                sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
                sanitize_xml_text_into(inner, false, &mut out, &mut changed);
                out.push_str(&text[inner_end..close_end]);
                pos = close_end;
                continue;
            }
        }

        sanitize_tag_attrs_into(open_slice, &mut out, &mut changed);
        if !self_closing {
            let next_scope = match tag_name {
                "Item" => XmlScope::Item,
                "Properties" => XmlScope::Properties,
                "SharedStrings" => XmlScope::SharedStrings,
                _ => XmlScope::Other,
            };
            scope_stack.push(next_scope);
        }
        pos = open_end;
    }

    changed.then(|| out.into_bytes())
}

fn is_composite_roblox_tag(tag: &str) -> bool {
    matches!(
        tag,
        "CoordinateFrame"
            | "CFrame"
            | "OptionalCoordinateFrame"
            | "Vector3"
            | "Vector3int16"
            | "Vector2"
            | "Vector2int16"
            | "UDim"
            | "UDim2"
            | "Rect2D"
            | "Ray"
            | "Color3"
            | "PhysicalProperties"
            | "Font"
    )
}

fn parse_tag_name(s: &str) -> &str {
    let end = s
        .find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
        .unwrap_or(s.len());
    &s[..end]
}

/// Finds the byte index of the closing `>` for the tag starting at `lt`,
/// ignoring `>` inside single- or double-quoted attribute values.
fn find_tag_end(text: &str, lt: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = lt + 1;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let c = bytes[i];
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                b'"' | b'\'' => quote = Some(c),
                b'>' => return Some(i),
                _ => {}
            },
        }
        i += 1;
    }
    None
}

/// Finds the matching `</tag_name>` starting at `start` (right after `<tag_name ...>`),
/// skipping comments, CDATA sections, and nested `<tag_name>` elements.
/// Returns `(inner_end, close_end)`.
fn find_matching_close_tag(text: &str, start: usize, tag_name: &str) -> Option<(usize, usize)> {
    let mut pos = start;
    let mut depth: usize = 1;
    while pos < text.len() {
        let rel = text[pos..].find('<')?;
        let lt = pos + rel;
        let rest = &text[lt..];
        if rest.starts_with("<!--") {
            pos = rest.find("-->").map_or(text.len(), |i| lt + i + 3);
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            pos = rest.find("]]>").map_or(text.len(), |i| lt + i + 3);
            continue;
        }
        if rest.starts_with("<?") {
            pos = rest.find("?>").map_or(text.len(), |i| lt + i + 2);
            continue;
        }
        if rest.starts_with("</") {
            let gt = find_tag_end(text, lt)?;
            let close_name = parse_tag_name(text[lt + 2..gt].trim_start());
            if close_name.eq_ignore_ascii_case(tag_name) {
                depth -= 1;
                if depth == 0 {
                    return Some((lt, gt + 1));
                }
            }
            pos = gt + 1;
            continue;
        }
        let gt = find_tag_end(text, lt)?;
        let open_name = parse_tag_name(&text[lt + 1..gt]);
        let self_closing = text[lt..gt].trim_end().ends_with('/');
        if !self_closing && open_name.eq_ignore_ascii_case(tag_name) {
            depth += 1;
        }
        pos = gt + 1;
    }
    None
}

/// Parses direct child elements inside a composite block, ignoring whitespace,
/// XML comments, and processing instructions.
/// Returns `None` if non-whitespace text appears outside child tags or XML is malformed.
fn parse_child_elements(inner: &str) -> Option<Vec<(&str, &str)>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < inner.len() {
        let trimmed = inner[pos..].trim_start();
        pos = inner.len() - trimmed.len();
        if pos >= inner.len() {
            break;
        }
        let rest = &inner[pos..];
        if rest.starts_with("<!--") {
            let end = rest.find("-->")?;
            pos += end + 3;
            continue;
        }
        if rest.starts_with("<?") {
            let end = rest.find("?>")?;
            pos += end + 2;
            continue;
        }
        if !rest.starts_with('<') || rest.starts_with("</") || rest.starts_with("<!") {
            return None;
        }
        let gt = find_tag_end(inner, pos)?;
        let name = parse_tag_name(&inner[pos + 1..gt]);
        if name.is_empty() {
            return None;
        }
        let self_closing = inner[pos..gt].trim_end().ends_with('/');
        if self_closing {
            out.push((name, ""));
            pos = gt + 1;
        } else {
            let (inner_end, close_end) = find_matching_close_tag(inner, gt + 1, name)?;
            out.push((name, &inner[gt + 1..inner_end]));
            pos = close_end;
        }
    }
    Some(out)
}

/// Strips XML comments from a scalar child element body and trims whitespace.
fn clean_scalar(raw: &str) -> String {
    if !raw.contains("<!--") {
        return raw.trim().to_owned();
    }
    let mut s = String::with_capacity(raw.len());
    let mut pos = 0;
    while pos < raw.len() {
        if let Some(rel) = raw[pos..].find("<!--") {
            s.push_str(&raw[pos..pos + rel]);
            let after = pos + rel + 4;
            if let Some(end) = raw[after..].find("-->") {
                pos = after + end + 3;
            } else {
                break;
            }
        } else {
            s.push_str(&raw[pos..]);
            break;
        }
    }
    s.trim().to_owned()
}

#[derive(Clone, Copy)]
enum FlatScalarKind {
    Float,
    I16,
    I32,
}

fn normalize_flat_typed(
    children: &[(&str, &str)],
    tags: &[&str],
    defaults: &[&str],
    kinds: &[FlatScalarKind],
) -> String {
    let mut vals: Vec<Option<String>> = vec![None; tags.len()];
    for &(name, raw) in children {
        let Some(idx) = tags.iter().position(|t| t.eq_ignore_ascii_case(name)) else {
            // Ignore unknown/future child tags rather than aborting normalization.
            continue;
        };
        let norm = match kinds[idx] {
            FlatScalarKind::Float => normalize_float_str(raw, defaults[idx]),
            FlatScalarKind::I16 => normalize_i16_str(raw, defaults[idx]),
            FlatScalarKind::I32 => normalize_i32_str(raw, defaults[idx]),
        };
        vals[idx] = Some(norm);
    }
    let mut out = String::new();
    for (i, &tag) in tags.iter().enumerate() {
        let v = vals[i].as_deref().unwrap_or(defaults[i]);
        out.push('<');
        out.push_str(tag);
        out.push('>');
        out.push_str(v);
        out.push_str("</");
        out.push_str(tag);
        out.push('>');
    }
    out
}

fn normalize_composite_inner(tag: &str, inner: &str) -> Option<String> {
    use FlatScalarKind::{Float, I16, I32};
    const CFRAME_TAGS: [&str; 12] = [
        "X", "Y", "Z", "R00", "R01", "R02", "R10", "R11", "R12", "R20", "R21", "R22",
    ];
    const CFRAME_DEFAULTS: [&str; 12] = [
        "0", "0", "0", "1", "0", "0", "0", "1", "0", "0", "0", "1",
    ];
    const CFRAME_KINDS: [FlatScalarKind; 12] = [Float; 12];
    const VEC3_TAGS: [&str; 3] = ["X", "Y", "Z"];
    const VEC3_DEFAULTS: [&str; 3] = ["0", "0", "0"];
    const VEC3_FLOATS: [FlatScalarKind; 3] = [Float; 3];
    const VEC3_I16S: [FlatScalarKind; 3] = [I16; 3];
    const VEC2_TAGS: [&str; 2] = ["X", "Y"];
    const VEC2_DEFAULTS: [&str; 2] = ["0", "0"];
    const VEC2_FLOATS: [FlatScalarKind; 2] = [Float; 2];
    const VEC2_I16S: [FlatScalarKind; 2] = [I16; 2];

    // Special case for Color3: preserve packed integer <Color3>4294967295</Color3>
    // (while normalizing whitespace/signed values), and normalize child-tag or empty forms.
    if tag == "Color3" && !inner.contains('<') {
        let trimmed = inner.trim();
        if trimmed.is_empty() {
            return Some("<R>0</R><G>0</G><B>0</B>".to_owned());
        }
        return Some(normalize_u32_str(trimmed, "4294967295", true));
    }

    let children = parse_child_elements(inner).unwrap_or_default();

    match tag {
        "CoordinateFrame" | "CFrame" => {
            Some(normalize_flat_typed(&children, &CFRAME_TAGS, &CFRAME_DEFAULTS, &CFRAME_KINDS))
        }
        "OptionalCoordinateFrame" => {
            if children.is_empty() {
                return Some(String::new());
            }
            if let Some(&(_, raw)) = children.iter().find(|&&(n, _)| n.eq_ignore_ascii_case("CFrame")) {
                let inner_children = parse_child_elements(raw).unwrap_or_default();
                let norm = normalize_flat_typed(&inner_children, &CFRAME_TAGS, &CFRAME_DEFAULTS, &CFRAME_KINDS);
                return Some(format!("<CFrame>{norm}</CFrame>"));
            }
            // Bare X/Y/Z/R00..R22 directly inside OptionalCoordinateFrame: wrap in <CFrame>.
            let has_cf_axis = children
                .iter()
                .any(|&(n, _)| CFRAME_TAGS.iter().any(|t| t.eq_ignore_ascii_case(n)));
            if has_cf_axis {
                let norm = normalize_flat_typed(&children, &CFRAME_TAGS, &CFRAME_DEFAULTS, &CFRAME_KINDS);
                Some(format!("<CFrame>{norm}</CFrame>"))
            } else {
                // Unknown or <null/> child inside OptionalCoordinateFrame -> treat as None (empty).
                Some(String::new())
            }
        }
        "Vector3" => Some(normalize_flat_typed(&children, &VEC3_TAGS, &VEC3_DEFAULTS, &VEC3_FLOATS)),
        "Vector3int16" => Some(normalize_flat_typed(&children, &VEC3_TAGS, &VEC3_DEFAULTS, &VEC3_I16S)),
        "Vector2" => Some(normalize_flat_typed(&children, &VEC2_TAGS, &VEC2_DEFAULTS, &VEC2_FLOATS)),
        "Vector2int16" => Some(normalize_flat_typed(&children, &VEC2_TAGS, &VEC2_DEFAULTS, &VEC2_I16S)),
        "UDim" => {
            let mut s_val: Option<String> = None;
            let mut o_val: Option<String> = None;
            for &(name, raw) in &children {
                if name.eq_ignore_ascii_case("S") || name.eq_ignore_ascii_case("Scale") {
                    s_val = Some(normalize_float_str(raw, "0"));
                } else if name.eq_ignore_ascii_case("O") || name.eq_ignore_ascii_case("Offset") {
                    o_val = Some(normalize_i32_str(raw, "0"));
                }
            }
            Some(format!(
                "<S>{}</S><O>{}</O>",
                s_val.as_deref().unwrap_or("0"),
                o_val.as_deref().unwrap_or("0"),
            ))
        }
        "UDim2" => {
            let has_flat = children.iter().any(|&(n, _)| {
                n.eq_ignore_ascii_case("XS")
                    || n.eq_ignore_ascii_case("XO")
                    || n.eq_ignore_ascii_case("YS")
                    || n.eq_ignore_ascii_case("YO")
            });
            if has_flat || children.is_empty() {
                return Some(normalize_flat_typed(
                    &children,
                    &["XS", "XO", "YS", "YO"],
                    &["0", "0", "0", "0"],
                    &[Float, I32, Float, I32],
                ));
            }
            let mut xs: Option<String> = None;
            let mut xo: Option<String> = None;
            let mut ys: Option<String> = None;
            let mut yo: Option<String> = None;
            for &(name, raw) in &children {
                let (s_slot, o_slot) = if name.eq_ignore_ascii_case("X") {
                    (&mut xs, &mut xo)
                } else if name.eq_ignore_ascii_case("Y") {
                    (&mut ys, &mut yo)
                } else {
                    continue;
                };
                for (sub_name, sub_raw) in parse_child_elements(raw).unwrap_or_default() {
                    if sub_name.eq_ignore_ascii_case("Scale") || sub_name.eq_ignore_ascii_case("S") {
                        *s_slot = Some(normalize_float_str(sub_raw, "0"));
                    } else if sub_name.eq_ignore_ascii_case("Offset") || sub_name.eq_ignore_ascii_case("O") {
                        *o_slot = Some(normalize_i32_str(sub_raw, "0"));
                    }
                }
            }
            Some(format!(
                "<XS>{}</XS><XO>{}</XO><YS>{}</YS><YO>{}</YO>",
                xs.as_deref().unwrap_or("0"),
                xo.as_deref().unwrap_or("0"),
                ys.as_deref().unwrap_or("0"),
                yo.as_deref().unwrap_or("0"),
            ))
        }
        "Rect2D" => {
            let mut min_raw: Option<&str> = None;
            let mut max_raw: Option<&str> = None;
            for &(name, raw) in &children {
                if name.eq_ignore_ascii_case("min") {
                    min_raw = Some(raw);
                } else if name.eq_ignore_ascii_case("max") {
                    max_raw = Some(raw);
                }
            }
            let min_norm = match min_raw {
                Some(r) => normalize_flat_typed(
                    &parse_child_elements(r).unwrap_or_default(),
                    &VEC2_TAGS,
                    &VEC2_DEFAULTS,
                    &VEC2_FLOATS,
                ),
                None => "<X>0</X><Y>0</Y>".to_owned(),
            };
            let max_norm = match max_raw {
                Some(r) => normalize_flat_typed(
                    &parse_child_elements(r).unwrap_or_default(),
                    &VEC2_TAGS,
                    &VEC2_DEFAULTS,
                    &VEC2_FLOATS,
                ),
                None => "<X>0</X><Y>0</Y>".to_owned(),
            };
            Some(format!("<min>{min_norm}</min><max>{max_norm}</max>"))
        }
        "Ray" => {
            let mut origin_raw: Option<&str> = None;
            let mut dir_raw: Option<&str> = None;
            for &(name, raw) in &children {
                if name.eq_ignore_ascii_case("origin") {
                    origin_raw = Some(raw);
                } else if name.eq_ignore_ascii_case("direction") {
                    dir_raw = Some(raw);
                }
            }
            let origin_norm = match origin_raw {
                Some(r) => normalize_flat_typed(
                    &parse_child_elements(r).unwrap_or_default(),
                    &VEC3_TAGS,
                    &VEC3_DEFAULTS,
                    &VEC3_FLOATS,
                ),
                None => "<X>0</X><Y>0</Y><Z>0</Z>".to_owned(),
            };
            let dir_norm = match dir_raw {
                Some(r) => normalize_flat_typed(
                    &parse_child_elements(r).unwrap_or_default(),
                    &VEC3_TAGS,
                    &VEC3_DEFAULTS,
                    &VEC3_FLOATS,
                ),
                None => "<X>0</X><Y>0</Y><Z>0</Z>".to_owned(),
            };
            Some(format!("<origin>{origin_norm}</origin><direction>{dir_norm}</direction>"))
        }
        "Color3" => Some(normalize_flat_typed(
            &children,
            &["R", "G", "B"],
            &["0", "0", "0"],
            &[Float; 3],
        )),
        "PhysicalProperties" => {
            if children.is_empty() {
                return Some("<CustomPhysics>false</CustomPhysics>".to_owned());
            }
            let mut custom_physics: Option<bool> = None;
            let mut density: Option<String> = None;
            let mut friction: Option<String> = None;
            let mut elasticity: Option<String> = None;
            let mut friction_weight: Option<String> = None;
            let mut elasticity_weight: Option<String> = None;
            let mut acoustic_absorption: Option<String> = None;
            let mut has_numeric = false;
            let mut has_acoustic = false;

            for &(name, raw) in &children {
                if name.eq_ignore_ascii_case("CustomPhysics") {
                    let s = clean_scalar(raw);
                    if !s.is_empty() {
                        custom_physics = Some(s.eq_ignore_ascii_case("true") || s == "1");
                    }
                } else if name.eq_ignore_ascii_case("Density") {
                    has_numeric = true;
                    density = Some(normalize_float_str(raw, "0.7"));
                } else if name.eq_ignore_ascii_case("Friction") {
                    has_numeric = true;
                    friction = Some(normalize_float_str(raw, "0.3"));
                } else if name.eq_ignore_ascii_case("Elasticity") {
                    has_numeric = true;
                    elasticity = Some(normalize_float_str(raw, "0.5"));
                } else if name.eq_ignore_ascii_case("FrictionWeight") {
                    has_numeric = true;
                    friction_weight = Some(normalize_float_str(raw, "1"));
                } else if name.eq_ignore_ascii_case("ElasticityWeight") {
                    has_numeric = true;
                    elasticity_weight = Some(normalize_float_str(raw, "1"));
                } else if name.eq_ignore_ascii_case("AcousticAbsorption") {
                    has_numeric = true;
                    has_acoustic = true;
                    acoustic_absorption = Some(normalize_float_str(raw, "1"));
                }
                // Unknown/future child tags inside <PhysicalProperties> are intentionally ignored.
            }

            // Explicit CustomPhysics=false ALWAYS strips trailing numeric children (which
            // otherwise cause rbx_xml's `Unexpected XML event StartElement(Friction/Density)`).
            // Omitted CustomPhysics with numeric children promotes to CustomPhysics=true.
            let is_custom = match custom_physics {
                Some(b) => b,
                None => has_numeric,
            };

            if is_custom {
                let mut out = format!(
                    "<CustomPhysics>true</CustomPhysics><Density>{}</Density><Friction>{}</Friction><Elasticity>{}</Elasticity><FrictionWeight>{}</FrictionWeight><ElasticityWeight>{}</ElasticityWeight>",
                    density.as_deref().unwrap_or("0.7"),
                    friction.as_deref().unwrap_or("0.3"),
                    elasticity.as_deref().unwrap_or("0.5"),
                    friction_weight.as_deref().unwrap_or("1"),
                    elasticity_weight.as_deref().unwrap_or("1"),
                );
                if has_acoustic {
                    out.push_str("<AcousticAbsorption>");
                    out.push_str(acoustic_absorption.as_deref().unwrap_or("1"));
                    out.push_str("</AcousticAbsorption>");
                }
                Some(out)
            } else {
                Some("<CustomPhysics>false</CustomPhysics>".to_owned())
            }
        }
        "Font" => {
            if children.is_empty() {
                return Some(String::new());
            }
            let mut family: Option<String> = None;
            let mut weight: Option<String> = None;
            let mut style: Option<String> = None;
            let mut has_cached = false;
            let mut cached_face_id: Option<String> = None;

            for &(name, raw) in &children {
                if name.eq_ignore_ascii_case("Family") {
                    family = Some(normalize_font_content(raw));
                } else if name.eq_ignore_ascii_case("Weight") {
                    weight = Some(normalize_font_weight(raw));
                } else if name.eq_ignore_ascii_case("Style") {
                    let v = clean_scalar(raw);
                    style = Some(if v.eq_ignore_ascii_case("italic") {
                        "Italic".to_owned()
                    } else {
                        "Normal".to_owned()
                    });
                } else if name.eq_ignore_ascii_case("CachedFaceId") {
                    has_cached = true;
                    cached_face_id = Some(normalize_font_content(raw));
                }
                // Unknown/future child tags inside <Font> are intentionally ignored.
            }

            let mut out = format!(
                "<Family>{}</Family><Weight>{}</Weight><Style>{}</Style>",
                family.as_deref().unwrap_or("<null></null>"),
                weight.as_deref().unwrap_or("400"),
                style.as_deref().unwrap_or("Normal"),
            );
            if has_cached {
                out.push_str("<CachedFaceId>");
                out.push_str(cached_face_id.as_deref().unwrap_or("<null></null>"));
                out.push_str("</CachedFaceId>");
            }
            Some(out)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_queries_keep_spatial_marks_through_unrelated_journal_churn() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let changed = Mark::Prop(root, ustr("Size"));
        assert!(matches!(doc.marks_for(Reader::Query), Marks::All));
        let _ = doc.marks_for(Reader::Physics);
        doc.mark_prop(root, ustr("Size"));
        for _ in 0..=mech::JOURNAL_READER_LAG {
            doc.mark_prop(root, ustr("Text"));
        }
        let _ = doc.marks_for(Reader::Physics);
        assert!(matches!(doc.marks_for(Reader::Query), Marks::Some(m) if m == [changed]));
        doc.mark_all();
        assert!(matches!(doc.marks_for(Reader::Query), Marks::All));
    }

    #[test]
    fn stylesheet_marks_survive_general_journal_consumption() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        assert!(matches!(doc.take_style_marks(), Marks::All));
        let _ = doc.marks_for(Reader::Physics);
        let tag = ustr("Tags");
        let interactable = ustr("Interactable");
        doc.mark_prop(root, tag);
        doc.mark_prop(root, interactable);
        let rev = doc.style_revision;
        for _ in 0..=mech::JOURNAL_LIMIT {
            doc.mark_prop(root, ustr("CFrame"));
        }
        let _ = doc.marks_for(Reader::Physics);
        assert_eq!(doc.style_revision, rev);
        assert!(matches!(
            doc.take_style_marks(),
            Marks::Some(m) if m == [Mark::Prop(root, tag), Mark::Prop(root, interactable)]
        ));
        doc.mark_all();
        assert!(matches!(doc.take_style_marks(), Marks::All));
    }

    /// Studio's constructor names, where they aren't the class name.
    #[test]
    fn default_instance_names_are_studios() {
        for (class, name) in [
            ("SpecialMesh", "Mesh"),
            ("BlockMesh", "Mesh"),
            ("StringValue", "Value"),
            ("IntValue", "Value"),
            ("ObjectValue", "Value"),
            ("BindableEvent", "Event"),
            ("BindableFunction", "Function"),
            ("WedgePart", "Wedge"),
            ("TrussPart", "Truss"),
            ("UnionOperation", "Union"),
            ("BloomEffect", "Bloom"),
            ("ColorCorrectionEffect", "ColorCorrection"),
            ("BodyColors", "Body Colors"),
            ("ShirtGraphic", "Shirt Graphic"),
            ("RunService", "RunService"),
            ("Part", "Part"),
            ("MeshPart", "MeshPart"),
            ("Folder", "Folder"),
            ("Decal", "Decal"),
            ("LocalScript", "LocalScript"),
        ] {
            assert_eq!(default_instance_name(class), name, "{class}");
        }
    }

    /// ScreenGui.IgnoreGuiInset is ScreenInsets ≠ CoreUISafeInsets, both ways
    /// (measured in Studio 0.744 on Laser Tag's GameplayGui / ReticleGui).
    #[test]
    fn screen_gui_inset_is_screen_insets() {
        use rbx_dom_weak::types::Enum;
        let mut d = Document::new_place();
        let sg = d.find_child(d.dom.root_ref(), "StarterGui").unwrap();
        let fresh = d.insert(sg, InstanceBuilder::new("ScreenGui"));
        assert_eq!(d.prop(fresh, "ScreenInsets"), Some(Variant::Enum(Enum::from_u32(2))));
        assert_eq!(d.prop(fresh, "IgnoreGuiInset"), Some(Variant::Bool(false)));
        for (si, ignore) in [(0, true), (1, true), (2, false), (3, true)] {
            let g = d.insert(
                sg,
                InstanceBuilder::new("ScreenGui")
                    .with_property("ScreenInsets", Enum::from_u32(si))
                    .with_property("IgnoreGuiInset", !ignore),
            );
            assert_eq!(d.prop(g, "IgnoreGuiInset"), Some(Variant::Bool(ignore)), "ScreenInsets {si}");
        }
        let legacy = d.insert(sg, InstanceBuilder::new("ScreenGui").with_property("IgnoreGuiInset", true));
        assert_eq!(d.prop(legacy, "ScreenInsets"), Some(Variant::Enum(Enum::from_u32(1))));
        d.set_props("t", vec![(legacy, ustr("IgnoreGuiInset"), Variant::Bool(false))], None);
        assert_eq!(d.prop(legacy, "ScreenInsets"), Some(Variant::Enum(Enum::from_u32(2))));
        d.set_props("t", vec![(legacy, ustr("ScreenInsets"), Variant::Enum(Enum::from_u32(0)))], None);
        assert_eq!(d.prop(legacy, "IgnoreGuiInset"), Some(Variant::Bool(true)));
    }

    /// A Toolbox model (a Model with a Part) inserted as one step, as the
    /// Toolbox does: its roots and everything it made.
    fn toolbox_insert(d: &mut Document, label: &str) -> (Vec<Ref>, std::collections::HashSet<Ref>) {
        let ws = d.workspace().unwrap();
        let mut tmp = rbx_dom_weak::WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = tmp.root_ref();
        let m = tmp.insert(root, InstanceBuilder::new("Model").with_name("Dragged"));
        tmp.insert(m, new_part("Inside", 1, glam::Vec3::new(0.0, 5.0, 0.0), glam::Vec3::ONE, [1, 2, 3]));
        let mut bytes = Vec::new();
        rbx_binary::to_writer(&mut bytes, &tmp, &[m]).unwrap();
        let roots = d.paste_groups(vec![(bytes, ws)], label);
        let mut made: std::collections::HashSet<Ref> = roots.iter().copied().collect();
        for r in &roots {
            made.extend(d.dom.descendants_of(*r).map(|i| i.referent()));
        }
        (roots, made)
    }

    /// A plugin's change (applied, then noted for the next waypoint).
    fn script_prop(d: &mut Document, r: Ref, name: &str, v: Variant) {
        let name = ustr(name);
        let old = d.dom.get_by_ref(r).and_then(|i| i.properties.get(&name).cloned());
        d.set_prop_live(r, name, v.clone());
        d.note_script_change(Change::Prop { r, name, old, new: Some(v) });
    }

    fn inside_of(d: &Document, made: &std::collections::HashSet<Ref>) -> Ref {
        *made.iter().find(|r| d.dom.get_by_ref(**r).is_some_and(|i| i.class == "Part")).unwrap()
    }

    /// Dragged back out: the insert is gone with no undo / redo step left,
    /// the step before it untouched; something never inserted isn't taken.
    #[test]
    fn retract_inserted_takes_back_only_the_insert() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let first = d.insert(ws, new_part("Keep", 1, glam::Vec3::ZERO, glam::Vec3::ONE, [1, 2, 3]));
        let before = d.undo_len();
        let (roots, made) = toolbox_insert(&mut d, "After insert asset 5");
        assert!(!d.retract_inserted(&[Ref::none()], &[Ref::none()].into_iter().collect()), "not an insert");
        assert!(d.exists(first) && d.exists(roots[0]));
        assert!(d.retract_inserted(&roots, &made));
        assert!(!d.exists(roots[0]));
        assert!(d.exists(first));
        assert_eq!(d.undo_len(), before);
        assert_eq!(d.can_redo(), None);
        assert!(d.selection.iter().all(|r| !made.contains(r)));
    }

    /// A script edit of something else between the insert and the drag-out
    /// (and the plugin moving the dragged instance): the edit stays pending
    /// and becomes the next waypoint; the dragged instance's changes go.
    #[test]
    fn retract_inserted_keeps_an_independent_script_edit() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let keep = d.insert(ws, new_part("Keep", 1, glam::Vec3::ZERO, glam::Vec3::ONE, [1, 2, 3]));
        let before = d.undo_len();
        let (roots, made) = toolbox_insert(&mut d, "After insert asset 5");
        let inside = inside_of(&d, &made);
        script_prop(&mut d, keep, "Transparency", Variant::Float32(0.5));
        script_prop(&mut d, inside, "Transparency", Variant::Float32(0.25));
        assert!(d.retract_inserted(&roots, &made));
        assert!(!d.exists(roots[0]) && !d.exists(inside));
        assert_eq!(d.prop(keep, "Transparency"), Some(Variant::Float32(0.5)));
        assert_eq!(d.undo_len(), before);
        d.chs_set_waypoint("Plugin edit");
        assert_eq!(d.undo_len(), before + 1);
        assert_eq!(d.can_undo(), Some("Plugin edit"));
        d.undo();
        assert_ne!(d.prop(keep, "Transparency"), Some(Variant::Float32(0.5)));
        assert!(!d.exists(roots[0]), "undo of the edit doesn't bring the insert back");
        d.redo();
        assert_eq!(d.prop(keep, "Transparency"), Some(Variant::Float32(0.5)));
        assert!(!d.exists(roots[0]));
    }

    /// A script edit pending when the card entered (swept into the insert's
    /// step) is pending again after the drag-out: not reverted, not lost.
    #[test]
    fn retract_inserted_returns_earlier_pending_edits() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let keep = d.insert(ws, new_part("Keep", 1, glam::Vec3::ZERO, glam::Vec3::ONE, [1, 2, 3]));
        let before = d.undo_len();
        script_prop(&mut d, keep, "Transparency", Variant::Float32(0.5));
        let (roots, made) = toolbox_insert(&mut d, "After insert asset 5");
        assert!(d.retract_inserted(&roots, &made));
        assert_eq!(d.prop(keep, "Transparency"), Some(Variant::Float32(0.5)));
        assert_eq!(d.undo_len(), before);
        d.chs_set_waypoint("Plugin edit");
        assert_eq!(d.undo_len(), before + 1);
        d.undo();
        assert_ne!(d.prop(keep, "Transparency"), Some(Variant::Float32(0.5)));
        assert!(!d.exists(roots[0]));
    }

    /// An undo step made on top of the insert mid-drag (the person's edit,
    /// a plugin's waypoint) stays and still undoes / redoes; the insert
    /// beneath it goes and never comes back.
    #[test]
    fn retract_inserted_under_another_step() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let keep = d.insert(ws, new_part("Keep", 1, glam::Vec3::ZERO, glam::Vec3::ONE, [1, 2, 3]));
        let before = d.undo_len();
        let (roots, made) = toolbox_insert(&mut d, "After insert asset 5");
        let inside = inside_of(&d, &made);
        d.set_props("Transparency", vec![(keep, ustr("Transparency"), Variant::Float32(0.5))], None);
        script_prop(&mut d, inside, "Reflectance", Variant::Float32(0.9));
        script_prop(&mut d, keep, "Reflectance", Variant::Float32(0.3));
        d.chs_set_waypoint("Plugin step");
        assert_eq!(d.undo_len(), before + 3);
        assert!(d.retract_inserted(&roots, &made));
        assert!(!d.exists(roots[0]));
        assert_eq!(d.undo_len(), before + 2, "only the insert's step goes");
        assert_eq!(d.can_undo(), Some("Plugin step"));
        assert_eq!(d.prop(keep, "Transparency"), Some(Variant::Float32(0.5)));
        d.undo();
        assert_ne!(d.prop(keep, "Reflectance"), Some(Variant::Float32(0.3)));
        d.undo();
        assert_ne!(d.prop(keep, "Transparency"), Some(Variant::Float32(0.5)));
        assert!(!d.exists(roots[0]));
        assert_eq!(d.undo_len(), before);
        d.redo();
        d.redo();
        assert_eq!(d.prop(keep, "Transparency"), Some(Variant::Float32(0.5)));
        assert_eq!(d.prop(keep, "Reflectance"), Some(Variant::Float32(0.3)));
        assert!(!d.exists(roots[0]) && !d.exists(inside));
        assert_eq!(d.can_redo(), None);
    }

    #[test]
    fn commit_pending_script_changes_isolates_manual_delete_and_preserves_redo() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let a = d.insert(ws, new_part("A", 1, glam::Vec3::ZERO, glam::Vec3::ONE, [1, 2, 3]));
        let b = d.insert(ws, new_part("B", 1, glam::Vec3::ZERO, glam::Vec3::ONE, [1, 2, 3]));
        let before = d.undo_len();

        // Simulate a script (e.g. MCP run_luau) mutating A without SetWaypoint.
        script_prop(&mut d, a, "Transparency", Variant::Float32(0.5));
        assert!(d.commit_pending_script_changes("Run Luau (MCP)"));
        assert_eq!(d.undo_len(), before + 1);
        assert_eq!(d.can_undo(), Some("Run Luau (MCP)"));

        // Deleting B next must create its own step without absorbing the script edit.
        assert_eq!(d.remove(&[b]), 1);
        assert!(!d.exists(b));
        assert_eq!(d.can_undo(), Some("Delete"));

        // First undo reverts only the Delete of B; A's scripted edit remains.
        assert_eq!(d.undo().as_deref(), Some("Delete"));
        assert!(d.exists(b));
        assert_eq!(d.prop(a, "Transparency"), Some(Variant::Float32(0.5)));
        assert_eq!(d.can_undo(), Some("Run Luau (MCP)"));
        assert_eq!(d.can_redo(), Some("Delete"));

        // A no-op commit (read-only run_luau) does not clear the redo stack.
        assert!(!d.commit_pending_script_changes("Run Luau (MCP)"));
        assert_eq!(d.can_redo(), Some("Delete"));

        // Second undo cleanly reverts the scripted edit.
        assert_eq!(d.undo().as_deref(), Some("Run Luau (MCP)"));
        assert_ne!(d.prop(a, "Transparency"), Some(Variant::Float32(0.5)));

        // An open CHS recording is left alone.
        let rec = d.chs_begin_recording("CustomRec", None).expect("recording");
        script_prop(&mut d, a, "Transparency", Variant::Float32(0.25));
        assert!(!d.commit_pending_script_changes("Run Luau (MCP)"));
        d.chs_finish_recording(&rec, FinishOp::Commit).expect("commit");
        assert_eq!(d.can_undo(), Some("CustomRec"));
    }

    /// Ctrl+Z mid-drag took the insert to the redo stack: the drag-out
    /// clears it there, so a redo can't put the leaked instance back.
    #[test]
    fn retract_inserted_after_its_undo() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        d.insert(ws, new_part("Keep", 1, glam::Vec3::ZERO, glam::Vec3::ONE, [1, 2, 3]));
        let before = d.undo_len();
        let (roots, made) = toolbox_insert(&mut d, "After insert asset 5");
        d.undo();
        assert!(!d.exists(roots[0]));
        assert!(d.can_redo().is_some());
        assert!(d.retract_inserted(&roots, &made));
        assert_eq!(d.can_redo(), None);
        assert!(d.redo().is_none());
        assert!(!d.exists(roots[0]));
        assert_eq!(d.undo_len(), before);
    }

    /// Something a script moved into the dragged model mid-drag isn't taken
    /// with it: it goes back where it was.
    #[test]
    fn retract_inserted_leaves_a_foreign_child() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let keep = d.insert(ws, new_part("Keep", 1, glam::Vec3::ZERO, glam::Vec3::ONE, [1, 2, 3]));
        let (roots, made) = toolbox_insert(&mut d, "After insert asset 5");
        d.dom.transfer_within(keep, roots[0]);
        d.note_script_change(Change::Parent { r: keep, old: ws, new: roots[0] });
        assert!(d.retract_inserted(&roots, &made));
        assert!(d.exists(keep));
        assert_eq!(d.dom.get_by_ref(keep).unwrap().parent(), ws);
    }

    fn parent_of(d: &Document, r: Ref) -> Option<Ref> {
        d.dom.get_by_ref(r).map(|i| i.parent())
    }

    fn in_place(d: &Document, r: Ref) -> bool {
        d.is_ancestor(d.dom.root_ref(), r)
    }

    /// The finding: a plugin moves an inserted child out of the dragged
    /// model (to Workspace, during DragEnter) and moves a foreign model
    /// (with a part nested in it) into that child. The drag-out takes the
    /// model and the child out of the DataModel; the foreign model survives
    /// back where it was, its part still in it; no undo or redo brings the
    /// model or the child back or puts the foreign model into them, also
    /// while a plugin still holds them (lent back to the DOM parentless, as
    /// plugin_host/edit_sync.rs does); unrelated steps still undo and redo.
    #[test]
    fn retract_inserted_takes_a_moved_out_child() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let keep = d.insert(ws, new_part("Keep", 1, glam::Vec3::ZERO, glam::Vec3::ONE, [1, 2, 3]));
        let home = d.insert(ws, InstanceBuilder::new("Folder").with_name("Home"));
        let foreign = d.insert(home, InstanceBuilder::new("Model").with_name("Foreign"));
        let nested = d.insert(foreign, new_part("Nested", 1, glam::Vec3::ZERO, glam::Vec3::ONE, [1, 2, 3]));
        let before = d.undo_len();
        let (roots, made) = toolbox_insert(&mut d, "After insert asset 5");
        let m = roots[0];
        let child = inside_of(&d, &made);
        // DragEnter: the plugin takes the child out to Workspace, puts the
        // foreign model under it and edits something else: one waypoint.
        d.dom.transfer_within(child, ws);
        d.note_script_change(Change::Parent { r: child, old: m, new: ws });
        d.dom.transfer_within(foreign, child);
        d.note_script_change(Change::Parent { r: foreign, old: home, new: child });
        script_prop(&mut d, keep, "Transparency", Variant::Float32(0.5));
        d.chs_set_waypoint("Plugin drag");
        // the person's unrelated edit on top
        d.set_props("Reflectance", vec![(keep, ustr("Reflectance"), Variant::Float32(0.3))], None);
        assert_eq!(d.undo_len(), before + 3);

        assert!(d.retract_inserted(&roots, &made));
        for r in &made {
            assert!(d.dom.get_by_ref(*r).is_none(), "every inserted instance left the DOM, the moved-out child too");
        }
        assert_eq!(parent_of(&d, foreign), Some(home), "the foreign model goes home");
        assert_eq!(parent_of(&d, nested), Some(foreign), "with its part");
        assert_eq!(d.prop(keep, "Transparency"), Some(Variant::Float32(0.5)));
        assert_eq!(d.prop(keep, "Reflectance"), Some(Variant::Float32(0.3)));
        assert_eq!(d.undo_len(), before + 2, "only the insert's step goes");

        // A plugin still holding them: lent back, parentless.
        assert!(d.unlimbo(m) && d.unlimbo(child));
        let check = |d: &Document, what: &str| {
            assert!(!in_place(d, m) && !in_place(d, child), "{what}: the insert stays out");
            assert!(d.dom.get_by_ref(child).unwrap().children().is_empty(), "{what}: nothing goes into the child");
            assert!(in_place(d, foreign), "{what}: the foreign model stays in the place");
            assert_eq!(parent_of(d, foreign), Some(home), "{what}");
            assert_eq!(parent_of(d, nested), Some(foreign), "{what}");
        };
        check(&d, "after the drag-out");
        assert_eq!(d.can_undo(), Some("Reflectance"));
        d.undo();
        assert_ne!(d.prop(keep, "Reflectance"), Some(Variant::Float32(0.3)));
        check(&d, "undo of the person's edit");
        assert_eq!(d.can_undo(), Some("Plugin drag"));
        d.undo();
        assert_ne!(d.prop(keep, "Transparency"), Some(Variant::Float32(0.5)));
        check(&d, "undo of the plugin's step");
        assert_eq!(d.undo_len(), before);
        d.redo();
        assert_eq!(d.prop(keep, "Transparency"), Some(Variant::Float32(0.5)));
        check(&d, "redo of the plugin's step");
        d.redo();
        assert_eq!(d.prop(keep, "Reflectance"), Some(Variant::Float32(0.3)));
        check(&d, "redo of the person's edit");
        assert_eq!(d.can_redo(), None);
        // (all the way back, the test's own setup steps too)
        let out = |d: &Document, what: &str| {
            assert!(!in_place(d, m) && !in_place(d, child), "{what}: the insert stays out");
            assert!(d.dom.get_by_ref(child).unwrap().children().is_empty(), "{what}");
            assert!(d.dom.get_by_ref(m).unwrap().children().is_empty(), "{what}");
        };
        while d.undo().is_some() {
            out(&d, "undo all");
        }
        while d.redo().is_some() {
            out(&d, "redo all");
        }
        check(&d, "after redo all");
        assert_eq!(d.prop(keep, "Reflectance"), Some(Variant::Float32(0.3)));
    }

    /// The same left pending (no waypoint yet) and nobody holding the
    /// instances: they stay in limbo, and the foreign move through the
    /// child is no move at all.
    #[test]
    fn retract_inserted_takes_a_moved_out_child_pending() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let home = d.insert(ws, InstanceBuilder::new("Folder").with_name("Home"));
        let other = d.insert(ws, InstanceBuilder::new("Folder").with_name("Other"));
        let foreign = d.insert(home, InstanceBuilder::new("Model").with_name("Foreign"));
        let before = d.undo_len();
        let (roots, made) = toolbox_insert(&mut d, "After insert asset 5");
        let child = inside_of(&d, &made);
        d.dom.transfer_within(child, other);
        d.note_script_change(Change::Parent { r: child, old: roots[0], new: other });
        d.dom.transfer_within(foreign, child);
        d.note_script_change(Change::Parent { r: foreign, old: home, new: child });
        assert!(d.retract_inserted(&roots, &made));
        assert!(made.iter().all(|r| d.dom.get_by_ref(*r).is_none()));
        assert_eq!(parent_of(&d, foreign), Some(home));
        d.chs_set_waypoint("Nothing left");
        assert_eq!(d.undo_len(), before, "no step: nothing of it is left to record");
        while d.undo().is_some() {}
        while d.redo().is_some() {}
        assert!(made.iter().all(|r| d.dom.get_by_ref(*r).is_none()));
        assert_eq!(parent_of(&d, foreign), Some(home));
    }

    /// A foreign part moved into the dragged model and on out to B (two
    /// steps): after the drag-out its history reads A to B, so undo and redo
    /// never put it into the removed model, even one a plugin still holds.
    #[test]
    fn retract_inserted_rewrites_foreign_moves_through_it() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let a = d.insert(ws, InstanceBuilder::new("Folder").with_name("A"));
        let b = d.insert(ws, InstanceBuilder::new("Folder").with_name("B"));
        let f = d.insert(a, new_part("Foreign", 1, glam::Vec3::ZERO, glam::Vec3::ONE, [1, 2, 3]));
        let (roots, made) = toolbox_insert(&mut d, "After insert asset 5");
        let m = roots[0];
        d.dom.transfer_within(f, m);
        d.note_script_change(Change::Parent { r: f, old: a, new: m });
        d.chs_set_waypoint("Into the model");
        d.dom.transfer_within(f, b);
        d.note_script_change(Change::Parent { r: f, old: m, new: b });
        d.chs_set_waypoint("Out to B");
        assert!(d.retract_inserted(&roots, &made));
        assert!(d.unlimbo(m), "a plugin still holds the model");
        assert_eq!(parent_of(&d, f), Some(b));
        assert_eq!(d.can_undo(), Some("Out to B"));
        d.undo();
        assert_eq!(parent_of(&d, f), Some(a), "undo: back to A, not into the model");
        assert_ne!(d.can_undo(), Some("Into the model"), "that step moved only into the model: gone");
        d.redo();
        assert_eq!(parent_of(&d, f), Some(b));
        while d.undo().is_some() {
            assert!(!in_place(&d, m) && parent_of(&d, f) != Some(m));
        }
        while d.redo().is_some() {
            assert!(!in_place(&d, m) && parent_of(&d, f) != Some(m));
        }
        assert_eq!(parent_of(&d, f), Some(b));
    }

    /// Entering, leaving, entering again: each drag-out takes back only its
    /// own insert; a final drop stays as one undoable step.
    #[test]
    fn retract_inserted_repeated_reentry() {
        let mut d = Document::new_place();
        let before = d.undo_len();
        for n in 0..3 {
            let (roots, made) = toolbox_insert(&mut d, "After insert asset 5");
            assert_eq!(d.undo_len(), before + 1, "entry {n}");
            assert!(d.retract_inserted(&roots, &made));
            assert!(!d.exists(roots[0]));
            assert_eq!(d.undo_len(), before);
            assert_eq!(d.can_redo(), None);
        }
        let (roots, _) = toolbox_insert(&mut d, "After insert asset 5");
        assert_eq!(d.undo_len(), before + 1);
        d.undo();
        assert!(!d.exists(roots[0]));
        d.redo();
        assert!(d.exists(roots[0]));
    }

    #[test]
    fn undo_redo_insert_delete() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let n0 = d.count_class("BasePart");
        let p = d.insert(
            ws,
            new_part("P", 1, glam::Vec3::ZERO, glam::Vec3::ONE, [1, 2, 3]),
        );
        assert_eq!(d.count_class("BasePart"), n0 + 1);
        d.remove(&[p]);
        assert_eq!(d.count_class("BasePart"), n0);
        d.undo();
        assert!(d.exists(p));
        d.undo();
        assert!(!d.exists(p));
        d.redo();
        assert!(d.exists(p));
        let dup = d.duplicate(&[p]);
        assert_eq!(dup.len(), 1);
        let bytes = d.encode_all(false).unwrap();
        let back = Document::from_place_bytes(&bytes, "t".into()).unwrap();
        assert_eq!(back.count_class("BasePart"), d.count_class("BasePart"));
        let xml = d.encode_all(true).unwrap();
        let back = Document::from_place_bytes(&xml, "t".into()).unwrap();
        assert_eq!(back.count_class("BasePart"), d.count_class("BasePart"));
    }
}

/// ScreenGui.IgnoreGuiInset is ScreenInsets seen as a bool in Studio 0.744
/// (Studio, Laser Tag template): IgnoreGuiInset = ScreenInsets ≠
/// CoreUISafeInsets (2); a new ScreenGui is CoreUISafeInsets. Files save
/// ScreenInsets (older ones only IgnoreGuiInset), so a saved ScreenInsets wins.
fn screen_insets_read(inst: &rbx_dom_weak::Instance, name: &str) -> Variant {
    use rbx_dom_weak::types::Enum;
    let si = match inst.properties.get(&ustr("ScreenInsets")) {
        Some(Variant::Enum(e)) => e.to_u32(),
        Some(Variant::EnumItem(e)) => e.value,
        _ => match inst.properties.get(&ustr("IgnoreGuiInset")) {
            Some(Variant::Bool(true)) => 1,
            _ => 2,
        },
    };
    if name == "IgnoreGuiInset" {
        Variant::Bool(si != 2)
    } else {
        Variant::Enum(Enum::from_u32(si))
    }
}

/// Atomically writes `bytes` to `path` via a sibling temp file + `sync_all()` + `rename()`.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "place".to_string());
    let pid = std::process::id();
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".{file_name}.{pid}.{seq}.tmp"));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {e}", path.display()));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(())
}

/// The other half of a ScreenGui inset write: IgnoreGuiInset true/false sets
/// ScreenInsets DeviceSafeInsets / CoreUISafeInsets, and ScreenInsets sets
/// IgnoreGuiInset (measured in Studio: assignments either way stay in step).
pub fn screen_insets_twin(class: &str, name: &str, value: &Variant) -> Option<(&'static str, Variant)> {
    use rbx_dom_weak::types::Enum;
    if class != "ScreenGui" {
        return None;
    }
    match (name, value) {
        ("IgnoreGuiInset", Variant::Bool(b)) => {
            Some(("ScreenInsets", Variant::Enum(Enum::from_u32(if *b { 1 } else { 2 }))))
        }
        ("ScreenInsets", Variant::Enum(e)) => Some(("IgnoreGuiInset", Variant::Bool(e.to_u32() != 2))),
        ("ScreenInsets", Variant::EnumItem(e)) => Some(("IgnoreGuiInset", Variant::Bool(e.value != 2))),
        _ => None,
    }
}

/// Lighting.ClockTime and TimeOfDay are one value in Studio (the time of day
/// in whole seconds; files and Team Create carry only TimeOfDay): setting
/// either sets the other.
pub fn lighting_time_twin(class: &str, name: &str, value: &Variant) -> Option<(&'static str, Variant)> {
    if class != "Lighting" {
        return None;
    }
    match (name, value) {
        ("ClockTime", Variant::Float32(h)) => Some(("TimeOfDay", Variant::String(crate::mech::format_time_of_day(*h)))),
        ("ClockTime", Variant::Float64(h)) => Some(("TimeOfDay", Variant::String(crate::mech::format_time_of_day(*h as f32)))),
        ("TimeOfDay", Variant::String(s)) => crate::mech::parse_time_of_day(s).map(|h| ("ClockTime", Variant::Float32(crate::mech::clock_time(h)))),
        _ => None,
    }
}


/// In Roblox Studio, enabling `TextScaled` on a `TextLabel`, `TextButton`, or
/// `TextBox` also enables `TextWrapped` so scaled text replicates consistently.
pub fn text_scaled_twin(class: &str, name: &str, value: &Variant) -> Option<(&'static str, Variant)> {
    if matches!(class, "TextLabel" | "TextButton" | "TextBox")
        && name == "TextScaled"
        && matches!(value, Variant::Bool(true))
    {
        Some(("TextWrapped", Variant::Bool(true)))
    } else {
        None
    }
}

/// The Content twin newer files keep a legacy asset-id property in
/// (MeshId → MeshContent …). Roblox treats the pair as one property: setting
/// either changes both.
pub fn content_twin(name: &str) -> Option<&'static str> {
    Some(match name {
        "MeshId" => "MeshContent",
        "TextureID" | "TextureId" | "Texture" => "TextureContent",
        "ShirtTemplate" => "ShirtTemplateContent",
        "PantsTemplate" => "PantsTemplateContent",
        "Graphic" => "GraphicContent",
        "Image" => "ImageContent",
        "HoverImage" => "HoverImageContent",
        "PressedImage" => "PressedImageContent",
        "TopImage" => "TopImageContent",
        "MidImage" => "MidImageContent",
        "BottomImage" => "BottomImageContent",
        "ColorMap" => "ColorMapContent",
        "NormalMap" => "NormalMapContent",
        "MetalnessMap" => "MetalnessMapContent",
        "RoughnessMap" => "RoughnessMapContent",
        "SoundId" => "AudioContent",
        // AudioPlayer (the only class with Asset): files keep AudioContent,
        // scripts read Asset ("rbxassetid://…" in Studio, not "").
        "Asset" => "AudioContent",
        "AnimationId" => "AnimationContent",
        // Sky (2026-11-05: Place B saves only these; rustudio
        // drew the default sky instead of its own).
        "SkyboxBk" => "SkyboxBackContent",
        "SkyboxDn" => "SkyboxDownContent",
        "SkyboxFt" => "SkyboxFrontContent",
        "SkyboxLf" => "SkyboxLeftContent",
        "SkyboxRt" => "SkyboxRightContent",
        "SkyboxUp" => "SkyboxUpContent",
        "SunTextureId" => "SunTextureContent",
        "MoonTextureId" => "MoonTextureContent",
        "Video" => "VideoContent",
        "CursorIcon" => "CursorIconContent",
        "ActivatedCursorIcon" => "ActivatedCursorIconContent",
        _ => return None,
    })
}

/// The legacy names whose Content twin is `twin` (TextureContent → Texture,
/// TextureID, TextureId).
pub fn content_legacy_names(twin: &str) -> Vec<&'static str> {
    const LEGACY: [&str; 31] = [
        "MeshId", "TextureID", "TextureId", "Texture", "ShirtTemplate", "PantsTemplate", "Graphic",
        "Image", "HoverImage", "PressedImage", "TopImage", "MidImage", "BottomImage",
        "ColorMap", "NormalMap", "MetalnessMap", "RoughnessMap", "SoundId", "Asset", "AnimationId",
        "SkyboxBk", "SkyboxDn", "SkyboxFt", "SkyboxLf", "SkyboxRt", "SkyboxUp", "SunTextureId",
        "MoonTextureId", "Video", "CursorIcon", "ActivatedCursorIcon",
    ];
    LEGACY.into_iter().filter(|l| content_twin(l) == Some(twin)).collect()
}

/// True if `class` (or any superclass) has a property named `name` in either
/// `rbx_reflection_database` or Studio's `api-dump.json`.
pub fn has_prop(class: &str, name: &str) -> bool {
    let db = db();
    if let Some(desc) = db.classes.get(class) {
        if db.superclasses_iter(desc).any(|c| c.properties.contains_key(name)) {
            return true;
        }
    }
    if let Some(api) = crate::api::get() {
        if let Some((_, m)) = api.lookup(class, name) {
            return m.kind == crate::api::Kind::Property;
        }
    }
    false
}

/// The instances of some classes, kept current from a document's change
/// journal instead of walking the whole DataModel: a full scan only the first
/// time (or when the reader fell behind), then just the subtrees that were
/// added, moved or removed. Full scans list in DOM order; later finds are
/// appended.
pub struct ClassIndex {
    reader: Reader,
    doc_id: u64,
    list: Vec<Ref>,
    set: std::collections::HashSet<Ref>,
}

impl ClassIndex {
    pub fn new(reader: Reader) -> Self {
        ClassIndex { reader, doc_id: 0, list: Vec::new(), set: Default::default() }
    }

    pub fn list(&self) -> &[Ref] {
        &self.list
    }

    /// Brings the index up to date with `d`; `want` picks classes. Returns
    /// whether the membership changed.
    pub fn update(&mut self, d: &mut Document, want: impl Fn(&str) -> bool) -> bool {
        let marks = d.marks_for(self.reader);
        let marks = match marks {
            Marks::Some(m) if self.doc_id == d.id => m,
            _ => {
                let list: Vec<Ref> = d
                    .dom
                    .descendants()
                    .filter(|i| want(i.class.as_str()))
                    .map(|i| i.referent())
                    .collect();
                let changed = list != self.list || self.doc_id != d.id;
                self.doc_id = d.id;
                self.set = list.iter().copied().collect();
                self.list = list;
                return changed;
            }
        };
        let mut changed = false;
        let mut removed = false;
        let mut tree = false;
        for m in marks {
            let Mark::Tree(t) = m else { continue };
            tree = true;
            if d.dom.get_by_ref(t).is_none() {
                // Limbo and freed instances are pruned from the live list below.
                continue;
            }
            for instance in d.dom.descendants_of(t) {
                let r = instance.referent();
                if want(instance.class.as_str()) {
                    if self.set.insert(r) {
                        self.list.push(r);
                        changed = true;
                    }
                } else if self.set.remove(&r) {
                    removed = true;
                }
            }
        }
        // Instances freed outright (no longer in the DOM or in limbo) don't
        // come back through `subtree`: drop whatever has left the DOM.
        if removed || tree {
            let before = self.list.len();
            self.list.retain(|r| self.set.contains(r) && d.dom.get_by_ref(*r).is_some());
            if removed || self.list.len() != before {
                self.set = self.list.iter().copied().collect();
                changed = true;
            }
        }
        changed
    }
}


#[cfg(test)]
mod surface_default_tests {
    use rbx_dom_weak::{types::Variant, InstanceBuilder};

    #[test]
    fn new_parts_have_studios_constructor_surfaces() {
        let mut d = super::Document::empty();
        let root = d.dom.root_ref();
        let e = |v| Some(Variant::Enum(rbx_dom_weak::types::Enum::from_u32(v)));
        // Instance.new in Studio (measured in Studio):
        // Part a Studs top and an Inlet bottom, WedgePart an Inlet bottom,
        // the rest smooth.
        for (class, top, bottom) in [("Part", 3, 4), ("SpawnLocation", 3, 4), ("WedgePart", 0, 4), ("CornerWedgePart", 0, 0), ("MeshPart", 0, 0)] {
            let r = d.dom.insert(root, InstanceBuilder::new(class));
            assert_eq!(d.prop(r, "TopSurface"), e(top), "{class}.TopSurface");
            assert_eq!(d.prop(r, "BottomSurface"), e(bottom), "{class}.BottomSurface");
            assert_eq!(d.prop(r, "FrontSurface"), e(0), "{class}.FrontSurface");
        }
        // Insert Part's are smooth.
        let r = d.dom.insert(root, super::new_part("Part", 1, glam::Vec3::ZERO, glam::Vec3::ONE, [1, 2, 3]));
        assert_eq!(d.prop(r, "TopSurface"), e(0));
        assert_eq!(d.prop(r, "BottomSurface"), e(0));
        // A saved Studs surface still shows.
        let r = d.dom.insert(root, InstanceBuilder::new("Part").with_property("TopSurface", Variant::Enum(rbx_dom_weak::types::Enum::from_u32(3))));
        assert_eq!(d.prop(r, "TopSurface"), Some(Variant::Enum(rbx_dom_weak::types::Enum::from_u32(3))));
    }
}

#[cfg(test)]
mod lighting_time_tests {
    use super::*;

    #[test]
    fn clock_time_and_time_of_day_stay_one_value() {
        let mut d = Document::empty();
        d.ensure_services();
        let l = d.find_child(d.dom.root_ref(), "Lighting").unwrap();
        d.set_props("t", vec![(l, ustr("ClockTime"), Variant::Float32(20.3))], None);
        assert_eq!(d.prop(l, "TimeOfDay"), Some(Variant::String("20:18:00".into())));
        d.set_props("t", vec![(l, ustr("TimeOfDay"), Variant::String("02:48:00".into()))], None);
        assert_eq!(d.prop(l, "ClockTime"), Some(Variant::Float32(2.8)));
        // Clamped and cut to whole seconds, as Studio stores it.
        d.set_props("t", vec![(l, ustr("ClockTime"), Variant::Float32(30.0))], None);
        assert_eq!(d.prop(l, "TimeOfDay"), Some(Variant::String("24:00:00".into())));
        assert_eq!(lighting_time_twin("Part", "ClockTime", &Variant::Float32(1.0)), None);
        assert_eq!(crate::mech::parse_time_of_day("07:45:30"), Some(7.0 + 45.0 / 60.0 + 30.0 / 3600.0));
    }
}

#[cfg(test)]
mod roblox_xml_normalization_tests {
    use super::*;
    use rbx_dom_weak::types::{
        Axes, Color3, ColorSequence, ColorSequenceKeypoint, Content, ContentId,
        CustomPhysicalProperties, Faces, Font, FontStyle, FontWeight, Matrix3, NumberRange,
        NumberSequence, NumberSequenceKeypoint, PhysicalProperties, Ray, Rect,
        SecurityCapabilities, UDim, UDim2, UniqueId, Vector2, Vector2int16, Vector3int16,
    };

    fn first_child(dom: &WeakDom) -> &rbx_dom_weak::Instance {
        let root = dom.root();
        dom.get_by_ref(root.children()[0]).unwrap()
    }

    #[test]
    fn fixes_unescaped_ampersands_and_html_entities_in_text_and_attrs() {
        let xml = r#"<roblox version="4">
            <Item class="Part" referent="RBX0">
                <Properties>
                    <string name="Name">Guns & Ammo &nbsp; &copy; &unknown; ?a=1&b=2</string>
                </Properties>
            </Item>
        </roblox>"#;
        let dom = Document::decode(xml.as_bytes()).expect("should recover unescaped & and HTML entities");
        let part_ref = dom.root().children()[0];
        let part = dom.get_by_ref(part_ref).unwrap();
        assert_eq!(part.name, "Guns & Ammo \u{00A0} \u{00A9} &unknown; ?a=1&b=2");
    }

    #[test]
    fn strips_illegal_control_chars_and_invalid_numeric_entities() {
        let xml = "<roblox version=\"4\">\
            <Item class=\"Script\" referent=\"RBX0\">\
                <Properties>\
                    <string name=\"Name\">Test&#0;&#x1;&#11;Part\x00\x0B</string>\
                    <ProtectedString name=\"Source\"><![CDATA[local a = 1\x00\x08\nprint(a)]]></ProtectedString>\
                </Properties>\
            </Item>\
        </roblox>";
        let dom = Document::decode(xml.as_bytes()).expect("should strip illegal control chars & &#0;");
        let r = dom.root().children()[0];
        let inst = dom.get_by_ref(r).unwrap();
        assert_eq!(inst.name, "TestPart");
    }

    #[test]
    fn fixes_unescaped_less_than_in_non_cdata_script_and_non_utf8_and_comments() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(
            b"<roblox version=\"4\"><!-- bad -- comment --><Item class=\"Script\" referent=\"RBX0\"><Properties>\
            <string name=\"Name\">Raw",
        );
        bytes.push(0xFF);
        bytes.extend_from_slice(
            b"</string><ProtectedString name=\"Source\">if a < b && c > d then print(\"ok\") end</ProtectedString>\
            </Properties></Item></roblox>trailing junk",
        );
        let dom = Document::decode(&bytes).expect("should recover non-UTF-8, raw <, &&, bad comment, trailing junk");
        let r = dom.root().children()[0];
        let inst = dom.get_by_ref(r).unwrap();
        assert!(inst.name.starts_with("Raw"));
        match inst.properties.get(&rbx_dom_weak::ustr("Source")) {
            Some(Variant::String(src)) => assert_eq!(src, "if a < b && c > d then print(\"ok\") end"),
            other => panic!("expected Source string, got {other:?}"),
        }
    }

    #[test]
    fn sparse_vector3_omitting_x_decodes_without_start_element_y_error() {
        // Exact reproduction of rbx_xml 3.0.1 StartElement(Y) failure on sparse <Vector3>.
        let xml = r#"<roblox version="4">
            <Item class="AlignPosition" referent="RBX0">
                <Properties>
                    <string name="Name">TestAttachment</string>
                    <Vector3 name="Position"><Y>10</Y><Z>-5</Z></Vector3>
                </Properties>
            </Item>
        </roblox>"#;
        let dom = Document::decode(xml.as_bytes()).expect("sparse Vector3 should decode");
        let inst = first_child(&dom);
        assert_eq!(
            inst.properties.get(&ustr("Position")),
            Some(&Variant::Vector3(Vector3::new(0.0, 10.0, -5.0)))
        );
    }

    #[test]
    fn reordered_vector3_and_sparse_vector2_and_vector3int16() {
        let xml = r#"<roblox version="4">
            <Item class="AlignPosition" referent="RBX0">
                <Properties>
                    <Vector3 name="Position"><Y>2</Y><Z>3</Z><X>1</X></Vector3>
                </Properties>
            </Item>
            <Item class="Frame" referent="RBX1">
                <Properties>
                    <Vector2 name="AnchorPoint"><Y>0.5</Y></Vector2>
                </Properties>
            </Item>
            <Item class="TerrainRegion" referent="RBX2">
                <Properties>
                    <Vector3int16 name="ExtentsMax"><Z>-7</Z><X/></Vector3int16>
                </Properties>
            </Item>
        </roblox>"#;
        let dom = Document::decode(xml.as_bytes()).expect("reordered/sparse vectors should decode");
        let children = dom.root().children();
        let att = dom.get_by_ref(children[0]).unwrap();
        let frame = dom.get_by_ref(children[1]).unwrap();
        let grid = dom.get_by_ref(children[2]).unwrap();
        assert_eq!(
            att.properties.get(&ustr("Position")),
            Some(&Variant::Vector3(Vector3::new(1.0, 2.0, 3.0)))
        );
        assert_eq!(
            frame.properties.get(&ustr("AnchorPoint")),
            Some(&Variant::Vector2(Vector2::new(0.0, 0.5)))
        );
        assert_eq!(
            grid.properties.get(&ustr("ExtentsMax")),
            Some(&Variant::Vector3int16(Vector3int16::new(0, 0, -7)))
        );
    }

    #[test]
    fn nested_rect2d_and_ray_with_reordered_and_sparse_children() {
        let xml = r#"<roblox version="4">
            <Item class="ImageLabel" referent="RBX0">
                <Properties>
                    <Rect2D name="SliceCenter">
                        <max><Y>200</Y><X>100</X></max>
                        <min><Y>12.5</Y></min>
                    </Rect2D>
                </Properties>
            </Item>
            <Item class="RayValue" referent="RBX1">
                <Properties>
                    <Ray name="Value">
                        <direction><Z>-1</Z></direction>
                        <origin><Y>5</Y><X>2</X></origin>
                    </Ray>
                </Properties>
            </Item>
        </roblox>"#;
        let dom = Document::decode(xml.as_bytes()).expect("nested Rect2D and Ray should decode");
        let children = dom.root().children();
        let img = dom.get_by_ref(children[0]).unwrap();
        let ray_val = dom.get_by_ref(children[1]).unwrap();
        assert_eq!(
            img.properties.get(&ustr("SliceCenter")),
            Some(&Variant::Rect(Rect {
                min: Vector2::new(0.0, 12.5),
                max: Vector2::new(100.0, 200.0),
            }))
        );
        assert_eq!(
            ray_val.properties.get(&ustr("Value")),
            Some(&Variant::Ray(Ray {
                origin: Vector3::new(2.0, 5.0, 0.0),
                direction: Vector3::new(0.0, 0.0, -1.0),
            }))
        );
    }

    #[test]
    fn udim2_and_color3_both_child_tag_and_packed_integer_forms() {
        let xml = r#"<roblox version="4">
            <Item class="Frame" referent="RBX0">
                <Properties>
                    <UDim2 name="Size"><YO>48</YO><XS>0.5</XS></UDim2>
                    <Color3 name="BackgroundColor3"><B>0.75</B><R>0.25</R></Color3>
                    <Color3 name="BorderColor3">4294967295</Color3>
                </Properties>
            </Item>
        </roblox>"#;
        let dom = Document::decode(xml.as_bytes()).expect("UDim2 and both Color3 forms should decode");
        let frame = first_child(&dom);
        assert_eq!(
            frame.properties.get(&ustr("Size")),
            Some(&Variant::UDim2(UDim2::new(UDim::new(0.5, 0), UDim::new(0.0, 48))))
        );
        assert_eq!(
            frame.properties.get(&ustr("BackgroundColor3")),
            Some(&Variant::Color3(Color3::new(0.25, 0.0, 0.75)))
        );
        assert_eq!(
            frame.properties.get(&ustr("BorderColor3")),
            Some(&Variant::Color3(Color3::new(1.0, 1.0, 1.0)))
        );
    }

    #[test]
    fn coordinate_frame_with_child_attributes_comments_and_optional_cframe() {
        let xml = r#"<roblox version="4">
            <Item class="Part" referent="RBX0">
                <Properties>
                    <CoordinateFrame name="CFrame">
                        <!-- sparse + reordered + child attrs -->
                        <Y type="float">25</Y>
                        <R00 attr="diag">1</R00>
                        <X/>
                        <Z unit="studs">-3</Z>
                    </CoordinateFrame>
                </Properties>
            </Item>
            <Item class="Model" referent="RBX1">
                <Properties>
                    <OptionalCoordinateFrame name="WorldPivotData">
                        <Y>4</Y>
                        <Z>8</Z>
                    </OptionalCoordinateFrame>
                </Properties>
            </Item>
        </roblox>"#;
        let dom = Document::decode(xml.as_bytes()).expect("CoordinateFrame & OptionalCoordinateFrame should decode");
        let children = dom.root().children();
        let part = dom.get_by_ref(children[0]).unwrap();
        let model = dom.get_by_ref(children[1]).unwrap();
        assert_eq!(
            part.properties.get(&ustr("CFrame")),
            Some(&Variant::CFrame(CFrame::new(
                Vector3::new(0.0, 25.0, -3.0),
                Matrix3::identity(),
            )))
        );
        assert_eq!(
            model.properties.get(&ustr("WorldPivotData")),
            Some(&Variant::OptionalCFrame(Some(CFrame::new(
                Vector3::new(0.0, 4.0, 8.0),
                Matrix3::identity(),
            ))))
        );
    }

    #[test]
    fn physical_properties_and_font_reordered_and_sparse() {
        let xml = r#"<roblox version="4">
            <Item class="Part" referent="RBX0">
                <Properties>
                    <PhysicalProperties name="CustomPhysicalProperties">
                        <AcousticAbsorption>2.5</AcousticAbsorption>
                        <Elasticity>0.2</Elasticity>
                        <CustomPhysics>true</CustomPhysics>
                        <Density>1.5</Density>
                    </PhysicalProperties>
                </Properties>
            </Item>
            <Item class="TextLabel" referent="RBX1">
                <Properties>
                    <Font name="FontFace">
                        <Style>Italic</Style>
                        <CachedFaceId><url>rbxasset://fonts/SourceSansPro-Italic.ttf</url></CachedFaceId>
                        <Family><url>rbxasset://fonts/families/SourceSansPro.json</url></Family>
                        <Weight>700</Weight>
                    </Font>
                </Properties>
            </Item>
        </roblox>"#;
        let dom = Document::decode(xml.as_bytes()).expect("PhysicalProperties & Font should decode");
        let children = dom.root().children();
        let part = dom.get_by_ref(children[0]).unwrap();
        let lbl = dom.get_by_ref(children[1]).unwrap();
        assert_eq!(
            part.properties.get(&ustr("CustomPhysicalProperties")),
            Some(&Variant::PhysicalProperties(PhysicalProperties::Custom(
                CustomPhysicalProperties::new(1.5, 0.3, 0.2, 1.0, 1.0, 2.5)
            )))
        );
        assert_eq!(
            lbl.properties.get(&ustr("FontFace")),
            Some(&Variant::Font(Font {
                family: "rbxasset://fonts/families/SourceSansPro.json".to_owned(),
                weight: FontWeight::Bold,
                style: FontStyle::Italic,
                cached_face_id: Some("rbxasset://fonts/SourceSansPro-Italic.ttf".to_owned()),
            }))
        );
    }

    #[test]
    fn protected_string_cdata_preserved_untouched_alongside_sparse_vector3() {
        let script_source = r#"local xml = [[<Vector3 name="Fake"><Y>999</Y></Vector3>]]
local cf = "<CoordinateFrame><Z>42</Z></CoordinateFrame>"
-- </ProtectedString> fake closing tag inside CDATA
return xml, cf"#;
        let xml = format!(
            r#"<roblox version="4">
                <Item class="Script" referent="RBX0">
                    <Properties>
                        <string name="Name">MyScript</string>
                        <ProtectedString name="Source"><![CDATA[{script_source}]]></ProtectedString>
                    </Properties>
                </Item>
                <Item class="AlignPosition" referent="RBX1">
                    <Properties>
                        <Vector3 name="Position"><Y>10</Y><Z>-5</Z></Vector3>
                    </Properties>
                </Item>
            </roblox>"#
        );
        let dom = Document::decode(xml.as_bytes()).expect("ProtectedString CDATA + sparse Vector3 should decode");
        let root_children = dom.root().children();
        let script_inst = dom.get_by_ref(root_children[0]).unwrap();
        let att_inst = dom.get_by_ref(root_children[1]).unwrap();
        assert_eq!(
            script_inst.properties.get(&ustr("Source")),
            Some(&Variant::String(script_source.to_owned()))
        );
        assert_eq!(
            att_inst.properties.get(&ustr("Position")),
            Some(&Variant::Vector3(Vector3::new(0.0, 10.0, -5.0)))
        );
    }

    #[test]
    fn physical_properties_all_strict_variants_including_start_element_friction() {
        let xml = r#"<roblox xmlns:xmime="http://www.w3.org/2005/05/xmlmime" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" version="4">
            <Item class="Part" referent="RBX0">
                <Properties>
                    <PhysicalProperties name="CustomPhysicalProperties">
                        <CustomPhysics>false</CustomPhysics>
                        <Friction>0.3</Friction>
                        <Density>0.7</Density>
                    </PhysicalProperties>
                </Properties>
            </Item>
            <Item class="Part" referent="RBX1">
                <Properties>
                    <PhysicalProperties name="CustomPhysicalProperties">
                        <CustomPhysics>true</CustomPhysics>
                        <Friction>0.8</Friction>
                        <Elasticity>0.4</Elasticity>
                    </PhysicalProperties>
                </Properties>
            </Item>
            <Item class="Part" referent="RBX2">
                <Properties>
                    <PhysicalProperties name="CustomPhysicalProperties">
                        <Friction>0.9</Friction>
                        <Density>2.0</Density>
                        <FuturePhysicsFlag>42</FuturePhysicsFlag>
                    </PhysicalProperties>
                </Properties>
            </Item>
            <Item class="Part" referent="RBX3">
                <Properties>
                    <PhysicalProperties name="CustomPhysicalProperties"/>
                </Properties>
            </Item>
            <Item class="Part" referent="RBX4">
                <Properties>
                    <PhysicalProperties name="CustomPhysicalProperties"></PhysicalProperties>
                </Properties>
            </Item>
        </roblox>"#;
        let dom = Document::decode_xml(xml.as_bytes())
            .expect("all PhysicalProperties variants should decode");
        let kids = dom.root().children();
        let p0 = dom.get_by_ref(kids[0]).unwrap();
        let p1 = dom.get_by_ref(kids[1]).unwrap();
        let p2 = dom.get_by_ref(kids[2]).unwrap();
        let p3 = dom.get_by_ref(kids[3]).unwrap();
        let p4 = dom.get_by_ref(kids[4]).unwrap();
        assert_eq!(
            p0.properties.get(&ustr("CustomPhysicalProperties")),
            Some(&Variant::PhysicalProperties(PhysicalProperties::Default))
        );
        assert_eq!(
            p1.properties.get(&ustr("CustomPhysicalProperties")),
            Some(&Variant::PhysicalProperties(PhysicalProperties::Custom(
                CustomPhysicalProperties::new(0.7, 0.8, 0.4, 1.0, 1.0, 1.0)
            )))
        );
        assert_eq!(
            p2.properties.get(&ustr("CustomPhysicalProperties")),
            Some(&Variant::PhysicalProperties(PhysicalProperties::Custom(
                CustomPhysicalProperties::new(2.0, 0.9, 0.5, 1.0, 1.0, 1.0)
            )))
        );
        assert_eq!(
            p3.properties.get(&ustr("CustomPhysicalProperties")),
            Some(&Variant::PhysicalProperties(PhysicalProperties::Default))
        );
        assert_eq!(
            p4.properties.get(&ustr("CustomPhysicalProperties")),
            Some(&Variant::PhysicalProperties(PhysicalProperties::Default))
        );
    }

    #[test]
    fn content_content_id_and_font_uri_object_empty_and_named_weight() {
        let xml = r#"<roblox version="4">
            <Item class="MeshPart" referent="RBX0">
                <Properties>
                    <Content name="MeshContent"><object>RBX99</object></Content>
                    <Content name="TextureContent"/>
                </Properties>
            </Item>
            <Item class="ModuleScript" referent="RBX1">
                <Properties>
                    <ContentId name="LinkedSource"><uri>rbxassetid://12345</uri></ContentId>
                </Properties>
            </Item>
            <Item class="Script" referent="RBX2">
                <Properties>
                    <ContentId name="LinkedSource">rbxassetid://67890</ContentId>
                </Properties>
            </Item>
            <Item class="TextLabel" referent="RBX3">
                <Properties>
                    <Font name="FontFace">
                        <Family><uri>rbxasset://fonts/families/GothamSSm.json</uri></Family>
                        <Weight>SemiBold</Weight>
                        <Style>italic</Style>
                        <CachedFaceId><uri>rbxasset://fonts/GothamSSm-SemiBoldItalic.otf</uri></CachedFaceId>
                        <UnknownFontTag>ignored</UnknownFontTag>
                    </Font>
                </Properties>
            </Item>
        </roblox>"#;
        let dom = Document::decode_xml(xml.as_bytes())
            .expect("Content, ContentId, and Font edge cases should decode");
        let kids = dom.root().children();
        let mp = dom.get_by_ref(kids[0]).unwrap();
        let ms = dom.get_by_ref(kids[1]).unwrap();
        let sc = dom.get_by_ref(kids[2]).unwrap();
        let lbl = dom.get_by_ref(kids[3]).unwrap();
        assert_eq!(
            mp.properties.get(&ustr("MeshContent")),
            Some(&Variant::Content(Content::none()))
        );
        assert_eq!(
            mp.properties.get(&ustr("TextureContent")),
            Some(&Variant::Content(Content::none()))
        );
        assert_eq!(
            ms.properties.get(&ustr("LinkedSource")),
            Some(&Variant::ContentId(ContentId::from("rbxassetid://12345".to_owned())))
        );
        assert_eq!(
            sc.properties.get(&ustr("LinkedSource")),
            Some(&Variant::ContentId(ContentId::from("rbxassetid://67890".to_owned())))
        );
        assert_eq!(
            lbl.properties.get(&ustr("FontFace")),
            Some(&Variant::Font(Font {
                family: "rbxasset://fonts/families/GothamSSm.json".to_owned(),
                weight: FontWeight::SemiBold,
                style: FontStyle::Italic,
                cached_face_id: Some("rbxasset://fonts/GothamSSm-SemiBoldItalic.otf".to_owned()),
            }))
        );
    }

    #[test]
    fn primitive_scalars_sequences_bitflags_unique_id_and_self_closing_composites() {
        let xml = r#"<roblox version="4">
            <Item class="Part" referent="RBX0">
                <Properties>
                    <bool name="Anchored">True</bool>
                    <bool name="CanCollide"/>
                    <float name="Transparency"> 0.25f </float>
                    <token name="Material"> 256 </token>
                    <Color3uint8 name="Color3uint8">-1</Color3uint8>
                    <SecurityCapabilities name="Capabilities"> 0 </SecurityCapabilities>
                    <UniqueId name="UniqueId">ffffffffffffffff0000000100000002</UniqueId>
                    <Vector3 name="Size"/>
                    <CoordinateFrame name="CFrame"/>
                </Properties>
            </Item>
            <Item class="ParticleEmitter" referent="RBX1">
                <Properties>
                    <NumberRange name="Lifetime">
                        2.5
                    </NumberRange>
                    <NumberSequence name="Size">
                        0 1.5 0
                    </NumberSequence>
                    <ColorSequence name="Color">
                        0 1 0.5 0 0
                    </ColorSequence>
                </Properties>
            </Item>
            <Item class="ArcHandles" referent="RBX2">
                <Properties>
                    <Axes name="Axes"><axes>255</axes></Axes>
                </Properties>
            </Item>
            <Item class="Handles" referent="RBX3">
                <Properties>
                    <Faces name="Faces">127</Faces>
                </Properties>
            </Item>
            <Item class="Model" referent="RBX4">
                <Properties>
                    <OptionalCoordinateFrame name="WorldPivotData"><null/></OptionalCoordinateFrame>
                    <Vector2int16 name="GridSize"/>
                </Properties>
            </Item>
        </roblox>"#;
        let dom = Document::decode_xml(xml.as_bytes())
            .expect("scalars, sequences, bitflags, UniqueId, self-closing composites should decode");
        let kids = dom.root().children();
        let part = dom.get_by_ref(kids[0]).unwrap();
        let pe = dom.get_by_ref(kids[1]).unwrap();
        let arc_handles = dom.get_by_ref(kids[2]).unwrap();
        let handles = dom.get_by_ref(kids[3]).unwrap();
        let model = dom.get_by_ref(kids[4]).unwrap();

        assert_eq!(part.properties.get(&ustr("Anchored")), Some(&Variant::Bool(true)));
        assert_eq!(part.properties.get(&ustr("CanCollide")), Some(&Variant::Bool(false)));
        assert_eq!(part.properties.get(&ustr("Transparency")), Some(&Variant::Float32(0.25)));
        assert_eq!(part.properties.get(&ustr("Color")), Some(&Variant::Color3uint8(Color3uint8::new(255, 255, 255))));
        assert_eq!(
            part.properties.get(&ustr("Capabilities")),
            Some(&Variant::SecurityCapabilities(SecurityCapabilities::from_bits(0)))
        );
        assert!(matches!(part.properties.get(&ustr("UniqueId")), Some(Variant::UniqueId(_))));
        assert_eq!(part.properties.get(&ustr("Size")), Some(&Variant::Vector3(Vector3::new(0.0, 0.0, 0.0))));
        assert_eq!(part.properties.get(&ustr("CFrame")), Some(&Variant::CFrame(CFrame::identity())));

        assert_eq!(
            pe.properties.get(&ustr("Lifetime")),
            Some(&Variant::NumberRange(NumberRange { min: 2.5, max: 2.5 }))
        );
        assert_eq!(
            pe.properties.get(&ustr("Size")),
            Some(&Variant::NumberSequence(NumberSequence {
                keypoints: vec![
                    NumberSequenceKeypoint { time: 0.0, value: 1.5, envelope: 0.0 },
                    NumberSequenceKeypoint { time: 1.0, value: 1.5, envelope: 0.0 },
                ],
            }))
        );
        assert_eq!(
            pe.properties.get(&ustr("Color")),
            Some(&Variant::ColorSequence(ColorSequence {
                keypoints: vec![
                    ColorSequenceKeypoint { time: 0.0, color: Color3::new(1.0, 0.5, 0.0) },
                    ColorSequenceKeypoint { time: 1.0, color: Color3::new(1.0, 0.5, 0.0) },
                ],
            }))
        );

        assert_eq!(arc_handles.properties.get(&ustr("Axes")), Some(&Variant::Axes(Axes::all())));
        assert_eq!(handles.properties.get(&ustr("Faces")), Some(&Variant::Faces(Faces::all())));
        assert_eq!(model.properties.get(&ustr("WorldPivotData")), Some(&Variant::OptionalCFrame(None)));
        let _ = (Vector2int16::new(0, 0), UniqueId::nil());
    }

    #[test]
    fn structural_hardening_version_unknown_children_and_unpadded_base64() {
        let xml = r#"<roblox version="5">
            <UnknownRootBlock><Friction>1</Friction></UnknownRootBlock>
            <Meta name="ExplicitAutoJoints">true</Meta>
            <Meta>missing_name_dropped</Meta>
            <Item class="Part" referent="RBX0">
                <UnknownItemChild><Nested/></UnknownItemChild>
                <Properties>
                    <string name="Name">StructuralTest</string>
                    <float>missing_name_prop_dropped</float>
                    <BinaryString name="AttributesSerialize">SGVsbG8</BinaryString>
                    <FuturePropertyType name="FutureProp"><Foo>bar</Foo></FuturePropertyType>
                </Properties>
            </Item>
            <SharedStrings>
                <BogusSharedChild/>
                <SharedString md5="abc">SGVsbG8</SharedString>
            </SharedStrings>
        </roblox>"#;
        let dom = Document::decode_xml(xml.as_bytes())
            .expect("structural hardening and unpadded base64 should decode");
        let part = first_child(&dom);
        assert_eq!(part.name, "StructuralTest");
    }
}

#[cfg(test)]
mod studio_defaults_tests {
    use super::*;

    fn lighting(attrs: Option<bool>, tech: Option<u32>) -> (Document, Ref) {
        let mut d = Document::empty();
        let mut b = InstanceBuilder::new("Lighting").with_name("Lighting");
        if let Some(t) = tech {
            b = b.with_property("Technology", Variant::Enum(rbx_dom_weak::types::Enum::from_u32(t)));
        }
        if let Some(m) = attrs {
            let mut a = rbx_dom_weak::types::Attributes::new();
            a.insert(LIGHTING_MIGRATED_ATTRIBUTE.into(), Variant::Bool(m));
            b = b.with_property("Attributes", Variant::Attributes(a));
        }
        let root = d.dom.root_ref();
        let l = d.dom.insert(root, b);
        (d, l)
    }

    #[test]
    fn lighting_style_follows_studio_migration_and_constructor() {
        let style = |d: &Document, l| d.prop(l, "LightingStyle");
        let quality = |d: &Document, l| d.prop(l, "PrioritizeLightingQuality");
        let e = |v| Some(Variant::Enum(rbx_dom_weak::types::Enum::from_u32(v)));
        // Migrated (a Team Create server's Lighting): the constructor's
        // Realistic / true whatever Technology says.
        for tech in [None, Some(1), Some(3), Some(4)] {
            let (d, l) = lighting(Some(true), tech);
            assert_eq!(style(&d, l), e(0), "{tech:?}");
            assert_eq!(quality(&d, l), Some(Variant::Bool(true)));
        }
        // Not migrated: derived from Technology.
        for (tech, s, q) in [(Some(4), 0, true), (Some(3), 1, true), (Some(1), 1, false), (None, 1, false), (Some(0), 1, false)] {
            let (d, l) = lighting(None, tech);
            assert_eq!((style(&d, l), quality(&d, l)), (e(s), Some(Variant::Bool(q))), "{tech:?}");
        }
    }

    #[test]
    fn content_twins_fall_back_to_the_constructor_textures() {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let sky = d.dom.insert(root, InstanceBuilder::new("Sky"));
        let id = |s: &str| Some(Variant::ContentId(rbx_dom_weak::types::ContentId::from(s.to_string())));
        assert_eq!(d.prop(sky, "MoonTextureId"), id("rbxasset://sky/moon.jpg"));
        assert_eq!(d.prop(sky, "SunTextureId"), id("rbxasset://sky/sun.jpg"));
        // Sent empty (Team Create: SunTextureContent ""), as a string or as
        // the empty Content the live model stores: empty.
        d.dom.get_by_ref_mut(sky).unwrap().properties.insert(ustr("SunTextureContent"), Variant::String(String::new()));
        assert_eq!(d.prop(sky, "SunTextureId"), id(""));
        d.dom.get_by_ref_mut(sky).unwrap().properties.insert(ustr("SunTextureContent"), Variant::Content(rbx_dom_weak::types::Content::none()));
        assert_eq!(d.prop(sky, "SunTextureId"), id(""));
        assert_eq!(d.prop(sky, "MoonTextureId"), id("rbxasset://sky/moon.jpg"), "the omitted moon keeps its default");
        assert_eq!(default_instance_name("DepthOfFieldEffect"), "DepthOfField");
        assert_eq!(default_instance_name("Atmosphere"), "Atmosphere");
    }

    #[test]
    fn screen_insets_supports_enum_item() {
        use rbx_dom_weak::types::{Enum, EnumItem};
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let sg = d.dom.insert(
            root,
            InstanceBuilder::new("ScreenGui").with_property(
                "ScreenInsets",
                Variant::EnumItem(EnumItem {
                    ty: "ScreenInsets".into(),
                    value: 1,
                }),
            ),
        );
        assert_eq!(d.prop(sg, "ScreenInsets"), Some(Variant::Enum(Enum::from_u32(1))));
        assert_eq!(d.prop(sg, "IgnoreGuiInset"), Some(Variant::Bool(true)));
        assert_eq!(
            screen_insets_twin(
                "ScreenGui",
                "ScreenInsets",
                &Variant::EnumItem(EnumItem {
                    ty: "ScreenInsets".into(),
                    value: 0,
                }),
            ),
            Some(("IgnoreGuiInset", Variant::Bool(true)))
        );
        assert_eq!(
            screen_insets_twin(
                "ScreenGui",
                "ScreenInsets",
                &Variant::EnumItem(EnumItem {
                    ty: "ScreenInsets".into(),
                    value: 2,
                }),
            ),
            Some(("IgnoreGuiInset", Variant::Bool(false)))
        );
    }

    #[test]
    fn udim2_nested_x_y_xml_normalizes_to_xs_xo_ys_yo() {
        use rbx_dom_weak::types::{UDim, UDim2};
        let xml = r#"<roblox version="4">
            <Item class="Frame" referent="RBX0">
                <Properties>
                    <UDim2 name="Size">
                        <X><Scale>0.5</Scale><Offset>10</Offset></X>
                        <Y><Scale>0.25</Scale><Offset>-4</Offset></Y>
                    </UDim2>
                    <UDim2 name="Position">
                        <X><Scale>0.75</Scale></X>
                    </UDim2>
                </Properties>
            </Item>
        </roblox>"#;
        let dom = Document::decode(xml.as_bytes()).expect("nested UDim2 XML should decode");
        let frame = dom.get_by_ref(dom.root().children()[0]).unwrap();
        assert_eq!(
            frame.properties.get(&ustr("Size")),
            Some(&Variant::UDim2(UDim2::new(UDim::new(0.5, 10), UDim::new(0.25, -4))))
        );
        assert_eq!(
            frame.properties.get(&ustr("Position")),
            Some(&Variant::UDim2(UDim2::new(UDim::new(0.75, 0), UDim::new(0.0, 0))))
        );
    }

    #[test]
    fn paste_dom_groups_preserves_cross_group_refs_and_single_undo() {
        let mut doc = Document::new_place();
        let root = doc.dom.root_ref();
        let workspace = doc.find_child(root, "Workspace").expect("Workspace");
        let lighting = doc.find_child(root, "Lighting").expect("Lighting");

        let mut src = WeakDom::new(InstanceBuilder::new("DataModel"));
        let src_root = src.root_ref();
        let part_ref = src.insert(src_root, InstanceBuilder::new("Part").with_name("LinkedPart"));
        let script_ref = src.insert(
            part_ref,
            InstanceBuilder::new("Script")
                .with_name("S")
                .with_property("ScriptGuid", Variant::String("{00000000-0000-4000-8000-000000000001}".into())),
        );
        let obj_val_ref = src.insert(
            src_root,
            InstanceBuilder::new("ObjectValue")
                .with_name("RefToPart")
                .with_property("Value", Variant::Ref(part_ref)),
        );
        let sky_ref = src.insert(src_root, InstanceBuilder::new("Sky").with_name("NewSky"));

        let inserted = doc.paste_dom_groups(
            src,
            vec![
                (vec![part_ref], workspace),
                (vec![obj_val_ref, sky_ref], lighting),
            ],
            "Insert grouped",
        );

        assert_eq!(inserted, vec![part_ref, obj_val_ref, sky_ref]);
        assert_eq!(doc.dom.get_by_ref(part_ref).unwrap().parent(), workspace);
        assert_eq!(doc.dom.get_by_ref(obj_val_ref).unwrap().parent(), lighting);
        assert_eq!(doc.dom.get_by_ref(sky_ref).unwrap().parent(), lighting);
        assert_eq!(
            doc.dom.get_by_ref(obj_val_ref).unwrap().properties.get(&ustr("Value")),
            Some(&Variant::Ref(part_ref))
        );
        let new_guid = match doc.dom.get_by_ref(script_ref).unwrap().properties.get(&ustr("ScriptGuid")) {
            Some(Variant::String(s)) => s.clone(),
            other => panic!("expected renewed ScriptGuid string, got {other:?}"),
        };
        assert_ne!(new_guid, "{00000000-0000-4000-8000-000000000001}");

        assert!(doc.undo().is_some());
        assert!(doc.dom.get_by_ref(part_ref).is_none());
        assert!(doc.dom.get_by_ref(obj_val_ref).is_none());
        assert!(doc.dom.get_by_ref(sky_ref).is_none());
    }

    #[test]
    fn coerce_property_converts_color3_and_color3uint8() {
        use rbx_dom_weak::types::{Color3, Color3uint8};
        assert_eq!(
            coerce_property_for_serialization(
                "MeshPart",
                "Color",
                &Variant::Color3(Color3::new(1.0, 0.5, 0.0)),
            ),
            Some(Variant::Color3uint8(Color3uint8::new(255, 128, 0)))
        );
        assert_eq!(
            coerce_property_for_serialization(
                "PointLight",
                "Color",
                &Variant::Color3uint8(Color3uint8::new(255, 0, 51)),
            ),
            Some(Variant::Color3(Color3::new(1.0, 0.0, 51.0 / 255.0)))
        );
    }

    #[test]
    fn model_scale_defaults_to_one() {
        assert_eq!(studio_default("Model", "Scale"), Some(Variant::Float32(1.0)));
        assert_eq!(studio_default("Tool", "Scale"), Some(Variant::Float32(1.0)));
    }

    #[test]
    fn binary_decode_strips_bom_and_whitespace() {
        let mut src = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = src.root_ref();
        let part = src.insert(root, InstanceBuilder::new("Part").with_name("BomPart"));
        let mut raw = Vec::new();
        rbx_binary::to_writer(&mut raw, &src, &[part]).expect("serialize binary");

        let mut prefixed = Vec::new();
        prefixed.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        prefixed.extend_from_slice(b"  \r\n");
        prefixed.extend_from_slice(&raw);

        let decoded = Document::decode(&prefixed).expect("BOM-prefixed binary should decode");
        assert_eq!(decoded.root().children().len(), 1);
        let inst = decoded.get_by_ref(decoded.root().children()[0]).unwrap();
        assert_eq!(inst.name, "BomPart");
    }

    #[test]
    fn binary_decode_salvages_unknown_chunks_unsupported_props_and_missing_end() {
        let mut src = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = src.root_ref();
        let part = src.insert(root, InstanceBuilder::new("Part").with_name("SalvagedPart"));
        let mut raw = Vec::new();
        rbx_binary::to_writer(&mut raw, &src, &[part]).expect("serialize binary");

        // Locate the END\0 chunk near the end so we can inject unknown & unsupported chunks before it and drop END\0.
        let end_pos = raw
            .windows(4)
            .rposition(|w| w == b"END\0")
            .expect("END chunk present");
        let mut mutated = raw[..end_pos].to_vec();

        // 1. Inject an unknown SIGN chunk
        let sign_payload = b"signature-bytes";
        mutated.extend_from_slice(b"SIGN");
        mutated.extend_from_slice(&0u32.to_le_bytes());
        mutated.extend_from_slice(&(sign_payload.len() as u32).to_le_bytes());
        mutated.extend_from_slice(&0u32.to_le_bytes());
        mutated.extend_from_slice(sign_payload);

        // 2. Inject an uncompressed PROP chunk with unsupported prop_type = 0x25 (37)
        let mut bad_prop_raw = Vec::new();
        bad_prop_raw.extend_from_slice(&0u32.to_le_bytes()); // class_id 0
        bad_prop_raw.extend_from_slice(&(10u32).to_le_bytes()); // name_len
        bad_prop_raw.extend_from_slice(b"FutureProp");
        bad_prop_raw.push(0x25); // unsupported type > 0x22
        bad_prop_raw.extend_from_slice(&[1, 2, 3, 4]);
        mutated.extend_from_slice(b"PROP");
        mutated.extend_from_slice(&0u32.to_le_bytes());
        mutated.extend_from_slice(&(bad_prop_raw.len() as u32).to_le_bytes());
        mutated.extend_from_slice(&0u32.to_le_bytes());
        mutated.extend_from_slice(&bad_prop_raw);

        // 3. Inject an LZ4-compressed PROP chunk with unsupported prop_type = 0x1D
        let mut bad_prop_lz4_src = Vec::new();
        bad_prop_lz4_src.extend_from_slice(&0u32.to_le_bytes());
        bad_prop_lz4_src.extend_from_slice(&(8u32).to_le_bytes());
        bad_prop_lz4_src.extend_from_slice(b"ByteProp");
        bad_prop_lz4_src.push(0x1D); // unsupported gap type
        let bad_prop_lz4 = lz4_flex::block::compress(&bad_prop_lz4_src);
        mutated.extend_from_slice(b"PROP");
        mutated.extend_from_slice(&(bad_prop_lz4.len() as u32).to_le_bytes());
        mutated.extend_from_slice(&(bad_prop_lz4_src.len() as u32).to_le_bytes());
        mutated.extend_from_slice(&0u32.to_le_bytes());
        mutated.extend_from_slice(&bad_prop_lz4);

        // 4. Inject a Zstd-compressed PROP chunk with unsupported prop_type = 0x00
        let mut bad_prop_zstd_src = Vec::new();
        bad_prop_zstd_src.extend_from_slice(&0u32.to_le_bytes());
        bad_prop_zstd_src.extend_from_slice(&(8u32).to_le_bytes());
        bad_prop_zstd_src.extend_from_slice(b"ZeroProp");
        bad_prop_zstd_src.push(0x00);
        let bad_prop_zstd = zstd::bulk::compress(&bad_prop_zstd_src, 0).unwrap();
        mutated.extend_from_slice(b"PROP");
        mutated.extend_from_slice(&(bad_prop_zstd.len() as u32).to_le_bytes());
        mutated.extend_from_slice(&(bad_prop_zstd_src.len() as u32).to_le_bytes());
        mutated.extend_from_slice(&0u32.to_le_bytes());
        mutated.extend_from_slice(&bad_prop_zstd);

        // Intentionally omit END\0 to test END synthesis as well.
        assert!(rbx_binary::from_reader(Cursor::new(&mutated)).is_err());

        let decoded = Document::decode(&mutated).expect("salvage should recover binary model");
        assert_eq!(decoded.root().children().len(), 1);
        let inst = decoded.get_by_ref(decoded.root().children()[0]).unwrap();
        assert_eq!(inst.class, "Part");
        assert_eq!(inst.name, "SalvagedPart");
    }

    #[test]
    fn xml_decode_reads_unknown_properties_fallback() {
        let xml = r#"<roblox version="4">
            <Item class="Part" referent="RBX0">
                <Properties>
                    <string name="Name">ModernXmlPart</string>
                    <string name="BrandNewFutureProperty">hello</string>
                </Properties>
            </Item>
        </roblox>"#;
        let dom = Document::decode_xml(xml.as_bytes()).expect("XML with newer property should decode");
        let inst = dom.get_by_ref(dom.root().children()[0]).unwrap();
        assert_eq!(inst.name, "ModernXmlPart");
    }

    #[test]
    fn open_sniffs_magic_bytes_for_extensionless_files() {
        let tmp_dir = std::env::temp_dir();
        let pid = std::process::id();

        // 1. Extensionless binary model (like Android SAF cache file)
        let mut src = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = src.root_ref();
        let part = src.insert(root, InstanceBuilder::new("Part").with_name("SafBinPart"));
        let mut bin_bytes = Vec::new();
        rbx_binary::to_writer(&mut bin_bytes, &src, &[part]).unwrap();
        let bin_path = tmp_dir.join(format!("rustudio_saf_bin_{pid}"));
        std::fs::write(&bin_path, &bin_bytes).unwrap();
        let bin_doc = Document::open(&bin_path).expect("extensionless binary should open");
        assert_eq!(bin_doc.kind, DocKind::Model);
        let _ = std::fs::remove_file(&bin_path);

        // 2. Extensionless XML model
        let xml_bytes = br#"<?xml version="1.0"?><roblox version="4"><Item class="Part" referent="RBX0"><Properties><string name="Name">SafXmlPart</string></Properties></Item></roblox>"#;
        let xml_path = tmp_dir.join(format!("rustudio_saf_xml_{pid}"));
        std::fs::write(&xml_path, xml_bytes).unwrap();
        let xml_doc = Document::open(&xml_path).expect("extensionless XML should open");
        assert_eq!(xml_doc.kind, DocKind::Model);
        let _ = std::fs::remove_file(&xml_path);

        // 3. Extensionless non-Roblox file is still rejected
        let bad_path = tmp_dir.join(format!("rustudio_saf_bad_{pid}"));
        std::fs::write(&bad_path, b"not a roblox file at all").unwrap();
        let err = Document::open(&bad_path).err().expect("non-roblox file should fail");
        assert!(err.contains("unsupported file type"), "got: {err}");
        let _ = std::fs::remove_file(&bad_path);
    }

    fn make_single_part_rbxm(name: &str) -> Vec<u8> {
        let mut src = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = src.root_ref();
        let part = src.insert(root, InstanceBuilder::new("Part").with_name(name));
        let mut raw = Vec::new();
        rbx_binary::to_writer(&mut raw, &src, &[part]).expect("serialize binary part");
        raw
    }

    fn append_raw_chunk(buf: &mut Vec<u8>, tag: &[u8; 4], comp_len: u32, uncomp_len: u32, payload: &[u8]) {
        buf.extend_from_slice(tag);
        buf.extend_from_slice(&comp_len.to_le_bytes());
        buf.extend_from_slice(&uncomp_len.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(payload);
    }

    #[test]
    fn rbxm_with_sign_and_hash_chunks_decodes_cleanly() {
        let raw = make_single_part_rbxm("SignedPart");
        let end_pos = raw.windows(4).rposition(|w| w == b"END\0").expect("END chunk");
        let mut mutated = raw[..end_pos].to_vec();
        let sign_payload = b"detached-signature-v1";
        append_raw_chunk(&mut mutated, b"SIGN", 0, sign_payload.len() as u32, sign_payload);
        let hash_payload = [0xABu8; 32];
        append_raw_chunk(&mut mutated, b"HASH", 0, hash_payload.len() as u32, &hash_payload);
        mutated.extend_from_slice(&raw[end_pos..]);

        let salvage = salvage_binary_chunks(&mutated).expect("salvage should strip SIGN and HASH");
        assert_eq!(salvage.skipped_unknown, 2);
        assert_eq!(salvage.skipped_props, 0);
        assert!(!salvage.synthesized_end);

        let decoded = Document::decode(&mutated).expect("rbxm with SIGN/HASH should decode cleanly");
        assert_eq!(decoded.root().children().len(), 1);
        let inst = decoded.get_by_ref(decoded.root().children()[0]).unwrap();
        assert_eq!(inst.class, "Part");
        assert_eq!(inst.name, "SignedPart");
    }

    #[test]
    fn rbxm_with_unknown_prop_type_99_decodes_cleanly() {
        let raw = make_single_part_rbxm("Prop99Part");
        let end_pos = raw.windows(4).rposition(|w| w == b"END\0").expect("END chunk");
        let mut mutated = raw[..end_pos].to_vec();

        // Uncompressed PROP with unknown type byte 99 (0x63)
        let mut prop99 = Vec::new();
        prop99.extend_from_slice(&0u32.to_le_bytes()); // class_id
        prop99.extend_from_slice(&(11u32).to_le_bytes()); // name_len
        prop99.extend_from_slice(b"UnknownType");
        prop99.push(99u8);
        prop99.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        append_raw_chunk(&mut mutated, b"PROP", 0, prop99.len() as u32, &prop99);

        // Zstd-compressed PROP with unknown type byte 99 (0x63)
        let prop99_zstd = zstd::bulk::compress(&prop99, 0).expect("compress zstd");
        append_raw_chunk(
            &mut mutated,
            b"PROP",
            prop99_zstd.len() as u32,
            prop99.len() as u32,
            &prop99_zstd,
        );

        mutated.extend_from_slice(&raw[end_pos..]);

        let salvage = salvage_binary_chunks(&mutated).expect("salvage should drop type-99 PROP chunks");
        assert_eq!(salvage.skipped_props, 2);
        let salvaged_dom =
            rbx_binary::from_reader(Cursor::new(&salvage.bytes)).expect("salvaged bytes should decode");
        assert_eq!(salvaged_dom.root().children().len(), 1);

        let decoded = Document::decode(&mutated).expect("rbxm with PROP type 99 should decode cleanly");
        assert_eq!(decoded.root().children().len(), 1);
        let inst = decoded.get_by_ref(decoded.root().children()[0]).unwrap();
        assert_eq!(inst.class, "Part");
        assert_eq!(inst.name, "Prop99Part");
    }

    #[test]
    fn rbxm_with_leading_utf8_bom_decodes_cleanly() {
        let raw = make_single_part_rbxm("Utf8BomPart");
        let mut with_bom = Vec::with_capacity(3 + raw.len());
        with_bom.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        with_bom.extend_from_slice(&raw);

        let decoded = Document::decode(&with_bom).expect("rbxm with leading UTF-8 BOM should decode");
        assert_eq!(decoded.root().children().len(), 1);
        let inst = decoded.get_by_ref(decoded.root().children()[0]).unwrap();
        assert_eq!(inst.class, "Part");
        assert_eq!(inst.name, "Utf8BomPart");
    }

    #[test]
    fn rbxmx_with_unknown_xml_property_decodes_via_read_unknown() {
        // Use an unknown property on Part with a non-canonical type so strict
        // default decoding falls back to DecodePropertyBehavior::ReadUnknown.
        let xml = r#"<roblox version="4">
            <Item class="Part" referent="RBX0">
                <Properties>
                    <string name="Name">ReadUnknownPart</string>
                    <int name="UnrecognizedFutureIntProp">42</int>
                </Properties>
            </Item>
        </roblox>"#;
        let decoded = Document::decode(xml.as_bytes()).expect("rbxmx with unknown XML property should decode");
        assert_eq!(decoded.root().children().len(), 1);
        let inst = decoded.get_by_ref(decoded.root().children()[0]).unwrap();
        assert_eq!(inst.class, "Part");
        assert_eq!(inst.name, "ReadUnknownPart");
    }

    #[test]
    fn extensionless_binary_rbxm_opened_via_document_open() {
        let raw = make_single_part_rbxm("MagicSniffPart");
        let unique = format!(
            "rustudio_extless_rbxm_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        let path = std::env::temp_dir().join(unique);
        std::fs::write(&path, &raw).expect("write extensionless rbxm");

        let doc = Document::open(&path).expect("Document::open should sniff binary magic bytes");
        let _ = std::fs::remove_file(&path);

        assert_eq!(doc.kind, DocKind::Model);
        assert_eq!(doc.dom.root().children().len(), 1);
        let inst = doc.dom.get_by_ref(doc.dom.root().children()[0]).unwrap();
        assert_eq!(inst.class, "Part");
        assert_eq!(inst.name, "MagicSniffPart");
    }

    #[test]
    fn rbxlx_open_streams_unknown_props_and_falls_back_on_malformed_xml() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let pid = std::process::id();

        // 1. Valid .rbxlx with UTF-8 BOM and an unknown property (streaming ReadUnknown pass).
        let mut bom_xml = vec![0xEF, 0xBB, 0xBF];
        bom_xml.extend_from_slice(
            br#"<roblox version="4">
                <Item class="Workspace" referent="RBX0">
                    <Properties><string name="Name">Workspace</string></Properties>
                    <Item class="Part" referent="RBX1">
                        <Properties>
                            <string name="Name">StreamedPart</string>
                            <int name="UnrecognizedFutureIntProp">42</int>
                        </Properties>
                    </Item>
                </Item>
            </roblox>"#,
        );
        let streamed_path =
            std::env::temp_dir().join(format!("rustudio_streamed_{pid}_{nanos}.rbxlx"));
        std::fs::write(&streamed_path, &bom_xml).expect("write streamed rbxlx");
        let doc = Document::open(&streamed_path).expect("Document::open should stream .rbxlx");
        let _ = std::fs::remove_file(&streamed_path);

        assert_eq!(doc.kind, DocKind::Place);
        let ws = doc.workspace().expect("Workspace present");
        let part = doc.find_named(ws, "StreamedPart").expect("StreamedPart present");
        assert_eq!(
            doc.dom
                .get_by_ref(part)
                .unwrap()
                .properties
                .get(&ustr("UnrecognizedFutureIntProp")),
            Some(&Variant::Int32(42))
        );

        // 2. Malformed .rbxlx (unescaped '&' + trailing junk) falls back to normalize_roblox_xml.
        let malformed_xml = br#"<roblox version="4">
            <Item class="Workspace" referent="RBX0">
                <Properties><string name="Name">Workspace</string></Properties>
                <Item class="Part" referent="RBX1">
                    <Properties>
                        <string name="Name">Tom & Jerry</string>
                        <int name="UnrecognizedFutureIntProp">7</int>
                    </Properties>
                </Item>
            </Item>
        </roblox>TRAILING_JUNK"#;
        let fallback_path =
            std::env::temp_dir().join(format!("rustudio_fallback_{pid}_{nanos}.rbxlx"));
        std::fs::write(&fallback_path, malformed_xml).expect("write malformed rbxlx");
        let doc = Document::open(&fallback_path)
            .expect("Document::open should fall back to decode_xml on malformed .rbxlx");
        let _ = std::fs::remove_file(&fallback_path);

        assert_eq!(doc.kind, DocKind::Place);
        let ws = doc.workspace().expect("Workspace present");
        let part = doc.find_named(ws, "Tom & Jerry").expect("sanitized part present");
        assert_eq!(
            doc.dom
                .get_by_ref(part)
                .unwrap()
                .properties
                .get(&ustr("UnrecognizedFutureIntProp")),
            Some(&Variant::Int32(7))
        );
    }

    #[test]
    fn salvage_handles_malformed_lengths_and_decompression_bombs_safely() {
        // 1. prop_type_from_decompressed with overflowing name_len = u32::MAX
        let mut overflow_prop = Vec::new();
        overflow_prop.extend_from_slice(&0u32.to_le_bytes());
        overflow_prop.extend_from_slice(&u32::MAX.to_le_bytes());
        overflow_prop.push(0x01);
        assert_eq!(prop_type_from_decompressed(&overflow_prop), None);

        // 2. inspect_prop_chunk_type rejects uncomp_len > MAX_SALVAGE_CHUNK_UNCOMP without OOM
        assert_eq!(
            inspect_prop_chunk_type(16, (MAX_SALVAGE_CHUNK_UNCOMP as u32) + 1, &[0u8; 16]),
            None
        );

        // 3. Tiny LZ4 payload claiming 64 MiB uncomp_len is rejected without pre-allocating
        assert_eq!(
            inspect_prop_chunk_type(4, MAX_SALVAGE_CHUNK_UNCOMP as u32, &[0x10, 0x00, 0x00, 0x00]),
            None
        );

        // 4. Tiny Zstd payload claiming 64 MiB uncomp_len is rejected without pre-allocating
        let fake_zstd = [0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(
            inspect_prop_chunk_type(fake_zstd.len() as u32, MAX_SALVAGE_CHUNK_UNCOMP as u32, &fake_zstd),
            None
        );

        // 5. Malformed chunk header with comp_len = u32::MAX stops cleanly and salvages prior valid Part
        let raw = make_single_part_rbxm("SurvivesMalformedTail");
        let end_pos = raw.windows(4).rposition(|w| w == b"END\0").expect("END chunk");
        let mut mutated = raw[..end_pos].to_vec();
        // Inject corrupt PROP with huge uncomp_len (skipped) followed by truncated chunk with comp_len = u32::MAX
        append_raw_chunk(&mut mutated, b"PROP", fake_zstd.len() as u32, MAX_SALVAGE_CHUNK_UNCOMP as u32, &fake_zstd);
        mutated.extend_from_slice(b"PROP");
        mutated.extend_from_slice(&u32::MAX.to_le_bytes());
        mutated.extend_from_slice(&u32::MAX.to_le_bytes());
        mutated.extend_from_slice(&0u32.to_le_bytes());

        let decoded = Document::decode(&mutated).expect("should salvage valid Part before malformed tail");
        assert_eq!(decoded.root().children().len(), 1);
        let inst = decoded.get_by_ref(decoded.root().children()[0]).unwrap();
        assert_eq!(inst.class, "Part");
        assert_eq!(inst.name, "SurvivesMalformedTail");
    }
}


/// Strips an optional UTF-8 BOM (`0xEF 0xBB 0xBF`) and leading ASCII whitespace.
fn strip_bom_and_leading_ws(bytes: &[u8]) -> &[u8] {
    let trimmed = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    trimmed
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map_or(&trimmed[trimmed.len()..], |i| &trimmed[i..])
}

/// Sniffs the leading bytes of an extensionless file (e.g. an Android SAF cache
/// copy) for Roblox binary (`<roblox!`) or XML (`<roblox` / `<?xml` / `<!--`) magic.
/// Returns `Some(false)` for binary, `Some(true)` for XML, or `None` if unrecognized.
fn sniff_roblox_magic(head: &[u8]) -> Option<bool> {
    let trimmed = strip_bom_and_leading_ws(head);
    let prefix = &trimmed[..trimmed.len().min(16)];
    if prefix.starts_with(b"<roblox!") {
        Some(false)
    } else if prefix.starts_with(b"<roblox")
        || prefix.starts_with(b"<?xml")
        || prefix.starts_with(b"<!--")
    {
        Some(true)
    } else {
        None
    }
}

/// Infers whether a decoded DOM without a file extension represents a Place or a Model.
fn infer_doc_kind(dom: &WeakDom) -> DocKind {
    let has_place_service = dom.root().children().iter().any(|&r| {
        dom.get_by_ref(r).is_some_and(|inst| {
            matches!(
                inst.class.as_str(),
                "Workspace" | "Lighting" | "ReplicatedStorage" | "ServerScriptService"
            )
        })
    });
    if has_place_service {
        DocKind::Place
    } else {
        DocKind::Model
    }
}

const ROBLOX_BIN_MAGIC: &[u8; 14] = b"<roblox!\x89\xff\x0d\x0a\x1a\x0a";
const ZSTD_MAGIC: &[u8; 4] = &[0x28, 0xB5, 0x2F, 0xFD];
const MAX_SALVAGE_CHUNK_UNCOMP: usize = 64 * 1024 * 1024;

struct BinarySalvage {
    bytes: Vec<u8>,
    skipped_unknown: usize,
    skipped_props: usize,
    remapped_referents: usize,
    sanitized_prnt: usize,
    synthesized_end: bool,
}

/// Property type tags supported by `rbx_binary 3.0.1`.
fn is_supported_binary_prop_type(ty: u8) -> bool {
    matches!(ty, 0x01..=0x0E | 0x10 | 0x12..=0x1C | 0x1E..=0x22)
}

fn prop_type_from_decompressed(data: &[u8]) -> Option<u8> {
    if data.len() < 9 {
        return None;
    }
    let name_len = u32::from_le_bytes(data[4..8].try_into().ok()?) as usize;
    let type_idx = 8usize.checked_add(name_len)?;
    data.get(type_idx).copied()
}

fn decompress_binary_chunk<'a>(
    comp_len: u32,
    uncomp_len: u32,
    payload: &'a [u8],
) -> Option<std::borrow::Cow<'a, [u8]>> {
    let uncomp = uncomp_len as usize;
    if uncomp > MAX_SALVAGE_CHUNK_UNCOMP {
        return None;
    }
    if comp_len == 0 {
        if payload.len() != uncomp {
            return None;
        }
        return Some(std::borrow::Cow::Borrowed(payload));
    }
    let decompressed = if payload.len() >= 4 && &payload[..4] == ZSTD_MAGIC {
        use std::io::Read;
        let decoder = zstd::stream::read::Decoder::new(payload).ok()?;
        let mut buf = Vec::with_capacity(uncomp.min(64 * 1024));
        let limit = (uncomp as u64).saturating_add(1);
        decoder.take(limit).read_to_end(&mut buf).ok()?;
        buf
    } else {
        // An LZ4 block cannot legitimately expand beyond ~255x its compressed
        // length; reject inflated headers before pre-allocating `uncomp` bytes.
        let max_lz4_uncomp = payload.len().saturating_mul(256).saturating_add(64);
        if uncomp > max_lz4_uncomp {
            return None;
        }
        lz4_flex::block::decompress(payload, uncomp).ok()?
    };
    if decompressed.len() != uncomp {
        return None;
    }
    Some(std::borrow::Cow::Owned(decompressed))
}

#[allow(dead_code)]
fn inspect_prop_chunk_type(comp_len: u32, uncomp_len: u32, payload: &[u8]) -> Option<u8> {
    if (uncomp_len as usize) < 9 {
        return None;
    }
    let data = decompress_binary_chunk(comp_len, uncomp_len, payload)?;
    prop_type_from_decompressed(&data)
}

fn decode_referent_array(bytes: &[u8], count: usize) -> Option<Vec<i32>> {
    let need = count.checked_mul(4)?;
    if bytes.len() < need {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    let mut last: i32 = 0;
    for i in 0..count {
        let raw = i32::from_be_bytes([
            bytes[i],
            bytes[i + count],
            bytes[i + 2 * count],
            bytes[i + 3 * count],
        ]);
        let delta = ((raw as u32) >> 1) as i32 ^ -(raw & 1);
        last = last.wrapping_add(delta);
        out.push(last);
    }
    Some(out)
}

fn encode_referent_array(refs: &[i32]) -> Vec<u8> {
    let count = refs.len();
    let mut out = vec![0u8; count * 4];
    let mut last: i32 = 0;
    for (i, &val) in refs.iter().enumerate() {
        let delta = val.wrapping_sub(last);
        last = val;
        let zz = (delta << 1) ^ (delta >> 31);
        let b = zz.to_be_bytes();
        out[i] = b[0];
        out[i + count] = b[1];
        out[i + 2 * count] = b[2];
        out[i + 3 * count] = b[3];
    }
    out
}

fn push_uncompressed_chunk(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(tag);
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(payload);
}

struct ParsedInstChunk {
    type_id: u32,
    type_name: Vec<u8>,
    object_format: u8,
    referents: Vec<i32>,
    trailing: Vec<u8>,
}

fn parse_inst_chunk(data: &[u8]) -> Option<ParsedInstChunk> {
    if data.len() < 13 {
        return None;
    }
    let type_id = u32::from_le_bytes(data[0..4].try_into().ok()?);
    let name_len = u32::from_le_bytes(data[4..8].try_into().ok()?) as usize;
    let name_end = 8usize.checked_add(name_len)?;
    if name_end.checked_add(5)? > data.len() {
        return None;
    }
    let type_name = data[8..name_end].to_vec();
    let object_format = data[name_end];
    let num_instances =
        u32::from_le_bytes(data[name_end + 1..name_end + 5].try_into().ok()?) as usize;
    let refs_start = name_end + 5;
    let refs_len = num_instances.checked_mul(4)?;
    let refs_end = refs_start.checked_add(refs_len)?;
    if refs_end > data.len() {
        return None;
    }
    let referents = decode_referent_array(&data[refs_start..refs_end], num_instances)?;
    let trailing = data[refs_end..].to_vec();
    Some(ParsedInstChunk {
        type_id,
        type_name,
        object_format,
        referents,
        trailing,
    })
}

fn encode_inst_chunk(inst: &ParsedInstChunk) -> Vec<u8> {
    let encoded_refs = encode_referent_array(&inst.referents);
    let mut buf = Vec::with_capacity(
        13 + inst.type_name.len() + encoded_refs.len() + inst.trailing.len(),
    );
    buf.extend_from_slice(&inst.type_id.to_le_bytes());
    buf.extend_from_slice(&(inst.type_name.len() as u32).to_le_bytes());
    buf.extend_from_slice(&inst.type_name);
    buf.push(inst.object_format);
    buf.extend_from_slice(&(inst.referents.len() as u32).to_le_bytes());
    buf.extend_from_slice(&encoded_refs);
    buf.extend_from_slice(&inst.trailing);
    buf
}

fn parse_prnt_chunk(data: &[u8]) -> Option<(Vec<i32>, Vec<i32>)> {
    if data.len() < 5 || data[0] != 0 {
        return None;
    }
    let count = u32::from_le_bytes(data[1..5].try_into().ok()?) as usize;
    let arr_len = count.checked_mul(4)?;
    let parents_start = 5usize.checked_add(arr_len)?;
    let parents_end = parents_start.checked_add(arr_len)?;
    if parents_end > data.len() {
        return None;
    }
    let subjects = decode_referent_array(&data[5..parents_start], count)?;
    let parents = decode_referent_array(&data[parents_start..parents_end], count)?;
    Some((subjects, parents))
}

fn encode_prnt_chunk(subjects: &[i32], parents: &[i32]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(5 + subjects.len() * 8);
    buf.push(0u8);
    buf.extend_from_slice(&(subjects.len() as u32).to_le_bytes());
    buf.extend_from_slice(&encode_referent_array(subjects));
    buf.extend_from_slice(&encode_referent_array(parents));
    buf
}

/// Clean-room Roblox binary chunk salvage pass: strips unknown/non-DOM chunks
/// (e.g. `SIGN`, `HASH`), drops individual `PROP` chunks that fail to decompress
/// or use property type IDs unsupported by `rbx_binary 3.0.1`, deduplicates
/// repeated `INST` referents (first-wins) with `PRNT` subject/parent
/// sanitization, and ensures a valid `END\0` terminator is present.
fn salvage_binary_chunks(bin_slice: &[u8]) -> Option<BinarySalvage> {
    if bin_slice.len() < 32 || !bin_slice.starts_with(ROBLOX_BIN_MAGIC) {
        return None;
    }

    enum SalvageChunk<'a> {
        Raw(&'a [u8]),
        Inst { raw: &'a [u8], parsed: Option<ParsedInstChunk> },
        Prnt { raw: &'a [u8], parsed: Option<(Vec<i32>, Vec<i32>)> },
    }

    let mut chunks: Vec<SalvageChunk<'_>> = Vec::new();
    let mut pos: usize = 32;
    let mut skipped_unknown: usize = 0;
    let mut skipped_props: usize = 0;
    let mut saw_end = false;
    let mut max_ref: i32 = 0;
    let mut last_prnt_idx: Option<usize> = None;
    let mut seen_type_ids: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut total_inst_count: u32 = 0;

    // Pass 1: parse chunk envelope, filter unknown/unsupported PROP chunks, track max referent.
    while pos < bin_slice.len() {
        let Some(payload_start) = pos.checked_add(16) else {
            break;
        };
        if payload_start > bin_slice.len() {
            break;
        }
        let tag = &bin_slice[pos..pos + 4];
        let comp_len = u32::from_le_bytes(bin_slice[pos + 4..pos + 8].try_into().ok()?);
        let uncomp_len = u32::from_le_bytes(bin_slice[pos + 8..pos + 12].try_into().ok()?);
        let raw_len = if comp_len > 0 {
            comp_len as usize
        } else {
            uncomp_len as usize
        };
        let Some(chunk_end) = payload_start.checked_add(raw_len) else {
            break;
        };
        if chunk_end > bin_slice.len() {
            break;
        }

        let chunk_raw = &bin_slice[pos..chunk_end];
        let payload = &bin_slice[payload_start..chunk_end];
        pos = chunk_end;

        match tag {
            b"META" | b"SSTR" => {
                chunks.push(SalvageChunk::Raw(chunk_raw));
            }
            b"INST" => {
                let parsed = decompress_binary_chunk(comp_len, uncomp_len, payload)
                    .and_then(|d| parse_inst_chunk(&d));
                if let Some(ref inst) = parsed {
                    seen_type_ids.insert(inst.type_id);
                    total_inst_count = total_inst_count.saturating_add(inst.referents.len() as u32);
                    for &r in &inst.referents {
                        if r > max_ref {
                            max_ref = r;
                        }
                    }
                }
                chunks.push(SalvageChunk::Inst { raw: chunk_raw, parsed });
            }
            b"PRNT" => {
                let parsed = decompress_binary_chunk(comp_len, uncomp_len, payload)
                    .and_then(|d| parse_prnt_chunk(&d));
                last_prnt_idx = Some(chunks.len());
                chunks.push(SalvageChunk::Prnt { raw: chunk_raw, parsed });
            }
            b"END\0" => {
                chunks.push(SalvageChunk::Raw(chunk_raw));
                saw_end = true;
                break;
            }
            b"PROP" => {
                let prop_ok = decompress_binary_chunk(comp_len, uncomp_len, payload).is_some_and(|d| {
                    if d.len() < 8 {
                        return false;
                    }
                    let type_id = u32::from_le_bytes([d[0], d[1], d[2], d[3]]);
                    let name_len = u32::from_le_bytes([d[4], d[5], d[6], d[7]]) as usize;
                    let ty_pos = 8usize.saturating_add(name_len);
                    ty_pos < d.len()
                        && (seen_type_ids.is_empty() || seen_type_ids.contains(&type_id))
                        && is_supported_binary_prop_type(d[ty_pos])
                });
                if prop_ok {
                    chunks.push(SalvageChunk::Raw(chunk_raw));
                } else {
                    skipped_props += 1;
                }
            }
            _ => {
                skipped_unknown += 1;
            }
        }
    }

    // Pass 2: deduplicate INST referents (first-wins) and sanitize PRNT subjects/parents.
    let mut out = Vec::with_capacity(bin_slice.len().saturating_add(64));
    out.extend_from_slice(&bin_slice[..32]);

    let mut next_fresh_ref: i32 = max_ref.saturating_add(1).max(1);
    let mut seen_refs: std::collections::HashSet<i32> = std::collections::HashSet::new();
    let mut dup_remaps: std::collections::HashMap<i32, std::collections::VecDeque<i32>> =
        std::collections::HashMap::new();
    let mut seen_prnt_subjects: std::collections::HashSet<i32> = std::collections::HashSet::new();
    let mut remapped_referents: usize = 0;
    let mut sanitized_prnt: usize = 0;

    for (idx, chunk) in chunks.into_iter().enumerate() {
        match chunk {
            SalvageChunk::Raw(raw) => out.extend_from_slice(raw),
            SalvageChunk::Inst { raw, parsed } => {
                if let Some(mut inst) = parsed {
                    let mut changed = false;
                    for r in &mut inst.referents {
                        let orig = *r;
                        if orig < 0 || !seen_refs.insert(orig) {
                            let fresh = next_fresh_ref;
                            next_fresh_ref = next_fresh_ref.checked_add(1)?;
                            seen_refs.insert(fresh);
                            dup_remaps.entry(orig).or_default().push_back(fresh);
                            *r = fresh;
                            remapped_referents += 1;
                            changed = true;
                        }
                    }
                    if changed {
                        let payload = encode_inst_chunk(&inst);
                        push_uncompressed_chunk(&mut out, b"INST", &payload);
                    } else {
                        out.extend_from_slice(raw);
                    }
                } else {
                    out.extend_from_slice(raw);
                }
            }
            SalvageChunk::Prnt { raw, parsed } => {
                if let Some((subjects, parents)) = parsed {
                    let mut new_subjects = Vec::with_capacity(subjects.len());
                    let mut new_parents = Vec::with_capacity(parents.len());
                    let mut changed = false;
                    for (&subj, &par) in subjects.iter().zip(parents.iter()) {
                        let actual_subj = if seen_refs.contains(&subj) && seen_prnt_subjects.insert(subj) {
                            subj
                        } else if let Some(fresh) = dup_remaps.get_mut(&subj).and_then(|q| q.pop_front()) {
                            seen_prnt_subjects.insert(fresh);
                            changed = true;
                            sanitized_prnt += 1;
                            fresh
                        } else {
                            changed = true;
                            sanitized_prnt += 1;
                            continue;
                        };
                        let actual_par = if par == -1 || (seen_refs.contains(&par) && par != actual_subj) {
                            par
                        } else {
                            changed = true;
                            sanitized_prnt += 1;
                            -1
                        };
                        new_subjects.push(actual_subj);
                        new_parents.push(actual_par);
                    }
                    // On the last PRNT chunk, attach any remaining unconsumed fresh referents at root.
                    if Some(idx) == last_prnt_idx {
                        let mut orphans: Vec<i32> = dup_remaps
                            .values_mut()
                            .flat_map(|q| q.drain(..))
                            .filter(|r| seen_prnt_subjects.insert(*r))
                            .collect();
                        orphans.sort_unstable();
                        for fresh in orphans {
                            new_subjects.push(fresh);
                            new_parents.push(-1);
                            changed = true;
                            sanitized_prnt += 1;
                        }
                    }
                    if changed {
                        let payload = encode_prnt_chunk(&new_subjects, &new_parents);
                        push_uncompressed_chunk(&mut out, b"PRNT", &payload);
                    } else {
                        out.extend_from_slice(raw);
                    }
                } else {
                    out.extend_from_slice(raw);
                }
            }
        }
    }

    let mut synthesized_end = false;
    if !saw_end {
        push_uncompressed_chunk(&mut out, b"END\0", b"</roblox>");
        synthesized_end = true;
    }

    if !seen_type_ids.is_empty() && out.len() >= 24 {
        let orig_types = u32::from_le_bytes([out[16], out[17], out[18], out[19]]);
        let orig_insts = u32::from_le_bytes([out[20], out[21], out[22], out[23]]);
        let new_types = seen_type_ids.len() as u32;
        if orig_types != new_types || orig_insts != total_inst_count {
            out[16..20].copy_from_slice(&new_types.to_le_bytes());
            out[20..24].copy_from_slice(&total_inst_count.to_le_bytes());
        }
    }

    if skipped_unknown == 0
        && skipped_props == 0
        && remapped_referents == 0
        && sanitized_prnt == 0
        && !synthesized_end
        && out.len() == bin_slice.len()
    {
        return None;
    }

    Some(BinarySalvage {
        bytes: out,
        skipped_unknown,
        skipped_props,
        remapped_referents,
        sanitized_prnt,
        synthesized_end,
    })
}

fn bisect_drop_failing_props(bin_slice: &[u8]) -> Option<(WeakDom, usize)> {
    if bin_slice.len() < 32 || !bin_slice.starts_with(ROBLOX_BIN_MAGIC) {
        return None;
    }
    let mut chunks: Vec<(&[u8], bool)> = Vec::new();
    let mut prop_indices: Vec<usize> = Vec::new();
    let mut pos = 32usize;
    while pos + 16 <= bin_slice.len() {
        let tag = &bin_slice[pos..pos + 4];
        let comp_len = u32::from_le_bytes(bin_slice[pos + 4..pos + 8].try_into().ok()?);
        let uncomp_len = u32::from_le_bytes(bin_slice[pos + 8..pos + 12].try_into().ok()?);
        let raw_len = if comp_len > 0 { comp_len as usize } else { uncomp_len as usize };
        let chunk_end = pos.checked_add(16)?.checked_add(raw_len)?;
        if chunk_end > bin_slice.len() {
            break;
        }
        let is_prop = tag == b"PROP";
        if is_prop {
            prop_indices.push(chunks.len());
        }
        chunks.push((&bin_slice[pos..chunk_end], is_prop));
        pos = chunk_end;
        if tag == b"END\0" {
            break;
        }
    }
    if prop_indices.is_empty() {
        return None;
    }
    let build = |skip: &[bool]| -> Vec<u8> {
        let mut buf = Vec::with_capacity(bin_slice.len());
        buf.extend_from_slice(&bin_slice[..32]);
        for (i, (raw, _)) in chunks.iter().enumerate() {
            if !skip[i] {
                buf.extend_from_slice(raw);
            }
        }
        buf
    };
    let mut all_props_skipped = vec![false; chunks.len()];
    for &idx in &prop_indices {
        all_props_skipped[idx] = true;
    }
    let base_dom = rbx_binary::from_reader(Cursor::new(build(&all_props_skipped))).ok()?;
    let mut keep = vec![true; chunks.len()];
    let mut bad: Vec<usize> = Vec::new();
    let mut work: Vec<Vec<usize>> = vec![prop_indices];
    let mut steps = 0usize;
    while let Some(group) = work.pop() {
        steps += 1;
        if steps > 1024 {
            for idx in group {
                keep[idx] = false;
                bad.push(idx);
            }
            for rem in work.drain(..) {
                for idx in rem {
                    keep[idx] = false;
                    bad.push(idx);
                }
            }
            break;
        }
        if group.is_empty() {
            continue;
        }
        let mut test_skip = vec![false; chunks.len()];
        for (i, &k) in keep.iter().enumerate() {
            if !k {
                test_skip[i] = true;
            }
        }
        for &idx in &group {
            test_skip[idx] = false;
        }
        let mut other_skip = vec![true; chunks.len()];
        for (i, (_, is_prop)) in chunks.iter().enumerate() {
            if !*is_prop {
                other_skip[i] = false;
            }
        }
        for &idx in &group {
            other_skip[idx] = false;
        }
        if rbx_binary::from_reader(Cursor::new(build(&other_skip))).is_ok() {
            continue;
        }
        if group.len() == 1 {
            keep[group[0]] = false;
            bad.push(group[0]);
        } else {
            let mid = group.len() / 2;
            work.push(group[mid..].to_vec());
            work.push(group[..mid].to_vec());
        }
    }
    if bad.is_empty() {
        return None;
    }
    let skip: Vec<bool> = keep.iter().map(|&k| !k).collect();
    if let Ok(dom) = rbx_binary::from_reader(Cursor::new(build(&skip))) {
        Some((dom, bad.len()))
    } else {
        Some((base_dom, bad.len()))
    }
}

/// A new ScriptGuid in Studio's form (`{8-4-4-4-12}` upper-case hex, v4).
pub fn new_script_guid() -> String {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let word = || {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        h.finish()
    };
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&word().to_le_bytes());
    b[8..].copy_from_slice(&word().to_le_bytes());
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02X}")).collect();
    format!("{{{}-{}-{}-{}-{}}}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

#[cfg(test)]
mod binary_salvage_tests {
    use super::*;

    #[test]
    fn binary_salvage_deduplicates_repeated_referents() {
        // Build a minimal valid binary file with 2 Part instances, then corrupt
        // the INST chunk so both instances share Referent 19.
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        dom.insert(root, InstanceBuilder::new("Part").with_name("FirstPart"));
        dom.insert(root, InstanceBuilder::new("Part").with_name("SecondPart"));
        let mut valid = Vec::new();
        rbx_binary::to_writer(&mut valid, &dom, dom.root().children()).unwrap();

        // Rewrite INST chunk referents to [19, 19] and PRNT subjects to [19, 19].
        let mut broken = valid[..32].to_vec();
        let mut pos = 32;
        while pos + 16 <= valid.len() {
            let tag = &valid[pos..pos + 4];
            let comp_len = u32::from_le_bytes(valid[pos + 4..pos + 8].try_into().unwrap());
            let uncomp_len = u32::from_le_bytes(valid[pos + 8..pos + 12].try_into().unwrap());
            let raw_len = if comp_len > 0 { comp_len as usize } else { uncomp_len as usize };
            let payload = &valid[pos + 16..pos + 16 + raw_len];
            let chunk_raw = &valid[pos..pos + 16 + raw_len];
            pos += 16 + raw_len;
            if tag == b"INST" {
                let data = decompress_binary_chunk(comp_len, uncomp_len, payload).unwrap();
                let mut inst = parse_inst_chunk(&data).unwrap();
                inst.referents = vec![19, 19];
                push_uncompressed_chunk(&mut broken, b"INST", &encode_inst_chunk(&inst));
            } else if tag == b"PRNT" {
                let data = decompress_binary_chunk(comp_len, uncomp_len, payload).unwrap();
                let (_, parents) = parse_prnt_chunk(&data).unwrap();
                push_uncompressed_chunk(&mut broken, b"PRNT", &encode_prnt_chunk(&[19, 19], &parents));
            } else {
                broken.extend_from_slice(chunk_raw);
            }
        }

        let raw_err = rbx_binary::from_reader(Cursor::new(&broken)).unwrap_err().to_string();
        assert!(raw_err.contains("Referent 19 has already appeared"), "unexpected raw err: {raw_err}");

        let repaired = Document::decode(&broken).expect("Document::decode should salvage duplicate referents");
        let names: Vec<&str> = repaired
            .root()
            .children()
            .iter()
            .filter_map(|&r| repaired.get_by_ref(r).map(|i| i.name.as_str()))
            .collect();
        assert_eq!(names, vec!["FirstPart", "SecondPart"]);
    }


    #[test]
    fn text_scaled_and_uigradient_binary_round_trip() {
        use rbx_dom_weak::types::{
            Color3, ColorSequence, ColorSequenceKeypoint, NumberSequence, NumberSequenceKeypoint,
            Vector2,
        };

        let mut doc = Document::new_place();
        let sg = doc.find_child(doc.dom.root_ref(), "StarterGui").unwrap();
        let gui = doc.insert(sg, InstanceBuilder::new("ScreenGui").with_name("Hud"));
        let lbl = doc.insert(gui, InstanceBuilder::new("TextLabel").with_name("Title"));
        let btn = doc.insert(gui, InstanceBuilder::new("TextButton").with_name("Action"));
        let box_ref = doc.insert(gui, InstanceBuilder::new("TextBox").with_name("Input"));
        let grad = doc.insert(lbl, InstanceBuilder::new("UIGradient").with_name("Grad"));

        doc.set_props(
            "Enable TextScaled",
            vec![
                (lbl, ustr("TextScaled"), Variant::Bool(true)),
                (btn, ustr("TextScaled"), Variant::Bool(true)),
                (box_ref, ustr("TextScaled"), Variant::Bool(true)),
            ],
            None,
        );
        // Verify TextWrapped twin was automatically set when enabling TextScaled.
        assert_eq!(doc.prop(lbl, "TextWrapped"), Some(Variant::Bool(true)));

        let expected_color = ColorSequence {
            keypoints: vec![
                ColorSequenceKeypoint::new(0.0, Color3::new(1.0, 0.0, 0.0)),
                ColorSequenceKeypoint::new(0.5, Color3::new(0.0, 1.0, 0.0)),
                ColorSequenceKeypoint::new(1.0, Color3::new(0.0, 0.0, 1.0)),
            ],
        };
        let expected_transp = NumberSequence {
            keypoints: vec![
                NumberSequenceKeypoint::new(0.0, 0.0, 0.0),
                NumberSequenceKeypoint::new(0.5, 0.4, 0.05),
                NumberSequenceKeypoint::new(1.0, 1.0, 0.0),
            ],
        };
        // Intentionally supply Float64 for Rotation and unsorted/unpinned sequence endpoints
        // to verify sanitization coerces and normalizes them before rbx_binary export.
        let unsorted_color = ColorSequence {
            keypoints: vec![
                ColorSequenceKeypoint::new(1.0, Color3::new(0.0, 0.0, 1.0)),
                ColorSequenceKeypoint::new(0.0, Color3::new(1.0, 0.0, 0.0)),
                ColorSequenceKeypoint::new(0.5, Color3::new(0.0, 1.0, 0.0)),
            ],
        };
        doc.set_props(
            "Set UIGradient",
            vec![
                (grad, ustr("Color"), Variant::ColorSequence(unsorted_color)),
                (grad, ustr("Transparency"), Variant::NumberSequence(expected_transp.clone())),
                (grad, ustr("Offset"), Variant::Vector2(Vector2::new(0.25, -0.5))),
                (grad, ustr("Rotation"), Variant::Float64(45.0)),
                (grad, ustr("Enabled"), Variant::Bool(false)),
            ],
            None,
        );

        // 1. Zstd publish path (save_snapshot + rbx_binary::Serializer::Zstd)
        let (dom, roots) = doc.save_snapshot();
        let mut zstd_bytes = Vec::new();
        rbx_binary::Serializer::new()
            .compression_type(rbx_binary::CompressionType::Zstd)
            .serialize(&mut zstd_bytes, &dom, &roots)
            .expect("zstd serialize");

        // 2. Local .rbxl path (encode_all)
        let local_bytes = doc.encode_all(false).expect("local rbxl serialize");

        for bytes in [&zstd_bytes, &local_bytes] {
            let loaded = rbx_binary::from_reader(Cursor::new(bytes.as_slice())).expect("decode rbxl");
            let loaded_lbl = loaded.descendants().find(|i| i.class == "TextLabel" && i.name == "Title").unwrap();
            assert_eq!(loaded_lbl.properties.get(&ustr("TextScaled")), Some(&Variant::Bool(true)));
            assert_eq!(loaded_lbl.properties.get(&ustr("TextWrapped")), Some(&Variant::Bool(true)));

            let loaded_btn = loaded.descendants().find(|i| i.class == "TextButton" && i.name == "Action").unwrap();
            assert_eq!(loaded_btn.properties.get(&ustr("TextScaled")), Some(&Variant::Bool(true)));

            let loaded_box = loaded.descendants().find(|i| i.class == "TextBox" && i.name == "Input").unwrap();
            assert_eq!(loaded_box.properties.get(&ustr("TextScaled")), Some(&Variant::Bool(true)));

            let loaded_grad = loaded.descendants().find(|i| i.class == "UIGradient" && i.name == "Grad").unwrap();
            assert_eq!(loaded_grad.properties.get(&ustr("Color")), Some(&Variant::ColorSequence(expected_color.clone())));
            assert_eq!(loaded_grad.properties.get(&ustr("Transparency")), Some(&Variant::NumberSequence(expected_transp.clone())));
            assert_eq!(loaded_grad.properties.get(&ustr("Offset")), Some(&Variant::Vector2(Vector2::new(0.25, -0.5))));
            assert_eq!(loaded_grad.properties.get(&ustr("Rotation")), Some(&Variant::Float32(45.0)));
            assert_eq!(loaded_grad.properties.get(&ustr("Enabled")), Some(&Variant::Bool(false)));
        }
    }

    #[test]
    fn authority_mode_enum_and_workspace_helper() {
        assert_eq!(enum_item_by_name("AuthorityMode", "Server"), Some(("Server", 0)));
        assert_eq!(enum_item_by_name("AuthorityMode", "Automatic"), Some(("Automatic", 1)));
        assert_eq!(enum_item_by_name("AuthorityMode", "Bogus"), None);
        assert_eq!(enum_item_name("AuthorityMode", 0).as_deref(), Some("Server"));
        assert_eq!(enum_item_name("AuthorityMode", 1).as_deref(), Some("Automatic"));
        assert_eq!(enum_item_name("AuthorityMode", 2), None);

        let mut doc = Document::new_place();
        assert!(!workspace_server_authority(&doc));
        assert!(!doc_id_server_authority(doc.id));

        let ws = doc.workspace().expect("Workspace");
        doc.set_props(
            "Enable Server Authority",
            vec![(ws, ustr("AuthorityMode"), Variant::Enum(Enum::from_u32(0)))],
            None,
        );
        assert!(workspace_server_authority(&doc));
        assert!(doc_id_server_authority(doc.id));

        doc.set_props(
            "Disable Server Authority",
            vec![(ws, ustr("AuthorityMode"), Variant::Enum(Enum::from_u32(1)))],
            None,
        );
        assert!(!workspace_server_authority(&doc));
        assert!(!doc_id_server_authority(doc.id));
    }
}


/// Strips XML 1.0-invalid numeric character references (such as `&#24;` from
/// Roblox's XML writer in `EmotesDataInternal` or `Text` properties) outside
/// CDATA sections so `rbx_xml`'s strict XML 1.0 parser can decode `.rbxlx`
/// files produced by Roblox Studio. Borrows without copying when none exist.
fn strip_invalid_xml_char_refs(bytes: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    let mut out: Option<Vec<u8>> = None;
    let mut copied = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"<![CDATA[") {
            if let Some(end_rel) = bytes[i + 9..].windows(3).position(|w| w == b"]]>") {
                i = i + 9 + end_rel + 3;
            } else {
                break;
            }
            continue;
        }
        if bytes[i] == b'&' && bytes.get(i + 1) == Some(&b'#') {
            if let Some((end, valid)) = parse_xml_char_ref(bytes, i) {
                if !valid {
                    let buf = out.get_or_insert_with(|| Vec::with_capacity(bytes.len()));
                    buf.extend_from_slice(&bytes[copied..i]);
                    copied = end;
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    match out {
        Some(mut buf) => {
            buf.extend_from_slice(&bytes[copied..]);
            std::borrow::Cow::Owned(buf)
        }
        None => std::borrow::Cow::Borrowed(bytes),
    }
}

fn parse_xml_char_ref(bytes: &[u8], start: usize) -> Option<(usize, bool)> {
    let mut pos = start + 2;
    let (radix, first_digit) = match bytes.get(pos) {
        Some(b'x' | b'X') => {
            pos += 1;
            (16u32, pos)
        }
        _ => (10u32, pos),
    };
    let mut cp: u32 = 0;
    let mut overflow = false;
    while let Some(&b) = bytes.get(pos) {
        if b == b';' {
            if pos == first_digit {
                return None;
            }
            let valid = !overflow
                && matches!(
                    cp,
                    0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
                );
            return Some((pos + 1, valid));
        }
        let digit = match (radix, b) {
            (10, b'0'..=b'9') => (b - b'0') as u32,
            (16, b'0'..=b'9') => (b - b'0') as u32,
            (16, b'a'..=b'f') => (b - b'a' + 10) as u32,
            (16, b'A'..=b'F') => (b - b'A' + 10) as u32,
            _ => return None,
        };
        if !overflow {
            match cp.checked_mul(radix).and_then(|v| v.checked_add(digit)) {
                Some(v) => cp = v,
                None => overflow = true,
            }
        }
        pos += 1;
    }
    None
}
