//! rustudio's own options (File > Studio Settings > "rustudio" page): the
//! behaviours that were only reachable through `RUSTUDIO_*` environment
//! variables. Roblox Studio's settings stay in src/studio_settings.rs; these
//! are rustudio's additions and live in their own file,
//! `$XDG_CONFIG_HOME/rustudio/rustudio-settings.json` (only values that differ
//! from the defaults; real Studio never reads it).
//!
//! Every option is read through one function below: the environment variable
//! when set (always wins, so test harnesses keep their switches),
//! then the saved value, then the default (today's behaviour).
//!
//! The saved file is loaded only by `init(true)`, which main calls for runs a
//! person drives (`layout_store::enabled`). Test, harness, bench, headless and
//! tool runs never call it with true, and `RUSTUDIO_DETERMINISTIC` refuses it
//! outright, so a choice made in the dialog can't change what a test measures.
//! `RUSTUDIO_SETTINGS_FILE=<file>` picks the file for any other run (the UI
//! checks use it), still not under `RUSTUDIO_DETERMINISTIC`.
//!
//! Options a Play session keeps (solver, spin guard, client link, live data) are
//! latched at Play start (`latch_for_play`), so a change applies at the next
//! Play and never in the middle of a session.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::RwLock;
use std::time::Instant;

use serde_json::Value;

/// Which solver steps the bodies (`RUSTUDIO_SOLVER`, read once per process).
/// Unset or empty = `studio` (the default since the solver landed on master);
/// `rapier` = the old physics, unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SolverKind {
    /// `rapier`: rapier's PhysicsPipeline (collision + solver + integration), the
    /// physics before the port; no longer the default.
    Rapier,
    /// `studio` (default; also unset / empty): Studio's legacy solver (dual LDL + PGS, "Solve Batch"), what Studio
    /// 0.747 runs with workspace.NextGenerationPhysicsSolver = Default. Hooks: DUAL,
    /// DUALROWS, JOINT, STEP.
    Studio,
    /// `studio-nextgen`: the primal ("next generation") solver Roblox is rolling
    /// out (NextGenerationPhysicsSolver = Enabled). Hooks: ITER, LINSYS, CONTACT,
    /// JOINT, STEP.
    StudioNextGen,
}

impl SolverKind {
    pub fn name(self) -> &'static str {
        match self {
            SolverKind::Rapier => "rapier",
            SolverKind::Studio => "studio",
            SolverKind::StudioNextGen => "studio-nextgen",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OptKind {
    Bool,
    /// (saved value, shown text)
    Choice(&'static [(&'static str, &'static str)]),
    /// Continuous numeric setting with a slider and typed input.
    Float {
        default: f32,
        min: f32,
        max: f32,
        slider_min: f32,
        slider_max: f32,
        log: bool,
    },
    Path,
    /// Whole-number setting clamped to `min..=max` with an optional unit suffix (e.g. "s").
    IntRange { min: u64, max: u64, suffix: &'static str },
    /// One-shot action button row (not persisted to JSON).
    Action { button: &'static str },
}

pub struct Opt {
    pub key: &'static str,
    pub cat: &'static str,
    pub label: &'static str,
    pub desc: &'static str,
    /// The environment variable that overrides it.
    pub env: &'static str,
    pub kind: OptKind,
}

pub const SOLVERS: &[(&str, &str)] = &[("studio", "Studio solver (default)"), ("rapier", "Legacy (rapier)")];

/// Implementation choice for a tool that exists both natively in rustudio and
/// as a Roblox Studio built-in plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolImpl {
    #[default]
    Rustudio,
    Roblox,
}

impl ToolImpl {
    pub fn id(self) -> &'static str {
        match self {
            ToolImpl::Rustudio => "rustudio",
            ToolImpl::Roblox => "roblox",
        }
    }
}

pub const TOOL_IMPLS: &[(&str, &str)] = &[("rustudio", "rustudio's"), ("roblox", "Roblox's")];

/// Duplicated Studio tools that can use either rustudio's native
/// implementation or Roblox's built-in plugin when built-in plugins are on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltinTool {
    Toolbox,
    TerrainEditor,
    Draggers,
    ViewSelector,
    RigBuilder,
    MaterialPicker,
    AnimationEditor,
    UiEditor,
}

impl BuiltinTool {
    pub const ALL: [BuiltinTool; 8] = [
        BuiltinTool::Toolbox,
        BuiltinTool::TerrainEditor,
        BuiltinTool::Draggers,
        BuiltinTool::ViewSelector,
        BuiltinTool::RigBuilder,
        BuiltinTool::MaterialPicker,
        BuiltinTool::AnimationEditor,
        BuiltinTool::UiEditor,
    ];

    pub fn key(self) -> &'static str {
        match self {
            BuiltinTool::Toolbox => "builtin_toolbox",
            BuiltinTool::TerrainEditor => "builtin_terrain_editor",
            BuiltinTool::Draggers => "builtin_draggers",
            BuiltinTool::ViewSelector => "builtin_view_selector",
            BuiltinTool::RigBuilder => "builtin_rig_builder",
            BuiltinTool::MaterialPicker => "builtin_material_picker",
            BuiltinTool::AnimationEditor => "builtin_animation_editor",
            BuiltinTool::UiEditor => "builtin_ui_editor",
        }
    }

    pub fn env(self) -> &'static str {
        match self {
            BuiltinTool::Toolbox => "RUSTUDIO_BUILTIN_TOOLBOX",
            BuiltinTool::TerrainEditor => "RUSTUDIO_BUILTIN_TERRAIN_EDITOR",
            BuiltinTool::Draggers => "RUSTUDIO_BUILTIN_DRAGGERS",
            BuiltinTool::ViewSelector => "RUSTUDIO_BUILTIN_VIEW_SELECTOR",
            BuiltinTool::RigBuilder => "RUSTUDIO_BUILTIN_RIG_BUILDER",
            BuiltinTool::MaterialPicker => "RUSTUDIO_BUILTIN_MATERIAL_PICKER",
            BuiltinTool::AnimationEditor => "RUSTUDIO_BUILTIN_ANIMATION_EDITOR",
            BuiltinTool::UiEditor => "RUSTUDIO_BUILTIN_UI_EDITOR",
        }
    }

    /// Maps a Studio built-in `.rbxm` file stem to the duplicated tool it
    /// implements, if any.
    pub fn for_plugin_stem(stem: &str) -> Option<Self> {
        if stem.eq_ignore_ascii_case("Toolbox") {
            Some(BuiltinTool::Toolbox)
        } else if stem.eq_ignore_ascii_case("TerrainEditor")
            || stem.eq_ignore_ascii_case("TerrainPaletteEditor")
        {
            Some(BuiltinTool::TerrainEditor)
        } else if stem.eq_ignore_ascii_case("SelectDragger")
            || stem.eq_ignore_ascii_case("MoveDragger")
            || stem.eq_ignore_ascii_case("RotateDragger")
            || stem.eq_ignore_ascii_case("ScaleDragger")
        {
            Some(BuiltinTool::Draggers)
        } else if stem.eq_ignore_ascii_case("ViewSelector") {
            Some(BuiltinTool::ViewSelector)
        } else if stem.eq_ignore_ascii_case("RigGenerator") {
            Some(BuiltinTool::RigBuilder)
        } else if stem.eq_ignore_ascii_case("MaterialPicker") {
            Some(BuiltinTool::MaterialPicker)
        } else if stem.eq_ignore_ascii_case("AnimationClipEditor") {
            Some(BuiltinTool::AnimationEditor)
        } else if stem.eq_ignore_ascii_case("UIEditor") {
            Some(BuiltinTool::UiEditor)
        } else {
            None
        }
    }
}

/// Snapshot of the built-in plugin toggle and per-tool choices latched for a
/// place session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BuiltinToolChoices {
    pub plugins_enabled: bool,
    pub toolbox: ToolImpl,
    pub terrain_editor: ToolImpl,
    pub draggers: ToolImpl,
    pub view_selector: ToolImpl,
    pub rig_builder: ToolImpl,
    pub material_picker: ToolImpl,
    pub animation_editor: ToolImpl,
    pub ui_editor: ToolImpl,
}

impl BuiltinToolChoices {
    /// Reads the live settings (`env > saved > default`).
    pub fn from_settings() -> Self {
        Self {
            plugins_enabled: builtin_plugins(),
            toolbox: builtin_tool_impl(BuiltinTool::Toolbox),
            terrain_editor: builtin_tool_impl(BuiltinTool::TerrainEditor),
            draggers: builtin_tool_impl(BuiltinTool::Draggers),
            view_selector: builtin_tool_impl(BuiltinTool::ViewSelector),
            rig_builder: builtin_tool_impl(BuiltinTool::RigBuilder),
            material_picker: builtin_tool_impl(BuiltinTool::MaterialPicker),
            animation_editor: builtin_tool_impl(BuiltinTool::AnimationEditor),
            ui_editor: builtin_tool_impl(BuiltinTool::UiEditor),
        }
    }

    /// All duplicated tools set to Roblox's plugin (used by synthetic host
    /// tests and the eager 58-plugin survey).
    pub fn all_roblox() -> Self {
        Self {
            plugins_enabled: true,
            toolbox: ToolImpl::Roblox,
            terrain_editor: ToolImpl::Roblox,
            draggers: ToolImpl::Roblox,
            view_selector: ToolImpl::Roblox,
            rig_builder: ToolImpl::Roblox,
            material_picker: ToolImpl::Roblox,
            animation_editor: ToolImpl::Roblox,
            ui_editor: ToolImpl::Roblox,
        }
    }

    pub fn get(self, tool: BuiltinTool) -> ToolImpl {
        match tool {
            BuiltinTool::Toolbox => self.toolbox,
            BuiltinTool::TerrainEditor => self.terrain_editor,
            BuiltinTool::Draggers => self.draggers,
            BuiltinTool::ViewSelector => self.view_selector,
            BuiltinTool::RigBuilder => self.rig_builder,
            BuiltinTool::MaterialPicker => self.material_picker,
            BuiltinTool::AnimationEditor => self.animation_editor,
            BuiltinTool::UiEditor => self.ui_editor,
        }
    }

    /// True only when built-in plugins are enabled AND this tool is set to
    /// Roblox's plugin.
    pub fn use_roblox(self, tool: BuiltinTool) -> bool {
        self.plugins_enabled && self.get(tool) == ToolImpl::Roblox
    }

    pub fn use_native(self, tool: BuiltinTool) -> bool {
        !self.use_roblox(tool)
    }

    /// Whether a built-in `.rbxm` file stem should be registered/loaded under
    /// these choices. Non-duplicated built-in plugins always load when
    /// `plugins_enabled` is true.
    pub fn should_load_builtin_stem(self, stem: &str) -> bool {
        if !self.plugins_enabled {
            return false;
        }
        match BuiltinTool::for_plugin_stem(stem) {
            Some(tool) => self.use_roblox(tool),
            None => true,
        }
    }
}

