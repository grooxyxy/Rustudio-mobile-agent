//! The Properties panel, drawn like Studio's (checks/ui/studio/props-*.png):
//! a filter field, then category bands (25 px, (32, 34, 39), bold name and
//! a ▼ / ▶ to fold) over two-column rows (21 px with a 1-px (32, 34, 39)
//! separator; names indented 25 px; the divider at 48 % of the width).
//! Text (188, 190, 200), read-only rows (73, 77, 90). Values as Studio shows
//! them: check boxes, colour swatches with "[r, g, b]" (and the BrickColor
//! name when the colour is one), enum and BrickColor drop-downs, vectors as
//! "x, y, z" that unfold into X / Y / Z, CFrames as Position / Orientation.
//! Which rows, in which category and order: src/props_layout.rs.

use std::collections::{HashMap, HashSet};

use egui::{Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use glam::Vec3;
use rbx_dom_weak::types::{
    Attributes, Axes, BinaryString, BrickColor, CFrame, Color3, Color3uint8, ColorSequence,
    ColorSequenceKeypoint, CustomPhysicalProperties, Enum, Faces, Font, FontStyle, FontWeight,
    Matrix3, NumberRange, NumberSequence, NumberSequenceKeypoint, PhysicalProperties,
    Ray as RbxRay, Rect as RbxRect, Ref, Region3int16, Tags, UDim, UDim2, Variant, Vector2,
    Vector2int16, Vector3, Vector3int16,
};
use rbx_dom_weak::ustr;

use crate::app::Editor;
use rustudio_core::doc;
use rustudio_core::math::Xform;
use crate::props_layout::{Category, Frame, Row};

pub(crate) const ROW_H: f32 = 21.0;
pub(crate) const CAT_H: f32 = 25.0;
pub(crate) const INDENT: f32 = 25.0;
pub(crate) const DIVIDER: f32 = 0.42;

/// Computes the responsive name/label column width proportional to `avail_w`,
/// keeping property values visible even when the Properties panel is narrowed.
pub(crate) fn label_col_width(avail_w: f32) -> f32 {
    if !avail_w.is_finite() || avail_w <= 0.0 {
        return 72.0;
    }
    let max_for_value = (avail_w - 64.0).max(avail_w * 0.45);
    (avail_w * DIVIDER).clamp(72.0, 170.0).min(max_for_value).round()
}
#[allow(dead_code)]
pub const TEXT: Color32 = Color32::from_rgb(188, 190, 200);
#[allow(dead_code)]
pub const READ_ONLY: Color32 = Color32::from_rgb(108, 113, 128);
#[allow(dead_code)]
pub const BAND: Color32 = Color32::from_rgb(32, 34, 39);
const MIXED_LABEL: &str = "<mixed>";

fn current_pal() -> crate::studio_ui::theme::ThemePalette {
    crate::studio_ui::theme::current()
}
pub(crate) const FONT: f32 = 12.5;

#[derive(Default)]
pub struct PropertiesState {
    pub filter: String,
    /// Folded categories (Surface starts folded, as in Studio).
    folded: HashSet<String>,
    unfolded: HashSet<String>,
    /// Unfolded vector rows ("Size", "CFrame.Position"…).
    open_rows: HashSet<String>,
    /// The cell being typed into: (row key, text).
    editing: Option<(String, String)>,
    /// Deferred edit activation when an upper row is clicked while a lower row is being edited.
    pending_edit: Option<(String, String)>,
    /// Forces the currently active text cell to commit before switching to `pending_edit`.
    commit_active_edit: bool,
    /// Tracks whether the active `editing` cell rendered during the current frame.
    active_edit_rendered_this_frame: bool,
    /// The word a double-click selected, held until the button is released
    /// (egui would otherwise select on release and flash a caret on press).
    /// Quick presses counted toward double/triple click: frame, count, time, place.
    press_frame: u64,
    press_count: u8,
    press_time: f64,
    press_pos: Option<Pos2>,
    /// A drag selecting text: (click count, anchor start, anchor end).
    drag: Option<(u8, usize, usize)>,
    /// The edit box as last laid out: (row key, galley, text origin, rect).
    edit_layout: Option<(String, std::sync::Arc<egui::Galley>, Pos2, Rect)>,
    cache: HashMap<(String, bool), std::rc::Rc<Vec<Category>>>,
    /// Row labels drawn last frame, in order (the self-test reads them).
    pub drawn: Vec<String>,
    /// Studio's BrickColor palette popup, when open.
    pub brick_popup: Option<crate::color_editors::BrickPopup>,
    /// The ribbon Color button's BrickColor popup (crate::ribbon_quick).
    pub ribbon_brick: Option<crate::color_editors::BrickPopup>,
    /// Studio's Select Color dialog, when open.
    pub color_dialog: Option<crate::color_editors::ColorDialog>,
    /// When `Some`, `color_dialog` edits this Attribute key instead of an instance property.
    pub color_dialog_attr: Option<String>,
    /// When `Some`, `brick_popup` edits this Attribute key instead of an instance property.
    pub brick_popup_attr: Option<String>,
    /// Studio's ColorSequence gradient editor dialog, when open.
    pub color_seq_dialog: Option<crate::sequence_editors::ColorSequenceDialog>,
    /// Studio's NumberSequence curve editor dialog, when open.
    pub number_seq_dialog: Option<crate::sequence_editors::NumberSequenceDialog>,
    /// The dialog's 16 custom colours (kept for the session, as Qt does).
    pub custom_colors: [Option<[u8; 3]>; 16],
    /// A slider being dragged: the property and the values before.
    pub slider_drag: Option<SliderDrag>,
    /// The ranged row last clicked: its editor stays shown (Studio shows it
    /// on the selected row; rustudio also on hover).
    pub active_row: Option<String>,
    active_for: Vec<Ref>,
    /// Each drawn row's rect, by property name (the self-test reads them).
    pub row_rects: HashMap<String, Rect>,
    /// Inline "Add Attribute" editor state when the Attributes `+` button is active.
    adding_attr: Option<AddingAttr>,
    /// Searchable modal picker for `Variant::Ref` properties (including `Parent`).
    pub(crate) ref_picker: Option<RefPicker>,
    /// Instances whose target property was originally unset when opening a modal editor.
    color_dialog_was_unset: HashSet<Ref>,
    color_seq_was_unset: HashSet<Ref>,
    number_seq_was_unset: HashSet<Ref>,
}

pub(crate) struct RefPicker {
    prop: String,
    expected_class: Option<String>,
    search: String,
    focus_search: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttrKind {
    String,
    Number,
    Boolean,
    Vector2,
    Vector3,
    UDim,
    UDim2,
    Color3,
    BrickColor,
    ColorSequence,
    NumberSequence,
    NumberRange,
    Rect,
    Font,
    CFrame,
}

impl AttrKind {
    const ALL: [AttrKind; 15] = [
        AttrKind::String,
        AttrKind::Number,
        AttrKind::Boolean,
        AttrKind::Vector2,
        AttrKind::Vector3,
        AttrKind::UDim,
        AttrKind::UDim2,
        AttrKind::Color3,
        AttrKind::BrickColor,
        AttrKind::ColorSequence,
        AttrKind::NumberSequence,
        AttrKind::NumberRange,
        AttrKind::Rect,
        AttrKind::Font,
        AttrKind::CFrame,
    ];

    fn label(self) -> &'static str {
        match self {
            AttrKind::String => "String",
            AttrKind::Number => "Number",
            AttrKind::Boolean => "Boolean",
            AttrKind::Vector2 => "Vector2",
            AttrKind::Vector3 => "Vector3",
            AttrKind::UDim => "UDim",
            AttrKind::UDim2 => "UDim2",
            AttrKind::Color3 => "Color3",
            AttrKind::BrickColor => "BrickColor",
            AttrKind::ColorSequence => "ColorSequence",
            AttrKind::NumberSequence => "NumberSequence",
            AttrKind::NumberRange => "NumberRange",
            AttrKind::Rect => "Rect",
            AttrKind::Font => "Font",
            AttrKind::CFrame => "CFrame",
        }
    }

    fn default_variant(self) -> Variant {
        match self {
            AttrKind::String => Variant::String(String::new()),
            AttrKind::Number => Variant::Float64(0.0),
            AttrKind::Boolean => Variant::Bool(false),
            AttrKind::Vector2 => Variant::Vector2(Vector2::new(0.0, 0.0)),
            AttrKind::Vector3 => Variant::Vector3(Vector3::new(0.0, 0.0, 0.0)),
            AttrKind::UDim => Variant::UDim(UDim::new(0.0, 0)),
            AttrKind::UDim2 => Variant::UDim2(UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0))),
            AttrKind::Color3 => Variant::Color3(Color3::new(1.0, 1.0, 1.0)),
            AttrKind::BrickColor => Variant::BrickColor(BrickColor::MediumStoneGrey),
            AttrKind::ColorSequence => Variant::ColorSequence(ColorSequence {
                keypoints: vec![
                    ColorSequenceKeypoint::new(0.0, Color3::new(1.0, 1.0, 1.0)),
                    ColorSequenceKeypoint::new(1.0, Color3::new(1.0, 1.0, 1.0)),
                ],
            }),
            AttrKind::NumberSequence => Variant::NumberSequence(NumberSequence {
                keypoints: vec![
                    NumberSequenceKeypoint::new(0.0, 0.0, 0.0),
                    NumberSequenceKeypoint::new(1.0, 0.0, 0.0),
                ],
            }),
            AttrKind::NumberRange => Variant::NumberRange(NumberRange::new(0.0, 0.0)),
            AttrKind::Rect => Variant::Rect(RbxRect::new(Vector2::new(0.0, 0.0), Vector2::new(0.0, 0.0))),
            AttrKind::Font => Variant::Font(Font::new(
                "rbxasset://fonts/families/SourceSansPro.json",
                FontWeight::Regular,
                FontStyle::Normal,
            )),
            AttrKind::CFrame => Variant::CFrame(CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity())),
        }
    }
}

struct AddingAttr {
    name: String,
    kind: AttrKind,
    focus_name: bool,
}

pub struct SliderDrag {
    pub prop: String,
    pub originals: Vec<(Ref, Option<Variant>)>,
}

fn f32_of(v: Option<Variant>) -> Option<f32> {
    match v? {
        Variant::Float32(f) => Some(f),
        Variant::Float64(f) => Some(f as f32),
        Variant::Int32(i) => Some(i as f32),
        Variant::Int64(i) => Some(i as f32),
        _ => None,
    }
}

fn clamp_part_size(v: Vec3) -> Vec3 {
    Vec3::new(
        if v.x.is_finite() { v.x.clamp(0.001, 2048.0) } else { 0.001 },
        if v.y.is_finite() { v.y.clamp(0.001, 2048.0) } else { 0.001 },
        if v.z.is_finite() { v.z.clamp(0.001, 2048.0) } else { 0.001 },
    )
}

/// A number property's value as f64.
fn number_of(v: &Variant) -> Option<f64> {
    match v {
        Variant::Float32(f) => Some(*f as f64),
        Variant::Float64(f) => Some(*f),
        Variant::Int32(i) => Some(*i as f64),
        Variant::Int64(i) => Some(*i as f64),
        _ => None,
    }
}

/// `x` in the same number type as `like`.
fn number_like(like: &Variant, x: f64) -> Variant {
    match like {
        Variant::Float64(_) => Variant::Float64(x),
        Variant::Int32(_) => Variant::Int32(x.round() as i32),
        Variant::Int64(_) => Variant::Int64(x.round() as i64),
        _ => Variant::Float32(x as f32),
    }
}

/// `rgb` in the same colour type as `like` (Color3uint8 for parts).
fn color_variant(like: &Variant, c: [u8; 3]) -> Variant {
    let c3 = Color3::new(c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0);
    match like {
        Variant::Color3(_) => Variant::Color3(c3),
        Variant::BrickColor(_) => Variant::BrickColor(nearest_brick(c)),
        Variant::ColorSequence(_) => Variant::ColorSequence(ColorSequence {
            keypoints: vec![
                ColorSequenceKeypoint::new(0.0, c3),
                ColorSequenceKeypoint::new(1.0, c3),
            ],
        }),
        _ => Variant::Color3uint8(Color3uint8::new(c[0], c[1], c[2])),
    }
}

pub(crate) fn has_prop(class: &str, name: &str) -> bool {
    doc::has_prop(class, name)
}

/// The filter field's id (Ctrl+Shift+P focuses it, as in Studio).
pub const PROPS_FILTER_ID: &str = "properties_filter";

/// The Properties panel's title: Studio's "Properties - Class "Name"".
pub fn panel_title(ed: &Editor) -> String {
    let sel = &ed.game.doc.selection;
    match sel.first().and_then(|r| ed.game.doc.dom.get_by_ref(*r)) {
        Some(i) if sel.len() > 1 => format!("Properties - {} \"{}\" (+{} more)", i.class, i.name, sel.len() - 1),
        Some(i) => format!("Properties - {} \"{}\"", i.class, i.name),
        None => "Properties".into(),
    }
}

/// Studio's number text: up to 3 decimals, no trailing zeros.
pub fn fmt_num(f: f64) -> String {
    let s = format!("{f:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.to_string() }
}

fn fmt_v3(v: Vec3) -> String {
    format!("{}, {}, {}", fmt_num(v.x as f64), fmt_num(v.y as f64), fmt_num(v.z as f64))
}

/// Parses `n` comma-separated numbers; a single number fills every
/// component (typing "0" into a Vector3 gives 0, 0, 0).
fn parse_nums(s: &str, n: usize) -> Option<Vec<f32>> {
    let p: Vec<f32> = s.split(',').map(|x| x.trim().trim_matches(['[', ']'])).filter(|x| !x.is_empty()).map(|x| x.parse().ok()).collect::<Option<_>>()?;
    match p.len() {
        1 => Some(vec![p[0]; n]),
        l if l == n => Some(p),
        _ => None,
    }
}

/// The run of non-separator characters around char index `c` (a whole
/// number like "-2840.53" in "1, -2840.53, 3" or "{0.5, 0}, {0, 50}").
fn word_bounds(text: &str, c: usize) -> (usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    let sep = |ch: char| matches!(ch, ',' | '{' | '}' | '[' | ']' | '(' | ')') || ch.is_whitespace();
    let c = c.min(chars.len());
    let mut a = c;
    while a > 0 && !sep(chars[a - 1]) {
        a -= 1;
    }
    let mut b = c;
    while b < chars.len() && !sep(chars[b]) {
        b += 1;
    }
    (a, b)
}

/// Extracts all floating-point tokens from leniently formatted input
/// (stripping `{ } [ ] ( )` and splitting on commas or whitespace).
fn parse_lenient_nums(s: &str) -> Option<Vec<f32>> {
    let cleaned = s.replace(['{', '}', '[', ']', '(', ')'], " ");
    let mut out = Vec::new();
    for tok in cleaned.split(|c: char| c == ',' || c.is_whitespace()).filter(|t| !t.is_empty()) {
        out.push(tok.parse::<f32>().ok()?);
    }
    if out.is_empty() { None } else { Some(out) }
}

fn parse_udim(s: &str) -> Option<UDim> {
    let nums = parse_lenient_nums(s)?;
    match nums.len() {
        1 => Some(UDim::new(0.0, nums[0].round() as i32)),
        2 => Some(UDim::new(nums[0], nums[1].round() as i32)),
        _ => None,
    }
}

fn parse_udim2(s: &str) -> Option<UDim2> {
    let nums = parse_lenient_nums(s)?;
    match nums.len() {
        1 => {
            let o = nums[0].round() as i32;
            Some(UDim2::new(UDim::new(0.0, o), UDim::new(0.0, o)))
        }
        2 => Some(UDim2::new(UDim::new(nums[0], 0), UDim::new(nums[1], 0))),
        4 => Some(UDim2::new(
            UDim::new(nums[0], nums[1].round() as i32),
            UDim::new(nums[2], nums[3].round() as i32),
        )),
        _ => None,
    }
}

fn strip_rich_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

const FONT_FAMILIES: &[(&str, &str)] = &[
    ("BuilderSans", "Builder Sans"),
    ("SourceSansPro", "Source Sans Pro"),
    ("GothamSSm", "Montserrat"),
    ("LegacyArial", "Legacy"),
    ("Arimo", "Arial"),
    ("FredokaOne", "Fredoka One"),
    ("HighwayGothic", "Highway Gothic"),
    ("Nunito", "Nunito"),
    ("Oswald", "Oswald"),
    ("Roboto", "Roboto"),
    ("RobotoCondensed", "Roboto Condensed"),
    ("RobotoMono", "Roboto Mono"),
    ("Ubuntu", "Ubuntu"),
    ("Merriweather", "Merriweather"),
    ("Kalam", "Kalam"),
    ("Bangers", "Bangers"),
    ("ComicNeueAngular", "Cartoon"),
    ("Inconsolata", "Code"),
    ("Creepster", "Creepster"),
    ("LuckiestGuy", "Luckiest Guy"),
    ("PermanentMarker", "Permanent Marker"),
    ("PressStart2P", "Press Start 2P"),
    ("Sarpanch", "Sarpanch"),
    ("SpecialElite", "Special Elite"),
    ("TitilliumWeb", "Titillium Web"),
    ("Zekton", "Zekton"),
];

const FONT_WEIGHTS: &[(&str, FontWeight)] = &[
    ("Thin", FontWeight::Thin),
    ("ExtraLight", FontWeight::ExtraLight),
    ("Light", FontWeight::Light),
    ("Regular", FontWeight::Regular),
    ("Medium", FontWeight::Medium),
    ("SemiBold", FontWeight::SemiBold),
    ("Bold", FontWeight::Bold),
    ("ExtraBold", FontWeight::ExtraBold),
    ("Heavy", FontWeight::Heavy),
];

const FONT_STYLES: &[(&str, FontStyle)] = &[
    ("Normal", FontStyle::Normal),
    ("Italic", FontStyle::Italic),
];

fn font_weight_name(w: FontWeight) -> &'static str {
    FONT_WEIGHTS.iter().find(|(_, fw)| *fw == w).map(|(n, _)| *n).unwrap_or("Regular")
}

fn font_style_name(st: FontStyle) -> &'static str {
    FONT_STYLES.iter().find(|(_, fs)| *fs == st).map(|(n, _)| *n).unwrap_or("Normal")
}

fn fmt_faces(f: Faces) -> String {
    let names: Vec<&str> = [
        ("Right", Faces::RIGHT),
        ("Top", Faces::TOP),
        ("Back", Faces::BACK),
        ("Left", Faces::LEFT),
        ("Bottom", Faces::BOTTOM),
        ("Front", Faces::FRONT),
    ]
    .into_iter()
    .filter(|(_, bit)| f.contains(*bit))
    .map(|(n, _)| n)
    .collect();
    names.join(", ")
}

fn fmt_axes(a: Axes) -> String {
    let names: Vec<&str> = [("X", Axes::X), ("Y", Axes::Y), ("Z", Axes::Z)]
        .into_iter()
        .filter(|(_, bit)| a.contains(*bit))
        .map(|(n, _)| n)
        .collect();
    names.join(", ")
}

fn parse_v3(s: &str) -> Option<Vec3> {
    parse_nums(s, 3).map(|p| Vec3::new(p[0], p[1], p[2]))
}

/// The palette BrickColor closest to a colour.
pub(crate) fn nearest_brick(rgb: [u8; 3]) -> BrickColor {
    (1..=1032u16)
        .filter_map(BrickColor::from_number)
        .min_by_key(|b| {
            let c = rustudio_render::scene::brick_rgb(*b);
            (0..3).map(|i| (c[i] as i32 - rgb[i] as i32).pow(2)).sum::<i32>()
        })
        .unwrap_or(BrickColor::MediumStoneGrey)
}

/// The BrickColor whose colour this exactly is (Studio adds its name).
fn brick_name(rgb: [u8; 3]) -> Option<String> {
    static MAP: std::sync::OnceLock<std::collections::HashMap<[u8; 3], String>> =
        std::sync::OnceLock::new();
    let map = MAP.get_or_init(|| {
        let mut m = std::collections::HashMap::with_capacity(256);
        for n in 1..=1032u16 {
            if let Some(b) = BrickColor::from_number(n) {
                m.entry(rustudio_render::scene::brick_rgb(b))
                    .or_insert_with(|| b.to_string());
            }
        }
        m
    });
    map.get(&rgb).cloned()
}

fn mul(a: &Xform, b: &Xform) -> Xform {
    Xform { pos: a.pos + a.rot * b.pos, rot: a.rot * b.rot }
}

fn cf_of(v: Option<Variant>) -> Option<Xform> {
    match v? {
        Variant::CFrame(cf) => Some(Xform::from_cframe(&cf)),
        Variant::OptionalCFrame(Some(cf)) => Some(Xform::from_cframe(&cf)),
        _ => None,
    }
}

