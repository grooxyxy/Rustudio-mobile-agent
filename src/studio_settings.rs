//! File > Studio Settings (Alt+S): Studio's native Qt settings dialog
//! (RobloxSettingsDialog) and the values behind settings().
//!
//! Studio 0.747 (Vinegar, checks/studio-settings/inventory.md) shows a
//! search box, a page list (Studio, Selection, Script Editor, Diagnostics,
//! Network, Physics, Rendering), each page a property grid of settings()
//! members grouped by category, and Reset all settings / Close. The pages,
//! labels, order and defaults are generated into studio_settings_schema.rs.
//!
//! One store for the process: the dialog edits it, settings().Studio and
//! friends read and write it from Luau (crates/rustudio-engine/src/domains/services.rs), and the
//! editor reads the wired ones where it used fixed numbers before (camera
//! speeds, selection / hover outline, script editor and Output fonts and
//! colours, script timeout, soft snap margin, physics sleep, main volume…).
//!
//! Kept in `$XDG_CONFIG_HOME/rustudio/studio-settings.json` (only values
//! that differ from the defaults), for runs a person drives
//! (`layout_store::enabled`); tests and harness runs use the defaults and
//! never write. `RUSTUDIO_STUDIO_SETTINGS=<file>` picks the file for any
//! run (the persistence test uses it).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::Instant;

use egui::{Color32, FontId, Pos2, Rect, Sense, Vec2};

#[path = "studio_settings_schema.rs"]
mod schema;
pub use schema::DEFS;

/// A row's value type, as the dialog edits it.
#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Bool,
    Int,
    Float,
    /// Enum name and its items (name, value, as the dialog spells it).
    Enum(&'static str, &'static [(&'static str, u32, &'static str)]),
    Color,
    Str,
    /// QFont: family and point size.
    Font,
    /// QDir: a folder.
    Dir,
    /// Shown greyed (Diagnostics' counts and version).
    ReadOnly,
}

/// A row's default.
#[derive(Clone, Copy, Debug)]
pub enum Dflt {
    B(bool),
    N(f64),
    E(u32),
    C(f64, f64, f64),
    S(&'static str),
    F(&'static str, f64),
    /// A folder under rustudio's data directory (Studio: %LOCALAPPDATA%\Roblox\<name>).
    Dir(&'static str),
    Live,
}

/// The settings rustudio acts on (camera, selection, Output, script editor,
/// plugins, audio, physics sleep, script timeout…). Every other row is
/// greyed out in the dialog. Read-only Diagnostics rows always count.
const HAS_EFFECT: &[(&str, &str)] = &[
    ("Studio", "Camera Speed"),
    ("Studio", "Camera Pan Speed"),
    ("Studio", "Camera Shift Speed"),
    ("Studio", "Camera Mouse Wheel Speed"),
    ("Studio", "Camera Zoom to Mouse Position"),
    ("Studio", "PluginsDir"),
    ("Studio", "ReloadLocalPluginsOnChange"),
    ("Studio", "Theme"),
    ("Studio", "Clear Output On Start"),
    ("Studio", "Output Font"),
    ("Studio", "Maximum Output Lines"),
    ("Studio", "ScriptTimeoutLength"),
    ("Studio", "Main Volume"),
    ("Studio", "Show Hidden Objects in Explorer"),
    ("Studio", "Show Core GUI in Explorer while Playing"),
    ("Studio", "Show Plugin GUI Service in Explorer"),
    ("Studio", "DraggerSoftSnapMarginFactor"),
    ("Studio", "Show Hover Over"),
    ("Studio", "Select Color"),
    ("Studio", "Hover Over Color"),
    ("Studio", "Selection Line Thickness"),
    ("Studio", "Hover Line Thickness"),
    ("Studio", "Font"),
    ("Studio", "Text Wrapping"),
    ("Studio", "Text Color"),
    ("Studio", "Background Color"),
    ("Studio", "Keyword Color"),
    ("Studio", "Built-in Function Color"),
    ("Studio", "String Color"),
    ("Studio", "Number Color"),
    ("Studio", "Comment Color"),
    ("Studio", "Operator Color"),
    ("Studio", "Auto-Recovery Enabled"),
    ("Studio", "Auto-Recovery Interval (Minutes)"),
    ("Studio", "DefaultInstancesDir"),
    ("Studio", "Show Diagnostics Bar"),
    ("Studio", "Show plus button on hover in Explorer"),
    ("Studio", "AutoUpdateEnabled"),
    ("Studio", "Enable Autocomplete"),
    ("Studio", "Tab Width"),
    ("Studio", "Active Color"),
    ("Studio", "Select/Hover Color"),
    ("Studio", "DraggerActiveColor"),
    ("Studio", "DraggerPassiveColor"),
    ("Studio", "DraggerShowMeasurement"),
    ("Studio", "DraggerShowTargetSnap"),
    ("Studio", "Pivot Snap To Geometry Color"),
    ("Studio", "Use Bounding Box Move Handles"),
    ("Studio", "Line Thickness"),
    ("Studio", "Auto Clean Empty Line"),
    ("Studio", "Auto Indent Rule"),
    ("Studio", "Format On Type"),
    ("Studio", "Show Light Guides"),
    ("RenderSettings", "ShowBoundingBoxes"),
    ("PhysicsSettings", "AreAnchorsShown"),
    ("Studio", "Indent Using Spaces"),
    ("Studio", "Script Editor Color Preset"),
    ("PhysicsSettings", "AllowSleep"),
    ("RenderSettings", "EditQualityLevel"),
    ("RenderSettings", "GraphicsMode"),
    ("RenderSettings", "FrameRateManager"),
];

pub fn has_effect(d: &Def) -> bool {
    matches!(d.kind, Kind::ReadOnly) || HAS_EFFECT.contains(&(d.class, d.prop))
}

pub struct Def {
    pub page: &'static str,
    pub cat: &'static str,
    pub label: &'static str,
    /// The settings() item's class and the member's name.
    pub class: &'static str,
    pub prop: &'static str,
    pub kind: Kind,
    pub dflt: Dflt,
}

/// The dialog's Roblox Studio pages in order.
pub const PAGES: &[&str] = &["Studio", "Selection", "Script Editor", "Diagnostics", "Network", "Physics", "Rendering"];

/// Dedicated Rustudio sub-pages displayed beneath the `RUSTUDIO` sidebar header.
pub const RUSTUDIO_THEMES_PAGE: usize = PAGES.len();
pub const RUSTUDIO_PERF_PAGE: usize = PAGES.len() + 1;
pub const RUSTUDIO_CONTROLS_PAGE: usize = PAGES.len() + 2;
pub const RUSTUDIO_PLUGINS_PAGE: usize = PAGES.len() + 3;
pub const RUSTUDIO_GENERAL_PAGE: usize = PAGES.len() + 4;

/// Backwards-compatible alias for the first Rustudio settings page.
pub const RUSTUDIO_PAGE: usize = RUSTUDIO_THEMES_PAGE;
const RUSTUDIO_PAGE_NAME: &str = "rustudio";

#[derive(Clone, Copy, Debug)]
struct RustudioSubPage {
    index: usize,
    label: &'static str,
    icon: &'static str,
}

const RUSTUDIO_SUBPAGES: &[RustudioSubPage] = &[
    RustudioSubPage { index: RUSTUDIO_THEMES_PAGE, label: "Themes", icon: "palette" },
    RustudioSubPage { index: RUSTUDIO_PERF_PAGE, label: "Performance", icon: "gauge" },
    RustudioSubPage { index: RUSTUDIO_CONTROLS_PAGE, label: "Controls & Input", icon: "device-gamepad-2" },
    RustudioSubPage { index: RUSTUDIO_PLUGINS_PAGE, label: "Plugins & Tools", icon: "puzzle" },
    RustudioSubPage { index: RUSTUDIO_GENERAL_PAGE, label: "General & Sync", icon: "settings" },
];

fn rustudio_subpage_for_opt(o: &rustudio_core::rustudio_settings::Opt) -> usize {
    if o.cat == "Performance" {
        RUSTUDIO_PERF_PAGE
    } else if o.cat == "Plugins" || o.cat == "Play" || o.cat == "Physics" {
        RUSTUDIO_PLUGINS_PAGE
    } else if o.cat == "Auto-Save"
        || o.cat == "Updates"
        || o.cat == "Assets"
        || o.cat == "Data"
        || o.cat == "Projects"
    {
        RUSTUDIO_GENERAL_PAGE
    } else {
        // Interface controls: virtual mouse, joystick, view selector, floating windows, ui_scale, cutout
        RUSTUDIO_CONTROLS_PAGE
    }
}

fn page_name(i: usize) -> &'static str {
    if let Some(p) = PAGES.get(i) {
        return p;
    }
    RUSTUDIO_SUBPAGES
        .iter()
        .find(|sp| sp.index == i)
        .map(|sp| sp.label)
        .unwrap_or(RUSTUDIO_PAGE_NAME)
}

fn page_icon(i: usize) -> Option<&'static str> {
    RUSTUDIO_SUBPAGES
        .iter()
        .find(|sp| sp.index == i)
        .map(|sp| sp.icon)
}


#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Bool(bool),
    Num(f64),
    Enum(u32),
    Color([f32; 3]),
    Str(String),
    Font(String, f64),
}

impl Def {
    pub fn default_val(&self) -> Val {
        match self.dflt {
            Dflt::B(b) => Val::Bool(b),
            Dflt::N(n) => Val::Num(n),
            Dflt::E(e) => Val::Enum(e),
            Dflt::C(r, g, b) => Val::Color([r as f32, g as f32, b as f32]),
            Dflt::S(s) => Val::Str(s.to_string()),
            Dflt::F(f, pt) => Val::Font(f.to_string(), pt),
            Dflt::Dir(d) => Val::Str(default_dir(d)),
            Dflt::Live => Val::Str(String::new()),
        }
    }

    fn key(&self) -> String {
        format!("{}.{}", self.class, self.prop)
    }
}

fn default_dir(name: &str) -> String {
    rustudio_core::paths::data().join("rustudio").join(name).display().to_string()
}

/// Index of (class, member) in DEFS.
pub fn index(class: &str, prop: &str) -> Option<usize> {
    static IDX: OnceLock<HashMap<(&'static str, &'static str), usize>> = OnceLock::new();
    let (class, prop) = match (class, prop) {
        ("Script Editor", "Autocomplete") => ("Studio", "Enable Autocomplete"),
        other => other,
    };
    IDX.get_or_init(|| DEFS.iter().enumerate().map(|(i, d)| ((d.class, d.prop), i)).collect())
        .get(&(class, prop))
        .copied()
}

// ------------------------------------------------------------------ store

struct Store {
    vals: Vec<Val>,
    file: Option<PathBuf>,
    /// Changed since the last write, and when.
    dirty: Option<Instant>,
}

fn store() -> &'static RwLock<Store> {
    static S: OnceLock<RwLock<Store>> = OnceLock::new();
    S.get_or_init(|| {
        let file = std::env::var_os("RUSTUDIO_STUDIO_SETTINGS").map(PathBuf::from);
        let mut s = Store { vals: DEFS.iter().map(Def::default_val).collect(), file: None, dirty: None };
        if let Some(f) = file {
            load_into(&mut s, &f);
            s.file = Some(f);
        }
        RwLock::new(s)
    })
}

fn default_file() -> PathBuf {
    rustudio_core::paths::config().join("rustudio").join("studio-settings.json")
}

/// Startup: a run a person drives reads and keeps the user's settings
/// (RUSTUDIO_STUDIO_SETTINGS already chose a file otherwise).
pub fn init(persist: bool) {
    install_hooks();
    let mut s = store().write().unwrap();
    if s.file.is_none() && persist {
        let f = default_file();
        load_into(&mut s, &f);
        s.file = Some(f);
    }
    drop(s);
    apply_all();
}

/// The hooks the code below studio reads this store through, installed once:
/// the engine's settings() store and ScriptTimeoutLength
/// (crates/rustudio-engine/src/domains/settings_host.rs) and the flag reader physics and Play use
/// (`rustudio_settings::studio_flag`). Every start-up path that builds a
/// runtime calls this (through `init`; `#[cfg(test)]` code that builds one
/// without the app's start-up calls it too).
pub fn install_hooks() {
    // The engine's view of the store (settings() items and the runtime's
    // ScriptTimeoutLength, crates/rustudio-engine/src/domains/settings_host.rs): this is that hook.
    rustudio_engine::runtime::domains::settings_host::install(&HOST);
    // Physics and Play read Studio Settings from below the engine crate
    // through rustudio_settings (core): this is that reader.
    rustudio_core::rustudio_settings::install_studio_flag(|class, prop| match get(class, prop) {
        Some(Val::Bool(b)) => Some(b),
        _ => None,
    });
}

fn load_into(s: &mut Store, f: &std::path::Path) {
    let Ok(text) = std::fs::read_to_string(f) else { return };
    let map: serde_json::Map<String, serde_json::Value> = match serde_json::from_str(&text) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("rustudio: ignoring {}: {e}", f.display());
            return;
        }
    };
    for (i, d) in DEFS.iter().enumerate() {
        if let Some(v) = map.get(&d.key()).and_then(|j| from_json(d, j)) {
            s.vals[i] = v;
        }
    }
}

fn to_json(d: &Def, v: &Val) -> serde_json::Value {
    use serde_json::json;
    match (v, d.kind) {
        (Val::Bool(b), _) => json!(b),
        (Val::Num(n), _) => json!(n),
        (Val::Enum(e), Kind::Enum(_, items)) => {
            json!(items.iter().find(|x| x.1 == *e).map(|x| x.0.to_string()).unwrap_or_else(|| e.to_string()))
        }
        (Val::Enum(e), _) => json!(e),
        (Val::Color(c), _) => json!(c),
        (Val::Str(s), _) => json!(s),
        (Val::Font(f, pt), _) => json!({ "family": f, "size": pt }),
    }
}

fn from_json(d: &Def, j: &serde_json::Value) -> Option<Val> {
    Some(match d.kind {
        Kind::Bool => Val::Bool(j.as_bool()?),
        Kind::Int | Kind::Float => Val::Num(j.as_f64().filter(|n| n.is_finite())?),
        Kind::Enum(_, items) => Val::Enum(items.iter().find(|x| Some(x.0) == j.as_str())?.1),
        Kind::Color => {
            let a = j.as_array()?;
            let c = |i: usize| a.get(i).and_then(|x| x.as_f64()).map(|x| x as f32);
            Val::Color([c(0)?, c(1)?, c(2)?])
        }
        Kind::Str | Kind::Dir => Val::Str(j.as_str()?.to_string()),
        Kind::Font => Val::Font(j.get("family")?.as_str()?.to_string(), j.get("size")?.as_f64()?),
        Kind::ReadOnly => return None,
    })
}