pub const OPTS: &[Opt] = &[
    Opt {
        key: "graphics_api",
        cat: "Performance",
        label: "Graphics API",
        desc: "Native graphics backend used on startup (restart required). Automatic uses Vulkan with automatic OpenGL ES 3 fallback; choose Vulkan or OpenGL ES 3 to force a specific native backend.",
        env: "RUSTUDIO_GRAPHICS_API",
        kind: OptKind::Choice(&[
            ("auto", "Automatic (Native)"),
            ("vulkan", "Vulkan (Restart required)"),
            ("gl", "OpenGL ES 3 (Restart required)"),
        ]),
    },
    Opt {
        key: "quality",
        cat: "Performance",
        label: "Graphics quality",
        desc: "Automatic adjusts the viewport quality level using recent frame times. Low, Medium, and High select quality presets; Custom uses the individual settings below.",
        env: "RUSTUDIO_PERF_QUALITY",
        kind: OptKind::Choice(&[
            ("automatic", "Automatic"),
            ("low", "Low"),
            ("medium", "Medium"),
            ("high", "High"),
            ("custom", "Custom"),
        ]),
    },
    Opt {
        key: "resolution",
        cat: "Performance",
        label: "3D resolution",
        desc: "Scales the 3D viewport render resolution while keeping UI and editor text at native display resolution. Does not change the physical Android display resolution.",
        env: "RUSTUDIO_PERF_RESOLUTION",
        kind: OptKind::Choice(&[
            ("100", "100% (Native)"),
            ("90", "90%"),
            ("80", "80%"),
            ("75", "75%"),
            ("67", "67%"),
            ("50", "50%"),
            ("33", "33%"),
            ("25", "25%"),
        ]),
    },
    Opt { key: "detail", cat: "Performance", label: "Shading detail", desc: "Medium drops sky reflections and extra lighting work; Low also drops material maps, the light grid, local lights and multisample anti-aliasing (as Studio's lower quality levels do), keeping sun, shadow and ambient.", env: "RUSTUDIO_PERF_DETAIL", kind: OptKind::Choice(&[("high", "High"), ("medium", "Medium"), ("low", "Low")]) },
    Opt { key: "ssao", cat: "Performance", label: "Ambient occlusion", desc: "Darkens creases and corners. Off skips the screen-space pass.", env: "RUSTUDIO_PERF_SSAO", kind: OptKind::Choice(&[("on", "On"), ("off", "Off")]) },
    Opt { key: "shadows", cat: "Performance", label: "Shadow quality", desc: "Reduced draws smaller sun shadow tiles. Off also disables local light shadows.", env: "RUSTUDIO_PERF_SHADOWS", kind: OptKind::Choice(&[("full", "Full"), ("reduced", "Reduced"), ("off", "Off")]) },
    Opt { key: "grass", cat: "Performance", label: "Grass detail", desc: "Reduced grows fewer blades over a shorter distance.", env: "RUSTUDIO_PERF_GRASS", kind: OptKind::Choice(&[("full", "Full"), ("reduced", "Reduced"), ("off", "Off")]) },
    Opt { key: "bloom", cat: "Performance", label: "Glow effects", desc: "Controls the bloom glow around bright surfaces.", env: "RUSTUDIO_PERF_BLOOM", kind: OptKind::Choice(&[("on", "On"), ("off", "Off")]) },
    Opt {
        key: "view_distance",
        cat: "Performance",
        label: "View distance",
        desc: "Maximum 3D draw distance in studs. Auto follows the active quality level; Unlimited disables distance culling.",
        env: "RUSTUDIO_PERF_VIEW_DISTANCE",
        kind: OptKind::Choice(&[
            ("auto", "Auto"),
            ("500", "500 studs"),
            ("1000", "1,000 studs"),
            ("2000", "2,000 studs"),
            ("4000", "4,000 studs"),
            ("unlimited", "Unlimited"),
        ]),
    },
    Opt {
        key: "aa",
        cat: "Performance",
        label: "Anti-aliasing",
        desc: "Multisample anti-aliasing for the 3D viewport. Auto follows the shading detail setting; Off disables MSAA.",
        env: "RUSTUDIO_PERF_AA",
        kind: OptKind::Choice(&[
            ("auto", "Auto"),
            ("off", "Off"),
            ("2x", "2x MSAA"),
            ("4x", "4x MSAA"),
        ]),
    },
    Opt {
        key: "texture_quality",
        cat: "Performance",
        label: "Texture quality",
        desc: "Controls texture mip detail and GPU texture memory usage for 3D materials and decals.",
        env: "RUSTUDIO_PERF_TEXTURE_QUALITY",
        kind: OptKind::Choice(&[
            ("high", "High"),
            ("medium", "Medium"),
            ("low", "Low"),
        ]),
    },
    Opt {
        key: "perf_overlay",
        cat: "Performance",
        label: "Performance overlay",
        desc: "Shows a compact FPS, frame-time, 3D resolution scale, GPU info, and memory HUD in the top-left of the viewport.",
        env: "RUSTUDIO_PERF_OVERLAY",
        kind: OptKind::Bool,
    },
    Opt { key: "fps", cat: "Performance", label: "Editor frame limit", desc: "Limits scheduled editor and playtest redraws. Input and window changes can redraw immediately.", env: "RUSTUDIO_PERF_FPS", kind: OptKind::Choice(FPS_PRESETS) },
    Opt { key: "present", cat: "Performance", label: "Presentation", desc: "Uncapped (Max FPS) disables vsync wait (Immediate / Mailbox when supported, safe FIFO fallback) to push every possible frame. Low latency shows each finished frame at the next screen refresh without waiting for one, like Studio, and paces redraws to the frame limit. Wait for vsync blocks each frame on the refresh. Applies after a restart.", env: "RUSTUDIO_PERF_PRESENT", kind: OptKind::Choice(&[("novsync", "Uncapped (Max FPS)"), ("mailbox", "Low latency"), ("fifo", "Wait for vsync")]) },
    Opt { key: "idle", cat: "Performance", label: "Idle grass animation", desc: "Pauses grass animation redraws while the editor is idle.", env: "RUSTUDIO_PERF_IDLE", kind: OptKind::Choice(&[("animate", "Animate"), ("pause", "Pause when idle")]) },
    Opt { key: "background", cat: "Performance", label: "Hidden window", desc: "Keeps a running playtest and Team Create going while the window is on another workspace or minimized, without drawing (as Studio does behind other windows). Pause freezes them until the window shows again.", env: "RUSTUDIO_PERF_BACKGROUND", kind: OptKind::Choice(&[("run", "Keep running"), ("pause", "Pause")]) },
    Opt {
        key: "mobile_floating_windows",
        cat: "Interface",
        label: "Floating tool windows",
        desc: "Opens Explorer, Properties, Toolbox, and other panels as draggable floating windows over the viewport instead of docked sidebars. On by default on Android.",
        env: "RUSTUDIO_FLOATING_WINDOWS",
        kind: OptKind::Bool,
    },
    Opt {
        key: "editor_joystick",
        cat: "Interface",
        label: "On-screen movement joystick",
        desc: "Shows a touch thumbstick in the viewport for camera and character movement. On by default on Android.",
        env: "RUSTUDIO_EDITOR_JOYSTICK",
        kind: OptKind::Bool,
    },
    Opt {
        key: "show_view_selector",
        cat: "Interface",
        label: "Viewport orientation cube",
        desc: "Shows the 3D orientation cube (View Selector) in the top-right corner of the viewport.",
        env: "RUSTUDIO_VIEW_SELECTOR",
        kind: OptKind::Bool,
    },
    Opt {
        key: "ui_scale",
        cat: "Interface",
        label: "Editor UI size",
        desc: "Scales menus, ribbon, and tool panels (50%–200%). Auto picks a size for your screen DPI.",
        env: "RUSTUDIO_UI_SCALE",
        kind: OptKind::Choice(&[
            ("auto", "Auto"),
            ("50", "50%"),
            ("60", "60%"),
            ("70", "70%"),
            ("75", "75%"),
            ("85", "85%"),
            ("100", "100%"),
            ("115", "115%"),
            ("125", "125%"),
            ("140", "140%"),
            ("150", "150%"),
            ("175", "175%"),
            ("200", "200%"),
        ]),
    },
    Opt {
        key: "virtual_mouse",
        cat: "Interface",
        label: "Virtual mouse pointer",
        desc: "Shows a draggable on-screen touchpad with LMB/RMB/MMB buttons and a virtual mouse cursor.",
        env: "RUSTUDIO_VIRTUAL_MOUSE",
        kind: OptKind::Bool,
    },
    Opt {
        key: "virtual_mouse_sensitivity",
        cat: "Interface",
        label: "Virtual mouse sensitivity",
        desc: "Pointer movement speed multiplier for the on-screen virtual touchpad.",
        env: "RUSTUDIO_VIRTUAL_MOUSE_SENSITIVITY",
        kind: OptKind::Choice(&[
            ("0.5x", "0.5x"),
            ("0.75x", "0.75x"),
            ("1.0x", "1.0x"),
            ("1.25x", "1.25x"),
            ("1.5x", "1.5x"),
            ("2.0x", "2.0x"),
        ]),
    },
    Opt {
        key: "virtual_mouse_auto_hide",
        cat: "Interface",
        label: "Auto-hide virtual mouse",
        desc: "Automatically hides the on-screen virtual touchpad while a physical mouse or the soft keyboard is active.",
        env: "RUSTUDIO_VIRTUAL_MOUSE_AUTO_HIDE",
        kind: OptKind::Bool,
    },
    Opt {
        key: "virtual_mouse_tap_click",
        cat: "Interface",
        label: "Virtual mouse tap to click",
        desc: "Single-finger tap on the virtual touchpad emits a left click.",
        env: "RUSTUDIO_VIRTUAL_MOUSE_TAP_CLICK",
        kind: OptKind::Bool,
    },
    Opt {
        key: "virtual_mouse_double_tap_drag",
        cat: "Interface",
        label: "Virtual mouse double-tap drag",
        desc: "Tap, then tap and hold on the virtual touchpad to drag with the left mouse button held.",
        env: "RUSTUDIO_VIRTUAL_MOUSE_DOUBLE_TAP_DRAG",
        kind: OptKind::Bool,
    },
    Opt {
        key: "virtual_mouse_two_finger_rmb",
        cat: "Interface",
        label: "Virtual mouse two-finger right-click",
        desc: "Quickly tap the virtual touchpad with two fingers to emit a right click.",
        env: "RUSTUDIO_VIRTUAL_MOUSE_TWO_FINGER_RMB",
        kind: OptKind::Bool,
    },
    Opt {
        key: "virtual_mouse_natural_scroll",
        cat: "Interface",
        label: "Virtual mouse natural scrolling",
        desc: "Reverses two-finger scroll direction on the virtual touchpad.",
        env: "RUSTUDIO_VIRTUAL_MOUSE_NATURAL_SCROLL",
        kind: OptKind::Bool,
    },
    Opt {
        key: "virtual_mouse_scroll_speed",
        cat: "Interface",
        label: "Virtual mouse scroll speed",
        desc: "Two-finger scroll speed multiplier for the on-screen virtual touchpad.",
        env: "RUSTUDIO_VIRTUAL_MOUSE_SCROLL_SPEED",
        kind: OptKind::Choice(&[
            ("0.5x", "0.5x"),
            ("0.75x", "0.75x"),
            ("1.0x", "1.0x"),
            ("1.5x", "1.5x"),
            ("2.0x", "2.0x"),
        ]),
    },
    Opt {
        key: "virtual_mouse_opacity",
        cat: "Interface",
        label: "Virtual mouse opacity",
        desc: "Transparency of the on-screen virtual touchpad overlay (25%–100%, default 90%).",
        env: "RUSTUDIO_VIRTUAL_MOUSE_OPACITY",
        kind: OptKind::IntRange { min: 25, max: 100, suffix: "%" },
    },
    Opt {
        key: "virtual_mouse_reset_layout",
        cat: "Interface",
        label: "Virtual mouse layout",
        desc: "Restores the on-screen virtual touchpad to its default position, size, and expanded state.",
        env: "",
        kind: OptKind::Action { button: "Reset Position & Size" },
    },
    Opt {
        key: "display_cutout_mode",
        cat: "Interface",
        label: "Display cutout mode",
        desc: "Controls how the app frames around Android punch-hole cameras and notches.",
        env: "RUSTUDIO_DISPLAY_CUTOUT_MODE",
        kind: OptKind::Choice(&[
            ("safe_pad", "Extend & pad UI (Recommended)"),
            ("avoid", "Avoid cutout (letterbox)"),
            ("fullscreen_ignore", "Full bleed (ignore cutout)"),
        ]),
    },
    Opt {
        key: "camera_sensitivity",
        cat: "Camera",
        label: "Camera sensitivity",
        desc: "Scales viewport camera mouse look speed (right-drag and Alt-drag orbit). Lower this if a high-DPI mouse feels too sensitive. 1.00 matches Studio.",
        env: "RUSTUDIO_CAMERA_SENSITIVITY",
        kind: OptKind::Float {
            default: CAMERA_SENSITIVITY_DEFAULT,
            min: CAMERA_SENSITIVITY_MIN,
            max: CAMERA_SENSITIVITY_MAX,
            slider_min: 0.05,
            slider_max: 4.0,
            log: true,
        },
    },
    Opt {
        key: "play_mouse_sensitivity",
        cat: "Camera",
        label: "Playtest mouse sensitivity",
        desc: "Scales raw mouse look input during Play (multiplies Roblox's in-game Camera Sensitivity). Lower this if a high-DPI mouse feels too fast in Play. 1.00 matches Studio.",
        env: "RUSTUDIO_PLAY_MOUSE_SENSITIVITY",
        kind: OptKind::Float {
            default: CAMERA_SENSITIVITY_DEFAULT,
            min: CAMERA_SENSITIVITY_MIN,
            max: CAMERA_SENSITIVITY_MAX,
            slider_min: 0.05,
            slider_max: 4.0,
            log: true,
        },
    },
    Opt {
        key: "camera_invert_y",
        cat: "Camera",
        label: "Invert camera Y",
        desc: "Inverts vertical mouse look when right-dragging or Alt-dragging in the editor viewport.",
        env: "RUSTUDIO_CAMERA_INVERT_Y",
        kind: OptKind::Bool,
    },
    Opt {
        key: "solver",
        cat: "Physics",
        label: "Physics solver",
        desc: "Studio solver matches Roblox; Legacy (rapier) is the old physics, for places the Studio solver doesn't cover yet. Takes effect at the next Play.",
        env: "RUSTUDIO_SOLVER",
        kind: OptKind::Choice(SOLVERS),
    },
    Opt {
        key: "spin_guard",
        cat: "Physics",
        label: "Spin guard",
        desc: "Stops thin fast-spinning parts gaining speed without limit; off gives Studio's exact rotation step. Studio solver only. Next Play.",
        env: "RUSTUDIO_SOLVER_GYRO_GUARD",
        kind: OptKind::Bool,
    },
    Opt {
        key: "client_link",
        cat: "Physics",
        label: "Client loose parts react to the character",
        desc: "Parts simulated on the client get pushed by your character during Play. Next Play.",
        env: "RUSTUDIO_NO_CLIENT_LINK",
        kind: OptKind::Bool,
    },
    Opt {
        key: "classic_death_sound",
        cat: "Assets",
        label: "Classic death sound",
        desc: "Downloads the classic \"oof\" once from Roblox's CDN and plays it for the death sound; off plays Studio's replacement.",
        env: "RUSTUDIO_NO_STUDIO_FETCH",
        kind: OptKind::Bool,
    },
    Opt {
        key: "local_assets",
        cat: "Assets",
        label: "Local asset folder",
        desc: "A folder of <id> or <id>.<ext> files, used only when Roblox's copy of an asset can't be fetched. Empty = off.",
        env: "RUSTUDIO_LOCAL_ASSETS",
        kind: OptKind::Path,
    },
    Opt {
        key: "live_data",
        cat: "Data",
        label: "Use live DataStores",
        desc: "Off: in a published place, saves made while playing stay in memory and are thrown away when Play stops. On: Play reads and writes the place's real DataStores, MemoryStores and Messaging, like Studio with API access enabled. Next Play.",
        env: "RUSTUDIO_LIVE_DATA",
        kind: OptKind::Bool,
    },
    Opt {
        key: "core_scripts",
        cat: "Play",
        label: "Roblox's CoreScripts",
        desc: "Play runs Roblox's own CoreScripts and CorePackages from Studio's data model patch (in-game chat, top bar, player list and escape menu) when installed, falling back to rustudio's built-in UI when absent or turned off. Next Play.",
        env: "RUSTUDIO_CORE_SCRIPTS",
        kind: OptKind::Bool,
    },
    Opt {
        key: "builtin_plugins",
        cat: "Plugins",
        label: "Roblox's built-in plugins (experimental)",
        desc: "Loads Roblox Studio's own built-in plugins from Studio's BuiltInPlugins folder in Edit mode when installed. Off by default. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_PLUGINS",
        kind: OptKind::Bool,
    },
    Opt {
        key: "builtin_toolbox",
        cat: "Plugins",
        label: "Toolbox",
        desc: "Use rustudio's native Toolbox or Roblox's built-in Toolbox plugin. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_TOOLBOX",
        kind: OptKind::Choice(TOOL_IMPLS),
    },
    Opt {
        key: "builtin_terrain_editor",
        cat: "Plugins",
        label: "Terrain Editor",
        desc: "Use rustudio's native Terrain Editor or Roblox's built-in TerrainEditor plugin. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_TERRAIN_EDITOR",
        kind: OptKind::Choice(TOOL_IMPLS),
    },
    Opt {
        key: "builtin_draggers",
        cat: "Plugins",
        label: "Select / Move / Scale / Rotate",
        desc: "Use rustudio's native viewport tools or Roblox's built-in Select, Move, Scale and Rotate dragger plugins. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_DRAGGERS",
        kind: OptKind::Choice(TOOL_IMPLS),
    },
    Opt {
        key: "builtin_view_selector",
        cat: "Plugins",
        label: "View cube",
        desc: "Use rustudio's native viewport orientation cube or Roblox's built-in ViewSelector plugin. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_VIEW_SELECTOR",
        kind: OptKind::Choice(TOOL_IMPLS),
    },
    Opt {
        key: "builtin_rig_builder",
        cat: "Plugins",
        label: "Character / Rig Builder",
        desc: "Use rustudio's native Character builder or Roblox's built-in RigGenerator plugin. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_RIG_BUILDER",
        kind: OptKind::Choice(TOOL_IMPLS),
    },
    Opt {
        key: "builtin_material_picker",
        cat: "Plugins",
        label: "Material Picker",
        desc: "Use rustudio's native Material picker or Roblox's built-in MaterialPicker plugin. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_MATERIAL_PICKER",
        kind: OptKind::Choice(TOOL_IMPLS),
    },
    Opt {
        key: "builtin_animation_editor",
        cat: "Plugins",
        label: "Animation Editor",
        desc: "Use rustudio's native Animation Editor or Roblox's built-in AnimationClipEditor plugin. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_ANIMATION_EDITOR",
        kind: OptKind::Choice(TOOL_IMPLS),
    },
    Opt {
        key: "builtin_ui_editor",
        cat: "Plugins",
        label: "UI Editor",
        desc: "Use rustudio's native 2D GUI gizmos or Roblox's built-in UIEditor plugin. Applies when opening a place or restarting.",
        env: "RUSTUDIO_BUILTIN_UI_EDITOR",
        kind: OptKind::Choice(TOOL_IMPLS),
    },
    Opt {
        key: "project_any_path",
        cat: "Projects",
        label: "Let project files reach outside their repository",
        desc: "Off: a project file's $path, symlinks and write-back stay inside the git repository the project file is in (its folder when it isn't in one), so a downloaded project can't read or overwrite other files on your computer. On: any path the project names is used, as in Rojo. Applies the next time a project opens.",
        env: "RUSTUDIO_PROJECT_ANY_PATH",
        kind: OptKind::Bool,
    },
    Opt {
        key: "autosave_enabled",
        cat: "Auto-Save",
        label: "Auto-Save enabled",
        desc: "Automatically saves per-place crash-recovery snapshots for dirty Roblox Cloud and local places in the background.",
        env: "RUSTUDIO_AUTOSAVE",
        kind: OptKind::Bool,
    },
    Opt {
        key: "autosave_interval_secs",
        cat: "Auto-Save",
        label: "Auto-Save interval",
        desc: "Seconds between background auto-save snapshots (3–300s, default 10s).",
        env: "RUSTUDIO_AUTOSAVE_INTERVAL",
        kind: OptKind::IntRange { min: 3, max: 300, suffix: "s" },
    },
    Opt {
        key: "debug_logging",
        cat: "Diagnostics",
        label: "Debug logging",
        desc: "Records extra diagnostic lines for troubleshooting. Off by default on desktop; on by default on Android.",
        env: "RUSTUDIO_DEBUG_LOGGING",
        kind: OptKind::Bool,
    },
    Opt {
        key: "update_check",
        cat: "Updates",
        label: "Check for updates on start",
        desc: "Looks for a newer rustudio release on GitHub when rustudio starts. Takes effect at the next start.",
        env: "RUSTUDIO_NO_UPDATE_CHECK",
        kind: OptKind::Bool,
    },
];