/// A value's text as Studio shows it (None: drawn by its own widget).
fn value_text(doc: &doc::Document, v: &Variant) -> String {
    match v {
        Variant::String(s) => s.lines().next().unwrap_or("").to_string(),
        Variant::Int32(i) => i.to_string(),
        Variant::Int64(i) => i.to_string(),
        Variant::Float32(f) => fmt_num(*f as f64),
        Variant::Float64(f) => fmt_num(*f),
        Variant::Vector3(v) => fmt_v3(rustudio_core::math::v3(*v)),
        Variant::Vector2(v) => format!("{}, {}", fmt_num(v.x as f64), fmt_num(v.y as f64)),
        Variant::Vector3int16(v) => format!("{}, {}, {}", v.x, v.y, v.z),
        Variant::Vector2int16(v) => format!("{}, {}", v.x, v.y),
        Variant::UDim(u) => format!("{}, {}", fmt_num(u.scale as f64), u.offset),
        Variant::UDim2(u) => format!(
            "{{{}, {}}}, {{{}, {}}}",
            fmt_num(u.x.scale as f64),
            u.x.offset,
            fmt_num(u.y.scale as f64),
            u.y.offset
        ),
        Variant::NumberRange(r) => format!("{} {}", fmt_num(r.min as f64), fmt_num(r.max as f64)),
        Variant::Rect(r) => format!(
            "{}, {}, {}, {}",
            fmt_num(r.min.x as f64),
            fmt_num(r.min.y as f64),
            fmt_num(r.max.x as f64),
            fmt_num(r.max.y as f64),
        ),
        Variant::NumberSequence(ns) => {
            if ns.keypoints.len() == 2
                && (ns.keypoints[0].value - ns.keypoints[1].value).abs() <= 1e-5
                && ns.keypoints[0].envelope.abs() <= 1e-5
                && ns.keypoints[1].envelope.abs() <= 1e-5
            {
                fmt_num(ns.keypoints[0].value as f64)
            } else {
                ns.keypoints
                    .iter()
                    .map(|k| {
                        if k.envelope.abs() > 1e-5 {
                            format!("{} {} {}", fmt_num(k.time as f64), fmt_num(k.value as f64), fmt_num(k.envelope as f64))
                        } else {
                            format!("{} {}", fmt_num(k.time as f64), fmt_num(k.value as f64))
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        }
        Variant::ColorSequence(cs) => {
            if cs.keypoints.len() == 2 && cs.keypoints[0].color == cs.keypoints[1].color {
                let c = cs.keypoints[0].color;
                format!(
                    "[{}, {}, {}]",
                    (c.r * 255.0).round() as u8,
                    (c.g * 255.0).round() as u8,
                    (c.b * 255.0).round() as u8
                )
            } else {
                cs.keypoints
                    .iter()
                    .map(|k| {
                        let c = k.color;
                        format!(
                            "{} [{}, {}, {}]",
                            fmt_num(k.time as f64),
                            (c.r * 255.0).round() as u8,
                            (c.g * 255.0).round() as u8,
                            (c.b * 255.0).round() as u8
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        }
        Variant::Ref(r) => doc.dom.get_by_ref(*r).map(|i| i.name.clone()).unwrap_or_default(),
        Variant::ContentId(c) => c.as_str().to_string(),
        Variant::Content(c) => c.as_uri().unwrap_or_default().to_string(),
        Variant::Font(f) => f.family.rsplit('/').next().unwrap_or("").trim_end_matches(".json").to_string(),
        Variant::Faces(f) => fmt_faces(*f),
        Variant::Axes(a) => fmt_axes(*a),
        Variant::UniqueId(u) => u.to_string(),
        Variant::PhysicalProperties(_) => String::new(),
        Variant::CFrame(cf) => fmt_v3(rustudio_core::math::v3(cf.position)),
        Variant::OptionalCFrame(Some(cf)) => fmt_v3(rustudio_core::math::v3(cf.position)),
        Variant::OptionalCFrame(None) => String::new(),
        Variant::Ray(r) => format!(
            "{{{}, {}, {}}}, {{{}, {}, {}}}",
            fmt_num(r.origin.x as f64),
            fmt_num(r.origin.y as f64),
            fmt_num(r.origin.z as f64),
            fmt_num(r.direction.x as f64),
            fmt_num(r.direction.y as f64),
            fmt_num(r.direction.z as f64),
        ),
        Variant::Region3int16(r) => format!(
            "{}, {}, {}, {}, {}, {}",
            r.min.x, r.min.y, r.min.z, r.max.x, r.max.y, r.max.z
        ),
        Variant::MaterialColors(m) => format!("MaterialColors ({} bytes)", m.encode().len()),
        Variant::SecurityCapabilities(c) => format!("0x{:x}", c.bits()),
        Variant::BinaryString(b) => format!("({} bytes)", AsRef::<[u8]>::as_ref(b).len()),
        Variant::SharedString(s) => format!("({} bytes)", s.data().len()),
        other => format!("{:?}", other.ty()),
    }
}

/// Compares two resolved property/attribute variants for multi-selection agreement.
fn variants_equal(a: &Variant, b: &Variant) -> bool {
    if a == b {
        return true;
    }
    match (a, b) {
        (Variant::Enum(x), Variant::EnumItem(y)) | (Variant::EnumItem(y), Variant::Enum(x)) => x.to_u32() == y.value,
        (Variant::Color3(c), Variant::Color3uint8(u)) | (Variant::Color3uint8(u), Variant::Color3(c)) => {
            [(c.r * 255.0).round() as u8, (c.g * 255.0).round() as u8, (c.b * 255.0).round() as u8] == [u.r, u.g, u.b]
        }
        (Variant::Float32(x), Variant::Float32(y)) => (x - y).abs() <= 1e-5,
        (Variant::Float64(x), Variant::Float64(y)) => (x - y).abs() <= 1e-5,
        (Variant::Vector3(x), Variant::Vector3(y)) => {
            (x.x - y.x).abs() <= 1e-4 && (x.y - y.y).abs() <= 1e-4 && (x.z - y.z).abs() <= 1e-4
        }
        (Variant::Vector2(x), Variant::Vector2(y)) => (x.x - y.x).abs() <= 1e-4 && (x.y - y.y).abs() <= 1e-4,
        _ => false,
    }
}

/// What the panel did this frame.
enum Edit {
    Prop(String, Variant),
    PropAxis(String, usize, f32),
    Frame(Frame, Option<Vec3>, Option<Vec3>),
    FrameAxis(Frame, bool, usize, f32),
    CFramePart(String, bool, Vec3),
    CFrameAxis(String, bool, usize, f32),
    Reparent(Ref),
    AddTag(String),
    RemoveTag(String),
    SetAttr(String, Variant),
    RemoveAttr(String),
}

struct Painter<'a> {
    ui: &'a mut egui::Ui,
    width: f32,
    x0: f32,
}

impl Painter<'_> {
    fn row(&mut self, key: &str, h: f32) -> (Rect, egui::Response) {
        let (r, resp) = self.ui.allocate_exact_size(Vec2::new(self.width, h), Sense::click());
        let _ = key;
        (r, resp)
    }
}

impl Editor {
    pub(crate) fn properties_interacting(&self) -> bool {
        self.props.editing.is_some()
            || self.props.slider_drag.is_some()
            || self.props.brick_popup.is_some()
            || self.props.color_dialog.is_some()
            || self.props.color_seq_dialog.is_some()
            || self.props.number_seq_dialog.is_some()
            || self.props.adding_attr.is_some()
            || self.props.ref_picker.is_some()
    }

    pub fn properties_ui(&mut self, ui: &mut egui::Ui) {
        let _p = rustudio_core::bench::scope("properties_build");
        // Studio: the filter field always, its shortcut in the hint; the
        // selection's class and name are in the panel's title.
        ui.horizontal(|ui| {
            let clear_w = if self.props.filter.is_empty() { 0.0 } else { 28.0 };
            let avail = ui.available_width();
            let filter_w = (avail - clear_w - 2.0).clamp(48.0, avail.max(48.0));
            let hint = if avail < 210.0 {
                "Filter Properties".to_string()
            } else {
                format!("Filter Properties ({})", crate::studio_ui::shortcut_label("Ctrl+Shift+P"))
            };
            ui.add(
                egui::TextEdit::singleline(&mut self.props.filter)
                    .id(egui::Id::new(PROPS_FILTER_ID))
                    .hint_text(hint)
                    .desired_width(filter_w),
            );
            if !self.props.filter.is_empty() && ui.small_button("×").on_hover_text("Clear filter").clicked() {
                self.props.filter.clear();
            }
        });
        ui.add_space(2.0);
        self.props.drawn.clear();
        self.ui_rects.insert("props.panel", ui.max_rect());
        let sel = self.game.doc.selection.clone();
        let Some(&first) = sel.first() else {
            if !self.props.active_for.is_empty() {
                let prev_sel = std::mem::take(&mut self.props.active_for);
                if let Some((key, text)) = self.props.editing.take() {
                    commit_text_edit_doc(&mut self.game.doc, &prev_sel, &key, &text);
                }
                self.props.pending_edit = None;
                self.props.commit_active_edit = false;
                self.props.active_row = None;
                self.props.adding_attr = None;
                self.props.edit_layout = None;
                if let Some(d) = self.props.slider_drag.take() {
                    let prop_u = ustr(&d.prop);
                    let changes: Vec<_> = d
                        .originals
                        .into_iter()
                        .filter_map(|(r, old)| {
                            let new = self.game.doc.dom.get_by_ref(r)?.properties.get(&prop_u).cloned()?;
                            (old.as_ref() != Some(&new)).then(|| (r, prop_u, old, new))
                        })
                        .collect();
                    if !changes.is_empty() {
                        self.game.doc.record_props(&format!("Set {}", d.prop), changes);
                    }
                }
            }
            self.hud.property_rows = 0;
            return;
        };
        let Some(class) = self.game.doc.class_of(first).map(|c| c.to_string()) else {
            return;
        };
        if self.props.active_for != sel {
            if !self.props.active_for.is_empty() {
                let prev_sel = std::mem::take(&mut self.props.active_for);
                if let Some((key, text)) = self.props.editing.take() {
                    commit_text_edit_doc(&mut self.game.doc, &prev_sel, &key, &text);
                }
            }
            self.props.active_for = sel.clone();
            self.props.pending_edit = None;
            self.props.commit_active_edit = false;
            self.props.active_row = None;
            self.props.adding_attr = None;
            self.props.editing = None;
            self.props.edit_layout = None;
            if let Some(d) = self.props.slider_drag.take() {
                let prop_u = ustr(&d.prop);
                let changes: Vec<_> = d
                    .originals
                    .into_iter()
                    .filter_map(|(r, old)| {
                        let new = self.game.doc.dom.get_by_ref(r)?.properties.get(&prop_u).cloned()?;
                        (old.as_ref() != Some(&new)).then(|| (r, prop_u, old, new))
                    })
                    .collect();
                if !changes.is_empty() {
                    self.game.doc.record_props(&format!("Set {}", d.prop), changes);
                }
            }
        }
        let can_collide = sel
            .iter()
            .all(|r| !matches!(self.game.doc.prop(*r, "CanCollide"), Some(Variant::Bool(false))));
        let api_ready = rustudio_core::api::get().is_some();
        let first_cats: std::rc::Rc<Vec<Category>> = if api_ready {
            self.props
                .cache
                .entry((class.clone(), can_collide))
                .or_insert_with(|| std::rc::Rc::new(crate::props_layout::rows(&class, can_collide)))
                .clone()
        } else {
            std::rc::Rc::new(crate::props_layout::rows(&class, can_collide))
        };
        let mut merged_cats: Option<Vec<Category>> = None;
        if sel.len() > 1 {
            let mut cats = (*first_cats).clone();
            let mut seen_classes: HashSet<String> = HashSet::new();
            seen_classes.insert(class.clone());
            for &r in &sel[1..] {
                let Some(other_class) = self.game.doc.class_of(r).map(|c| c.to_string()) else {
                    continue;
                };
                if !seen_classes.insert(other_class.clone()) {
                    continue;
                }
                let other_cats: std::rc::Rc<Vec<Category>> = if api_ready {
                    self.props
                        .cache
                        .entry((other_class.clone(), can_collide))
                        .or_insert_with(|| std::rc::Rc::new(crate::props_layout::rows(&other_class, can_collide)))
                        .clone()
                } else {
                    std::rc::Rc::new(crate::props_layout::rows(&other_class, can_collide))
                };
                let mut other_props: HashMap<String, bool> = HashMap::new();
                let mut other_frames: Vec<(&'static str, Frame)> = Vec::new();
                for oc in other_cats.iter() {
                    for row in &oc.rows {
                        match row {
                            Row::Prop(n, ro) => {
                                other_props.insert(n.clone(), *ro);
                            }
                            Row::Frame(l, f) => {
                                if !other_frames.contains(&(*l, *f)) {
                                    other_frames.push((*l, *f));
                                }
                            }
                        }
                    }
                }
                for cat in &mut cats {
                    cat.rows.retain_mut(|row| match row {
                        Row::Prop(n, ro) => {
                            if let Some(&other_ro) = other_props.get(n.as_str()) {
                                *ro = *ro || other_ro;
                                true
                            } else {
                                false
                            }
                        }
                        Row::Frame(l, f) => {
                            other_frames.contains(&(*l, *f))
                                || (*l == "Origin" && other_frames.iter().any(|(ol, _)| *ol == "Origin"))
                        }
                    });
                }
                cats.retain(|cat| !cat.rows.is_empty());
            }
            merged_cats = Some(cats);
        }
        let cats: &[Category] = merged_cats.as_deref().unwrap_or(first_cats.as_slice());
        let filter = self.props.filter.trim().to_lowercase();
        let mut edits: Vec<Edit> = Vec::new();
        let prev_sel_id = egui::Id::new("props_scroll_last_sel");
        let last_sel: Option<Ref> = ui.ctx().data(|d| d.get_temp(prev_sel_id));
        let sel_changed = last_sel != Some(first);
        if sel_changed {
            ui.ctx().data_mut(|d| d.insert_temp(prev_sel_id, first));
        }
        let mut scroll_area = egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .scroll_source(egui::scroll_area::ScrollSource { drag: if cfg!(target_os = "android") { egui::scroll_area::DragScroll::Never } else { egui::scroll_area::DragScroll::OnTouch }, ..Default::default() })
            .id_salt("props_scroll");
        if sel_changed {
            scroll_area = scroll_area.vertical_scroll_offset(0.0);
        }
        self.props.active_edit_rendered_this_frame = false;
        scroll_area
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let width = ui.available_width();
                let x0 = ui.cursor().min.x;
                let mut p = Painter { ui, width, x0 };
                for cat in cats {
                    let rows: Vec<&Row> = cat
                        .rows
                        .iter()
                        .filter(|r| {
                            filter.is_empty()
                                || match r {
                                    Row::Prop(n, _) => {
                                        n.to_lowercase().contains(&filter)
                                            || (n == "AudioContent"
                                                && matches!(class.as_str(), "Sound" | "AudioPlayer")
                                                && "preview".contains(&filter))
                                    }
                                    Row::Frame(l, _) => {
                                        l.to_lowercase().contains(&filter)
                                            || "position".contains(&filter)
                                            || "orientation".contains(&filter)
                                    }
                                }
                        })
                        .collect();
                    if rows.is_empty() {
                        continue;
                    }
                    let folded = filter.is_empty() && self.category_folded(cat);
                    if self.band(&mut p, &cat.name, folded, None) {
                        self.toggle_category(cat);
                    }
                    if folded {
                        continue;
                    }
                    for r in rows {
                        match r {
                            Row::Prop(name, ro) => self.prop_row(&mut p, &sel, first, &class, name, *ro, &mut edits),
                            Row::Frame(label, f) => self.frame_rows(&mut p, &sel, first, label, *f, &mut edits),
                        }
                    }
                }
                self.attributes_section(&mut p, &sel, first, &filter, &mut edits);
                self.tags_section(&mut p, &sel, first, &filter, &mut edits);
            });
        // Only activate a deferred pending_edit here when the currently active edit row did NOT
        // render this frame (e.g. scrolled or filtered out). If the active row already rendered
        // above the newly tapped row, keep `commit_active_edit = true` so it commits cleanly on
        // the next frame before switching to `pending_edit`.
        if !self.props.active_edit_rendered_this_frame {
            if let Some((pk, pv)) = self.props.pending_edit.take() {
                if let Some((old_k, old_t)) = self.props.editing.take() {
                    commit_text_edit_doc(&mut self.game.doc, &sel, &old_k, &old_t);
                }
                use egui::text::{CCursor, CCursorRange};
                self.props.commit_active_edit = false;
                let eid = egui::Id::new(("prop_edit", pk.as_str()));
                let mut st = egui::text_edit::TextEditState::default();
                st.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(pv.chars().count()))));
                st.store(ui.ctx(), eid);
                self.props.editing = Some((pk, pv));
                self.props.drag = None;
                self.props.edit_layout = None;
                ui.ctx().request_repaint();
            }
        }
        self.hud.property_rows = self.props.drawn.len();
        let ctx = ui.ctx().clone();
        self.color_editors_ui(&ctx, &mut edits);
        self.ref_picker_ui(&ctx, &sel, &mut edits);
        if !edits.is_empty() {
            ctx.request_repaint();
        }
        self.apply_prop_edits(&sel, first, edits);
    }

    fn category_folded(&self, cat: &Category) -> bool {
        if cat.collapsed {
            !self.props.unfolded.contains(&cat.name)
        } else {
            self.props.folded.contains(&cat.name)
        }
    }

    fn toggle_category(&mut self, cat: &Category) {
        let set = if cat.collapsed { &mut self.props.unfolded } else { &mut self.props.folded };
        if !set.remove(&cat.name) {
            set.insert(cat.name.clone());
        }
    }

    /// A category band; returns true when it was clicked (fold / unfold).
    /// `plus`: draw Studio's "+" at the right (Tags, Attributes) and report
    /// its click through the returned flag's second meaning via `plus_hit`.
    fn band(&mut self, p: &mut Painter, name: &str, folded: bool, plus_hit: Option<&mut bool>) -> bool {
        let (r, resp) = p.row(name, CAT_H);
        let pal = current_pal();
        let painter = p.ui.painter();
        painter.rect_filled(r, 0.0, pal.panel_alt);
        painter.line_segment([Pos2::new(r.min.x, r.max.y - 0.5), Pos2::new(r.max.x, r.max.y - 0.5)], Stroke::new(1.0, pal.border));
        let tri = Rect::from_center_size(Pos2::new(r.min.x + 10.0, r.center().y), Vec2::splat(12.0));
        rustudio_engine::ti::paint(painter, tri, if folded { "caret-right-filled" } else { "caret-down-filled" }, current_pal().text);
        painter.text(
            Pos2::new(r.min.x + INDENT, r.center().y),
            egui::Align2::LEFT_CENTER,
            name,
            FontId::new(FONT, egui::FontFamily::Name("bold".into())),
            current_pal().text,
        );
        let mut clicked = resp.clicked();
        if let Some(hit) = plus_hit {
            let pr = Rect::from_center_size(Pos2::new(r.max.x - 14.0, r.center().y), Vec2::splat(14.0));
            rustudio_engine::ti::paint(p.ui.painter(), pr, "plus", current_pal().text);
            if clicked && resp.interact_pointer_pos().is_some_and(|q| pr.expand(3.0).contains(q)) {
                *hit = true;
                clicked = false;
            }
        }
        let _ = p.x0;
        clicked
    }

    /// The two-column cell frame of a row: (row rect, name right edge, value rect).
    fn cells(p: &mut Painter, key: &str) -> (Rect, Rect, egui::Response) {
        let (r, resp) = p.row(key, ROW_H + 1.0);
        let pal = current_pal();
        let painter = p.ui.painter();
        painter.line_segment([Pos2::new(r.min.x, r.max.y - 0.5), Pos2::new(r.max.x, r.max.y - 0.5)], Stroke::new(1.0, pal.border_subtle));
        let div = r.min.x + label_col_width(r.width());
        painter.line_segment([Pos2::new(div, r.min.y), Pos2::new(div, r.max.y)], Stroke::new(1.0, pal.border_subtle));
        let val_min_x = (div + 5.0).min(r.max.x - 4.0);
        let value = Rect::from_min_max(Pos2::new(val_min_x, r.min.y), Pos2::new(r.max.x - 4.0, r.max.y - 1.0));
        (r, value, resp)
    }

    fn name_text(p: &mut Painter, r: Rect, depth: f32, name: &str, color: Color32, arrow: Option<bool>) {
        // Clipped at the divider, as Studio's name column is.
        let div = r.min.x + label_col_width(r.width());
        let clip = if depth < 0.0 { r } else { Rect::from_min_max(r.min, Pos2::new((div - 2.0).max(r.min.x), r.max.y)) };
        let painter = p.ui.painter_at(clip);
        let base_indent = if r.width() < 200.0 { 18.0 } else { INDENT };
        let x = r.min.x + base_indent + depth * 14.0;
        if let Some(open) = arrow {
            let tri = Rect::from_center_size(Pos2::new(x - 15.0, r.center().y), Vec2::splat(11.0));
            rustudio_engine::ti::paint(&painter, tri, if open { "caret-down-filled" } else { "caret-right-filled" }, color);
        }
        painter.text(Pos2::new(x, r.center().y), egui::Align2::LEFT_CENTER, name, FontId::proportional(FONT), color);
    }

    fn value_label(p: &mut Painter, v: Rect, text: &str, color: Color32) {
        let painter = p.ui.painter_at(v);
        painter.text(Pos2::new(v.min.x, v.center().y), egui::Align2::LEFT_CENTER, text, FontId::proportional(FONT), color);
    }

    /// An editable text cell: typing replaces the shown text, Enter or
    /// leaving commits; returns the committed text.
    ///
    /// The mouse selects as Studio's edit box does, on the press rather than
    /// egui's release: a click opens the cell with everything selected, a
    /// second click picks the number under the pointer, a third the whole
    /// text, and dragging after a double-click extends word by word.
    fn text_cell(&mut self, p: &mut Painter, key: &str, v: Rect, shown: &str, ro: bool, clicked: bool) -> Option<String> {
        self.text_cell_ex(p, key, v, shown, shown, if ro { current_pal().text_dim } else { current_pal().text }, ro, clicked)
    }

    #[allow(clippy::too_many_arguments)]
    fn text_cell_ex(
        &mut self,
        p: &mut Painter,
        key: &str,
        v: Rect,
        shown: &str,
        edit_init: &str,
        color: Color32,
        ro: bool,
        clicked: bool,
    ) -> Option<String> {
        if ro {
            if self.props.editing.as_ref().is_some_and(|(k, _)| k == key) {
                self.props.editing = None;
            }
            if self.props.pending_edit.as_ref().is_some_and(|(k, _)| k == key) {
                self.props.pending_edit = None;
            }
            Self::value_label(p, v, shown, color);
            return None;
        }
        use egui::text::{CCursor, CCursorRange};
        let eid = egui::Id::new(("prop_edit", key));
        let ctx = p.ui.ctx().clone();
        let (pressed, down, pos, now, shift) =
            p.ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.interact_pos(), i.time, i.modifiers.shift));
        // Count quick presses once a frame (1 = caret, 2 = word, 3 = all).
        if pressed && self.props.press_frame != self.game.frame_no {
            self.props.press_frame = self.game.frame_no;
            let near = pos.zip(self.props.press_pos).is_some_and(|(a, b)| a.distance(b) < 6.0);
            self.props.press_count = if near && now - self.props.press_time < 0.4 { self.props.press_count % 3 + 1 } else { 1 };
            self.props.press_time = now;
            self.props.press_pos = pos;
        }
        let editing = self.props.editing.as_ref().is_some_and(|(k, _)| k == key);
        if !editing {
            Self::value_label(p, v, shown, color);
            if clicked && !ro {
                if self.props.editing.is_some() {
                    // Another (lower) row is still active this frame: defer switching until it commits.
                    self.props.pending_edit = Some((key.to_string(), edit_init.to_string()));
                    self.props.commit_active_edit = true;
                } else {
                    self.props.editing = Some((key.to_string(), edit_init.to_string()));
                    let mut st = egui::text_edit::TextEditState::default();
                    st.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(edit_init.chars().count()))));
                    st.store(&ctx, eid);
                    self.props.drag = None;
                    self.props.edit_layout = None;
                }
                ctx.request_repaint();
            }
            return None;
        }
        self.props.active_edit_rendered_this_frame = true;
        let mut text = self.props.editing.as_ref().map(|(_, t)| t.clone()).unwrap_or_default();
        let n = text.chars().count();
        // Selection from the pointer, worked out against last frame's layout
        // so this frame already paints it.
        let mut sel: Option<(usize, usize)> = None;
        if let Some((_, galley, gpos, rect)) = self.props.edit_layout.clone().filter(|l| l.0 == key) {
            let char_at = |q: Pos2| usize::from(galley.cursor_from_pos(q - gpos).index).min(n);
            match (pos, self.props.drag) {
                (Some(q), _) if pressed && rect.contains(q) => {
                    let c = char_at(q);
                    let (a, b) = match self.props.press_count {
                        1 if shift => {
                            let anchor = egui::text_edit::TextEditState::load(&ctx, eid)
                                .and_then(|s| s.cursor.char_range())
                                .map_or(c, |r| usize::from(r.secondary.index));
                            (anchor, c)
                        }
                        1 => {
                            if cfg!(target_os = "android") {
                                let (wa, wb) = word_bounds(&text, c);
                                let tok: String = text.chars().skip(wa).take(wb.saturating_sub(wa)).collect();
                                if !tok.is_empty() && tok.parse::<f64>().is_ok() {
                                    (wa, wb)
                                } else {
                                    (c, c)
                                }
                            } else {
                                (c, c)
                            }
                        }
                        2 => word_bounds(&text, c),
                        _ => (0, n),
                    };
                    self.props.drag = Some((self.props.press_count, a, b));
                    sel = Some((a, b));
                }
                (Some(q), Some((mode, a, b))) if down && !pressed => {
                    let c = char_at(q);
                    sel = Some(match mode {
                        1 => (a, c),
                        2 => {
                            let (wa, wb) = word_bounds(&text, c);
                            if wa < a { (b, wa) } else { (a, wb.max(b)) }
                        }
                        _ => (0, n),
                    });
                }
                _ => {}
            }
        }
        if !down {
            self.props.drag = None;
        }
        if let Some((a, b)) = sel {
            let mut st = egui::text_edit::TextEditState::load(&ctx, eid).unwrap_or_default();
            st.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(a), CCursor::new(b))));
            st.store(&ctx, eid);
        }
        let out = p
            .ui
            .scope_builder(egui::UiBuilder::new().max_rect(v).layout(egui::Layout::centered_and_justified(egui::Direction::TopDown)), |ui| {
                egui::TextEdit::singleline(&mut text).id(eid).frame(egui::Frame::NONE).font(FontId::proportional(FONT)).show(ui)
            })
            .inner;
        let resp = out.response.response.clone();
        // The soft keyboard came up (or changed) under the panel: the row
        // being typed into scrolls into the room left above it.
        #[cfg(target_os = "android")]
        crate::android::keyboard::reveal_cursor(p.ui, &out);
        // Desktop-only overlay so egui's own click handling never runs;
        // omitted on Android so touch taps reach TextEdit and IME cleanly.
        #[cfg(not(target_os = "android"))]
        p.ui.interact(resp.rect, eid.with("mouse"), egui::Sense::CLICK | egui::Sense::DRAG).on_hover_cursor(egui::CursorIcon::Text);
        self.props.edit_layout = Some((key.to_string(), out.galley.clone(), out.galley_pos, resp.rect));
        // Asked only while lacking, and not back from a loss (which ends
        // the edit below): egui counts a request as an IME interruption,
        // which hides and shows a soft keyboard again, and a keyboard the
        // user hid releases the focus (android/keyboard.rs).
        if !resp.has_focus() && !resp.lost_focus() {
            resp.request_focus();
        }
        let (enter, esc) = p.ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
        if esc {
            self.props.editing = None;
            self.props.pending_edit = None;
            self.props.commit_active_edit = false;
            return None;
        }
        let forced_commit = std::mem::take(&mut self.props.commit_active_edit);
        if enter || resp.lost_focus() || forced_commit {
            if let Some((pk, pv)) = self.props.pending_edit.take() {
                let peid = egui::Id::new(("prop_edit", pk.as_str()));
                let mut st = egui::text_edit::TextEditState::default();
                st.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(pv.chars().count()))));
                st.store(&ctx, peid);
                self.props.editing = Some((pk, pv));
                self.props.drag = None;
                self.props.edit_layout = None;
                ctx.request_repaint();
            } else {
                self.props.editing = None;
            }
            return Some(text);
        }
        self.props.editing = Some((key.to_string(), text));
        None
    }

    fn read_prop_value(&self, r: Ref, class: &str, name: &str) -> Option<Variant> {
        // Live computed GuiBase2d layout metrics and live audio preview props live on Game.
        match name {
            "AbsolutePosition" if doc::is_a(class, "GuiBase2d") => {
                return Some(if let Some(b) = self.game.gui.layout.get(&r) {
                    Variant::Vector2(Vector2::new(b.pos[0], b.pos[1]))
                } else {
                    Variant::Vector2(Vector2::new(0.0, 0.0))
                });
            }
            "AbsoluteSize" if doc::is_a(class, "GuiBase2d") => {
                return Some(if let Some(b) = self.game.gui.layout.get(&r) {
                    Variant::Vector2(Vector2::new(b.size[0], b.size[1]))
                } else if doc::is_a(class, "LayerCollector") {
                    let s = self.game.viewport_rect.size();
                    Variant::Vector2(Vector2::new(s.x.round(), s.y.round()))
                } else {
                    Variant::Vector2(Vector2::new(0.0, 0.0))
                });
            }
            "AbsoluteRotation" if doc::is_a(class, "GuiBase2d") => {
                let rot = self.game.gui.layout.get(&r).map(|b| b.rot).unwrap_or(0.0);
                return Some(Variant::Float32(rot));
            }
            "TextBounds" if matches!(class, "TextLabel" | "TextButton" | "TextBox") => {
                let tb = self.game.gui.layout.get(&r).and_then(|b| b.text).unwrap_or([0.0, 0.0]);
                return Some(Variant::Vector2(Vector2::new(tb[0], tb[1])));
            }
            "TextFits" if matches!(class, "TextLabel" | "TextButton" | "TextBox") => {
                let fits = self.game.gui.layout.get(&r).map(|b| b.text_fits).unwrap_or(true);
                return Some(Variant::Bool(fits));
            }
            "AbsoluteCanvasSize" if class == "ScrollingFrame" => {
                let v = self.game.gui.layout.get(&r).and_then(|b| b.canvas).unwrap_or([0.0, 0.0]);
                return Some(Variant::Vector2(Vector2::new(v[0], v[1])));
            }
            "AbsoluteWindowSize" if class == "ScrollingFrame" => {
                let v = self.game.gui.layout.get(&r).and_then(|b| b.window).unwrap_or([0.0, 0.0]);
                return Some(Variant::Vector2(Vector2::new(v[0], v[1])));
            }
            "AbsoluteContentSize" if doc::is_a(class, "UIGridStyleLayout") => {
                let v = self.game.gui.layout.get(&r).map(|b| b.size).unwrap_or([0.0, 0.0]);
                return Some(Variant::Vector2(Vector2::new(v[0], v[1])));
            }
            "AbsoluteCellCount" if class == "UIGridLayout" => {
                let v = self.game.gui.layout.get(&r).and_then(|b| b.canvas).unwrap_or([0.0, 0.0]);
                return Some(Variant::Vector2(Vector2::new(v[0], v[1])));
            }
            "AbsoluteCellSize" if class == "UIGridLayout" => {
                let v = self.game.gui.layout.get(&r).and_then(|b| b.window).unwrap_or([0.0, 0.0]);
                return Some(Variant::Vector2(Vector2::new(v[0], v[1])));
            }
            _ if matches!(class, "Sound" | "AudioPlayer") && self.live_sound_prop(r, name).is_some() => {
                return self.live_sound_prop(r, name);
            }
            _ => {}
        }
        let vp_size = self.game.viewport_rect.size();
        read_prop_value_doc(&self.game.doc, Some(vp_size), r, class, name)
    }

    #[allow(clippy::too_many_arguments)]
    fn prop_row(&mut self, p: &mut Painter, sel: &[Ref], first: Ref, class: &str, name: &str, ro_api: bool, edits: &mut Vec<Edit>) {
        // Fast viewport cull for off-screen non-editing, non-expanded rows:
        // avoids O(rows * sel) DOM reads, String formatting, and 2x painter.text() per offscreen row.
        let is_editing_this = self.props.editing.as_ref().is_some_and(|e| e.0 == name);
        let is_expanded_fold = self.props.open_rows.contains(name)
            || name == "CustomPhysicalProperties"
            || (name == "AudioContent" && matches!(class, "Sound" | "AudioPlayer") && !self.props.open_rows.contains("fold:AudioContent"));
        if !is_editing_this && !is_expanded_fold {
            let cur = p.ui.cursor();
            let est = Rect::from_min_size(cur.min, egui::Vec2::new(p.ui.available_width().max(1.0), ROW_H + 1.0));
            if !p.ui.is_rect_visible(est) {
                let (r, _) = p.ui.allocate_exact_size(egui::Vec2::new(p.ui.available_width().max(1.0), ROW_H + 1.0), egui::Sense::hover());
                self.props.row_rects.insert(name.to_string(), r);
                self.props.drawn.push(name.to_string());
                return;
            }
        }
        // ClassName / Parent aren't stored properties.
        let value = self.read_prop_value(first, class, name).or_else(|| {
            sel.iter().skip(1).find_map(|&r| {
                let c = self.game.doc.class_of(r)?;
                self.read_prop_value(r, c.as_str(), name)
            })
        });
        let mixed = sel.len() > 1
            && sel.iter().any(|&r| {
                let Some(c) = self.game.doc.class_of(r) else {
                    return false;
                };
                let other = self.read_prop_value(r, c.as_str(), name);
                match (&value, &other) {
                    (Some(a), Some(b)) => !variants_equal(a, b),
                    (None, None) => false,
                    _ => true,
                }
            });
        let any_parent_is_root = sel
            .iter()
            .any(|&r| self.game.doc.dom.get_by_ref(r).is_some_and(|i| i.parent() == self.game.doc.dom.root_ref()));
        let ro = is_prop_read_only(class, name, ro_api, any_parent_is_root);
        let color = if ro { current_pal().text_dim } else { current_pal().text };
        let custom_set = name == "CustomPhysicalProperties" && matches!(value, Some(Variant::Bool(true)));
        let current_pp_row = name == "CurrentPhysicalProperties" && doc::is_a(class, "BasePart");
        let foldable = matches!(
            value,
            Some(Variant::Vector3(_))
                | Some(Variant::Vector2(_))
                | Some(Variant::Vector2int16(_))
                | Some(Variant::Vector3int16(_))
                | Some(Variant::UDim2(_))
                | Some(Variant::UDim(_))
                | Some(Variant::NumberRange(_))
                | Some(Variant::Rect(_))
                | Some(Variant::Font(_))
                | Some(Variant::CFrame(_))
                | Some(Variant::OptionalCFrame(_))
                | Some(Variant::Faces(_))
                | Some(Variant::Axes(_))
        ) || custom_set || current_pp_row;
        let audio_content_row = name == "AudioContent" && matches!(class, "Sound" | "AudioPlayer");
        let audio_folded = self.props.open_rows.contains("fold:AudioContent");
        let open = self.props.open_rows.contains(name);
        let (r, v, resp) = Self::cells(p, name);
        self.props.row_rects.insert(name.to_string(), r);
        let is_active_row = self.props.active_row.as_deref() == Some(name);
        if is_active_row {
            let div = r.min.x + label_col_width(r.width());
            p.ui.painter().rect_filled(Rect::from_min_max(r.min, Pos2::new(div, r.max.y - 1.0)), 0.0, current_pal().selection);
        }
        let arrow = if audio_content_row {
            Some(!audio_folded)
        } else {
            foldable.then_some(open)
        };
        Self::name_text(p, r, 0.0, name, if is_active_row { current_pal().selection_text } else { color }, arrow);
        self.props.drawn.push(name.to_string());
        let on_name = resp.interact_pointer_pos().is_some_and(|q| q.x < v.min.x);
        if resp.clicked() && on_name {
            if audio_content_row {
                if !self.props.open_rows.remove("fold:AudioContent") {
                    self.props.open_rows.insert("fold:AudioContent".to_string());
                }
            } else if foldable {
                if !self.props.open_rows.remove(name) {
                    self.props.open_rows.insert(name.to_string());
                }
            }
        }
        let clicked_value = resp.clicked() && !on_name;
        let Some(value) = value else {
            if mixed {
                p.ui.painter().text(
                    Pos2::new(v.min.x + 2.0, v.center().y),
                    egui::Align2::LEFT_CENTER,
                    MIXED_LABEL,
                    FontId::proportional(FONT),
                    current_pal().text_muted,
                );
            }
            return;
        };
        match &value {
            Variant::Bool(b) => {
                let br = Rect::from_min_size(Pos2::new(v.min.x + 2.0, v.center().y - 7.0), Vec2::splat(14.0));
                let painter = p.ui.painter();
                let pal = current_pal();
                if mixed {
                    painter.rect_filled(br, 3.0, if ro { pal.text_dim } else { pal.accent_soft });
                    let bar = Rect::from_center_size(br.center(), Vec2::new(8.0, 2.0));
                    painter.rect_filled(bar, 0.5, pal.text_on_accent);
                } else if *b {
                    painter.rect_filled(br, 3.0, if ro { pal.text_dim } else { pal.accent });
                    rustudio_engine::ti::paint(painter, br.shrink(1.0), "check", pal.text_on_accent);
                } else {
                    let bg = if ro { pal.panel_alt } else { pal.checkbox_bg };
                    let stroke = if ro { pal.text_dim.gamma_multiply(0.55) } else { pal.border_strong };
                    painter.rect_filled(br, 3.0, bg);
                    painter.rect_stroke(br, 3.0, Stroke::new(1.0, stroke), egui::StrokeKind::Inside);
                }
                if clicked_value && !ro {
                    edits.push(Edit::Prop(name.to_string(), Variant::Bool(if mixed { true } else { !b })));
                }
                if current_pp_row && open {
                    let pp = material_physical_props(&self.game.doc, first);
                    let fields: [(&str, f32); 5] = [
                        ("Density", pp.density),
                        ("Friction", pp.friction),
                        ("Elasticity", pp.elasticity),
                        ("FrictionWeight", pp.friction_weight),
                        ("ElasticityWeight", pp.elasticity_weight),
                    ];
                    for (fname, fval) in fields {
                        let key = format!("{name}.{fname}");
                        let (sr, sv, _) = Self::cells(p, &key);
                        Self::name_text(p, sr, 1.0, fname, current_pal().text_dim, None);
                        Self::value_label(p, sv, &fmt_num(fval as f64), current_pal().text_dim);
                    }
                }
                if custom_set && open {
                    let cur_pp = match self.game.doc.prop(first, "CustomPhysicalProperties") {
                        Some(Variant::PhysicalProperties(PhysicalProperties::Custom(c))) => c,
                        _ => CustomPhysicalProperties::new(0.7, 0.3, 0.5, 1.0, 1.0, 1.0),
                    };
                    let fields: [(&str, f32); 6] = [
                        ("Density", cur_pp.density()),
                        ("Friction", cur_pp.friction()),
                        ("Elasticity", cur_pp.elasticity()),
                        ("FrictionWeight", cur_pp.friction_weight()),
                        ("ElasticityWeight", cur_pp.elasticity_weight()),
                        ("AcousticAbsorption", cur_pp.acoustic_absorption()),
                    ];
                    for (idx, (fname, fval)) in fields.iter().enumerate() {
                        let key = format!("{name}.{fname}");
                        let (sr, sv, sresp) = Self::cells(p, &key);
                        Self::name_text(p, sr, 1.0, fname, color, None);
                        let s_on_val = sresp.clicked() && sresp.interact_pointer_pos().is_some_and(|q| q.x >= sv.min.x);
                        let fshown = fmt_num(*fval as f64);
                        if let Some(t) = self.text_cell_ex(p, &key, sv, &fshown, &fshown, color, ro, s_on_val) {
                            if let Ok(nv) = t.trim().parse::<f32>() {
                                let d = if idx == 0 { nv.clamp(0.01, 100.0) } else { cur_pp.density() };
                                let fr = if idx == 1 { nv.clamp(0.0, 2.0) } else { cur_pp.friction() };
                                let el = if idx == 2 { nv.clamp(0.0, 1.0) } else { cur_pp.elasticity() };
                                let fw = if idx == 3 { nv.clamp(0.0, 100.0) } else { cur_pp.friction_weight() };
                                let ew = if idx == 4 { nv.clamp(0.0, 100.0) } else { cur_pp.elasticity_weight() };
                                let aa = if idx == 5 { nv.max(0.0) } else { cur_pp.acoustic_absorption() };
                                let updated = CustomPhysicalProperties::new(d, fr, el, fw, ew, aa);
                                edits.push(Edit::Prop(
                                    "CustomPhysicalProperties".into(),
                                    Variant::PhysicalProperties(PhysicalProperties::Custom(updated)),
                                ));
                            }
                        }
                    }
                }
            }
            Variant::Color3(_) | Variant::Color3uint8(_) | Variant::BrickColor(_) => {
                let (rgb, label) = match &value {
                    Variant::Color3(c) => {
                        let rgb = [(c.r * 255.0).round() as u8, (c.g * 255.0).round() as u8, (c.b * 255.0).round() as u8];
                        (rgb, None)
                    }
                    Variant::Color3uint8(c) => ([c.r, c.g, c.b], None),
                    Variant::BrickColor(b) => (rustudio_render::scene::brick_rgb(*b), Some(b.to_string())),
                    _ => unreachable!(),
                };
                let sw = Rect::from_min_size(Pos2::new(v.min.x + 2.0, v.center().y - 6.0), Vec2::splat(12.0));
                let sw_fill = if mixed { current_pal().input_bg } else { Color32::from_rgb(rgb[0], rgb[1], rgb[2]) };
                p.ui.painter().rect_filled(sw, 1.0, sw_fill);
                p.ui.painter().rect_stroke(sw, 1.0, Stroke::new(1.0, current_pal().border), egui::StrokeKind::Inside);
                let text = if mixed {
                    MIXED_LABEL.to_string()
                } else {
                    match label {
                        Some(n) => n,
                        None => {
                            let base = format!("[{}, {}, {}]", rgb[0], rgb[1], rgb[2]);
                            // A part's Color names its BrickColor when it is one (captured).
                            match brick_name(rgb).filter(|_| name == "Color" && doc::is_a(class, "BasePart")) {
                                Some(n) => format!("{base} ({n})"),
                                None => base,
                            }
                        }
                    }
                };
                let label_color = if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { color };
                let tv = Rect::from_min_max(Pos2::new(sw.max.x + 6.0, v.min.y), v.max);
                self.ui_rects.insert(if matches!(value, Variant::BrickColor(_)) { "props.brickcolor" } else { "props.color" }, v);
                if ro {
                    Self::value_label(p, tv, &text, label_color);
                } else if matches!(value, Variant::BrickColor(_)) {
                    // Studio's palette popup (crate::color_editors).
                    Self::value_label(p, tv, &text, label_color);
                    if clicked_value {
                        self.props.ribbon_brick = None;
                        self.props.brick_popup_attr = None;
                        self.props.brick_popup = Some(crate::color_editors::BrickPopup {
                            prop: name.to_string(),
                            origin: v.left_bottom() + Vec2::new(0.0, 1.0),
                            opened_frame: self.game.frame_no,
                            hovered: None,
                        });
                    }
                } else {
                    // On Android/touch, tapping anywhere on the color value opens the
                    // color picker directly (no raw RGB typing); desktop keeps swatch -> picker, text -> edit.
                    let on_swatch = cfg!(target_os = "android")
                        || rustudio_core::rustudio_settings::mobile_floating_windows()
                        || resp.interact_pointer_pos().is_some_and(|q| q.x < tv.min.x + 8.0);
                    if clicked_value && on_swatch {
                        self.open_color_dialog(name, rgb);
                    }
                    let plain = if mixed { String::new() } else { format!("{}, {}, {}", rgb[0], rgb[1], rgb[2]) };
                    let editing = self.props.editing.as_ref().is_some_and(|(k, _)| k == name);
                    if !editing {
                        Self::value_label(p, tv, &text, label_color);
                    }
                    if let Some(t) = self.text_cell_ex(
                        p,
                        name,
                        if editing { tv } else { Rect::NOTHING },
                        &text,
                        &plain,
                        label_color,
                        false,
                        clicked_value && !on_swatch,
                    ) {
                        if let Some(n) = parse_nums(&t, 3) {
                            let c = [n[0].clamp(0.0, 255.0) as u8, n[1].clamp(0.0, 255.0) as u8, n[2].clamp(0.0, 255.0) as u8];
                            edits.push(Edit::Prop(name.to_string(), color_variant(&value, c)));
                        }
                    }
                }
            }
            Variant::ColorSequence(cs) => {
                let dots_w = 20.0;
                let bar = Rect::from_min_max(
                    Pos2::new(v.min.x + 2.0, v.center().y - 6.0),
                    Pos2::new((v.max.x - dots_w - 4.0).max(v.min.x + 24.0), v.center().y + 6.0),
                );
                let dots = Rect::from_min_max(Pos2::new(v.max.x - dots_w, v.min.y), v.max);
                if mixed {
                    p.ui.painter().rect_filled(bar, 1.0, current_pal().input_bg);
                    p.ui.painter().text(bar.center(), egui::Align2::CENTER_CENTER, MIXED_LABEL, FontId::proportional(11.0), current_pal().text_muted);
                } else {
                    crate::sequence_editors::paint_color_gradient(p.ui.painter(), bar, &cs.keypoints);
                }
                p.ui.painter().rect_stroke(bar, 1.0, Stroke::new(1.0, current_pal().border), egui::StrokeKind::Inside);
                if !ro {
                    rustudio_engine::ti::paint(p.ui.painter(), Rect::from_center_size(dots.center(), Vec2::splat(13.0)), "dots", current_pal().text);
                    if clicked_value {
                        self.open_color_seq_dialog(name, None, cs.clone());
                    }
                }
            }
            Variant::NumberSequence(ns) => {
                let spec = crate::sequence_editors::NumberSeqSpec::for_prop(class, name);
                let dots_w = 20.0;
                let spark_w = 44.0_f32.min((v.width() - dots_w - 16.0).max(0.0));
                let spark = Rect::from_min_max(
                    Pos2::new(v.min.x + 2.0, v.center().y - 6.0),
                    Pos2::new(v.min.x + 2.0 + spark_w, v.center().y + 6.0),
                );
                let dots = Rect::from_min_max(Pos2::new(v.max.x - dots_w, v.min.y), v.max);
                let tv = Rect::from_min_max(Pos2::new(spark.max.x + 5.0, v.min.y), Pos2::new(dots.min.x - 2.0, v.max.y));
                if spark_w >= 16.0 {
                    crate::sequence_editors::paint_number_sparkline(p.ui.painter(), spark, &ns.keypoints, spec);
                }
                let shown = if mixed { MIXED_LABEL.to_string() } else { value_text(&self.game.doc, &value) };
                let label_color = if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { color };
                if ro {
                    Self::value_label(p, tv, &shown, label_color);
                } else {
                    rustudio_engine::ti::paint(p.ui.painter(), Rect::from_center_size(dots.center(), Vec2::splat(13.0)), "dots", current_pal().text);
                    let open_modal = cfg!(target_os = "android")
                        || rustudio_core::rustudio_settings::mobile_floating_windows()
                        || resp.interact_pointer_pos().is_some_and(|q| q.x < tv.min.x || q.x >= dots.min.x);
                    if clicked_value && open_modal {
                        self.open_number_seq_dialog(name, None, spec, ns.clone());
                    }
                    let editing = self.props.editing.as_ref().is_some_and(|(k, _)| k == name);
                    if !editing {
                        Self::value_label(p, tv, &shown, label_color);
                    }
                    if let Some(t) = self.text_cell_ex(
                        p,
                        name,
                        if editing { tv } else { Rect::NOTHING },
                        &shown,
                        if mixed { "" } else { shown.as_str() },
                        label_color,
                        false,
                        clicked_value && !open_modal,
                    ) {
                        if let Some(nv) = parse_like(&value, &t) {
                            edits.push(Edit::Prop(name.to_string(), nv));
                        }
                    }
                }
            }
            Variant::Enum(_) | Variant::EnumItem(_) => {
                let (ty, cur) = match &value {
                    Variant::Enum(e) => (enum_type_of(class, name), e.to_u32()),
                    Variant::EnumItem(e) => (Some(e.ty.clone()), e.value),
                    _ => unreachable!(),
                };
                let items: Vec<(String, u32)> = ty
                    .as_deref()
                    .and_then(|t| {
                        if let Some(v) = rustudio_core::api::get().and_then(|a| a.enums.get(t).cloned()) {
                            let mut v = v;
                            v.sort_by_key(|(_, n)| *n);
                            Some(v)
                        } else {
                            let e = doc::db().enums.get(t)?;
                            let mut v: Vec<(String, u32)> = e.items.iter().map(|(k, v)| (k.to_string(), *v)).collect();
                            v.sort_by_key(|(_, n)| *n);
                            Some(v)
                        }
                    })
                    .unwrap_or_default();
                let cur_name = if mixed {
                    MIXED_LABEL.to_string()
                } else {
                    items.iter().find(|(_, n)| *n == cur).map(|(k, _)| k.clone()).unwrap_or_else(|| cur.to_string())
                };
                Self::value_label(p, v, &cur_name, if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { color });
                if !ro {
                    let id = egui::Id::new(("enum_popup", name));
                    if clicked_value {
                        egui::Popup::open_id(p.ui.ctx(), id);
                    }
                    let mut picked = None;
                    let just_opened = clicked_value;
                    // Studio's enum list: as wide as the value cell, compact
                    // rows, scrollbar on the right edge, ~12 rows tall.
                    const ITEM_H: f32 = 19.0;
                    let width = v.width().max(120.0);
                    egui::Popup::new(id, p.ui.ctx().clone(), egui::PopupAnchor::Position(v.left_bottom()), p.ui.layer_id())
                        .kind(egui::PopupKind::Menu)
                        .open_memory(None)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                        .width(width)
                        .frame(egui::Frame::popup(p.ui.style()).inner_margin(egui::Margin::same(2)).corner_radius(0))
                        .show(|ui| {
                            ui.set_width(width - 4.0);
                            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                            egui::ScrollArea::vertical()
                                .max_height(ITEM_H * 12.0)
                                .auto_shrink([false, true])
                                .scroll_source(egui::scroll_area::ScrollSource {
                                    drag: if cfg!(target_os = "android") {
                                        egui::scroll_area::DragScroll::Never
                                    } else {
                                        egui::scroll_area::DragScroll::OnTouch
                                    },
                                    ..Default::default()
                                })
                                .show(ui, |ui| {
                                    for (k, n) in &items {
                                        let (r, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ITEM_H), Sense::click());
                                        let sel_item = !mixed && *n == cur;
                                        if sel_item || resp.hovered() {
                                            let bg = if sel_item { current_pal().selection } else { current_pal().hover };
                                            ui.painter().rect_filled(r, 0.0, bg);
                                        }
                                        ui.painter().text(Pos2::new(r.min.x + 6.0, r.center().y), egui::Align2::LEFT_CENTER, k, FontId::proportional(FONT), current_pal().text);
                                        if sel_item && just_opened {
                                            resp.scroll_to_me(Some(egui::Align::Center));
                                        }
                                        if resp.clicked() {
                                            picked = Some(*n);
                                        }
                                    }
                                });
                        });
                    if let Some(n) = picked.filter(|n| mixed || *n != cur) {
                        edits.push(Edit::Prop(name.to_string(), Variant::Enum(Enum::from_u32(n))));
                    }
                }
            }
            Variant::Vector3(v3) => {
                let g = rustudio_core::math::v3(*v3);
                let shown = if mixed { MIXED_LABEL.to_string() } else { fmt_v3(g) };
                let init = if mixed { "" } else { shown.as_str() };
                let col = if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { current_pal().text };
                if let Some(t) = self.text_cell_ex(p, name, v, &shown, init, col, ro, clicked_value) {
                    if let Some(n) = parse_v3(&t) {
                        edits.push(Edit::Prop(name.to_string(), Variant::Vector3(rustudio_core::math::rv3(n))));
                    }
                }
                if open {
                    for (i, axis) in ["X", "Y", "Z"].iter().enumerate() {
                        let key = format!("{name}.{axis}");
                        let (r, vv, resp) = Self::cells(p, &key);
                        Self::name_text(p, r, 1.0, axis, color, None);
                        let axis_mixed = mixed
                            && sel[1..].iter().any(|&sr| {
                                let Some(c) = self.game.doc.class_of(sr) else {
                                    return false;
                                };
                                match self.read_prop_value(sr, c.as_str(), name) {
                                    Some(Variant::Vector3(ov)) => (rustudio_core::math::v3(ov)[i] - g[i]).abs() > 1e-4,
                                    _ => true,
                                }
                            });
                        let ax_shown = if axis_mixed { MIXED_LABEL.to_string() } else { fmt_num(g[i] as f64) };
                        let ax_init = if axis_mixed { "" } else { ax_shown.as_str() };
                        let ax_col = if ro { current_pal().text_dim } else if axis_mixed { current_pal().text_muted } else { current_pal().text };
                        let on_val = resp.clicked() && resp.interact_pointer_pos().is_some_and(|q| q.x >= vv.min.x);
                        if let Some(t) = self.text_cell_ex(p, &key, vv, &ax_shown, ax_init, ax_col, ro, on_val) {
                            if let Ok(x) = t.trim().parse::<f32>() {
                                if sel.len() > 1 {
                                    edits.push(Edit::PropAxis(name.to_string(), i, x));
                                } else {
                                    let mut n = g;
                                    n[i] = x;
                                    edits.push(Edit::Prop(name.to_string(), Variant::Vector3(rustudio_core::math::rv3(n))));
                                }
                            }
                        }
                    }
                }
            }
            Variant::Vector2(v2) => {
                let g = [v2.x, v2.y];
                let shown = if mixed { MIXED_LABEL.to_string() } else { value_text(&self.game.doc, &value) };
                let init = if mixed { "" } else { shown.as_str() };
                let col = if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { current_pal().text };
                if let Some(t) = self.text_cell_ex(p, name, v, &shown, init, col, ro, clicked_value) {
                    if let Some(nv) = parse_like(&value, &t) {
                        edits.push(Edit::Prop(name.to_string(), nv));
                    }
                }
                if open {
                    for (i, axis) in ["X", "Y"].iter().enumerate() {
                        let key = format!("{name}.{axis}");
                        let (r, vv, resp) = Self::cells(p, &key);
                        Self::name_text(p, r, 1.0, axis, color, None);
                        let axis_mixed = mixed
                            && sel[1..].iter().any(|&sr| {
                                let Some(c) = self.game.doc.class_of(sr) else {
                                    return false;
                                };
                                match self.read_prop_value(sr, c.as_str(), name) {
                                    Some(Variant::Vector2(ov)) => {
                                        let o = [ov.x, ov.y];
                                        (o[i] - g[i]).abs() > 1e-4
                                    }
                                    _ => true,
                                }
                            });
                        let ax_shown = if axis_mixed { MIXED_LABEL.to_string() } else { fmt_num(g[i] as f64) };
                        let ax_init = if axis_mixed { "" } else { ax_shown.as_str() };
                        let ax_col = if ro { current_pal().text_dim } else if axis_mixed { current_pal().text_muted } else { current_pal().text };
                        let on_val = resp.clicked() && resp.interact_pointer_pos().is_some_and(|q| q.x >= vv.min.x);
                        if let Some(t) = self.text_cell_ex(p, &key, vv, &ax_shown, ax_init, ax_col, ro, on_val) {
                            if let Ok(x) = t.trim().parse::<f32>() {
                                if sel.len() > 1 {
                                    edits.push(Edit::PropAxis(name.to_string(), i, x));
                                } else {
                                    let mut n = g;
                                    n[i] = x;
                                    edits.push(Edit::Prop(
                                        name.to_string(),
                                        Variant::Vector2(rbx_dom_weak::types::Vector2::new(n[0], n[1])),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            Variant::UDim2(u2) => {
                let shown = if mixed { MIXED_LABEL.to_string() } else { value_text(&self.game.doc, &value) };
                let init = if mixed { "" } else { shown.as_str() };
                let col = if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { current_pal().text };
                if let Some(t) = self.text_cell_ex(p, name, v, &shown, init, col, ro, clicked_value) {
                    if let Some(nu) = parse_udim2(&t) {
                        edits.push(Edit::Prop(name.to_string(), Variant::UDim2(nu)));
                    }
                }
                if open {
                    for (axis_idx, (axis_name, u)) in [("X", u2.x), ("Y", u2.y)].into_iter().enumerate() {
                        let akey = format!("{name}.{axis_name}");
                        let aopen = self.props.open_rows.contains(&akey);
                        let (ar, av, aresp) = Self::cells(p, &akey);
                        Self::name_text(p, ar, 1.0, axis_name, color, Some(aopen));
                        let a_on_name = aresp.interact_pointer_pos().is_some_and(|q| q.x < av.min.x);
                        if aresp.clicked() && a_on_name {
                            if !self.props.open_rows.remove(&akey) {
                                self.props.open_rows.insert(akey.clone());
                            }
                        }
                        let ashown = format!("{}, {}", fmt_num(u.scale as f64), u.offset);
                        if let Some(t) = self.text_cell_ex(p, &akey, av, &ashown, &ashown, color, ro, aresp.clicked() && !a_on_name) {
                            if let Some(nu) = parse_udim(&t) {
                                let mut next = *u2;
                                if axis_idx == 0 { next.x = nu; } else { next.y = nu; }
                                edits.push(Edit::Prop(name.to_string(), Variant::UDim2(next)));
                            }
                        }
                        if aopen {
                            let skey = format!("{akey}.Scale");
                            let (sr, sv, sresp) = Self::cells(p, &skey);
                            Self::name_text(p, sr, 2.0, "Scale", color, None);
                            let sshown = fmt_num(u.scale as f64);
                            let s_on_val = sresp.clicked() && sresp.interact_pointer_pos().is_some_and(|q| q.x >= sv.min.x);
                            if let Some(t) = self.text_cell_ex(p, &skey, sv, &sshown, &sshown, color, ro, s_on_val) {
                                if let Ok(ns) = t.trim().parse::<f32>() {
                                    let mut next = *u2;
                                    if axis_idx == 0 { next.x.scale = ns; } else { next.y.scale = ns; }
                                    edits.push(Edit::Prop(name.to_string(), Variant::UDim2(next)));
                                }
                            }
                            let okey = format!("{akey}.Offset");
                            let (or, ov, oresp) = Self::cells(p, &okey);
                            Self::name_text(p, or, 2.0, "Offset", color, None);
                            let oshown = u.offset.to_string();
                            let o_on_val = oresp.clicked() && oresp.interact_pointer_pos().is_some_and(|q| q.x >= ov.min.x);
                            if let Some(t) = self.text_cell_ex(p, &okey, ov, &oshown, &oshown, color, ro, o_on_val) {
                                if let Ok(no) = t.trim().parse::<f64>() {
                                    let mut next = *u2;
                                    if axis_idx == 0 { next.x.offset = no.round() as i32; } else { next.y.offset = no.round() as i32; }
                                    edits.push(Edit::Prop(name.to_string(), Variant::UDim2(next)));
                                }
                            }
                        }
                    }
                }
            }
            Variant::UDim(u) => {
                let shown = if mixed { MIXED_LABEL.to_string() } else { value_text(&self.game.doc, &value) };
                let init = if mixed { "" } else { shown.as_str() };
                let col = if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { current_pal().text };
                if let Some(t) = self.text_cell_ex(p, name, v, &shown, init, col, ro, clicked_value) {
                    if let Some(nu) = parse_udim(&t) {
                        edits.push(Edit::Prop(name.to_string(), Variant::UDim(nu)));
                    }
                }
                if open {
                    let skey = format!("{name}.Scale");
                    let (sr, sv, sresp) = Self::cells(p, &skey);
                    Self::name_text(p, sr, 1.0, "Scale", color, None);
                    let sshown = fmt_num(u.scale as f64);
                    let s_on_val = sresp.clicked() && sresp.interact_pointer_pos().is_some_and(|q| q.x >= sv.min.x);
                    if let Some(t) = self.text_cell_ex(p, &skey, sv, &sshown, &sshown, color, ro, s_on_val) {
                        if let Ok(ns) = t.trim().parse::<f32>() {
                            edits.push(Edit::Prop(name.to_string(), Variant::UDim(UDim::new(ns, u.offset))));
                        }
                    }
                    let okey = format!("{name}.Offset");
                    let (or, ov, oresp) = Self::cells(p, &okey);
                    Self::name_text(p, or, 1.0, "Offset", color, None);
                    let oshown = u.offset.to_string();
                    let o_on_val = oresp.clicked() && oresp.interact_pointer_pos().is_some_and(|q| q.x >= ov.min.x);
                    if let Some(t) = self.text_cell_ex(p, &okey, ov, &oshown, &oshown, color, ro, o_on_val) {
                        if let Ok(no) = t.trim().parse::<f64>() {
                            edits.push(Edit::Prop(name.to_string(), Variant::UDim(UDim::new(u.scale, no.round() as i32))));
                        }
                    }
                }
            }
            Variant::Font(font) => {
                let cur_id = font.family.rsplit('/').next().unwrap_or("").trim_end_matches(".json");
                let cur_label = if mixed {
                    MIXED_LABEL.to_string()
                } else {
                    FONT_FAMILIES
                        .iter()
                        .find(|(id, _)| *id == cur_id)
                        .map(|(_, lbl)| (*lbl).to_string())
                        .unwrap_or_else(|| if cur_id.is_empty() { font.family.clone() } else { cur_id.to_string() })
                };
                Self::value_label(p, v, &cur_label, if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { color });
                if !ro {
                    let id = egui::Id::new(("font_family_popup", name));
                    if clicked_value {
                        egui::Popup::open_id(p.ui.ctx(), id);
                    }
                    let mut picked_fam: Option<&str> = None;
                    const ITEM_H: f32 = 19.0;
                    let width = v.width().max(150.0);
                    egui::Popup::new(id, p.ui.ctx().clone(), egui::PopupAnchor::Position(v.left_bottom()), p.ui.layer_id())
                        .kind(egui::PopupKind::Menu)
                        .open_memory(None)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                        .width(width)
                        .frame(egui::Frame::popup(p.ui.style()).inner_margin(egui::Margin::same(2)).corner_radius(0))
                        .show(|ui| {
                            ui.set_width(width - 4.0);
                            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                            egui::ScrollArea::vertical()
                                .max_height(ITEM_H * 12.0)
                                .auto_shrink([false, true])
                                .scroll_source(egui::scroll_area::ScrollSource { drag: if cfg!(target_os = "android") { egui::scroll_area::DragScroll::Never } else { egui::scroll_area::DragScroll::OnTouch }, ..Default::default() })
                                .show(ui, |ui| {
                                    for (fid, flabel) in FONT_FAMILIES {
                                        let (ir, iresp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ITEM_H), Sense::click());
                                        let is_cur = !mixed && *fid == cur_id;
                                        if is_cur || iresp.hovered() {
                                            let bg = if is_cur { current_pal().selection } else { current_pal().hover };
                                            ui.painter().rect_filled(ir, 0.0, bg);
                                        }
                                        ui.painter().text(Pos2::new(ir.min.x + 6.0, ir.center().y), egui::Align2::LEFT_CENTER, *flabel, FontId::proportional(FONT), current_pal().text);
                                        if iresp.clicked() {
                                            picked_fam = Some(*fid);
                                        }
                                    }
                                });
                        });
                    if let Some(fid) = picked_fam {
                        let mut nf = font.clone();
                        nf.family = format!("rbxasset://fonts/families/{fid}.json");
                        nf.cached_face_id = None;
                        edits.push(Edit::Prop(name.to_string(), Variant::Font(nf)));
                    }
                }
                if open {
                    // Weight enum dropdown sub-row
                    let wkey = format!("{name}.Weight");
                    let (wr, wv, wresp) = Self::cells(p, &wkey);
                    Self::name_text(p, wr, 1.0, "Weight", color, None);
                    let w_on_val = wresp.clicked() && wresp.interact_pointer_pos().is_some_and(|q| q.x >= wv.min.x);
                    Self::value_label(p, wv, font_weight_name(font.weight), color);
                    if !ro {
                        let wid = egui::Id::new(("font_weight_popup", name));
                        if w_on_val {
                            egui::Popup::open_id(p.ui.ctx(), wid);
                        }
                        let mut picked_w: Option<FontWeight> = None;
                        let width = wv.width().max(120.0);
                        egui::Popup::new(wid, p.ui.ctx().clone(), egui::PopupAnchor::Position(wv.left_bottom()), p.ui.layer_id())
                            .kind(egui::PopupKind::Menu)
                            .open_memory(None)
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                            .width(width)
                            .frame(egui::Frame::popup(p.ui.style()).inner_margin(egui::Margin::same(2)).corner_radius(0))
                            .show(|ui| {
                                ui.set_width(width - 4.0);
                                ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                                for (wlabel, fw) in FONT_WEIGHTS {
                                    let (ir, iresp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 19.0), Sense::click());
                                    let is_cur = *fw == font.weight;
                                    if is_cur || iresp.hovered() {
                                        let bg = if is_cur { current_pal().selection } else { current_pal().hover };
                                        ui.painter().rect_filled(ir, 0.0, bg);
                                    }
                                    ui.painter().text(Pos2::new(ir.min.x + 6.0, ir.center().y), egui::Align2::LEFT_CENTER, *wlabel, FontId::proportional(FONT), current_pal().text);
                                    if iresp.clicked() {
                                        picked_w = Some(*fw);
                                    }
                                }
                            });
                        if let Some(fw) = picked_w.filter(|w| *w != font.weight) {
                            let mut nf = font.clone();
                            nf.weight = fw;
                            nf.cached_face_id = None;
                            edits.push(Edit::Prop(name.to_string(), Variant::Font(nf)));
                        }
                    }
                    // Style enum dropdown sub-row
                    let skey = format!("{name}.Style");
                    let (sr, sv, sresp) = Self::cells(p, &skey);
                    Self::name_text(p, sr, 1.0, "Style", color, None);
                    let s_on_val = sresp.clicked() && sresp.interact_pointer_pos().is_some_and(|q| q.x >= sv.min.x);
                    Self::value_label(p, sv, font_style_name(font.style), color);
                    if !ro {
                        let sid = egui::Id::new(("font_style_popup", name));
                        if s_on_val {
                            egui::Popup::open_id(p.ui.ctx(), sid);
                        }
                        let mut picked_s: Option<FontStyle> = None;
                        let width = sv.width().max(110.0);
                        egui::Popup::new(sid, p.ui.ctx().clone(), egui::PopupAnchor::Position(sv.left_bottom()), p.ui.layer_id())
                            .kind(egui::PopupKind::Menu)
                            .open_memory(None)
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                            .width(width)
                            .frame(egui::Frame::popup(p.ui.style()).inner_margin(egui::Margin::same(2)).corner_radius(0))
                            .show(|ui| {
                                ui.set_width(width - 4.0);
                                ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                                for (slabel, fs) in FONT_STYLES {
                                    let (ir, iresp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 19.0), Sense::click());
                                    let is_cur = *fs == font.style;
                                    if is_cur || iresp.hovered() {
                                        let bg = if is_cur { current_pal().selection } else { current_pal().hover };
                                        ui.painter().rect_filled(ir, 0.0, bg);
                                    }
                                    ui.painter().text(Pos2::new(ir.min.x + 6.0, ir.center().y), egui::Align2::LEFT_CENTER, *slabel, FontId::proportional(FONT), current_pal().text);
                                    if iresp.clicked() {
                                        picked_s = Some(*fs);
                                    }
                                }
                            });
                        if let Some(fs) = picked_s.filter(|st| *st != font.style) {
                            let mut nf = font.clone();
                            nf.style = fs;
                            nf.cached_face_id = None;
                            edits.push(Edit::Prop(name.to_string(), Variant::Font(nf)));
                        }
                    }
                }
            }
            Variant::Ref(target_ref) => {
                let shown = if mixed {
                    MIXED_LABEL.to_string()
                } else {
                    self.game
                        .doc
                        .dom
                        .get_by_ref(*target_ref)
                        .map(|i| i.name.clone())
                        .unwrap_or_default()
                };
                let col = if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { current_pal().text };
                Self::value_label(p, v, &shown, col);
                if clicked_value && !ro {
                    let expected_class = rustudio_core::api::get()
                        .and_then(|a| a.lookup(class, name))
                        .filter(|(_, m)| m.value_type_category == "Class")
                        .map(|(_, m)| m.value_type_name.clone());
                    self.props.ref_picker = Some(RefPicker {
                        prop: name.to_string(),
                        expected_class,
                        search: String::new(),
                        focus_search: true,
                    });
                }
            }
            Variant::CFrame(_) | Variant::OptionalCFrame(_) => {
                let cur_xf = cf_of(Some(value.clone())).unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY });
                let shown = if mixed {
                    MIXED_LABEL.to_string()
                } else if matches!(value, Variant::OptionalCFrame(None)) {
                    String::new()
                } else {
                    fmt_v3(cur_xf.pos)
                };
                let col = if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { current_pal().text };
                if !ro && matches!(value, Variant::OptionalCFrame(Some(_))) {
                    let clr_w = 16.0_f32.min(v.width() * 0.35);
                    let clr_rect = Rect::from_min_max(
                        Pos2::new((v.max.x - clr_w).max(v.min.x), v.min.y + 1.0),
                        Pos2::new(v.max.x, v.max.y - 1.0),
                    );
                    let text_rect = Rect::from_min_max(
                        v.min,
                        Pos2::new((clr_rect.min.x - 2.0).max(v.min.x), v.max.y),
                    );
                    Self::value_label(p, text_rect, &shown, col);
                    let clr_resp = p.ui.interact(clr_rect, p.ui.id().with(("opt_cf_clear", name)), Sense::click());
                    if clr_resp.hovered() {
                        p.ui.painter().rect_filled(clr_rect, 2.0, current_pal().hover);
                    }
                    rustudio_engine::ti::paint(
                        p.ui.painter(),
                        Rect::from_center_size(clr_rect.center(), Vec2::splat(10.0)),
                        "x",
                        current_pal().text_muted,
                    );
                    if clr_resp.clicked() {
                        edits.push(Edit::Prop(name.to_string(), Variant::OptionalCFrame(None)));
                    }
                } else {
                    Self::value_label(p, v, &shown, col);
                }
                if open {
                    let cur_ori = cur_xf.orientation_deg();
                    for (part, is_ori, vec_val) in [("Position", false, cur_xf.pos), ("Orientation", true, cur_ori)] {
                        let ckey = format!("{name}.{part}");
                        let sub_open = self.props.open_rows.contains(&ckey);
                        let (cr, cv, cresp) = Self::cells(p, &ckey);
                        Self::name_text(p, cr, 1.0, part, color, Some(sub_open));
                        let c_on_name = cresp.interact_pointer_pos().is_some_and(|q| q.x < cv.min.x);
                        if cresp.clicked() && c_on_name {
                            if !self.props.open_rows.remove(&ckey) {
                                self.props.open_rows.insert(ckey.clone());
                            }
                        }
                        let part_mixed = mixed
                            && sel[1..].iter().any(|&sr| {
                                let Some(c) = self.game.doc.class_of(sr) else { return false };
                                let oxf = cf_of(self.read_prop_value(sr, c.as_str(), name))
                                    .unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY });
                                if is_ori {
                                    (oxf.orientation_deg() - vec_val).abs().max_element() > 1e-2
                                } else {
                                    (oxf.pos - vec_val).abs().max_element() > 1e-3
                                }
                            });
                        let pshown = if part_mixed { MIXED_LABEL.to_string() } else { fmt_v3(vec_val) };
                        let pinit = if part_mixed { "" } else { pshown.as_str() };
                        let pcol = if ro { current_pal().text_dim } else if part_mixed { current_pal().text_muted } else { color };
                        if let Some(t) = self.text_cell_ex(p, &ckey, cv, &pshown, pinit, pcol, ro, cresp.clicked() && !c_on_name) {
                            if let Some(nv) = parse_v3(&t) {
                                edits.push(Edit::CFramePart(name.to_string(), is_ori, nv));
                            }
                        }
                        if sub_open {
                            for (ax_idx, ax_name) in ["X", "Y", "Z"].iter().enumerate() {
                                let akey = format!("{ckey}.{ax_name}");
                                let (ar, av, aresp) = Self::cells(p, &akey);
                                Self::name_text(p, ar, 2.0, ax_name, color, None);
                                let ax_mixed = part_mixed
                                    && sel[1..].iter().any(|&sr| {
                                        let Some(c) = self.game.doc.class_of(sr) else { return false };
                                        let oxf = cf_of(self.read_prop_value(sr, c.as_str(), name))
                                            .unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY });
                                        let ov = if is_ori { oxf.orientation_deg()[ax_idx] } else { oxf.pos[ax_idx] };
                                        (ov - vec_val[ax_idx]).abs() > if is_ori { 1e-2 } else { 1e-3 }
                                    });
                                let ashown = if ax_mixed { MIXED_LABEL.to_string() } else { fmt_num(vec_val[ax_idx] as f64) };
                                let ainit = if ax_mixed { "" } else { ashown.as_str() };
                                let acol = if ro { current_pal().text_dim } else if ax_mixed { current_pal().text_muted } else { color };
                                let a_on_val = aresp.clicked() && aresp.interact_pointer_pos().is_some_and(|q| q.x >= av.min.x);
                                if let Some(t) = self.text_cell_ex(p, &akey, av, &ashown, ainit, acol, ro, a_on_val) {
                                    if let Ok(x) = t.trim().parse::<f32>() {
                                        edits.push(Edit::CFrameAxis(name.to_string(), is_ori, ax_idx, x));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Variant::NumberRange(nr) => {
                let shown = if mixed { MIXED_LABEL.to_string() } else { value_text(&self.game.doc, &value) };
                let init = if mixed { "" } else { shown.as_str() };
                let col = if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { current_pal().text };
                if let Some(t) = self.text_cell_ex(p, name, v, &shown, init, col, ro, clicked_value) {
                    if let Some(nv) = parse_like(&value, &t) {
                        edits.push(Edit::Prop(name.to_string(), nv));
                    }
                }
                if open {
                    for (idx, (fname, fval)) in [("Min", nr.min), ("Max", nr.max)].into_iter().enumerate() {
                        let fkey = format!("{name}.{fname}");
                        let (fr, fv, fresp) = Self::cells(p, &fkey);
                        Self::name_text(p, fr, 1.0, fname, color, None);
                        let fshown = fmt_num(fval as f64);
                        let f_on_val = fresp.clicked() && fresp.interact_pointer_pos().is_some_and(|q| q.x >= fv.min.x);
                        if let Some(t) = self.text_cell_ex(p, &fkey, fv, &fshown, &fshown, color, ro, f_on_val) {
                            if let Ok(x) = t.trim().parse::<f32>() {
                                let next = if idx == 0 {
                                    NumberRange::new(x, nr.max.max(x))
                                } else {
                                    NumberRange::new(nr.min.min(x), x)
                                };
                                edits.push(Edit::Prop(name.to_string(), Variant::NumberRange(next)));
                            }
                        }
                    }
                }
            }
            Variant::Rect(rc) => {
                let shown = if mixed { MIXED_LABEL.to_string() } else { value_text(&self.game.doc, &value) };
                let init = if mixed { "" } else { shown.as_str() };
                let col = if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { current_pal().text };
                if let Some(t) = self.text_cell_ex(p, name, v, &shown, init, col, ro, clicked_value) {
                    if let Some(nv) = parse_like(&value, &t) {
                        edits.push(Edit::Prop(name.to_string(), nv));
                    }
                }
                if open {
                    for (idx, (fname, vec)) in [("Min", rc.min), ("Max", rc.max)].into_iter().enumerate() {
                        let fkey = format!("{name}.{fname}");
                        let fopen = self.props.open_rows.contains(&fkey);
                        let (fr, fv, fresp) = Self::cells(p, &fkey);
                        Self::name_text(p, fr, 1.0, fname, color, Some(fopen));
                        let f_on_name = fresp.interact_pointer_pos().is_some_and(|q| q.x < fv.min.x);
                        if fresp.clicked() && f_on_name {
                            if !self.props.open_rows.remove(&fkey) {
                                self.props.open_rows.insert(fkey.clone());
                            }
                        }
                        let fshown = format!("{}, {}", fmt_num(vec.x as f64), fmt_num(vec.y as f64));
                        if let Some(t) = self.text_cell_ex(p, &fkey, fv, &fshown, &fshown, color, ro, fresp.clicked() && !f_on_name) {
                            if let Some(nums) = parse_nums(&t, 2) {
                                let nv = Vector2::new(nums[0], nums[1]);
                                let next = if idx == 0 { RbxRect::new(nv, rc.max) } else { RbxRect::new(rc.min, nv) };
                                edits.push(Edit::Prop(name.to_string(), Variant::Rect(next)));
                            }
                        }
                        if fopen {
                            for (ax_idx, (ax_name, ax_val)) in [("X", vec.x), ("Y", vec.y)].into_iter().enumerate() {
                                let akey = format!("{fkey}.{ax_name}");
                                let (ar, av, aresp) = Self::cells(p, &akey);
                                Self::name_text(p, ar, 2.0, ax_name, color, None);
                                let ashown = fmt_num(ax_val as f64);
                                let a_on_val = aresp.clicked() && aresp.interact_pointer_pos().is_some_and(|q| q.x >= av.min.x);
                                if let Some(t) = self.text_cell_ex(p, &akey, av, &ashown, &ashown, color, ro, a_on_val) {
                                    if let Ok(x) = t.trim().parse::<f32>() {
                                        let mut nv = vec;
                                        if ax_idx == 0 { nv.x = x; } else { nv.y = x; }
                                        let next = if idx == 0 { RbxRect::new(nv, rc.max) } else { RbxRect::new(rc.min, nv) };
                                        edits.push(Edit::Prop(name.to_string(), Variant::Rect(next)));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Variant::Vector2int16(v2) => {
                let shown = if mixed { MIXED_LABEL.to_string() } else { value_text(&self.game.doc, &value) };
                let init = if mixed { "" } else { shown.as_str() };
                let col = if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { current_pal().text };
                if let Some(t) = self.text_cell_ex(p, name, v, &shown, init, col, ro, clicked_value) {
                    if let Some(nv) = parse_like(&value, &t) {
                        edits.push(Edit::Prop(name.to_string(), nv));
                    }
                }
                if open {
                    for (idx, (ax_name, ax_val)) in [("X", v2.x), ("Y", v2.y)].into_iter().enumerate() {
                        let akey = format!("{name}.{ax_name}");
                        let (ar, av, aresp) = Self::cells(p, &akey);
                        Self::name_text(p, ar, 1.0, ax_name, color, None);
                        let ashown = ax_val.to_string();
                        let a_on_val = aresp.clicked() && aresp.interact_pointer_pos().is_some_and(|q| q.x >= av.min.x);
                        if let Some(t) = self.text_cell_ex(p, &akey, av, &ashown, &ashown, color, ro, a_on_val) {
                            if let Ok(x) = t.trim().parse::<i16>() {
                                let mut next = *v2;
                                if idx == 0 { next.x = x; } else { next.y = x; }
                                edits.push(Edit::Prop(name.to_string(), Variant::Vector2int16(next)));
                            }
                        }
                    }
                }
            }
            Variant::Vector3int16(v3) => {
                let shown = if mixed { MIXED_LABEL.to_string() } else { value_text(&self.game.doc, &value) };
                let init = if mixed { "" } else { shown.as_str() };
                let col = if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { current_pal().text };
                if let Some(t) = self.text_cell_ex(p, name, v, &shown, init, col, ro, clicked_value) {
                    if let Some(nv) = parse_like(&value, &t) {
                        edits.push(Edit::Prop(name.to_string(), nv));
                    }
                }
                if open {
                    for (idx, (ax_name, ax_val)) in [("X", v3.x), ("Y", v3.y), ("Z", v3.z)].into_iter().enumerate() {
                        let akey = format!("{name}.{ax_name}");
                        let (ar, av, aresp) = Self::cells(p, &akey);
                        Self::name_text(p, ar, 1.0, ax_name, color, None);
                        let ashown = ax_val.to_string();
                        let a_on_val = aresp.clicked() && aresp.interact_pointer_pos().is_some_and(|q| q.x >= av.min.x);
                        if let Some(t) = self.text_cell_ex(p, &akey, av, &ashown, &ashown, color, ro, a_on_val) {
                            if let Ok(x) = t.trim().parse::<i16>() {
                                let mut next = *v3;
                                match idx { 0 => next.x = x, 1 => next.y = x, _ => next.z = x }
                                edits.push(Edit::Prop(name.to_string(), Variant::Vector3int16(next)));
                            }
                        }
                    }
                }
            }
            Variant::Faces(faces) => {
                let shown = if mixed { MIXED_LABEL.to_string() } else { fmt_faces(*faces) };
                Self::value_label(p, v, &shown, if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { color });
                if open {
                    for (fname, bit) in [
                        ("Right", Faces::RIGHT),
                        ("Top", Faces::TOP),
                        ("Back", Faces::BACK),
                        ("Left", Faces::LEFT),
                        ("Bottom", Faces::BOTTOM),
                        ("Front", Faces::FRONT),
                    ] {
                        let fkey = format!("{name}.{fname}");
                        let (fr, fv, fresp) = Self::cells(p, &fkey);
                        Self::name_text(p, fr, 1.0, fname, color, None);
                        let checked = faces.contains(bit);
                        let br = Rect::from_min_size(Pos2::new(fv.min.x + 2.0, fv.center().y - 7.0), Vec2::splat(14.0));
                        let painter = p.ui.painter();
                        let pal = current_pal();
                        if checked {
                            painter.rect_filled(br, 3.0, if ro { pal.text_dim } else { pal.accent });
                            rustudio_engine::ti::paint(painter, br.shrink(1.0), "check", pal.text_on_accent);
                        } else {
                            let bg = if ro { pal.panel_alt } else { pal.checkbox_bg };
                            let stroke = if ro { pal.text_dim.gamma_multiply(0.55) } else { pal.border_strong };
                            painter.rect_filled(br, 3.0, bg);
                            painter.rect_stroke(br, 3.0, Stroke::new(1.0, stroke), egui::StrokeKind::Inside);
                        }
                        let on_val = fresp.clicked() && fresp.interact_pointer_pos().is_some_and(|q| q.x >= fv.min.x);
                        if on_val && !ro {
                            let next = Faces::from_bits(faces.bits() ^ bit.bits()).unwrap_or(Faces::empty());
                            edits.push(Edit::Prop(name.to_string(), Variant::Faces(next)));
                        }
                    }
                }
            }
            Variant::Axes(axes) => {
                let shown = if mixed { MIXED_LABEL.to_string() } else { fmt_axes(*axes) };
                Self::value_label(p, v, &shown, if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { color });
                if open {
                    for (aname, bit) in [("X", Axes::X), ("Y", Axes::Y), ("Z", Axes::Z)] {
                        let akey = format!("{name}.{aname}");
                        let (ar, av, aresp) = Self::cells(p, &akey);
                        Self::name_text(p, ar, 1.0, aname, color, None);
                        let checked = axes.contains(bit);
                        let br = Rect::from_min_size(Pos2::new(av.min.x + 2.0, av.center().y - 7.0), Vec2::splat(14.0));
                        let painter = p.ui.painter();
                        let pal = current_pal();
                        if checked {
                            painter.rect_filled(br, 3.0, if ro { pal.text_dim } else { pal.accent });
                            rustudio_engine::ti::paint(painter, br.shrink(1.0), "check", pal.text_on_accent);
                        } else {
                            let bg = if ro { pal.panel_alt } else { pal.checkbox_bg };
                            let stroke = if ro { pal.text_dim.gamma_multiply(0.55) } else { pal.border_strong };
                            painter.rect_filled(br, 3.0, bg);
                            painter.rect_stroke(br, 3.0, Stroke::new(1.0, stroke), egui::StrokeKind::Inside);
                        }
                        let on_val = aresp.clicked() && aresp.interact_pointer_pos().is_some_and(|q| q.x >= av.min.x);
                        if on_val && !ro {
                            let next = Axes::from_bits(axes.bits() ^ bit.bits()).unwrap_or(Axes::empty());
                            edits.push(Edit::Prop(name.to_string(), Variant::Axes(next)));
                        }
                    }
                }
            }
            Variant::Tags(_) | Variant::Attributes(_) => {}
            other if !ro && number_of(other).is_some() && crate::prop_slider::spec_for(class, name).is_some() => {
                let spec = crate::prop_slider::spec_for(class, name).unwrap_or(crate::prop_slider::SliderSpec { min: 0.0, max: 1.0, ticks: 20.0, square: false });
                self.slider_cell(p, name, other, mixed, spec, v, &resp, clicked_value, edits);
            }
            Variant::ContentId(_) | Variant::Content(_) => {
                let is_content = matches!(&value, Variant::Content(_));
                let cur_uri = match &value {
                    Variant::ContentId(c) => c.as_str().to_string(),
                    Variant::Content(c) => c.as_uri().unwrap_or_default().to_string(),
                    _ => String::new(),
                };
                let shown = if mixed { MIXED_LABEL.to_string() } else { cur_uri.clone() };
                let col = if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { current_pal().text };
                if ro {
                    Self::value_label(p, v, &shown, col);
                } else {
                    let btn_w = 22.0_f32.min((v.width() * 0.35).max(18.0));
                    let btn_rect = Rect::from_min_max(
                        Pos2::new((v.max.x - btn_w).max(v.min.x), v.min.y + 1.0),
                        Pos2::new(v.max.x, v.max.y - 1.0),
                    );
                    let text_rect = Rect::from_min_max(
                        v.min,
                        Pos2::new((btn_rect.min.x - 3.0).max(v.min.x), v.max.y),
                    );
                    let btn_resp = p.ui.interact(
                        btn_rect,
                        p.ui.id().with(("asset_picker_btn", name)),
                        Sense::click(),
                    );
                    let pal = current_pal();
                    let btn_bg = if btn_resp.hovered() {
                        pal.card_hover
                    } else {
                        pal.card
                    };
                    let painter = p.ui.painter();
                    painter.rect_filled(btn_rect, 3.0, btn_bg);
                    painter.rect_stroke(
                        btn_rect,
                        3.0,
                        Stroke::new(1.0, pal.border),
                        egui::StrokeKind::Inside,
                    );
                    painter.text(
                        btn_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "...",
                        FontId::proportional(FONT),
                        current_pal().text,
                    );
                    if btn_resp.clicked() {
                        self.props.active_row = Some(name.to_string());
                        self.asset_picker.open_for(
                            sel.to_vec(),
                            class.to_string(),
                            name.to_string(),
                            is_content,
                            if mixed { String::new() } else { cur_uri },
                        );
                    } else {
                        let clicked_text = clicked_value
                            && resp.interact_pointer_pos().is_none_or(|q| !btn_rect.contains(q));
                        let init_uri = if mixed { "" } else { cur_uri.as_str() };
                        if let Some(t) = self.text_cell_ex(p, name, text_rect, &shown, init_uri, col, false, clicked_text) {
                            let trimmed = t.trim().to_string();
                            let next_v = if is_content {
                                Variant::Content(rbx_dom_weak::types::Content::from(trimmed))
                            } else {
                                Variant::ContentId(trimmed.into())
                            };
                            edits.push(Edit::Prop(name.to_string(), next_v));
                        }
                    }
                }
            }
            Variant::String(cur_s) if !ro && (name == "CollisionGroup" || name == "MaterialVariant") => {
                let shown = if mixed { MIXED_LABEL.to_string() } else { cur_s.clone() };
                let col = if mixed { current_pal().text_muted } else { current_pal().text };
                Self::value_label(p, v, &shown, col);
                let popup_id = egui::Id::new(("str_combo_popup", name));
                if clicked_value {
                    egui::Popup::open_id(p.ui.ctx(), popup_id);
                }
                let mut choices: Vec<String> = if name == "CollisionGroup" {
                    let mut list = rustudio_core::collision_groups::CollisionGroups::load_from_doc(&self.game.doc)
                        .names()
                        .to_vec();
                    if !list.iter().any(|g| g == "Default") {
                        list.insert(0, "Default".to_string());
                    }
                    list
                } else {
                    let mut list = vec![String::new()];
                    if let Some(&ms) = self.game.doc.dom.root().children().iter().find(|&&r| {
                        self.game.doc.dom.get_by_ref(r).is_some_and(|i| i.class == "MaterialService")
                    }) {
                        if let Some(ms_inst) = self.game.doc.dom.get_by_ref(ms) {
                            for &ch in ms_inst.children() {
                                if let Some(inst) = self.game.doc.dom.get_by_ref(ch) {
                                    if inst.class == "MaterialVariant" && !inst.name.is_empty() && !list.contains(&inst.name) {
                                        list.push(inst.name.clone());
                                    }
                                }
                            }
                        }
                    }
                    list
                };
                if !cur_s.is_empty() && !choices.contains(cur_s) {
                    choices.push(cur_s.clone());
                }
                let pop_w = v.width().max(110.0);
                egui::Popup::new(popup_id, p.ui.ctx().clone(), egui::PopupAnchor::Position(v.left_bottom()), p.ui.layer_id())
                    .kind(egui::PopupKind::Menu)
                    .open_memory(None)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                    .width(pop_w)
                    .frame(egui::Frame::popup(p.ui.style()).inner_margin(egui::Margin::same(2)).corner_radius(0))
                    .show(|ui| {
                        ui.set_width(pop_w - 4.0);
                        ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                        egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                            for opt in &choices {
                                let label = if opt.is_empty() { "(None)" } else { opt.as_str() };
                                let (ir, iresp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 19.0), Sense::click());
                                let is_cur = !mixed && opt == cur_s;
                                if is_cur || iresp.hovered() {
                                    let bg = if is_cur { current_pal().selection } else { current_pal().hover };
                                    ui.painter().rect_filled(ir, 0.0, bg);
                                }
                                ui.painter().text(
                                    Pos2::new(ir.min.x + 6.0, ir.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    label,
                                    FontId::proportional(FONT),
                                    current_pal().text,
                                );
                                if iresp.clicked() {
                                    edits.push(Edit::Prop(name.to_string(), Variant::String(opt.clone())));
                                }
                            }
                        });
                    });
            }
            other => {
                let shown = if mixed { MIXED_LABEL.to_string() } else { value_text(&self.game.doc, other) };
                let init = if mixed {
                    ""
                } else if let Variant::String(raw) = other {
                    raw.as_str()
                } else {
                    shown.as_str()
                };
                let col = if ro { current_pal().text_dim } else if mixed { current_pal().text_muted } else { current_pal().text };
                let editable = !ro
                    && matches!(
                        other,
                        Variant::String(_)
                            | Variant::Int32(_)
                            | Variant::Int64(_)
                            | Variant::Float32(_)
                            | Variant::Float64(_)
                            | Variant::Vector2(_)
                            | Variant::Vector2int16(_)
                            | Variant::Vector3int16(_)
                            | Variant::NumberRange(_)
                            | Variant::Rect(_)
                            | Variant::Ray(_)
                            | Variant::Region3int16(_)
                            | Variant::SecurityCapabilities(_)
                            | Variant::ContentId(_)
                            | Variant::Content(_)
                    );
                if let Some(t) = self.text_cell_ex(p, name, v, &shown, init, col, ro, clicked_value && editable) {
                    if let Some(nv) = parse_like(other, &t) {
                        if name == "Name" {
                            edits.push(Edit::Prop("Name".into(), nv));
                        } else {
                            edits.push(Edit::Prop(name.to_string(), nv));
                        }
                    }
                }
            }
        }
        if audio_content_row && !audio_folded && self.game.doc.selection.len() == 1 {
            self.audio_preview_row(p, first);
        }
    }

    /// Studio 0.748's indented `Preview` child row under `Asset -> AudioContent`
    /// for `Sound` and `AudioPlayer`: green Play / yellow Pause toggle button +
    /// interactive horizontal scrubber track (`0 .. TimeLength`).
    fn audio_preview_row(&mut self, p: &mut Painter, r: Ref) {
        let (row_rect, v, _) = Self::cells(p, "AudioContent.Preview");
        self.props.row_rects.insert("Preview".to_string(), row_rect);
        Self::name_text(p, row_rect, 1.0, "Preview", current_pal().text, None);
        self.props.drawn.push("Preview".to_string());

        let edit = self.game.play.is_none();
        let (playing, pos, len) = self.game.edit_audio.preview_state(r);
        let btn = Rect::from_min_size(Pos2::new(v.min.x + 1.0, v.center().y - 9.0), Vec2::splat(18.0));
        let slider = Rect::from_min_max(Pos2::new(btn.max.x + 6.0, v.min.y + 1.0), Pos2::new(v.max.x, v.max.y - 1.0));
        self.ui_rects.insert("props.audio_preview_btn", btn);
        self.ui_rects.insert("props.audio_preview_slider", slider);

        let btn_resp = p.ui.interact(
            btn,
            p.ui.id().with(("audio_preview_btn", r)),
            if edit { Sense::click() } else { Sense::hover() },
        );
        let painter = p.ui.painter().clone();
        let pal = current_pal();
        if edit && btn_resp.hovered() {
            painter.rect_filled(btn, 3.0, pal.hover);
        }
        if playing {
            let yellow = pal.warning;
            let edge = Stroke::new(1.0, pal.border);
            let c = btn.center();
            let left_bar = Rect::from_min_size(Pos2::new(c.x - 4.5, c.y - 5.0), Vec2::new(3.5, 10.0));
            let right_bar = Rect::from_min_size(Pos2::new(c.x + 1.0, c.y - 5.0), Vec2::new(3.5, 10.0));
            for bar in [left_bar, right_bar] {
                painter.rect_filled(bar, 0.5, yellow);
                painter.rect_stroke(bar, 0.5, edge, egui::StrokeKind::Outside);
            }
        } else {
            let green = if edit && len > 0.0 {
                pal.success
            } else {
                pal.text_dim
            };
            let c = btn.center();
            painter.add(egui::Shape::convex_polygon(
                vec![
                    Pos2::new(c.x - 4.0, c.y - 5.0),
                    Pos2::new(c.x + 5.0, c.y),
                    Pos2::new(c.x - 4.0, c.y + 5.0),
                ],
                green,
                Stroke::new(1.0, pal.border),
            ));
        }
        if edit && btn_resp.clicked() {
            self.game.edit_audio_preview_toggle(r);
        }

        if slider.width() > 16.0 {
            let frac = if len > 0.0 { (pos / len).clamp(0.0, 1.0) } else { 0.0 };
            crate::prop_slider::paint_slider(&painter, slider, frac);
            let sresp = p.ui.interact(
                slider,
                p.ui.id().with(("audio_preview_slider", r)),
                if edit && len > 0.0 { Sense::click_and_drag() } else { Sense::hover() },
            );
            if edit && len > 0.0 && (sresp.clicked() || sresp.dragged() || sresp.drag_started()) {
                if let Some(q) = sresp.interact_pointer_pos() {
                    let seek = crate::prop_slider::fraction_at(slider, q.x) * len;
                    self.game.edit_audio_preview_seek(r, seek);
                }
            }
        }
        if playing {
            p.ui.ctx().request_repaint();
        }
    }

    /// A ranged number (crate::prop_slider): the value as text, and, while
    /// the row is hovered or picked, Studio's spin box and slider. Dragging
    /// the slider updates the selection live and is one undo step.
    #[allow(clippy::too_many_arguments)]
    fn slider_cell(
        &mut self,
        p: &mut Painter,
        name: &str,
        value: &Variant,
        mixed: bool,
        spec: crate::prop_slider::SliderSpec,
        v: Rect,
        resp: &egui::Response,
        clicked_value: bool,
        edits: &mut Vec<Edit>,
    ) {
        use crate::prop_slider as ps;
        let cur = number_of(value).unwrap_or(0.0);
        let dragging = self.props.slider_drag.as_ref().is_some_and(|d| d.prop == name);
        if clicked_value {
            self.props.active_row = Some(name.to_string());
        }
        let editing = self.props.editing.as_ref().is_some_and(|(k, _)| k == name);
        // The pointer over the row (a press on the slider takes the row's
        // own hover away, so ask the pointer), a drag, typing, or picked.
        let over = p.ui.ctx().pointer_latest_pos().is_some_and(|q| resp.rect.contains(q));
        let held = p.ui.ctx().is_being_dragged(p.ui.id().with(("slider", name)));
        let shown = cfg!(target_os = "android") || over || held || dragging || editing || self.props.active_row.as_deref() == Some(name);
        if !shown {
            if mixed {
                Self::value_label(p, v, MIXED_LABEL, current_pal().text_muted);
            } else {
                Self::value_label(p, v, &fmt_num(cur), current_pal().text);
            }
            return;
        }
        // Studio's editor fills the value cell from the divider.
        let cell = Rect::from_min_max(Pos2::new(v.min.x - 4.0, v.min.y + 1.0), Pos2::new(v.max.x + 4.0, v.max.y));
        let spin = Rect::from_min_size(cell.min, Vec2::new(ps::SPIN_W.min(cell.width() * 0.5), cell.height()));
        let slider = Rect::from_min_max(Pos2::new(spin.max.x + 2.0, cell.min.y), cell.max);
        self.ui_rects.insert("props.slider", slider);
        self.ui_rects.insert("props.spin", spin);
        let painter = p.ui.painter().clone();
        painter.rect_filled(cell, 0.0, current_pal().input_bg);
        let arrows = Rect::from_min_max(Pos2::new(spin.max.x - 12.0, spin.min.y), spin.max);
        let up = Rect::from_min_max(arrows.min, Pos2::new(arrows.max.x, arrows.center().y));
        let down = Rect::from_min_max(Pos2::new(arrows.min.x, arrows.center().y), arrows.max);
        rustudio_engine::ti::paint(&painter, Rect::from_center_size(up.center() + Vec2::new(0.0, 1.5), Vec2::splat(9.0)), "chevron-up", current_pal().text);
        rustudio_engine::ti::paint(&painter, Rect::from_center_size(down.center() - Vec2::new(0.0, 1.5), Vec2::splat(9.0)), "chevron-down", current_pal().text);
        let text_rect = Rect::from_min_max(spin.min + Vec2::new(4.0, 0.0), Pos2::new(arrows.min.x - 2.0, spin.max.y));
        let on_text = resp.interact_pointer_pos().is_some_and(|q| text_rect.contains(q));
        let num_str = fmt_num(cur);
        let shown_txt = if mixed { MIXED_LABEL } else { num_str.as_str() };
        let init_txt = if mixed { "" } else { num_str.as_str() };
        let txt_col = if mixed { current_pal().text_muted } else { current_pal().text };
        if let Some(t) = self.text_cell_ex(p, name, text_rect, shown_txt, init_txt, txt_col, false, clicked_value && on_text) {
            if let Some(nv) = parse_like(value, &t) {
                edits.push(Edit::Prop(name.to_string(), nv));
            }
        }
        // Arrows: one step (the slider's tick) up or down.
        for (rect, dir, key) in [(up, 1.0, "up"), (down, -1.0, "down")] {
            if p.ui.interact(rect, p.ui.id().with(("spin", name, key)), Sense::click()).clicked() {
                edits.push(Edit::Prop(name.to_string(), number_like(value, spec.nudge(cur, dir))));
                self.props.active_row = Some(name.to_string());
            }
        }
        ps::paint_slider(&painter, slider, spec.fraction(cur));
        let sresp = p.ui.interact(slider, p.ui.id().with(("slider", name)), Sense::click_and_drag());
        if sresp.drag_started() {
            let prop_u = ustr(name);
            let originals = self.game
                .doc
                .selection
                .iter()
                .filter_map(|r| {
                    let inst = self.game.doc.dom.get_by_ref(*r)?;
                    if !has_prop(inst.class.as_str(), name) {
                        return None;
                    }
                    Some((*r, inst.properties.get(&prop_u).cloned()))
                })
                .collect();
            self.props.slider_drag = Some(SliderDrag { prop: name.to_string(), originals });
            self.props.active_row = Some(name.to_string());
        }
        if let Some(q) = sresp.interact_pointer_pos().filter(|_| sresp.dragged() || sresp.drag_started()) {
            let nv = spec.value_at(ps::fraction_at(slider, q.x));
            if mixed || (nv - cur).abs() > 1e-9 {
                let refs: Vec<Ref> = self.props.slider_drag.as_ref().map(|d| d.originals.iter().map(|(r, _)| *r).collect()).unwrap_or_default();
                for r in refs {
                    self.game.doc.set_prop_live(r, ustr(name), number_like(value, nv));
                }
            }
        }
        if sresp.drag_stopped() {
            if let Some(d) = self.props.slider_drag.take() {
                let prop_u = ustr(name);
                let changes: Vec<_> = d
                    .originals
                    .into_iter()
                    .filter_map(|(r, old)| {
                        let new = self.game.doc.dom.get_by_ref(r)?.properties.get(&prop_u).cloned()?;
                        (old.as_ref() != Some(&new)).then(|| (r, prop_u, old, new))
                    })
                    .collect();
                if !changes.is_empty() {
                    self.game.doc.record_props(&format!("Set {name}"), changes);
                }
            }
        } else if sresp.clicked() {
            if let Some(q) = sresp.interact_pointer_pos() {
                edits.push(Edit::Prop(name.to_string(), number_like(value, spec.value_at(ps::fraction_at(slider, q.x)))));
            }
        }
    }

    /// Opens Studio's Select Color dialog for `prop` on the selection.
    pub fn open_color_dialog(&mut self, prop: &str, rgb: [u8; 3]) {
        self.props.color_dialog_attr = None;
        let prop_u = ustr(prop);
        let mut was_unset = HashSet::new();
        let originals = self
            .game
            .doc
            .selection
            .iter()
            .filter_map(|&r| {
                let class = self.game.doc.class_of(r)?;
                let v = self.read_prop_value(r, class.as_str(), prop)?;
                if self.game.doc.dom.get_by_ref(r).is_some_and(|i| !i.properties.contains_key(&prop_u)) {
                    was_unset.insert(r);
                }
                Some((r, v))
            })
            .collect();
        self.props.color_dialog_was_unset = was_unset;
        self.props.color_dialog = Some(crate::color_editors::ColorDialog::new(prop, originals, rgb, self.game.frame_no));
    }

    pub fn open_attr_color_dialog(&mut self, attr_key: &str, rgb: [u8; 3]) {
        self.props.color_dialog_attr = Some(attr_key.to_string());
        let attr_u = ustr("Attributes");
        let mut was_unset = HashSet::new();
        let originals = self
            .game
            .doc
            .selection
            .iter()
            .map(|&r| {
                if self.game.doc.dom.get_by_ref(r).is_some_and(|i| !i.properties.contains_key(&attr_u)) {
                    was_unset.insert(r);
                }
                let attrs = match self.game.doc.prop(r, "Attributes") {
                    Some(Variant::Attributes(a)) => Variant::Attributes(a),
                    _ => Variant::Attributes(Attributes::new()),
                };
                (r, attrs)
            })
            .collect();
        self.props.color_dialog_was_unset = was_unset;
        self.props.color_dialog = Some(crate::color_editors::ColorDialog::new("Attributes", originals, rgb, self.game.frame_no));
    }

    pub fn open_color_seq_dialog(&mut self, prop: &str, attr_key: Option<String>, initial: ColorSequence) {
        let target_prop = if attr_key.is_some() { "Attributes" } else { prop };
        let prop_u = ustr(target_prop);
        let mut was_unset = HashSet::new();
        let originals: Vec<(Ref, Variant)> = self
            .game
            .doc
            .selection
            .iter()
            .filter_map(|&r| {
                let v = if attr_key.is_some() {
                    match self.game.doc.prop(r, "Attributes") {
                        Some(Variant::Attributes(a)) => Variant::Attributes(a),
                        _ => Variant::Attributes(Attributes::new()),
                    }
                } else {
                    let class = self.game.doc.class_of(r)?;
                    self.read_prop_value(r, class.as_str(), prop)?
                };
                if self.game.doc.dom.get_by_ref(r).is_some_and(|i| !i.properties.contains_key(&prop_u)) {
                    was_unset.insert(r);
                }
                Some((r, v))
            })
            .collect();
        self.props.color_seq_was_unset = was_unset;
        self.props.color_seq_dialog = Some(crate::sequence_editors::ColorSequenceDialog::new(
            target_prop,
            attr_key,
            originals,
            initial,
            self.game.frame_no,
        ));
    }

    pub fn open_number_seq_dialog(
        &mut self,
        prop: &str,
        attr_key: Option<String>,
        spec: crate::sequence_editors::NumberSeqSpec,
        initial: NumberSequence,
    ) {
        let target_prop = if attr_key.is_some() { "Attributes" } else { prop };
        let prop_u = ustr(target_prop);
        let mut was_unset = HashSet::new();
        let originals: Vec<(Ref, Variant)> = self
            .game
            .doc
            .selection
            .iter()
            .filter_map(|&r| {
                let v = if attr_key.is_some() {
                    match self.game.doc.prop(r, "Attributes") {
                        Some(Variant::Attributes(a)) => Variant::Attributes(a),
                        _ => Variant::Attributes(Attributes::new()),
                    }
                } else {
                    let class = self.game.doc.class_of(r)?;
                    self.read_prop_value(r, class.as_str(), prop)?
                };
                if self.game.doc.dom.get_by_ref(r).is_some_and(|i| !i.properties.contains_key(&prop_u)) {
                    was_unset.insert(r);
                }
                Some((r, v))
            })
            .collect();
        self.props.number_seq_was_unset = was_unset;
        self.props.number_seq_dialog = Some(crate::sequence_editors::NumberSequenceDialog::new(
            target_prop,
            attr_key,
            spec,
            originals,
            initial,
            self.game.frame_no,
        ));
    }

    /// The BrickColor popup and the Select Color dialog, when open.
    fn color_editors_ui(&mut self, ctx: &egui::Context, edits: &mut Vec<Edit>) {
        use crate::color_editors::{brick_popup_ui, color_dialog_ui, BrickPick, DialogOut};
        if let Some(mut pop) = self.props.brick_popup.take() {
            let first = self.game.doc.selection.first().copied();
            let attr_key = self.props.brick_popup_attr.clone();
            let brick_of = |r: Ref| {
                if let Some(ref ak) = attr_key {
                    if let Some(Variant::Attributes(attrs)) = self.game.doc.prop(r, "Attributes") {
                        if let Some(Variant::BrickColor(b)) = attrs.get(ak.as_str()) {
                            return Some(*b);
                        }
                    }
                    return None;
                }
                match self.game.doc.prop(r, &pop.prop) {
                    Some(Variant::BrickColor(b)) => Some(b),
                    _ => match self.game.doc.prop(r, "Color") {
                        Some(Variant::Color3uint8(c)) => Some(nearest_brick([c.r, c.g, c.b])),
                        _ => None,
                    },
                }
            };
            let current = first.and_then(|r| brick_of(r)).filter(|&b| {
                self.game.doc.selection.iter().skip(1).all(|&r| brick_of(r) == Some(b))
            });
            self.ui_rects.insert("brick.popup", Rect::from_min_size(crate::color_editors::popup_origin(ctx, &pop), crate::color_editors::POPUP_SIZE));
            match brick_popup_ui(ctx, &mut pop, current, self.game.frame_no) {
                BrickPick::None => self.props.brick_popup = Some(pop),
                BrickPick::Close => { self.props.brick_popup_attr = None; }
                BrickPick::Picked(b) => {
                    if let Some(attr_k) = self.props.brick_popup_attr.take() {
                        edits.push(Edit::SetAttr(attr_k, Variant::BrickColor(b)));
                    } else {
                        edits.push(Edit::Prop(pop.prop.clone(), Variant::BrickColor(b)));
                    }
                }
                BrickPick::MoreColors => {
                    let rgb = current.map(rustudio_render::scene::brick_rgb).unwrap_or([163, 162, 165]);
                    if let Some(attr_k) = self.props.brick_popup_attr.take() {
                        self.open_attr_color_dialog(&attr_k, rgb);
                    } else {
                        let prop = if first.and_then(|r| self.game.doc.class_of(r)).is_some_and(|c| doc::is_a(&c, "BasePart")) { "Color" } else { pop.prop.as_str() };
                        let prop = prop.to_string();
                        self.open_color_dialog(&prop, rgb);
                    }
                }
            }
        }
        if let Some(mut d) = self.props.color_dialog.take() {
            self.ui_rects.insert("color.dialog", Rect::from_min_size(crate::color_editors::dialog_origin(ctx), crate::color_editors::DIALOG_SIZE));
            let mut custom = self.props.custom_colors;
            let out = color_dialog_ui(ctx, &mut d, &mut custom, self.game.frame_no);
            self.props.custom_colors = custom;
            let attr_key = self.props.color_dialog_attr.clone();
            let make_val = |old: &Variant, c: [u8; 3]| -> Variant {
                if let Some(ref key) = attr_key {
                    let mut attrs = match old {
                        Variant::Attributes(a) => a.clone(),
                        _ => Attributes::new(),
                    };
                    let prev = attrs.get(key.as_str()).cloned().unwrap_or(Variant::Color3(Color3::new(1.0, 1.0, 1.0)));
                    attrs.insert(key.clone(), color_variant(&prev, c));
                    Variant::Attributes(attrs)
                } else {
                    color_variant(old, c)
                }
            };
            match out {
                DialogOut::None => self.props.color_dialog = Some(d),
                DialogOut::Changed(c) => {
                    for (r, old) in &d.originals {
                        self.game.doc.set_prop_live(*r, ustr(&d.prop), make_val(old, c));
                    }
                    self.props.color_dialog = Some(d);
                }
                DialogOut::Ok => {
                    let label = match &attr_key {
                        Some(k) => format!("Set Attribute {k}"),
                        None => format!("Set {}", d.prop),
                    };
                    let prop_u = ustr(&d.prop);
                    let mut changes: Vec<(Ref, rbx_dom_weak::Ustr, Option<Variant>, Variant)> = Vec::new();
                    for (r, old) in &d.originals {
                        let prev = if self.props.color_dialog_was_unset.contains(r) { None } else { Some(old.clone()) };
                        changes.push((*r, prop_u, prev, make_val(old, d.rgb)));
                        if attr_key.is_none()
                            && d.prop == "Color"
                            && self.game.doc.class_of(*r).is_some_and(|c| doc::is_a(&c, "BasePart"))
                        {
                            if let Some(old_bc) = self.game.doc.dom.get_by_ref(*r).and_then(|i| i.properties.get(&ustr("BrickColor")).cloned()) {
                                changes.push((*r, ustr("BrickColor"), Some(old_bc), Variant::BrickColor(nearest_brick(d.rgb))));
                            }
                        }
                    }
                    for (r, n, _, v) in &changes {
                        self.game.doc.set_prop_live(*r, *n, v.clone());
                    }
                    self.game.doc.record_props(&label, changes);
                    self.props.color_dialog_attr = None;
                    self.props.color_dialog_was_unset.clear();
                }
                DialogOut::Cancel => {
                    let prop_u = ustr(&d.prop);
                    for (r, old) in &d.originals {
                        if self.props.color_dialog_was_unset.contains(r) {
                            if let Some(inst) = self.game.doc.dom.get_by_ref_mut(*r) {
                                inst.properties.remove(&prop_u);
                                self.game.doc.mark_prop(*r, prop_u);
                            }
                        } else {
                            self.game.doc.set_prop_live(*r, prop_u, old.clone());
                        }
                    }
                    self.props.color_dialog_attr = None;
                    self.props.color_dialog_was_unset.clear();
                }
            }
        }
        if let Some(mut d) = self.props.color_seq_dialog.take() {
            use crate::sequence_editors::{color_sequence_dialog_ui, ColorSeqOut};
            let out = color_sequence_dialog_ui(ctx, &mut d, self.game.frame_no);
            let make_val = |old: &Variant, seq: &ColorSequence| -> Variant {
                if let Some(ref key) = d.attr_key {
                    let mut attrs = match old {
                        Variant::Attributes(a) => a.clone(),
                        _ => Attributes::new(),
                    };
                    attrs.insert(key.clone(), Variant::ColorSequence(seq.clone()));
                    Variant::Attributes(attrs)
                } else {
                    Variant::ColorSequence(seq.clone())
                }
            };
            match out {
                ColorSeqOut::None => self.props.color_seq_dialog = Some(d),
                ColorSeqOut::Changed(seq) => {
                    for (r, old) in &d.originals {
                        self.game.doc.set_prop_live(*r, ustr(&d.prop), make_val(old, &seq));
                    }
                    self.props.color_seq_dialog = Some(d);
                }
                ColorSeqOut::Ok(seq) => {
                    let label = match &d.attr_key {
                        Some(k) => format!("Set Attribute {k}"),
                        None => format!("Set {}", d.prop),
                    };
                    let prop_u = ustr(&d.prop);
                    let changes: Vec<_> = d
                        .originals
                        .iter()
                        .map(|(r, old)| {
                            let prev = if self.props.color_seq_was_unset.contains(r) { None } else { Some(old.clone()) };
                            (*r, prop_u, prev, make_val(old, &seq))
                        })
                        .collect();
                    for (r, n, _, v) in &changes {
                        self.game.doc.set_prop_live(*r, *n, v.clone());
                    }
                    self.game.doc.record_props(&label, changes);
                    self.props.color_seq_was_unset.clear();
                }
                ColorSeqOut::Cancel => {
                    let prop_u = ustr(&d.prop);
                    for (r, old) in &d.originals {
                        if self.props.color_seq_was_unset.contains(r) {
                            if let Some(inst) = self.game.doc.dom.get_by_ref_mut(*r) {
                                inst.properties.remove(&prop_u);
                                self.game.doc.mark_prop(*r, prop_u);
                            }
                        } else {
                            self.game.doc.set_prop_live(*r, prop_u, old.clone());
                        }
                    }
                    self.props.color_seq_was_unset.clear();
                }
            }
        }
        if let Some(mut d) = self.props.number_seq_dialog.take() {
            use crate::sequence_editors::{number_sequence_dialog_ui, NumberSeqOut};
            let out = number_sequence_dialog_ui(ctx, &mut d, self.game.frame_no);
            let make_val = |old: &Variant, seq: &NumberSequence| -> Variant {
                if let Some(ref key) = d.attr_key {
                    let mut attrs = match old {
                        Variant::Attributes(a) => a.clone(),
                        _ => Attributes::new(),
                    };
                    attrs.insert(key.clone(), Variant::NumberSequence(seq.clone()));
                    Variant::Attributes(attrs)
                } else {
                    Variant::NumberSequence(seq.clone())
                }
            };
            match out {
                NumberSeqOut::None => self.props.number_seq_dialog = Some(d),
                NumberSeqOut::Changed(seq) => {
                    for (r, old) in &d.originals {
                        self.game.doc.set_prop_live(*r, ustr(&d.prop), make_val(old, &seq));
                    }
                    self.props.number_seq_dialog = Some(d);
                }
                NumberSeqOut::Ok(seq) => {
                    let label = match &d.attr_key {
                        Some(k) => format!("Set Attribute {k}"),
                        None => format!("Set {}", d.prop),
                    };
                    let prop_u = ustr(&d.prop);
                    let changes: Vec<_> = d
                        .originals
                        .iter()
                        .map(|(r, old)| {
                            let prev = if self.props.number_seq_was_unset.contains(r) { None } else { Some(old.clone()) };
                            (*r, prop_u, prev, make_val(old, &seq))
                        })
                        .collect();
                    for (r, n, _, v) in &changes {
                        self.game.doc.set_prop_live(*r, *n, v.clone());
                    }
                    self.game.doc.record_props(&label, changes);
                    self.props.number_seq_was_unset.clear();
                }
                NumberSeqOut::Cancel => {
                    let prop_u = ustr(&d.prop);
                    for (r, old) in &d.originals {
                        if self.props.number_seq_was_unset.contains(r) {
                            if let Some(inst) = self.game.doc.dom.get_by_ref_mut(*r) {
                                inst.properties.remove(&prop_u);
                                self.game.doc.mark_prop(*r, prop_u);
                            }
                        } else {
                            self.game.doc.set_prop_live(*r, prop_u, old.clone());
                        }
                    }
                    self.props.number_seq_was_unset.clear();
                }
            }
        }
    }

    /// Searchable `Order::Foreground` modal picker for `Variant::Ref` properties
    /// (including `Parent`, preventing self/descendant reparenting).
    fn ref_picker_ui(&mut self, ctx: &egui::Context, sel: &[Ref], edits: &mut Vec<Edit>) {
        let Some(mut picker) = self.props.ref_picker.take() else {
            return;
        };
        let is_parent = picker.prop == "Parent";
        let mut forbidden: HashSet<Ref> = HashSet::new();
        if is_parent {
            for &r in sel {
                forbidden.insert(r);
                for desc in self.game.doc.dom.descendants_of(r) {
                    forbidden.insert(desc.referent());
                }
            }
        }
        let screen = ctx.content_rect();
        let w = 320.0_f32.min(screen.width() - 24.0).max(200.0);
        let h = 360.0_f32.min(screen.height() - 48.0).max(180.0);
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut picked: Option<Ref> = None;

        let backdrop = egui::Area::new(egui::Id::new("prop_ref_picker_backdrop"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (_, bresp) = ui.allocate_exact_size(screen.size(), Sense::click_and_drag());
                ui.painter().rect_filled(screen, 0.0, current_pal().overlay_scrim);
                if bresp.clicked() {
                    close = true;
                }
            });
        let backdrop_layer = backdrop.response.layer_id;

        let origin = Pos2::new(
            (screen.center().x - w * 0.5).round().max(screen.min.x + 8.0),
            (screen.center().y - h * 0.5).round().max(screen.min.y + 8.0),
        );
        egui::Area::new(egui::Id::new("prop_ref_picker"))
            .order(egui::Order::Foreground)
            .constrain_to(screen)
            .fixed_pos(origin)
            .show(ctx, |ui| {
                let dialog_layer = ui.layer_id();
                ui.ctx().memory_mut(|m| m.areas_mut().set_sublayer(backdrop_layer, dialog_layer));
                let pal = current_pal();
                egui::Frame::new()
                    .fill(pal.popup_bg)
                    .stroke(Stroke::new(1.0, pal.border))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(w - 20.0);
                        ui.set_height(h - 20.0);
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(format!("Select {}", picker.prop)).strong().color(current_pal().text));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("Close").clicked() {
                                    close = true;
                                }
                            });
                        });
                        ui.add_space(6.0);
                        let te = ui.add(
                            egui::TextEdit::singleline(&mut picker.search)
                                .hint_text("Search instances...")
                                .desired_width(f32::INFINITY),
                        );
                        if picker.focus_search && !cfg!(target_os = "android") {
                            te.request_focus();
                            picker.focus_search = false;
                        }
                        ui.add_space(6.0);
                        if !is_parent && ui.button("(None)").clicked() {
                            picked = Some(Ref::none());
                            close = true;
                        }
                        ui.add_space(4.0);
                        let q = picker.search.trim().to_lowercase();
                        let root = self.game.doc.dom.root_ref();
                        let mut candidates: Vec<(Ref, String, String)> = Vec::new();
                        for inst in self.game.doc.dom.descendants_of(root) {
                            let r = inst.referent();
                            if is_parent && forbidden.contains(&r) {
                                continue;
                            }
                            if let Some(ref want) = picker.expected_class {
                                if !is_parent && !doc::is_a(inst.class.as_str(), want) {
                                    continue;
                                }
                            }
                            if !q.is_empty()
                                && !inst.name.to_lowercase().contains(&q)
                                && !inst.class.to_lowercase().contains(&q)
                            {
                                continue;
                            }
                            candidates.push((r, inst.name.clone(), inst.class.to_string()));
                            if candidates.len() >= 250 {
                                break;
                            }
                        }
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .scroll_source(egui::scroll_area::ScrollSource { drag: if cfg!(target_os = "android") { egui::scroll_area::DragScroll::Never } else { egui::scroll_area::DragScroll::OnTouch }, ..Default::default() })
                            .show(ui, |ui| {
                                for (r, iname, iclass) in &candidates {
                                    let label = format!("{iname} ({iclass})");
                                    if ui.selectable_label(false, label).clicked() {
                                        picked = Some(*r);
                                        close = true;
                                    }
                                }
                            });
                    });
            });

        if let Some(target) = picked {
            if is_parent {
                if target.is_some() {
                    edits.push(Edit::Reparent(target));
                }
            } else {
                edits.push(Edit::Prop(picker.prop.clone(), Variant::Ref(target)));
            }
        }
        if !close {
            self.props.ref_picker = Some(picker);
        }
    }

    /// A CFrame row with Position and Orientation under it (Studio's Transform / Pivot rows).
    fn frame_rows(&mut self, p: &mut Painter, sel: &[Ref], first: Ref, label: &str, f: Frame, edits: &mut Vec<Edit>) {
        let xf = self.frame_value(first, f).unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY });
        let first_ori = xf.orientation_deg();
        let mut pos_mixed = false;
        let mut ori_mixed = false;
        if sel.len() > 1 {
            for &sr in &sel[1..] {
                let oxf = self.frame_value(sr, f).unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY });
                if (oxf.pos - xf.pos).abs().max_element() > 1e-3 {
                    pos_mixed = true;
                }
                if (oxf.orientation_deg() - first_ori).abs().max_element() > 1e-2 {
                    ori_mixed = true;
                }
                if pos_mixed && ori_mixed {
                    break;
                }
            }
        }
        let (r, _, resp) = Self::cells(p, label);
        let folded = self.props.open_rows.contains(&format!("fold:{label}"));
        Self::name_text(p, r, 0.0, label, current_pal().text, Some(!folded));
        self.props.drawn.push(label.to_string());
        if resp.clicked() {
            let k = format!("fold:{label}");
            if !self.props.open_rows.remove(&k) {
                self.props.open_rows.insert(k);
            }
        }
        if folded {
            return;
        }
        for (part, is_ori, value, is_mixed) in [("Position", false, xf.pos, pos_mixed), ("Orientation", true, first_ori, ori_mixed)] {
            let key = format!("{label}.{part}");
            let sub_open = self.props.open_rows.contains(&key);
            let (r, v, resp) = Self::cells(p, &key);
            Self::name_text(p, r, 1.0, part, current_pal().text, Some(sub_open));
            let on_name = resp.interact_pointer_pos().is_some_and(|q| q.x < v.min.x);
            if resp.clicked() && on_name {
                if !self.props.open_rows.remove(&key) {
                    self.props.open_rows.insert(key.clone());
                }
            }
            let on_value = resp.interact_pointer_pos().is_some_and(|q| q.x >= v.min.x);
            let shown = if is_mixed { MIXED_LABEL.to_string() } else { fmt_v3(value) };
            let init = if is_mixed { "" } else { shown.as_str() };
            let col = if is_mixed { current_pal().text_muted } else { current_pal().text };
            if let Some(t) = self.text_cell_ex(p, &key, v, &shown, init, col, false, resp.clicked() && on_value) {
                if let Some(n) = parse_v3(&t) {
                    let (pos, ori) = if !is_ori { (Some(n), None) } else { (None, Some(n)) };
                    edits.push(Edit::Frame(f, pos, ori));
                }
            }
            if sub_open {
                for (ax_idx, ax_name) in ["X", "Y", "Z"].iter().enumerate() {
                    let akey = format!("{key}.{ax_name}");
                    let (ar, av, aresp) = Self::cells(p, &akey);
                    Self::name_text(p, ar, 2.0, ax_name, current_pal().text, None);
                    let ax_mixed = is_mixed
                        && sel[1..].iter().any(|&sr| {
                            let oxf = self.frame_value(sr, f).unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY });
                            let ov = if is_ori { oxf.orientation_deg()[ax_idx] } else { oxf.pos[ax_idx] };
                            (ov - value[ax_idx]).abs() > if is_ori { 1e-2 } else { 1e-3 }
                        });
                    let ashown = if ax_mixed { MIXED_LABEL.to_string() } else { fmt_num(value[ax_idx] as f64) };
                    let ainit = if ax_mixed { "" } else { ashown.as_str() };
                    let acol = if ax_mixed { current_pal().text_muted } else { current_pal().text };
                    let a_on_val = aresp.clicked() && aresp.interact_pointer_pos().is_some_and(|q| q.x >= av.min.x);
                    if let Some(t) = self.text_cell_ex(p, &akey, av, &ashown, ainit, acol, false, a_on_val) {
                        if let Ok(x) = t.trim().parse::<f32>() {
                            edits.push(Edit::FrameAxis(f, is_ori, ax_idx, x));
                        }
                    }
                }
            }
        }
    }

    fn frame_value(&self, r: Ref, f: Frame) -> Option<Xform> {
        frame_value_doc(&self.game.doc, r, f)
    }

    fn tags_section(&mut self, p: &mut Painter, sel: &[Ref], first: Ref, filter: &str, edits: &mut Vec<Edit>) {
        let mut tags: Vec<String> = match self.game.doc.prop(first, "Tags") {
            Some(Variant::Tags(t)) => t.iter().map(|s| s.to_string()).collect(),
            _ => Vec::new(),
        };
        if sel.len() > 1 && !tags.is_empty() {
            for &sr in &sel[1..] {
                let other: HashSet<String> = match self.game.doc.prop(sr, "Tags") {
                    Some(Variant::Tags(t)) => t.iter().map(|s| s.to_string()).collect(),
                    _ => HashSet::new(),
                };
                tags.retain(|t| other.contains(t));
            }
        }
        let adding_tag = self.props.editing.as_ref().is_some_and(|(k, _)| k == "tag:new");
        if !filter.is_empty() && !"tags".contains(filter) {
            tags.retain(|t| t.to_lowercase().contains(filter));
            if tags.is_empty() && !adding_tag {
                return;
            }
        }
        let mut plus = false;
        let folded = filter.is_empty() && self.props.folded.contains("Tags");
        if self.band(p, "Tags", folded, Some(&mut plus)) {
            if !self.props.folded.remove("Tags") {
                self.props.folded.insert("Tags".into());
            }
        }
        if plus {
            self.props.folded.remove("Tags");
            self.props.editing = Some(("tag:new".into(), String::new()));
        }
        if filter.is_empty() && self.props.folded.contains("Tags") {
            return;
        }
        if self.props.editing.as_ref().is_some_and(|(k, _)| k == "tag:new") {
            let (_, v, _) = Self::cells(p, "tag:new");
            if let Some(t) = self.text_cell(p, "tag:new", v, "", false, false) {
                if !t.trim().is_empty() {
                    edits.push(Edit::AddTag(t.trim().to_string()));
                }
            }
        }
        if tags.is_empty() && !self.props.editing.as_ref().is_some_and(|(k, _)| k == "tag:new") {
            let (r, _, _) = Self::cells(p, "tags:none");
            Self::name_text(p, r, -0.5, "No Tags have been added yet", current_pal().text_dim.gamma_multiply(1.6), None);
        }
        for t in tags {
            let (r, v, resp) = Self::cells(p, &format!("tag:{t}"));
            Self::name_text(p, r, 0.0, &t, current_pal().text, None);
            let x = Rect::from_center_size(Pos2::new(v.max.x - 8.0, v.center().y), Vec2::splat(12.0));
            rustudio_engine::ti::paint(p.ui.painter(), x, "x", current_pal().text);
            if resp.clicked() && resp.interact_pointer_pos().is_some_and(|q| x.expand(3.0).contains(q)) {
                edits.push(Edit::RemoveTag(t));
            }
        }
    }

    fn attributes_section(&mut self, p: &mut Painter, sel: &[Ref], first: Ref, filter: &str, edits: &mut Vec<Edit>) {
        // Collect attributes common to all selected instances and detect mixed values.
        let mut attrs: Vec<(String, Variant, bool)> = match self.game.doc.prop(first, "Attributes") {
            Some(Variant::Attributes(a)) => a
                .iter()
                .filter(|(k, _)| !k.starts_with("RBX_"))
                .map(|(k, v)| (k.clone(), v.clone(), false))
                .collect(),
            _ => Vec::new(),
        };
        if sel.len() > 1 && !attrs.is_empty() {
            for &sr in &sel[1..] {
                let other = match self.game.doc.prop(sr, "Attributes") {
                    Some(Variant::Attributes(a)) => a,
                    _ => Attributes::new(),
                };
                attrs.retain_mut(|(k, v, mixed)| {
                    let Some(ov) = other.get(k.as_str()) else {
                        return false;
                    };
                    if !variants_equal(v, ov) {
                        *mixed = true;
                    }
                    true
                });
            }
        }
        attrs.sort_by(|a, b| a.0.cmp(&b.0));
        if !filter.is_empty() && !"attributes".contains(filter) {
            attrs.retain(|(k, _, _)| k.to_lowercase().contains(filter));
            if attrs.is_empty() && self.props.adding_attr.is_none() {
                return;
            }
        }

        let mut plus = false;
        let folded = filter.is_empty() && self.props.folded.contains("Attributes");
        if self.band(p, "Attributes", folded, Some(&mut plus)) {
            if !self.props.folded.remove("Attributes") {
                self.props.folded.insert("Attributes".into());
            }
        }
        if plus {
            self.props.folded.remove("Attributes");
            self.props.adding_attr = Some(AddingAttr {
                name: String::new(),
                kind: AttrKind::String,
                focus_name: true,
            });
        }
        if filter.is_empty() && self.props.folded.contains("Attributes") {
            return;
        }
        if let Some(mut adding) = self.props.adding_attr.take() {
            // Inline row 1: attribute name
            let (r, v, _) = Self::cells(p, "attr:add:name");
            Self::name_text(p, r, 0.0, "Name", current_pal().text, None);
            let name_id = egui::Id::new("attr_add_name");
            let out = p
                .ui
                .scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(v)
                        .layout(egui::Layout::centered_and_justified(egui::Direction::TopDown)),
                    |ui| {
                        egui::TextEdit::singleline(&mut adding.name)
                            .id(name_id)
                            .hint_text("Attribute name")
                            .frame(egui::Frame::NONE)
                            .font(FontId::proportional(FONT))
                            .show(ui)
                    },
                )
                .inner;
            let te = out.response.clone();
            #[cfg(target_os = "android")]
            crate::android::keyboard::reveal_cursor(p.ui, &out);
            if adding.focus_name {
                te.request_focus();
                adding.focus_name = false;
            }
            // Inline row 2: type selector + Add / Cancel buttons
            let (r, v, _) = Self::cells(p, "attr:add:type");
            Self::name_text(p, r, 0.0, "Type", current_pal().text, None);
            let btn_w = 34.0;
            let cancel_w = 18.0;
            let cancel_rect = Rect::from_min_max(
                Pos2::new((v.max.x - cancel_w).max(v.min.x), v.min.y + 1.0),
                Pos2::new(v.max.x, v.max.y - 1.0),
            );
            let add_rect = Rect::from_min_max(
                Pos2::new((cancel_rect.min.x - btn_w - 3.0).max(v.min.x), v.min.y + 1.0),
                Pos2::new((cancel_rect.min.x - 3.0).max(v.min.x), v.max.y - 1.0),
            );
            let type_rect = Rect::from_min_max(v.min, Pos2::new((add_rect.min.x - 4.0).max(v.min.x), v.max.y));

            let type_resp = p.ui.interact(type_rect, egui::Id::new("attr_add_type_btn"), Sense::click());
            if type_resp.hovered() {
                p.ui.painter().rect_filled(type_rect, 2.0, current_pal().hover);
            }
            Self::value_label(p, type_rect, adding.kind.label(), current_pal().text);
            let popup_id = egui::Id::new("attr_add_type_popup");
            if type_resp.clicked() {
                egui::Popup::open_id(p.ui.ctx(), popup_id);
            }
            let pop_w = type_rect.width().max(96.0);
            egui::Popup::new(popup_id, p.ui.ctx().clone(), egui::PopupAnchor::Position(type_rect.left_bottom()), p.ui.layer_id())
                .kind(egui::PopupKind::Menu)
                .open_memory(None)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                .width(pop_w)
                .frame(egui::Frame::popup(p.ui.style()).inner_margin(egui::Margin::same(2)).corner_radius(0))
                .show(|ui| {
                    ui.set_width(pop_w - 4.0);
                    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        for k in AttrKind::ALL {
                            let (ir, iresp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 19.0), Sense::click());
                            let is_cur = k == adding.kind;
                            if is_cur || iresp.hovered() {
                                let bg = if is_cur { current_pal().selection } else { current_pal().hover };
                                ui.painter().rect_filled(ir, 0.0, bg);
                            }
                            ui.painter().text(
                                Pos2::new(ir.min.x + 6.0, ir.center().y),
                                egui::Align2::LEFT_CENTER,
                                k.label(),
                                FontId::proportional(FONT),
                                current_pal().text,
                            );
                            if iresp.clicked() {
                                adding.kind = k;
                            }
                        }
                    });
                });

            let trimmed = adding.name.trim().to_string();
            let valid_name = !trimmed.is_empty() && !trimmed.starts_with("RBX_");
            let add_resp = p.ui.interact(
                add_rect,
                egui::Id::new("attr_add_confirm"),
                if valid_name { Sense::click() } else { Sense::hover() },
            );
            let pal = current_pal();
            let add_bg = if !valid_name {
                pal.pill_bg
            } else if add_resp.hovered() {
                pal.accent_hover
            } else {
                pal.accent
            };
            p.ui.painter().rect_filled(add_rect, 4.0, add_bg);
            p.ui.painter().text(
                add_rect.center(),
                egui::Align2::CENTER_CENTER,
                "Add",
                FontId::proportional(FONT - 1.0),
                if valid_name { pal.text_on_accent } else { pal.text_dim },
            );

            let cancel_resp = p.ui.interact(cancel_rect, egui::Id::new("attr_add_cancel"), Sense::click());
            if cancel_resp.hovered() {
                p.ui.painter().rect_filled(cancel_rect, 2.0, current_pal().hover);
            }
            rustudio_engine::ti::paint(p.ui.painter(), Rect::from_center_size(cancel_rect.center(), Vec2::splat(11.0)), "x", current_pal().text);

            let (enter, esc) = p.ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
            if esc || cancel_resp.clicked() {
                // Cancelled: drop adding_attr.
            } else if valid_name && (add_resp.clicked() || (enter && (te.lost_focus() || te.has_focus()))) {
                edits.push(Edit::SetAttr(trimmed, adding.kind.default_variant()));
            } else {
                self.props.adding_attr = Some(adding);
            }
        }

        if attrs.is_empty() && self.props.adding_attr.is_none() {
            let (r, _, _) = Self::cells(p, "attrs:none");
            Self::name_text(p, r, -0.5, "No Attribute has been added yet", current_pal().text_dim.gamma_multiply(1.6), None);
        }
        for (k, val, mixed) in attrs {
            let row_key = format!("attr:{k}");
            let (r, vr, resp) = Self::cells(p, &row_key);
            Self::name_text(p, r, 0.0, &k, current_pal().text, None);
            let x_rect = Rect::from_center_size(Pos2::new(vr.max.x - 8.0, vr.center().y), Vec2::splat(12.0));
            let val_rect = Rect::from_min_max(vr.min, Pos2::new((x_rect.min.x - 4.0).max(vr.min.x), vr.max.y));
            let x_hover = p.ui.ctx().pointer_latest_pos().is_some_and(|q| x_rect.expand(3.0).contains(q));
            rustudio_engine::ti::paint(p.ui.painter(), x_rect, "x", if x_hover { current_pal().danger } else { current_pal().text_muted });
            if resp.clicked() && resp.interact_pointer_pos().is_some_and(|q| x_rect.expand(3.0).contains(q)) {
                edits.push(Edit::RemoveAttr(k));
                continue;
            }
            let clicked_val = resp.clicked()
                && resp.interact_pointer_pos().is_some_and(|q| q.x >= val_rect.min.x && q.x <= val_rect.max.x);
            match &val {
                Variant::Bool(b) => {
                    let br = Rect::from_min_size(Pos2::new(val_rect.min.x + 2.0, val_rect.center().y - 7.0), Vec2::splat(14.0));
                    let painter = p.ui.painter();
                    let pal = current_pal();
                    if mixed {
                        painter.rect_filled(br, 3.0, pal.accent_soft);
                        painter.rect_filled(Rect::from_center_size(br.center(), Vec2::new(8.0, 2.0)), 0.5, pal.text_on_accent);
                    } else if *b {
                        painter.rect_filled(br, 3.0, pal.accent);
                        rustudio_engine::ti::paint(painter, br.shrink(1.0), "check", pal.text_on_accent);
                    } else {
                        painter.rect_filled(br, 3.0, pal.checkbox_bg);
                        painter.rect_stroke(br, 3.0, Stroke::new(1.0, pal.border_strong), egui::StrokeKind::Inside);
                    }
                    if clicked_val {
                        edits.push(Edit::SetAttr(k, Variant::Bool(if mixed { true } else { !b })));
                    }
                }
                Variant::Color3(c) => {
                    let rgb = [(c.r * 255.0).round() as u8, (c.g * 255.0).round() as u8, (c.b * 255.0).round() as u8];
                    let sw = Rect::from_min_size(Pos2::new(val_rect.min.x + 2.0, val_rect.center().y - 6.0), Vec2::splat(12.0));
                    p.ui.painter().rect_filled(sw, 1.0, if mixed { current_pal().input_bg } else { Color32::from_rgb(rgb[0], rgb[1], rgb[2]) });
                    p.ui.painter().rect_stroke(sw, 1.0, Stroke::new(1.0, current_pal().border), egui::StrokeKind::Inside);
                    let tv = Rect::from_min_max(Pos2::new(sw.max.x + 6.0, val_rect.min.y), val_rect.max);
                    let on_swatch = cfg!(target_os = "android")
                        || rustudio_core::rustudio_settings::mobile_floating_windows()
                        || resp.interact_pointer_pos().is_some_and(|q| q.x >= val_rect.min.x && q.x < tv.min.x + 8.0);
                    if clicked_val && on_swatch {
                        self.open_attr_color_dialog(&k, rgb);
                    }
                    let shown = if mixed { MIXED_LABEL.to_string() } else { format!("[{}, {}, {}]", rgb[0], rgb[1], rgb[2]) };
                    let plain = if mixed { String::new() } else { format!("{}, {}, {}", rgb[0], rgb[1], rgb[2]) };
                    let col = if mixed { current_pal().text_muted } else { current_pal().text };
                    let editing = self.props.editing.as_ref().is_some_and(|(ek, _)| ek == &row_key);
                    if !editing {
                        Self::value_label(p, tv, &shown, col);
                    }
                    if let Some(t) = self.text_cell_ex(
                        p,
                        &row_key,
                        if editing { tv } else { Rect::NOTHING },
                        &shown,
                        &plain,
                        col,
                        false,
                        clicked_val && !on_swatch,
                    ) {
                        if let Some(n) = parse_nums(&t, 3) {
                            let nc = Color3::new(
                                n[0].clamp(0.0, 255.0) / 255.0,
                                n[1].clamp(0.0, 255.0) / 255.0,
                                n[2].clamp(0.0, 255.0) / 255.0,
                            );
                            edits.push(Edit::SetAttr(k, Variant::Color3(nc)));
                        }
                    }
                }
                Variant::BrickColor(b) => {
                    let rgb = rustudio_render::scene::brick_rgb(*b);
                    let sw = Rect::from_min_size(Pos2::new(val_rect.min.x + 2.0, val_rect.center().y - 6.0), Vec2::splat(12.0));
                    p.ui.painter().rect_filled(sw, 1.0, if mixed { current_pal().input_bg } else { Color32::from_rgb(rgb[0], rgb[1], rgb[2]) });
                    p.ui.painter().rect_stroke(sw, 1.0, Stroke::new(1.0, current_pal().border), egui::StrokeKind::Inside);
                    let tv = Rect::from_min_max(Pos2::new(sw.max.x + 6.0, val_rect.min.y), val_rect.max);
                    let shown = if mixed { MIXED_LABEL.to_string() } else { b.to_string() };
                    Self::value_label(p, tv, &shown, if mixed { current_pal().text_muted } else { current_pal().text });
                    if clicked_val {
                        self.props.ribbon_brick = None;
                        self.props.brick_popup_attr = Some(k.clone());
                        self.props.brick_popup = Some(crate::color_editors::BrickPopup {
                            prop: "Attributes".to_string(),
                            origin: val_rect.left_bottom() + Vec2::new(0.0, 1.0),
                            opened_frame: self.game.frame_no,
                            hovered: None,
                        });
                    }
                }
                Variant::ColorSequence(cs) => {
                    let dots_w = 20.0;
                    let bar = Rect::from_min_max(
                        Pos2::new(val_rect.min.x + 2.0, val_rect.center().y - 6.0),
                        Pos2::new((val_rect.max.x - dots_w - 4.0).max(val_rect.min.x + 24.0), val_rect.center().y + 6.0),
                    );
                    let dots = Rect::from_min_max(Pos2::new(val_rect.max.x - dots_w, val_rect.min.y), val_rect.max);
                    if mixed {
                        p.ui.painter().rect_filled(bar, 1.0, current_pal().input_bg);
                    } else {
                        crate::sequence_editors::paint_color_gradient(p.ui.painter(), bar, &cs.keypoints);
                    }
                    p.ui.painter().rect_stroke(bar, 1.0, Stroke::new(1.0, current_pal().border), egui::StrokeKind::Inside);
                    rustudio_engine::ti::paint(p.ui.painter(), Rect::from_center_size(dots.center(), Vec2::splat(13.0)), "dots", current_pal().text);
                    if clicked_val {
                        self.open_color_seq_dialog("Attributes", Some(k.clone()), cs.clone());
                    }
                }
                Variant::NumberSequence(ns) => {
                    let spec = crate::sequence_editors::NumberSeqSpec { min_v: 0.0, max_v: 1.0, allow_envelope: true };
                    let dots_w = 20.0;
                    let bar = Rect::from_min_max(
                        Pos2::new(val_rect.min.x + 2.0, val_rect.center().y - 6.0),
                        Pos2::new((val_rect.max.x - dots_w - 4.0).max(val_rect.min.x + 24.0), val_rect.center().y + 6.0),
                    );
                    let dots = Rect::from_min_max(Pos2::new(val_rect.max.x - dots_w, val_rect.min.y), val_rect.max);
                    if mixed {
                        p.ui.painter().rect_filled(bar, 1.0, current_pal().input_bg);
                        p.ui.painter().rect_stroke(bar, 1.0, Stroke::new(1.0, current_pal().border), egui::StrokeKind::Inside);
                    } else {
                        crate::sequence_editors::paint_number_sparkline(p.ui.painter(), bar, &ns.keypoints, spec);
                    }
                    rustudio_engine::ti::paint(p.ui.painter(), Rect::from_center_size(dots.center(), Vec2::splat(13.0)), "dots", current_pal().text);
                    if clicked_val {
                        self.open_number_seq_dialog("Attributes", Some(k.clone()), spec, ns.clone());
                    }
                }
                Variant::Vector3(v3) => {
                    let g = rustudio_core::math::v3(*v3);
                    let shown = if mixed { MIXED_LABEL.to_string() } else { fmt_v3(g) };
                    let init = if mixed { "" } else { shown.as_str() };
                    let col = if mixed { current_pal().text_muted } else { current_pal().text };
                    if let Some(t) = self.text_cell_ex(p, &row_key, val_rect, &shown, init, col, false, clicked_val) {
                        if let Some(n) = parse_v3(&t) {
                            edits.push(Edit::SetAttr(k, Variant::Vector3(rustudio_core::math::rv3(n))));
                        }
                    }
                }
                Variant::String(s) => {
                    let shown = if mixed { MIXED_LABEL } else { s.lines().next().unwrap_or("") };
                    let init = if mixed { "" } else { s.as_str() };
                    let col = if mixed { current_pal().text_muted } else { current_pal().text };
                    if let Some(t) = self.text_cell_ex(p, &row_key, val_rect, shown, init, col, false, clicked_val) {
                        edits.push(Edit::SetAttr(k, Variant::String(t)));
                    }
                }
                Variant::Font(font) => {
                    let cur_id = font.family.rsplit('/').next().unwrap_or("").trim_end_matches(".json");
                    let cur_label = if mixed {
                        MIXED_LABEL.to_string()
                    } else {
                        FONT_FAMILIES
                            .iter()
                            .find(|(id, _)| *id == cur_id)
                            .map(|(_, lbl)| (*lbl).to_string())
                            .unwrap_or_else(|| if cur_id.is_empty() { font.family.clone() } else { cur_id.to_string() })
                    };
                    Self::value_label(p, val_rect, &cur_label, if mixed { current_pal().text_muted } else { current_pal().text });
                    let fid_popup = egui::Id::new(("attr_font_popup", &k));
                    if clicked_val {
                        egui::Popup::open_id(p.ui.ctx(), fid_popup);
                    }
                    let mut picked_fam: Option<&str> = None;
                    let width = val_rect.width().max(150.0);
                    egui::Popup::new(fid_popup, p.ui.ctx().clone(), egui::PopupAnchor::Position(val_rect.left_bottom()), p.ui.layer_id())
                        .kind(egui::PopupKind::Menu)
                        .open_memory(None)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                        .width(width)
                        .frame(egui::Frame::popup(p.ui.style()).inner_margin(egui::Margin::same(2)).corner_radius(0))
                        .show(|ui| {
                            ui.set_width(width - 4.0);
                            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                            egui::ScrollArea::vertical()
                                .max_height(19.0 * 12.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    for (fid, flabel) in FONT_FAMILIES {
                                        let (ir, iresp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 19.0), Sense::click());
                                        let is_cur = !mixed && *fid == cur_id;
                                        if is_cur || iresp.hovered() {
                                            let bg = if is_cur { current_pal().selection } else { current_pal().hover };
                                            ui.painter().rect_filled(ir, 0.0, bg);
                                        }
                                        ui.painter().text(Pos2::new(ir.min.x + 6.0, ir.center().y), egui::Align2::LEFT_CENTER, *flabel, FontId::proportional(FONT), current_pal().text);
                                        if iresp.clicked() {
                                            picked_fam = Some(*fid);
                                        }
                                    }
                                });
                        });
                    if let Some(fid) = picked_fam {
                        let mut nf = font.clone();
                        nf.family = format!("rbxasset://fonts/families/{fid}.json");
                        nf.cached_face_id = None;
                        edits.push(Edit::SetAttr(k, Variant::Font(nf)));
                    }
                }
                Variant::CFrame(cf) => {
                    let cur_xf = Xform::from_cframe(cf);
                    let cur_ori = cur_xf.orientation_deg();
                    let shown = if mixed { MIXED_LABEL.to_string() } else { fmt_v3(cur_xf.pos) };
                    let init = if mixed { "" } else { shown.as_str() };
                    let col = if mixed { current_pal().text_muted } else { current_pal().text };
                    if let Some(t) = self.text_cell_ex(p, &row_key, val_rect, &shown, init, col, false, clicked_val) {
                        if let Some(np) = parse_v3(&t) {
                            let ncf = Xform { pos: np, rot: cur_xf.rot }.to_cframe();
                            edits.push(Edit::SetAttr(k.clone(), Variant::CFrame(ncf)));
                        }
                    }
                    let on_name = resp.clicked() && resp.interact_pointer_pos().is_some_and(|q| q.x < vr.min.x);
                    if on_name {
                        if !self.props.open_rows.remove(&row_key) {
                            self.props.open_rows.insert(row_key.clone());
                        }
                    }
                    if self.props.open_rows.contains(&row_key) {
                        for (part, vec_val) in [("Position", cur_xf.pos), ("Orientation", cur_ori)] {
                            let ckey = format!("{row_key}.{part}");
                            let (cr, cv, cresp) = Self::cells(p, &ckey);
                            Self::name_text(p, cr, 1.0, part, current_pal().text, None);
                            let pshown = fmt_v3(vec_val);
                            let on_v = cresp.clicked() && cresp.interact_pointer_pos().is_some_and(|q| q.x >= cv.min.x);
                            if let Some(t) = self.text_cell_ex(p, &ckey, cv, &pshown, &pshown, current_pal().text, false, on_v) {
                                if let Some(nv) = parse_v3(&t) {
                                    let ncf = if part == "Position" {
                                        Xform { pos: nv, rot: cur_xf.rot }.to_cframe()
                                    } else {
                                        Xform::from_orientation_deg(cur_xf.pos, nv).to_cframe()
                                    };
                                    edits.push(Edit::SetAttr(k.clone(), Variant::CFrame(ncf)));
                                }
                            }
                        }
                    }
                }
                Variant::Float64(_)
                | Variant::Float32(_)
                | Variant::Int32(_)
                | Variant::Int64(_)
                | Variant::Vector2(_)
                | Variant::UDim(_)
                | Variant::UDim2(_)
                | Variant::NumberRange(_)
                | Variant::Rect(_) => {
                    let shown = if mixed { MIXED_LABEL.to_string() } else { value_text(&self.game.doc, &val) };
                    let init = if mixed { "" } else { shown.as_str() };
                    let col = if mixed { current_pal().text_muted } else { current_pal().text };
                    if let Some(t) = self.text_cell_ex(p, &row_key, val_rect, &shown, init, col, false, clicked_val) {
                        if let Some(nv) = parse_like(&val, &t) {
                            edits.push(Edit::SetAttr(k, nv));
                        }
                    }
                }
                _ => {
                    let shown = if mixed { MIXED_LABEL.to_string() } else { value_text(&self.game.doc, &val) };
                    Self::value_label(p, val_rect, &shown, if mixed { current_pal().text_muted } else { current_pal().text_dim });
                }
            }
        }
    }

    fn apply_prop_edits(&mut self, sel: &[Ref], first: Ref, edits: Vec<Edit>) {
        let mut cam_fov_edited: Option<f32> = None;
        for e in edits {
            if let Edit::Prop(ref name, ref val) = e {
                if name == "FieldOfView"
                    && sel.iter().any(|&r| {
                        self.game.doc.class_of(r).as_deref() == Some("Camera")
                    })
                {
                    let fov = match val {
                        Variant::Float32(f) => Some(*f),
                        Variant::Float64(f) => Some(*f as f32),
                        Variant::Int32(n) => Some(*n as f32),
                        _ => None,
                    };
                    if let Some(f) = fov.filter(|f| f.is_finite()) {
                        cam_fov_edited = Some(f.clamp(1.0, 120.0));
                    }
                }
            }
            apply_prop_edit_doc(&mut self.game.doc, sel, first, e);
        }
        if let Some(fov) = cam_fov_edited {
            // Sync Workspace.CurrentCamera (or Workspace/Camera) FieldOfView live to the viewport camera.
            let is_current_cam = self.game.doc.workspace().is_some_and(|ws| {
                let current = match self.game.doc.prop(ws, "CurrentCamera") {
                    Some(Variant::Ref(r)) if r.is_some() => Some(r),
                    _ => self.game.doc.find_child(ws, "Camera"),
                };
                current.is_some_and(|c| sel.contains(&c))
            });
            if is_current_cam {
                self.game.cam.fov_deg = fov;
                self.plugin_ui.sync_camera_fov(fov);
            }
        }
    }
}