fn file_text(s: &Store) -> String {
    let mut map = serde_json::Map::new();
    for (i, d) in DEFS.iter().enumerate() {
        if s.vals[i] != d.default_val() {
            map.insert(d.key(), to_json(d, &s.vals[i]));
        }
    }
    serde_json::to_string_pretty(&serde_json::Value::Object(map)).unwrap_or_default()
}

/// Writes pending changes now (the dialog closing, the app quitting).
pub fn flush() {
    let (file, text) = {
        let mut s = store().write().unwrap();
        if s.dirty.take().is_none() {
            return;
        }
        let Some(f) = s.file.clone() else { return };
        (f, file_text(&s))
    };
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Written beside it, then renamed: a crash mid-write keeps the old.
    let tmp = file.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, &file);
    }
}

/// Each frame: writes changes half a second after the last one (a dragged
/// value doesn't rewrite the file every frame).
pub fn tick() {
    let due = store().read().unwrap().dirty.is_some_and(|t| t.elapsed().as_secs_f32() > 0.5);
    if due {
        flush();
    }
}

pub fn get(class: &str, prop: &str) -> Option<Val> {
    let i = index(class, prop)?;
    Some(store().read().unwrap().vals[i].clone())
}

/// Sets a value (the dialog, settings() from Luau). Returns whether it changed.
pub fn set(class: &str, prop: &str, v: Val) -> bool {
    let Some(i) = index(class, prop) else { return false };
    {
        let mut s = store().write().unwrap();
        if s.vals[i] == v {
            return false;
        }
        s.vals[i] = v;
        s.dirty = Some(Instant::now());
    }
    apply(i, true);
    true
}

/// Every setting back to its default (Reset all settings).
pub fn reset_all() {
    {
        let mut s = store().write().unwrap();
        s.vals = DEFS.iter().map(Def::default_val).collect();
        s.dirty = Some(Instant::now());
    }
    apply_all();
}

const SCRIPT_COLOR_PROPS: &[&str] = &[
    "Text Color",
    "Background Color",
    "Keyword Color",
    "Built-in Function Color",
    "String Color",
    "Number Color",
    "Comment Color",
    "Operator Color",
];

fn apply_script_color_preset(preset: u32) {
    // 0 = Roblox Default (Dark), 1 = Extra 1 (Light), 2 = Extra 2 (High-Contrast Dark)
    let palette: Option<[(&str, [f32; 3]); 8]> = match preset {
        0 => Some([
            ("Text Color", [0.80, 0.80, 0.80]),
            ("Background Color", [0.145, 0.145, 0.145]),
            ("Keyword Color", [0.973, 0.427, 0.486]),
            ("Built-in Function Color", [0.518, 0.839, 0.969]),
            ("String Color", [0.678, 0.945, 0.584]),
            ("Number Color", [1.0, 0.776, 0.0]),
            ("Comment Color", [0.40, 0.40, 0.40]),
            ("Operator Color", [0.80, 0.80, 0.80]),
        ]),
        1 => Some([
            ("Text Color", [0.12, 0.13, 0.16]),
            ("Background Color", [0.97, 0.97, 0.98]),
            ("Keyword Color", [0.0, 0.25, 0.72]),
            ("Built-in Function Color", [0.0, 0.46, 0.48]),
            ("String Color", [0.64, 0.10, 0.10]),
            ("Number Color", [0.04, 0.48, 0.20]),
            ("Comment Color", [0.42, 0.47, 0.52]),
            ("Operator Color", [0.22, 0.24, 0.28]),
        ]),
        2 => Some([
            ("Text Color", [0.94, 0.95, 0.98]),
            ("Background Color", [0.08, 0.09, 0.11]),
            ("Keyword Color", [1.0, 0.48, 0.62]),
            ("Built-in Function Color", [0.45, 0.88, 1.0]),
            ("String Color", [0.62, 0.96, 0.68]),
            ("Number Color", [1.0, 0.82, 0.30]),
            ("Comment Color", [0.54, 0.58, 0.66]),
            ("Operator Color", [0.88, 0.90, 0.96]),
        ]),
        _ => None,
    };
    let Some(entries) = palette else { return };
    let mut s = store().write().unwrap();
    for (prop, rgb) in entries {
        if let Some(idx) = index("Studio", prop) {
            s.vals[idx] = Val::Color(rgb);
        }
    }
    s.dirty = Some(Instant::now());
}

/// Pushes a value into the engine parts that keep their own copy.
fn apply(i: usize, user_edit: bool) {
    let d = &DEFS[i];
    match (d.class, d.prop) {
        ("Studio", "Main Volume") => {
            rustudio_engine::audio::set_studio_main(num("Studio", "Main Volume", 1.0) as f32);
        }
        ("RenderSettings", "EditQualityLevel") => {
            if let Some(Val::Enum(v)) = get("RenderSettings", "EditQualityLevel") {
                rustudio_core::rustudio_settings::set_edit_quality_level(Some((v.min(21)) as u8));
            }
        }
        ("Studio", "Auto-Recovery Interval (Minutes)") if user_edit => {
            let mins = num("Studio", "Auto-Recovery Interval (Minutes)", 5.0).max(1.0);
            let secs = (mins * 60.0).round() as u64;
            rustudio_core::rustudio_settings::set_autosave_interval_secs(secs);
        }
        ("Studio", "Show Diagnostics Bar") if user_edit => {
            let on = flag("Studio", "Show Diagnostics Bar", false);
            rustudio_core::rustudio_settings::set_perf_overlay_enabled(on);
        }
        ("RenderSettings", "GraphicsMode") if user_edit => {
            if let Some(Val::Enum(v)) = get("RenderSettings", "GraphicsMode") {
                let api = match v {
                    6 => "vulkan",
                    4 => "gl",
                    _ => "auto",
                };
                rustudio_core::rustudio_settings::set_choice("graphics_api", api, "auto");
            }
        }
        ("RenderSettings", "FrameRateManager") if user_edit => {
            if let Some(Val::Enum(v)) = get("RenderSettings", "FrameRateManager") {
                let preset = match v {
                    2 => "high",
                    _ => "automatic",
                };
                rustudio_core::rustudio_settings::set_quality_preset(preset);
            }
        }
        ("Studio", "Script Editor Color Preset") if user_edit => {
            if let Some(Val::Enum(v)) = get("Studio", "Script Editor Color Preset") {
                apply_script_color_preset(v);
            }
        }
        ("Studio", prop) if user_edit && SCRIPT_COLOR_PROPS.contains(&prop) => {
            if let Some(pidx) = index("Studio", "Script Editor Color Preset") {
                let mut s = store().write().unwrap();
                if s.vals[pidx] != Val::Enum(3) {
                    s.vals[pidx] = Val::Enum(3);
                    s.dirty = Some(Instant::now());
                }
            }
        }
        _ => {}
    }
}

fn apply_all() {
    for i in 0..DEFS.len() {
        apply(i, false);
    }
}

// ------------------------------------------------------------------ typed reads (the wired settings)

pub fn num(class: &str, prop: &str, or: f64) -> f64 {
    match get(class, prop) {
        Some(Val::Num(n)) if n.is_finite() => n,
        _ => or,
    }
}

pub fn flag(class: &str, prop: &str, or: bool) -> bool {
    match get(class, prop) {
        Some(Val::Bool(b)) => b,
        _ => or,
    }
}

pub fn color(class: &str, prop: &str, or: Color32) -> Color32 {
    match get(class, prop) {
        Some(Val::Color(c)) => color32(c),
        _ => or,
    }
}

/// A QFont setting's size in egui points (Studio's 10 pt = rustudio's
/// 13 px text, the size the editor used before the setting existed).
pub fn font_px(class: &str, prop: &str) -> f32 {
    match get(class, prop) {
        Some(Val::Font(_, pt)) if pt.is_finite() && pt > 0.0 => (pt as f32 * 1.3).clamp(6.0, 72.0),
        _ => 13.0,
    }
}

pub fn studio(prop: &str, or: f64) -> f64 {
    num("Studio", prop, or)
}

/// Studio Settings > Camera > Camera Speed: fly studs/s (mech::FLY_SPEED at 1.5).
pub fn fly_speed() -> f32 {
    rustudio_core::mech::FLY_BASE_STEP * studio("Camera Speed", rustudio_core::mech::CAMERA_SPEED as f64) as f32 * rustudio_core::mech::FLY_TICK_HZ
}

/// Camera > Shift Speed: the wheel's studs per notch with Shift, and the
/// fly speed factor with Shift.
pub fn camera_shift_speed() -> f32 {
    studio("Camera Shift Speed", rustudio_core::mech::FLY_SHIFT_FACTOR as f64) as f32
}

/// Camera > Scroll Speed: studs per wheel notch.
pub fn camera_scroll_speed() -> f32 {
    studio("Camera Mouse Wheel Speed", rustudio_core::mech::WHEEL_STEP as f64) as f32
}

/// Camera > Scroll Towards Cursor Position.
pub fn camera_zoom_to_mouse() -> bool {
    flag("Studio", "Camera Zoom to Mouse Position", rustudio_core::mech::WHEEL_ZOOM_TO_MOUSE)
}

/// Camera > Pan Speed (a factor, default 1).
pub fn camera_pan_speed() -> f32 {
    studio("Camera Pan Speed", 1.0).max(0.0) as f32
}

/// The Camera page as the camera reads it (camera.rs takes a CameraPrefs:
/// the store is not reachable from the renderer).
pub fn camera_prefs() -> rustudio_render::camera::CameraPrefs {
    rustudio_render::camera::CameraPrefs {
        fly_speed: fly_speed(),
        shift_speed: camera_shift_speed(),
        scroll_speed: camera_scroll_speed(),
        zoom_to_mouse: camera_zoom_to_mouse(),
        pan_speed: camera_pan_speed(),
        look_sensitivity: rustudio_core::rustudio_settings::camera_sensitivity(),
        invert_y: rustudio_core::rustudio_settings::camera_invert_y(),
    }
}

/// Script Editor > Theme: the colours the editor's highlighter uses.
pub struct ScriptColors {
    pub text: Color32,
    pub background: Color32,
    pub keyword: Color32,
    pub builtin: Color32,
    pub string: Color32,
    pub number: Color32,
    pub comment: Color32,
    pub operator: Color32,
}

pub fn script_colors() -> ScriptColors {
    let s = store().read().unwrap();
    let c = |prop: &str| match index("Studio", prop).map(|i| &s.vals[i]) {
        Some(Val::Color(c)) => color32(*c),
        _ => crate::studio_ui::theme::current().text_muted,
    };
    ScriptColors {
        text: c("Text Color"),
        background: c("Background Color"),
        keyword: c("Keyword Color"),
        builtin: c("Built-in Function Color"),
        string: c("String Color"),
        number: c("Number Color"),
        comment: c("Comment Color"),
        operator: c("Operator Color"),
    }
}

/// Selection > Selection Line Thickness (2 = mech::SELECTION_OUTLINE_PX).
pub fn selection_outline_px() -> f32 {
    (rustudio_core::mech::SELECTION_OUTLINE_PX * studio("Selection Line Thickness", 2.0) as f32 / 2.0).clamp(0.0, 32.0)
}

/// Selection > Hover Line Thickness (4 = mech::HOVER_OUTLINE_PX).
pub fn hover_outline_px() -> f32 {
    (rustudio_core::mech::HOVER_OUTLINE_PX * studio("Hover Line Thickness", 4.0) as f32 / 4.0).clamp(0.0, 32.0)
}

/// Studio shows Color3 as floor(c × 255).
fn byte(c: f32) -> u8 {
    (c.clamp(0.0, 1.0) * 255.0 + 1e-4).floor() as u8
}

fn color32(c: [f32; 3]) -> Color32 {
    Color32::from_rgb(byte(c[0]), byte(c[1]), byte(c[2]))
}

// ------------------------------------------------------------------ live values (Diagnostics)

/// Diagnostics' read-only rows: InstanceCount, PlayerCount, DataModel, JobCount.
static LIVE: RwLock<[i64; 4]> = RwLock::new([0, 0, 1, 0]);

pub fn set_live(v: [i64; 4]) {
    *LIVE.write().unwrap() = v;
}

pub fn live(prop: &str) -> Option<i64> {
    let l = *LIVE.read().unwrap();
    Some(match prop {
        "InstanceCount" => l[0],
        "PlayerCount" => l[1],
        "DataModel" => l[2],
        "JobCount" => l[3],
        _ => return None,
    })
}

pub fn version() -> String {
    format!("{} (rustudio)", env!("CARGO_PKG_VERSION"))
}

/// What a row shows in its value column.
pub fn shown(d: &Def, v: &Val) -> String {
    match (v, d.kind) {
        (_, Kind::ReadOnly) => match d.prop {
            "RobloxVersion" => version(),
            p => live(p).unwrap_or(0).to_string(),
        },
        (Val::Bool(b), _) => b.to_string(),
        (Val::Num(n), Kind::Int) => format!("{}", n.round() as i64),
        (Val::Num(n), _) => fmt_num(*n),
        (Val::Enum(e), Kind::Enum(_, items)) => {
            items.iter().find(|x| x.1 == *e).map(|x| x.2.to_string()).unwrap_or_else(|| e.to_string())
        }
        (Val::Enum(e), _) => e.to_string(),
        (Val::Color(c), _) => format!("[{}, {}, {}]", byte(c[0]), byte(c[1]), byte(c[2])),
        (Val::Str(s), _) => s.clone(),
        (Val::Font(f, pt), _) => format!("{f} : {}pt, Normal", fmt_num(*pt)),
    }
}

/// Qt's %g-like number: 1.5, 0.2, 15, 0.04.
fn fmt_num(n: f64) -> String {
    let s = format!("{:.6}", n);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.to_string() }
}

/// Parses what was typed into a row (None: keep the old value).
pub fn parse(d: &Def, text: &str) -> Option<Val> {
    let t = text.trim();
    Some(match d.kind {
        Kind::Int => Val::Num(t.parse::<f64>().ok().filter(|n| n.is_finite())?.round()),
        Kind::Float => Val::Num(t.parse::<f64>().ok().filter(|n| n.is_finite())?),
        Kind::Color => {
            let n: Vec<f32> = t
                .trim_matches(|c| c == '[' || c == ']')
                .split(',')
                .filter_map(|x| x.trim().parse::<f32>().ok())
                .collect();
            if n.len() != 3 {
                return None;
            }
            Val::Color([n[0] / 255.0, n[1] / 255.0, n[2] / 255.0].map(|x| x.clamp(0.0, 1.0)))
        }
        Kind::Str | Kind::Dir => Val::Str(text.to_string()),
        Kind::Font => {
            // "Family : 12pt, Normal" or just a size.
            let (fam, rest) = t.split_once(':').unwrap_or(("", t));
            let pt: f64 = rest.trim().trim_end_matches(", Normal").trim_end_matches("pt").trim().parse().ok()?;
            let fam = if fam.trim().is_empty() { "Fira Mono" } else { fam.trim() };
            Val::Font(fam.to_string(), pt.clamp(1.0, 96.0))
        }
        _ => return None,
    })
}