pub fn opt(key: &str) -> &'static Opt {
    OPTS.iter().find(|o| o.key == key).expect("rustudio option")
}

// ------------------------------------------------------------------ store

struct Store {
    vals: Option<serde_json::Map<String, Value>>,
    file: Option<PathBuf>,
    dirty: Option<Instant>,
}

static STORE: RwLock<Store> = RwLock::new(Store { vals: None, file: None, dirty: None });

fn default_file() -> PathBuf {
    crate::paths::config().join("rustudio").join("rustudio-settings.json")
}

/// Which file a run reads, if any: `persist` (a run a person drives) gives
/// the user's file, `RUSTUDIO_SETTINGS_FILE` an explicit one; never under
/// `RUSTUDIO_DETERMINISTIC`.
fn file_for(persist: bool, deterministic: bool, explicit: Option<PathBuf>) -> Option<PathBuf> {
    if deterministic {
        return None;
    }
    explicit.or_else(|| persist.then(default_file))
}

/// Startup (main): loads the saved options for runs a person drives.
pub fn init(persist: bool) {
    let file = file_for(
        persist,
        std::env::var_os("RUSTUDIO_DETERMINISTIC").is_some(),
        std::env::var_os("RUSTUDIO_SETTINGS_FILE").map(PathBuf::from),
    );
    let Some(f) = file else { return };
    let vals = std::fs::read_to_string(&f)
        .ok()
        .and_then(|t| match serde_json::from_str::<serde_json::Map<String, Value>>(&t) {
            Ok(m) => Some(m),
            Err(e) => {
                eprintln!("rustudio: ignoring {}: {e}", f.display());
                None
            }
        })
        .unwrap_or_default();
    let mut s = STORE.write().unwrap();
    s.vals = Some(vals);
    s.file = Some(f);
    SETTINGS_GEN.fetch_add(1, std::sync::atomic::Ordering::Release);
}

static SETTINGS_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn saved(key: &str) -> Option<Value> {
    STORE.read().unwrap().vals.as_ref()?.get(key).cloned()
}

/// A saved value that isn't one of the dialog's options (the profiler's
/// settings and layout keep a JSON object each).
pub fn saved_value(key: &str) -> Option<Value> {
    saved(key)
}

/// The dialog: a new value (None = back to the default). Kept in memory for
/// any run; written only when a file was loaded.
pub fn set(key: &str, v: Option<Value>) {
    let mut s = STORE.write().unwrap();
    let vals = s.vals.get_or_insert_with(Default::default);
    let changed = match v {
        Some(v) => vals.insert(key.to_string(), v.clone()).as_ref() != Some(&v),
        None => vals.remove(key).is_some(),
    };
    if changed {
        s.dirty = Some(Instant::now());
        SETTINGS_GEN.fetch_add(1, std::sync::atomic::Ordering::Release);
    }
}

pub fn flush() {
    let (file, text) = {
        let mut s = STORE.write().unwrap();
        if s.dirty.take().is_none() {
            return;
        }
        let Some(f) = s.file.clone() else { return };
        (f, serde_json::to_string_pretty(&Value::Object(s.vals.clone().unwrap_or_default())).unwrap_or_default())
    };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = file.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, &file);
    }
}

pub fn tick() {
    let due = STORE.read().unwrap().dirty.is_some_and(|t| t.elapsed().as_secs_f32() > 0.5);
    if due {
        flush();
    }
}

// ------------------------------------------------------------------ resolution (env > saved > default)

fn env(name: &str) -> Option<String> {
    std::env::var_os(name).map(|v| v.to_string_lossy().into_owned())
}

pub const CAMERA_SENSITIVITY_DEFAULT: f32 = 1.0;
pub const CAMERA_SENSITIVITY_MIN: f32 = 0.01;
pub const CAMERA_SENSITIVITY_MAX: f32 = 10.0;

/// Parses a positive numeric multiplier ("0.25", "0.25x", "25%") clamped to `[min, max]`.
pub fn parse_float(raw: &str, min: f32, max: f32) -> Option<f32> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let val = if let Some(pct) = t.strip_suffix('%') {
        pct.trim().parse::<f32>().ok()? / 100.0
    } else {
        t.trim_end_matches(|c: char| c == 'x' || c == 'X')
            .trim()
            .parse::<f32>()
            .ok()?
    };
    (val.is_finite() && val > 0.0).then(|| val.clamp(min, max))
}

pub fn format_float(v: f32) -> String {
    format!("{v:.2}")
}

pub fn resolve_float(env: Option<&str>, saved: Option<&Value>, default: f32, min: f32, max: f32) -> f32 {
    if let Some(raw) = env {
        return parse_float(raw, min, max).unwrap_or(default);
    }
    if let Some(v) = saved {
        if let Some(n) = v.as_f64() {
            let f = n as f32;
            if f.is_finite() && f > 0.0 {
                return f.clamp(min, max);
            }
        } else if let Some(s) = v.as_str() {
            if let Some(f) = parse_float(s, min, max) {
                return f;
            }
        }
    }
    default
}

pub fn resolve_bool_off_default(env: Option<&str>, saved: Option<&Value>) -> bool {
    match env {
        Some(v) => {
            let v = v.trim();
            v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on")
        }
        None => saved.and_then(Value::as_bool).unwrap_or(false),
    }
}