fn has_valid_primary_part(doc: &doc::Document, m: Ref) -> bool {
    matches!(doc.prop(m, "PrimaryPart"), Some(Variant::Ref(pp)) if pp.is_some() && doc.dom.get_by_ref(pp).is_some())
}

fn model_pivot_doc(doc: &doc::Document, r: Ref) -> Option<Xform> {
    if !doc.class_of(r).is_some_and(|c| doc::is_a(&c, "Model")) {
        return None;
    }
    if let Some(Variant::Ref(pp)) = doc.prop(r, "PrimaryPart") {
        if pp.is_some() {
            if let Some(base) = cf_of(doc.prop(pp, "CFrame")) {
                let offset = cf_of(doc.prop(pp, "PivotOffset")).unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY });
                return Some(mul(&base, &offset));
            }
        }
    }
    if let Some(wp) = cf_of(doc.prop(r, "WorldPivotData")) {
        return Some(wp);
    }
    // Cache fallback descendant AABB pivot per (doc.id, tree_revision, journal_end, r)
    // and skip Bones / animation data subtrees so skinned models with 30k+ descendants
    // never stall the Properties panel.
    thread_local! {
        static MODEL_PIVOT_CACHE: std::cell::RefCell<Vec<((u64, u64, u64, Ref), Xform)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }
    let key = (doc.id, doc.tree_revision, doc.journal_end(), r);
    if let Some(hit) = MODEL_PIVOT_CACHE.with(|c| {
        c.borrow().iter().find(|(k, _)| *k == key).map(|(_, xf)| *xf)
    }) {
        return Some(hit);
    }
    let (mut lo, mut hi) = (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY));
    if let Some(root_inst) = doc.dom.get_by_ref(r) {
        let mut stack: Vec<Ref> = root_inst.children().to_vec();
        while let Some(cur) = stack.pop() {
            let Some(desc) = doc.dom.get_by_ref(cur) else {
                continue;
            };
            if matches!(
                desc.class.as_str(),
                "Bone"
                    | "KeyframeSequence"
                    | "CurveAnimation"
                    | "Keyframe"
                    | "Pose"
                    | "NumberPose"
                    | "KeyframeMarker"
            ) {
                continue;
            }
            if doc::is_a(desc.class.as_str(), "BasePart") {
                if let Some(xf) = cf_of(doc.prop(cur, "CFrame")) {
                    let size = match doc.prop(cur, "Size") {
                        Some(Variant::Vector3(v)) => rustudio_core::math::v3(v),
                        _ => Vec3::ONE,
                    };
                    let half = Vec3::new(
                        (xf.rot.x_axis.x.abs() * size.x + xf.rot.y_axis.x.abs() * size.y + xf.rot.z_axis.x.abs() * size.z) * 0.5,
                        (xf.rot.x_axis.y.abs() * size.x + xf.rot.y_axis.y.abs() * size.y + xf.rot.z_axis.y.abs() * size.z) * 0.5,
                        (xf.rot.x_axis.z.abs() * size.x + xf.rot.y_axis.z.abs() * size.y + xf.rot.z_axis.z.abs() * size.z) * 0.5,
                    );
                    lo = lo.min(xf.pos - half);
                    hi = hi.max(xf.pos + half);
                }
            }
            stack.extend_from_slice(desc.children());
        }
    }
    let res = Xform {
        pos: if lo.is_finite() { (lo + hi) * 0.5 } else { Vec3::ZERO },
        rot: glam::Mat3::IDENTITY,
    };
    MODEL_PIVOT_CACHE.with(|c| {
        let mut v = c.borrow_mut();
        if v.len() >= 16 {
            v.remove(0);
        }
        v.push((key, res));
    });
    Some(res)
}