// ------------------------------------------------------------------ the dialog

const ROW_H: f32 = 28.0;
const LIST_ROW_H: f32 = 32.0;
const FONT: f32 = 12.0;

#[derive(Default)]
pub struct Dialog {
    pub open: bool,
    pub page: usize,
    pub search: String,
    /// Collapsed categories (page, category).
    collapsed: std::collections::HashSet<(usize, &'static str)>,
    /// The row being typed into and its text.
    editing: Option<(usize, String)>,
    confirm_reset: bool,
    /// Fill the window (the comparison captures, sized like Vinegar's).
    pub fill: bool,
    /// The dialog's rect last frame (captures, tests).
    pub rect: Option<Rect>,
    /// Scroll the grid here once (captures: "Script Editor/700").
    scroll_to: Option<f32>,
    /// What was clickable last frame and where (the self-test clicks these).
    pub hits: Vec<(Hit, Rect)>,
    /// Scroll this row (DEFS index) into view once, as a person scrolls to
    /// it (the self-test, when the window is too short for the page).
    pub reveal: Option<usize>,
    /// Show Roblox-only Luau `settings()` rows that don't affect rustudio directly.
    pub show_inactive: bool,
    /// Tracks whether the dialog was already open on the previous frame.
    was_open: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Page(usize),
    /// A row's value cell (DEFS index).
    Value(usize),
    /// A rustudio option's value cell (rustudio_settings::OPTS index).
    Opt(usize),
    Close,
}

impl Dialog {
    /// Where `h` was drawn last frame.
    pub fn hit(&self, h: Hit) -> Option<Rect> {
        self.hits.iter().find(|(x, _)| *x == h).map(|(_, r)| *r)
    }
}

impl Dialog {
    /// Opens on `page` ("Physics"; "Studio/600": scrolled 600 px down;
    /// "Studio?speed": searching for "speed"; "rustudio", "themes", "performance",
    /// "controls", "plugins", "general").
    pub fn open_at(&mut self, page: &str, fill: bool) {
        self.open = true;
        self.fill = fill;
        let (page, query) = page.split_once('?').unwrap_or((page, ""));
        self.search = query.to_string();
        let (page, scroll) = page.split_once('/').unwrap_or((page, ""));
        self.scroll_to = scroll.parse().ok();
        if let Some(i) = PAGES.iter().position(|p| p.eq_ignore_ascii_case(page)) {
            self.page = i;
        } else if page.eq_ignore_ascii_case("themes") {
            self.page = RUSTUDIO_THEMES_PAGE;
        } else if page.eq_ignore_ascii_case("performance") {
            self.page = RUSTUDIO_PERF_PAGE;
        } else if page.eq_ignore_ascii_case("controls") || page.eq_ignore_ascii_case("controls & input") {
            self.page = RUSTUDIO_CONTROLS_PAGE;
        } else if page.eq_ignore_ascii_case("plugins") || page.eq_ignore_ascii_case("plugins & tools") {
            self.page = RUSTUDIO_PLUGINS_PAGE;
        } else if page.eq_ignore_ascii_case("general") || page.eq_ignore_ascii_case("general & sync") {
            self.page = RUSTUDIO_GENERAL_PAGE;
        } else if page.eq_ignore_ascii_case(RUSTUDIO_PAGE_NAME) {
            self.page = RUSTUDIO_PAGE;
        }
    }

    fn matches(&self, d: &Def) -> bool {
        let q = self.search.trim().to_lowercase();
        if q.is_empty() {
            self.show_inactive || has_effect(d)
        } else {
            d.label.to_lowercase().contains(&q)
        }
    }

    fn matches_opt(&self, o: &rustudio_core::rustudio_settings::Opt) -> bool {
        let q = self.search.trim().to_lowercase();
        q.is_empty()
            || o.cat.to_lowercase().contains(&q)
            || o.label.to_lowercase().contains(&q)
            || RUSTUDIO_PAGE_NAME.contains(&q)
    }

    fn matches_themes(&self) -> bool {
        let q = self.search.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        "themes dark light rose pine christmas xml import export palette color appearance".contains(&q)
            || RUSTUDIO_PAGE_NAME.contains(&q)
    }

    pub fn ui(&mut self, ctx: &egui::Context) {
        if !self.open {
            self.was_open = false;
            return;
        }
        let just_opened = !self.was_open;
        self.was_open = true;
        let t = crate::studio_ui::theme::current();
        let screen = ctx.content_rect();
        let mut open = true;
        let mut win = egui::Window::new("Studio Settings")
            .id(egui::Id::new("studio_settings_dialog"))
            .order(egui::Order::Foreground)
            .collapsible(false)
            .frame(
                egui::Frame::window(&ctx.global_style())
                    .fill(t.panel)
                    .stroke(egui::Stroke::new(1.0, t.border))
                    .inner_margin(egui::Margin::same(0))
                    .corner_radius(if self.fill { 0 } else { 10 }),
            );
        if self.fill {
            win = win.title_bar(false).fixed_rect(screen);
        } else {
            win = win
                .open(&mut open)
                .resizable(true)
                .default_size(Vec2::new(920.0, 630.0).min(screen.size() - Vec2::splat(40.0)))
                .default_pos(screen.center() - Vec2::new(460.0, 315.0).min(screen.size() * 0.5 - Vec2::splat(20.0)));
        }
        let mut close = false;
        let resp = win.show(ctx, |ui| close = self.body(ui));
        if let Some(r) = &resp {
            let modal_open = ctx.memory(|m| m.top_modal_layer().is_some());
            let clicked_dialog = ctx.input(|inp| {
                inp.pointer.any_pressed()
                    && inp
                        .pointer
                        .interact_pos()
                        .is_some_and(|p| r.response.rect.contains(p))
            });
            if !egui::Popup::is_any_open(ctx) && !modal_open && (just_opened || clicked_dialog) {
                ctx.move_to_top(r.response.layer_id);
            }
        }
        self.rect = resp.map(|r| r.response.rect);
        if !open || close {
            self.open = false;
            self.was_open = false;
            self.editing = None;
            flush();
            rustudio_core::rustudio_settings::flush();
        }
    }

    /// The search bar, page list, grid and buttons; true when Close was pressed.
    fn body(&mut self, ui: &mut egui::Ui) -> bool {
        let t = crate::studio_ui::theme::current();
        self.hits.clear();
        let full = ui.available_rect_before_wrap();
        let full = if full.height() < 200.0 {
            Rect::from_min_size(full.min, Vec2::new(full.width(), 560.0))
        } else {
            full
        };
        ui.allocate_rect(full, Sense::hover());
        let p = ui.painter().clone();
        p.rect_filled(full, 0.0, t.panel);

        // Search bar (rounded modern input with magnifier)
        let sr = Rect::from_min_size(
            full.min + Vec2::new(10.0, 10.0),
            Vec2::new((full.width() - 20.0).max(120.0), 30.0),
        );
        p.rect_filled(sr, 6.0, t.input_bg);
        p.rect_stroke(sr, 6.0, egui::Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
        rustudio_engine::ti::paint(
            &p,
            Rect::from_center_size(Pos2::new(sr.min.x + 15.0, sr.center().y), Vec2::splat(15.0)),
            "search",
            t.text_dim,
        );
        let te = Rect::from_min_max(Pos2::new(sr.min.x + 30.0, sr.min.y + 4.0), Pos2::new(sr.max.x - 26.0, sr.max.y - 4.0));
        let mut search = self.search.clone();
        ui.put(
            te,
            egui::TextEdit::singleline(&mut search)
                .id(egui::Id::new("studio_settings_search"))
                .hint_text(egui::RichText::new("Search settings...").color(t.text_dim))
                .frame(egui::Frame::NONE)
                .font(FontId::proportional(FONT))
                .text_color(t.text),
        );
        if !search.is_empty() {
            let xr = Rect::from_center_size(Pos2::new(sr.max.x - 14.0, sr.center().y), Vec2::splat(14.0));
            let x = ui.interact(xr, egui::Id::new("studio_settings_search_x"), Sense::click());
            rustudio_engine::ti::paint(&p, xr, "x", if x.hovered() { t.text } else { t.text_dim });
            if x.clicked() {
                search.clear();
            }
        }
        if search != self.search {
            self.search = search;
            self.editing = None;
        }

        // Pages that have a matching row; the shown page stays one of them.
        let mut visible_studio: Vec<usize> = (0..PAGES.len())
            .filter(|&i| DEFS.iter().any(|d| d.page == PAGES[i] && self.matches(d)))
            .collect();
        let mut visible_rustudio: Vec<usize> = Vec::new();
        for sp in RUSTUDIO_SUBPAGES {
            let has_match = if sp.index == RUSTUDIO_THEMES_PAGE {
                self.matches_themes()
            } else {
                rustudio_core::rustudio_settings::OPTS
                    .iter()
                    .any(|o| rustudio_subpage_for_opt(o) == sp.index && self.matches_opt(o))
            };
            if has_match {
                visible_rustudio.push(sp.index);
            }
        }
        let mut visible = Vec::with_capacity(visible_studio.len() + visible_rustudio.len());
        visible.append(&mut visible_studio);
        let studio_count = visible.len();
        visible.append(&mut visible_rustudio);
        if !visible.contains(&self.page) {
            if let Some(&f) = visible.first() {
                self.page = f;
            }
        }

        let top = sr.max.y + 10.0;
        let bottom = full.max.y - 46.0;
        let list_w = (full.width() * 0.27).clamp(168.0, 235.0).round();
        let list = Rect::from_min_max(Pos2::new(full.min.x, top), Pos2::new(full.min.x + list_w, bottom));
        p.rect_filled(list, 0.0, t.chrome);
        p.hline(full.min.x..=full.max.x, top, egui::Stroke::new(1.0, t.divider));
        p.vline(list.max.x, top..=bottom, egui::Stroke::new(1.0, t.divider));
        p.hline(full.min.x..=full.max.x, bottom, egui::Stroke::new(1.0, t.divider));

        // Scrollable sidebar so smaller Android screens can always reach every tab
        let mut side_child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(list.shrink2(Vec2::new(6.0, 6.0)))
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        side_child.set_clip_rect(list);
        egui::ScrollArea::vertical()
            .id_salt("studio_settings_sidebar")
            .auto_shrink([false, false])
            .show(&mut side_child, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(0.0, 2.0);
                let row_w = ui.available_width();
                for (n, &i) in visible.iter().enumerate() {
                    if n == studio_count && i >= PAGES.len() {
                        if studio_count > 0 {
                            ui.add_space(8.0);
                            let (hr, _) = ui.allocate_exact_size(Vec2::new(row_w, 1.0), Sense::hover());
                            ui.painter().hline(hr.min.x + 6.0..=hr.max.x - 6.0, hr.center().y, egui::Stroke::new(1.0, t.divider));
                            ui.add_space(8.0);
                        }
                        // Crisp muted uppercase RUSTUDIO section header (matching Start Page JUMP TO)
                        let (hdr_r, _) = ui.allocate_exact_size(Vec2::new(row_w, 20.0), Sense::hover());
                        let mut job = egui::text::LayoutJob::default();
                        job.append(
                            "RUSTUDIO",
                            0.0,
                            egui::TextFormat {
                                font_id: FontId::new(10.5, egui::FontFamily::Name("bold".into())),
                                color: t.text_dim,
                                extra_letter_spacing: 1.4,
                                ..Default::default()
                            },
                        );
                        let g = ui.fonts_mut(|f| f.layout_job(job));
                        ui.painter().galley(
                            Pos2::new(hdr_r.min.x + 10.0, hdr_r.center().y - g.size().y * 0.5),
                            g,
                            t.text_dim,
                        );
                        ui.add_space(2.0);
                    }
                    let (_, r) = ui.allocate_space(Vec2::new(row_w, LIST_ROW_H));
                    let resp = ui.interact(r, egui::Id::new(("studio_settings_page", i)), Sense::click());
                    self.hits.push((Hit::Page(i), r));
                    let selected = i == self.page;
                    if selected {
                        ui.painter().rect_filled(r, 6.0, t.accent);
                    } else if resp.hovered() {
                        ui.painter().rect_filled(r, 6.0, t.hover);
                    }
                    let fg = if selected { t.text_on_accent } else { t.text };
                    let icon_col = if selected { t.text_on_accent } else { t.text_muted };
                    let mut text_x = r.min.x + 10.0;
                    if let Some(icon_name) = page_icon(i) {
                        let ir = Rect::from_center_size(Pos2::new(r.min.x + 18.0, r.center().y), Vec2::splat(15.0));
                        rustudio_engine::ti::paint(ui.painter(), ir, icon_name, icon_col);
                        text_x = r.min.x + 32.0;
                    }
                    ui.painter().text(
                        Pos2::new(text_x, r.center().y),
                        egui::Align2::LEFT_CENTER,
                        page_name(i),
                        FontId::proportional(FONT),
                        fg,
                    );
                    if resp.clicked() && !selected {
                        self.page = i;
                        self.editing = None;
                    }
                }
            });

        let grid = Rect::from_min_max(Pos2::new(list.max.x + 6.0, top + 4.0), Pos2::new(full.max.x - 4.0, bottom - 2.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(grid).layout(egui::Layout::top_down(egui::Align::Min)));
        child.set_clip_rect(grid);
        let mut area = egui::ScrollArea::vertical()
            .id_salt(("studio_settings_grid", self.page))
            .auto_shrink([false, false]);
        if let Some(y) = self.scroll_to.take() {
            area = area.vertical_scroll_offset(y);
        }
        area.show(&mut child, |ui| self.grid(ui));

        // Footer bar buttons
        let mut close = false;
        let font = FontId::proportional(FONT);
        let button = |ui: &mut egui::Ui, r: Rect, id: &str, text: &str, primary: bool| {
            let resp = ui.interact(r, egui::Id::new(id), Sense::click());
            let (fill, stroke_col, text_col) = if primary {
                (
                    if resp.hovered() { t.accent_hover } else { t.accent },
                    t.accent,
                    t.text_on_accent,
                )
            } else {
                (
                    if resp.hovered() { t.pill_hover } else { t.pill_bg },
                    t.border,
                    t.text,
                )
            };
            ui.painter().rect_filled(r, 6.0, fill);
            ui.painter().rect_stroke(r, 6.0, egui::Stroke::new(1.0, stroke_col), egui::StrokeKind::Inside);
            ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, text, font.clone(), text_col);
            resp.clicked()
        };
        let by = full.max.y - 23.0;
        let rw = ui.fonts_mut(|f| f.layout_no_wrap("Reset all settings".into(), font.clone(), t.text).size().x) + 18.0;
        if button(
            ui,
            Rect::from_center_size(Pos2::new(full.min.x + 10.0 + rw / 2.0, by), Vec2::new(rw, 26.0)),
            "studio_settings_reset",
            "Reset all settings",
            false,
        ) {
            self.confirm_reset = true;
        }
        let toggle_x = full.min.x + 20.0 + rw;
        let toggle_max_x = full.max.x - 98.0;
        if toggle_max_x - toggle_x > 120.0 {
            let toggle_r = Rect::from_min_max(
                Pos2::new(toggle_x, by - 11.0),
                Pos2::new(toggle_max_x, by + 11.0),
            );
            ui.put(
                toggle_r,
                egui::Checkbox::new(
                    &mut self.show_inactive,
                    egui::RichText::new("Show all (Luau settings())").size(DESC_FONT).color(t.text_muted),
                ),
            );
        }
        let close_r = Rect::from_center_size(Pos2::new(full.max.x - 10.0 - 40.0, by), Vec2::new(80.0, 26.0));
        self.hits.push((Hit::Close, close_r));
        if button(ui, close_r, "studio_settings_close", "Close", false) {
            close = true;
        }
        if self.confirm_reset {
            self.reset_confirm(ui.ctx());
        }
        close
    }