pub fn resolve_bool_on_default(env: Option<&str>, saved: Option<&Value>) -> bool {
    match env {
        Some(v) => {
            let v = v.trim();
            !(v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off"))
        }
        None => saved.and_then(Value::as_bool).unwrap_or(true),
    }
}

pub fn camera_sensitivity() -> f32 {
    resolve_float(
        env("RUSTUDIO_CAMERA_SENSITIVITY").as_deref(),
        saved("camera_sensitivity").as_ref(),
        CAMERA_SENSITIVITY_DEFAULT,
        CAMERA_SENSITIVITY_MIN,
        CAMERA_SENSITIVITY_MAX,
    )
}

pub fn play_mouse_sensitivity() -> f32 {
    resolve_float(
        env("RUSTUDIO_PLAY_MOUSE_SENSITIVITY").as_deref(),
        saved("play_mouse_sensitivity").as_ref(),
        CAMERA_SENSITIVITY_DEFAULT,
        CAMERA_SENSITIVITY_MIN,
        CAMERA_SENSITIVITY_MAX,
    )
}

pub fn camera_invert_y() -> bool {
    resolve_bool_off_default(
        env("RUSTUDIO_CAMERA_INVERT_Y").as_deref(),
        saved("camera_invert_y").as_ref(),
    )
}

pub fn debug_logging() -> bool {
    if cfg!(target_os = "android") {
        return resolve_bool_on_default(
            env("RUSTUDIO_DEBUG_LOGGING").as_deref(),
            saved("debug_logging").as_ref(),
        );
    }
    resolve_bool_off_default(
        env("RUSTUDIO_DEBUG_LOGGING").as_deref(),
        saved("debug_logging").as_ref(),
    )
}

pub fn set_float(key: &str, v: f32, default: f32, min: f32, max: f32) {
    if !v.is_finite() {
        return;
    }
    let clamped = v.clamp(min, max);
    let rounded = ((clamped as f64) * 10_000.0).round() / 10_000.0;
    let keep = (rounded - default as f64).abs() > 1e-4;
    set(key, keep.then(|| serde_json::json!(rounded)));
}

/// The solver: `RUSTUDIO_SOLVER` (as before: unset/empty/studio, rapier,
/// studio-nextgen; anything else studio with a note), then saved, then studio.
pub fn resolve_solver(env: Option<&str>, saved: Option<&Value>) -> SolverKind {
    match env {
        Some("studio") | Some("") => SolverKind::Studio,
        Some("studio-nextgen") => SolverKind::StudioNextGen,
        Some("rapier") => SolverKind::Rapier,
        Some(other) => {
            eprintln!("RUSTUDIO_SOLVER={other:?}: unknown (studio|rapier|studio-nextgen), using studio");
            SolverKind::Studio
        }
        None => match saved.and_then(Value::as_str) {
            Some("rapier") => SolverKind::Rapier,
            _ => SolverKind::Studio,
        },
    }
}

/// Spin guard: `RUSTUDIO_SOLVER_GYRO_GUARD=off|0` turns it off (any other
/// value leaves it on, as before), then saved, then on.
pub fn resolve_spin_guard(env: Option<&str>, saved: Option<&Value>) -> bool {
    match env {
        Some(v) => !(v == "off" || v == "0"),
        None => saved.and_then(Value::as_bool).unwrap_or(true),
    }
}

/// An on/off option whose env variable, when present at all, turns it off.
pub fn resolve_off_switch(env_present: bool, saved: Option<&Value>, default: bool) -> bool {
    if env_present {
        false
    } else {
        saved.and_then(Value::as_bool).unwrap_or(default)
    }
}

/// Local asset folder: `RUSTUDIO_LOCAL_ASSETS` when set (empty = off), then
/// saved, then off.
pub fn resolve_local_assets(env: Option<&str>, saved: Option<&Value>) -> Option<PathBuf> {
    let p = match env {
        Some(p) => p.to_string(),
        None => saved.and_then(Value::as_str).unwrap_or("").trim().to_string(),
    };
    (!p.is_empty()).then(|| PathBuf::from(p))
}

pub fn solver_now() -> SolverKind {
    resolve_solver(env("RUSTUDIO_SOLVER").as_deref(), saved("solver").as_ref())
}

pub fn spin_guard_now() -> bool {
    resolve_spin_guard(env("RUSTUDIO_SOLVER_GYRO_GUARD").as_deref(), saved("spin_guard").as_ref())
}

/// Live cloud data in a published place: `RUSTUDIO_LIVE_DATA` when set (only
/// "1" means live, as before), then saved, then off.
pub fn resolve_live_data(env: Option<&str>, saved: Option<&Value>) -> bool {
    match env {
        Some(v) => v == "1",
        None => saved.and_then(Value::as_bool).unwrap_or(false),
    }
}

/// Project paths outside the project's repository: `RUSTUDIO_PROJECT_ANY_PATH=1`
/// when set, then saved, then off (project.rs `bound`).
pub fn project_any_path() -> bool {
    match env("RUSTUDIO_PROJECT_ANY_PATH") {
        Some(v) => v == "1",
        None => saved("project_any_path").and_then(|v| v.as_bool()).unwrap_or(false),
    }
}

pub fn live_data_now() -> bool {
    resolve_live_data(env("RUSTUDIO_LIVE_DATA").as_deref(), saved("live_data").as_ref())
}

pub fn client_link_now() -> bool {
    resolve_off_switch(env("RUSTUDIO_NO_CLIENT_LINK").is_some(), saved("client_link").as_ref(), true)
}

/// Fetch the classic death sound: off under `RUSTUDIO_NO_STUDIO_FETCH`.
pub fn classic_death_sound_fetch() -> bool {
    resolve_off_switch(env("RUSTUDIO_NO_STUDIO_FETCH").is_some(), saved("classic_death_sound").as_ref(), true)
}

/// Play the classic death sound once fetched. `RUSTUDIO_NO_STUDIO_FETCH`
/// only stops downloads (as before), so with it set a fetched file still plays.
pub fn classic_death_sound_use() -> bool {
    env("RUSTUDIO_NO_STUDIO_FETCH").is_some() || saved("classic_death_sound").and_then(|v| v.as_bool()).unwrap_or(true)
}

/// The GitHub release check at start (`RUSTUDIO_UI_SHOTS` keeps it off too).
pub fn update_check() -> bool {
    env("RUSTUDIO_UI_SHOTS").is_none()
        && resolve_off_switch(env("RUSTUDIO_NO_UPDATE_CHECK").is_some(), saved("update_check").as_ref(), true)
        && studio_flag("Studio", "AutoUpdateEnabled", true)
}

pub fn local_assets() -> Option<PathBuf> {
    resolve_local_assets(env("RUSTUDIO_LOCAL_ASSETS").as_deref(), saved("local_assets").as_ref())
}

/// Roblox's CoreScripts in Play (core_scripts.rs): `RUSTUDIO_CORE_SCRIPTS`
/// when set (`0` / `false` / `off` turns them off; any other value turns them
/// on), then saved, then on by default (falling back silently to native UI when
/// Studio's DataModelPatch.rbxm is not installed).
pub fn resolve_core_scripts(env: Option<&str>, saved: Option<&Value>) -> bool {
    match env {
        Some(v) => !(v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off")),
        None => saved.and_then(Value::as_bool).unwrap_or(true),
    }
}

pub fn core_scripts() -> bool {
    resolve_core_scripts(env("RUSTUDIO_CORE_SCRIPTS").as_deref(), saved("core_scripts").as_ref())
}

/// True only when the user explicitly forced CoreScripts on via
/// `RUSTUDIO_CORE_SCRIPTS=1` (so missing `DataModelPatch.rbxm` reports an error
/// instead of silently falling back to the native UI).
pub fn core_scripts_forced() -> bool {
    matches!(env("RUSTUDIO_CORE_SCRIPTS").as_deref(), Some(v) if !(v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off")))
}

/// Roblox Studio's built-in plugins (experimental): `RUSTUDIO_BUILTIN_PLUGINS`
/// when set (`""` / `0` / `false` / `off` turns them off; `1` / `true` / `on`
/// or a comma-separated list of plugin names turns them on), then saved, then
/// off by default.
pub fn resolve_builtin_plugins(env: Option<&str>, saved: Option<&Value>) -> bool {
    match env {
        Some(v) => {
            let v = v.trim();
            !(v.is_empty() || v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off"))
        }
        None => saved.and_then(Value::as_bool).unwrap_or(false),
    }
}

pub fn builtin_plugins() -> bool {
    resolve_builtin_plugins(env("RUSTUDIO_BUILTIN_PLUGINS").as_deref(), saved("builtin_plugins").as_ref())
}

/// Implementation choice for a duplicated tool: env var (`rustudio`|`roblox`,
/// also `native`/`0`/`false` and `plugin`/`1`/`true`), then saved, then
/// `ToolImpl::Rustudio`.
pub fn resolve_tool_impl(env: Option<&str>, saved: Option<&Value>) -> ToolImpl {
    match env {
        Some(v) => {
            let v = v.trim();
            if v.eq_ignore_ascii_case("roblox")
                || v.eq_ignore_ascii_case("plugin")
                || v == "1"
                || v.eq_ignore_ascii_case("true")
            {
                ToolImpl::Roblox
            } else if v.is_empty()
                || v.eq_ignore_ascii_case("rustudio")
                || v.eq_ignore_ascii_case("native")
                || v == "0"
                || v.eq_ignore_ascii_case("false")
            {
                ToolImpl::Rustudio
            } else {
                eprintln!("rustudio: unknown tool choice {v:?} (rustudio|roblox), using rustudio");
                ToolImpl::Rustudio
            }
        }
        None => match saved.and_then(Value::as_str) {
            Some(v) if v.eq_ignore_ascii_case("roblox") => ToolImpl::Roblox,
            _ => ToolImpl::Rustudio,
        },
    }
}

/// Configured choice for one duplicated tool (ignoring whether `builtin_plugins`
/// is on; used by the settings UI and `BuiltinToolChoices::from_settings`).
pub fn builtin_tool_impl(tool: BuiltinTool) -> ToolImpl {
    resolve_tool_impl(env(tool.env()).as_deref(), saved(tool.key()).as_ref())
}

/// Effective choice: true only when built-in plugins are enabled and this tool
/// is configured to use Roblox's plugin.
pub fn use_roblox_tool(tool: BuiltinTool) -> bool {
    builtin_plugins() && builtin_tool_impl(tool) == ToolImpl::Roblox
}

/// Optional comma-separated filter from `RUSTUDIO_BUILTIN_PLUGINS` (e.g.
/// `AlignmentTool,TerrainEditor`). Returns `None` when all built-in plugins
/// should load (`1` / `true` / `on` / saved setting).
pub fn builtin_plugins_filter() -> Option<Vec<String>> {
    let raw = env("RUSTUDIO_BUILTIN_PLUGINS")?;
    let v = raw.trim();
    if v.is_empty()
        || v == "0"
        || v == "1"
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("on")
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("all")
    {
        return None;
    }
    let list: Vec<String> = v
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    (!list.is_empty()).then_some(list)
}

// ------------------------------------------------------------------ latched per Play

/// 0 = not latched yet; otherwise 1 + value.
static SOLVER: AtomicU8 = AtomicU8::new(0);
static SPIN_GUARD: AtomicU8 = AtomicU8::new(0);
static CLIENT_LINK: AtomicU8 = AtomicU8::new(0);
static LIVE_DATA: AtomicU8 = AtomicU8::new(0);

fn latched<T: Copy>(cell: &AtomicU8, now: impl Fn() -> T, enc: impl Fn(T) -> u8, dec: impl Fn(u8) -> T) -> T {
    match cell.load(Ordering::Relaxed) {
        0 => {
            let v = now();
            // (First reader wins; a latch_for_play racing it stores the same.)
            let _ = cell.compare_exchange(0, enc(v) + 1, Ordering::Relaxed, Ordering::Relaxed);
            dec(cell.load(Ordering::Relaxed) - 1)
        }
        n => dec(n - 1),
    }
}

fn enc_solver(k: SolverKind) -> u8 {
    match k {
        SolverKind::Studio => 0,
        SolverKind::Rapier => 1,
        SolverKind::StudioNextGen => 2,
    }
}

fn dec_solver(n: u8) -> SolverKind {
    match n {
        1 => SolverKind::Rapier,
        2 => SolverKind::StudioNextGen,
        _ => SolverKind::Studio,
    }
}

/// The solver of this Play session (crate::solver::kind()).
pub fn solver() -> SolverKind {
    latched(&SOLVER, solver_now, enc_solver, dec_solver)
}

pub fn spin_guard() -> bool {
    latched(&SPIN_GUARD, spin_guard_now, u8::from, |n| n != 0)
}

/// Live DataStores for this Play session (domains::data::local_mode_for).
pub fn live_data() -> bool {
    latched(&LIVE_DATA, live_data_now, u8::from, |n| n != 0)
}

pub fn client_link() -> bool {
    latched(&CLIENT_LINK, client_link_now, u8::from, |n| n != 0)
}

/// Studio Settings values read from below the studio crate: `physics` (solver
/// AllowSleep) and `play` (Clear Output On Start) ask here instead of
/// importing src/studio_settings.rs. The studio crate installs the reader at
/// start-up (`studio_settings::init`); with none installed, `or` stands.
static STUDIO_FLAG: std::sync::OnceLock<fn(&str, &str) -> Option<bool>> = std::sync::OnceLock::new();

pub fn studio_flag(class: &str, prop: &str, or: bool) -> bool {
    match STUDIO_FLAG.get().and_then(|read| read(class, prop)) {
        Some(b) => b,
        None => or,
    }
}

/// Installs `studio_flag`'s reader, once (studio_settings::init).
pub fn install_studio_flag(read: fn(&str, &str) -> Option<bool>) {
    let _ = STUDIO_FLAG.set(read);
}

/// Play start, before the physics is built: re-reads the options the
/// physics keeps for a whole session. Returns the solver.
pub fn latch_for_play() -> SolverKind {
    let k = solver_now();
    SOLVER.store(enc_solver(k) + 1, Ordering::Relaxed);
    SPIN_GUARD.store(u8::from(spin_guard_now()) + 1, Ordering::Relaxed);
    CLIENT_LINK.store(u8::from(client_link_now()) + 1, Ordering::Relaxed);
    LIVE_DATA.store(u8::from(live_data_now()) + 1, Ordering::Relaxed);
    k
}

// ------------------------------------------------------------------ the dialog's view

/// The env variable overriding an option, if one is set.
pub fn overridden_by(o: &Opt) -> Option<&'static str> {
    if !o.env.is_empty() && env(o.env).is_some() {
        return Some(o.env);
    }
    if o.key == "update_check" && env("RUSTUDIO_UI_SHOTS").is_some() {
        return Some("RUSTUDIO_UI_SHOTS");
    }
    None
}

/// Options read once at startup (or when a place opens): changing one shows
/// "Restart" beside its label until the app restarts.
const RESTART_KEYS: &[&str] = &["graphics_api", "present", "builtin_plugins"];

static FIRST_SHOWN: std::sync::Mutex<Option<std::collections::HashMap<&'static str, String>>> =
    std::sync::Mutex::new(None);

/// The option was changed this run and only takes effect after a restart.
pub fn restart_pending(o: &Opt) -> bool {
    if !RESTART_KEYS.contains(&o.key) {
        return false;
    }
    let now = match shown(o) {
        Shown::Bool(b) => b.to_string(),
        Shown::Choice(n) => n.to_string(),
        Shown::Path(p) => p,
        Shown::Int(n) => n.to_string(),
        Shown::Float(f) => format_float(f),
        Shown::Action => String::new(),
    };
    let mut first = FIRST_SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    let first = first.get_or_insert_with(Default::default).entry(o.key).or_insert_with(|| now.clone());
    *first != now
}

/// What the row shows now (the effective value, env included).
pub enum Shown {
    Bool(bool),
    Choice(usize),
    Float(f32),
    Path(String),
    Int(u64),
    Action,
}

static WEAK_GPU: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Optional Studio Settings > Rendering > Editor Quality Level override:
/// 255 = unset (use rustudio quality preset), 0 = Automatic, 1..=21 = Level 1..21.
static EDIT_QUALITY_LEVEL: AtomicU8 = AtomicU8::new(255);

pub fn set_edit_quality_level(level: Option<u8>) {
    EDIT_QUALITY_LEVEL.store(level.map_or(255, |l| l.min(21)), Ordering::Relaxed);
}

pub fn edit_quality_level() -> Option<u8> {
    let v = EDIT_QUALITY_LEVEL.load(Ordering::Relaxed);
    (v <= 21).then_some(v)
}

/// Weak-GPU mode (rustudio-render gpu_caps.rs: software adapters, OpenGL,
/// old Intel graphics, RUSTUDIO_LOWEND=1): Graphics quality defaults to
/// Automatic, which then starts at its lowest level.
pub fn set_weak_gpu(on: bool) {
    WEAK_GPU.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn weak_gpu() -> bool {
    WEAK_GPU.load(std::sync::atomic::Ordering::Relaxed)
}

/// A Performance row's default when nothing is saved or set.
fn choice_default(key: &str) -> Option<&'static str> {
    choice_default_for(key, weak_gpu(), cfg!(target_os = "android"))
}

/// Android defaults leave GPU and memory headroom for mobile hardware; the
/// values remain ordinary defaults, so environment and saved user choices
/// continue to take precedence.
fn choice_default_for(key: &str, _weak: bool, android: bool) -> Option<&'static str> {
    match key {
        "quality" => Some(if android { "automatic" } else { "custom" }),
        "resolution" if android => Some("75"),
        "detail" | "texture_quality" if android => Some("low"),
        "fps" if android => Some("30"),
        "present" => Some(if android { "fifo" } else { "mailbox" }),
        "virtual_mouse_sensitivity" => Some("1.0x"),
        "virtual_mouse_scroll_speed" => Some("1.0x"),
        "display_cutout_mode" => Some("safe_pad"),
        _ => None,
    }
}

/// Normalizes legacy saved/env choice values (e.g. `"manual"` -> `"custom"`
/// for `"quality"` when loading older `rustudio-settings.json` files).
pub fn normalize_choice_value<'a>(key: &str, value: &'a str) -> &'a str {
    let trimmed = value.trim();
    if key == "quality" && trimmed.eq_ignore_ascii_case("manual") {
        "custom"
    } else {
        trimmed
    }
}

fn resolve_choice_index(
    key: &str,
    items: &[(&str, &str)],
    env_val: Option<&str>,
    saved_val: Option<&str>,
    default_val: Option<&str>,
) -> usize {
    let raw = env_val.or(saved_val).or(default_val);
    if let Some(target) = raw.map(|v| normalize_choice_value(key, v)) {
        if let Some(idx) = items.iter().position(|(id, _)| id.eq_ignore_ascii_case(target)) {
            return idx;
        }
    }
    if let Some(def) = default_val {
        if let Some(idx) = items.iter().position(|(id, _)| *id == def) {
            return idx;
        }
    }
    0
}

pub fn performance_choice(key: &str) -> usize {
    thread_local! {
        static CACHE: std::cell::RefCell<(u64, Vec<(&'static str, usize)>)> =
            const { std::cell::RefCell::new((0, Vec::new())) };
    }
    let o = opt(key);
    let OptKind::Choice(items) = o.kind else { return 0 };
    let generation = SETTINGS_GEN.load(std::sync::atomic::Ordering::Acquire);
    let cached = CACHE.with(|c| {
        let mut b = c.borrow_mut();
        if b.0 != generation {
            b.0 = generation;
            b.1.clear();
            return None;
        }
        b.1.iter().find(|(k, _)| *k == o.key).map(|(_, v)| *v)
    });
    if let Some(idx) = cached {
        return idx;
    }
    let env_val = env(o.env);
    let saved_val = saved(key).and_then(|v| v.as_str().map(str::to_owned));
    let idx = resolve_choice_index(key, items, env_val.as_deref(), saved_val.as_deref(), choice_default(key));
    CACHE.with(|c| {
        let mut b = c.borrow_mut();
        if b.0 == generation {
            b.1.push((o.key, idx));
        }
    });
    idx
}

/// The selected choice's saved id for a Performance row ("50", "low", "off"),
/// so code reads the value it means rather than an index into the list.
pub fn performance_value(key: &str) -> &'static str {
    let o = opt(key);
    let OptKind::Choice(items) = o.kind else { return "" };
    items.get(performance_choice(key)).map_or("", |(id, _)| *id)
}

/// Generic boolean option resolver: `env` (`""` / `"0"` / `"false"` / `"off"` = false,
/// anything else = true), then `saved`, then `default`.
pub fn resolve_bool_opt(env: Option<&str>, saved: Option<&Value>, default: bool) -> bool {
    match env {
        Some(v) => {
            let v = v.trim();
            !(v.is_empty() || v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off"))
        }
        None => saved.and_then(Value::as_bool).unwrap_or(default),
    }
}

/// Parses a 3D resolution scale id (`"100"` -> `1.0`, `"90"` -> `0.9`,
/// `"80"` -> `0.8`, `"75"` -> `0.75`, `"67"` -> `0.67`, `"50"` -> `0.5`,
/// `"33"` -> `0.33`, `"25"` -> `0.25`). Invalid values default to `1.0`.
pub fn parse_resolution_scale(raw: &str) -> f32 {
    let trimmed = raw.trim().trim_end_matches('%').trim();
    match trimmed.parse::<f32>() {
        Ok(pct) if pct.is_finite() && pct > 0.0 => (pct / 100.0).clamp(0.25, 1.0),
        _ => 1.0,
    }
}

/// Current 3D viewport render-resolution scale (`0.25..=1.0`).
/// Scales only the 3D render target; UI and text remain at native display resolution.
pub fn render_resolution_scale() -> f32 {
    parse_resolution_scale(performance_value("resolution"))
}

pub fn set_render_resolution_scale(scale_id: &str) {
    set_choice("resolution", scale_id, "100");
}

pub fn quality_preset() -> &'static str {
    performance_value("quality")
}

pub fn set_quality_preset(preset_id: &str) {
    set_choice("quality", preset_id, "custom");
}

pub fn perf_overlay_enabled() -> bool {
    resolve_bool_opt(
        env("RUSTUDIO_PERF_OVERLAY").as_deref(),
        saved("perf_overlay").as_ref(),
        bool_default("perf_overlay"),
    )
}

pub fn set_perf_overlay_enabled(on: bool) {
    set_bool("perf_overlay", on);
}

pub fn mobile_floating_windows() -> bool {
    resolve_bool_opt(
        env("RUSTUDIO_FLOATING_WINDOWS").as_deref(),
        saved("mobile_floating_windows").as_ref(),
        bool_default("mobile_floating_windows"),
    )
}

pub fn set_mobile_floating_windows(on: bool) {
    set_bool("mobile_floating_windows", on);
}

pub fn joystick_enabled() -> bool {
    resolve_bool_opt(
        env("RUSTUDIO_EDITOR_JOYSTICK").as_deref(),
        saved("editor_joystick").as_ref(),
        bool_default("editor_joystick"),
    )
}

pub fn set_joystick_enabled(on: bool) {
    set_bool("editor_joystick", on);
}

static ICON_STYLE_CACHE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(255);

fn icon_style_to_u8(id: &str) -> u8 {
    match id {
        "classic" => 1,
        "monochrome" => 2,
        "pastel" => 3,
        "vibrant" => 4,
        _ => 0,
    }
}

fn u8_to_icon_style(v: u8) -> &'static str {
    match v {
        1 => "classic",
        2 => "monochrome",
        3 => "pastel",
        4 => "vibrant",
        _ => "default",
    }
}

pub fn icon_style() -> &'static str {
    let cached = ICON_STYLE_CACHE.load(std::sync::atomic::Ordering::Relaxed);
    if cached != 255 {
        return u8_to_icon_style(cached);
    }
    let val = saved("icon_style")
        .and_then(|v| v.as_str().map(icon_style_to_u8))
        .unwrap_or(0);
    ICON_STYLE_CACHE.store(val, std::sync::atomic::Ordering::Relaxed);
    u8_to_icon_style(val)
}