fn attachment_parent_world_xform(doc: &doc::Document, r: Ref) -> Xform {
    let mut chain = Vec::new();
    let mut cur = doc.dom.get_by_ref(r).map(|i| i.parent());
    while let Some(p) = cur {
        let Some(inst) = doc.dom.get_by_ref(p) else { break };
        if doc::is_a(inst.class.as_str(), "BasePart") {
            let mut xf = cf_of(doc.prop(p, "CFrame")).unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY });
            for bone_cf in chain.into_iter().rev() {
                xf = mul(&xf, &bone_cf);
            }
            return xf;
        }
        if doc::is_a(inst.class.as_str(), "Attachment") || inst.class == "Bone" {
            chain.push(cf_of(doc.prop(p, "CFrame")).unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY }));
            cur = Some(inst.parent());
        } else {
            break;
        }
    }
    Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY }
}

fn attachment_world_xform(doc: &doc::Document, r: Ref) -> (Xform, Xform, Xform) {
    let parent_world = attachment_parent_world_xform(doc, r);
    let local = cf_of(doc.prop(r, "CFrame")).unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY });
    let world = mul(&parent_world, &local);
    (parent_world, local, world)
}

fn attachment_cframe_from_axis(local: Xform, new_axis: Vec3, is_secondary: bool) -> Xform {
    if !is_secondary {
        let x = new_axis.normalize_or(Vec3::X);
        let mut hint = local.rot.y_axis;
        if hint.length_squared() < 1e-6 || x.dot(hint.normalize()).abs() > 0.999 {
            hint = if x.y.abs() < 0.9 { Vec3::Y } else { Vec3::Z };
        }
        let z = x.cross(hint).normalize_or(Vec3::Z);
        let y = z.cross(x).normalize_or(Vec3::Y);
        Xform { pos: local.pos, rot: glam::Mat3::from_cols(x, y, z) }.orthonormalized()
    } else {
        let y = new_axis.normalize_or(Vec3::Y);
        let mut hint = local.rot.x_axis;
        if hint.length_squared() < 1e-6 || y.dot(hint.normalize()).abs() > 0.999 {
            hint = if y.x.abs() < 0.9 { Vec3::X } else { Vec3::Z };
        }
        let z = hint.cross(y).normalize_or(Vec3::Z);
        let x = y.cross(z).normalize_or(Vec3::X);
        Xform { pos: local.pos, rot: glam::Mat3::from_cols(x, y, z) }.orthonormalized()
    }
}