    fn reset_confirm(&mut self, ctx: &egui::Context) {
        egui::Modal::new(egui::Id::new("studio_settings_reset_confirm")).show(ctx, |ui| {
            ui.set_width(320.0);
            ui.label(egui::RichText::new("Reset Settings").strong());
            ui.add_space(6.0);
            ui.label("Reset every Studio setting to its default?");
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Reset All Settings").clicked() {
                    reset_all();
                    self.editing = None;
                    self.confirm_reset = false;
                }
                if ui.button("Cancel").clicked() {
                    self.confirm_reset = false;
                }
            });
        });
    }

    /// The page's property grid (or dedicated Themes page).
    fn grid(&mut self, ui: &mut egui::Ui) {
        if self.page == RUSTUDIO_THEMES_PAGE {
            return self.themes_page(ui);
        }
        if self.page >= PAGES.len() {
            return self.rustudio_grid(ui, self.page);
        }
        let t = crate::studio_ui::theme::current();
        let page = PAGES[self.page];
        if page == "Rendering" {
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("3D Render Scale, Anti-Aliasing, Quality Presets & Performance Overlay:").small().color(t.text_muted));
                if ui.button("Open Rustudio Performance →").clicked() {
                    self.page = RUSTUDIO_PERF_PAGE;
                }
            });
            ui.add_space(4.0);
        }
        let rows: Vec<usize> = (0..DEFS.len()).filter(|&i| DEFS[i].page == page && self.matches(&DEFS[i])).collect();
        let w = ui.available_width();
        let font = FontId::proportional(FONT);
        // The value column starts after the page's widest label (Qt sizes
        // the first column to its contents).
        let label_w = rows
            .iter()
            .map(|&i| ui.fonts_mut(|f| f.layout_no_wrap(DEFS[i].label.to_string(), font.clone(), t.text).size().x))
            .fold(0.0f32, f32::max);
        let col = (22.0 + label_w + 18.0).min((w * 0.54).max(160.0));
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let mut idx = 0;
        let mut first_cat = true;
        while idx < rows.len() {
            let cat = DEFS[rows[idx]].cat;
            let start = idx;
            while idx < rows.len() && DEFS[rows[idx]].cat == cat {
                idx += 1;
            }
            let cat_rows = &rows[start..idx];
            if !first_cat {
                ui.add_space(6.0);
            }
            first_cat = false;
            let (_, r) = ui.allocate_space(Vec2::new(w, ROW_H));
            let resp = ui.interact(r, egui::Id::new(("studio_settings_cat", self.page, cat)), Sense::click());
            let mut open = !self.collapsed.contains(&(self.page, cat));
            if resp.clicked() {
                if open {
                    self.collapsed.insert((self.page, cat));
                    self.editing = None;
                    egui::Popup::close_all(ui.ctx());
                } else {
                    self.collapsed.remove(&(self.page, cat));
                }
                open = !open;
                ui.ctx().request_repaint();
            }
            paint_category(ui, r, cat, open);
            if open {
                ui.push_id(("studio_settings_cat_body", self.page, cat), |ui| {
                    for &i in cat_rows {
                        self.row(ui, i, w, col);
                    }
                });
            }
        }
    }

    fn row(&mut self, ui: &mut egui::Ui, i: usize, w: f32, col: f32) {
        ui.push_id(("studio_settings_row", i), |ui| {
            let top = ui.cursor().min;
            self.row_inner(ui, i, w, col);
            if !has_effect(&DEFS[i]) {
                let t = crate::studio_ui::theme::current();
                let r = Rect::from_min_size(top, Vec2::new(w, ROW_H - 1.0));
                let veil = if t.is_light {
                    Color32::from_rgba_unmultiplied(t.panel.r(), t.panel.g(), t.panel.b(), 145)
                } else {
                    Color32::from_rgba_unmultiplied(t.canvas.r(), t.canvas.g(), t.canvas.b(), 110)
                };
                ui.painter().rect_filled(r, 0.0, veil);
                ui.interact(r, egui::Id::new(("studio_settings_noeffect", i)), Sense::hover())
                    .on_hover_text("No effect in rustudio yet (scripts can still read it through settings())");
            }
        });
    }

    fn row_inner(&mut self, ui: &mut egui::Ui, i: usize, w: f32, col: f32) {
        let t = crate::studio_ui::theme::current();
        let d = &DEFS[i];
        let (r, resp) = ui.allocate_exact_size(Vec2::new(w, ROW_H), Sense::hover());
        let inner = Rect::from_min_max(r.min, Pos2::new(r.max.x, r.max.y - 1.0));
        let p = ui.painter().clone();
        p.rect_filled(inner, 0.0, if resp.hovered() { t.hover } else { t.panel_alt });
        // The column divider.
        p.vline(r.min.x + col - 4.0, inner.y_range(), egui::Stroke::new(1.0, t.border_subtle));
        let ro = matches!(d.kind, Kind::ReadOnly);
        let tc = if ro { t.text_dim } else { t.text };
        let font = FontId::proportional(FONT);
        let label_rect = Rect::from_min_max(
            Pos2::new(r.min.x + 22.0, inner.min.y),
            Pos2::new((r.min.x + 22.0 + (col - 28.0).max(1.0)).min(r.min.x + col - 6.0), inner.max.y),
        );
        paint_clipped_label(ui, &p, label_rect, d.label, font.clone(), tc);
        let v = store().read().unwrap().vals[i].clone();
        let vx = r.min.x + col;
        let vr = Rect::from_min_max(Pos2::new(vx, inner.min.y), inner.max);
        let vresp = ui.interact(vr, egui::Id::new(("studio_settings_value", i)), Sense::click());
        if self.reveal == Some(i) {
            self.reveal = None;
            let in_content = r.min.y - ui.min_rect().min.y;
            self.scroll_to = Some((in_content - ui.clip_rect().height() / 3.0).max(0.0));
        }
        if ui.clip_rect().intersects(vr) {
            self.hits.push((Hit::Value(i), vr.intersect(ui.clip_rect())));
        }
        match (d.kind, &v) {
            (Kind::Bool, Val::Bool(b)) => {
                let br = Rect::from_center_size(Pos2::new(vx + 10.0, r.center().y), Vec2::splat(16.0));
                if *b {
                    p.rect_filled(br, 3.0, t.accent);
                    rustudio_engine::ti::paint(&p, br.shrink(2.0), "check", t.text_on_accent);
                } else {
                    p.rect_filled(br, 3.0, t.checkbox_bg);
                    p.rect_stroke(br, 3.0, egui::Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
                }
                if vresp.clicked() {
                    set(d.class, d.prop, Val::Bool(!b));
                }
            }
            (Kind::Enum(_, items), Val::Enum(e)) => {
                p.text(Pos2::new(vx + 3.0, r.center().y), egui::Align2::LEFT_CENTER, shown(d, &v), font.clone(), tc);
                let id = egui::Id::new(("studio_settings_enum", i));
                if vresp.clicked() {
                    egui::Popup::open_id(ui.ctx(), id);
                    ui.ctx().move_to_top(egui::LayerId::new(egui::Order::Foreground, id));
                }
                let width = vr.width().clamp(140.0, 320.0);
                let mut picked = None;
                egui::Popup::new(id, ui.ctx().clone(), egui::PopupAnchor::Position(vr.left_bottom()), ui.layer_id())
                    .kind(egui::PopupKind::Menu)
                    .open_memory(None)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                    .width(width)
                    .frame(
                        egui::Frame::popup(ui.style())
                            .fill(t.popup_bg)
                            .stroke(egui::Stroke::new(1.0, t.border))
                            .inner_margin(egui::Margin::same(3))
                            .corner_radius(6),
                    )
                    .show(|ui| {
                        ui.set_width(width - 6.0);
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        for (opt_idx, (_, n, s)) in items.iter().enumerate() {
                            let (_, ir) = ui.allocate_space(Vec2::new(ui.available_width(), 21.0));
                            let iresp = ui.interact(ir, egui::Id::new(("studio_settings_enum_opt", i, opt_idx)), Sense::click());
                            if *n == *e {
                                ui.painter().rect_filled(ir, 4.0, t.selection);
                            } else if iresp.hovered() {
                                ui.painter().rect_filled(ir, 4.0, t.hover);
                            }
                            let itc = if *n == *e { t.selection_text } else { t.text };
                            ui.painter().text(Pos2::new(ir.min.x + 6.0, ir.center().y), egui::Align2::LEFT_CENTER, *s, FontId::proportional(FONT), itc);
                            if iresp.clicked() {
                                picked = Some(*n);
                            }
                        }
                    });
                if let Some(n) = picked {
                    set(d.class, d.prop, Val::Enum(n));
                }
            }
            (Kind::ReadOnly, _) => {
                p.text(Pos2::new(vx + 3.0, r.center().y), egui::Align2::LEFT_CENTER, shown(d, &v), font.clone(), t.text_dim);
            }
            (Kind::Color, Val::Color(cv)) => {
                let sw = Rect::from_center_size(Pos2::new(vx + 8.0, r.center().y), Vec2::splat(12.0));
                let mut srgb = color32(*cv);
                p.rect_filled(sw, 2.0, srgb);
                p.rect_stroke(sw, 2.0, egui::Stroke::new(1.0, t.border_strong), egui::StrokeKind::Inside);
                let sw_hit = sw.expand(4.0);
                let sw_resp = ui
                    .interact(sw_hit, egui::Id::new(("studio_settings_swatch", i)), Sense::click())
                    .on_hover_text("Pick color");
                let pop_id = egui::Id::new(("studio_settings_color_popup", i));
                if sw_resp.clicked() {
                    self.editing = None;
                    egui::Popup::toggle_id(ui.ctx(), pop_id);
                    if egui::Popup::is_id_open(ui.ctx(), pop_id) {
                        ui.ctx().move_to_top(egui::LayerId::new(egui::Order::Foreground, pop_id));
                    }
                }
                let mut picked: Option<[f32; 3]> = None;
                egui::Popup::new(
                    pop_id,
                    ui.ctx().clone(),
                    egui::PopupAnchor::Position(sw.left_bottom() + Vec2::new(0.0, 2.0)),
                    ui.layer_id(),
                )
                .kind(egui::PopupKind::Popup)
                .open_memory(None)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .frame(egui::Frame::popup(ui.style()).fill(t.popup_bg).stroke(egui::Stroke::new(1.0, t.border)).inner_margin(egui::Margin::same(8)))
                .show(|ui| {
                    if egui::color_picker::color_picker_color32(
                        ui,
                        &mut srgb,
                        egui::color_picker::Alpha::Opaque,
                    ) {
                        picked = Some([
                            srgb.r() as f32 / 255.0,
                            srgb.g() as f32 / 255.0,
                            srgb.b() as f32 / 255.0,
                        ]);
                    }
                });
                if let Some(rgb) = picked {
                    set(d.class, d.prop, Val::Color(rgb));
                }
                let tx = vx + 19.0;
                let editing = self.editing.as_ref().is_some_and(|(e, _)| *e == i);
                if editing {
                    let er = Rect::from_min_max(
                        Pos2::new(tx - 2.0, inner.min.y + 3.0),
                        Pos2::new(inner.max.x - 2.0, inner.max.y - 3.0),
                    );
                    let mut text = self.editing.as_ref().map(|(_, t)| t.clone()).unwrap_or_default();
                    let id = egui::Id::new(("studio_settings_edit", i));
                    let te = ui.put(
                        er,
                        egui::TextEdit::singleline(&mut text)
                            .id(id)
                            .font(font.clone())
                            .margin(egui::Margin::symmetric(2, 1)),
                    );
                    if !te.has_focus() && !te.lost_focus() {
                        te.request_focus();
                    }
                    let enter = ui.input(|inp| inp.key_pressed(egui::Key::Enter));
                    let esc = ui.input(|inp| inp.key_pressed(egui::Key::Escape));
                    if esc {
                        self.editing = None;
                    } else if te.lost_focus() || enter {
                        if let Some(nv) = parse(d, &text) {
                            set(d.class, d.prop, nv);
                        }
                        self.editing = None;
                    } else {
                        self.editing = Some((i, text));
                    }
                } else {
                    p.text(Pos2::new(tx, r.center().y), egui::Align2::LEFT_CENTER, shown(d, &v), font.clone(), tc);
                    if vresp.clicked() && !sw_resp.hovered() {
                        self.editing = Some((i, shown(d, &v)));
                    }
                }
            }
            _ => {
                let mut tx = vx + 3.0;
                if let Val::Color(cv) = &v {
                    let sw = Rect::from_center_size(Pos2::new(vx + 8.0, r.center().y), Vec2::splat(10.0));
                    p.rect_filled(sw, 0.0, color32(*cv));
                    tx = vx + 19.0;
                }
                let editing = self.editing.as_ref().is_some_and(|(e, _)| *e == i);
                if editing {
                    let er = Rect::from_min_max(Pos2::new(tx - 2.0, inner.min.y + 3.0), Pos2::new(inner.max.x - 2.0, inner.max.y - 3.0));
                    let mut text = self.editing.as_ref().map(|(_, t)| t.clone()).unwrap_or_default();
                    let id = egui::Id::new(("studio_settings_edit", i));
                    let te = ui.put(
                        er,
                        egui::TextEdit::singleline(&mut text).id(id).font(font.clone()).margin(egui::Margin::symmetric(2, 1)),
                    );
                    if !te.has_focus() && !te.lost_focus() {
                        te.request_focus();
                    }
                    let enter = ui.input(|inp| inp.key_pressed(egui::Key::Enter));
                    let esc = ui.input(|inp| inp.key_pressed(egui::Key::Escape));
                    if esc {
                        self.editing = None;
                    } else if te.lost_focus() || enter {
                        if let Some(nv) = parse(d, &text) {
                            set(d.class, d.prop, nv);
                        }
                        self.editing = None;
                    } else {
                        self.editing = Some((i, text));
                    }
                } else {
                    p.text(Pos2::new(tx, r.center().y), egui::Align2::LEFT_CENTER, shown(d, &v), font.clone(), tc);
                    if vresp.clicked() {
                        let start = match &v {
                            Val::Num(_) | Val::Color(_) | Val::Font(..) => shown(d, &v),
                            Val::Str(s) => s.clone(),
                            _ => String::new(),
                        };
                        self.editing = Some((i, start));
                    }
                }
            }
        }
    }
}