pub fn set_icon_style(id: &str) {
    let code = icon_style_to_u8(id);
    ICON_STYLE_CACHE.store(code, std::sync::atomic::Ordering::Relaxed);
    let canonical = u8_to_icon_style(code);
    set(
        "icon_style",
        (canonical != "default").then(|| Value::String(canonical.to_owned())),
    );
    flush();
}

pub fn show_view_selector() -> bool {
    resolve_bool_opt(
        env("RUSTUDIO_VIEW_SELECTOR").as_deref(),
        saved("show_view_selector").as_ref(),
        bool_default("show_view_selector"),
    )
}

pub fn set_show_view_selector(on: bool) {
    set_bool("show_view_selector", on);
}

pub fn virtual_mouse_enabled() -> bool {
    resolve_bool_opt(
        env("RUSTUDIO_VIRTUAL_MOUSE").as_deref(),
        saved("virtual_mouse").as_ref(),
        bool_default("virtual_mouse"),
    )
}

pub fn set_virtual_mouse_enabled(on: bool) {
    set_bool("virtual_mouse", on);
}

pub fn virtual_mouse_sensitivity_id() -> &'static str {
    performance_value("virtual_mouse_sensitivity")
}

pub fn virtual_mouse_sensitivity() -> f32 {
    let raw = virtual_mouse_sensitivity_id().trim().trim_end_matches(|c: char| c == 'x' || c == 'X');
    raw.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0).unwrap_or(1.0)
}

pub fn set_virtual_mouse_sensitivity(id: &str) {
    set_choice("virtual_mouse_sensitivity", id, "1.0x");
}

pub fn virtual_mouse_auto_hide() -> bool {
    resolve_bool_opt(
        env("RUSTUDIO_VIRTUAL_MOUSE_AUTO_HIDE").as_deref(),
        saved("virtual_mouse_auto_hide").as_ref(),
        bool_default("virtual_mouse_auto_hide"),
    )
}

pub fn set_virtual_mouse_auto_hide(on: bool) {
    set_bool("virtual_mouse_auto_hide", on);
}

pub fn virtual_mouse_tap_click() -> bool {
    resolve_bool_opt(
        env("RUSTUDIO_VIRTUAL_MOUSE_TAP_CLICK").as_deref(),
        saved("virtual_mouse_tap_click").as_ref(),
        bool_default("virtual_mouse_tap_click"),
    )
}

pub fn set_virtual_mouse_tap_click(on: bool) {
    set_bool("virtual_mouse_tap_click", on);
}

pub fn virtual_mouse_double_tap_drag() -> bool {
    resolve_bool_opt(
        env("RUSTUDIO_VIRTUAL_MOUSE_DOUBLE_TAP_DRAG").as_deref(),
        saved("virtual_mouse_double_tap_drag").as_ref(),
        bool_default("virtual_mouse_double_tap_drag"),
    )
}

pub fn set_virtual_mouse_double_tap_drag(on: bool) {
    set_bool("virtual_mouse_double_tap_drag", on);
}

pub fn virtual_mouse_two_finger_rmb() -> bool {
    resolve_bool_opt(
        env("RUSTUDIO_VIRTUAL_MOUSE_TWO_FINGER_RMB").as_deref(),
        saved("virtual_mouse_two_finger_rmb").as_ref(),
        bool_default("virtual_mouse_two_finger_rmb"),
    )
}

pub fn set_virtual_mouse_two_finger_rmb(on: bool) {
    set_bool("virtual_mouse_two_finger_rmb", on);
}

pub fn virtual_mouse_natural_scroll() -> bool {
    resolve_bool_opt(
        env("RUSTUDIO_VIRTUAL_MOUSE_NATURAL_SCROLL").as_deref(),
        saved("virtual_mouse_natural_scroll").as_ref(),
        bool_default("virtual_mouse_natural_scroll"),
    )
}

pub fn set_virtual_mouse_natural_scroll(on: bool) {
    set_bool("virtual_mouse_natural_scroll", on);
}

pub fn virtual_mouse_scroll_speed_id() -> &'static str {
    performance_value("virtual_mouse_scroll_speed")
}

pub fn virtual_mouse_scroll_speed() -> f32 {
    let raw = virtual_mouse_scroll_speed_id().trim().trim_end_matches(|c: char| c == 'x' || c == 'X');
    raw.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0).unwrap_or(1.0)
}

pub fn set_virtual_mouse_scroll_speed(id: &str) {
    set_choice("virtual_mouse_scroll_speed", id, "1.0x");
}

pub const VIRTUAL_MOUSE_OPACITY_DEFAULT: u64 = 90;
pub const VIRTUAL_MOUSE_OPACITY_MIN: u64 = 25;
pub const VIRTUAL_MOUSE_OPACITY_MAX: u64 = 100;