fn material_physical_props(doc: &doc::Document, r: Ref) -> rustudio_core::mech::PhysicalProperties {
    if let Some(Variant::PhysicalProperties(PhysicalProperties::Custom(c))) = doc.prop(r, "CustomPhysicalProperties") {
        return rustudio_core::mech::PhysicalProperties {
            density: c.density(),
            friction: c.friction(),
            elasticity: c.elasticity(),
            friction_weight: c.friction_weight(),
            elasticity_weight: c.elasticity_weight(),
            acoustic_absorption: c.acoustic_absorption(),
            default: false,
        };
    }
    let mat_name = match doc.prop(r, "Material") {
        Some(Variant::Enum(e)) => {
            let v = e.to_u32();
            rustudio_core::api::get()
                .and_then(|a| a.enums.get("Material"))
                .and_then(|items| items.iter().find(|(_, n)| *n == v).map(|(k, _)| k.clone()))
                .or_else(|| {
                    doc::db()
                        .enums
                        .get("Material")
                        .and_then(|ed| ed.items.iter().find(|(_, n)| **n == v).map(|(k, _)| k.to_string()))
                })
                .unwrap_or_else(|| "Plastic".into())
        }
        Some(Variant::EnumItem(e)) => {
            let v = e.value;
            doc::db()
                .enums
                .get("Material")
                .and_then(|ed| ed.items.iter().find(|(_, n)| **n == v).map(|(k, _)| k.to_string()))
                .unwrap_or_else(|| "Plastic".into())
        }
        _ => "Plastic".into(),
    };
    rustudio_core::mech::PhysicalProperties::for_material(&mat_name)
}