// ------------------------------------------------------------------ Theme UI bridge

/// Actions queued by the Themes page inside Studio Settings -> RUSTUDIO -> Themes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeUiAction {
    ImportXmlTheme,
    ExportXmlThemeDocs,
}

fn theme_ui_action_lock() -> &'static Mutex<Option<ThemeUiAction>> {
    static ACTION: OnceLock<Mutex<Option<ThemeUiAction>>> = OnceLock::new();
    ACTION.get_or_init(|| Mutex::new(None))
}

fn theme_status_lock() -> &'static Mutex<Option<(String, bool)>> {
    static STATUS: OnceLock<Mutex<Option<(String, bool)>>> = OnceLock::new();
    STATUS.get_or_init(|| Mutex::new(None))
}

/// Takes the next queued Theme UI action (Import / Export XML docs), if any.
pub fn take_theme_ui_action() -> Option<ThemeUiAction> {
    theme_ui_action_lock().lock().ok().and_then(|mut g| g.take())
}

fn push_theme_ui_action(action: ThemeUiAction) {
    if let Ok(mut g) = theme_ui_action_lock().lock() {
        *g = Some(action);
    }
}

/// Sets a status or error banner shown at the top of Studio Settings -> Themes.
pub fn set_theme_status(message: impl Into<String>, is_error: bool) {
    if let Ok(mut g) = theme_status_lock().lock() {
        *g = Some((message.into(), is_error));
    }
}

fn get_theme_status() -> Option<(String, bool)> {
    theme_status_lock().lock().ok().and_then(|g| g.clone())
}

fn clear_theme_status() {
    if let Ok(mut g) = theme_status_lock().lock() {
        *g = None;
    }
}

const DESC_FONT: f32 = 11.0;

// ------------------------------------------------------------------ Rustudio Pages

impl Dialog {
    /// Dedicated Themes page: Import/Export XML action bar, Built-in Themes grid
    /// (Dark, Light, seasonal Christmas [NEW!]), and Imported custom XML themes.
    fn themes_page(&mut self, ui: &mut egui::Ui) {
        use crate::studio_ui::theme;
        let t = theme::current();
        let active_id = theme::active_id();

        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 10.0);

                // Header + XML action bar
                ui.label(
                    egui::RichText::new("Themes")
                        .font(FontId::new(16.0, egui::FontFamily::Name("bold".into())))
                        .color(t.text),
                );
                ui.label(
                    egui::RichText::new("Switch between built-in palettes or import your own custom XML theme.")
                        .size(12.0)
                        .color(t.text_muted),
                );

                ui.horizontal_wrapped(|ui| {
                    let import_btn = egui::Button::new(
                        egui::RichText::new("Import XML Theme File")
                            .size(12.0)
                            .color(t.text_on_accent),
                    )
                    .fill(t.accent)
                    .stroke(egui::Stroke::new(1.0, t.accent))
                    .corner_radius(6.0)
                    .min_size(Vec2::new(0.0, 30.0));
                    if ui.add(import_btn).clicked() {
                        push_theme_ui_action(ThemeUiAction::ImportXmlTheme);
                    }

                    let export_btn = egui::Button::new(
                        egui::RichText::new("Export XML Documentation")
                            .size(12.0)
                            .color(t.text),
                    )
                    .fill(t.pill_bg)
                    .stroke(egui::Stroke::new(1.0, t.border))
                    .corner_radius(6.0)
                    .min_size(Vec2::new(0.0, 30.0));
                    if ui.add(export_btn).clicked() {
                        push_theme_ui_action(ThemeUiAction::ExportXmlThemeDocs);
                    }
                });