pub fn parse_virtual_mouse_opacity_pct(raw: &str) -> Option<u64> {
    let t = raw.trim().trim_end_matches(|c: char| c == '%' || c.is_whitespace());
    if let Ok(n) = t.parse::<u64>() {
        return Some(n.clamp(VIRTUAL_MOUSE_OPACITY_MIN, VIRTUAL_MOUSE_OPACITY_MAX));
    }
    let f: f64 = t.parse().ok()?;
    if f.is_finite() && f >= 0.0 {
        Some((f.round() as u64).clamp(VIRTUAL_MOUSE_OPACITY_MIN, VIRTUAL_MOUSE_OPACITY_MAX))
    } else {
        None
    }
}

pub fn virtual_mouse_opacity_pct() -> u64 {
    if let Some(raw) = env("RUSTUDIO_VIRTUAL_MOUSE_OPACITY") {
        if let Some(n) = parse_virtual_mouse_opacity_pct(&raw) {
            return n;
        }
    }
    if let Some(val) = saved("virtual_mouse_opacity") {
        if let Some(n) = val.as_u64() {
            return n.clamp(VIRTUAL_MOUSE_OPACITY_MIN, VIRTUAL_MOUSE_OPACITY_MAX);
        }
        if let Some(f) = val.as_f64().filter(|f| f.is_finite() && *f >= 0.0) {
            return (f.round() as u64).clamp(VIRTUAL_MOUSE_OPACITY_MIN, VIRTUAL_MOUSE_OPACITY_MAX);
        }
        if let Some(s) = val.as_str() {
            if let Some(n) = parse_virtual_mouse_opacity_pct(s) {
                return n;
            }
        }
    }
    VIRTUAL_MOUSE_OPACITY_DEFAULT
}

pub fn virtual_mouse_opacity() -> f32 {
    (virtual_mouse_opacity_pct() as f32 / 100.0).clamp(0.25, 1.0)
}

pub fn set_virtual_mouse_opacity_pct(pct: u64) {
    let clamped = pct.clamp(VIRTUAL_MOUSE_OPACITY_MIN, VIRTUAL_MOUSE_OPACITY_MAX);
    set(
        "virtual_mouse_opacity",
        (clamped != VIRTUAL_MOUSE_OPACITY_DEFAULT).then(|| Value::from(clamped)),
    );
}

static VIRTUAL_MOUSE_RESET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn request_virtual_mouse_reset() {
    VIRTUAL_MOUSE_RESET.store(true, Ordering::Relaxed);
}

pub fn take_virtual_mouse_reset() -> bool {
    VIRTUAL_MOUSE_RESET.swap(false, Ordering::Relaxed)
}

pub fn display_cutout_mode() -> &'static str {
    match performance_value("display_cutout_mode") {
        "avoid" => "avoid",
        "fullscreen_ignore" => "fullscreen_ignore",
        _ => "safe_pad",
    }
}

pub fn set_display_cutout_mode(id: &str) {
    set_choice("display_cutout_mode", id, "safe_pad");
}

pub fn view_distance_choice() -> &'static str {
    performance_value("view_distance")
}

pub fn set_view_distance_choice(id: &str) {
    set_choice("view_distance", id, "auto");
}

/// Configured native graphics API (`"auto"`, `"vulkan"`, or `"gl"`).
pub fn graphics_api_choice() -> &'static str {
    match performance_value("graphics_api") {
        "vulkan" => "vulkan",
        "gl" => "gl",
        _ => "auto",
    }
}

pub fn anti_aliasing_choice() -> &'static str {
    performance_value("aa")
}

pub fn set_anti_aliasing_choice(id: &str) {
    set_choice("aa", id, "auto");
}

pub fn texture_quality_choice() -> &'static str {
    performance_value("texture_quality")
}

pub fn set_texture_quality_choice(id: &str) {
    set_choice("texture_quality", id, "high");
}

const UI_SCALE_CHOICES: &[&str] = &["auto", "50", "60", "70", "75", "85", "100", "115", "125", "140", "150", "175", "200"];

pub fn ui_scale() -> Option<f32> {
    let raw = std::env::var("RUSTUDIO_UI_SCALE")
        .ok()
        .or_else(|| saved("ui_scale").and_then(|v| v.as_str().map(str::to_string)));
    match raw.as_deref().map(str::trim) {
        None | Some("") | Some("auto") | Some("Auto") => None,
        Some(s) => s
            .trim_end_matches('%')
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 50.0 && *v <= 200.0)
            .map(|pct| (pct / 100.0).clamp(0.50, 2.00)),
    }
}

pub fn set_ui_scale(scale: Option<f32>) {
    match scale {
        None => set_choice("ui_scale", "auto", "auto"),
        Some(s) => {
            let pct = (s.clamp(0.50, 2.00) * 100.0).round() as u32;
            let val = pct.to_string();
            set_choice("ui_scale", &val, "auto");
        }
    }
}

pub fn ui_scale_choice_index() -> usize {
    let Some(s) = ui_scale() else { return 0; };
    let pct = (s * 100.0).round() as u32;
    let key = pct.to_string();
    UI_SCALE_CHOICES.iter().position(|&c| c == key).unwrap_or(6)
}

#[cfg(target_os = "android")]
pub const AUTOSAVE_INTERVAL_DEFAULT_SECS: u64 = 60;
#[cfg(not(target_os = "android"))]
pub const AUTOSAVE_INTERVAL_DEFAULT_SECS: u64 = 10;
pub const AUTOSAVE_INTERVAL_MIN_SECS: u64 = 3;
pub const AUTOSAVE_INTERVAL_MAX_SECS: u64 = 300;

/// Whether background per-place auto-save is enabled (default `true`).
pub fn autosave_enabled() -> bool {
    resolve_bool_opt(
        env("RUSTUDIO_AUTOSAVE").as_deref(),
        saved("autosave_enabled").as_ref(),
        bool_default("autosave_enabled"),
    ) && studio_flag("Studio", "Auto-Recovery Enabled", true)
}

pub fn set_autosave_enabled(on: bool) {
    set_bool("autosave_enabled", on);
}

pub fn parse_autosave_interval_secs(raw: &str) -> Option<u64> {
    let t = raw.trim().trim_end_matches(|c: char| c == 's' || c == 'S' || c.is_whitespace());
    if let Ok(n) = t.parse::<u64>() {
        return Some(n.clamp(AUTOSAVE_INTERVAL_MIN_SECS, AUTOSAVE_INTERVAL_MAX_SECS));
    }
    let f: f64 = t.parse().ok()?;
    if f.is_finite() && f >= 0.0 {
        Some((f.round() as u64).clamp(AUTOSAVE_INTERVAL_MIN_SECS, AUTOSAVE_INTERVAL_MAX_SECS))
    } else {
        None
    }
}

/// Auto-save interval in seconds (default `5`, clamped `3..=300`).
pub fn autosave_interval_secs() -> u64 {
    if let Some(raw) = env("RUSTUDIO_AUTOSAVE_INTERVAL") {
        if let Some(n) = parse_autosave_interval_secs(&raw) {
            return n;
        }
    }
    if let Some(val) = saved("autosave_interval_secs") {
        if let Some(n) = val.as_u64() {
            return n.clamp(AUTOSAVE_INTERVAL_MIN_SECS, AUTOSAVE_INTERVAL_MAX_SECS);
        }
        if let Some(f) = val.as_f64().filter(|f| f.is_finite() && *f >= 0.0) {
            return (f.round() as u64).clamp(AUTOSAVE_INTERVAL_MIN_SECS, AUTOSAVE_INTERVAL_MAX_SECS);
        }
        if let Some(s) = val.as_str() {
            if let Some(n) = parse_autosave_interval_secs(s) {
                return n;
            }
        }
    }
    AUTOSAVE_INTERVAL_DEFAULT_SECS
}

pub fn set_autosave_interval_secs(secs: u64) {
    let clamped = secs.clamp(AUTOSAVE_INTERVAL_MIN_SECS, AUTOSAVE_INTERVAL_MAX_SECS);
    set(
        "autosave_interval_secs",
        (clamped != AUTOSAVE_INTERVAL_DEFAULT_SECS).then(|| Value::from(clamped)),
    );
}

pub fn set_int(key: &str, v: u64) {
    if key == "autosave_interval_secs" {
        set_autosave_interval_secs(v);
    } else if key == "virtual_mouse_opacity" {
        set_virtual_mouse_opacity_pct(v);
    } else {
        set(key, Some(Value::from(v)));
    }
}

pub fn shown(o: &Opt) -> Shown {
    match o.key {
        "perf_overlay" => Shown::Bool(perf_overlay_enabled()),
        "mobile_floating_windows" => Shown::Bool(mobile_floating_windows()),
        "editor_joystick" => Shown::Bool(joystick_enabled()),
        "show_view_selector" => Shown::Bool(show_view_selector()),
        "ui_scale" => Shown::Choice(ui_scale_choice_index()),
        "virtual_mouse" => Shown::Bool(virtual_mouse_enabled()),
        "virtual_mouse_sensitivity" => Shown::Choice(performance_choice("virtual_mouse_sensitivity")),
        "virtual_mouse_auto_hide" => Shown::Bool(virtual_mouse_auto_hide()),
        "virtual_mouse_tap_click" => Shown::Bool(virtual_mouse_tap_click()),
        "virtual_mouse_double_tap_drag" => Shown::Bool(virtual_mouse_double_tap_drag()),
        "virtual_mouse_two_finger_rmb" => Shown::Bool(virtual_mouse_two_finger_rmb()),
        "virtual_mouse_natural_scroll" => Shown::Bool(virtual_mouse_natural_scroll()),
        "virtual_mouse_scroll_speed" => Shown::Choice(performance_choice("virtual_mouse_scroll_speed")),
        "virtual_mouse_opacity" => Shown::Int(virtual_mouse_opacity_pct()),
        "virtual_mouse_reset_layout" => Shown::Action,
        "display_cutout_mode" => Shown::Choice(performance_choice("display_cutout_mode")),
        "camera_sensitivity" => Shown::Float(camera_sensitivity()),
        "play_mouse_sensitivity" => Shown::Float(play_mouse_sensitivity()),
        "camera_invert_y" => Shown::Bool(camera_invert_y()),
        key if o.cat == "Performance" && matches!(o.kind, OptKind::Choice(_)) => Shown::Choice(performance_choice(key)),
        "solver" => Shown::Choice(if solver_now() == SolverKind::Rapier { 1 } else { 0 }),
        "spin_guard" => Shown::Bool(spin_guard_now()),
        "client_link" => Shown::Bool(client_link_now()),
        "live_data" => Shown::Bool(live_data_now()),
        "core_scripts" => Shown::Bool(core_scripts()),
        "builtin_plugins" => Shown::Bool(builtin_plugins()),
        "builtin_toolbox" => Shown::Choice(usize::from(builtin_tool_impl(BuiltinTool::Toolbox) == ToolImpl::Roblox)),
        "builtin_terrain_editor" => Shown::Choice(usize::from(builtin_tool_impl(BuiltinTool::TerrainEditor) == ToolImpl::Roblox)),
        "builtin_draggers" => Shown::Choice(usize::from(builtin_tool_impl(BuiltinTool::Draggers) == ToolImpl::Roblox)),
        "builtin_view_selector" => Shown::Choice(usize::from(builtin_tool_impl(BuiltinTool::ViewSelector) == ToolImpl::Roblox)),
        "builtin_rig_builder" => Shown::Choice(usize::from(builtin_tool_impl(BuiltinTool::RigBuilder) == ToolImpl::Roblox)),
        "builtin_material_picker" => Shown::Choice(usize::from(builtin_tool_impl(BuiltinTool::MaterialPicker) == ToolImpl::Roblox)),
        "builtin_animation_editor" => Shown::Choice(usize::from(builtin_tool_impl(BuiltinTool::AnimationEditor) == ToolImpl::Roblox)),
        "builtin_ui_editor" => Shown::Choice(usize::from(builtin_tool_impl(BuiltinTool::UiEditor) == ToolImpl::Roblox)),
        "project_any_path" => Shown::Bool(project_any_path()),
        "classic_death_sound" => Shown::Bool(classic_death_sound_fetch()),
        "autosave_enabled" => Shown::Bool(autosave_enabled()),
        "autosave_interval_secs" => Shown::Int(autosave_interval_secs()),
        "debug_logging" => Shown::Bool(debug_logging()),
        "update_check" => Shown::Bool(update_check()),
        "local_assets" => Shown::Path(local_assets().map(|p| p.display().to_string()).unwrap_or_default()),
        _ => Shown::Bool(false),
    }
}

/// Greyed and disabled because another option makes it meaningless (spin guard
/// under Legacy solver; per-tool built-in choices when built-in plugins are off).
pub fn inactive(o: &Opt) -> Option<&'static str> {
    if o.key == "spin_guard" && solver_now() == SolverKind::Rapier {
        return Some("No effect with the Legacy solver.");
    }
    if BuiltinTool::ALL.iter().any(|t| t.key() == o.key) && !builtin_plugins() {
        return Some("Turn on Roblox's built-in plugins to choose.");
    }
    if o.key == "autosave_interval_secs" && !autosave_enabled() {
        return Some("Turn on Auto-Save enabled to change the interval.");
    }
    if o.key.starts_with("virtual_mouse_") && !virtual_mouse_enabled() {
        return Some("Turn on Virtual mouse pointer to adjust this setting.");
    }
    None
}