fn read_prop_value_doc(
    doc: &doc::Document,
    viewport_size: Option<Vec2>,
    r: Ref,
    class: &str,
    name: &str,
) -> Option<Variant> {
    let parent_is_root = doc.dom.get_by_ref(r).is_some_and(|i| i.parent() == doc.dom.root_ref());
    match name {
        "ClassName" => Some(Variant::String(class.to_string())),
        "Name" => doc.dom.get_by_ref(r).map(|i| Variant::String(i.name.clone())),
        "Parent" if parent_is_root => Some(Variant::String(doc.title.clone())),
        "Parent" => doc.dom.get_by_ref(r).map(|i| Variant::Ref(i.parent())),
        "Scale" if doc::is_a(class, "Model") => {
            let s = f32_of(doc.prop(r, "Scale")).filter(|x| x.is_finite() && *x > 0.0).unwrap_or(1.0);
            Some(Variant::Float32(s))
        }
        "ResizeableFaces" if doc.prop(r, name).is_none() && doc::is_a(class, "BasePart") => {
            Some(Variant::Faces(Faces::all()))
        }
        "ResizeIncrement" if doc.prop(r, name).is_none() => Some(Variant::Int32(1)),
        "BrickColor" => doc.prop(r, name).or_else(|| match doc.prop(r, "Color") {
            Some(Variant::Color3uint8(c)) => Some(Variant::BrickColor(nearest_brick([c.r, c.g, c.b]))),
            _ => None,
        }),
        "CenterOfMass" if doc::is_a(class, "BasePart") => {
            let pos = cf_of(doc.prop(r, "CFrame"))
                .or_else(|| rustudio_render::scene::xform_of(doc, r))
                .map(|x| x.pos)
                .unwrap_or(Vec3::ZERO);
            Some(Variant::Vector3(rustudio_core::math::rv3(pos)))
        }
        "Mass" | "AssemblyMass" | "AssemblyRootPart" | "AssemblyCenterOfMass" if doc::is_a(class, "BasePart") => {
            let size = match doc.prop(r, "Size") {
                Some(Variant::Vector3(s)) => s,
                _ => Vector3::new(4.0, 1.2, 2.0),
            };
            let density = material_physical_props(doc, r).density;
            let mass = size.x * size.y * size.z * density;
            let anchored = matches!(doc.prop(r, "Anchored"), Some(Variant::Bool(true)));
            Some(match name {
                "Mass" => Variant::Float32(mass),
                "AssemblyMass" if anchored => Variant::String("inf".into()),
                "AssemblyMass" => Variant::Float32(mass),
                "AssemblyRootPart" => Variant::Ref(r),
                _ => Variant::Vector3(rustudio_core::math::rv3(
                    cf_of(doc.prop(r, "CFrame"))
                        .or_else(|| rustudio_render::scene::xform_of(doc, r))
                        .map(|x| x.pos)
                        .unwrap_or_default(),
                )),
            })
        }
        "WorldCFrame" | "WorldAxis" | "WorldSecondaryAxis" | "Axis" | "SecondaryAxis" | "WorldPosition" | "WorldOrientation"
            if doc::is_a(class, "Attachment") || class == "Bone" =>
        {
            let (_, local, world) = attachment_world_xform(doc, r);
            Some(match name {
                "WorldCFrame" => Variant::CFrame(world.to_cframe()),
                "WorldAxis" => Variant::Vector3(rustudio_core::math::rv3(world.rot.x_axis)),
                "WorldSecondaryAxis" => Variant::Vector3(rustudio_core::math::rv3(world.rot.y_axis)),
                "Axis" => Variant::Vector3(rustudio_core::math::rv3(local.rot.x_axis)),
                "SecondaryAxis" => Variant::Vector3(rustudio_core::math::rv3(local.rot.y_axis)),
                "WorldPosition" => Variant::Vector3(rustudio_core::math::rv3(world.pos)),
                _ => Variant::Vector3(rustudio_core::math::rv3(world.orientation_deg())),
            })
        }
        "TransformedWorldCFrame" if class == "Bone" => {
            let (_, _, world) = attachment_world_xform(doc, r);
            let tr = cf_of(doc.prop(r, "Transform")).unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY });
            Some(Variant::CFrame(mul(&world, &tr).to_cframe()))
        }
        "ViewportSize" if class == "Camera" => {
            let s = viewport_size.unwrap_or(Vec2::ZERO);
            Some(Variant::Vector2(Vector2::new(s.x.round().max(0.0), s.y.round().max(0.0))))
        }
        "Terrain" if class == "Workspace" => {
            let terrain_ref = doc
                .dom
                .get_by_ref(r)
                .and_then(|inst| {
                    inst.children()
                        .iter()
                        .copied()
                        .find(|&c| doc.class_of(c).as_deref() == Some("Terrain"))
                })
                .unwrap_or(Ref::none());
            Some(Variant::Ref(terrain_ref))
        }
        "CurrentPhysicalProperties" => Some(Variant::Bool(true)),
        "Enabled" if doc::is_a(class, "BaseScript") => Some(Variant::Bool(
            !matches!(doc.prop(r, "Disabled"), Some(Variant::Bool(true)))
                && !matches!(doc.prop(r, "Enabled"), Some(Variant::Bool(false))),
        )),
        "ContentText" if matches!(class, "TextLabel" | "TextButton" | "TextBox") => {
            let raw = match doc.prop(r, "Text") {
                Some(Variant::String(t)) => t,
                _ => String::new(),
            };
            let rich = matches!(doc.prop(r, "RichText"), Some(Variant::Bool(true)));
            Some(Variant::String(if rich { strip_rich_text(&raw) } else { raw }))
        }
        "TopLeftRadius" | "TopRightRadius" | "BottomRightRadius" | "BottomLeftRadius" if class == "UICorner" => doc
            .dom
            .get_by_ref(r)
            .and_then(|i| i.properties.get(&ustr(name)).cloned())
            .or_else(|| doc.prop(r, "CornerRadius")),
        "UniqueId"
            if match doc.prop(r, name) {
                Some(Variant::UniqueId(u)) => u.to_string().bytes().all(|c| c == b'0'),
                other => other.is_none(),
            } =>
        {
            Some(Variant::String(format!("{r}")))
        }
        "CustomPhysicalProperties" => Some(Variant::Bool(matches!(
            doc.prop(r, name),
            Some(Variant::PhysicalProperties(PhysicalProperties::Custom(_)))
        ))),
        "AudioContent" if matches!(class, "Sound" | "AudioPlayer") => {
            let read = |prop: &str| match doc.prop(r, prop) {
                Some(Variant::Content(c)) => c.as_uri().unwrap_or("").to_string(),
                Some(Variant::ContentId(c)) => c.as_str().to_string(),
                Some(Variant::String(s)) => s,
                _ => String::new(),
            };
            let uri = read("AudioContent");
            let uri = if !uri.trim().is_empty() {
                uri
            } else {
                read(if class == "Sound" { "SoundId" } else { "Asset" })
            };
            Some(Variant::Content(rbx_dom_weak::types::Content::from(uri)))
        }
        "Pitch" if class == "Sound" => doc
            .dom
            .get_by_ref(r)
            .and_then(|i| {
                i.properties
                    .get(&ustr("PlaybackSpeed"))
                    .or_else(|| i.properties.get(&ustr("Pitch")))
                    .cloned()
            })
            .or_else(|| doc.prop(r, "PlaybackSpeed"))
            .or_else(|| typed_empty(class, "PlaybackSpeed")),
        "Use2022Materials" if class == "MaterialService" => doc
            .dom
            .get_by_ref(r)
            .and_then(|i| {
                i.properties
                    .get(&ustr("Use2022Materials"))
                    .or_else(|| i.properties.get(&ustr("Use2022MaterialsXml")))
                    .cloned()
            })
            .or_else(|| doc.prop(r, name))
            .or_else(|| typed_empty(class, name)),
        _ => doc.prop(r, name).or_else(|| typed_empty(class, name)),
    }
}

fn effective_frame_doc(doc: &doc::Document, r: Ref, f: Frame) -> Frame {
    match f {
        Frame::PartOrigin | Frame::ModelOrigin => {
            if doc.class_of(r).is_some_and(|c| doc::is_a(&c, "Model")) {
                Frame::ModelOrigin
            } else {
                Frame::PartOrigin
            }
        }
        other => other,
    }
}

fn frame_value_doc(doc: &doc::Document, r: Ref, f: Frame) -> Option<Xform> {
    let eff = effective_frame_doc(doc, r, f);
    let ident = Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY };
    let offset = cf_of(doc.prop(r, "PivotOffset")).unwrap_or(ident);
    match eff {
        Frame::PartCFrame => Some(cf_of(doc.prop(r, "CFrame")).unwrap_or(ident)),
        Frame::PartOrigin => {
            let c = cf_of(doc.prop(r, "CFrame")).unwrap_or(ident);
            Some(mul(&c, &offset))
        }
        Frame::PivotOffset => Some(offset),
        Frame::ModelOrigin | Frame::WorldPivot => model_pivot_doc(doc, r),
    }
}

fn has_selected_model_ancestor(doc: &doc::Document, sel_set: &HashSet<Ref>, r: Ref) -> bool {
    let mut cur_anc = doc.dom.get_by_ref(r).map(|i| i.parent());
    while let Some(anc) = cur_anc {
        if sel_set.contains(&anc) && doc.class_of(anc).is_some_and(|c| doc::is_a(&c, "Model")) {
            return true;
        }
        cur_anc = doc.dom.get_by_ref(anc).map(|i| i.parent());
    }
    false
}

fn apply_single_frame_change(
    doc: &doc::Document,
    r: Ref,
    eff: Frame,
    cur: Xform,
    new: Xform,
    changes: &mut Vec<(Ref, rbx_dom_weak::Ustr, Variant)>,
) {
    let cf = |x: &Xform| Variant::CFrame(x.to_cframe());
    let ident = Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY };
    match eff {
        Frame::PartCFrame => changes.push((r, ustr("CFrame"), cf(&new.orthonormalized()))),
        Frame::PivotOffset => changes.push((r, ustr("PivotOffset"), cf(&new.orthonormalized()))),
        Frame::PartOrigin => {
            let offset = cf_of(doc.prop(r, "PivotOffset")).unwrap_or(ident);
            let part = mul(&new, &offset.inverse()).orthonormalized();
            changes.push((r, ustr("CFrame"), cf(&part)));
        }
        Frame::WorldPivot => {
            if let Some(Variant::Ref(pp)) = doc.prop(r, "PrimaryPart") {
                if pp.is_some() {
                    if let Some(primary_cf) = cf_of(doc.prop(pp, "CFrame")) {
                        let new_offset = mul(&primary_cf.inverse(), &new).orthonormalized();
                        changes.push((pp, ustr("PivotOffset"), cf(&new_offset)));
                        return;
                    }
                }
            }
            changes.push((r, ustr("WorldPivotData"), Variant::OptionalCFrame(Some(new.orthonormalized().to_cframe()))));
        }
        Frame::ModelOrigin => {
            let delta = mul(&new, &cur.inverse());
            for desc in doc.dom.descendants_of(r) {
                let p = desc.referent();
                if doc::is_a(desc.class.as_str(), "BasePart") {
                    let c = cf_of(doc.prop(p, "CFrame")).unwrap_or(ident);
                    changes.push((p, ustr("CFrame"), cf(&mul(&delta, &c).orthonormalized())));
                } else if doc::is_a(desc.class.as_str(), "Model") && !has_valid_primary_part(doc, p) {
                    if let Some(wp) = cf_of(doc.prop(p, "WorldPivotData")) {
                        let nwp = mul(&delta, &wp).orthonormalized();
                        changes.push((p, ustr("WorldPivotData"), Variant::OptionalCFrame(Some(nwp.to_cframe()))));
                    }
                }
            }
            if !has_valid_primary_part(doc, r) {
                changes.push((r, ustr("WorldPivotData"), Variant::OptionalCFrame(Some(new.orthonormalized().to_cframe()))));
            }
        }
    }
}

fn set_frame_doc(doc: &mut doc::Document, sel: &[Ref], f: Frame, pos: Option<Vec3>, ori: Option<Vec3>) {
    let mut changes: Vec<(Ref, rbx_dom_weak::Ustr, Variant)> = Vec::new();
    let sel_set: HashSet<Ref> = sel.iter().copied().collect();
    let is_origin = matches!(f, Frame::PartOrigin | Frame::ModelOrigin);
    for &r in sel {
        if is_origin && has_selected_model_ancestor(doc, &sel_set, r) {
            continue;
        }
        let eff = effective_frame_doc(doc, r, f);
        let Some(cur) = frame_value_doc(doc, r, eff) else { continue };
        let new = match (pos, ori) {
            (Some(p), None) => Xform { pos: p, rot: cur.rot },
            (None, Some(o)) => Xform::from_orientation_deg(cur.pos, o),
            (Some(p), Some(o)) => Xform::from_orientation_deg(p, o),
            (None, None) => cur,
        };
        apply_single_frame_change(doc, r, eff, cur, new, &mut changes);
    }
    if changes.is_empty() {
        return;
    }
    let label = match f {
        Frame::PartCFrame => "Set CFrame",
        Frame::PivotOffset => "Set PivotOffset",
        Frame::PartOrigin | Frame::ModelOrigin => "Set Origin",
        Frame::WorldPivot => "Set WorldPivot",
    };
    doc.set_props(label, changes, None);
}

fn set_frame_axis_doc(doc: &mut doc::Document, sel: &[Ref], f: Frame, is_ori: bool, axis: usize, val: f32) {
    if !val.is_finite() || axis >= 3 {
        return;
    }
    let mut changes: Vec<(Ref, rbx_dom_weak::Ustr, Variant)> = Vec::new();
    let sel_set: HashSet<Ref> = sel.iter().copied().collect();
    let is_origin = matches!(f, Frame::PartOrigin | Frame::ModelOrigin);
    for &r in sel {
        if is_origin && has_selected_model_ancestor(doc, &sel_set, r) {
            continue;
        }
        let eff = effective_frame_doc(doc, r, f);
        let Some(cur) = frame_value_doc(doc, r, eff) else { continue };
        let new = if !is_ori {
            let mut p = cur.pos;
            p[axis] = val;
            Xform { pos: p, rot: cur.rot }
        } else {
            let mut o = cur.orientation_deg();
            o[axis] = val;
            Xform::from_orientation_deg(cur.pos, o)
        };
        apply_single_frame_change(doc, r, eff, cur, new, &mut changes);
    }
    if changes.is_empty() {
        return;
    }
    let label = match f {
        Frame::PartCFrame => "Set CFrame",
        Frame::PivotOffset => "Set PivotOffset",
        Frame::PartOrigin | Frame::ModelOrigin => "Set Origin",
        Frame::WorldPivot => "Set WorldPivot",
    };
    doc.set_props(label, changes, None);
}

fn scale_models_doc(doc: &mut doc::Document, sel: &[Ref], new_scale_val: &Variant) {
    let raw_scale = match *new_scale_val {
        Variant::Float32(f) => f,
        Variant::Float64(f) => f as f32,
        Variant::Int32(i) => i as f32,
        Variant::Int64(i) => i as f32,
        _ => return,
    };
    if !raw_scale.is_finite() || raw_scale <= 0.0 {
        return;
    }
    let new_scale = raw_scale.clamp(0.0001, 10000.0);
    let sel_models: HashSet<Ref> = sel
        .iter()
        .copied()
        .filter(|r| doc.class_of(*r).is_some_and(|c| doc::is_a(&c, "Model")))
        .collect();
    let mut changes: Vec<(Ref, rbx_dom_weak::Ustr, Variant)> = Vec::new();
    let ident = Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY };
    for &m in sel {
        if !sel_models.contains(&m) {
            continue;
        }
        if has_selected_model_ancestor(doc, &sel_models, m) {
            continue;
        }
        let old = f32_of(doc.prop(m, "Scale")).filter(|x| x.is_finite() && *x > 1e-6).unwrap_or(1.0);
        let k = new_scale / old;
        if !k.is_finite() || k <= 0.0 {
            continue;
        }
        let pivot = model_pivot_doc(doc, m).unwrap_or(ident);
        for desc in doc.dom.descendants_of(m) {
            let d = desc.referent();
            let dc = desc.class.as_str();
            if doc::is_a(dc, "BasePart") {
                let sz = match doc.prop(d, "Size") {
                    Some(Variant::Vector3(v)) => rustudio_core::math::v3(v),
                    _ => Vec3::new(4.0, 1.2, 2.0),
                };
                changes.push((d, ustr("Size"), Variant::Vector3(rustudio_core::math::rv3(clamp_part_size(sz * k)))));
                if let Some(x) = cf_of(doc.prop(d, "CFrame")) {
                    let npos = pivot.pos + (x.pos - pivot.pos) * k;
                    changes.push((d, ustr("CFrame"), Variant::CFrame(Xform { pos: npos, rot: x.rot }.to_cframe())));
                }
                if let Some(po) = doc.dom.get_by_ref(d).and_then(|i| i.properties.get(&ustr("PivotOffset")).cloned()).and_then(|v| cf_of(Some(v))) {
                    changes.push((d, ustr("PivotOffset"), Variant::CFrame(Xform { pos: po.pos * k, rot: po.rot }.to_cframe())));
                }
            } else if doc::is_a(dc, "Attachment") || dc == "Bone" {
                if let Some(x) = cf_of(doc.prop(d, "CFrame")) {
                    changes.push((d, ustr("CFrame"), Variant::CFrame(Xform { pos: x.pos * k, rot: x.rot }.to_cframe())));
                }
            } else if doc::is_a(dc, "JointInstance") {
                for jp in ["C0", "C1"] {
                    if let Some(x) = cf_of(doc.prop(d, jp)) {
                        changes.push((d, ustr(jp), Variant::CFrame(Xform { pos: x.pos * k, rot: x.rot }.to_cframe())));
                    }
                }
            } else if doc::is_a(dc, "DataModelMesh") {
                let sc = match doc.prop(d, "Scale") {
                    Some(Variant::Vector3(v)) => rustudio_core::math::v3(v),
                    _ => Vec3::ONE,
                };
                changes.push((d, ustr("Scale"), Variant::Vector3(rustudio_core::math::rv3(sc * k))));
                let has_off = doc.dom.get_by_ref(d).is_some_and(|i| i.properties.contains_key(&ustr("Offset")));
                if let Some(Variant::Vector3(off)) = doc.prop(d, "Offset") {
                    let ov = rustudio_core::math::v3(off);
                    if has_off || ov != Vec3::ZERO {
                        changes.push((d, ustr("Offset"), Variant::Vector3(rustudio_core::math::rv3(ov * k))));
                    }
                }
            } else if doc::is_a(dc, "Model") {
                let n_old = f32_of(doc.prop(d, "Scale")).filter(|x| x.is_finite() && *x > 1e-6).unwrap_or(1.0);
                changes.push((d, ustr("Scale"), Variant::Float32((n_old * k).clamp(0.0001, 10000.0))));
                if !has_valid_primary_part(doc, d) {
                    if let Some(wp) = cf_of(doc.prop(d, "WorldPivotData")) {
                        let npos = pivot.pos + (wp.pos - pivot.pos) * k;
                        changes.push((d, ustr("WorldPivotData"), Variant::OptionalCFrame(Some(Xform { pos: npos, rot: wp.rot }.to_cframe()))));
                    }
                }
            }
            // Length / distance properties across constraints, Humanoid, Beam, and Lights.
            let length_props: &[&str] = if doc::is_a(dc, "RopeConstraint") || doc::is_a(dc, "RodConstraint") {
                &["Length", "Thickness"]
            } else if doc::is_a(dc, "SpringConstraint") {
                &["FreeLength", "MinLength", "MaxLength", "Radius", "Thickness"]
            } else if doc::is_a(dc, "PrismaticConstraint") || doc::is_a(dc, "CylindricalConstraint") {
                &["LowerLimit", "UpperLimit", "Size"]
            } else if doc::is_a(dc, "Humanoid") {
                &["HipHeight"]
            } else if doc::is_a(dc, "Beam") {
                &["Width0", "Width1", "CurveSize0", "CurveSize1"]
            } else if doc::is_a(dc, "Light") {
                &["Range"]
            } else {
                &[]
            };
            for &lp in length_props {
                if let Some(orig) = doc.prop(d, lp) {
                    if let Some(val) = number_of(&orig).filter(|x| x.is_finite()) {
                        changes.push((d, ustr(lp), number_like(&orig, val * k as f64)));
                    }
                }
            }
        }
        changes.push((m, ustr("Scale"), Variant::Float32(new_scale)));
    }
    if !changes.is_empty() {
        doc.set_props("Set Scale", changes, None);
    }
}

fn set_attachment_world_prop_doc(doc: &mut doc::Document, sel: &[Ref], name: &str, v: &Variant) {
    let mut changes: Vec<(Ref, rbx_dom_weak::Ustr, Variant)> = Vec::new();
    for &r in sel {
        let Some(c) = doc.class_of(r) else { continue };
        if !doc::is_a(c.as_str(), "Attachment") && c != "Bone" {
            continue;
        }
        let (parent_world, local, cur_world) = attachment_world_xform(doc, r);
        let new_local = match (name, v) {
            ("WorldCFrame", Variant::CFrame(wcf)) => {
                mul(&parent_world.inverse(), &Xform::from_cframe(wcf)).orthonormalized()
            }
            ("WorldPosition", Variant::Vector3(wpos)) => {
                let p = rustudio_core::math::v3(*wpos);
                if !p.is_finite() { continue; }
                let new_world = Xform { pos: p, rot: cur_world.rot };
                mul(&parent_world.inverse(), &new_world).orthonormalized()
            }
            ("WorldOrientation", Variant::Vector3(wori)) => {
                let o = rustudio_core::math::v3(*wori);
                if !o.is_finite() { continue; }
                let new_world = Xform::from_orientation_deg(cur_world.pos, o);
                mul(&parent_world.inverse(), &new_world).orthonormalized()
            }
            ("Axis", Variant::Vector3(ax)) => attachment_cframe_from_axis(local, rustudio_core::math::v3(*ax), false),
            ("SecondaryAxis", Variant::Vector3(sax)) => attachment_cframe_from_axis(local, rustudio_core::math::v3(*sax), true),
            ("WorldAxis", Variant::Vector3(wax)) => {
                let local_ax = parent_world.rot.transpose() * rustudio_core::math::v3(*wax);
                attachment_cframe_from_axis(local, local_ax, false)
            }
            ("WorldSecondaryAxis", Variant::Vector3(wsax)) => {
                let local_sax = parent_world.rot.transpose() * rustudio_core::math::v3(*wsax);
                attachment_cframe_from_axis(local, local_sax, true)
            }
            _ => continue,
        };
        changes.push((r, ustr("CFrame"), Variant::CFrame(new_local.to_cframe())));
    }
    if !changes.is_empty() {
        doc.set_props(&format!("Set {name}"), changes, None);
    }
}

fn set_cframe_part_doc(doc: &mut doc::Document, sel: &[Ref], name: &str, is_ori: bool, val: Vec3) {
    let mut changes: Vec<(Ref, rbx_dom_weak::Ustr, Variant)> = Vec::new();
    let ident = Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY };
    for &r in sel {
        let Some(c) = doc.class_of(r) else { continue };
        if name == "WorldCFrame" && (doc::is_a(c.as_str(), "Attachment") || c == "Bone") {
            let (parent_world, _, cur_world) = attachment_world_xform(doc, r);
            let new_world = if !is_ori {
                Xform { pos: val, rot: cur_world.rot }
            } else {
                Xform::from_orientation_deg(cur_world.pos, val)
            };
            let local_cf = mul(&parent_world.inverse(), &new_world).orthonormalized();
            changes.push((r, ustr("CFrame"), Variant::CFrame(local_cf.to_cframe())));
        } else if has_prop(c.as_str(), name) {
            let orig = read_prop_value_doc(doc, None, r, c.as_str(), name);
            let is_opt = matches!(orig, Some(Variant::OptionalCFrame(_)));
            let cur = cf_of(orig).unwrap_or(ident);
            let new_xf = if !is_ori {
                Xform { pos: val, rot: cur.rot }
            } else {
                Xform::from_orientation_deg(cur.pos, val)
            };
            let cf = new_xf.orthonormalized().to_cframe();
            let var = if is_opt { Variant::OptionalCFrame(Some(cf)) } else { Variant::CFrame(cf) };
            changes.push((r, ustr(name), var));
        }
    }
    if !changes.is_empty() {
        doc.set_props(&format!("Set {name}"), changes, None);
    }
}

fn set_cframe_axis_doc(doc: &mut doc::Document, sel: &[Ref], name: &str, is_ori: bool, axis: usize, val: f32) {
    if !val.is_finite() || axis >= 3 {
        return;
    }
    let mut changes: Vec<(Ref, rbx_dom_weak::Ustr, Variant)> = Vec::new();
    let ident = Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY };
    for &r in sel {
        let Some(c) = doc.class_of(r) else { continue };
        if name == "WorldCFrame" && (doc::is_a(c.as_str(), "Attachment") || c == "Bone") {
            let (parent_world, _, cur_world) = attachment_world_xform(doc, r);
            let new_world = if !is_ori {
                let mut p = cur_world.pos;
                p[axis] = val;
                Xform { pos: p, rot: cur_world.rot }
            } else {
                let mut o = cur_world.orientation_deg();
                o[axis] = val;
                Xform::from_orientation_deg(cur_world.pos, o)
            };
            let local_cf = mul(&parent_world.inverse(), &new_world).orthonormalized();
            changes.push((r, ustr("CFrame"), Variant::CFrame(local_cf.to_cframe())));
        } else if has_prop(c.as_str(), name) {
            let orig = read_prop_value_doc(doc, None, r, c.as_str(), name);
            let is_opt = matches!(orig, Some(Variant::OptionalCFrame(_)));
            let cur = cf_of(orig).unwrap_or(ident);
            let new_xf = if !is_ori {
                let mut p = cur.pos;
                p[axis] = val;
                Xform { pos: p, rot: cur.rot }
            } else {
                let mut o = cur.orientation_deg();
                o[axis] = val;
                Xform::from_orientation_deg(cur.pos, o)
            };
            let cf = new_xf.orthonormalized().to_cframe();
            let var = if is_opt { Variant::OptionalCFrame(Some(cf)) } else { Variant::CFrame(cf) };
            changes.push((r, ustr(name), var));
        }
    }
    if !changes.is_empty() {
        doc.set_props(&format!("Set {name}"), changes, None);
    }
}

fn edit_attrs_doc(doc: &mut doc::Document, sel: &[Ref], label: &str, f: impl Fn(&mut Attributes)) {
    let changes: Vec<(Ref, rbx_dom_weak::Ustr, Variant)> = sel
        .iter()
        .map(|&r| {
            let mut attrs = match doc.prop(r, "Attributes") {
                Some(Variant::Attributes(a)) => a,
                _ => Attributes::new(),
            };
            f(&mut attrs);
            (r, ustr("Attributes"), Variant::Attributes(attrs))
        })
        .collect();
    if !changes.is_empty() {
        doc.set_props(label, changes, None);
    }
}

fn edit_tags_doc(doc: &mut doc::Document, sel: &[Ref], f: impl Fn(&mut Vec<String>)) {
    let changes = sel
        .iter()
        .map(|r| {
            let mut tags: Vec<String> = match doc.prop(*r, "Tags") {
                Some(Variant::Tags(t)) => t.iter().map(|s| s.to_string()).collect(),
                _ => Vec::new(),
            };
            f(&mut tags);
            (*r, ustr("Tags"), Variant::Tags(Tags::from(tags)))
        })
        .collect();
    doc.set_props("Set Tags", changes, None);
}

fn frame_for_label(class: &str, label: &str) -> Option<Frame> {
    for cat in crate::props_layout::rows(class, true) {
        for row in cat.rows {
            if let Row::Frame(l, f) = row {
                if l == label {
                    return Some(f);
                }
            }
        }
    }
    None
}