                // Status / error banner
                if let Some((msg, is_err)) = get_theme_status() {
                    let accent = if is_err { t.danger } else { t.success };
                    egui::Frame::new()
                        .fill(accent.gamma_multiply(0.16))
                        .stroke(egui::Stroke::new(1.0, accent.gamma_multiply(0.6)))
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&msg).size(12.0).color(t.text),
                                    )
                                    .wrap(),
                                );
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    let (xr, xresp) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::click());
                                    rustudio_engine::ti::paint(
                                        ui.painter(),
                                        xr.shrink(2.0),
                                        "x",
                                        if xresp.hovered() { t.text } else { t.text_muted },
                                    );
                                    if xresp.clicked() {
                                        clear_theme_status();
                                    }
                                });
                            });
                        });
                }

                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new("BUILT-IN THEMES")
                        .font(FontId::new(10.5, egui::FontFamily::Name("bold".into())))
                        .color(t.text_dim),
                );

                // Built-in cards
                let show_christmas = theme::is_christmas_season() || active_id.eq_ignore_ascii_case("christmas");
                let mut builtins: Vec<(&str, &str, Option<&str>, theme::ThemePalette)> = vec![
                    ("dark", "Dark", None, theme::dark_palette()),
                    ("light", "Light", None, theme::light_palette()),
                    ("rose-pine", "Rosé Pine", None, theme::rose_pine_palette()),
                ];
                if show_christmas {
                    let badge = if theme::is_christmas_season() { Some("NEW!") } else { None };
                    builtins.push(("christmas", "Christmas", badge, theme::christmas_palette()));
                }

                let avail_w = ui.available_width().max(200.0);
                let card_gap = 10.0;
                let cols = if avail_w >= 540.0 { 3 } else if avail_w >= 340.0 { 2 } else { 1 };
                let card_w = ((avail_w - card_gap * (cols as f32 - 1.0)) / cols as f32).floor();

                for chunk in builtins.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(card_gap, 0.0);
                        for &(id, name, badge, pal) in chunk {
                            let selected = active_id.eq_ignore_ascii_case(id);
                            let (r, resp) = ui.allocate_exact_size(Vec2::new(card_w, 86.0), Sense::click());
                            let p = ui.painter();
                            let bg = if resp.hovered() { t.card_hover } else { t.card };
                            let stroke = if selected {
                                egui::Stroke::new(2.0, t.accent)
                            } else if resp.hovered() {
                                egui::Stroke::new(1.0, t.border_strong)
                            } else {
                                egui::Stroke::new(1.0, t.border)
                            };
                            p.rect_filled(r, 8.0, bg);
                            p.rect_stroke(r, 8.0, stroke, egui::StrokeKind::Inside);

                            // Title + badge + active check
                            let title_pos = Pos2::new(r.min.x + 12.0, r.min.y + 18.0);
                            let title_rect = p.text(
                                title_pos,
                                egui::Align2::LEFT_CENTER,
                                name,
                                FontId::new(13.5, egui::FontFamily::Name("bold".into())),
                                t.text,
                            );
                            if let Some(b_text) = badge {
                                let bf = FontId::new(9.5, egui::FontFamily::Name("bold".into()));
                                let bw = ui.fonts_mut(|f| f.layout_no_wrap(b_text.into(), bf.clone(), t.text_on_accent).size().x) + 10.0;
                                let br = Rect::from_min_size(
                                    Pos2::new(title_rect.max.x + 7.0, title_pos.y - 8.5),
                                    Vec2::new(bw, 17.0),
                                );
                                p.rect_filled(br, 4.0, pal.accent_secondary);
                                p.text(br.center(), egui::Align2::CENTER_CENTER, b_text, bf, pal.canvas);
                            }
                            if selected {
                                let cr = Rect::from_center_size(Pos2::new(r.max.x - 18.0, r.min.y + 18.0), Vec2::splat(18.0));
                                p.circle_filled(cr.center(), 9.0, t.accent);
                                rustudio_engine::ti::paint(p, cr.shrink(3.5), "check", t.text_on_accent);
                            }

                            // Swatch strip (canvas, panel, accent, text)
                            let swatches = [pal.canvas, pal.panel, pal.accent, pal.text];
                            for (si, col) in swatches.iter().enumerate() {
                                let cx = r.min.x + 20.0 + si as f32 * 24.0;
                                let cy = r.max.y - 24.0;
                                p.circle_filled(Pos2::new(cx, cy), 8.5, *col);
                                p.circle_stroke(Pos2::new(cx, cy), 8.5, egui::Stroke::new(1.0, t.border_strong));
                            }

                            if resp.clicked() {
                                theme::set_active(id);
                                theme::apply_to_egui(ui.ctx());
                                clear_theme_status();
                            }
                        }
                    });
                }

                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new("ICON STYLE")
                        .font(FontId::new(10.5, egui::FontFamily::Name("bold".into())))
                        .color(t.text_dim),
                );
                let active_icon_style = rustudio_core::rustudio_settings::icon_style();
                ui.horizontal_wrapped(|ui| {
                    for &(id, label) in &[
                        ("default", "Default"),
                        ("classic", "Classic"),
                        ("monochrome", "Monochrome"),
                        ("pastel", "Pastel"),
                        ("vibrant", "Vibrant"),
                    ] {
                        let is_sel = active_icon_style == id;
                        let btn = egui::Button::new(
                            egui::RichText::new(label)
                                .size(12.0)
                                .color(if is_sel { t.text_on_accent } else { t.text }),
                        )
                        .fill(if is_sel { t.accent } else { t.pill_bg })
                        .stroke(egui::Stroke::new(1.0, if is_sel { t.accent } else { t.border }))
                        .corner_radius(6.0)
                        .min_size(Vec2::new(0.0, 28.0));
                        if ui.add(btn).clicked() {
                            rustudio_core::rustudio_settings::set_icon_style(id);
                        }
                    }
                });

                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new("IMPORTED")
                        .font(FontId::new(10.5, egui::FontFamily::Name("bold".into())))
                        .color(t.text_dim),
                );

                let imported = theme::list_imported_themes();
                if imported.is_empty() {
                    egui::Frame::new()
                        .fill(t.panel_alt)
                        .stroke(egui::Stroke::new(1.0, t.border_subtle))
                        .corner_radius(8.0)
                        .inner_margin(egui::Margin::symmetric(12, 12))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new("No custom XML themes imported yet.")
                                    .size(12.5)
                                    .strong()
                                    .color(t.text_muted),
                            );
                            ui.label(
                                egui::RichText::new("Click \"Export XML Documentation\" to generate a commented template covering every color token, customize it, then click \"Import XML Theme File\".")
                                    .size(11.5)
                                    .color(t.text_dim),
                            );
                        });
                } else {
                    let mut delete_id: Option<String> = None;
                    for ct in &imported {
                        let selected = active_id.eq_ignore_ascii_case(&ct.id);
                        let (r, resp) = ui.allocate_exact_size(Vec2::new(avail_w, 60.0), Sense::click());
                        let p = ui.painter();
                        let bg = if resp.hovered() { t.card_hover } else { t.card };
                        let stroke = if selected {
                            egui::Stroke::new(2.0, t.accent)
                        } else if resp.hovered() {
                            egui::Stroke::new(1.0, t.border_strong)
                        } else {
                            egui::Stroke::new(1.0, t.border)
                        };
                        p.rect_filled(r, 8.0, bg);
                        p.rect_stroke(r, 8.0, stroke, egui::StrokeKind::Inside);

                        // Delete button on the right
                        let del_r = Rect::from_center_size(Pos2::new(r.max.x - 22.0, r.center().y), Vec2::splat(26.0));
                        let del_resp = ui
                            .interact(del_r, egui::Id::new(("theme_delete", &ct.id)), Sense::click())
                            .on_hover_text("Delete imported theme");
                        if del_resp.hovered() {
                            p.rect_filled(del_r, 5.0, t.danger.gamma_multiply(0.2));
                        }
                        rustudio_engine::ti::paint(
                            p,
                            del_r.shrink(5.0),
                            "trash",
                            if del_resp.hovered() { t.danger } else { t.text_muted },
                        );

                        // Active checkmark left of delete
                        if selected {
                            let cr = Rect::from_center_size(Pos2::new(del_r.min.x - 16.0, r.center().y), Vec2::splat(18.0));
                            p.circle_filled(cr.center(), 9.0, t.accent);
                            rustudio_engine::ti::paint(p, cr.shrink(3.5), "check", t.text_on_accent);
                        }

                        // Name & author/base subtitle
                        let sub = if ct.author.is_empty() {
                            format!("Base: {}", ct.base)
                        } else {
                            format!("By {}  ·  Base: {}", ct.author, ct.base)
                        };
                        p.text(
                            Pos2::new(r.min.x + 12.0, r.min.y + 19.0),
                            egui::Align2::LEFT_CENTER,
                            &ct.name,
                            FontId::new(13.0, egui::FontFamily::Name("bold".into())),
                            t.text,
                        );
                        p.text(
                            Pos2::new(r.min.x + 12.0, r.min.y + 38.0),
                            egui::Align2::LEFT_CENTER,
                            sub,
                            FontId::proportional(11.0),
                            t.text_muted,
                        );

                        // Swatches to the left of the action icons
                        let swatches = [ct.palette.canvas, ct.palette.panel, ct.palette.accent, ct.palette.text];
                        let sw_right = del_r.min.x - if selected { 42.0 } else { 18.0 };
                        for (si, col) in swatches.iter().enumerate() {
                            let cx = sw_right - (3 - si) as f32 * 20.0;
                            p.circle_filled(Pos2::new(cx, r.center().y), 7.0, *col);
                            p.circle_stroke(Pos2::new(cx, r.center().y), 7.0, egui::Stroke::new(1.0, t.border_strong));
                        }

                        if del_resp.clicked() {
                            delete_id = Some(ct.id.clone());
                        } else if resp.clicked() {
                            theme::set_active(&ct.id);
                            theme::apply_to_egui(ui.ctx());
                            clear_theme_status();
                        }
                    }
                    if let Some(id) = delete_id {
                        match theme::delete_imported_theme(&id) {
                            Ok(()) => {
                                theme::apply_to_egui(ui.ctx());
                                set_theme_status("Deleted imported theme.", false);
                            }
                            Err(e) => set_theme_status(format!("Delete failed: {e}"), true),
                        }
                    }
                }
            });
    }

    /// rustudio's own options filtered to one sub-page.
    fn rustudio_grid(&mut self, ui: &mut egui::Ui, subpage: usize) {
        use rustudio_core::rustudio_settings::{self as rs, OptKind, Shown, OPTS};
        let t = crate::studio_ui::theme::current();
        let rows: Vec<usize> = (0..OPTS.len())
            .filter(|&i| rustudio_subpage_for_opt(&OPTS[i]) == subpage && self.matches_opt(&OPTS[i]))
            .collect();
        let w = ui.available_width();
        let font = FontId::proportional(FONT);
        let label_w = rows
            .iter()
            .map(|&i| ui.fonts_mut(|f| f.layout_no_wrap(OPTS[i].label.to_string(), font.clone(), t.text).size().x))
            .fold(0.0f32, f32::max);
        let col = (22.0 + label_w + 18.0).min((w * 0.54).max(160.0));
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let mut idx = 0;
        let mut first_cat = true;
        while idx < rows.len() {
            let cat = OPTS[rows[idx]].cat;
            let start = idx;
            while idx < rows.len() && OPTS[rows[idx]].cat == cat {
                idx += 1;
            }
            let cat_rows = &rows[start..idx];
            if !first_cat {
                ui.add_space(6.0);
            }
            first_cat = false;
            let (_, r) = ui.allocate_space(Vec2::new(w, ROW_H));
            let resp = ui.interact(r, egui::Id::new(("studio_settings_cat", self.page, cat)), Sense::click());
            let mut open = !self.collapsed.contains(&(self.page, cat));
            if resp.clicked() {
                if open {
                    self.collapsed.insert((self.page, cat));
                    self.editing = None;
                    egui::Popup::close_all(ui.ctx());
                } else {
                    self.collapsed.remove(&(self.page, cat));
                }
                open = !open;
                ui.ctx().request_repaint();
            }
            paint_category(ui, r, cat, open);
            if open {
                ui.push_id(("studio_settings_cat_body", self.page, cat), |ui| {
                    for &i in cat_rows {
                        let o = &OPTS[i];
                        ui.push_id(("studio_settings_row", DEFS.len() + i), |ui| {
                    let env = rs::overridden_by(o);
                    let inactive = rs::inactive(o);
                    let locked = env.is_some();
                    let disabled = locked || inactive.is_some();
                    let mut note = o.desc.to_string();
                    if let Some(e) = env {
                        note = format!("Set by {e} (the environment wins over this setting). {note}");
                    } else if let Some(reason) = inactive {
                        note = format!("{reason} {note}");
                    }
                    let mut desc_job = egui::text::LayoutJob {
                        wrap: egui::text::TextWrapping::wrap_at_width((w - 22.0 - 8.0).max(80.0)),
                        ..Default::default()
                    };
                    if rs::restart_pending(o) {
                        desc_job.append(
                            "[Restart required] ",
                            0.0,
                            egui::TextFormat {
                                font_id: FontId::proportional(DESC_FONT),
                                color: t.warning,
                                ..Default::default()
                            },
                        );
                    }
                    desc_job.append(
                        &note,
                        0.0,
                        egui::TextFormat {
                            font_id: FontId::proportional(DESC_FONT),
                            color: t.text_muted,
                            ..Default::default()
                        },
                    );
                    let galley = ui.fonts_mut(|f| f.layout_job(desc_job));
                    let top_h = if matches!(o.kind, OptKind::IntRange { .. } | OptKind::Action { .. }) {
                        ROW_H.max(30.0)
                    } else {
                        ROW_H
                    };
                    let h = top_h + galley.size().y + 12.0;
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
                    let inner = Rect::from_min_max(r.min, Pos2::new(r.max.x, r.max.y - 1.0));
                    let p = ui.painter().clone();
                    p.rect_filled(inner, 0.0, if resp.hovered() { t.hover } else { t.panel_alt });
                    let top = Rect::from_min_size(r.min, Vec2::new(w, top_h));
                    p.vline(r.min.x + col - 4.0, top.y_range(), egui::Stroke::new(1.0, t.border_subtle));
                    let dim = disabled;
                    let tc = if dim { t.text_dim } else { t.text };
                    let label_rect = Rect::from_min_max(
                        Pos2::new(r.min.x + 22.0, top.min.y),
                        Pos2::new((r.min.x + 22.0 + (col - 28.0).max(1.0)).min(r.min.x + col - 6.0), top.max.y),
                    );
                    paint_clipped_label(ui, &p, label_rect, o.label, font.clone(), tc);
                    p.galley(Pos2::new(r.min.x + 22.0, top.max.y + 4.0), galley, t.text_muted);
                    let vx = r.min.x + col;
                    let vr = Rect::from_min_max(Pos2::new(vx, top.min.y), Pos2::new(top.max.x, top.max.y - 1.0));
                    let vresp = ui.interact(
                        vr,
                        egui::Id::new(("rustudio_option_value", i)),
                        if disabled || matches!(o.kind, OptKind::Float { .. } | OptKind::IntRange { .. } | OptKind::Action { .. }) {
                            Sense::hover()
                        } else {
                            Sense::click()
                        },
                    );
                    if ui.clip_rect().intersects(vr) {
                        self.hits.push((Hit::Opt(i), vr.intersect(ui.clip_rect())));
                    }
                    match (o.kind, rs::shown(o)) {
                        (OptKind::Bool, Shown::Bool(b)) => {
                            let br = Rect::from_center_size(Pos2::new(vx + 10.0, top.center().y), Vec2::splat(16.0));
                            let on = if dim { t.text_dim } else { t.accent };
                            if b {
                                p.rect_filled(br, 3.0, on);
                                rustudio_engine::ti::paint(&p, br.shrink(2.0), "check", t.text_on_accent);
                            } else {
                                p.rect_filled(br, 3.0, t.checkbox_bg);
                                p.rect_stroke(br, 3.0, egui::Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
                            }
                            if vresp.clicked() {
                                rs::set_bool(o.key, !b);
                            }
                        }
                        (OptKind::Float { default, min, max, slider_min, slider_max, log }, Shown::Float(current)) => {
                            let mut val = current;
                            let is_default = (val - default).abs() <= 1e-4;
                            let mut reset = false;
                            let mut child = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(vr.shrink2(Vec2::new(4.0, 1.0)))
                                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
                            );
                            child.spacing_mut().item_spacing.x = 6.0;
                            let reset_w = if !is_default && !disabled { 42.0 } else { 0.0 };
                            let slider_w = (child.available_width() - 64.0 - reset_w).clamp(60.0, 180.0);
                            child.spacing_mut().slider_width = slider_w;
                            let slider = egui::Slider::new(&mut val, slider_min..=slider_max)
                                .logarithmic(log)
                                .clamping(egui::SliderClamping::Never)
                                .custom_formatter(|n, _| rs::format_float(n as f32))
                                .custom_parser(|s| rs::parse_float(s, min, max).map(f64::from));
                            let resp = child.add_enabled(!disabled, slider);
                            if resp.changed() {
                                rs::set_float(o.key, val, default, min, max);
                            }
                            if !is_default && !disabled
                                && child
                                    .add(egui::Button::new(egui::RichText::new("Reset").size(11.0).color(crate::studio_ui::theme::current().text_dim)).frame(false))
                                    .clicked()
                            {
                                reset = true;
                            }
                            if reset {
                                rs::set_float(o.key, default, default, min, max);
                            }
                        }
                        (OptKind::Choice(items), Shown::Choice(_)) if o.key == "fps" => {
                            let ei = DEFS.len() + i;
                            let fmt = |f: f32| if f.fract() == 0.0 { format!("{}", f as u32) } else { format!("{f}") };
                            let current = rs::fps_limit();
                            let arrow = Rect::from_min_max(Pos2::new(top.max.x - 20.0, top.min.y + 1.0), Pos2::new(top.max.x - 2.0, top.max.y - 2.0));
                            let id = egui::Id::new(("rustudio_option_choice", i));
                            let editing = self.editing.as_ref().is_some_and(|(e, _)| *e == ei);
                            if editing && !disabled {
                                let er = Rect::from_min_max(Pos2::new(vx + 1.0, top.min.y + 1.0), Pos2::new(arrow.min.x - 2.0, top.max.y - 2.0));
                                let mut text = self.editing.as_ref().map(|(_, t)| t.clone()).unwrap_or_default();
                                let te = ui.put(
                                    er,
                                    egui::TextEdit::singleline(&mut text)
                                        .id(egui::Id::new(("rustudio_option_edit", i)))
                                        .hint_text("FPS (empty: Unlimited)")
                                        .font(font.clone())
                                        .margin(egui::Margin::symmetric(2, 1)),
                                );
                                if !te.has_focus() && !te.lost_focus() {
                                    te.request_focus();
                                }
                                let enter = ui.input(|inp| inp.key_pressed(egui::Key::Enter));
                                let esc = ui.input(|inp| inp.key_pressed(egui::Key::Escape));
                                if esc {
                                    self.editing = None;
                                } else if te.lost_focus() || enter {
                                    let tr = text.trim();
                                    if tr.is_empty() || tr.eq_ignore_ascii_case("unlimited") {
                                        rs::set_choice(o.key, "unlimited", items[0].0);
                                    } else if let Some(f) = rs::parse_fps(tr) {
                                        rs::set_choice(o.key, &fmt(f), items[0].0);
                                    }
                                    self.editing = None;
                                } else {
                                    self.editing = Some((ei, text));
                                }
                            } else {
                                let label = current.map_or_else(|| "Unlimited".to_string(), |f| format!("{} FPS", fmt(f)));
                                p.text(Pos2::new(vx + 3.0, top.center().y), egui::Align2::LEFT_CENTER, label, font.clone(), tc);
                                let on_arrow = ui.input(|inp| inp.pointer.interact_pos()).is_some_and(|q| arrow.contains(q));
                                if vresp.clicked() && !on_arrow && !disabled {
                                    self.editing = Some((ei, current.map(fmt).unwrap_or_default()));
                                }
                                if vresp.clicked() && on_arrow && !disabled {
                                    egui::Popup::open_id(ui.ctx(), id);
                                    ui.ctx().move_to_top(egui::LayerId::new(egui::Order::Foreground, id));
                                }
                            }
                            rustudio_engine::ti::paint(&p, arrow.shrink(3.0), "caret-down-filled", if disabled { t.text_dim } else { tc });
                            let width = vr.width().clamp(140.0, 320.0);
                            let mut picked = None;
                            egui::Popup::new(id, ui.ctx().clone(), egui::PopupAnchor::Position(vr.left_bottom()), ui.layer_id())
                                .kind(egui::PopupKind::Menu)
                                .open_memory(None)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                                .width(width)
                                .frame(
                                    egui::Frame::popup(ui.style())
                                        .fill(t.popup_bg)
                                        .stroke(egui::Stroke::new(1.0, t.border))
                                        .inner_margin(egui::Margin::same(3))
                                        .corner_radius(6),
                                )
                                .show(|ui| {
                                    ui.set_width(width - 6.0);
                                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                                    for (n, (v, s)) in items.iter().enumerate() {
                                        let sel = rs::parse_fps(v) == current;
                                        let (_, ir) = ui.allocate_space(Vec2::new(ui.available_width(), 21.0));
                                        let iresp = ui.interact(ir, egui::Id::new(("rustudio_option_choice_opt", i, n)), Sense::click());
                                        if sel {
                                            ui.painter().rect_filled(ir, 4.0, t.selection);
                                        } else if iresp.hovered() {
                                            ui.painter().rect_filled(ir, 4.0, t.hover);
                                        }
                                        let itc = if sel { t.selection_text } else { t.text };
                                        ui.painter().text(Pos2::new(ir.min.x + 6.0, ir.center().y), egui::Align2::LEFT_CENTER, *s, FontId::proportional(FONT), itc);
                                        if iresp.clicked() {
                                            picked = Some(n);
                                        }
                                    }
                                });
                            if let Some(n) = picked {
                                rs::set_choice(o.key, items[n].0, items[0].0);
                                self.editing = None;
                            }
                        }
                        (OptKind::Choice(items), Shown::Choice(sel)) => {
                            let screen = ui.ctx().content_rect();
                            let native_ppp = ui.ctx().native_pixels_per_point().unwrap_or(1.0).max(0.5);
                            let longer_px = screen.width().max(screen.height()) * ui.ctx().pixels_per_point();
                            let min_comfortable_scale = (longer_px / (native_ppp * 1100.0)).clamp(0.75, 1.60) * 0.72;
                            let fmt_item = |val: &str, label: &str| -> String {
                                if o.key == "ui_scale" && val != "auto" {
                                    if let Ok(pct) = val.parse::<f32>() {
                                        if (pct / 100.0) < min_comfortable_scale {
                                            return format!("{label} (too small for your screen)");
                                        }
                                    }
                                }
                                label.to_string()
                            };
                            let text = items
                                .get(sel)
                                .map(|x| fmt_item(x.0, x.1))
                                .unwrap_or_else(|| {
                                    if o.key == "ui_scale" {
                                        rs::ui_scale().map_or_else(|| "Auto".into(), |s| format!("{:.0}% (Custom)", s * 100.0))
                                    } else {
                                        String::new()
                                    }
                                });
                            p.text(Pos2::new(vx + 3.0, top.center().y), egui::Align2::LEFT_CENTER, &text, font.clone(), tc);
                            let id = egui::Id::new(("rustudio_option_choice", i));
                            if vresp.clicked() {
                                egui::Popup::open_id(ui.ctx(), id);
                                ui.ctx().move_to_top(egui::LayerId::new(egui::Order::Foreground, id));
                            }
                            let width = vr.width().clamp(210.0, 340.0);
                            let mut picked = None;
                            egui::Popup::new(id, ui.ctx().clone(), egui::PopupAnchor::Position(vr.left_bottom()), ui.layer_id())
                                .kind(egui::PopupKind::Menu)
                                .open_memory(None)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                                .width(width)
                                .frame(
                                    egui::Frame::popup(ui.style())
                                        .fill(t.popup_bg)
                                        .stroke(egui::Stroke::new(1.0, t.border))
                                        .inner_margin(egui::Margin::same(3))
                                        .corner_radius(6),
                                )
                                .show(|ui| {
                                    ui.set_width(width - 6.0);
                                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                                    for (n, (val, s)) in items.iter().enumerate() {
                                        let label = fmt_item(val, s);
                                        let (_, ir) = ui.allocate_space(Vec2::new(ui.available_width(), 21.0));
                                        let iresp = ui.interact(ir, egui::Id::new(("rustudio_option_choice_opt", i, n)), Sense::click());
                                        if n == sel {
                                            ui.painter().rect_filled(ir, 4.0, t.selection);
                                        } else if iresp.hovered() {
                                            ui.painter().rect_filled(ir, 4.0, t.hover);
                                        }
                                        let itc = if n == sel { t.selection_text } else { t.text };
                                        ui.painter().text(Pos2::new(ir.min.x + 6.0, ir.center().y), egui::Align2::LEFT_CENTER, &label, FontId::proportional(FONT), itc);
                                        if iresp.clicked() {
                                            picked = Some(n);
                                        }
                                    }
                                });
                            if let Some(n) = picked {
                                rs::set_choice(o.key, items[n].0, items[0].0);
                                if o.key == "present" {
                                    eframe::egui_wgpu::winit::set_runtime_present_mode(
                                        crate::offscreen::present_mode(false),
                                    );
                                }
                            }
                        }
                        (OptKind::Path, Shown::Path(path)) => {
                            let ei = DEFS.len() + i;
                            let editing = self.editing.as_ref().is_some_and(|(e, _)| *e == ei);
                            if editing && !disabled {
                                let er = Rect::from_min_max(Pos2::new(vx + 1.0, top.min.y + 1.0), Pos2::new(top.max.x - 2.0, top.max.y - 2.0));
                                let mut text = self.editing.as_ref().map(|(_, t)| t.clone()).unwrap_or_default();
                                let te = ui.put(
                                    er,
                                    egui::TextEdit::singleline(&mut text)
                                        .id(egui::Id::new(("rustudio_option_edit", i)))
                                        .font(font.clone())
                                        .margin(egui::Margin::symmetric(2, 1)),
                                );
                                if !te.has_focus() && !te.lost_focus() {
                                    te.request_focus();
                                }
                                let enter = ui.input(|inp| inp.key_pressed(egui::Key::Enter));
                                let esc = ui.input(|inp| inp.key_pressed(egui::Key::Escape));
                                if esc {
                                    self.editing = None;
                                } else if te.lost_focus() || enter {
                                    rs::set_path(o.key, &text);
                                    self.editing = None;
                                } else {
                                    self.editing = Some((ei, text));
                                }
                            } else {
                                let (lbl, col) = if path.is_empty() { ("(off)".to_string(), t.text_dim) } else { (path.clone(), tc) };
                                p.text(Pos2::new(vx + 3.0, top.center().y), egui::Align2::LEFT_CENTER, lbl, font.clone(), col);
                                if vresp.clicked() {
                                    self.editing = Some((ei, path));
                                }
                            }
                        }
                        (OptKind::IntRange { min, max, suffix }, Shown::Int(val)) => {
                            if disabled {
                                p.text(
                                    Pos2::new(vx + 3.0, top.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    format!("{val}{suffix}"),
                                    font.clone(),
                                    tc,
                                );
                            } else {
                                let er = Rect::from_min_max(
                                    Pos2::new(vx + 2.0, top.min.y + 3.0),
                                    Pos2::new((vx + 110.0).min(top.max.x - 4.0), top.max.y - 3.0),
                                );
                                let mut cur = val.clamp(min, max);
                                let resp = ui.put(
                                    er,
                                    egui::DragValue::new(&mut cur)
                                        .range(min..=max)
                                        .speed(0.25)
                                        .suffix(suffix),
                                );
                                if resp.changed() {
                                    rs::set_int(o.key, cur);
                                }
                            }
                        }
                        (OptKind::Action { button }, Shown::Action) => {
                            let btn_w = ui
                                .fonts_mut(|f| f.layout_no_wrap(button.to_string(), font.clone(), tc).size().x)
                                + 18.0;
                            let br = Rect::from_min_max(
                                Pos2::new(vx + 2.0, top.min.y + 3.0),
                                Pos2::new((vx + 2.0 + btn_w).min(top.max.x - 4.0), top.max.y - 3.0),
                            );
                            let bresp = ui.interact(
                                br,
                                egui::Id::new(("rustudio_option_action", i)),
                                if disabled { Sense::hover() } else { Sense::click() },
                            );
                            let fill = if disabled {
                                t.panel_alt
                            } else if bresp.hovered() {
                                t.pill_hover
                            } else {
                                t.pill_bg
                            };
                            p.rect_filled(br, 5.0, fill);
                            p.rect_stroke(br, 5.0, egui::Stroke::new(1.0, t.border), egui::StrokeKind::Inside);
                            p.text(br.center(), egui::Align2::CENTER_CENTER, button, font.clone(), tc);
                            if !disabled && bresp.clicked() && o.key == "virtual_mouse_reset_layout" {
                                rs::request_virtual_mouse_reset();
                            }
                        }
                        _ => {}
                    }
                        });
                    }
                });
            }
        }
    }

}