/// The default of an on/off option (Use live DataStores, project paths
/// outside the repository, built-in plugins, and performance overlay start off;
/// floating tool windows and on-screen joystick start on for Android only;
/// Roblox's CoreScripts start on).
pub fn bool_default(key: &str) -> bool {
    match key {
        "live_data"
        | "project_any_path"
        | "builtin_plugins"
        | "perf_overlay"
        | "virtual_mouse"
        | "virtual_mouse_natural_scroll"
        | "camera_invert_y" => false,
        "debug_logging" => cfg!(target_os = "android"),
        "mobile_floating_windows" | "editor_joystick" => cfg!(target_os = "android"),
        _ => true,
    }
}

/// The dialog writes a value: defaults are removed from the file.
pub fn set_bool(key: &str, b: bool) {
    set(key, (b != bool_default(key)).then_some(Value::Bool(b)));
}

/// The Editor frame limit's presets (any other whole number can be typed in).
pub const FPS_PRESETS: &[(&str, &str)] = &[
    ("unlimited", "Unlimited"),
    ("30", "30 FPS"),
    ("60", "60 FPS"),
    ("75", "75 FPS"),
    ("90", "90 FPS"),
    ("120", "120 FPS"),
    ("144", "144 FPS"),
    ("165", "165 FPS"),
    ("240", "240 FPS"),
    ("360", "360 FPS"),
];

/// Resolve the frame limit by environment, saved user choice, then platform
/// default. "unlimited" or invalid values mean no cap.
fn fps_limit_from_values(
    env_val: Option<&str>,
    saved_val: Option<&str>,
    default_val: Option<&str>,
) -> Option<f32> {
    env_val.or(saved_val).or(default_val).and_then(parse_fps)
}

/// The Editor frame limit in frames per second (None: Unlimited). A preset
/// or a typed number, from `RUSTUDIO_PERF_FPS`, the saved setting, or platform default.
pub fn fps_limit() -> Option<f32> {
    let env_val = env("RUSTUDIO_PERF_FPS");
    let saved_val = saved("fps").and_then(|v| v.as_str().map(str::to_owned));
    fps_limit_from_values(env_val.as_deref(), saved_val.as_deref(), choice_default("fps"))
}

/// "144", "144 FPS", "97.5" → frames per second; "unlimited", 0 or junk → None.
pub fn parse_fps(v: &str) -> Option<f32> {
    let t = v.trim().trim_end_matches(|c: char| c.is_ascii_alphabetic() || c.is_whitespace());
    let f: f32 = t.trim().parse().ok()?;
    (f.is_finite() && f >= 1.0).then(|| f.min(1000.0))
}

pub fn set_choice(key: &str, v: &str, default: &str) {
    let v = normalize_choice_value(key, v);
    let default = choice_default(key).unwrap_or_else(|| normalize_choice_value(key, default));
    if key == "quality" {
        set_edit_quality_level(None);
    }
    set(key, (v != default).then(|| Value::String(v.to_string())));
}

pub fn set_path(key: &str, v: &str) {
    let t = v.trim();
    set(key, (!t.is_empty()).then(|| Value::String(t.to_string())));
}