/// Commits an in-progress text cell edit against the previously active selection
/// before switching selection or clearing the panel.
fn commit_text_edit_doc(doc: &mut doc::Document, prev_sel: &[Ref], key: &str, text: &str) {
    let valid: Vec<Ref> = prev_sel.iter().copied().filter(|&r| doc.dom.get_by_ref(r).is_some()).collect();
    let Some(&first) = valid.first() else {
        return;
    };
    let Some(class) = doc.class_of(first).map(|c| c.to_string()) else {
        return;
    };

    if key == "tag:new" {
        let t = text.trim();
        if !t.is_empty() {
            apply_prop_edit_doc(doc, &valid, first, Edit::AddTag(t.to_string()));
        }
        return;
    }

    if let Some(rest) = key.strip_prefix("attr:") {
        if let Some((attr_name, part)) = rest.rsplit_once('.').filter(|(_, p)| matches!(*p, "Position" | "Orientation")) {
            if let Some(Variant::Attributes(attrs)) = doc.prop(first, "Attributes") {
                if let Some(Variant::CFrame(cf)) = attrs.get(attr_name) {
                    if let Some(nv) = parse_v3(text) {
                        let cur_xf = Xform::from_cframe(cf);
                        let ncf = if part == "Position" {
                            Xform { pos: nv, rot: cur_xf.rot }.to_cframe()
                        } else {
                            Xform::from_orientation_deg(cur_xf.pos, nv).to_cframe()
                        };
                        apply_prop_edit_doc(doc, &valid, first, Edit::SetAttr(attr_name.to_string(), Variant::CFrame(ncf)));
                    }
                }
            }
            return;
        }
        let attr_val = match doc.prop(first, "Attributes") {
            Some(Variant::Attributes(attrs)) => attrs.get(rest).cloned(),
            _ => None,
        };
        if let Some(val) = attr_val {
            let next = match &val {
                Variant::String(_) => Some(Variant::String(text.to_string())),
                Variant::Vector3(_) => parse_v3(text).map(|n| Variant::Vector3(rustudio_core::math::rv3(n))),
                Variant::Color3(_) => parse_nums(text, 3).map(|n| {
                    Variant::Color3(Color3::new(
                        n[0].clamp(0.0, 255.0) / 255.0,
                        n[1].clamp(0.0, 255.0) / 255.0,
                        n[2].clamp(0.0, 255.0) / 255.0,
                    ))
                }),
                Variant::CFrame(cf) => parse_v3(text).map(|np| {
                    let cur_xf = Xform::from_cframe(cf);
                    Variant::CFrame(Xform { pos: np, rot: cur_xf.rot }.to_cframe())
                }),
                _ => parse_like(&val, text),
            };
            if let Some(nv) = next {
                apply_prop_edit_doc(doc, &valid, first, Edit::SetAttr(rest.to_string(), nv));
            }
        }
        return;
    }

    let parts: Vec<&str> = key.split('.').collect();
    if parts.len() == 2 && matches!(parts[1], "Position" | "Orientation") {
        if let Some(f) = frame_for_label(&class, parts[0]) {
            if let Some(nv) = parse_v3(text) {
                let (pos, ori) = if parts[1] == "Position" { (Some(nv), None) } else { (None, Some(nv)) };
                apply_prop_edit_doc(doc, &valid, first, Edit::Frame(f, pos, ori));
            }
            return;
        }
    }
    if parts.len() == 3 && matches!(parts[1], "Position" | "Orientation") {
        if let Some(ax_idx) = match parts[2] { "X" => Some(0), "Y" => Some(1), "Z" => Some(2), _ => None } {
            if let Some(f) = frame_for_label(&class, parts[0]) {
                if let Ok(x) = text.trim().parse::<f32>() {
                    apply_prop_edit_doc(doc, &valid, first, Edit::FrameAxis(f, parts[1] == "Orientation", ax_idx, x));
                }
                return;
            }
        }
    }

    let prop = parts[0];
    let Some(value) = read_prop_value_doc(doc, None, first, &class, prop).or_else(|| {
        valid.iter().skip(1).find_map(|&r| {
            let c = doc.class_of(r)?;
            read_prop_value_doc(doc, None, r, c.as_str(), prop)
        })
    }) else {
        return;
    };

    match parts.as_slice() {
        [_] => {
            let edit = match &value {
                Variant::Vector3(_) => parse_v3(text).map(|n| Edit::Prop(prop.to_string(), Variant::Vector3(rustudio_core::math::rv3(n)))),
                Variant::Color3(_) | Variant::Color3uint8(_) => parse_nums(text, 3).map(|n| {
                    let c = [n[0].clamp(0.0, 255.0) as u8, n[1].clamp(0.0, 255.0) as u8, n[2].clamp(0.0, 255.0) as u8];
                    Edit::Prop(prop.to_string(), color_variant(&value, c))
                }),
                other => parse_like(other, text).map(|nv| Edit::Prop(prop.to_string(), nv)),
            };
            if let Some(e) = edit {
                apply_prop_edit_doc(doc, &valid, first, e);
            }
        }
        [_, sub] => {
            let edit = match (&value, *sub) {
                (Variant::Vector3(v3), "X" | "Y" | "Z") => {
                    let idx = match *sub { "X" => 0, "Y" => 1, _ => 2 };
                    text.trim().parse::<f32>().ok().map(|x| {
                        if valid.len() > 1 {
                            Edit::PropAxis(prop.to_string(), idx, x)
                        } else {
                            let mut n = rustudio_core::math::v3(*v3);
                            n[idx] = x;
                            Edit::Prop(prop.to_string(), Variant::Vector3(rustudio_core::math::rv3(n)))
                        }
                    })
                }
                (Variant::Vector2(v2), "X" | "Y") => {
                    let idx = if *sub == "X" { 0 } else { 1 };
                    text.trim().parse::<f32>().ok().map(|x| {
                        if valid.len() > 1 {
                            Edit::PropAxis(prop.to_string(), idx, x)
                        } else {
                            let mut n = [v2.x, v2.y];
                            n[idx] = x;
                            Edit::Prop(prop.to_string(), Variant::Vector2(Vector2::new(n[0], n[1])))
                        }
                    })
                }
                (Variant::CFrame(_) | Variant::OptionalCFrame(_), "Position" | "Orientation") => {
                    parse_v3(text).map(|nv| Edit::CFramePart(prop.to_string(), *sub == "Orientation", nv))
                }
                (Variant::UDim(u), "Scale" | "Offset") => {
                    if *sub == "Scale" {
                        text.trim().parse::<f32>().ok().map(|x| Edit::Prop(prop.to_string(), Variant::UDim(UDim::new(x, u.offset))))
                    } else {
                        text.trim().parse::<f64>().ok().map(|x| Edit::Prop(prop.to_string(), Variant::UDim(UDim::new(u.scale, x.round() as i32))))
                    }
                }
                (Variant::UDim2(u), "X" | "Y") => parse_udim(text).map(|nu| {
                    let next = if *sub == "X" { UDim2::new(nu, u.y) } else { UDim2::new(u.x, nu) };
                    Edit::Prop(prop.to_string(), Variant::UDim2(next))
                }),
                (Variant::NumberRange(nr), "Min" | "Max") => text.trim().parse::<f32>().ok().map(|x| {
                    let next = if *sub == "Min" { NumberRange::new(x, nr.max.max(x)) } else { NumberRange::new(nr.min.min(x), x) };
                    Edit::Prop(prop.to_string(), Variant::NumberRange(next))
                }),
                (Variant::Rect(rc), "Min" | "Max") => parse_nums(text, 2).map(|nums| {
                    let nv = Vector2::new(nums[0], nums[1]);
                    let next = if *sub == "Min" { RbxRect::new(nv, rc.max) } else { RbxRect::new(rc.min, nv) };
                    Edit::Prop(prop.to_string(), Variant::Rect(next))
                }),
                (Variant::Vector2int16(v2), "X" | "Y") => text.trim().parse::<i16>().ok().map(|x| {
                    let mut next = *v2;
                    if *sub == "X" { next.x = x; } else { next.y = x; }
                    Edit::Prop(prop.to_string(), Variant::Vector2int16(next))
                }),
                (Variant::Vector3int16(v3), "X" | "Y" | "Z") => text.trim().parse::<i16>().ok().map(|x| {
                    let mut next = *v3;
                    match *sub { "X" => next.x = x, "Y" => next.y = x, _ => next.z = x }
                    Edit::Prop(prop.to_string(), Variant::Vector3int16(next))
                }),
                (Variant::Bool(true), "Density" | "Friction" | "Elasticity" | "FrictionWeight" | "ElasticityWeight" | "AcousticAbsorption") if prop == "CustomPhysicalProperties" => {
                    text.trim().parse::<f32>().ok().map(|nv| {
                        let cur_pp = match doc.prop(first, "CustomPhysicalProperties") {
                            Some(Variant::PhysicalProperties(PhysicalProperties::Custom(c))) => c,
                            _ => CustomPhysicalProperties::new(0.7, 0.3, 0.5, 1.0, 1.0, 1.0),
                        };
                        let d = if *sub == "Density" { nv.clamp(0.01, 100.0) } else { cur_pp.density() };
                        let fr = if *sub == "Friction" { nv.clamp(0.0, 2.0) } else { cur_pp.friction() };
                        let el = if *sub == "Elasticity" { nv.clamp(0.0, 1.0) } else { cur_pp.elasticity() };
                        let fw = if *sub == "FrictionWeight" { nv.clamp(0.0, 100.0) } else { cur_pp.friction_weight() };
                        let ew = if *sub == "ElasticityWeight" { nv.clamp(0.0, 100.0) } else { cur_pp.elasticity_weight() };
                        let aa = if *sub == "AcousticAbsorption" { nv.max(0.0) } else { cur_pp.acoustic_absorption() };
                        Edit::Prop(
                            "CustomPhysicalProperties".into(),
                            Variant::PhysicalProperties(PhysicalProperties::Custom(CustomPhysicalProperties::new(d, fr, el, fw, ew, aa))),
                        )
                    })
                }
                _ => None,
            };
            if let Some(e) = edit {
                apply_prop_edit_doc(doc, &valid, first, e);
            }
        }
        [_, sub1, sub2] => {
            let edit = match (&value, *sub1, *sub2) {
                (Variant::CFrame(_) | Variant::OptionalCFrame(_), "Position" | "Orientation", "X" | "Y" | "Z") => {
                    let ax_idx = match *sub2 { "X" => 0, "Y" => 1, _ => 2 };
                    text.trim().parse::<f32>().ok().map(|x| {
                        Edit::CFrameAxis(prop.to_string(), *sub1 == "Orientation", ax_idx, x)
                    })
                }
                (Variant::UDim2(u), "X" | "Y", "Scale" | "Offset") => {
                    let cur = if *sub1 == "X" { u.x } else { u.y };
                    let next_u = if *sub2 == "Scale" {
                        text.trim().parse::<f32>().ok().map(|x| UDim::new(x, cur.offset))
                    } else {
                        text.trim().parse::<f64>().ok().map(|x| UDim::new(cur.scale, x.round() as i32))
                    };
                    next_u.map(|nu| {
                        let next = if *sub1 == "X" { UDim2::new(nu, u.y) } else { UDim2::new(u.x, nu) };
                        Edit::Prop(prop.to_string(), Variant::UDim2(next))
                    })
                }
                (Variant::Rect(rc), "Min" | "Max", "X" | "Y") => text.trim().parse::<f32>().ok().map(|x| {
                    let mut nv = if *sub1 == "Min" { rc.min } else { rc.max };
                    if *sub2 == "X" { nv.x = x; } else { nv.y = x; }
                    let next = if *sub1 == "Min" { RbxRect::new(nv, rc.max) } else { RbxRect::new(rc.min, nv) };
                    Edit::Prop(prop.to_string(), Variant::Rect(next))
                }),
                _ => None,
            };
            if let Some(e) = edit {
                apply_prop_edit_doc(doc, &valid, first, e);
            }
        }
        _ => {}
    }
}

/// Returns `true` when property `name` on `class` must be treated as read-only
/// in the Properties panel and edit pipeline.
pub(crate) fn is_prop_read_only(class: &str, name: &str, ro_api: bool, any_parent_is_root: bool) -> bool {
    ro_api
        || crate::props_layout::is_known_read_only_prop(class, name)
        || (name == "Parent" && any_parent_is_root)
}

/// Checks whether property `name` is read-only for any selected instance in `doc`.
pub(crate) fn is_prop_read_only_for_doc(doc: &doc::Document, sel: &[Ref], name: &str) -> bool {
    let any_parent_is_root = sel
        .iter()
        .any(|&r| doc.dom.get_by_ref(r).is_some_and(|i| i.parent() == doc.dom.root_ref()));
    sel.iter().any(|&r| {
        let Some(class) = doc.class_of(r) else {
            return false;
        };
        let ro_api = rustudio_core::api::get()
            .and_then(|a| a.lookup(class.as_str(), name))
            .is_some_and(|(_, m)| m.read_only);
        is_prop_read_only(class.as_str(), name, ro_api, any_parent_is_root)
    })
}

fn apply_prop_edit_doc(doc: &mut doc::Document, sel: &[Ref], first: Ref, e: Edit) {
    match &e {
        Edit::Prop(name, _)
        | Edit::PropAxis(name, _, _)
        | Edit::CFramePart(name, _, _)
        | Edit::CFrameAxis(name, _, _, _)
            if is_prop_read_only_for_doc(doc, sel, name) =>
        {
            return;
        }
        _ => {}
    }
    match e {
        Edit::Prop(name, v) if name == "Scale" && sel.iter().any(|r| doc.class_of(*r).is_some_and(|c| doc::is_a(&c, "Model"))) => {
            scale_models_doc(doc, sel, &v);
        }
        Edit::Prop(name, v)
            if matches!(
                name.as_str(),
                "WorldCFrame" | "WorldPosition" | "WorldOrientation" | "WorldAxis" | "WorldSecondaryAxis" | "Axis" | "SecondaryAxis"
            ) && sel.iter().any(|r| doc.class_of(*r).is_some_and(|c| doc::is_a(&c, "Attachment") || c == "Bone")) =>
        {
            set_attachment_world_prop_doc(doc, sel, &name, &v);
        }
        Edit::Prop(name, v) if name == "CornerRadius" && doc.class_of(first).as_deref() == Some("UICorner") => {
            let mut batch = Vec::new();
            for &r in sel {
                if doc.class_of(r).as_deref() == Some("UICorner") {
                    for prop in ["CornerRadius", "TopLeftRadius", "TopRightRadius", "BottomRightRadius", "BottomLeftRadius"] {
                        batch.push((r, ustr(prop), v.clone()));
                    }
                }
            }
            doc.set_props("Set CornerRadius", batch, None);
        }
        Edit::Prop(name, v) if name == "Name" => {
            if let Variant::String(n) = v {
                let n = n.trim().to_string();
                if !n.is_empty() {
                    doc.rename_many(sel, &n);
                }
            }
        }
        // Editing BrickColor on a BasePart syncs both Color (Color3uint8) and BrickColor.
        Edit::Prop(name, Variant::BrickColor(b))
            if name == "BrickColor" && sel.iter().any(|r| doc.class_of(*r).is_some_and(|c| doc::is_a(&c, "BasePart"))) =>
        {
            let rgb = rustudio_render::scene::brick_rgb(b);
            let mut changes = Vec::new();
            for &r in sel {
                let Some(c) = doc.class_of(r) else { continue };
                if doc::is_a(c.as_str(), "BasePart") {
                    changes.push((r, ustr("Color"), Variant::Color3uint8(Color3uint8::new(rgb[0], rgb[1], rgb[2]))));
                    changes.push((r, ustr("BrickColor"), Variant::BrickColor(b)));
                } else if has_prop(c.as_str(), "BrickColor") {
                    changes.push((r, ustr("BrickColor"), Variant::BrickColor(b)));
                }
            }
            if !changes.is_empty() {
                doc.set_props("Set BrickColor", changes, None);
            }
        }
        // Editing Color on a BasePart writes Color3uint8 and syncs BrickColor if stored.
        Edit::Prop(name, v)
            if name == "Color" && sel.iter().any(|r| doc.class_of(*r).is_some_and(|c| doc::is_a(&c, "BasePart"))) =>
        {
            let rgb = match &v {
                Variant::Color3uint8(c) => Some([c.r, c.g, c.b]),
                Variant::Color3(c) => Some([
                    (c.r * 255.0).round().clamp(0.0, 255.0) as u8,
                    (c.g * 255.0).round().clamp(0.0, 255.0) as u8,
                    (c.b * 255.0).round().clamp(0.0, 255.0) as u8,
                ]),
                _ => None,
            };
            let mut changes = Vec::new();
            for &r in sel {
                let Some(c) = doc.class_of(r) else { continue };
                if doc::is_a(c.as_str(), "BasePart") {
                    if let Some(rgb) = rgb {
                        changes.push((r, ustr("Color"), Variant::Color3uint8(Color3uint8::new(rgb[0], rgb[1], rgb[2]))));
                        if doc.dom.get_by_ref(r).is_some_and(|i| i.properties.contains_key(&ustr("BrickColor"))) {
                            changes.push((r, ustr("BrickColor"), Variant::BrickColor(nearest_brick(rgb))));
                        }
                    }
                } else if has_prop(c.as_str(), "Color") {
                    changes.push((r, ustr("Color"), v.clone()));
                }
            }
            if !changes.is_empty() {
                doc.set_props("Set Color", changes, None);
            }
        }
        // A script's Enabled box sets Enabled and clears an old Disabled.
        Edit::Prop(name, Variant::Bool(on))
            if name == "Enabled" && doc.class_of(first).is_some_and(|c| doc::is_a(&c, "BaseScript")) =>
        {
            let changes = sel
                .iter()
                .copied()
                .filter(|r| doc.class_of(*r).is_some_and(|c| doc::is_a(&c, "BaseScript")))
                .flat_map(|r| [(r, ustr("Enabled"), Variant::Bool(on)), (r, ustr("Disabled"), Variant::Bool(!on))])
                .collect();
            doc.set_props("Set Enabled", changes, None);
        }
        // Ticking CustomPhysicalProperties starts from Plastic's values.
        Edit::Prop(name, Variant::Bool(on)) if name == "CustomPhysicalProperties" => {
            let v = Variant::PhysicalProperties(if on {
                PhysicalProperties::Custom(CustomPhysicalProperties::new(0.7, 0.3, 0.5, 1.0, 1.0, 1.0))
            } else {
                PhysicalProperties::Default
            });
            let changes = sel
                .iter()
                .copied()
                .filter(|r| doc.class_of(*r).is_some_and(|c| doc::is_a(&c, "BasePart") || c == "MaterialVariant"))
                .map(|r| (r, ustr("CustomPhysicalProperties"), v.clone()))
                .collect();
            doc.set_props("Set CustomPhysicalProperties", changes, None);
        }
        Edit::Prop(name, v)
            if matches!(name.as_str(), "AudioContent" | "SoundId" | "Asset")
                && matches!(&v, Variant::Content(_) | Variant::ContentId(_))
                && doc.class_of(first).is_some_and(|cl| matches!(cl.as_str(), "Sound" | "AudioPlayer")) =>
        {
            let uri = match &v {
                Variant::Content(c) => c.as_uri().unwrap_or("").to_string(),
                Variant::ContentId(c) => c.as_str().to_string(),
                _ => String::new(),
            };
            let content_val = Variant::Content(rbx_dom_weak::types::Content::from(uri.clone()));
            let cid_val = Variant::ContentId(uri.into());
            let mut changes = Vec::new();
            for &r in sel {
                match doc.class_of(r).as_deref() {
                    Some("Sound") => {
                        changes.push((r, ustr("AudioContent"), content_val.clone()));
                        changes.push((r, ustr("SoundId"), cid_val.clone()));
                    }
                    Some("AudioPlayer") => {
                        changes.push((r, ustr("AudioContent"), content_val.clone()));
                        changes.push((r, ustr("Asset"), cid_val.clone()));
                    }
                    _ => {}
                }
            }
            doc.set_props(&format!("Set {name}"), changes, None);
        }
        Edit::Prop(name, v)
            if matches!(name.as_str(), "MeshContent" | "MeshId")
                && matches!(&v, Variant::Content(_) | Variant::ContentId(_)) =>
        {
            let uri = match &v {
                Variant::Content(c) => c.as_uri().unwrap_or("").to_string(),
                Variant::ContentId(c) => c.as_str().to_string(),
                _ => String::new(),
            };
            let content_val = Variant::Content(rbx_dom_weak::types::Content::from(uri.clone()));
            let cid_val = Variant::ContentId(uri.into());
            let mut changes = Vec::new();
            for &r in sel {
                let Some(c) = doc.class_of(r) else { continue };
                if has_prop(c.as_str(), "MeshContent") {
                    changes.push((r, ustr("MeshContent"), content_val.clone()));
                }
                if has_prop(c.as_str(), "MeshId") {
                    changes.push((r, ustr("MeshId"), cid_val.clone()));
                }
            }
            if !changes.is_empty() {
                doc.set_props(&format!("Set {name}"), changes, None);
            }
        }
        Edit::Prop(name, v)
            if name == "Pitch"
                && sel.iter().any(|r| doc.class_of(*r).as_deref() == Some("Sound")) =>
        {
            let changes: Vec<_> = sel
                .iter()
                .copied()
                .filter(|r| doc.class_of(*r).as_deref() == Some("Sound"))
                .map(|r| (r, ustr("PlaybackSpeed"), v.clone()))
                .collect();
            if !changes.is_empty() {
                doc.set_props("Set PlaybackSpeed", changes, None);
            }
        }
        Edit::Prop(name, Variant::Bool(on))
            if name == "Use2022Materials"
                && sel.iter().any(|r| doc.class_of(*r).as_deref() == Some("MaterialService")) =>
        {
            let changes: Vec<_> = sel
                .iter()
                .copied()
                .filter(|r| doc.class_of(*r).as_deref() == Some("MaterialService"))
                .flat_map(|r| {
                    [
                        (r, ustr("Use2022Materials"), Variant::Bool(on)),
                        (r, ustr("Use2022MaterialsXml"), Variant::Bool(on)),
                    ]
                })
                .collect();
            if !changes.is_empty() {
                doc.set_props("Set Use2022Materials", changes, None);
            }
        }
        Edit::Prop(name, v) => {
            let targets: Vec<Ref> = sel
                .iter()
                .copied()
                .filter(|r| doc.class_of(*r).is_some_and(|c| has_prop(&c, &name)))
                .collect();
            let mut changes = Vec::new();
            for &r in &targets {
                let Some(c) = doc.class_of(r) else { continue };
                let clamped = match (&name as &str, &v) {
                    ("Size", Variant::Vector3(v3)) if doc::is_a(c.as_str(), "BasePart") => {
                        Variant::Vector3(rustudio_core::math::rv3(clamp_part_size(rustudio_core::math::v3(*v3))))
                    }
                    ("Scale", Variant::Float32(f)) if c == "UIScale" => {
                        Variant::Float32(if f.is_finite() { f.max(0.0) } else { 0.0 })
                    }
                    ("Scale", Variant::Float64(f)) if c == "UIScale" => {
                        Variant::Float64(if f.is_finite() { f.max(0.0) } else { 0.0 })
                    }
                    _ => v.clone(),
                };
                changes.push((r, ustr(&name), clamped));
            }
            if !changes.is_empty() {
                doc.set_props(&format!("Set {name}"), changes, Some(format!("prop:{name}:{targets:?}")));
            }
        }
        Edit::PropAxis(name, axis, val)
            if matches!(name.as_str(), "WorldPosition" | "WorldOrientation")
                && sel.iter().any(|r| doc.class_of(*r).is_some_and(|c| doc::is_a(&c, "Attachment") || c == "Bone")) =>
        {
            set_cframe_axis_doc(doc, sel, "WorldCFrame", name == "WorldOrientation", axis, val);
        }
        Edit::PropAxis(name, axis, val) => {
            let mut changes = Vec::new();
            for &r in sel {
                let Some(c) = doc.class_of(r) else { continue };
                if !has_prop(c.as_str(), &name) {
                    continue;
                }
                match read_prop_value_doc(doc, None, r, c.as_str(), &name) {
                    Some(Variant::Vector3(v3)) if axis < 3 => {
                        let mut g = rustudio_core::math::v3(v3);
                        g[axis] = val;
                        if name == "Size" && doc::is_a(c.as_str(), "BasePart") {
                            g = clamp_part_size(g);
                        }
                        changes.push((r, ustr(&name), Variant::Vector3(rustudio_core::math::rv3(g))));
                    }
                    Some(Variant::Vector2(v2)) if axis < 2 => {
                        let mut xy = [v2.x, v2.y];
                        xy[axis] = val;
                        changes.push((
                            r,
                            ustr(&name),
                            Variant::Vector2(rbx_dom_weak::types::Vector2::new(xy[0], xy[1])),
                        ));
                    }
                    _ => {}
                }
            }
            if !changes.is_empty() {
                doc.set_props(&format!("Set {name}"), changes, None);
            }
        }
        Edit::Frame(f, pos, ori) => set_frame_doc(doc, sel, f, pos, ori),
        Edit::FrameAxis(f, is_ori, axis, val) => set_frame_axis_doc(doc, sel, f, is_ori, axis, val),
        Edit::CFramePart(name, is_ori, val) => set_cframe_part_doc(doc, sel, &name, is_ori, val),
        Edit::CFrameAxis(name, is_ori, axis, val) => set_cframe_axis_doc(doc, sel, &name, is_ori, axis, val),
        Edit::Reparent(target) => {
            doc.reparent(sel, target);
        }
        Edit::AddTag(t) => edit_tags_doc(doc, sel, |tags| {
            if !tags.contains(&t) {
                tags.push(t.clone());
            }
        }),
        Edit::RemoveTag(t) => edit_tags_doc(doc, sel, |tags| tags.retain(|x| *x != t)),
        Edit::SetAttr(k, v) => edit_attrs_doc(doc, sel, &format!("Set Attribute {k}"), |attrs| {
            attrs.insert(k.clone(), v.clone());
        }),
        Edit::RemoveAttr(k) => edit_attrs_doc(doc, sel, &format!("Remove Attribute {k}"), |attrs| {
            let mut rebuilt = Attributes::new();
            for (ek, ev) in attrs.iter() {
                if ek.as_str() != k.as_str() {
                    rebuilt.insert(ek.clone(), ev.clone());
                }
            }
            *attrs = rebuilt;
        }),
    }
}

/// A property with no stored value and no default in the reflection
/// database (IgnoreGuiInset, AbsoluteSize…): the empty value of its type.
fn typed_empty(class: &str, prop: &str) -> Option<Variant> {
    use rbx_dom_weak::types::VariantType as T;
    if prop == "Scale" && doc::is_a(class, "Model") {
        return Some(Variant::Float32(1.0));
    }
    if prop == "Scale" && doc::is_a(class, "DataModelMesh") {
        return Some(Variant::Vector3(Vector3::new(1.0, 1.0, 1.0)));
    }
    // Specific 2026 Studio defaults for post-0.741 UI properties
    match (class, prop) {
        ("UIGradient", "Scale") | ("UIScale", "Scale") => return Some(Variant::Float32(1.0)),
        ("UIGradient", "Type") | ("UIGradient", "TileMode") => return Some(Variant::Enum(Enum::from_u32(0))),
        ("UIBlur", "Enabled") => return Some(Variant::Bool(true)),
        ("UIBlur", "Color") => return Some(Variant::Color3(Color3::new(1.0, 1.0, 1.0))),
        ("UIBlur", "Strength") => return Some(Variant::Enum(Enum::from_u32(2))),
        (_, "CollisionGroup") => return Some(Variant::String("Default".to_string())),
        ("UIBlur", "Transparency") => return Some(Variant::Float32(0.0)),
        ("UIShadow", "Enabled") | ("UIShadow", "ShowBehindParent") => return Some(Variant::Bool(true)),
        ("UIShadow", "Transparency") => return Some(Variant::Float32(0.5)),
        ("UIShadow", "BlurRadius") => return Some(Variant::UDim(UDim::new(0.0, 8))),
        ("UIShadow", "Offset") => return Some(Variant::UDim2(UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 4)))),
        _ => {}
    }
    let db = doc::db();
    if let Some(desc) = db.classes.get(class) {
        if let Some(ty) = db.superclasses_iter(desc).find_map(|c| match &c.properties.get(prop)?.data_type {
            rbx_reflection::DataType::Value(t) => Some(*t),
            _ => None,
        }) {
            return Some(match ty {
                T::Bool => Variant::Bool(false),
                T::Float32 => Variant::Float32(0.0),
                T::Float64 => Variant::Float64(0.0),
                T::Int32 => Variant::Int32(0),
                T::Int64 => Variant::Int64(0),
                T::String => Variant::String(String::new()),
                T::Color3 => Variant::Color3(Color3::new(1.0, 1.0, 1.0)),
                T::Color3uint8 => Variant::Color3uint8(Color3uint8::new(255, 255, 255)),
                T::BrickColor => Variant::BrickColor(BrickColor::MediumStoneGrey),
                T::Vector2 => Variant::Vector2(Vector2::new(0.0, 0.0)),
                T::Vector3 => Variant::Vector3(rbx_dom_weak::types::Vector3::new(0.0, 0.0, 0.0)),
                T::Vector2int16 => Variant::Vector2int16(Vector2int16::new(0, 0)),
                T::Vector3int16 => Variant::Vector3int16(Vector3int16::new(0, 0, 0)),
                T::UDim => Variant::UDim(UDim::new(0.0, 0)),
                T::UDim2 => Variant::UDim2(UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0))),
                T::NumberRange => Variant::NumberRange(NumberRange::new(0.0, 0.0)),
                T::Rect => Variant::Rect(RbxRect::new(Vector2::new(0.0, 0.0), Vector2::new(0.0, 0.0))),
                T::CFrame => Variant::CFrame(CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity())),
                T::OptionalCFrame => Variant::OptionalCFrame(None),
                T::NumberSequence => Variant::NumberSequence(NumberSequence {
                    keypoints: vec![
                        NumberSequenceKeypoint::new(0.0, 0.0, 0.0),
                        NumberSequenceKeypoint::new(1.0, 0.0, 0.0),
                    ],
                }),
                T::ColorSequence => Variant::ColorSequence(ColorSequence {
                    keypoints: vec![
                        ColorSequenceKeypoint::new(0.0, Color3::new(1.0, 1.0, 1.0)),
                        ColorSequenceKeypoint::new(1.0, Color3::new(1.0, 1.0, 1.0)),
                    ],
                }),
                T::Faces => Variant::Faces(Faces::empty()),
                T::Axes => Variant::Axes(Axes::empty()),
                T::Font => Variant::Font(Font::new("rbxasset://fonts/families/SourceSansPro.json", FontWeight::Regular, FontStyle::Normal)),
                T::Ref => Variant::Ref(Ref::none()),
                T::Content => Variant::Content(rbx_dom_weak::types::Content::from(String::new())),
                T::ContentId => Variant::ContentId(String::new().into()),
                T::Ray => Variant::Ray(RbxRay::new(Vector3::new(0.0, 0.0, 0.0), Vector3::new(0.0, 0.0, 0.0))),
                T::Region3int16 => Variant::Region3int16(Region3int16::new(Vector3int16::new(0, 0, 0), Vector3int16::new(0, 0, 0))),
                T::MaterialColors => Variant::MaterialColors(Default::default()),
                T::SecurityCapabilities => Variant::SecurityCapabilities(rbx_dom_weak::types::SecurityCapabilities::from_bits(0)),
                _ => {
                    let api = rustudio_core::api::get()?;
                    let (_, m) = api.lookup(class, prop)?;
                    if m.value_type_category == "Enum" {
                        let disc = api
                            .enums
                            .get(&m.value_type_name)
                            .and_then(|items| items.iter().map(|(_, v)| *v).min())
                            .unwrap_or(0);
                        return Some(Variant::Enum(Enum::from_u32(disc)));
                    }
                    return None;
                }
            });
        }
    }
    let api = rustudio_core::api::get()?;
    let (_, m) = api.lookup(class, prop)?;
    if m.value_type_category == "Enum" {
        let disc = api
            .enums
            .get(&m.value_type_name)
            .and_then(|items| items.iter().map(|(_, v)| *v).min())
            .unwrap_or(0);
        return Some(Variant::Enum(Enum::from_u32(disc)));
    }
    if m.value_type_category == "Class" {
        return Some(Variant::Ref(Ref::none()));
    }
    Some(match m.value_type_name.as_str() {
        "bool" => Variant::Bool(false),
        "float" => Variant::Float32(0.0),
        "double" => Variant::Float64(0.0),
        "int" => Variant::Int32(0),
        "int64" => Variant::Int64(0),
        "string" => Variant::String(String::new()),
        "Color3" => Variant::Color3(Color3::new(1.0, 1.0, 1.0)),
        "BrickColor" => Variant::BrickColor(BrickColor::MediumStoneGrey),
        "Vector2" => Variant::Vector2(Vector2::new(0.0, 0.0)),
        "Vector3" => Variant::Vector3(rbx_dom_weak::types::Vector3::new(0.0, 0.0, 0.0)),
        "UDim" => Variant::UDim(UDim::new(0.0, 0)),
        "UDim2" => Variant::UDim2(UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0))),
        "NumberRange" => Variant::NumberRange(NumberRange::new(0.0, 0.0)),
        "Rect" => Variant::Rect(RbxRect::new(Vector2::new(0.0, 0.0), Vector2::new(0.0, 0.0))),
        "ColorSequence" => Variant::ColorSequence(ColorSequence {
            keypoints: vec![
                ColorSequenceKeypoint::new(0.0, Color3::new(1.0, 1.0, 1.0)),
                ColorSequenceKeypoint::new(1.0, Color3::new(1.0, 1.0, 1.0)),
            ],
        }),
        "NumberSequence" => Variant::NumberSequence(NumberSequence {
            keypoints: vec![
                NumberSequenceKeypoint::new(0.0, 0.0, 0.0),
                NumberSequenceKeypoint::new(1.0, 0.0, 0.0),
            ],
        }),
        "Font" => Variant::Font(Font::new("rbxasset://fonts/families/SourceSansPro.json", FontWeight::Regular, FontStyle::Normal)),
        "Content" => Variant::Content(rbx_dom_weak::types::Content::from(String::new())),
        "ContentId" => Variant::ContentId(String::new().into()),
        "CFrame" | "CoordinateFrame" => Variant::CFrame(CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity())),
        "OptionalCFrame" | "OptionalCoordinateFrame" => Variant::OptionalCFrame(None),
        "Faces" => Variant::Faces(Faces::empty()),
        "Axes" => Variant::Axes(Axes::empty()),
        "Vector2int16" => Variant::Vector2int16(Vector2int16::new(0, 0)),
        "Vector3int16" => Variant::Vector3int16(Vector3int16::new(0, 0, 0)),
        "PhysicalProperties" => Variant::PhysicalProperties(PhysicalProperties::Default),
        "ProtectedString" => Variant::String(String::new()),
        "BinaryString" => Variant::BinaryString(BinaryString::from(Vec::new())),
        "Ray" => Variant::Ray(RbxRay::new(Vector3::new(0.0, 0.0, 0.0), Vector3::new(0.0, 0.0, 0.0))),
        "Region3int16" => Variant::Region3int16(Region3int16::new(Vector3int16::new(0, 0, 0), Vector3int16::new(0, 0, 0))),
        "MaterialColors" => Variant::MaterialColors(Default::default()),
        "SecurityCapabilities" => Variant::SecurityCapabilities(rbx_dom_weak::types::SecurityCapabilities::from_bits(0)),
        _ => return None,
    })
}

/// The enum type of `class.prop` from the reflection database, falling back to Studio 0.744 api-dump.json.
fn enum_type_of(class: &str, prop: &str) -> Option<String> {
    let db = doc::db();
    if let Some(desc) = db.classes.get(class) {
        if let Some(e) = db.superclasses_iter(desc).find_map(|c| match &c.properties.get(prop)?.data_type {
            rbx_reflection::DataType::Enum(e) => Some(e.to_string()),
            _ => None,
        }) {
            return Some(e);
        }
    }
    let api = rustudio_core::api::get()?;
    let (_, m) = api.lookup(class, prop)?;
    if m.value_type_category == "Enum" && !m.value_type_name.is_empty() {
        return Some(m.value_type_name.clone());
    }
    None
}