/// Paints a single-line label clipped and ellipsized to `rect`'s width so it
/// never bleeds across a column divider.
fn paint_clipped_label(
    ui: &egui::Ui,
    p: &egui::Painter,
    rect: Rect,
    text: &str,
    font: FontId,
    color: Color32,
) -> Rect {
    let max_w = rect.width().max(1.0);
    let mut job = egui::text::LayoutJob::single_section(
        text.to_string(),
        egui::TextFormat {
            font_id: font,
            color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    let size = galley.size();
    let pos = Pos2::new(rect.min.x, rect.center().y - size.y * 0.5);
    let clip = rect.intersect(p.clip_rect());
    p.with_clip_rect(clip).galley(pos, galley, color);
    Rect::from_min_size(pos, size)
}

/// A grid category header: the caret and the spaced bold name.
fn paint_category(ui: &egui::Ui, r: Rect, cat: &str, open: bool) {
    let t = crate::studio_ui::theme::current();
    let p = ui.painter();
    let tri = Rect::from_center_size(Pos2::new(r.min.x + 9.0, r.center().y), Vec2::splat(12.0));
    rustudio_engine::ti::paint(p, tri, if open { "caret-down-filled" } else { "caret-right-filled" }, t.text_muted);
    let mut job = egui::text::LayoutJob::default();
    job.append(
        cat,
        0.0,
        egui::TextFormat {
            font_id: FontId::new(FONT, egui::FontFamily::Name("bold".into())),
            color: t.text,
            extra_letter_spacing: 1.5,
            ..Default::default()
        },
    );
    let g = ui.fonts_mut(|f| f.layout_job(job));
    p.galley(Pos2::new(r.min.x + 22.0, r.center().y - g.size().y / 2.0), g, t.text);
}

// ------------------------------------------------------------------ Luau (settings())

/// Reads settings().<item>.<member> for a row in the store: None for
/// members the dialog doesn't have (the generic path answers those).
pub fn lua_get(lua: &mlua::Lua, class: &str, key: &str) -> mlua::Result<Option<mlua::Value>> {
    use mlua::Value;
    let Some(i) = index(class, key) else { return Ok(None) };
    let d = &DEFS[i];
    let v = store().read().unwrap().vals[i].clone();
    let rt_err = |m: String| mlua::Error::RuntimeError(m);
    Ok(Some(match (d.kind, v) {
        (Kind::ReadOnly, _) => match key {
            "RobloxVersion" => Value::String(lua.create_string(version())?),
            k => Value::Integer(live(k).unwrap_or(0).clamp(mlua::Integer::MIN as i64, mlua::Integer::MAX as i64) as mlua::Integer),
        },
        // Qt types have no Luau form (Studio: "Unable to get property Font, type QFont").
        (Kind::Font, _) => return Err(rt_err(format!("Unable to get property {key}, type QFont"))),
        (Kind::Dir, _) => return Err(rt_err(format!("Unable to get property {key}, type QDir"))),
        (Kind::Bool, Val::Bool(b)) => Value::Boolean(b),
        (Kind::Int, Val::Num(n)) => Value::Integer((n.round() as i64).clamp(mlua::Integer::MIN as i64, mlua::Integer::MAX as i64) as mlua::Integer),
        (Kind::Float, Val::Num(n)) => Value::Number(n),
        // Theme is a StudioTheme object and DisplayLanguage a string in
        // Studio; rustudio has neither object, so they're left unanswered.
        (Kind::Enum(en, _), Val::Enum(_)) if en == "StudioTheme" || en == "Language" => return Ok(None),
        (Kind::Enum(en, _), Val::Enum(e)) => match rustudio_engine::ltypes::LEnumItem::from_value(en, e) {
            Some(item) => rustudio_engine::ltypes::enum_value(lua, item)?,
            None => return Ok(None),
        },
        (Kind::Color, Val::Color(c)) => Value::UserData(lua.create_userdata(rustudio_engine::ltypes::LColor3(c))?),
        (Kind::Str, Val::Str(s)) => Value::String(lua.create_string(s)?),
        _ => return Ok(None),
    }))
}

/// settings().<item>.<member> = value: Ok(Some(changed)) when the store took
/// it (changed: the stored value differs), None for a member without a row.
pub fn lua_set(class: &str, key: &str, value: &mlua::Value) -> mlua::Result<Option<bool>> {
    use mlua::Value;
    let Some(i) = index(class, key) else { return Ok(None) };
    let d = &DEFS[i];
    let bad = |want: &str| {
        mlua::Error::RuntimeError(format!("Unable to assign property {key}. {want} expected, got {}", value.type_name()))
    };
    let num = |v: &Value| -> Option<f64> {
        match v {
            Value::Integer(n) => Some(*n as f64),
            Value::Number(n) => Some(*n),
            // Studio converts a string; one that isn't a number reads as 0.
            Value::String(s) => Some(s.to_str().ok()?.trim().parse::<f64>().unwrap_or(0.0)),
            _ => None,
        }
    };
    let nv = match d.kind {
        Kind::ReadOnly => {
            return Err(mlua::Error::RuntimeError(format!("Unable to assign property {key}. Property is read only")));
        }
        Kind::Font | Kind::Dir => return Ok(None),
        // Studio takes any value for a bool setting (truthiness) and reads
        // anything that isn't a number or a numeric string as 0 for a number
        // one (api-walk: write-table ok's bool rule).
        Kind::Bool => Val::Bool(!matches!(value, Value::Nil | Value::Boolean(false))),
        Kind::Int => Val::Num(num(value).unwrap_or(0.0).trunc()),
        Kind::Float => Val::Num(num(value).unwrap_or(0.0)),
        Kind::Str => match value {
            Value::String(s) => Val::Str(s.to_str()?.to_string()),
            Value::Integer(_) | Value::Number(_) => Val::Str(num(value).map(|n| n.to_string()).unwrap_or_default()),
            _ => return Err(bad("string")),
        },
        Kind::Enum(en, items) => {
            if en == "StudioTheme" || en == "Language" {
                return Ok(None);
            }
            let e = enum_from_lua(value, en, items).ok_or_else(|| match value {
                Value::UserData(_) | Value::Integer(_) | Value::Number(_) | Value::String(_) => bad(&format!("Enum.{en}")),
                _ => bad("EnumItem, number, or string"),
            })?;
            if !items.iter().any(|x| x.1 == e) {
                return Err(bad(&format!("Enum.{en}")));
            }
            Val::Enum(e)
        }
        Kind::Color => match value {
            Value::UserData(u) if u.borrow::<rustudio_engine::ltypes::LColor3>().is_ok() => Val::Color(u.borrow::<rustudio_engine::ltypes::LColor3>()?.0),
            _ => return Err(bad("Color3")),
        },
    };
    let changed = set(class, key, nv);
    Ok(Some(changed))
}

/// The store as the engine sees it (crates/rustudio-engine/src/domains/settings_host.rs): the hook
/// `init` installs, for the settings() items the `services` domain answers
/// and the runtime's ScriptTimeoutLength. One for the process.
struct Host;

static HOST: Host = Host;

impl rustudio_engine::runtime::domains::settings_host::StudioSettingsHost for Host {
    fn lua_get(&self, lua: &mlua::Lua, class: &str, key: &str) -> mlua::Result<Option<mlua::Value>> {
        lua_get(lua, class, key)
    }

    fn lua_set(&self, class: &str, key: &str, value: &mlua::Value) -> mlua::Result<Option<bool>> {
        lua_set(class, key, value)
    }

    fn num(&self, class: &str, prop: &str, or: f64) -> f64 {
        num(class, prop, or)
    }
}

/// An EnumItem of `en`, its number, or an item's name.
fn enum_from_lua(v: &mlua::Value, en: &str, items: &[(&str, u32, &str)]) -> Option<u32> {
    match v {
        mlua::Value::UserData(u) => {
            let e = u.borrow::<rustudio_engine::ltypes::LEnumItem>().ok()?;
            (e.enum_type == en).then_some(e.value)
        }
        mlua::Value::Integer(n) => u32::try_from(*n).ok(),
        mlua::Value::Number(n) if n.fract() == 0.0 && *n >= 0.0 => Some(*n as u32),
        mlua::Value::String(s) => {
            let s = s.to_str().ok()?;
            items.iter().find(|x| x.0 == &*s).map(|x| x.1)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn has_effect_names_exist() {
        for (c, p) in super::HAS_EFFECT {
            assert!(super::index(c, p).is_some(), "{c}.{p}");
        }
    }

    use super::*;

    #[test]
    fn schema_is_consistent() {
        // One row per member; every page listed; the dialog's counts.
        let mut seen = std::collections::HashSet::new();
        for d in DEFS {
            assert!(seen.insert((d.class, d.prop)), "{}.{} twice", d.class, d.prop);
            assert!(PAGES.contains(&d.page), "{}", d.page);
            assert!(rustudio_engine::runtime::domains::settings_host::is_item_class(d.class), "{}", d.class);
        }
        let count = |p: &str| DEFS.iter().filter(|d| d.page == p).count();
        assert_eq!(count("Selection"), 25);
        assert_eq!(count("Diagnostics"), 8);
        assert_eq!(count("Network"), 13);
        assert_eq!(count("Rendering"), 11);
        // Studio's defaults as Vinegar answered them.
        assert_eq!(DEFS[index("Studio", "Camera Speed").unwrap()].default_val(), Val::Num(1.5));
        assert_eq!(shown(&DEFS[index("Studio", "Select Color").unwrap()], &DEFS[index("Studio", "Select Color").unwrap()].default_val()), "[25, 153, 255]");
        assert_eq!(shown(&DEFS[index("Studio", "Hover Over Color").unwrap()], &DEFS[index("Studio", "Hover Over Color").unwrap()].default_val()), "[178, 229, 255]");
        let d = &DEFS[index("Studio", "Output Font").unwrap()];
        assert_eq!(shown(d, &d.default_val()), "Fira Mono : 10pt, Normal");
        let d = &DEFS[index("RenderSettings", "EditQualityLevel").unwrap()];
        assert_eq!(shown(d, &d.default_val()), "Level 01");
        let d = &DEFS[index("PhysicsSettings", "PhysicsEnvironmentalThrottle").unwrap()];
        assert_eq!(shown(d, &d.default_val()), "Default Auto");
        let d = &DEFS[index("Studio", "Line Thickness").unwrap()];
        assert_eq!(shown(d, &d.default_val()), "0.04");
    }

    #[test]
    fn json_round_trip() {
        for d in DEFS {
            if matches!(d.kind, Kind::ReadOnly) {
                continue;
            }
            let v = d.default_val();
            assert_eq!(from_json(d, &to_json(d, &v)).as_ref(), Some(&v), "{}", d.label);
        }
    }

    #[test]
    fn explicit_allow_sleep_false_keeps_dynamic_body_awake() {
        use rustudio_core::doc::Document;
        use rustudio_physics::physics::Physics;

        // The overrides are process-global. Run each case in a fresh store.
        if let Ok(expected) = std::env::var("RUSTUDIO_TEST_EXPECT_AWAKE") {
            crate::studio_hooks::install();
            let mut doc = Document::new_place();
            let ws = doc.workspace().unwrap();
            doc.set_prop_live(ws, rbx_dom_weak::ustr("Gravity"), rbx_dom_weak::types::Variant::Float32(0.0));
            doc.dom.insert(ws, rbx_dom_weak::InstanceBuilder::new("Part")
                .with_property("Anchored", false)
                .with_property("CFrame", rbx_dom_weak::types::CFrame::new(
                    rbx_dom_weak::types::Vector3::new(0.0, 20.0, 0.0),
                    rbx_dom_weak::types::Matrix3::identity(),
                )));
            let mut physics = Physics::new(&mut doc);
            assert_eq!(physics.awake(), 1);
            for _ in 0..720 {
                physics.step(&mut doc, 1.0 / 240.0);
            }
            assert_eq!(physics.awake(), expected.parse::<usize>().unwrap());
            return;
        }

        let path = std::env::temp_dir().join(format!("rustudio-sleep-{}.json", std::process::id()));
        for (allow_sleep, awake) in [(false, "1"), (true, "0")] {
            std::fs::write(&path, format!(r#"{{"PhysicsSettings.AllowSleep":{allow_sleep}}}"#)).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "studio_settings::tests::explicit_allow_sleep_false_keeps_dynamic_body_awake"])
                .env("RUSTUDIO_STUDIO_SETTINGS", &path)
                .env("RUSTUDIO_SOLVER", "rapier")
                .env("RUSTUDIO_TEST_EXPECT_AWAKE", awake)
                .output().unwrap();
            let _ = std::fs::remove_file(&path);
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        }
    }

    /// settings() as Studio has it (Vinegar 0.747, checks/studio-settings/
    /// inventory.md): Instances, PluginSecurity members readable from the
    /// command bar, RobloxScript ones refused, writes reaching the store and
    /// firing Changed, read-only and QFont members refused, game scripts
    /// kept out of settings() altogether.
    #[test]
    fn luau_settings_reads_and_writes_the_store() {
        use rustudio_engine::runtime::security::{with_main_identity, COMMAND, GAME};
        let rt = crate::studio_hooks::new_runtime().unwrap();
        let mut w = rustudio_engine::runtime::World::new(rustudio_core::doc::Document::new_place(), rustudio_engine::runtime::RunMode::Run);
        w.side = rustudio_engine::runtime::Side::Server;
        rt.enter(w);
        rt.bind_globals().unwrap();
        let run = |id: u8, code: &str| -> String {
            with_main_identity(&rt.lua, id, || rt.lua.load(code).set_name("=harness").eval::<String>())
                .unwrap_or_else(|e| format!("ERR {e}"))
        };
        let out = run(
            COMMAND,
            r#"local s = settings()
            local kids = {}
            for _, c in s:GetChildren() do table.insert(kids, c.ClassName .. "=" .. c.Name) end
            return table.concat({s.Name, s.ClassName, s.Studio.ClassName, s:GetService("PhysicsSettings").Name,
                table.concat(kids, ","), tostring(s.Studio["Camera Speed"]), tostring(s.Studio["Select Color"]),
                tostring(s.Rendering.EditQualityLevel), tostring(s.Physics.AllowSleep),
                select(2, pcall(function() return s.Studio["Camera Pan Speed"] end)),
                select(2, pcall(function() return s.Studio.Font end)),
                select(2, pcall(function() s.Diagnostics.InstanceCount = 3 end))}, " | ")"#,
        );
        let parts: Vec<&str> = out.split(" | ").collect();
        assert_eq!(parts.len(), 12, "{out}");
        assert_eq!(&parts[..4], ["Global Settings", "GlobalSettings", "Studio", "Physics"], "{out}");
        assert_eq!(
            parts[4],
            "GameSettings=Game Options,LuaSettings=Lua,DebugSettings=Diagnostics,PhysicsSettings=Physics,\
             Studio=Studio,NetworkSettings=Network,RenderSettings=Rendering,TaskScheduler=Task Scheduler"
        );
        assert_eq!(parts[5], "1.5", "{out}");
        assert!(parts[6].starts_with("0.1, 0.6"), "{out}");
        assert_eq!(parts[7], "Enum.QualityLevel.Level01", "{out}");
        assert_eq!(parts[8], "true", "{out}");
        assert!(parts[9].contains("lacking capability RobloxScript"), "{out}");
        assert!(parts[10].contains("Unable to get property Font, type QFont"), "{out}");
        assert!(parts[11].contains("read only"), "{out}");

        // Writes reach the store (rows nothing else in the tests reads) and
        // fire Changed; the store's value comes back.
        let out = run(
            COMMAND,
            r#"local st = settings().Studio
            SEEN = {}
            st.Changed:Connect(function(p) table.insert(SEEN, p) end)
            st["Tab Width"] = 2
            st["Show Whitespace"] = true
            st["Whitespace Color"] = Color3.fromRGB(255, 0, 0)
            st["Auto Indent Rule"] = Enum.AutoIndentRule.Relative
            local bad = select(2, pcall(function() st["Auto Indent Rule"] = Enum.QualityLevel.Level01 end))
            return table.concat({st["Tab Width"], tostring(st["Show Whitespace"]), tostring(st["Whitespace Color"]),
                tostring(st["Auto Indent Rule"]), tostring(bad)}, " | ")"#,
        );
        assert_eq!(get("Studio", "Tab Width"), Some(Val::Num(2.0)), "{out}");
        assert_eq!(get("Studio", "Show Whitespace"), Some(Val::Bool(true)), "{out}");
        assert_eq!(get("Studio", "Whitespace Color"), Some(Val::Color([1.0, 0.0, 0.0])), "{out}");
        assert_eq!(get("Studio", "Auto Indent Rule"), Some(Val::Enum(2)), "{out}");
        assert!(out.starts_with("2 | true | 1, 0, 0 | Enum.AutoIndentRule.Relative | "), "{out}");
        for _ in 0..3 {
            rt.step(1.0 / 60.0);
        }
        let seen = run(COMMAND, "return table.concat(SEEN, \",\")");
        assert_eq!(seen, "Tab Width,Show Whitespace,Whitespace Color,Auto Indent Rule");
        for (p, d) in [("Tab Width", Val::Num(4.0)), ("Show Whitespace", Val::Bool(false)), ("Auto Indent Rule", Val::Enum(1))] {
            set("Studio", p, d);
        }
        let i = index("Studio", "Whitespace Color").unwrap();
        set("Studio", "Whitespace Color", DEFS[i].default_val());

        // Game scripts can't reach settings() at all.
        let out = run(GAME, "return tostring(select(2, pcall(settings)))");
        assert!(out.contains("lacking capability Plugin"), "{out}");
    }

    #[test]
    fn parses_typed_values() {
        let d = &DEFS[index("Studio", "Select Color").unwrap()];
        assert_eq!(parse(d, "[255, 0, 51]"), Some(Val::Color([1.0, 0.0, 0.2])));
        assert_eq!(parse(d, "nope"), None);
        let d = &DEFS[index("Studio", "Font").unwrap()];
        assert_eq!(parse(d, "Fira Mono : 14pt, Normal"), Some(Val::Font("Fira Mono".into(), 14.0)));
        let d = &DEFS[index("Studio", "Tab Width").unwrap()];
        assert_eq!(parse(d, " 2 "), Some(Val::Num(2.0)));
    }

    #[test]
    fn script_color_preset_and_custom_transition() {
        // Apply Light preset (1)
        set("Studio", "Script Editor Color Preset", Val::Enum(1));
        let light_bg = script_colors().background;
        assert!(light_bg.r() > 230 && light_bg.g() > 230 && light_bg.b() > 230);

        // Manually editing a color switches preset back to Custom (3)
        set("Studio", "Background Color", Val::Color([0.1, 0.1, 0.1]));
        assert_eq!(get("Studio", "Script Editor Color Preset"), Some(Val::Enum(3)));

        // Restore defaults
        reset_all();
    }

    #[test]
    fn newly_wired_settings_sync_to_rustudio_settings() {
        set("Studio", "Show Diagnostics Bar", Val::Bool(true));
        assert!(rustudio_core::rustudio_settings::perf_overlay_enabled());
        set("Studio", "Show Diagnostics Bar", Val::Bool(false));
        assert!(!rustudio_core::rustudio_settings::perf_overlay_enabled());

        set("RenderSettings", "GraphicsMode", Val::Enum(6)); // Vulkan
        assert_eq!(rustudio_core::rustudio_settings::graphics_api_choice(), "vulkan");
        set("RenderSettings", "GraphicsMode", Val::Enum(1)); // Automatic
        assert_eq!(rustudio_core::rustudio_settings::graphics_api_choice(), "auto");

        set("Studio", "Auto-Recovery Interval (Minutes)", Val::Num(2.0));
        assert_eq!(rustudio_core::rustudio_settings::autosave_interval_secs(), 120);
        rustudio_core::rustudio_settings::set_autosave_interval_secs(
            rustudio_core::rustudio_settings::AUTOSAVE_INTERVAL_DEFAULT_SECS,
        );
        reset_all();
    }

    #[test]
    fn every_rustudio_opt_maps_to_a_subpage() {
        let valid = [
            RUSTUDIO_PERF_PAGE,
            RUSTUDIO_CONTROLS_PAGE,
            RUSTUDIO_PLUGINS_PAGE,
            RUSTUDIO_GENERAL_PAGE,
        ];
        for o in rustudio_core::rustudio_settings::OPTS {
            let p = rustudio_subpage_for_opt(o);
            assert!(valid.contains(&p), "option {} mapped to unexpected page {}", o.key, p);
        }
    }

    #[test]
    fn collapse_expand_and_click_option_works_cleanly() {
        fn step(ctx: &egui::Context, dlg: &mut Dialog, time: &mut f64, events: Vec<egui::Event>) {
            let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(960.0, 640.0));
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(*time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                dlg.ui(ui.ctx());
            });
            out.textures_delta.clear();
            *time += 1.0 / 60.0;
        }
        fn click(ctx: &egui::Context, dlg: &mut Dialog, time: &mut f64, pos: Pos2) {
            step(ctx, dlg, time, vec![egui::Event::PointerMoved(pos)]);
            step(
                ctx,
                dlg,
                time,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
            step(
                ctx,
                dlg,
                time,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
            step(ctx, dlg, time, vec![]);
        }

        let ctx = egui::Context::default();
        let mut defs = rustudio_engine::ti::bundled_fonts();
        let prop = defs.families[&egui::FontFamily::Proportional].clone();
        defs.families
            .entry(egui::FontFamily::Name("bold".into()))
            .or_default()
            .extend(prop);
        ctx.set_fonts(defs);

        let mut time = 0.0_f64;

        // 1. Studio grid (Physics -> AllowSleep): collapse -> expand -> click option
        let allow_sleep_idx = index("PhysicsSettings", "AllowSleep").unwrap();
        let physics_cat = DEFS[allow_sleep_idx].cat;
        let orig_allow_sleep = match get("PhysicsSettings", "AllowSleep") {
            Some(Val::Bool(b)) => b,
            other => panic!("unexpected AllowSleep value: {other:?}"),
        };

        let mut dlg = Dialog::default();
        dlg.open_at("Physics", true);
        step(&ctx, &mut dlg, &mut time, vec![]);
        step(&ctx, &mut dlg, &mut time, vec![]);

        let val_rect = dlg
            .hit(Hit::Value(allow_sleep_idx))
            .expect("AllowSleep row should be visible before collapse");
        let cat_pos = Pos2::new(val_rect.center().x, val_rect.min.y - ROW_H * 0.5);

        // Collapse category
        click(&ctx, &mut dlg, &mut time, cat_pos);
        assert!(
            dlg.collapsed.contains(&(dlg.page, physics_cat)),
            "Physics category should be collapsed after clicking its header"
        );
        assert!(
            dlg.hit(Hit::Value(allow_sleep_idx)).is_none(),
            "AllowSleep row should be hidden while its category is collapsed"
        );

        // Expand category
        click(&ctx, &mut dlg, &mut time, cat_pos);
        assert!(
            !dlg.collapsed.contains(&(dlg.page, physics_cat)),
            "Physics category should be expanded after clicking its header again"
        );
        let val_rect_after = dlg
            .hit(Hit::Value(allow_sleep_idx))
            .expect("AllowSleep row should reappear after expanding its category");

        // Click option after collapse -> expand
        click(&ctx, &mut dlg, &mut time, val_rect_after.center());
        assert_eq!(
            get("PhysicsSettings", "AllowSleep"),
            Some(Val::Bool(!orig_allow_sleep)),
            "clicking AllowSleep after collapse -> expand should toggle its value"
        );
        set("PhysicsSettings", "AllowSleep", Val::Bool(orig_allow_sleep));

        // 2. Rustudio grid (Performance -> Graphics quality): collapse -> expand -> open dropdown popup
        dlg.open_at("Performance", true);
        step(&ctx, &mut dlg, &mut time, vec![]);
        step(&ctx, &mut dlg, &mut time, vec![]);

        let opts = rustudio_core::rustudio_settings::OPTS;
        let quality_idx = opts
            .iter()
            .position(|o| o.key == "quality")
            .expect("quality option should exist");
        let first_perf_rect = dlg
            .hits
            .iter()
            .find_map(|(h, r)| match h {
                Hit::Opt(i) if opts[*i].cat == "Performance" => Some(*r),
                _ => None,
            })
            .expect("Performance options should be visible before collapse");
        let perf_cat_pos = Pos2::new(first_perf_rect.center().x, first_perf_rect.min.y - ROW_H * 0.5);

        click(&ctx, &mut dlg, &mut time, perf_cat_pos);
        assert!(
            dlg.collapsed.contains(&(RUSTUDIO_PERF_PAGE, "Performance")),
            "Performance category should be collapsed after clicking its header"
        );
        assert!(
            dlg.hit(Hit::Opt(quality_idx)).is_none(),
            "Graphics quality row should be hidden while Performance is collapsed"
        );

        click(&ctx, &mut dlg, &mut time, perf_cat_pos);
        assert!(
            !dlg.collapsed.contains(&(RUSTUDIO_PERF_PAGE, "Performance")),
            "Performance category should be expanded after clicking its header again"
        );
        let quality_rect = dlg
            .hit(Hit::Opt(quality_idx))
            .expect("Graphics quality row should reappear after expanding Performance");

        if rustudio_core::rustudio_settings::overridden_by(&opts[quality_idx]).is_none()
            && rustudio_core::rustudio_settings::inactive(&opts[quality_idx]).is_none()
        {
            click(&ctx, &mut dlg, &mut time, quality_rect.center());
            assert!(
                egui::Popup::is_id_open(&ctx, egui::Id::new(("rustudio_option_choice", quality_idx))),
                "Graphics quality dropdown popup should open cleanly after collapse -> expand"
            );
            egui::Popup::close_all(&ctx);
        }
    }
}