/// Active UI theme ID (`"dark"`, `"light"`, `"christmas"`, or an imported XML theme ID).
pub fn active_theme() -> String {
    if let Some(v) = env("RUSTUDIO_THEME") {
        let t = v.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    if let Some(v) = saved("active_theme").and_then(|v| v.as_str().map(str::trim).map(str::to_string)) {
        if !v.is_empty() {
            return v;
        }
    }
    "dark".to_string()
}

/// Persists the active UI theme ID (default `"dark"` removes the key from JSON).
pub fn set_active_theme(id: &str) {
    let t = id.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("dark") {
        set("active_theme", None);
    } else {
        set("active_theme", Some(Value::String(t.to_string())));
    }
}

/// Last app version whose post-update changelog the user has seen/dismissed.
pub fn last_seen_version() -> Option<String> {
    saved("last_seen_version")
        .and_then(|v| v.as_str().map(str::trim).map(str::to_string))
        .filter(|s| !s.is_empty())
}

/// Persists the last app version seen by the user (suppresses re-showing the
/// post-update changelog on subsequent launches of the same version).
pub fn set_last_seen_version(version: &str) {
    let v = version.trim();
    if v.is_empty() {
        set("last_seen_version", None);
    } else {
        set("last_seen_version", Some(Value::String(v.to_string())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Android defaults should leave headroom on mobile GPUs while keeping
    /// desktop choices unchanged. Explicit saved/environment choices win.
    #[test]
    fn android_performance_defaults_target_mobile_hardware() {
        for weak in [false, true] {
            assert_eq!(choice_default_for("quality", weak, true), Some("automatic"));
            assert_eq!(choice_default_for("resolution", weak, true), Some("75"));
            assert_eq!(choice_default_for("detail", weak, true), Some("low"));
            assert_eq!(choice_default_for("texture_quality", weak, true), Some("low"));
            assert_eq!(choice_default_for("fps", weak, true), Some("30"));
            assert_eq!(choice_default_for("present", weak, true), Some("fifo"));
        }
        for weak in [false, true] {
            assert_eq!(choice_default_for("quality", weak, false), Some("custom"));
            assert_eq!(choice_default_for("resolution", weak, false), None);
            assert_eq!(choice_default_for("detail", weak, false), None);
            assert_eq!(choice_default_for("texture_quality", weak, false), None);
            assert_eq!(choice_default_for("fps", weak, false), None);
            assert_eq!(choice_default_for("present", weak, false), Some("mailbox"));
        }

        // Every mobile default is a valid setting, and explicit choices retain precedence.
        for key in ["quality", "resolution", "detail", "texture_quality", "fps", "present"] {
            let OptKind::Choice(items) = opt(key).kind else { panic!("{key} is a choice") };
            let default = choice_default_for(key, true, true).expect("Android default");
            assert!(items.iter().any(|(id, _)| *id == default), "{key}: {default}");
            assert_eq!(resolve_choice_index(key, items, None, Some(items[0].0), Some(default)), 0);
            assert_eq!(resolve_choice_index(key, items, Some(items[1].0), None, Some(default)), 1);
        }
    }

    #[test]
    fn resolution_scales_parse_and_list_all_presets() {
        let OptKind::Choice(items) = opt("resolution").kind else { panic!("resolution is a choice") };
        let ids: Vec<&str> = items.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, vec!["100", "90", "80", "75", "67", "50", "33", "25"]);
        assert!((parse_resolution_scale("100") - 1.0).abs() < 1e-6);
        assert!((parse_resolution_scale("90") - 0.9).abs() < 1e-6);
        assert!((parse_resolution_scale("80") - 0.8).abs() < 1e-6);
        assert!((parse_resolution_scale("75") - 0.75).abs() < 1e-6);
        assert!((parse_resolution_scale("67") - 0.67).abs() < 1e-6);
        assert!((parse_resolution_scale("50") - 0.5).abs() < 1e-6);
        assert!((parse_resolution_scale("33") - 0.33).abs() < 1e-6);
        assert!((parse_resolution_scale("25") - 0.25).abs() < 1e-6);
        assert!((parse_resolution_scale("invalid") - 1.0).abs() < 1e-6);
        assert!((parse_resolution_scale("0") - 1.0).abs() < 1e-6);
        assert!((parse_resolution_scale("10") - 0.25).abs() < 1e-6);
        assert!((parse_resolution_scale("200") - 1.0).abs() < 1e-6);
    }

    #[test]
    fn fps_limit_defaults_to_mobile_cap_but_honors_overrides() {
        assert_eq!(fps_limit_from_values(None, None, Some("30")), Some(30.0));
        assert_eq!(fps_limit_from_values(None, Some("45"), Some("30")), Some(45.0));
        assert_eq!(fps_limit_from_values(Some("60"), Some("45"), Some("30")), Some(60.0));
        assert_eq!(fps_limit_from_values(Some("unlimited"), Some("45"), Some("30")), None);
    }

    #[test]
    fn quality_presets_and_legacy_manual_migration() {
        let OptKind::Choice(items) = opt("quality").kind else { panic!("quality is a choice") };
        let ids: Vec<&str> = items.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, vec!["automatic", "low", "medium", "high", "custom"]);

        let custom_idx = items.iter().position(|(id, _)| *id == "custom").unwrap();
        let high_idx = items.iter().position(|(id, _)| *id == "high").unwrap();
        let auto_idx = items.iter().position(|(id, _)| *id == "automatic").unwrap();

        // Default is "custom"
        assert_eq!(resolve_choice_index("quality", items, None, None, Some("custom")), custom_idx);
        // Legacy saved "manual" migrates seamlessly to "custom"
        assert_eq!(resolve_choice_index("quality", items, None, Some("manual"), Some("custom")), custom_idx);
        assert_eq!(resolve_choice_index("quality", items, Some("manual"), Some("low"), Some("custom")), custom_idx);
        // Explicit presets resolve as expected
        assert_eq!(resolve_choice_index("quality", items, None, Some("high"), Some("custom")), high_idx);
        assert_eq!(resolve_choice_index("quality", items, Some("automatic"), Some("high"), Some("custom")), auto_idx);
        // Unknown saved value falls back to default ("custom"), never forced to "automatic"
        assert_eq!(resolve_choice_index("quality", items, None, Some("bogus"), Some("custom")), custom_idx);
    }

    #[test]
    fn new_settings_helpers_and_persistence() {
        // Bool defaults
        assert!(!bool_default("perf_overlay"));
        assert_eq!(bool_default("mobile_floating_windows"), cfg!(target_os = "android"));
        assert_eq!(bool_default("editor_joystick"), cfg!(target_os = "android"));

        // resolve_bool_opt precedence
        assert!(!resolve_bool_opt(None, None, false));
        assert!(resolve_bool_opt(None, Some(&json!(true)), false));
        assert!(resolve_bool_opt(Some("1"), Some(&json!(false)), false));
        assert!(!resolve_bool_opt(Some("0"), Some(&json!(true)), true));
        assert!(!resolve_bool_opt(Some("off"), Some(&json!(true)), true));

        // Round-trip setters and getters (and cleanup back to defaults)
        set_perf_overlay_enabled(true);
        assert!(perf_overlay_enabled());
        assert_eq!(saved("perf_overlay"), Some(json!(true)));
        set_perf_overlay_enabled(false);
        assert!(!perf_overlay_enabled());
        assert_eq!(saved("perf_overlay"), None);

        set_render_resolution_scale("80");
        assert!((render_resolution_scale() - 0.8).abs() < 1e-6);
        assert_eq!(saved("resolution"), Some(json!("80")));
        set_render_resolution_scale("100");
        assert!((render_resolution_scale() - 1.0).abs() < 1e-6);
        assert_eq!(saved("resolution"), None);

        set_quality_preset("high");
        assert_eq!(quality_preset(), "high");
        assert_eq!(saved("quality"), Some(json!("high")));
        // Legacy "manual" passed to set_quality_preset normalizes to default "custom"
        set_quality_preset("manual");
        assert_eq!(quality_preset(), "custom");
        assert_eq!(saved("quality"), None);

        set_view_distance_choice("2000");
        assert_eq!(view_distance_choice(), "2000");
        set_view_distance_choice("auto");
        assert_eq!(view_distance_choice(), "auto");
        assert_eq!(saved("view_distance"), None);

        set_anti_aliasing_choice("4x");
        assert_eq!(anti_aliasing_choice(), "4x");
        set_anti_aliasing_choice("auto");
        assert_eq!(anti_aliasing_choice(), "auto");
        assert_eq!(saved("aa"), None);

        set_texture_quality_choice("medium");
        assert_eq!(texture_quality_choice(), "medium");
        set_texture_quality_choice("high");
        assert_eq!(texture_quality_choice(), "high");
        assert_eq!(saved("texture_quality"), None);

        // Shown matches OptKind for every option in OPTS
        for o in OPTS {
            match (o.kind, shown(o)) {
                (OptKind::Bool, Shown::Bool(_))
                | (OptKind::Choice(_), Shown::Choice(_))
                | (OptKind::Float { .. }, Shown::Float(_))
                | (OptKind::Path, Shown::Path(_))
                | (OptKind::IntRange { .. }, Shown::Int(_))
                | (OptKind::Action { .. }, Shown::Action) => {}
                (kind, _) => panic!("shown({}) mismatched kind {:?}", o.key, kind),
            }
        }
    }

    #[test]
    fn frame_limit_takes_presets_and_typed_numbers() {
        assert_eq!(parse_fps("unlimited"), None);
        assert_eq!(parse_fps("144"), Some(144.0));
        assert_eq!(parse_fps(" 97.5 fps"), Some(97.5));
        assert_eq!(parse_fps("0"), None);
        assert_eq!(parse_fps("-5"), None);
        assert_eq!(parse_fps("5000"), Some(1000.0));
        assert_eq!(parse_fps("abc"), None);
    }

    #[test]
    fn restart_shows_only_while_a_restart_option_differs_from_startup() {
        let o = opt("present");
        let start = performance_value("present");
        let alt = if start == "fifo" { "novsync" } else { "fifo" };
        assert!(!restart_pending(o));
        set_choice("present", alt, start);
        assert!(restart_pending(o));
        set_choice("present", start, start);
        assert!(!restart_pending(o));
        assert!(!restart_pending(opt("core_scripts")));
    }

    #[test]
    fn env_beats_saved_beats_default() {
        // Solver.
        assert_eq!(resolve_solver(None, None), SolverKind::Studio);
        assert_eq!(resolve_solver(None, Some(&json!("rapier"))), SolverKind::Rapier);
        assert_eq!(resolve_solver(None, Some(&json!("studio-nextgen"))), SolverKind::Studio, "not offered in the UI");
        assert_eq!(resolve_solver(Some("studio"), Some(&json!("rapier"))), SolverKind::Studio);
        assert_eq!(resolve_solver(Some(""), Some(&json!("rapier"))), SolverKind::Studio);
        assert_eq!(resolve_solver(Some("rapier"), None), SolverKind::Rapier);
        assert_eq!(resolve_solver(Some("studio-nextgen"), Some(&json!("rapier"))), SolverKind::StudioNextGen);
        // Spin guard.
        assert!(resolve_spin_guard(None, None));
        assert!(!resolve_spin_guard(None, Some(&json!(false))));
        assert!(resolve_spin_guard(Some("on"), Some(&json!(false))));
        assert!(!resolve_spin_guard(Some("off"), Some(&json!(true))));
        assert!(!resolve_spin_guard(Some("0"), None));
        // Off switches (client link, update check, classic sound fetch).
        assert!(resolve_off_switch(false, None, true));
        assert!(!resolve_off_switch(false, Some(&json!(false)), true));
        assert!(!resolve_off_switch(true, Some(&json!(true)), true));
        assert!(resolve_off_switch(false, Some(&json!("junk")), true));
        // Live data: only "1" is live; any other env value is off.
        assert!(!resolve_live_data(None, None));
        assert!(resolve_live_data(None, Some(&json!(true))));
        assert!(!resolve_live_data(Some("0"), Some(&json!(true))));
        assert!(!resolve_live_data(Some(""), Some(&json!(true))));
        assert!(resolve_live_data(Some("1"), Some(&json!(false))));
        // CoreScripts: on by default, off with "0" / "false" / "off" or saved false.
        assert!(resolve_core_scripts(None, None));
        assert!(!resolve_core_scripts(None, Some(&json!(false))));
        assert!(resolve_core_scripts(Some("1"), Some(&json!(false))));
        assert!(!resolve_core_scripts(Some("0"), Some(&json!(true))));
        assert!(!resolve_core_scripts(Some("false"), Some(&json!(true))));
        assert!(!resolve_core_scripts(Some("off"), None));
        assert!(bool_default("core_scripts"));
        // Built-in plugins: off by default, on with "1" / "true" / "AlignmentTool" or saved true.
        assert!(!resolve_builtin_plugins(None, None));
        assert!(resolve_builtin_plugins(None, Some(&json!(true))));
        assert!(resolve_builtin_plugins(Some("1"), Some(&json!(false))));
        assert!(resolve_builtin_plugins(Some("AlignmentTool,TerrainEditor"), Some(&json!(false))));
        assert!(!resolve_builtin_plugins(Some("0"), Some(&json!(true))));
        assert!(!resolve_builtin_plugins(Some("false"), Some(&json!(true))));
        assert!(!resolve_builtin_plugins(Some("off"), Some(&json!(true))));
        assert!(!resolve_builtin_plugins(Some(""), Some(&json!(true))));
        assert!(!bool_default("builtin_plugins"));
        // Local assets.
        assert_eq!(resolve_local_assets(None, None), None);
        assert_eq!(resolve_local_assets(None, Some(&json!("/a"))), Some(PathBuf::from("/a")));
        assert_eq!(resolve_local_assets(Some(""), Some(&json!("/a"))), None);
        assert_eq!(resolve_local_assets(Some("/b"), Some(&json!("/a"))), Some(PathBuf::from("/b")));
        // Built-in tool choices: default rustudio, env beats saved beats default.
        assert_eq!(resolve_tool_impl(None, None), ToolImpl::Rustudio);
        assert_eq!(resolve_tool_impl(None, Some(&json!("roblox"))), ToolImpl::Roblox);
        assert_eq!(resolve_tool_impl(None, Some(&json!("rustudio"))), ToolImpl::Rustudio);
        assert_eq!(resolve_tool_impl(Some("roblox"), Some(&json!("rustudio"))), ToolImpl::Roblox);
        assert_eq!(resolve_tool_impl(Some("rustudio"), Some(&json!("roblox"))), ToolImpl::Rustudio);
        assert_eq!(resolve_tool_impl(Some("1"), None), ToolImpl::Roblox);
        assert_eq!(resolve_tool_impl(Some("0"), Some(&json!("roblox"))), ToolImpl::Rustudio);
        assert_eq!(resolve_tool_impl(Some("bogus"), Some(&json!("roblox"))), ToolImpl::Rustudio);
    }

    #[test]
    fn builtin_tool_choices_gate_on_plugins_enabled_and_map_stems() {
        // Built-in plugins OFF: always native regardless of per-tool settings, no built-in loads.
        let off = BuiltinToolChoices {
            plugins_enabled: false,
            toolbox: ToolImpl::Roblox,
            terrain_editor: ToolImpl::Roblox,
            draggers: ToolImpl::Roblox,
            view_selector: ToolImpl::Roblox,
            rig_builder: ToolImpl::Roblox,
            material_picker: ToolImpl::Roblox,
            animation_editor: ToolImpl::Roblox,
            ui_editor: ToolImpl::Roblox,
        };
        for tool in BuiltinTool::ALL {
            assert!(!off.use_roblox(tool));
            assert!(off.use_native(tool));
        }
        assert!(!off.should_load_builtin_stem("Toolbox"));
        assert!(!off.should_load_builtin_stem("MaterialPicker"));
        assert!(!off.should_load_builtin_stem("TagEditor"));

        // Built-in plugins ON, default (all rustudio): duplicated plugins skipped, others load.
        let native = BuiltinToolChoices { plugins_enabled: true, ..Default::default() };
        for stem in [
            "Toolbox",
            "TerrainEditor",
            "TerrainPaletteEditor",
            "SelectDragger",
            "MoveDragger",
            "RotateDragger",
            "ScaleDragger",
            "ViewSelector",
            "RigGenerator",
            "MaterialPicker",
        ] {
            assert!(!native.should_load_builtin_stem(stem), "{stem} should be skipped when native");
        }
        assert!(native.should_load_builtin_stem("TagEditor"));
        assert!(native.should_load_builtin_stem("AlignmentTool"));
        assert!(native.should_load_builtin_stem("AssetImporter"));

        // Switching one tool to Roblox loads only its plugin(s).
        let tb = BuiltinToolChoices { plugins_enabled: true, toolbox: ToolImpl::Roblox, ..Default::default() };
        assert!(tb.use_roblox(BuiltinTool::Toolbox));
        assert!(tb.should_load_builtin_stem("Toolbox"));
        assert!(!tb.should_load_builtin_stem("TerrainEditor"));
        assert!(!tb.should_load_builtin_stem("TerrainPaletteEditor"));
        assert!(!tb.should_load_builtin_stem("SelectDragger"));
        assert!(!tb.should_load_builtin_stem("ViewSelector"));
        assert!(!tb.should_load_builtin_stem("RigGenerator"));
        assert!(!tb.should_load_builtin_stem("MaterialPicker"));

        let mp = BuiltinToolChoices { plugins_enabled: true, material_picker: ToolImpl::Roblox, ..Default::default() };
        assert!(mp.use_roblox(BuiltinTool::MaterialPicker));
        assert!(mp.should_load_builtin_stem("MaterialPicker"));
        assert!(!mp.should_load_builtin_stem("Toolbox"));

        let terrain = BuiltinToolChoices { plugins_enabled: true, terrain_editor: ToolImpl::Roblox, ..Default::default() };
        assert!(terrain.should_load_builtin_stem("TerrainEditor"));
        assert!(terrain.should_load_builtin_stem("TerrainPaletteEditor"));
        assert!(!terrain.should_load_builtin_stem("Toolbox"));

        let draggers = BuiltinToolChoices { plugins_enabled: true, draggers: ToolImpl::Roblox, ..Default::default() };
        for stem in ["SelectDragger", "MoveDragger", "RotateDragger", "ScaleDragger"] {
            assert!(draggers.should_load_builtin_stem(stem));
        }
        assert!(!draggers.should_load_builtin_stem("Toolbox"));
    }

    #[test]
    fn set_bool_saves_non_defaults() {
        set_bool("live_data", true);
        assert_eq!(saved("live_data"), Some(json!(true)));
        set_bool("live_data", false);
        assert_eq!(saved("live_data"), None);
        set_bool("update_check", false);
        assert_eq!(saved("update_check"), Some(json!(false)));
        set_bool("update_check", true);
        assert_eq!(saved("update_check"), None);
    }

    #[test]
    fn virtual_mouse_settings_defaults_gating_and_reset() {
        set_virtual_mouse_enabled(false);
        assert!(!virtual_mouse_enabled());
        assert!(virtual_mouse_tap_click());
        assert!(virtual_mouse_double_tap_drag());
        assert!(virtual_mouse_two_finger_rmb());
        assert!(!virtual_mouse_natural_scroll());
        assert_eq!(virtual_mouse_scroll_speed_id(), "1.0x");
        assert!((virtual_mouse_scroll_speed() - 1.0).abs() < 1e-6);
        assert_eq!(virtual_mouse_opacity_pct(), 90);
        assert!((virtual_mouse_opacity() - 0.9).abs() < 1e-6);

        // Sub-options are gated when virtual_mouse is off.
        assert!(inactive(opt("virtual_mouse")).is_none());
        for key in [
            "virtual_mouse_sensitivity",
            "virtual_mouse_auto_hide",
            "virtual_mouse_tap_click",
            "virtual_mouse_double_tap_drag",
            "virtual_mouse_two_finger_rmb",
            "virtual_mouse_natural_scroll",
            "virtual_mouse_scroll_speed",
            "virtual_mouse_opacity",
            "virtual_mouse_reset_layout",
        ] {
            assert!(inactive(opt(key)).is_some(), "{key} should be inactive when virtual_mouse is off");
        }

        set_virtual_mouse_enabled(true);
        for key in [
            "virtual_mouse_sensitivity",
            "virtual_mouse_tap_click",
            "virtual_mouse_double_tap_drag",
            "virtual_mouse_two_finger_rmb",
            "virtual_mouse_natural_scroll",
            "virtual_mouse_scroll_speed",
            "virtual_mouse_opacity",
            "virtual_mouse_reset_layout",
        ] {
            assert!(inactive(opt(key)).is_none(), "{key} should be active when virtual_mouse is on");
        }

        // Opacity clamping & default cleanup
        set_int("virtual_mouse_opacity", 10);
        assert_eq!(virtual_mouse_opacity_pct(), 25);
        set_int("virtual_mouse_opacity", 150);
        assert_eq!(virtual_mouse_opacity_pct(), 100);
        set_int("virtual_mouse_opacity", 90);
        assert_eq!(saved("virtual_mouse_opacity"), None);

        // Scroll speed round-trip
        set_virtual_mouse_scroll_speed("1.5x");
        assert!((virtual_mouse_scroll_speed() - 1.5).abs() < 1e-6);
        set_virtual_mouse_scroll_speed("1.0x");
        assert_eq!(saved("virtual_mouse_scroll_speed"), None);

        // Reset signal is one-shot
        assert!(!take_virtual_mouse_reset());
        request_virtual_mouse_reset();
        assert!(take_virtual_mouse_reset());
        assert!(!take_virtual_mouse_reset());

        // Restore default
        set_virtual_mouse_enabled(false);
    }


    #[test]
    fn harness_runs_never_load_the_saved_file() {
        // Runs a person drives read the user's file; harness runs (persist
        // false) read nothing unless a file is named; RUSTUDIO_DETERMINISTIC
        // reads nothing at all.
        assert_eq!(file_for(true, false, None), Some(default_file()));
        assert_eq!(file_for(false, false, None), None);
        assert_eq!(file_for(true, true, None), None);
        assert_eq!(file_for(false, true, Some("/x.json".into())), None);
        assert_eq!(file_for(false, false, Some("/x.json".into())), Some(PathBuf::from("/x.json")));
    }

    #[test]
    fn last_seen_version_persists() {
        set_last_seen_version("");
        assert_eq!(last_seen_version(), None);
        set_last_seen_version("1.0.9-r5");
        assert_eq!(last_seen_version().as_deref(), Some("1.0.9-r5"));
        set_last_seen_version("");
        assert_eq!(last_seen_version(), None);
    }

    #[test]
    fn active_theme_persists_and_defaults_to_dark() {
        set_active_theme("dark");
        assert_eq!(active_theme(), "dark");
        assert_eq!(saved("active_theme"), None);

        set_active_theme("light");
        assert_eq!(active_theme(), "light");
        assert_eq!(saved("active_theme"), Some(json!("light")));

        set_active_theme("christmas");
        assert_eq!(active_theme(), "christmas");

        set_active_theme("dark");
        assert_eq!(active_theme(), "dark");
        assert_eq!(saved("active_theme"), None);
    }
}