/// Parses typed text back into a value of the same kind.
fn parse_like(old: &Variant, raw: &str) -> Option<Variant> {
    if let Variant::String(_) = old {
        return Some(Variant::String(raw.to_string()));
    }
    let t = raw.trim();
    Some(match old {
        Variant::Int32(_) => Variant::Int32(t.parse::<i32>().ok().or_else(|| t.parse::<f64>().ok().map(|f| f.round() as i32))?),
        Variant::Int64(_) => Variant::Int64(t.parse::<i64>().ok().or_else(|| t.parse::<f64>().ok().map(|f| f.round() as i64))?),
        Variant::Float32(_) => Variant::Float32(t.parse().ok()?),
        Variant::Float64(_) => Variant::Float64(t.parse().ok()?),
        Variant::Vector2(_) => {
            let p = parse_nums(t, 2)?;
            Variant::Vector2(Vector2::new(p[0], p[1]))
        }
        Variant::Vector2int16(_) => {
            let p = parse_nums(t, 2)?;
            Variant::Vector2int16(Vector2int16::new(p[0].round() as i16, p[1].round() as i16))
        }
        Variant::Vector3int16(_) => {
            let p = parse_nums(t, 3)?;
            Variant::Vector3int16(Vector3int16::new(p[0].round() as i16, p[1].round() as i16, p[2].round() as i16))
        }
        Variant::UDim(_) => Variant::UDim(parse_udim(t)?),
        Variant::UDim2(_) => Variant::UDim2(parse_udim2(t)?),
        Variant::NumberRange(_) => {
            let p = parse_lenient_nums(t)?;
            match p.len() {
                1 => Variant::NumberRange(NumberRange::new(p[0], p[0])),
                2 => Variant::NumberRange(NumberRange::new(p[0], p[1].max(p[0]))),
                _ => return None,
            }
        }
        Variant::Rect(_) => {
            let p = parse_lenient_nums(t)?;
            if p.len() != 4 {
                return None;
            }
            Variant::Rect(RbxRect::new(Vector2::new(p[0], p[1]), Vector2::new(p[2], p[3])))
        }
        Variant::NumberSequence(_) => {
            if let Ok(v) = t.parse::<f32>() {
                Variant::NumberSequence(NumberSequence {
                    keypoints: vec![
                        NumberSequenceKeypoint::new(0.0, v, 0.0),
                        NumberSequenceKeypoint::new(1.0, v, 0.0),
                    ],
                })
            } else {
                let mut kps = Vec::new();
                for seg in t.split(',').map(|x| x.trim()).filter(|x| !x.is_empty()) {
                    let nums = parse_lenient_nums(seg)?;
                    match nums.len() {
                        2 => kps.push(NumberSequenceKeypoint::new(nums[0].clamp(0.0, 1.0), nums[1], 0.0)),
                        3 => kps.push(NumberSequenceKeypoint::new(nums[0].clamp(0.0, 1.0), nums[1], nums[2].max(0.0))),
                        _ => return None,
                    }
                }
                if kps.len() < 2 {
                    return None;
                }
                kps.sort_by(|a, b| a.time.total_cmp(&b.time));
                Variant::NumberSequence(NumberSequence { keypoints: kps })
            }
        }
        Variant::ColorSequence(_) => {
            if let Some(rgb) = parse_nums(t, 3) {
                let c = Color3::new(
                    rgb[0].clamp(0.0, 255.0) / 255.0,
                    rgb[1].clamp(0.0, 255.0) / 255.0,
                    rgb[2].clamp(0.0, 255.0) / 255.0,
                );
                Variant::ColorSequence(ColorSequence {
                    keypoints: vec![
                        ColorSequenceKeypoint::new(0.0, c),
                        ColorSequenceKeypoint::new(1.0, c),
                    ],
                })
            } else {
                let nums = parse_lenient_nums(t)?;
                if nums.len() < 8 || nums.len() % 4 != 0 {
                    return None;
                }
                let mut kps = Vec::new();
                for chunk in nums.chunks_exact(4) {
                    let c = Color3::new(
                        chunk[1].clamp(0.0, 255.0) / 255.0,
                        chunk[2].clamp(0.0, 255.0) / 255.0,
                        chunk[3].clamp(0.0, 255.0) / 255.0,
                    );
                    kps.push(ColorSequenceKeypoint::new(chunk[0].clamp(0.0, 1.0), c));
                }
                kps.sort_by(|a, b| a.time.total_cmp(&b.time));
                Variant::ColorSequence(ColorSequence { keypoints: kps })
            }
        }
        Variant::Ray(_) => {
            let p = parse_lenient_nums(t)?;
            if p.len() != 6 {
                return None;
            }
            Variant::Ray(RbxRay::new(
                Vector3::new(p[0], p[1], p[2]),
                Vector3::new(p[3], p[4], p[5]),
            ))
        }
        Variant::Region3int16(_) => {
            let p = parse_lenient_nums(t)?;
            if p.len() != 6 {
                return None;
            }
            Variant::Region3int16(Region3int16::new(
                Vector3int16::new(p[0].round() as i16, p[1].round() as i16, p[2].round() as i16),
                Vector3int16::new(p[3].round() as i16, p[4].round() as i16, p[5].round() as i16),
            ))
        }
        Variant::SecurityCapabilities(_) => {
            let trimmed = t.trim();
            let bits = if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
                u64::from_str_radix(hex, 16).ok()?
            } else {
                trimmed.parse::<u64>().ok()?
            };
            Variant::SecurityCapabilities(rbx_dom_weak::types::SecurityCapabilities::from_bits(bits))
        }
        Variant::ContentId(_) => Variant::ContentId(t.to_string().into()),
        Variant::Content(_) => Variant::Content(rbx_dom_weak::types::Content::from(t.to_string())),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn single_number_fills_vector() {
        assert_eq!(super::parse_nums("0", 3), Some(vec![0.0; 3]));
        assert_eq!(super::parse_nums(" 2.5 ", 2), Some(vec![2.5; 2]));
        assert_eq!(super::parse_nums("1, 2, 3", 3), Some(vec![1.0, 2.0, 3.0]));
        assert_eq!(super::parse_nums("1, 2", 3), None);
        assert_eq!(super::parse_nums("1, x, 3", 3), None);
    }

    #[test]
    fn numbers_like_studio() {
        assert_eq!(super::fmt_num(0.5), "0.5");
        assert_eq!(super::fmt_num(41.7330001), "41.733");
        assert_eq!(super::fmt_num(100000.0), "100000");
        assert_eq!(super::fmt_num(-0.0001), "0");
        assert_eq!(super::fmt_v3(glam::Vec3::new(4.0, 1.2, 2.0)), "4, 1.2, 2");
    }

    #[test]
    fn variants_equal_handles_floats_and_colors() {
        use rbx_dom_weak::types::{Color3, Color3uint8, Variant, Vector3};
        assert!(super::variants_equal(&Variant::Float32(1.0), &Variant::Float32(1.000001)));
        assert!(!super::variants_equal(&Variant::Float32(1.0), &Variant::Float32(1.5)));
        assert!(super::variants_equal(
            &Variant::Color3(Color3::new(1.0, 0.0, 0.0)),
            &Variant::Color3uint8(Color3uint8::new(255, 0, 0)),
        ));
        assert!(super::variants_equal(
            &Variant::Vector3(Vector3::new(1.0, 2.0, 3.0)),
            &Variant::Vector3(Vector3::new(1.0, 2.0, 3.00001)),
        ));
        assert!(!super::variants_equal(&Variant::Bool(true), &Variant::Bool(false)));
    }

    fn test_doc() -> (rustudio_core::doc::Document, rbx_dom_weak::types::Ref) {
        let doc = rustudio_core::doc::Document::new_place();
        let ws = doc.workspace().expect("workspace");
        (doc, ws)
    }

    fn cf(pos: glam::Vec3) -> rbx_dom_weak::types::Variant {
        rbx_dom_weak::types::Variant::CFrame(
            rustudio_core::math::Xform { pos, rot: glam::Mat3::IDENTITY }.to_cframe(),
        )
    }

    fn v3_var(v: glam::Vec3) -> rbx_dom_weak::types::Variant {
        rbx_dom_weak::types::Variant::Vector3(rustudio_core::math::rv3(v))
    }

    fn assert_vec3_near(a: glam::Vec3, b: glam::Vec3, eps: f32) {
        assert!(
            (a - b).abs().max_element() <= eps,
            "expected {a:?} ~= {b:?} (eps {eps})"
        );
    }

    #[test]
    fn model_scale_scales_descendants_and_single_undo() {
        use super::*;
        use rbx_dom_weak::InstanceBuilder;

        let (mut doc, ws) = test_doc();
        let model = doc.insert(
            ws,
            InstanceBuilder::new("Model")
                .with_name("Rig")
                .with_property(
                    "WorldPivotData",
                    Variant::OptionalCFrame(Some(
                        Xform { pos: Vec3::new(10.0, 0.0, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe(),
                    )),
                ),
        );
        let p1 = doc.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("P1")
                .with_property("Size", v3_var(Vec3::new(4.0, 2.0, 2.0)))
                .with_property("CFrame", cf(Vec3::new(14.0, 2.0, 0.0)))
                .with_property("PivotOffset", cf(Vec3::new(1.0, 0.0, 0.0))),
        );
        let att = doc.insert(
            p1,
            InstanceBuilder::new("Attachment")
                .with_name("Att")
                .with_property("CFrame", cf(Vec3::new(0.0, 1.0, 0.0))),
        );
        let joint = doc.insert(
            p1,
            InstanceBuilder::new("Motor6D")
                .with_name("Hip")
                .with_property("C0", cf(Vec3::new(0.0, 2.0, 0.0)))
                .with_property("C1", cf(Vec3::new(0.0, -1.0, 0.0))),
        );
        let mesh = doc.insert(
            p1,
            InstanceBuilder::new("SpecialMesh")
                .with_name("Mesh")
                .with_property("Offset", v3_var(Vec3::new(0.5, 0.0, 0.0))),
        );
        let rope = doc.insert(
            model,
            InstanceBuilder::new("RopeConstraint")
                .with_name("Rope")
                .with_property("Length", Variant::Float32(5.0))
                .with_property("Thickness", Variant::Float32(0.2)),
        );
        let light = doc.insert(
            p1,
            InstanceBuilder::new("PointLight")
                .with_name("Light")
                .with_property("Range", Variant::Float32(8.0)),
        );

        // Default unset Model.Scale reads as 1.0.
        assert_eq!(read_prop_value_doc(&doc, None, model, "Model", "Scale"), Some(Variant::Float32(1.0)));

        let undo_before = doc.undo_len();
        apply_prop_edit_doc(&mut doc, &[model], model, Edit::Prop("Scale".into(), Variant::Float32(2.0)));

        assert_eq!(doc.undo_len(), undo_before + 1, "Model.Scale must be a single undo step");
        assert_eq!(doc.prop(model, "Scale"), Some(Variant::Float32(2.0)));

        // Part size doubled, position scaled around pivot (10,0,0): 10 + (4,2,0)*2 = (18,4,0)
        let sz = match doc.prop(p1, "Size") { Some(Variant::Vector3(v)) => rustudio_core::math::v3(v), _ => panic!() };
        assert_vec3_near(sz, Vec3::new(8.0, 4.0, 4.0), 1e-4);
        assert_vec3_near(cf_of(doc.prop(p1, "CFrame")).unwrap().pos, Vec3::new(18.0, 4.0, 0.0), 1e-4);
        assert_vec3_near(cf_of(doc.prop(p1, "PivotOffset")).unwrap().pos, Vec3::new(2.0, 0.0, 0.0), 1e-4);

        // Attachment, Motor6D C0/C1, SpecialMesh Scale & Offset, RopeConstraint, Light.Range
        assert_vec3_near(cf_of(doc.prop(att, "CFrame")).unwrap().pos, Vec3::new(0.0, 2.0, 0.0), 1e-4);
        assert_vec3_near(cf_of(doc.prop(joint, "C0")).unwrap().pos, Vec3::new(0.0, 4.0, 0.0), 1e-4);
        assert_vec3_near(cf_of(doc.prop(joint, "C1")).unwrap().pos, Vec3::new(0.0, -2.0, 0.0), 1e-4);
        let msc = match doc.prop(mesh, "Scale") { Some(Variant::Vector3(v)) => rustudio_core::math::v3(v), _ => panic!() };
        assert_vec3_near(msc, Vec3::new(2.0, 2.0, 2.0), 1e-4);
        let moff = match doc.prop(mesh, "Offset") { Some(Variant::Vector3(v)) => rustudio_core::math::v3(v), _ => panic!() };
        assert_vec3_near(moff, Vec3::new(1.0, 0.0, 0.0), 1e-4);
        assert_eq!(doc.prop(rope, "Length"), Some(Variant::Float32(10.0)));
        assert_eq!(doc.prop(rope, "Thickness"), Some(Variant::Float32(0.4)));
        assert_eq!(doc.prop(light, "Range"), Some(Variant::Float32(16.0)));

        // Non-positive scale is ignored.
        apply_prop_edit_doc(&mut doc, &[model], model, Edit::Prop("Scale".into(), Variant::Float32(0.0)));
        assert_eq!(doc.prop(model, "Scale"), Some(Variant::Float32(2.0)));

        // Single undo restores everything.
        doc.undo();
        assert_vec3_near(cf_of(doc.prop(p1, "CFrame")).unwrap().pos, Vec3::new(14.0, 2.0, 0.0), 1e-4);
        assert_eq!(doc.prop(rope, "Length"), Some(Variant::Float32(5.0)));
        assert_eq!(read_prop_value_doc(&doc, None, model, "Model", "Scale"), Some(Variant::Float32(1.0)));
    }

    #[test]
    fn model_world_pivot_with_and_without_primary_part() {
        use super::*;
        use rbx_dom_weak::InstanceBuilder;

        let (mut doc, ws) = test_doc();
        // Case A: WITHOUT PrimaryPart -> AABB center fallback, write updates WorldPivotData.
        let m_no_pp = doc.insert(ws, InstanceBuilder::new("Model").with_name("NoPP"));
        doc.insert(
            m_no_pp,
            InstanceBuilder::new("Part")
                .with_property("Size", v3_var(Vec3::new(2.0, 2.0, 2.0)))
                .with_property("CFrame", cf(Vec3::new(0.0, 0.0, 0.0))),
        );
        doc.insert(
            m_no_pp,
            InstanceBuilder::new("Part")
                .with_property("Size", v3_var(Vec3::new(2.0, 2.0, 2.0)))
                .with_property("CFrame", cf(Vec3::new(10.0, 0.0, 0.0))),
        );
        let aabb_pivot = frame_value_doc(&doc, m_no_pp, Frame::WorldPivot).unwrap();
        assert_vec3_near(aabb_pivot.pos, Vec3::new(5.0, 0.0, 0.0), 1e-4);

        apply_prop_edit_doc(
            &mut doc,
            &[m_no_pp],
            m_no_pp,
            Edit::Frame(Frame::WorldPivot, Some(Vec3::new(3.0, 4.0, 5.0)), None),
        );
        assert_vec3_near(cf_of(doc.prop(m_no_pp, "WorldPivotData")).unwrap().pos, Vec3::new(3.0, 4.0, 5.0), 1e-4);
        assert_vec3_near(frame_value_doc(&doc, m_no_pp, Frame::WorldPivot).unwrap().pos, Vec3::new(3.0, 4.0, 5.0), 1e-4);

        // Case B: WITH PrimaryPart -> read is PrimaryPart.CFrame * PivotOffset, write updates PrimaryPart.PivotOffset.
        let m_pp = doc.insert(ws, InstanceBuilder::new("Model").with_name("WithPP"));
        let pp = doc.insert(
            m_pp,
            InstanceBuilder::new("Part")
                .with_name("Primary")
                .with_property("CFrame", cf(Vec3::new(20.0, 0.0, 0.0)))
                .with_property("PivotOffset", cf(Vec3::new(0.0, 2.0, 0.0))),
        );
        doc.set_props("Set PP", vec![(m_pp, ustr("PrimaryPart"), Variant::Ref(pp))], None);

        assert_vec3_near(frame_value_doc(&doc, m_pp, Frame::WorldPivot).unwrap().pos, Vec3::new(20.0, 2.0, 0.0), 1e-4);

        apply_prop_edit_doc(
            &mut doc,
            &[m_pp],
            m_pp,
            Edit::Frame(Frame::WorldPivot, Some(Vec3::new(25.0, 1.0, 0.0)), None),
        );
        // PrimaryPart.PivotOffset should now be (5, 1, 0), and WorldPivotData remains unset.
        assert_vec3_near(cf_of(doc.prop(pp, "PivotOffset")).unwrap().pos, Vec3::new(5.0, 1.0, 0.0), 1e-4);
        assert!(doc.dom.get_by_ref(m_pp).unwrap().properties.get(&ustr("WorldPivotData")).is_none());
        assert_vec3_near(frame_value_doc(&doc, m_pp, Frame::WorldPivot).unwrap().pos, Vec3::new(25.0, 1.0, 0.0), 1e-4);
    }

    #[test]
    fn model_origin_moves_all_descendant_parts_and_mixed_selection() {
        use super::*;
        use rbx_dom_weak::InstanceBuilder;

        let (mut doc, ws) = test_doc();
        let model = doc.insert(ws, InstanceBuilder::new("Model").with_name("M"));
        let p1 = doc.insert(
            model,
            InstanceBuilder::new("Part")
                .with_property("Size", v3_var(Vec3::new(2.0, 2.0, 2.0)))
                .with_property("CFrame", cf(Vec3::new(0.0, 0.0, 0.0))),
        );
        let p2 = doc.insert(
            model,
            InstanceBuilder::new("Part")
                .with_property("Size", v3_var(Vec3::new(2.0, 2.0, 2.0)))
                .with_property("CFrame", cf(Vec3::new(4.0, 0.0, 0.0))),
        );
        // Standalone part outside the model for mixed Part + Model selection.
        let p_out = doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_property("CFrame", cf(Vec3::new(0.0, 10.0, 0.0))),
        );

        // Select [model, p1, p_out] — p1 is inside model so must NOT be moved twice!
        // Set Origin X = 12 via FrameAxis: model pivot moves from x=2 -> x=12 (+10), p_out moves to x=12 keeping y=10.
        apply_prop_edit_doc(&mut doc, &[model, p1, p_out], model, Edit::FrameAxis(Frame::ModelOrigin, false, 0, 12.0));

        assert_vec3_near(cf_of(doc.prop(p1, "CFrame")).unwrap().pos, Vec3::new(10.0, 0.0, 0.0), 1e-4);
        assert_vec3_near(cf_of(doc.prop(p2, "CFrame")).unwrap().pos, Vec3::new(14.0, 0.0, 0.0), 1e-4);
        assert_vec3_near(cf_of(doc.prop(p_out, "CFrame")).unwrap().pos, Vec3::new(12.0, 10.0, 0.0), 1e-4);
    }

    #[test]
    fn part_pivot_offset_and_origin() {
        use super::*;
        use rbx_dom_weak::InstanceBuilder;

        let (mut doc, ws) = test_doc();
        // Unset CFrame defaults to identity so editing works without no-op.
        let part = doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_property("PivotOffset", cf(Vec3::new(0.0, 3.0, 0.0))),
        );
        assert_vec3_near(frame_value_doc(&doc, part, Frame::PartCFrame).unwrap().pos, Vec3::ZERO, 1e-4);
        assert_vec3_near(frame_value_doc(&doc, part, Frame::PartOrigin).unwrap().pos, Vec3::new(0.0, 3.0, 0.0), 1e-4);

        apply_prop_edit_doc(&mut doc, &[part], part, Edit::Frame(Frame::PartOrigin, Some(Vec3::new(10.0, 8.0, 0.0)), None));
        // Part CFrame = Origin * PivotOffset^-1 = (10, 5, 0)
        assert_vec3_near(cf_of(doc.prop(part, "CFrame")).unwrap().pos, Vec3::new(10.0, 5.0, 0.0), 1e-4);
    }

    #[test]
    fn attachment_world_cframe_read_and_write() {
        use super::*;
        use rbx_dom_weak::InstanceBuilder;

        let (mut doc, ws) = test_doc();
        let part = doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_property("CFrame", Variant::CFrame(Xform::from_orientation_deg(Vec3::new(10.0, 0.0, 0.0), Vec3::new(0.0, 90.0, 0.0)).to_cframe())),
        );
        let att = doc.insert(
            part,
            InstanceBuilder::new("Attachment")
                .with_property("CFrame", cf(Vec3::new(0.0, 0.0, -2.0))),
        );

        // Parent rotated +90° about Y maps local (0,0,-2) to world (-2,0,0) -> world pos (8,0,0).
        let wcf = cf_of(read_prop_value_doc(&doc, None, att, "Attachment", "WorldCFrame")).unwrap();
        assert_vec3_near(wcf.pos, Vec3::new(8.0, 0.0, 0.0), 1e-3);

        // Write WorldCFrame position to (10, 5, 0) -> local CFrame position should back-solve to (0, 5, 0).
        let target_wcf = Variant::CFrame(Xform { pos: Vec3::new(10.0, 5.0, 0.0), rot: wcf.rot }.to_cframe());
        apply_prop_edit_doc(&mut doc, &[att], att, Edit::Prop("WorldCFrame".into(), target_wcf));
        let new_local = cf_of(doc.prop(att, "CFrame")).unwrap();
        assert_vec3_near(new_local.pos, Vec3::new(0.0, 5.0, 0.0), 1e-3);

        // CFrameAxis on WorldCFrame Y=9 -> local Y=9.
        apply_prop_edit_doc(&mut doc, &[att], att, Edit::CFrameAxis("WorldCFrame".into(), false, 1, 9.0));
        let new_local2 = cf_of(doc.prop(att, "CFrame")).unwrap();
        assert_vec3_near(new_local2.pos, Vec3::new(0.0, 9.0, 0.0), 1e-3);
    }

    #[test]
    fn brickcolor_color_sync_and_size_clamping() {
        use super::*;
        use rbx_dom_weak::InstanceBuilder;

        let (mut doc, ws) = test_doc();
        let part = doc.insert(ws, InstanceBuilder::new("Part"));

        // Setting BrickColor syncs both Color and BrickColor.
        apply_prop_edit_doc(&mut doc, &[part], part, Edit::Prop("BrickColor".into(), Variant::BrickColor(BrickColor::BrightRed)));
        assert_eq!(doc.prop(part, "BrickColor"), Some(Variant::BrickColor(BrickColor::BrightRed)));
        let red = rustudio_render::scene::brick_rgb(BrickColor::BrightRed);
        assert_eq!(doc.prop(part, "Color"), Some(Variant::Color3uint8(Color3uint8::new(red[0], red[1], red[2]))));

        // Setting Color updates Color and syncs stored BrickColor to closest palette entry.
        let blue = rustudio_render::scene::brick_rgb(BrickColor::BrightBlue);
        apply_prop_edit_doc(&mut doc, &[part], part, Edit::Prop("Color".into(), Variant::Color3uint8(Color3uint8::new(blue[0], blue[1], blue[2]))));
        assert_eq!(doc.prop(part, "BrickColor"), Some(Variant::BrickColor(BrickColor::BrightBlue)));

        // BasePart.Size clamps axes to [0.001, 2048.0].
        apply_prop_edit_doc(&mut doc, &[part], part, Edit::Prop("Size".into(), v3_var(Vec3::new(-5.0, 0.0, 9999.0))));
        let sz = match doc.prop(part, "Size") { Some(Variant::Vector3(v)) => rustudio_core::math::v3(v), _ => panic!() };
        assert_vec3_near(sz, Vec3::new(0.001, 0.001, 2048.0), 1e-6);

        // UIScale.Scale clamps >= 0.0.
        let ui_scale = doc.insert(ws, InstanceBuilder::new("UIScale"));
        apply_prop_edit_doc(&mut doc, &[ui_scale], ui_scale, Edit::Prop("Scale".into(), Variant::Float32(-2.5)));
        assert_eq!(doc.prop(ui_scale, "Scale"), Some(Variant::Float32(0.0)));
    }

    #[test]
    fn int64_large_id_parsing_and_typed_empty_defaults() {
        use super::*;
        use rbx_dom_weak::InstanceBuilder;

        // Precision beyond f64's 2^53 mantissa (9007199254740993).
        let big_id: i64 = 9_007_199_254_740_993;
        assert_eq!(parse_like(&Variant::Int64(0), "9007199254740993"), Some(Variant::Int64(big_id)));
        assert_eq!(parse_like(&Variant::Int64(0), "9223372036854775000"), Some(Variant::Int64(9_223_372_036_854_775_000)));

        // typed_empty defaults.
        assert_eq!(typed_empty("Model", "Scale"), Some(Variant::Float32(1.0)));
        assert_eq!(typed_empty("UIScale", "Scale"), Some(Variant::Float32(1.0)));
        assert_eq!(typed_empty("SpecialMesh", "Scale"), Some(Variant::Vector3(Vector3::new(1.0, 1.0, 1.0))));

        // BasePart.ResizeableFaces returns Variant::Faces(Faces::all()).
        let (mut doc, ws) = test_doc();
        let part = doc.insert(ws, InstanceBuilder::new("Part"));
        assert_eq!(read_prop_value_doc(&doc, None, part, "Part", "ResizeableFaces"), Some(Variant::Faces(Faces::all())));
    }

    #[test]
    fn model_world_pivot_skips_bones_and_anim_subtrees_and_invalidates_cache() {
        let (mut doc, ws) = test_doc();
        let model = doc.insert(ws, rbx_dom_weak::InstanceBuilder::new("Model").with_name("SkinnedModel"));
        let p1 = doc.insert(
            model,
            rbx_dom_weak::InstanceBuilder::new("MeshPart")
                .with_name("Body")
                .with_property("CFrame", cf(glam::Vec3::new(0.0, 2.0, 0.0)))
                .with_property("Size", v3_var(glam::Vec3::new(2.0, 2.0, 2.0))),
        );
        let p2 = doc.insert(
            model,
            rbx_dom_weak::InstanceBuilder::new("MeshPart")
                .with_name("Head")
                .with_property("CFrame", cf(glam::Vec3::new(0.0, 6.0, 0.0)))
                .with_property("Size", v3_var(glam::Vec3::new(2.0, 2.0, 2.0))),
        );
        // Add Bones and KeyframeSequences with extreme CFrames that must not affect Model pivot
        for i in 0..50 {
            doc.insert(
                p1,
                rbx_dom_weak::InstanceBuilder::new("Bone")
                    .with_name(format!("Bone_{i}"))
                    .with_property("CFrame", cf(glam::Vec3::new(999.0, 999.0, 999.0))),
            );
        }
        let kfs = doc.insert(model, rbx_dom_weak::InstanceBuilder::new("KeyframeSequence").with_name("Idle"));
        let kf = doc.insert(kfs, rbx_dom_weak::InstanceBuilder::new("Keyframe"));
        doc.insert(
            kf,
            rbx_dom_weak::InstanceBuilder::new("Pose")
                .with_name("Bone_0")
                .with_property("CFrame", cf(glam::Vec3::new(-999.0, -999.0, -999.0))),
        );

        let piv1 = super::model_pivot_doc(&doc, model).expect("pivot");
        assert_vec3_near(piv1.pos, glam::Vec3::new(0.0, 4.0, 0.0), 1e-3);
        // Second call hits cache with identical result
        let piv2 = super::model_pivot_doc(&doc, model).expect("cached pivot");
        assert_vec3_near(piv2.pos, glam::Vec3::new(0.0, 4.0, 0.0), 1e-3);

        // Moving p2 bumps journal_end and invalidates cache immediately
        doc.set_prop_live(p2, rbx_dom_weak::ustr("CFrame"), cf(glam::Vec3::new(0.0, 10.0, 0.0)));
        let piv3 = super::model_pivot_doc(&doc, model).expect("updated pivot");
        assert_vec3_near(piv3.pos, glam::Vec3::new(0.0, 6.0, 0.0), 1e-3);
    }

    #[test]
    fn attachment_world_position_and_orientation_update_cframe() {
        use super::*;
        use rbx_dom_weak::InstanceBuilder;

        let (mut doc, ws) = test_doc();
        // Parent Part at (10, 0, 0), rotated +90 deg about Y.
        let part = doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_property(
                    "CFrame",
                    Variant::CFrame(
                        Xform::from_orientation_deg(Vec3::new(10.0, 0.0, 0.0), Vec3::new(0.0, 90.0, 0.0))
                            .to_cframe(),
                    ),
                ),
        );
        let att = doc.insert(
            part,
            InstanceBuilder::new("Attachment")
                .with_property("CFrame", cf(Vec3::new(0.0, 0.0, -2.0))),
        );

        let before_world = cf_of(read_prop_value_doc(&doc, None, att, "Attachment", "WorldCFrame")).unwrap();
        assert_vec3_near(before_world.pos, Vec3::new(8.0, 0.0, 0.0), 1e-3);

        // Set WorldPosition -> (10, 5, 2): local CFrame pos back-solves relative to parent (rot Y +90 maps local X -> -Z, local Z -> +X).
        // World delta = (0, 5, 2) => local pos = R^T * (0, 5, 2) = (-2, 5, 0); world rotation stays unchanged.
        apply_prop_edit_doc(
            &mut doc,
            &[att],
            att,
            Edit::Prop("WorldPosition".into(), v3_var(Vec3::new(10.0, 5.0, 2.0))),
        );
        let after_pos_world = cf_of(read_prop_value_doc(&doc, None, att, "Attachment", "WorldCFrame")).unwrap();
        assert_vec3_near(after_pos_world.pos, Vec3::new(10.0, 5.0, 2.0), 1e-3);
        assert_vec3_near(after_pos_world.orientation_deg(), before_world.orientation_deg(), 1e-2);
        assert_vec3_near(cf_of(doc.prop(att, "CFrame")).unwrap().pos, Vec3::new(-2.0, 5.0, 0.0), 1e-3);
        // Must route to CFrame, not store a bogus WorldPosition property.
        assert!(doc.dom.get_by_ref(att).unwrap().properties.get(&ustr("WorldPosition")).is_none());

        // Set WorldOrientation -> (0, 0, 0): local CFrame rotation cancels parent's +90 Y -> local orientation (0, -90, 0), world position unchanged.
        apply_prop_edit_doc(
            &mut doc,
            &[att],
            att,
            Edit::Prop("WorldOrientation".into(), v3_var(Vec3::new(0.0, 0.0, 0.0))),
        );
        let after_ori_world = cf_of(read_prop_value_doc(&doc, None, att, "Attachment", "WorldCFrame")).unwrap();
        assert_vec3_near(after_ori_world.pos, Vec3::new(10.0, 5.0, 2.0), 1e-3);
        assert_vec3_near(after_ori_world.orientation_deg(), Vec3::new(0.0, 0.0, 0.0), 1e-2);
        assert_vec3_near(cf_of(doc.prop(att, "CFrame")).unwrap().orientation_deg(), Vec3::new(0.0, -90.0, 0.0), 1e-2);
        assert!(doc.dom.get_by_ref(att).unwrap().properties.get(&ustr("WorldOrientation")).is_none());

        // Multi-select axis edit on WorldPosition.Y routes to CFrame as well.
        apply_prop_edit_doc(&mut doc, &[att], att, Edit::PropAxis("WorldPosition".into(), 1, 9.0));
        assert_vec3_near(cf_of(doc.prop(att, "CFrame")).unwrap().pos, Vec3::new(-2.0, 9.0, 0.0), 1e-3);
    }

    #[test]
    fn commit_text_edit_doc_persists_pending_property_on_selection_change() {
        use super::*;
        use rbx_dom_weak::InstanceBuilder;

        let (mut doc, ws) = test_doc();
        let lv = doc.insert(
            ws,
            InstanceBuilder::new("LinearVelocity")
                .with_name("Mover")
                .with_property("VectorVelocity", v3_var(Vec3::ZERO))
                .with_property("MaxForce", Variant::Float32(1000.0)),
        );
        // Simulate typing into VectorVelocity and MaxForce then tapping another instance before pressing Enter.
        commit_text_edit_doc(&mut doc, &[lv], "VectorVelocity", "12, 34, -5");
        commit_text_edit_doc(&mut doc, &[lv], "MaxForce", "50000");
        commit_text_edit_doc(&mut doc, &[lv], "VectorVelocity.Y", "99");

        let vel = match doc.prop(lv, "VectorVelocity") {
            Some(Variant::Vector3(v)) => rustudio_core::math::v3(v),
            other => panic!("expected Vector3, got {other:?}"),
        };
        assert_vec3_near(vel, Vec3::new(12.0, 99.0, -5.0), 1e-4);
        assert_eq!(doc.prop(lv, "MaxForce"), Some(Variant::Float32(50000.0)));
    }

    #[test]
    fn read_only_properties_reject_edits() {
        use super::*;
        use rbx_dom_weak::InstanceBuilder;

        let (mut doc, ws) = test_doc();
        let part = doc.insert(ws, InstanceBuilder::new("Part").with_name("Block"));
        let before_rev = doc.revision;

        // Read-only classification checks.
        assert!(is_prop_read_only("Part", "ClassName", false, false));
        assert!(is_prop_read_only("Part", "DataCost", false, false));
        assert!(is_prop_read_only("Part", "Mass", false, false));
        assert!(is_prop_read_only("Part", "CenterOfMass", false, false));
        assert!(is_prop_read_only("Part", "AssemblyMass", false, false));
        assert!(is_prop_read_only("ScreenGui", "AbsolutePosition", false, false));
        assert!(is_prop_read_only("ScreenGui", "AbsoluteSize", false, false));
        assert!(is_prop_read_only("Part", "Parent", false, true));
        assert!(!is_prop_read_only("Part", "Parent", false, false));
        assert!(!is_prop_read_only("Part", "Name", false, false));
        assert!(is_prop_read_only("Part", "CustomFlag", true, false));

        // Document-level edit gating must drop edits to read-only fields.
        apply_prop_edit_doc(&mut doc, &[part], part, Edit::Prop("ClassName".into(), Variant::String("Model".into())));
        apply_prop_edit_doc(&mut doc, &[part], part, Edit::Prop("DataCost".into(), Variant::Int32(999)));
        apply_prop_edit_doc(&mut doc, &[part], part, Edit::Prop("Mass".into(), Variant::Float32(42.0)));
        apply_prop_edit_doc(&mut doc, &[part], part, Edit::Prop("AbsoluteSize".into(), Variant::Vector2(Vector2::new(100.0, 200.0))));
        apply_prop_edit_doc(&mut doc, &[ws], ws, Edit::Prop("Parent".into(), Variant::Ref(part)));
        assert_eq!(doc.revision, before_rev, "read-only edits must not mutate document or bump revision");
        assert_eq!(doc.class_of(part).as_deref(), Some("Part"));

        // Editable property still applies normally.
        apply_prop_edit_doc(&mut doc, &[part], part, Edit::Prop("Name".into(), Variant::String("EditablePart".into())));
        assert_eq!(doc.dom.get_by_ref(part).unwrap().name, "EditablePart");
        assert!(doc.revision > before_rev);
    }

    #[test]
    fn material_service_properties_editable_and_use2022_sync() {
        use super::*;
        use rbx_dom_weak::InstanceBuilder;

        let (mut doc, _ws) = test_doc();
        let root = doc.dom.root_ref();
        let ms = doc.insert(
            root,
            InstanceBuilder::new("MaterialService")
                .with_name("MaterialService")
                .with_property("Use2022MaterialsXml", Variant::Bool(true)),
        );

        assert_eq!(
            read_prop_value_doc(&doc, None, ms, "MaterialService", "Use2022Materials"),
            Some(Variant::Bool(true))
        );

        assert!(!is_prop_read_only_for_doc(&doc, &[ms], "Use2022Materials"));
        assert!(!is_prop_read_only_for_doc(&doc, &[ms], "GrassName"));
        assert!(!is_prop_read_only_for_doc(&doc, &[ms], "PlasticName"));

        apply_prop_edit_doc(
            &mut doc,
            &[ms],
            ms,
            Edit::Prop("Use2022Materials".into(), Variant::Bool(false)),
        );
        assert_eq!(doc.prop(ms, "Use2022Materials"), Some(Variant::Bool(false)));
        assert_eq!(doc.prop(ms, "Use2022MaterialsXml"), Some(Variant::Bool(false)));
        assert_eq!(
            read_prop_value_doc(&doc, None, ms, "MaterialService", "Use2022Materials"),
            Some(Variant::Bool(false))
        );

        apply_prop_edit_doc(
            &mut doc,
            &[ms],
            ms,
            Edit::Prop("Use2022Materials".into(), Variant::Bool(true)),
        );
        assert_eq!(doc.prop(ms, "Use2022Materials"), Some(Variant::Bool(true)));
        assert_eq!(doc.prop(ms, "Use2022MaterialsXml"), Some(Variant::Bool(true)));

        apply_prop_edit_doc(
            &mut doc,
            &[ms],
            ms,
            Edit::Prop("GrassName".into(), Variant::String("LushGrass".into())),
        );
        apply_prop_edit_doc(
            &mut doc,
            &[ms],
            ms,
            Edit::Prop("PlasticName".into(), Variant::String("MattePlastic".into())),
        );
        assert_eq!(doc.prop(ms, "GrassName"), Some(Variant::String("LushGrass".into())));
        assert_eq!(doc.prop(ms, "PlasticName"), Some(Variant::String("MattePlastic".into())));
    }

    #[test]
    fn properties_completeness_and_complex_types() {
        use super::*;
        use rbx_dom_weak::InstanceBuilder;

        let (mut doc, ws) = test_doc();
        assert_eq!(typed_empty("UIBlur", "Strength"), Some(Variant::Enum(Enum::from_u32(2))));
        assert_eq!(typed_empty("Part", "CollisionGroup"), Some(Variant::String("Default".into())));
        assert!(matches!(typed_empty("RayValue", "Value"), Some(Variant::Ray(_))));

        let ray = Variant::Ray(RbxRay::new(Vector3::new(1.0, 2.0, 3.0), Vector3::new(0.0, 1.0, 0.0)));
        assert_eq!(value_text(&doc, &ray), "{1, 2, 3}, {0, 1, 0}");
        assert_eq!(parse_like(&ray, "{1, 2, 3}, {0, 1, 0}"), Some(ray));

        let reg = Variant::Region3int16(Region3int16::new(Vector3int16::new(-1, 0, 2), Vector3int16::new(4, 5, 6)));
        assert_eq!(value_text(&doc, &reg), "-1, 0, 2, 4, 5, 6");
        assert_eq!(parse_like(&reg, "-1, 0, 2, 4, 5, 6"), Some(reg));

        let caps = Variant::SecurityCapabilities(rbx_dom_weak::types::SecurityCapabilities::from_bits(0x1a));
        assert_eq!(value_text(&doc, &caps), "0x1a");
        assert_eq!(parse_like(&caps, "0x1a"), Some(caps));

        let rows = crate::props_layout::rows("AudioDeviceInput", false);
        assert!(rows.iter().flat_map(|c| &c.rows).any(|r| matches!(r, crate::props_layout::Row::Prop(n, _) if n == "AccessType")));

        let mv = doc.insert(ws, InstanceBuilder::new("MaterialVariant").with_name("MatVar"));
        apply_prop_edit_doc(&mut doc, &[mv], mv, Edit::Prop("CustomPhysicalProperties".into(), Variant::Bool(true)));
        assert!(matches!(doc.prop(mv, "CustomPhysicalProperties"), Some(Variant::PhysicalProperties(PhysicalProperties::Custom(_)))));

        let p1 = doc.insert(ws, InstanceBuilder::new("Part").with_name("A"));
        let p2 = doc.insert(ws, InstanceBuilder::new("Part").with_name("B"));
        apply_prop_edit_doc(&mut doc, &[p1, p2], p1, Edit::Prop("Name".into(), Variant::String("Renamed".into())));
        assert_eq!(doc.dom.get_by_ref(p1).unwrap().name, "Renamed");
        assert_eq!(doc.dom.get_by_ref(p2).unwrap().name, "Renamed");
        doc.undo();
        assert_eq!(doc.dom.get_by_ref(p1).unwrap().name, "A");
        assert_eq!(doc.dom.get_by_ref(p2).unwrap().name, "B");

        if let Some(api) = rustudio_core::api::get() {
            for (cname, c) in &api.classes {
                for (mname, m) in &c.members {
                    if m.kind == rustudio_core::api::Kind::Property && m.value_type_category == "Enum" {
                        if let Some(Variant::Enum(e)) = typed_empty(cname, mname) {
                            if let Some(items) = api.enums.get(&m.value_type_name) {
                                if !items.is_empty() {
                                    assert!(
                                        items.iter().any(|(_, v)| *v == e.to_u32()),
                                        "Invalid default enum discriminant {} for {}.{} ({})",
                                        e.to_u32(),
                                        cname,
                                        mname,
                                        m.value_type_name
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
