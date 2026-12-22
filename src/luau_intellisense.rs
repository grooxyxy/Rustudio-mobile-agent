//! 1:1 Roblox Studio Luau IntelliSense & Autocomplete Engine.
//!
//! Resolves live DataModel paths (`game.Workspace.Baseplate.`, `script.Parent.`,
//! `game:GetService("ReplicatedStorage").`), local variable types (`Instance.new`,
//! `GetService`, Luau type annotations, datatype constructors), all 942 Roblox
//! classes + 652 Enums from `api-dump.json` (with `rbx_reflection_database`
//! fallback), string-argument completions (`GetService`, `Instance.new`, `IsA`,
//! `FindFirstChild`, `WaitForChild`), and the full Luau stdlib + Roblox datatype
//! catalog.

use std::collections::{HashMap, HashSet};

use egui::Color32;
use rbx_dom_weak::types::Ref;
use rustudio_core::doc::Document;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcKind {
    Child,
    Service,
    Property,
    Method,
    Event,
    Enum,
    Class,
    Keyword,
    Stdlib,
    Global,
    Local,
    Plugin,
}

impl AcKind {
    pub fn badge(self) -> (&'static str, Color32) {
        let pal = crate::studio_ui::theme::current();
        if pal.is_light {
            match self {
                AcKind::Child => ("ch", Color32::from_rgb(16, 126, 194)),
                AcKind::Service => ("sv", Color32::from_rgb(24, 102, 204)),
                AcKind::Property => ("pr", Color32::from_rgb(32, 112, 196)),
                AcKind::Method => ("fn", Color32::from_rgb(134, 64, 196)),
                AcKind::Event => ("ev", Color32::from_rgb(176, 114, 10)),
                AcKind::Enum => ("en", Color32::from_rgb(184, 92, 22)),
                AcKind::Class => ("cl", Color32::from_rgb(16, 138, 114)),
                AcKind::Keyword => ("kw", Color32::from_rgb(194, 42, 74)),
                AcKind::Stdlib => ("lib", Color32::from_rgb(18, 124, 168)),
                AcKind::Global => ("gl", Color32::from_rgb(18, 124, 168)),
                AcKind::Local => ("var", pal.text_muted),
                AcKind::Plugin => ("plg", Color32::from_rgb(56, 138, 48)),
            }
        } else {
            match self {
                AcKind::Child => ("ch", Color32::from_rgb(92, 198, 255)),
                AcKind::Service => ("sv", Color32::from_rgb(78, 168, 255)),
                AcKind::Property => ("pr", Color32::from_rgb(106, 178, 255)),
                AcKind::Method => ("fn", Color32::from_rgb(198, 134, 245)),
                AcKind::Event => ("ev", Color32::from_rgb(245, 188, 78)),
                AcKind::Enum => ("en", Color32::from_rgb(235, 148, 82)),
                AcKind::Class => ("cl", Color32::from_rgb(86, 206, 178)),
                AcKind::Keyword => ("kw", Color32::from_rgb(248, 109, 124)),
                AcKind::Stdlib => ("lib", Color32::from_rgb(132, 214, 247)),
                AcKind::Global => ("gl", Color32::from_rgb(132, 214, 247)),
                AcKind::Local => ("var", pal.text),
                AcKind::Plugin => ("plg", Color32::from_rgb(160, 220, 140)),
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcItem {
    pub label: String,
    pub insert: String,
    pub kind: AcKind,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggerKind {
    Identifier,
    Directive,
    Attribute,
    Member {
        sep: char,
        chain: Vec<String>,
    },
    StringArg {
        func: String,
        receiver_chain: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcContext {
    pub replace_start: usize,
    pub prefix: String,
    pub trigger: TriggerKind,
}

pub fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

pub fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

// ---------------------------------------------------------------------------
// Complete Luau Keywords, Stdlib, and Roblox Datatype Catalog
// ---------------------------------------------------------------------------

pub const LUAU_KEYWORDS: &[&str] = &[
    "and", "break", "const", "continue", "do", "else", "elseif", "end", "export",
    "false", "for", "function", "if", "in", "local", "nil", "not", "or",
    "repeat", "return", "then", "true", "type", "typeof", "until", "while",
];

const LUAU_SNIPPETS: &[(&str, &str, &str)] = &[
    ("if local", "if local ", "if local x = expr then ... end"),
    ("if const", "if const ", "if const x = expr then ... end"),
    ("while local", "while local ", "while local x = expr do ... end"),
    ("while const", "while const ", "while const x = expr do ... end"),
    ("export function", "export function ", "export function name(...) ... end"),
    ("export const", "export const ", "export const NAME = value"),
    ("export local", "export local ", "export local name = value"),
];

pub const LUAU_GLOBALS: &[(&str, &str, AcKind)] = &[
    ("game", "DataModel", AcKind::Global),
    ("workspace", "Workspace", AcKind::Global),
    ("script", "LuaSourceContainer", AcKind::Global),
    ("Enum", "Enums", AcKind::Enum),
    ("Instance", "Instance constructor", AcKind::Class),
    ("Vector3", "Vector3 datatype", AcKind::Class),
    ("Vector2", "Vector2 datatype", AcKind::Class),
    ("CFrame", "CFrame datatype", AcKind::Class),
    ("Color3", "Color3 datatype", AcKind::Class),
    ("UDim2", "UDim2 datatype", AcKind::Class),
    ("UDim", "UDim datatype", AcKind::Class),
    ("BrickColor", "BrickColor datatype", AcKind::Class),
    ("TweenInfo", "TweenInfo datatype", AcKind::Class),
    ("RaycastParams", "RaycastParams datatype", AcKind::Class),
    ("OverlapParams", "OverlapParams datatype", AcKind::Class),
    ("ColorSequence", "ColorSequence datatype", AcKind::Class),
    ("ColorSequenceKeypoint", "ColorSequenceKeypoint", AcKind::Class),
    ("NumberSequence", "NumberSequence datatype", AcKind::Class),
    ("NumberSequenceKeypoint", "NumberSequenceKeypoint", AcKind::Class),
    ("NumberRange", "NumberRange datatype", AcKind::Class),
    ("Rect", "Rect datatype", AcKind::Class),
    ("Ray", "Ray datatype", AcKind::Class),
    ("Region3", "Region3 datatype", AcKind::Class),
    ("PhysicalProperties", "PhysicalProperties", AcKind::Class),
    ("Font", "Font datatype", AcKind::Class),
    ("DateTime", "DateTime datatype", AcKind::Class),
    ("Random", "Random datatype", AcKind::Class),
    ("PathWaypoint", "PathWaypoint datatype", AcKind::Class),
    ("Faces", "Faces datatype", AcKind::Class),
    ("Axes", "Axes datatype", AcKind::Class),
    ("SharedTable", "SharedTable datatype", AcKind::Class),
    ("CatalogSearchParams", "CatalogSearchParams", AcKind::Class),
    ("task", "Luau task library", AcKind::Stdlib),
    ("math", "Luau math library", AcKind::Stdlib),
    ("table", "Luau table library", AcKind::Stdlib),
    ("string", "Luau string library", AcKind::Stdlib),
    ("bit32", "Luau bit32 library", AcKind::Stdlib),
    ("buffer", "Luau buffer library", AcKind::Stdlib),
    ("coroutine", "Luau coroutine library", AcKind::Stdlib),
    ("utf8", "Luau utf8 library", AcKind::Stdlib),
    ("os", "Luau os library", AcKind::Stdlib),
    ("debug", "Luau debug library", AcKind::Stdlib),
    ("vector", "Luau vector library", AcKind::Stdlib),
    ("print", "(...any) -> ()", AcKind::Stdlib),
    ("warn", "(...any) -> ()", AcKind::Stdlib),
    ("error", "(message: any, level: number?) -> never", AcKind::Stdlib),
    ("assert", "<T>(value: T, message: string?) -> T", AcKind::Stdlib),
    ("pcall", "(f, ...any) -> (boolean, ...any)", AcKind::Stdlib),
    ("xpcall", "(f, err, ...any) -> (boolean, ...any)", AcKind::Stdlib),
    ("pairs", "(t: table) -> iterator", AcKind::Stdlib),
    ("ipairs", "(t: {T}) -> iterator", AcKind::Stdlib),
    ("next", "(t: table, lastKey?) -> (any, any)", AcKind::Stdlib),
    ("select", "(index: number | '#', ...any) -> ...any", AcKind::Stdlib),
    ("tonumber", "(e: any, base: number?) -> number?", AcKind::Stdlib),
    ("tostring", "(e: any) -> string", AcKind::Stdlib),
    ("require", "(module: ModuleScript | number) -> any", AcKind::Stdlib),
    ("rawget", "(t: table, k: any) -> any", AcKind::Stdlib),
    ("rawset", "(t: table, k: any, v: any) -> table", AcKind::Stdlib),
    ("rawequal", "(v1: any, v2: any) -> boolean", AcKind::Stdlib),
    ("rawlen", "(v: table | string) -> number", AcKind::Stdlib),
    ("getmetatable", "(t: any) -> table?", AcKind::Stdlib),
    ("setmetatable", "(t: table, mt: table?) -> table", AcKind::Stdlib),
    ("tick", "() -> number", AcKind::Global),
    ("time", "() -> number", AcKind::Global),
    ("elapsedTime", "() -> number", AcKind::Global),
    ("wait", "(seconds: number?) -> (number, number)", AcKind::Global),
    ("spawn", "(callback: () -> ()) -> ()", AcKind::Global),
    ("delay", "(delayTime: number, callback: () -> ()) -> ()", AcKind::Global),
    ("settings", "() -> GlobalSettings", AcKind::Global),
    ("UserSettings", "() -> UserSettings", AcKind::Global),
    ("version", "() -> string", AcKind::Global),
    ("_G", "Shared script table", AcKind::Global),
    ("shared", "Shared script table", AcKind::Global),
    ("plugin", "Plugin", AcKind::Global),
];

fn stdlib_or_datatype_members(name: &str) -> Option<&'static [(&'static str, &'static str, AcKind)]> {
    const TASK: &[(&str, &str, AcKind)] = &[
        ("wait", "(duration: number?) -> number", AcKind::Method),
        ("spawn", "(f: function | thread, ...any) -> thread", AcKind::Method),
        ("defer", "(f: function | thread, ...any) -> thread", AcKind::Method),
        ("delay", "(duration: number, f: function | thread, ...any) -> thread", AcKind::Method),
        ("cancel", "(thread: thread) -> ()", AcKind::Method),
        ("synchronize", "() -> ()", AcKind::Method),
        ("desynchronize", "() -> ()", AcKind::Method),
    ];
    const MATH: &[(&str, &str, AcKind)] = &[
        ("abs", "(x: number) -> number", AcKind::Method),
        ("acos", "(x: number) -> number", AcKind::Method),
        ("asin", "(x: number) -> number", AcKind::Method),
        ("atan", "(y: number) -> number", AcKind::Method),
        ("atan2", "(y: number, x: number) -> number", AcKind::Method),
        ("ceil", "(x: number) -> number", AcKind::Method),
        ("clamp", "(x: number, min: number, max: number) -> number", AcKind::Method),
        ("cos", "(x: number) -> number", AcKind::Method),
        ("cosh", "(x: number) -> number", AcKind::Method),
        ("deg", "(x: number) -> number", AcKind::Method),
        ("exp", "(x: number) -> number", AcKind::Method),
        ("floor", "(x: number) -> number", AcKind::Method),
        ("fmod", "(x: number, y: number) -> number", AcKind::Method),
        ("frexp", "(x: number) -> (number, number)", AcKind::Method),
        ("huge", "number (infinity)", AcKind::Property),
        ("ldexp", "(m: number, e: number) -> number", AcKind::Method),
        ("lerp", "(a: number, b: number, t: number) -> number", AcKind::Method),
        ("log", "(x: number, base: number?) -> number", AcKind::Method),
        ("log10", "(x: number) -> number", AcKind::Method),
        ("map", "(x, inMin, inMax, outMin, outMax) -> number", AcKind::Method),
        ("max", "(x: number, ...number) -> number", AcKind::Method),
        ("min", "(x: number, ...number) -> number", AcKind::Method),
        ("modf", "(x: number) -> (number, number)", AcKind::Method),
        ("noise", "(x: number, y: number?, z: number?) -> number", AcKind::Method),
        ("pi", "number (3.14159...)", AcKind::Property),
        ("pow", "(x: number, y: number) -> number", AcKind::Method),
        ("rad", "(x: number) -> number", AcKind::Method),
        ("random", "(m: number?, n: number?) -> number", AcKind::Method),
        ("randomseed", "(x: number) -> ()", AcKind::Method),
        ("round", "(x: number) -> number", AcKind::Method),
        ("sign", "(x: number) -> number", AcKind::Method),
        ("sin", "(x: number) -> number", AcKind::Method),
        ("sinh", "(x: number) -> number", AcKind::Method),
        ("sqrt", "(x: number) -> number", AcKind::Method),
        ("tan", "(x: number) -> number", AcKind::Method),
        ("tanh", "(x: number) -> number", AcKind::Method),
    ];
    const TABLE: &[(&str, &str, AcKind)] = &[
        ("clear", "(t: table) -> ()", AcKind::Method),
        ("clone", "<T>(t: T) -> T", AcKind::Method),
        ("concat", "(t: {string}, sep: string?, i: number?, j: number?) -> string", AcKind::Method),
        ("create", "<V>(count: number, value: V?) -> {V}", AcKind::Method),
        ("find", "<V>(haystack: {V}, needle: V, init: number?) -> number?", AcKind::Method),
        ("freeze", "<T>(t: T) -> T", AcKind::Method),
        ("insert", "(t: table, posOrValue: any, value: any?) -> ()", AcKind::Method),
        ("isfrozen", "(t: table) -> boolean", AcKind::Method),
        ("move", "(src, a, b, t, dst?) -> table", AcKind::Method),
        ("pack", "(...any) -> { n: number }", AcKind::Method),
        ("remove", "<V>(t: {V}, pos: number?) -> V?", AcKind::Method),
        ("sort", "<V>(t: {V}, comp: ((V, V) -> boolean)?) -> ()", AcKind::Method),
        ("unpack", "<V>(list: {V}, i: number?, j: number?) -> ...V", AcKind::Method),
    ];
    const STRING: &[(&str, &str, AcKind)] = &[
        ("byte", "(s: string, i: number?, j: number?) -> ...number", AcKind::Method),
        ("char", "(...number) -> string", AcKind::Method),
        ("find", "(s: string, pattern: string, init: number?, plain: boolean?) -> (number?, number?)", AcKind::Method),
        ("format", "(s: string, ...any) -> string", AcKind::Method),
        ("gmatch", "(s: string, pattern: string) -> iterator", AcKind::Method),
        ("gsub", "(s: string, pattern: string, repl, n: number?) -> (string, number)", AcKind::Method),
        ("len", "(s: string) -> number", AcKind::Method),
        ("lower", "(s: string) -> string", AcKind::Method),
        ("match", "(s: string, pattern: string, init: number?) -> ...string?", AcKind::Method),
        ("pack", "(fmt: string, ...any) -> string", AcKind::Method),
        ("packsize", "(fmt: string) -> number", AcKind::Method),
        ("rep", "(s: string, n: number) -> string", AcKind::Method),
        ("reverse", "(s: string) -> string", AcKind::Method),
        ("split", "(s: string, separator: string?) -> {string}", AcKind::Method),
        ("sub", "(s: string, i: number, j: number?) -> string", AcKind::Method),
        ("unpack", "(fmt: string, s: string, pos: number?) -> ...any", AcKind::Method),
        ("upper", "(s: string) -> string", AcKind::Method),
    ];
    const BIT32: &[(&str, &str, AcKind)] = &[
        ("arshift", "(x: number, disp: number) -> number", AcKind::Method),
        ("band", "(...number) -> number", AcKind::Method),
        ("bnot", "(x: number) -> number", AcKind::Method),
        ("bor", "(...number) -> number", AcKind::Method),
        ("btest", "(...number) -> boolean", AcKind::Method),
        ("bxor", "(...number) -> number", AcKind::Method),
        ("byteswap", "(n: number) -> number", AcKind::Method),
        ("countlz", "(n: number) -> number", AcKind::Method),
        ("countrz", "(n: number) -> number", AcKind::Method),
        ("extract", "(n: number, field: number, width: number?) -> number", AcKind::Method),
        ("lrotate", "(x: number, disp: number) -> number", AcKind::Method),
        ("lshift", "(x: number, disp: number) -> number", AcKind::Method),
        ("replace", "(n: number, v: number, field: number, width: number?) -> number", AcKind::Method),
        ("rrotate", "(x: number, disp: number) -> number", AcKind::Method),
        ("rshift", "(x: number, disp: number) -> number", AcKind::Method),
    ];
    const BUFFER: &[(&str, &str, AcKind)] = &[
        ("create", "(size: number) -> buffer", AcKind::Method),
        ("fromstring", "(str: string) -> buffer", AcKind::Method),
        ("tostring", "(b: buffer) -> string", AcKind::Method),
        ("len", "(b: buffer) -> number", AcKind::Method),
        ("copy", "(target, targetOffset, source, sourceOffset?, count?)", AcKind::Method),
        ("fill", "(b: buffer, offset: number, value: number, count: number?)", AcKind::Method),
        ("readi8", "(b: buffer, offset: number) -> number", AcKind::Method),
        ("readu8", "(b: buffer, offset: number) -> number", AcKind::Method),
        ("readi16", "(b: buffer, offset: number) -> number", AcKind::Method),
        ("readu16", "(b: buffer, offset: number) -> number", AcKind::Method),
        ("readi32", "(b: buffer, offset: number) -> number", AcKind::Method),
        ("readu32", "(b: buffer, offset: number) -> number", AcKind::Method),
        ("readf32", "(b: buffer, offset: number) -> number", AcKind::Method),
        ("readf64", "(b: buffer, offset: number) -> number", AcKind::Method),
        ("readstring", "(b: buffer, offset: number, count: number) -> string", AcKind::Method),
        ("writei8", "(b: buffer, offset: number, value: number)", AcKind::Method),
        ("writeu8", "(b: buffer, offset: number, value: number)", AcKind::Method),
        ("writei16", "(b: buffer, offset: number, value: number)", AcKind::Method),
        ("writeu16", "(b: buffer, offset: number, value: number)", AcKind::Method),
        ("writei32", "(b: buffer, offset: number, value: number)", AcKind::Method),
        ("writeu32", "(b: buffer, offset: number, value: number)", AcKind::Method),
        ("writef32", "(b: buffer, offset: number, value: number)", AcKind::Method),
        ("writef64", "(b: buffer, offset: number, value: number)", AcKind::Method),
        ("writestring", "(b: buffer, offset: number, value: string, count: number?)", AcKind::Method),
    ];
    const COROUTINE: &[(&str, &str, AcKind)] = &[
        ("create", "(f: function) -> thread", AcKind::Method),
        ("resume", "(co: thread, ...any) -> (boolean, ...any)", AcKind::Method),
        ("running", "() -> thread", AcKind::Method),
        ("status", "(co: thread) -> string", AcKind::Method),
        ("wrap", "(f: function) -> function", AcKind::Method),
        ("yield", "(...any) -> ...any", AcKind::Method),
        ("isyieldable", "() -> boolean", AcKind::Method),
        ("close", "(co: thread) -> (boolean, any)", AcKind::Method),
    ];
    const UTF8: &[(&str, &str, AcKind)] = &[
        ("char", "(...number) -> string", AcKind::Method),
        ("charpattern", "string", AcKind::Property),
        ("codes", "(s: string) -> iterator", AcKind::Method),
        ("codepoint", "(s: string, i: number?, j: number?) -> ...number", AcKind::Method),
        ("len", "(s: string, i: number?, j: number?) -> (number?, number?)", AcKind::Method),
        ("offset", "(s: string, n: number, i: number?) -> number?", AcKind::Method),
        ("graphemes", "(s: string, i: number?, j: number?) -> iterator", AcKind::Method),
        ("nfcnormalize", "(s: string) -> string", AcKind::Method),
        ("nfdnormalize", "(s: string) -> string", AcKind::Method),
    ];
    const OS: &[(&str, &str, AcKind)] = &[
        ("clock", "() -> number", AcKind::Method),
        ("date", "(format: string?, time: number?) -> string | table", AcKind::Method),
        ("difftime", "(t2: number, t1: number) -> number", AcKind::Method),
        ("time", "(t: table?) -> number", AcKind::Method),
    ];
    const DEBUG: &[(&str, &str, AcKind)] = &[
        ("info", "(levelOrFunc, options: string) -> ...any", AcKind::Method),
        ("traceback", "(message: string?, level: number?) -> string", AcKind::Method),
        ("profilebegin", "(label: string) -> ()", AcKind::Method),
        ("profileend", "() -> ()", AcKind::Method),
        ("setmemorycategory", "(tag: string) -> ()", AcKind::Method),
        ("resetmemorycategory", "() -> ()", AcKind::Method),
    ];
    const VECTOR: &[(&str, &str, AcKind)] = &[
        ("create", "(x: number, y: number, z: number?) -> vector", AcKind::Method),
        ("magnitude", "(v: vector) -> number", AcKind::Method),
        ("normalize", "(v: vector) -> vector", AcKind::Method),
        ("cross", "(a: vector, b: vector) -> vector", AcKind::Method),
        ("dot", "(a: vector, b: vector) -> number", AcKind::Method),
        ("lerp", "(a: vector, b: vector, t: number) -> vector", AcKind::Method),
        ("abs", "(v: vector) -> vector", AcKind::Method),
        ("floor", "(v: vector) -> vector", AcKind::Method),
        ("ceil", "(v: vector) -> vector", AcKind::Method),
        ("clamp", "(v: vector, min: vector, max: vector) -> vector", AcKind::Method),
        ("zero", "vector", AcKind::Property),
        ("one", "vector", AcKind::Property),
    ];
    const INSTANCE_CTOR: &[(&str, &str, AcKind)] = &[
        ("new", "(className: string, parent: Instance?) -> Instance", AcKind::Method),
        ("fromExisting", "(existing: Instance) -> Instance", AcKind::Method),
    ];
    const VECTOR3: &[(&str, &str, AcKind)] = &[
        ("new", "(x: number?, y: number?, z: number?) -> Vector3", AcKind::Method),
        ("FromNormalId", "(normal: Enum.NormalId) -> Vector3", AcKind::Method),
        ("FromAxis", "(axis: Enum.Axis) -> Vector3", AcKind::Method),
        ("zero", "Vector3", AcKind::Property),
        ("one", "Vector3", AcKind::Property),
        ("xAxis", "Vector3", AcKind::Property),
        ("yAxis", "Vector3", AcKind::Property),
        ("zAxis", "Vector3", AcKind::Property),
        ("X", "number", AcKind::Property),
        ("Y", "number", AcKind::Property),
        ("Z", "number", AcKind::Property),
        ("Magnitude", "number", AcKind::Property),
        ("Unit", "Vector3", AcKind::Property),
        ("Dot", "(other: Vector3) -> number", AcKind::Method),
        ("Cross", "(other: Vector3) -> Vector3", AcKind::Method),
        ("Lerp", "(goal: Vector3, alpha: number) -> Vector3", AcKind::Method),
        ("FuzzyEq", "(other: Vector3, epsilon: number?) -> boolean", AcKind::Method),
        ("Angle", "(other: Vector3, axis: Vector3?) -> number", AcKind::Method),
    ];
    const VECTOR2: &[(&str, &str, AcKind)] = &[
        ("new", "(x: number?, y: number?) -> Vector2", AcKind::Method),
        ("zero", "Vector2", AcKind::Property),
        ("one", "Vector2", AcKind::Property),
        ("xAxis", "Vector2", AcKind::Property),
        ("yAxis", "Vector2", AcKind::Property),
        ("X", "number", AcKind::Property),
        ("Y", "number", AcKind::Property),
        ("Magnitude", "number", AcKind::Property),
        ("Unit", "Vector2", AcKind::Property),
        ("Dot", "(other: Vector2) -> number", AcKind::Method),
        ("Cross", "(other: Vector2) -> number", AcKind::Method),
        ("Lerp", "(goal: Vector2, alpha: number) -> Vector2", AcKind::Method),
    ];
    const CFRAME: &[(&str, &str, AcKind)] = &[
        ("new", "(...) -> CFrame", AcKind::Method),
        ("Angles", "(rx: number, ry: number, rz: number) -> CFrame", AcKind::Method),
        ("fromEulerAnglesXYZ", "(rx: number, ry: number, rz: number) -> CFrame", AcKind::Method),
        ("fromEulerAnglesYXZ", "(rx: number, ry: number, rz: number) -> CFrame", AcKind::Method),
        ("fromOrientation", "(rx: number, ry: number, rz: number) -> CFrame", AcKind::Method),
        ("fromAxisAngle", "(v: Vector3, r: number) -> CFrame", AcKind::Method),
        ("fromMatrix", "(pos: Vector3, vX: Vector3, vY: Vector3, vZ: Vector3?) -> CFrame", AcKind::Method),
        ("lookAt", "(at: Vector3, lookAt: Vector3, up: Vector3?) -> CFrame", AcKind::Method),
        ("lookAlong", "(at: Vector3, direction: Vector3, up: Vector3?) -> CFrame", AcKind::Method),
        ("identity", "CFrame", AcKind::Property),
        ("Position", "Vector3", AcKind::Property),
        ("Rotation", "CFrame", AcKind::Property),
        ("LookVector", "Vector3", AcKind::Property),
        ("RightVector", "Vector3", AcKind::Property),
        ("UpVector", "Vector3", AcKind::Property),
        ("X", "number", AcKind::Property),
        ("Y", "number", AcKind::Property),
        ("Z", "number", AcKind::Property),
        ("Inverse", "() -> CFrame", AcKind::Method),
        ("Lerp", "(goal: CFrame, alpha: number) -> CFrame", AcKind::Method),
        ("ToWorldSpace", "(cf: CFrame) -> CFrame", AcKind::Method),
        ("ToObjectSpace", "(cf: CFrame) -> CFrame", AcKind::Method),
        ("PointToWorldSpace", "(v3: Vector3) -> Vector3", AcKind::Method),
        ("PointToObjectSpace", "(v3: Vector3) -> Vector3", AcKind::Method),
        ("VectorToWorldSpace", "(v3: Vector3) -> Vector3", AcKind::Method),
        ("VectorToObjectSpace", "(v3: Vector3) -> Vector3", AcKind::Method),
        ("GetComponents", "() -> (number, ...)", AcKind::Method),
        ("ToEulerAnglesXYZ", "() -> (number, number, number)", AcKind::Method),
        ("ToEulerAnglesYXZ", "() -> (number, number, number)", AcKind::Method),
        ("ToOrientation", "() -> (number, number, number)", AcKind::Method),
    ];
    const COLOR3: &[(&str, &str, AcKind)] = &[
        ("new", "(r: number?, g: number?, b: number?) -> Color3", AcKind::Method),
        ("fromRGB", "(r: number, g: number, b: number) -> Color3", AcKind::Method),
        ("fromHSV", "(h: number, s: number, v: number) -> Color3", AcKind::Method),
        ("fromHex", "(hex: string) -> Color3", AcKind::Method),
        ("R", "number", AcKind::Property),
        ("G", "number", AcKind::Property),
        ("B", "number", AcKind::Property),
        ("Lerp", "(color: Color3, alpha: number) -> Color3", AcKind::Method),
        ("ToHSV", "() -> (number, number, number)", AcKind::Method),
        ("ToHex", "() -> string", AcKind::Method),
        ("GetLuminance", "() -> number", AcKind::Method),
        ("GetContrastRatio", "(other: Color3) -> number", AcKind::Method),
        ("GetContrastingColor", "(...Color3) -> Color3", AcKind::Method),
    ];
    const UDIM2: &[(&str, &str, AcKind)] = &[
        ("new", "(xScale, xOffset, yScale, yOffset) -> UDim2", AcKind::Method),
        ("fromScale", "(xScale: number, yScale: number) -> UDim2", AcKind::Method),
        ("fromOffset", "(xOffset: number, yOffset: number) -> UDim2", AcKind::Method),
        ("X", "UDim", AcKind::Property),
        ("Y", "UDim", AcKind::Property),
        ("Lerp", "(goal: UDim2, alpha: number) -> UDim2", AcKind::Method),
    ];
    const UDIM: &[(&str, &str, AcKind)] = &[
        ("new", "(scale: number?, offset: number?) -> UDim", AcKind::Method),
        ("Scale", "number", AcKind::Property),
        ("Offset", "number", AcKind::Property),
    ];
    const BRICKCOLOR: &[(&str, &str, AcKind)] = &[
        ("new", "(val: string | number | Color3) -> BrickColor", AcKind::Method),
        ("Random", "() -> BrickColor", AcKind::Method),
        ("White", "() -> BrickColor", AcKind::Method),
        ("Black", "() -> BrickColor", AcKind::Method),
        ("Red", "() -> BrickColor", AcKind::Method),
        ("Blue", "() -> BrickColor", AcKind::Method),
        ("Green", "() -> BrickColor", AcKind::Method),
        ("Yellow", "() -> BrickColor", AcKind::Method),
        ("Color", "Color3", AcKind::Property),
        ("Name", "string", AcKind::Property),
        ("Number", "number", AcKind::Property),
    ];
    const TWEENINFO: &[(&str, &str, AcKind)] = &[
        ("new", "(time?, style?, dir?, repeatCount?, reverses?, delayTime?) -> TweenInfo", AcKind::Method),
        ("Time", "number", AcKind::Property),
        ("EasingStyle", "Enum.EasingStyle", AcKind::Property),
        ("EasingDirection", "Enum.EasingDirection", AcKind::Property),
        ("RepeatCount", "number", AcKind::Property),
        ("Reverses", "boolean", AcKind::Property),
        ("DelayTime", "number", AcKind::Property),
    ];
    const RAYCASTPARAMS: &[(&str, &str, AcKind)] = &[
        ("new", "() -> RaycastParams", AcKind::Method),
        ("FilterDescendantsInstances", "{Instance}", AcKind::Property),
        ("FilterType", "Enum.RaycastFilterType", AcKind::Property),
        ("IgnoreWater", "boolean", AcKind::Property),
        ("CollisionGroup", "string", AcKind::Property),
        ("RespectCanCollide", "boolean", AcKind::Property),
        ("BruteForceAllSlow", "boolean", AcKind::Property),
        ("AddToFilter", "(instances: Instance | {Instance}) -> ()", AcKind::Method),
    ];
    const OVERLAPPARAMS: &[(&str, &str, AcKind)] = &[
        ("new", "() -> OverlapParams", AcKind::Method),
        ("FilterDescendantsInstances", "{Instance}", AcKind::Property),
        ("FilterType", "Enum.RaycastFilterType", AcKind::Property),
        ("MaxParts", "number", AcKind::Property),
        ("CollisionGroup", "string", AcKind::Property),
        ("RespectCanCollide", "boolean", AcKind::Property),
        ("AddToFilter", "(instances: Instance | {Instance}) -> ()", AcKind::Method),
    ];
    const DATETIME: &[(&str, &str, AcKind)] = &[
        ("now", "() -> DateTime", AcKind::Method),
        ("fromUnixTimestamp", "(unixTimestamp: number) -> DateTime", AcKind::Method),
        ("fromUnixTimestampMillis", "(ms: number) -> DateTime", AcKind::Method),
        ("fromUniversalTime", "(year, month?, day?, hour?, min?, sec?, ms?) -> DateTime", AcKind::Method),
        ("fromLocalTime", "(year, month?, day?, hour?, min?, sec?, ms?) -> DateTime", AcKind::Method),
        ("fromIsoDate", "(isoDate: string) -> DateTime?", AcKind::Method),
        ("UnixTimestamp", "number", AcKind::Property),
        ("UnixTimestampMillis", "number", AcKind::Property),
        ("ToIsoDate", "() -> string", AcKind::Method),
        ("ToUniversalTime", "() -> table", AcKind::Method),
        ("ToLocalTime", "() -> table", AcKind::Method),
        ("FormatUniversalTime", "(format: string, locale: string) -> string", AcKind::Method),
        ("FormatLocalTime", "(format: string, locale: string) -> string", AcKind::Method),
    ];
    const RANDOM: &[(&str, &str, AcKind)] = &[
        ("new", "(seed: number?) -> Random", AcKind::Method),
        ("NextNumber", "(min: number?, max: number?) -> number", AcKind::Method),
        ("NextInteger", "(min: number, max: number) -> number", AcKind::Method),
        ("NextUnitVector", "() -> Vector3", AcKind::Method),
        ("Shuffle", "(tb: {any}) -> ()", AcKind::Method),
        ("Clone", "() -> Random", AcKind::Method),
    ];
    const FONT: &[(&str, &str, AcKind)] = &[
        ("new", "(family: string, weight?, style?) -> Font", AcKind::Method),
        ("fromEnum", "(font: Enum.Font) -> Font", AcKind::Method),
        ("fromId", "(id: number, weight?, style?) -> Font", AcKind::Method),
        ("fromName", "(name: string, weight?, style?) -> Font", AcKind::Method),
    ];
    const SIGNAL: &[(&str, &str, AcKind)] = &[
        ("Connect", "(func: (...any) -> ()) -> RBXScriptConnection", AcKind::Method),
        ("Once", "(func: (...any) -> ()) -> RBXScriptConnection", AcKind::Method),
        ("Wait", "() -> ...any", AcKind::Method),
        ("ConnectParallel", "(func: (...any) -> ()) -> RBXScriptConnection", AcKind::Method),
    ];
    const CONNECTION: &[(&str, &str, AcKind)] = &[
        ("Disconnect", "() -> ()", AcKind::Method),
        ("Connected", "boolean", AcKind::Property),
    ];
    const SIMPLE_NEW: &[(&str, &str, AcKind)] = &[
        ("new", "(...) -> datatype", AcKind::Method),
    ];

    match name {
        "task" => Some(TASK),
        "math" => Some(MATH),
        "table" => Some(TABLE),
        "string" => Some(STRING),
        "bit32" => Some(BIT32),
        "buffer" => Some(BUFFER),
        "coroutine" => Some(COROUTINE),
        "utf8" => Some(UTF8),
        "os" => Some(OS),
        "debug" => Some(DEBUG),
        "vector" => Some(VECTOR),
        "Instance" => Some(INSTANCE_CTOR),
        "Vector3" => Some(VECTOR3),
        "Vector2" => Some(VECTOR2),
        "CFrame" => Some(CFRAME),
        "Color3" => Some(COLOR3),
        "UDim2" => Some(UDIM2),
        "UDim" => Some(UDIM),
        "BrickColor" => Some(BRICKCOLOR),
        "TweenInfo" => Some(TWEENINFO),
        "RaycastParams" => Some(RAYCASTPARAMS),
        "OverlapParams" => Some(OVERLAPPARAMS),
        "DateTime" => Some(DATETIME),
        "Random" => Some(RANDOM),
        "Font" => Some(FONT),
        "RBXScriptSignal" => Some(SIGNAL),
        "RBXScriptConnection" => Some(CONNECTION),
        "ColorSequence"
        | "ColorSequenceKeypoint"
        | "NumberSequence"
        | "NumberSequenceKeypoint"
        | "NumberRange"
        | "Rect"
        | "Ray"
        | "Region3"
        | "PhysicalProperties"
        | "PathWaypoint"
        | "Faces"
        | "Axes"
        | "SharedTable"
        | "CatalogSearchParams" => Some(SIMPLE_NEW),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Context Parser (Identifier, Dotted/Colon Chain, or String Argument)
// ---------------------------------------------------------------------------

/// Parses a dotted/colon identifier chain ending just before `end` (char index),
/// e.g. `game.Workspace.Baseplate` -> `["game", "Workspace", "Baseplate"]`,
/// `game:GetService("Players")` -> `["game", "Players"]`.
fn parse_receiver_chain(chars: &[char], end: usize) -> Vec<String> {
    let mut segments: Vec<String> = Vec::new();
    let mut pos = end;

    loop {
        // Skip trailing whitespace before `.` / `:`
        while pos > 0 && (chars[pos - 1] == ' ' || chars[pos - 1] == '\t') {
            pos -= 1;
        }
        if pos == 0 {
            break;
        }
        // Handle call expressions like `:GetService("Players")` / `:WaitForChild("Part")`
        if chars[pos - 1] == ')' {
            let mut depth = 1usize;
            let mut open = pos - 1;
            while open > 0 && depth > 0 {
                open -= 1;
                if chars[open] == ')' {
                    depth += 1;
                } else if chars[open] == '(' {
                    depth -= 1;
                }
            }
            if depth != 0 {
                break;
            }
            let inner: String = chars[open + 1..pos - 1].iter().collect();
            let arg = inner.trim();
            let quoted = (arg.starts_with('"') && arg.ends_with('"') && arg.len() >= 2)
                .then(|| &arg[1..arg.len() - 1])
                .or_else(|| {
                    (arg.starts_with('\'') && arg.ends_with('\'') && arg.len() >= 2)
                        .then(|| &arg[1..arg.len() - 1])
                });
            // Read method name before `(`
            let mut m_end = open;
            while m_end > 0 && (chars[m_end - 1] == ' ' || chars[m_end - 1] == '\t') {
                m_end -= 1;
            }
            let mut m_start = m_end;
            while m_start > 0 && is_ident_char(chars[m_start - 1]) {
                m_start -= 1;
            }
            let method: String = chars[m_start..m_end].iter().collect();
            if let Some(target_name) = quoted {
                if matches!(
                    method.as_str(),
                    "GetService" | "FindService" | "FindFirstChild" | "WaitForChild"
                ) {
                    segments.push(target_name.to_string());
                } else if matches!(
                    method.as_str(),
                    "FindFirstChildOfClass"
                        | "FindFirstChildWhichIsA"
                        | "FindFirstAncestorOfClass"
                        | "FindFirstAncestorWhichIsA"
                ) {
                    segments.push(format!("__CLASS__:{target_name}"));
                } else if method == "new" && m_start > 0 && chars[m_start - 1] == '.' {
                    segments.push(format!("__INSTANCE_NEW__:{target_name}"));
                    break;
                }
            }
            pos = m_start;
            if pos > 0 && (chars[pos - 1] == '.' || chars[pos - 1] == ':') {
                pos -= 1;
                continue;
            }
            break;
        }

        // Plain identifier segment
        let mut seg_start = pos;
        while seg_start > 0 && is_ident_char(chars[seg_start - 1]) {
            seg_start -= 1;
        }
        if seg_start == pos || !is_ident_start(chars[seg_start]) {
            break;
        }
        segments.push(chars[seg_start..pos].iter().collect());
        pos = seg_start;
        if pos > 0 && (chars[pos - 1] == '.' || chars[pos - 1] == ':') {
            if chars[pos - 1] == '.' && pos >= 2 && chars[pos - 2] == '.' {
                break;
            }
            pos -= 1;
            continue;
        }
        break;
    }

    segments.reverse();
    segments
}

/// Computes the autocomplete context at `cursor` (char index) in `src`.
pub fn autocomplete_context(src: &str, cursor: usize) -> Option<AcContext> {
    let chars: Vec<char> = src.chars().collect();
    if cursor > chars.len() {
        return None;
    }
    let mut line_start = cursor;
    while line_start > 0 && chars[line_start - 1] != '\n' {
        line_start -= 1;
    }
    let mut ls_ws = line_start;
    while ls_ws < cursor && (chars[ls_ws] == ' ' || chars[ls_ws] == '\t') {
        ls_ws += 1;
    }
    if ls_ws + 3 <= cursor && chars[ls_ws] == '-' && chars[ls_ws + 1] == '-' && chars[ls_ws + 2] == '!' {
        let mut at_top = true;
        let mut scan = 0usize;
        while scan < line_start {
            let mut end = scan;
            while end < line_start && chars[end] != '\n' {
                end += 1;
            }
            let mut p = scan;
            while p < end && (chars[p] == ' ' || chars[p] == '\t' || chars[p] == '\r') {
                p += 1;
            }
            if p < end && !(p + 1 < end && chars[p] == '-' && chars[p + 1] == '-') {
                at_top = false;
                break;
            }
            scan = end + 1;
        }
        if at_top {
            let dir_start = ls_ws + 3;
            let prefix: String = chars[dir_start..cursor].iter().collect();
            if !prefix.contains('\n') {
                return Some(AcContext {
                    replace_start: dir_start,
                    prefix,
                    trigger: TriggerKind::Directive,
                });
            }
        }
    }
    if ls_ws < cursor && chars[ls_ws] == '@' {
        let attr_start = ls_ws + 1;
        if chars[attr_start..cursor].iter().all(|&c| is_ident_char(c)) {
            let prefix: String = chars[attr_start..cursor].iter().collect();
            return Some(AcContext {
                replace_start: attr_start,
                prefix,
                trigger: TriggerKind::Attribute,
            });
        }
    }
    let mut in_str: Option<char> = None;
    let mut i = line_start;
    while i < cursor {
        let ch = chars[i];
        if let Some(q) = in_str {
            if ch == '\\' {
                i += 2;
                continue;
            }
            if ch == q {
                in_str = None;
            }
        } else if ch == '"' || ch == '\'' {
            in_str = Some(ch);
        } else if ch == '-' && i + 1 < cursor && chars[i + 1] == '-' {
            return None;
        }
        i += 1;
    }

    // 1. Check for string-argument completion: e.g. `game:GetService("Play`, `Instance.new("Pa`
    let mut s_start = cursor;
    while s_start > 0 && is_ident_char(chars[s_start - 1]) {
        s_start -= 1;
    }
    if s_start > 0 && (chars[s_start - 1] == '"' || chars[s_start - 1] == '\'') {
        let mut p = s_start - 1;
        while p > 0 && (chars[p - 1] == ' ' || chars[p - 1] == '\t') {
            p -= 1;
        }
        if p > 0 && chars[p - 1] == '(' {
            p -= 1;
            while p > 0 && (chars[p - 1] == ' ' || chars[p - 1] == '\t') {
                p -= 1;
            }
            let fn_end = p;
            let mut fn_start = fn_end;
            while fn_start > 0 && is_ident_char(chars[fn_start - 1]) {
                fn_start -= 1;
            }
            let func: String = chars[fn_start..fn_end].iter().collect();
            if matches!(
                func.as_str(),
                "GetService"
                    | "FindService"
                    | "new"
                    | "IsA"
                    | "FindFirstChild"
                    | "WaitForChild"
                    | "FindFirstChildOfClass"
                    | "FindFirstChildWhichIsA"
                    | "FindFirstAncestorOfClass"
            ) {
                let receiver_chain = if fn_start > 0 && (chars[fn_start - 1] == '.' || chars[fn_start - 1] == ':') {
                    parse_receiver_chain(&chars, fn_start - 1)
                } else {
                    Vec::new()
                };
                return Some(AcContext {
                    replace_start: s_start,
                    prefix: chars[s_start..cursor].iter().collect(),
                    trigger: TriggerKind::StringArg { func, receiver_chain },
                });
            }
        }
    }

    // 2. Member trigger: `.` or `:`
    let prefix: String = chars[s_start..cursor].iter().collect();
    if s_start > 0 && (chars[s_start - 1] == '.' || chars[s_start - 1] == ':') {
        let sep = chars[s_start - 1];
        if sep == '.' && s_start >= 2 && (chars[s_start - 2] == '.' || chars[s_start - 2].is_ascii_digit()) {
            return None;
        }
        let chain = parse_receiver_chain(&chars, s_start - 1);
        return Some(AcContext {
            replace_start: s_start,
            prefix,
            trigger: TriggerKind::Member { sep, chain },
        });
    }

    // 3. Plain identifier trigger (>= 1 char)
    if !prefix.is_empty() && prefix.chars().next().is_some_and(is_ident_start) {
        return Some(AcContext {
            replace_start: s_start,
            prefix,
            trigger: TriggerKind::Identifier,
        });
    }

    None
}

// ---------------------------------------------------------------------------
// Local Type Inference, Module Exports & Live DataModel Path Resolution
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct ModuleExport {
    name: String,
    kind: AcKind,
    detail: String,
    ty: Option<Box<InferredType>>,
}

#[derive(Clone, Debug)]
enum InferredType {
    /// A live instance in the open Document (with its Roblox ClassName).
    Instance { r: Option<Ref>, class: String },
    /// A Roblox datatype or Luau stdlib table (e.g. "Vector3", "CFrame", "Color3", "string").
    Datatype(String),
    /// A Luau primitive type (e.g. "number", "boolean").
    Primitive(String),
    /// An optional Luau type `T?` (unwrapped to `T` inside `if local` / `while local` bodies).
    Optional(Box<InferredType>),
    /// An Enum group (e.g. `Enum` -> `None`, `Enum.Material` -> `Some("Material")`).
    Enum(Option<String>),
    /// Exported values/functions from a required `ModuleScript` (Luau Modularity `export`).
    Module(Vec<ModuleExport>),
}

impl InferredType {
    fn unwrap_optional(self) -> InferredType {
        match self {
            InferredType::Optional(inner) => inner.unwrap_optional(),
            other => other,
        }
    }

    fn format_detail(&self) -> String {
        match self {
            InferredType::Instance { class, .. } => class.clone(),
            InferredType::Datatype(dt) => dt.clone(),
            InferredType::Primitive(p) => p.clone(),
            InferredType::Optional(inner) => format!("{}?", inner.format_detail()),
            InferredType::Enum(Some(e)) => format!("Enum.{e}"),
            InferredType::Enum(None) => "Enum".to_string(),
            InferredType::Module(_) => "ModuleScript".to_string(),
        }
    }
}

fn parse_type_annotation(raw: &str, unwrap_optional: bool) -> Option<InferredType> {
    let mut ty = raw.trim();
    if ty.is_empty() {
        return None;
    }
    let mut is_opt = false;
    if let Some(stripped) = ty.strip_suffix('?') {
        ty = stripped.trim();
        is_opt = true;
    } else if let Some(stripped) = ty.strip_suffix("| nil") {
        ty = stripped.trim();
        is_opt = true;
    } else if let Some(stripped) = ty.strip_prefix("nil |") {
        ty = stripped.trim();
        is_opt = true;
    }
    if ty.is_empty() || !ty.chars().next().is_some_and(is_ident_start) {
        return None;
    }
    let base = if stdlib_or_datatype_members(ty).is_some() {
        InferredType::Datatype(ty.to_string())
    } else if matches!(
        ty,
        "number" | "boolean" | "any" | "unknown" | "table" | "thread" | "function" | "nil" | "never"
    ) {
        InferredType::Primitive(ty.to_string())
    } else {
        InferredType::Instance { r: None, class: ty.to_string() }
    };
    if is_opt && !unwrap_optional {
        Some(InferredType::Optional(Box::new(base)))
    } else {
        Some(base)
    }
}

fn strip_trailing_keyword<'a>(s: &'a str, kw: &str) -> &'a str {
    let trimmed = s.trim();
    if let Some(prefix) = trimmed.strip_suffix(kw) {
        if prefix.is_empty()
            || prefix
                .chars()
                .next_back()
                .is_some_and(|c| !is_ident_char(c))
        {
            return prefix.trim();
        }
    }
    // Also handle single-line `if local x = expr then body` / `while local x = expr do body`
    let needle = format!(" {kw}");
    if let Some(pos) = trimmed.find(&needle) {
        let after = pos + needle.len();
        if after == trimmed.len()
            || trimmed[after..]
                .chars()
                .next()
                .is_some_and(|c| !is_ident_char(c))
        {
            return trimmed[..pos].trim();
        }
    }
    trimmed
}

fn starts_with_kw(s: &str, kw: &str) -> bool {
    if let Some(rest) = s.strip_prefix(kw) {
        rest.is_empty() || rest.chars().next().is_some_and(|c| !is_ident_char(c))
    } else {
        false
    }
}

fn ends_with_kw(s: &str, kw: &str) -> bool {
    if let Some(prefix) = s.strip_suffix(kw) {
        prefix.is_empty() || prefix.chars().next_back().is_some_and(|c| !is_ident_char(c))
    } else {
        false
    }
}

fn bind_declaration(
    decl: &str,
    unwrap_optional: bool,
    scope: &mut HashMap<String, InferredType>,
    visible: &HashMap<String, InferredType>,
    doc: Option<&Document>,
    script_ref: Option<Ref>,
    visited: &mut HashSet<Ref>,
    visits: &mut usize,
) -> Option<(String, InferredType)> {
    let (lhs, rhs) = match decl.split_once('=') {
        Some((l, r)) => (l.trim(), Some(r.trim())),
        None => (decl.trim(), None),
    };
    // Explicit Luau type annotation: `local hum: Humanoid? = ...`
    if let Some((var, ty_str)) = lhs.split_once(':') {
        let var = var.trim();
        if var.chars().next().is_some_and(is_ident_start) && var.chars().all(is_ident_char) {
            if let Some(ty) = parse_type_annotation(ty_str, unwrap_optional) {
                scope.insert(var.to_string(), ty.clone());
                return Some((var.to_string(), ty));
            }
        }
    }
    let var = lhs.trim();
    if !var.chars().next().is_some_and(is_ident_start) || !var.chars().all(is_ident_char) {
        return None;
    }
    if let Some(expr) = rhs {
        if let Some(mut ty) = infer_expr_type(expr, visible, doc, script_ref, visited, visits) {
            if unwrap_optional {
                ty = ty.unwrap_optional();
            }
            scope.insert(var.to_string(), ty.clone());
            return Some((var.to_string(), ty));
        }
    }
    None
}

fn flatten_scopes(scopes: &[HashMap<String, InferredType>]) -> HashMap<String, InferredType> {
    let mut map = HashMap::new();
    for s in scopes {
        for (k, v) in s {
            map.insert(k.clone(), v.clone());
        }
    }
    map
}

fn infer_locals(
    src: &str,
    cursor: usize,
    doc: Option<&Document>,
    script_ref: Option<Ref>,
) -> HashMap<String, InferredType> {
    let mut visited = HashSet::new();
    if let Some(sr) = script_ref {
        visited.insert(sr);
    }
    let mut visits = 0usize;
    infer_locals_inner(src, Some(cursor), doc, script_ref, &mut visited, &mut visits)
}

fn infer_locals_inner(
    src: &str,
    cursor: Option<usize>,
    doc: Option<&Document>,
    script_ref: Option<Ref>,
    visited: &mut HashSet<Ref>,
    visits: &mut usize,
) -> HashMap<String, InferredType> {
    let (cursor_line, cursor_col) = if let Some(c) = cursor {
        let mut ln = 0usize;
        let mut col = 0usize;
        for (idx, ch) in src.chars().enumerate() {
            if idx == c {
                break;
            }
            if ch == '\n' {
                ln += 1;
                col = 0;
            } else {
                col += 1;
            }
        }
        (ln, col)
    } else {
        (usize::MAX, usize::MAX)
    };

    let mut scopes: Vec<HashMap<String, InferredType>> = vec![HashMap::new()];

    for (line_idx, raw) in src.lines().enumerate() {
        if line_idx > cursor_line {
            break;
        }
        let effective_raw: String = if line_idx == cursor_line && cursor_col != usize::MAX {
            raw.chars().take(cursor_col).collect()
        } else {
            raw.to_string()
        };
        let line = effective_raw.split("--").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }

        // Closing block on its own line (`end` or `until ...`)
        if (starts_with_kw(line, "end") || starts_with_kw(line, "until")) && scopes.len() > 1 {
            scopes.pop();
            continue;
        }

        // `else` switches branch scope
        if line == "else" {
            if scopes.len() > 1 {
                scopes.pop();
            }
            scopes.push(HashMap::new());
            continue;
        }

        // `elseif local x = expr then` / `elseif const x = expr then`
        if let Some(rest) = line
            .strip_prefix("elseif local ")
            .or_else(|| line.strip_prefix("elseif const "))
        {
            if scopes.len() > 1 {
                scopes.pop();
            }
            let visible = flatten_scopes(&scopes);
            let mut new_scope = HashMap::new();
            let decl = strip_trailing_keyword(rest, "then");
            bind_declaration(decl, true, &mut new_scope, &visible, doc, script_ref, visited, visits);
            scopes.push(new_scope);
            continue;
        }
        if starts_with_kw(line, "elseif") {
            if scopes.len() > 1 {
                scopes.pop();
            }
            scopes.push(HashMap::new());
            continue;
        }

        // `if local x = expr then` / `if const x = expr then`
        if let Some(rest) = line
            .strip_prefix("if local ")
            .or_else(|| line.strip_prefix("if const "))
        {
            let visible = flatten_scopes(&scopes);
            let mut new_scope = HashMap::new();
            let decl = strip_trailing_keyword(rest, "then");
            bind_declaration(decl, true, &mut new_scope, &visible, doc, script_ref, visited, visits);
            if !(line_idx < cursor_line && ends_with_kw(line, "end")) {
                scopes.push(new_scope);
            }
            continue;
        }

        // `while local x = expr do` / `while const x = expr do`
        if let Some(rest) = line
            .strip_prefix("while local ")
            .or_else(|| line.strip_prefix("while const "))
        {
            let visible = flatten_scopes(&scopes);
            let mut new_scope = HashMap::new();
            let decl = strip_trailing_keyword(rest, "do");
            bind_declaration(decl, true, &mut new_scope, &visible, doc, script_ref, visited, visits);
            if !(line_idx < cursor_line && ends_with_kw(line, "end")) {
                scopes.push(new_scope);
            }
            continue;
        }

        // `export local`, `export const`, `local`, `const` (excluding `function`)
        if let Some(rest) = line
            .strip_prefix("export local ")
            .or_else(|| line.strip_prefix("export const "))
            .or_else(|| line.strip_prefix("local "))
            .or_else(|| line.strip_prefix("const "))
        {
            if !rest.starts_with("function ") {
                let visible = flatten_scopes(&scopes);
                let cur_scope = scopes.last_mut().unwrap();
                bind_declaration(rest, false, cur_scope, &visible, doc, script_ref, visited, visits);
                // Also handle inline `if local` / `if const` expression on RHS:
                // e.g. `local y = if local x = maybePart then x.`
                if let Some((_, rhs)) = rest.split_once('=') {
                    let rhs = rhs.trim();
                    if let Some(cond_rest) = rhs
                        .strip_prefix("if local ")
                        .or_else(|| rhs.strip_prefix("if const "))
                    {
                        if line_idx == cursor_line || !rhs.contains(" else ") {
                            let visible_now = flatten_scopes(&scopes);
                            let cur_scope = scopes.last_mut().unwrap();
                            let decl = strip_trailing_keyword(cond_rest, "then");
                            bind_declaration(decl, true, cur_scope, &visible_now, doc, script_ref, visited, visits);
                        }
                    }
                }
                continue;
            }
        }

        // Function declarations & typed parameters: `export function foo(p: Player)` / `local function ...` / `function ...`
        let is_fn_decl = line.starts_with("export function ")
            || line.starts_with("local function ")
            || line.starts_with("function ");
        if is_fn_decl {
            let mut fn_scope = HashMap::new();
            if let Some(open) = line.find('(') {
                if let Some(close) = line[open + 1..].find(')') {
                    let params = &line[open + 1..open + 1 + close];
                    for p in params.split(',') {
                        if let Some((pname, ty)) = p.split_once(':') {
                            let pname = pname.trim();
                            if pname.chars().next().is_some_and(is_ident_start)
                                && pname.chars().all(is_ident_char)
                            {
                                if let Some(inferred) = parse_type_annotation(ty, false) {
                                    fn_scope.insert(pname.to_string(), inferred);
                                }
                            }
                        }
                    }
                }
            }
            if !(line_idx < cursor_line && ends_with_kw(line, "end")) {
                scopes.push(fn_scope);
            }
            continue;
        }

        // Other block openers (`if ... then`, `while ... do`, `for ... do`, `repeat`, `do`)
        let opens_block = ((starts_with_kw(line, "if") && ends_with_kw(line, "then"))
            || ((starts_with_kw(line, "while") || starts_with_kw(line, "for")) && ends_with_kw(line, "do"))
            || line == "do"
            || line == "repeat")
            && !(line_idx < cursor_line && ends_with_kw(line, "end"));
        if opens_block {
            scopes.push(HashMap::new());
            continue;
        }

        // Inline typed parameters on callback expressions like `event:Connect(function(player: Player)`
        if line.contains("function(") || line.contains("function (") {
            if let Some(open) = line.find('(') {
                if let Some(fn_pos) = line.find("function") {
                    if let Some(p_open_rel) = line[fn_pos..].find('(') {
                        let p_open = fn_pos + p_open_rel;
                        if let Some(p_close_rel) = line[p_open + 1..].find(')') {
                            let params = &line[p_open + 1..p_open + 1 + p_close_rel];
                            let mut cb_scope = HashMap::new();
                            for p in params.split(',') {
                                if let Some((pname, ty)) = p.split_once(':') {
                                    let pname = pname.trim();
                                    if pname.chars().next().is_some_and(is_ident_start)
                                        && pname.chars().all(is_ident_char)
                                    {
                                        if let Some(inferred) = parse_type_annotation(ty, false) {
                                            cb_scope.insert(pname.to_string(), inferred);
                                        }
                                    }
                                }
                            }
                            if !(line_idx < cursor_line && ends_with_kw(line, "end")) {
                                scopes.push(cb_scope);
                            }
                            let _ = open;
                        }
                    }
                }
            }
        }
    }

    flatten_scopes(&scopes)
}

fn find_child_by_name_or_class(doc: &Document, parent: Ref, seg: &str) -> Option<Ref> {
    let by_name = doc.dom.get_by_ref(parent).and_then(|p| {
        p.children().iter().copied().find(|&c| {
            doc.dom.get_by_ref(c).is_some_and(|ci| ci.name == seg)
        })
    });
    by_name.or_else(|| doc.find_child(parent, seg))
}

fn parse_module_exports(
    doc: &Document,
    module_ref: Ref,
    visited: &mut HashSet<Ref>,
    visits: &mut usize,
) -> Vec<ModuleExport> {
    if *visits >= 64 || !visited.insert(module_ref) {
        return Vec::new();
    }
    *visits += 1;

    let source = match doc.prop(module_ref, "Source") {
        Some(rbx_dom_weak::types::Variant::String(s)) => s,
        _ => {
            visited.remove(&module_ref);
            return Vec::new();
        }
    };

    let mut exports: Vec<ModuleExport> = Vec::new();
    let mut seen_exports: HashSet<String> = HashSet::new();
    let mut locals: HashMap<String, InferredType> = HashMap::new();

    for raw in source.lines() {
        let line = raw.split("--").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }

        // `export function foo(a, b): ReturnType`
        if let Some(rest) = line.strip_prefix("export function ") {
            let rest = rest.trim_start();
            let name_end = rest
                .find(|c: char| !is_ident_char(c))
                .unwrap_or(rest.len());
            let name = &rest[..name_end];
            if !name.is_empty() && name.chars().next().is_some_and(is_ident_start) && seen_exports.insert(name.to_string()) {
                let sig = rest[name_end..].trim();
                let detail = if sig.starts_with('(') {
                    sig.to_string()
                } else {
                    "()".to_string()
                };
                exports.push(ModuleExport {
                    name: name.to_string(),
                    kind: AcKind::Method,
                    detail,
                    ty: None,
                });
            }
            continue;
        }

        // `export const X = expr` / `export local x = expr`
        let exported_kind = if let Some(rest) = line.strip_prefix("export const ") {
            Some(("const", rest))
        } else if let Some(rest) = line.strip_prefix("export local ") {
            Some(("local", rest))
        } else {
            None
        };
        if let Some((tag, rest)) = exported_kind {
            let visible = locals.clone();
            let bound = bind_declaration(
                rest,
                false,
                &mut locals,
                &visible,
                Some(doc),
                Some(module_ref),
                visited,
                visits,
            );
            let lhs = rest.split('=').next().unwrap_or(rest);
            let name = lhs.split(':').next().unwrap_or("").trim();
            if !name.is_empty()
                && name.chars().next().is_some_and(is_ident_start)
                && name.chars().all(is_ident_char)
                && seen_exports.insert(name.to_string())
            {
                let ty = bound.map(|(_, t)| t);
                let detail = match &ty {
                    Some(t) => format!("{tag}: {}", t.format_detail()),
                    None => tag.to_string(),
                };
                exports.push(ModuleExport {
                    name: name.to_string(),
                    kind: AcKind::Property,
                    detail,
                    ty: ty.map(Box::new),
                });
            }
            continue;
        }

        // Track non-exported `local` / `const` inside the module so exported values referencing them infer types too.
        if let Some(rest) = line
            .strip_prefix("local ")
            .or_else(|| line.strip_prefix("const "))
        {
            if !rest.starts_with("function ") {
                let visible = locals.clone();
                bind_declaration(
                    rest,
                    false,
                    &mut locals,
                    &visible,
                    Some(doc),
                    Some(module_ref),
                    visited,
                    visits,
                );
            }
        }
    }

    visited.remove(&module_ref);
    exports
}

fn infer_expr_type(
    expr: &str,
    locals: &HashMap<String, InferredType>,
    doc: Option<&Document>,
    script_ref: Option<Ref>,
    visited: &mut HashSet<Ref>,
    visits: &mut usize,
) -> Option<InferredType> {
    let e = expr.trim().trim_end_matches(';').trim();
    if e.is_empty() {
        return None;
    }
    // `require(...)` -> resolve ModuleScript and parse its `export` values
    if let Some(inner) = e.strip_prefix("require(").and_then(|s| s.strip_suffix(')')) {
        if let Some(d) = doc {
            let inner = inner.trim();
            let chars: Vec<char> = inner.chars().collect();
            let chain = parse_receiver_chain(&chars, chars.len());
            let target_ref = match resolve_chain(&chain, locals, Some(d), script_ref) {
                Some(InferredType::Instance { r: Some(r), class }) if class == "ModuleScript" => Some(r),
                _ => script_ref.and_then(|sr| resolve_require_path(d, sr, inner)),
            };
            if let Some(mod_ref) = target_ref {
                let exports = parse_module_exports(d, mod_ref, visited, visits);
                return Some(InferredType::Module(exports));
            }
        }
        return None;
    }
    // `Instance.new("Part")`
    if let Some(rest) = e.strip_prefix("Instance.new(") {
        let arg = rest.split([',', ')']).next().unwrap_or("").trim();
        if (arg.starts_with('"') && arg.ends_with('"')) || (arg.starts_with('\'') && arg.ends_with('\'')) {
            if arg.len() >= 2 {
                let cls = arg[1..arg.len() - 1].to_string();
                return Some(InferredType::Instance { r: None, class: cls });
            }
        }
    }
    // String literal
    if (e.starts_with('"') && e.ends_with('"'))
        || (e.starts_with('\'') && e.ends_with('\''))
        || (e.starts_with('`') && e.ends_with('`'))
    {
        return Some(InferredType::Datatype("string".to_string()));
    }
    // Boolean literal
    if e == "true" || e == "false" {
        return Some(InferredType::Primitive("boolean".to_string()));
    }
    // Numeric literal
    if e.chars().next().is_some_and(|c| c.is_ascii_digit())
        || (e.starts_with('-') && e.chars().nth(1).is_some_and(|c| c.is_ascii_digit()))
    {
        return Some(InferredType::Primitive("number".to_string()));
    }
    // Datatype constructors: `Vector3.new(...)`, `Color3.fromRGB(...)`, etc.
    if let Some((head, _)) = e.split_once('.') {
        if stdlib_or_datatype_members(head.trim()).is_some() && head.trim() != "Instance" {
            return Some(InferredType::Datatype(head.trim().to_string()));
        }
    }
    // Dotted/colon chain: `game:GetService("Players")`, `game.Workspace.Baseplate`, `script.Parent`, `maybePart`
    let chars: Vec<char> = e.chars().collect();
    let chain = parse_receiver_chain(&chars, chars.len());
    if !chain.is_empty() {
        return resolve_chain(&chain, locals, doc, script_ref);
    }
    None
}

fn resolve_chain(
    chain: &[String],
    locals: &HashMap<String, InferredType>,
    doc: Option<&Document>,
    script_ref: Option<Ref>,
) -> Option<InferredType> {
    if chain.is_empty() {
        return None;
    }
    let first = chain[0].as_str();
    if let Some(cls) = first.strip_prefix("__INSTANCE_NEW__:") {
        return Some(InferredType::Instance { r: None, class: cls.to_string() });
    }
    if let Some(cls) = first.strip_prefix("__CLASS__:") {
        return Some(InferredType::Instance { r: None, class: cls.to_string() });
    }
    if first == "Enum" {
        return match chain.len() {
            1 => Some(InferredType::Enum(None)),
            2 => Some(InferredType::Enum(Some(chain[1].clone()))),
            _ => None,
        };
    }
    if chain.len() == 1 && stdlib_or_datatype_members(first).is_some() {
        return Some(InferredType::Datatype(first.to_string()));
    }

    let mut cur: InferredType = match first {
        "game" => InferredType::Instance {
            r: doc.map(|d| d.dom.root_ref()),
            class: "DataModel".to_string(),
        },
        "workspace" => {
            let ws_ref = doc.and_then(|d| d.find_child(d.dom.root_ref(), "Workspace"));
            InferredType::Instance { r: ws_ref, class: "Workspace".to_string() }
        }
        "script" => {
            let cls = doc
                .and_then(|d| script_ref.and_then(|r| d.dom.get_by_ref(r)))
                .map(|i| i.class.to_string())
                .unwrap_or_else(|| "Script".to_string());
            InferredType::Instance { r: script_ref, class: cls }
        }
        other => locals.get(other)?.clone(),
    };

    for seg in &chain[1..] {
        if let Some(cls) = seg.strip_prefix("__CLASS__:") {
            cur = InferredType::Instance { r: None, class: cls.to_string() };
            continue;
        }
        cur = cur.unwrap_optional();
        match cur {
            InferredType::Module(ref exports) => {
                if let Some(exp) = exports.iter().find(|e| e.name == seg.as_str()) {
                    if let Some(t) = &exp.ty {
                        cur = (**t).clone();
                        continue;
                    }
                }
                return None;
            }
            InferredType::Instance { r, class } => {
                if seg == "Parent" {
                    if let (Some(d), Some(inst_ref)) = (doc, r) {
                        if let Some(p_ref) = d.dom.get_by_ref(inst_ref).map(|i| i.parent()) {
                            let p_cls = if p_ref == d.dom.root_ref() {
                                "DataModel".to_string()
                            } else {
                                d.dom
                                    .get_by_ref(p_ref)
                                    .map(|i| i.class.to_string())
                                    .unwrap_or_else(|| "Instance".to_string())
                            };
                            cur = InferredType::Instance { r: Some(p_ref), class: p_cls };
                            continue;
                        }
                    }
                    cur = InferredType::Instance { r: None, class: "Instance".to_string() };
                    continue;
                }
                // Live child lookup in Document by Instance.Name first (matching Roblox Studio),
                // falling back to ClassName for services.
                if let (Some(d), Some(inst_ref)) = (doc, r) {
                    if let Some(child_ref) = find_child_by_name_or_class(d, inst_ref, seg) {
                        if let Some(child) = d.dom.get_by_ref(child_ref) {
                            cur = InferredType::Instance {
                                r: Some(child_ref),
                                class: child.class.to_string(),
                            };
                            continue;
                        }
                    }
                }
                // DataModel service lookup by class name (e.g. `game.ReplicatedStorage` or `game:GetService("Players")`)
                if class == "DataModel" {
                    if seg.eq_ignore_ascii_case("workspace") {
                        let ws_ref = doc.and_then(|d| d.find_child(d.dom.root_ref(), "Workspace"));
                        cur = InferredType::Instance { r: ws_ref, class: "Workspace".to_string() };
                        continue;
                    }
                    if seg == "ServerRegion" {
                        cur = InferredType::Datatype("string".to_string());
                        continue;
                    }
                    if let Some(api) = rustudio_core::api::get() {
                        if api.classes.get(seg.as_str()).is_some_and(|c| c.service) {
                            let svc_ref = doc.and_then(|d| d.find_child(d.dom.root_ref(), seg));
                            cur = InferredType::Instance { r: svc_ref, class: seg.clone() };
                            continue;
                        }
                    }
                }
                // Event property -> RBXScriptSignal (so `part.Touched:Connect` works!)
                if let Some(api) = rustudio_core::api::get() {
                    if class_has_event(api, &class, seg) {
                        cur = InferredType::Datatype("RBXScriptSignal".to_string());
                        continue;
                    }
                }
                // Common property -> datatype inference
                cur = match seg.as_str() {
                    "Position" | "Size" | "Orientation" | "Velocity" | "AssemblyLinearVelocity" | "AssemblyAngularVelocity" => {
                        InferredType::Datatype("Vector3".to_string())
                    }
                    "CFrame" | "WorldPivot" | "PivotOffset" => InferredType::Datatype("CFrame".to_string()),
                    "Color" | "BackgroundColor3" | "TextColor3" | "ImageColor3" | "Ambient" => {
                        InferredType::Datatype("Color3".to_string())
                    }
                    "ServerRegion" => InferredType::Datatype("string".to_string()),
                    "LocalPlayer" => InferredType::Instance { r: None, class: "Player".to_string() },
                    "Character" => InferredType::Instance { r: None, class: "Model".to_string() },
                    "CurrentCamera" => InferredType::Instance { r: None, class: "Camera".to_string() },
                    "Humanoid" => InferredType::Instance { r: None, class: "Humanoid".to_string() },
                    _ => return None,
                };
            }
            InferredType::Enum(None) => {
                cur = InferredType::Enum(Some(seg.clone()));
            }
            _ => return None,
        }
    }
    Some(cur)
}

fn class_has_event(api: &rustudio_core::api::Api, class: &str, member: &str) -> bool {
    let mut cur = Some(class);
    while let Some(c) = cur {
        let Some(desc) = api.classes.get(c) else { break };
        if let Some(m) = desc.members.get(member) {
            return m.kind == rustudio_core::api::Kind::Event;
        }
        cur = desc.superclass.as_deref();
    }
    false
}

/// Collects all script-accessible Properties, Methods, Events, and Callbacks
/// for `class` and its entire superclass chain from `api-dump.json` (falling
/// back to `rbx_reflection_database` if `api-dump.json` is unavailable).
fn collect_class_members(
    class: &str,
    sep: char,
    add: &mut dyn FnMut(&str, &str, AcKind, String),
) {
    if let Some(api) = rustudio_core::api::get() {
        let mut cur = Some(class);
        let mut visited = HashSet::new();
        while let Some(c) = cur {
            if !visited.insert(c) {
                break;
            }
            let Some(desc) = api.classes.get(c) else { break };
            for mname in &desc.order {
                let Some(m) = desc.members.get(mname) else { continue };
                if m.deprecated || m.hidden {
                    continue;
                }
                if m.security != "None" && m.security != "PluginSecurity" {
                    continue;
                }
                let kind = match m.kind {
                    rustudio_core::api::Kind::Property => AcKind::Property,
                    rustudio_core::api::Kind::Function => AcKind::Method,
                    rustudio_core::api::Kind::Event => AcKind::Event,
                    rustudio_core::api::Kind::Callback => AcKind::Property,
                };
                // On `:` prioritize methods; on `.` include properties, events, and callbacks
                if sep == ':' && kind != AcKind::Method {
                    continue;
                }
                if sep == '.' && kind == AcKind::Method {
                    continue;
                }
                let detail = if !m.category.is_empty() {
                    format!("{c} ({})", m.category)
                } else {
                    format!("{c} {}", m.kind.label())
                };
                add(mname, mname, kind, detail);
            }
            cur = desc.superclass.as_deref();
        }
        return;
    }

    // Fallback: bundled rbx_reflection_database (properties only, guaranteed present even without api-dump.json)
    let db = rustudio_core::doc::db();
    let mut cur = Some(class);
    while let Some(c) = cur {
        let Some(desc) = db.classes.get(c) else { break };
        if sep == '.' {
            for (pname, _) in &desc.properties {
                add(pname.as_ref(), pname.as_ref(), AcKind::Property, format!("{c} property"));
            }
        }
        cur = desc.superclass.as_deref();
    }
}

// ---------------------------------------------------------------------------
// Public Entry Point
// ---------------------------------------------------------------------------

pub fn build_completions(
    src: &str,
    cursor: usize,
    doc: Option<&Document>,
    script_ref: Option<Ref>,
    plugin_items: &[(String, String)],
    dynamic_idents: &[String],
) -> Option<(AcContext, Vec<AcItem>)> {
    let ctx = autocomplete_context(src, cursor)?;
    let prefix_lower = ctx.prefix.to_ascii_lowercase();
    let mut candidates: Vec<AcItem> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut add = |label: &str, insert: &str, kind: AcKind, detail: String| {
        if !prefix_lower.is_empty() && !label.to_ascii_lowercase().contains(&prefix_lower) {
            return;
        }
        if seen.insert(insert.to_string()) {
            candidates.push(AcItem {
                label: label.to_string(),
                insert: insert.to_string(),
                kind,
                detail,
            });
        }
    };

    for (label, insert) in plugin_items {
        add(label, insert, AcKind::Plugin, "plugin".to_string());
    }

    let locals = infer_locals(src, cursor, doc, script_ref);

    match &ctx.trigger {
        TriggerKind::Directive => {
            for (name, desc) in [
                ("strict", "Luau strict type checking"),
                ("nonstrict", "Luau nonstrict type checking"),
                ("nocheck", "Disable Luau type checking"),
                ("native", "Enable Luau native code generation"),
                ("nolint", "Suppress all or specific Luau lints"),
                ("nolint LocalUnused", "Suppress unused local variable warnings"),
                ("nolint LocalShadow", "Suppress shadowed local variable warnings"),
                ("nolint DeprecatedApi", "Suppress deprecated API warnings"),
                ("optimize 2", "Luau optimization level 2"),
            ] {
                add(name, name, AcKind::Keyword, desc.to_string());
            }
        }

        TriggerKind::Attribute => {
            for (name, desc) in [
                ("native", "Compile function with Luau native codegen"),
                ("deprecated", "Mark function as deprecated"),
                ("checked", "Enable runtime type checks on parameters"),
            ] {
                add(name, name, AcKind::Keyword, desc.to_string());
            }
        }

        TriggerKind::StringArg { func, receiver_chain } => {
            if matches!(func.as_str(), "GetService" | "FindService") {
                if let Some(api) = rustudio_core::api::get() {
                    for cname in &api.class_order {
                        if api.classes.get(cname).is_some_and(|c| c.service) {
                            add(cname, cname, AcKind::Service, "Service".to_string());
                        }
                    }
                }
                // Always ensure core services exist even if api-dump.json is absent
                for svc in [
                    "Workspace", "Players", "ReplicatedStorage", "ReplicatedFirst",
                    "ServerScriptService", "ServerStorage", "StarterGui", "StarterPack",
                    "StarterPlayer", "Lighting", "SoundService", "RunService",
                    "UserInputService", "TweenService", "HttpService", "DataStoreService",
                    "MarketplaceService", "CollectionService", "ContextActionService",
                    "Debris", "PathfindingService", "PhysicsService", "ProximityPromptService",
                    "TeleportService", "TextChatService", "GuiService", "Teams",
                ] {
                    add(svc, svc, AcKind::Service, "Service".to_string());
                }
            } else if func == "new" && receiver_chain.last().map(|s| s.as_str()) == Some("Instance") {
                if let Some(api) = rustudio_core::api::get() {
                    for cname in &api.class_order {
                        if api.classes.get(cname).is_some_and(|c| c.creatable) {
                            add(cname, cname, AcKind::Class, "Class".to_string());
                        }
                    }
                }
            } else if matches!(
                func.as_str(),
                "IsA" | "FindFirstChildOfClass" | "FindFirstChildWhichIsA" | "FindFirstAncestorOfClass"
            ) {
                if let Some(api) = rustudio_core::api::get() {
                    for cname in &api.class_order {
                        add(cname, cname, AcKind::Class, "Class".to_string());
                    }
                }
            } else if matches!(func.as_str(), "FindFirstChild" | "WaitForChild") {
                if let (Some(d), Some(InferredType::Instance { r: Some(inst_ref), .. })) =
                    (doc, resolve_chain(receiver_chain, &locals, doc, script_ref))
                {
                    if let Some(inst) = d.dom.get_by_ref(inst_ref) {
                        for &child_ref in inst.children() {
                            if let Some(child) = d.dom.get_by_ref(child_ref) {
                                add(&child.name, &child.name, AcKind::Child, child.class.to_string());
                            }
                        }
                    }
                }
            }
        }

        TriggerKind::Member { sep, chain } => {
            let resolved = resolve_chain(chain, &locals, doc, script_ref)
                .map(InferredType::unwrap_optional);
            match resolved {
                Some(InferredType::Module(exports)) => {
                    for exp in exports {
                        if *sep == ':' && exp.kind != AcKind::Method {
                            continue;
                        }
                        add(&exp.name, &exp.name, exp.kind, exp.detail);
                    }
                }
                Some(InferredType::Enum(None)) if *sep == '.' => {
                    if let Some(api) = rustudio_core::api::get() {
                        for ename in api.enums.keys() {
                            add(ename, ename, AcKind::Enum, "Enum".to_string());
                        }
                    } else {
                        for ename in rustudio_core::doc::db().enums.keys() {
                            add(ename.as_ref(), ename.as_ref(), AcKind::Enum, "Enum".to_string());
                        }
                    }
                }
                Some(InferredType::Enum(Some(enum_name))) if *sep == '.' => {
                    if let Some(api) = rustudio_core::api::get() {
                        if let Some(items) = api.enums.get(&enum_name) {
                            for (item_name, val) in items {
                                add(
                                    item_name,
                                    item_name,
                                    AcKind::Enum,
                                    format!("Enum.{enum_name}.{item_name} ({val})"),
                                );
                            }
                        }
                    } else if let Some(ed) = rustudio_core::doc::db().enums.get(enum_name.as_str()) {
                        for (item_name, val) in &ed.items {
                            add(
                                item_name.as_ref(),
                                item_name.as_ref(),
                                AcKind::Enum,
                                format!("Enum.{enum_name}.{item_name} ({val})"),
                            );
                        }
                    }
                }
                Some(InferredType::Datatype(dt)) => {
                    if let Some(members) = stdlib_or_datatype_members(&dt) {
                        for &(name, detail, kind) in members {
                            add(name, name, kind, detail.to_string());
                        }
                    }
                }
                Some(InferredType::Instance { r, class }) => {
                    // 1. Live children from Document (on `.`)
                    if *sep == '.' {
                        if let (Some(d), Some(inst_ref)) = (doc, r) {
                            if let Some(inst) = d.dom.get_by_ref(inst_ref) {
                                for &child_ref in inst.children() {
                                    if let Some(child) = d.dom.get_by_ref(child_ref) {
                                        if child.name.chars().next().is_some_and(is_ident_start)
                                            && child.name.chars().all(is_ident_char)
                                        {
                                            let kind = if class == "DataModel" {
                                                AcKind::Service
                                            } else {
                                                AcKind::Child
                                            };
                                            add(&child.name, &child.name, kind, child.class.to_string());
                                        }
                                    }
                                }
                            }
                        }
                        // For `game.`, always include core DataModel services & `workspace`/`ServerRegion` properties
                        if class == "DataModel" {
                            add("Workspace", "Workspace", AcKind::Service, "Workspace".to_string());
                            add("workspace", "workspace", AcKind::Property, "Workspace".to_string());
                            add("ServerRegion", "ServerRegion", AcKind::Property, "string".to_string());
                            for svc in [
                                "Players", "ReplicatedStorage", "ReplicatedFirst",
                                "ServerScriptService", "ServerStorage", "StarterGui",
                                "StarterPack", "StarterPlayer", "Lighting", "SoundService",
                                "Teams", "TextChatService", "RunService", "UserInputService",
                                "TweenService", "HttpService",
                            ] {
                                add(svc, svc, AcKind::Service, svc.to_string());
                            }
                        }
                    }
                    // 2. Full Roblox API members for this class + superclasses
                    collect_class_members(&class, *sep, &mut add);
                }
                None => {
                    // Unknown receiver: fall back to Instance base members + common datatypes
                    collect_class_members("Instance", *sep, &mut add);
                    if *sep == ':' {
                        for &(name, detail, kind) in stdlib_or_datatype_members("RBXScriptSignal").unwrap_or(&[]) {
                            add(name, name, kind, detail.to_string());
                        }
                    }
                }
                _ => {}
            }
        }

        TriggerKind::Identifier => {
            for &kw in LUAU_KEYWORDS {
                let detail = match kw {
                    "const" => "keyword (immutable local)",
                    "export" => "keyword (module export)",
                    _ => "keyword",
                };
                add(kw, kw, AcKind::Keyword, detail.to_string());
            }
            for &(label, insert, detail) in LUAU_SNIPPETS {
                add(label, insert, AcKind::Keyword, detail.to_string());
            }
            for &(name, detail, kind) in LUAU_GLOBALS {
                add(name, name, kind, detail.to_string());
            }
            for (ident, ty) in &locals {
                if ident == &ctx.prefix {
                    continue;
                }
                add(ident, ident, AcKind::Local, ty.format_detail());
            }
            for ident in dynamic_idents {
                if ident == &ctx.prefix {
                    continue;
                }
                let detail = locals
                    .get(ident)
                    .map(InferredType::format_detail)
                    .unwrap_or_else(|| "local".to_string());
                add(ident, ident, AcKind::Local, detail);
            }
        }
    }

    if candidates.is_empty() {
        return None;
    }
    if candidates.len() == 1 && candidates[0].insert == ctx.prefix {
        return None;
    }

    // Rank like Roblox Studio: exact prefix (case-sensitive) > case-insensitive prefix > substring,
    // then Children/Services/Locals > Properties/Methods/Events > Keywords/Globals.
    candidates.sort_by(|a, b| {
        let score = |item: &AcItem| -> (u8, u8, usize) {
            let match_tier = if ctx.prefix.is_empty() {
                0
            } else if item.label.starts_with(&ctx.prefix) {
                0
            } else if item.label.to_ascii_lowercase().starts_with(&prefix_lower) {
                1
            } else {
                2
            };
            let kind_tier = match item.kind {
                AcKind::Plugin => 0,
                AcKind::Child | AcKind::Service => 1,
                AcKind::Local => 1,
                AcKind::Property | AcKind::Method | AcKind::Event => 2,
                AcKind::Enum | AcKind::Class => 3,
                AcKind::Keyword => 4,
                AcKind::Stdlib => 5,
                AcKind::Global => 6,
            };
            (match_tier, kind_tier, item.label.len())
        };
        score(a).cmp(&score(b)).then_with(|| a.label.cmp(&b.label))
    });

    candidates.truncate(32);
    Some((ctx, candidates))
}

// =========================================================================
// Static Diagnostics (analyze_script) & Go-to-Definition (Pod 7)
// =========================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptDiagSeverity {
    Error,
    Warning,
}

#[derive(Debug, Clone)]
pub struct ScriptDiagnostic {
    pub line: usize,
    pub code: &'static str,
    pub severity: ScriptDiagSeverity,
    pub message: String,
}

#[derive(Debug, Clone)]
pub enum GoToTarget {
    Line(usize),
    Script(Ref),
}

/// Returns the Luau identifier under `char_idx` (0-based character offset) along with its `(start, end)` char range.
pub fn ident_at_char(src: &str, char_idx: usize) -> Option<(String, usize, usize)> {
    let chars: Vec<char> = src.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let idx = char_idx.min(chars.len().saturating_sub(1));
    let is_id = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let pivot = if is_id(chars[idx]) {
        idx
    } else if idx > 0 && is_id(chars[idx - 1]) {
        idx - 1
    } else {
        return None;
    };
    let mut start = pivot;
    while start > 0 && is_id(chars[start - 1]) {
        start -= 1;
    }
    let mut end = pivot + 1;
    while end < chars.len() && is_id(chars[end]) {
        end += 1;
    }
    let word: String = chars[start..end].iter().collect();
    if word.is_empty() || word.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((word, start, end))
}

/// Resolves Go-to-Definition (`F12`) for the identifier under `char_idx`:
/// 1. If the identifier is a local assigned from `require(...)` and `doc` + `script_ref` are provided, jumps to that `ModuleScript`.
/// 2. Otherwise jumps to the 1-based line where the local variable or function is declared.
pub fn go_to_definition(
    src: &str,
    char_idx: usize,
    doc: Option<&Document>,
    script_ref: Option<Ref>,
) -> Option<GoToTarget> {
    let (ident, _, _) = ident_at_char(src, char_idx)?;
    // 1. Check `local <ident> = require(<path>)`
    if let (Some(doc), Some(sr)) = (doc, script_ref) {
        for line in src.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed
                .strip_prefix("export local ")
                .or_else(|| trimmed.strip_prefix("export const "))
                .or_else(|| trimmed.strip_prefix("local "))
                .or_else(|| trimmed.strip_prefix("const "))
            {
                let rest = rest.trim_start();
                if let Some(after_name) = rest.strip_prefix(&ident) {
                    let after_name = after_name.trim_start();
                    if let Some(rhs) = after_name.strip_prefix('=') {
                        let rhs = rhs.trim();
                        if let Some(inner) = rhs.strip_prefix("require(").and_then(|s| s.strip_suffix(')')) {
                            if let Some(target_ref) = resolve_require_path(doc, sr, inner.trim()) {
                                return Some(GoToTarget::Script(target_ref));
                            }
                        }
                    }
                }
            }
        }
    }
    // 2. Search local variable / function declarations in current script
    for (idx, line) in src.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("--") {
            continue;
        }
        let matches_decl = |prefix: &str| -> bool {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                let name: String = rest
                    .trim_start()
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                name == ident
            } else {
                false
            }
        };
        if matches_decl("export function ")
            || matches_decl("local function ")
            || matches_decl("function ")
            || matches_decl("export local ")
            || matches_decl("export const ")
            || matches_decl("local ")
            || matches_decl("const ")
        {
            return Some(GoToTarget::Line(idx + 1));
        }
        // Also match `function Module:ident(` or `function Module.ident(`
        if let Some(rest) = trimmed.strip_prefix("function ") {
            let header = rest.split('(').next().unwrap_or("").trim();
            if header.ends_with(&format!(".{ident}")) || header.ends_with(&format!(":{ident}")) {
                return Some(GoToTarget::Line(idx + 1));
            }
        }
    }
    None
}

fn resolve_require_path(doc: &Document, script_ref: Ref, expr: &str) -> Option<Ref> {
    let clean = expr.replace(" ", "");
    let mut parts = clean.split('.');
    let first = parts.next()?;
    let mut cur = match first {
        "script" => script_ref,
        "game" => doc.dom.root_ref(),
        _ => return None,
    };
    for seg in parts {
        if seg == "Parent" {
            cur = doc.dom.get_by_ref(cur)?.parent();
        } else if let Some(inner) = seg
            .strip_prefix(r#"WaitForChild(""#)
            .and_then(|s| s.strip_suffix(r#"")"#))
            .or_else(|| seg.strip_prefix(r#"FindFirstChild(""#).and_then(|s| s.strip_suffix(r#"")"#)))
            .or_else(|| seg.strip_prefix(r#"GetService(""#).and_then(|s| s.strip_suffix(r#"")"#)))
        {
            cur = find_child_by_name_or_class(doc, cur, inner)?;
        } else {
            // Handle `Parent:WaitForChild("Foo")` chained with colon
            if let Some((head, tail)) = seg.split_once(':') {
                if head == "Parent" {
                    cur = doc.dom.get_by_ref(cur)?.parent();
                } else if !head.is_empty() {
                    cur = find_child_by_name_or_class(doc, cur, head)?;
                }
                if let Some(arg) = tail
                    .split_once('(')
                    .and_then(|(_, a)| a.strip_suffix(')'))
                    .map(|a| a.trim_matches(['"', '\'']))
                {
                    cur = find_child_by_name_or_class(doc, cur, arg)?;
                }
            } else {
                cur = find_child_by_name_or_class(doc, cur, seg)?;
            }
        }
    }
    if doc.class_of(cur).as_deref() == Some("ModuleScript") {
        Some(cur)
    } else {
        None
    }
}

/// Static Luau analyzer for Script Analysis panel and inline Script Editor diagnostics:
/// - `E001`: Luau syntax error (exact compiler check)
/// - `W001`: Deprecated globals (`wait`, `spawn`, `delay`, `ypcall`, `LoadLibrary`)
/// - `W002`: Deprecated API members (`:remove()`, `:children()`, `:findFirstChild()`, `.className`)
/// - `W003`: Shadowed local variable in the same script
/// - `W004`: Unused local variable (non-`_` prefixed)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LuauTypeMode {
    Nonstrict,
    Strict,
    Nocheck,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnalysisOptions {
    pub default_mode: LuauTypeMode,
    pub enable_type_checking: bool,
    pub enable_unused_local_lint: bool,
    pub enable_deprecated_api_lint: bool,
    pub enable_local_shadow_lint: bool,
}

impl Default for AnalysisOptions {
    fn default() -> Self {
        Self {
            default_mode: LuauTypeMode::Nonstrict,
            enable_type_checking: true,
            enable_unused_local_lint: true,
            enable_deprecated_api_lint: true,
            enable_local_shadow_lint: true,
        }
    }
}

struct FileDirectives {
    mode: Option<LuauTypeMode>,
    native: bool,
    nolint_all: bool,
    suppressed_lints: HashSet<String>,
}

fn parse_file_directives(src: &str) -> FileDirectives {
    let mut dirs = FileDirectives {
        mode: None,
        native: false,
        nolint_all: false,
        suppressed_lints: HashSet::new(),
    };
    for raw_line in src.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("--!") {
            let rest = rest.trim();
            let mut parts = rest.split_whitespace();
            let Some(head) = parts.next() else { continue };
            match head {
                "strict" => dirs.mode = Some(LuauTypeMode::Strict),
                "nonstrict" => dirs.mode = Some(LuauTypeMode::Nonstrict),
                "nocheck" => dirs.mode = Some(LuauTypeMode::Nocheck),
                "native" => dirs.native = true,
                "nolint" => {
                    if let Some(lint) = parts.next() {
                        dirs.suppressed_lints.insert(lint.to_ascii_lowercase());
                    } else {
                        dirs.nolint_all = true;
                    }
                }
                _ => {}
            }
            continue;
        }
        if trimmed.starts_with("--") {
            continue;
        }
        break;
    }
    dirs
}

fn strip_inline_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
        } else if b == b'"' || b == b'\'' || b == b'`' {
            in_quote = Some(b);
        } else if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn normalize_luau_type(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let (base, opt) = if let Some(stripped) = t.strip_suffix('?') {
        (stripped.trim(), true)
    } else {
        (t, false)
    };
    let canonical = match base {
        "number" | "string" | "boolean" | "nil" | "table" | "Vector3" | "CFrame" | "Color3"
        | "UDim2" | "Instance" | "any" => base,
        _ if base.starts_with('{') && base.ends_with('}') => "table",
        _ => return None,
    };
    if opt && canonical != "any" && canonical != "nil" {
        Some(format!("{canonical}?"))
    } else {
        Some(canonical.to_string())
    }
}

fn is_type_compatible(expected: &str, actual: &str) -> bool {
    if expected == "any" || actual == "any" || expected == actual {
        return true;
    }
    if let Some(inner) = expected.strip_suffix('?') {
        return actual == "nil" || actual == inner;
    }
    if let Some(inner) = actual.strip_suffix('?') {
        return inner == expected;
    }
    false
}

fn infer_static_expr_type(
    expr: &str,
    var_types: &HashMap<String, String>,
    fn_returns: &HashMap<String, String>,
) -> Option<String> {
    let e = expr.trim().trim_end_matches(';').trim();
    if e.is_empty() {
        return None;
    }
    if e == "nil" {
        return Some("nil".to_string());
    }
    if e == "true" || e == "false" {
        return Some("boolean".to_string());
    }
    if (e.starts_with('"') && e.ends_with('"') && e.len() >= 2)
        || (e.starts_with('\'') && e.ends_with('\'') && e.len() >= 2)
        || (e.starts_with('`') && e.ends_with('`') && e.len() >= 2)
    {
        return Some("string".to_string());
    }
    if e.starts_with('{') && e.ends_with('}') {
        return Some("table".to_string());
    }
    let num_candidate = e.strip_prefix('-').map(str::trim).unwrap_or(e);
    if !num_candidate.is_empty()
        && (num_candidate.parse::<f64>().is_ok()
            || num_candidate.starts_with("0x")
            || num_candidate.starts_with("0X")
            || num_candidate.starts_with("0b")
            || num_candidate.starts_with("0B"))
    {
        return Some("number".to_string());
    }
    if e.starts_with("Vector3.new(") || e == "Vector3.zero" || e == "Vector3.one" {
        return Some("Vector3".to_string());
    }
    if e.starts_with("CFrame.new(")
        || e.starts_with("CFrame.Angles(")
        || e.starts_with("CFrame.lookAt(")
        || e == "CFrame.identity"
    {
        return Some("CFrame".to_string());
    }
    if e.starts_with("Color3.new(")
        || e.starts_with("Color3.fromRGB(")
        || e.starts_with("Color3.fromHSV(")
        || e.starts_with("Color3.fromHex(")
    {
        return Some("Color3".to_string());
    }
    if e.starts_with("UDim2.new(")
        || e.starts_with("UDim2.fromScale(")
        || e.starts_with("UDim2.fromOffset(")
    {
        return Some("UDim2".to_string());
    }
    if e.starts_with("Instance.new(") {
        return Some("Instance".to_string());
    }
    if e.chars().all(is_ident_char) && e.chars().next().is_some_and(is_ident_start) {
        return var_types.get(e).cloned();
    }
    if let Some(open) = e.find('(') {
        if e.ends_with(')') {
            let callee = e[..open].trim();
            if callee.chars().all(is_ident_char) {
                if let Some(ret) = fn_returns.get(callee) {
                    return Some(ret.clone());
                }
            }
        }
    }
    None
}

fn split_top_level_args(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut in_quote: Option<u8> = None;
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' | b'`' => in_quote = Some(b),
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                b',' if depth == 0 => {
                    out.push(s[start..i].trim());
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

pub fn analyze_script(src: &str, path: &str, include_warnings: bool) -> Vec<ScriptDiagnostic> {
    let opts = AnalysisOptions {
        default_mode: LuauTypeMode::Nonstrict,
        enable_type_checking: include_warnings,
        enable_unused_local_lint: include_warnings,
        enable_deprecated_api_lint: include_warnings,
        enable_local_shadow_lint: include_warnings,
    };
    analyze_script_with_options(src, path, opts)
}

pub fn analyze_script_with_options(
    src: &str,
    path: &str,
    opts: AnalysisOptions,
) -> Vec<ScriptDiagnostic> {
    let mut out = Vec::new();
    if let Some((line, msg)) = rustudio_engine::runtime::check_syntax(src, path) {
        out.push(ScriptDiagnostic {
            line: line.max(1),
            code: "E001",
            severity: ScriptDiagSeverity::Error,
            message: msg,
        });
        return out;
    }

    let dirs = parse_file_directives(src);
    let _is_native = dirs.native;
    let effective_mode = dirs.mode.unwrap_or(opts.default_mode);
    let lint_allowed = |name: &str| -> bool {
        !dirs.nolint_all && !dirs.suppressed_lints.contains(&name.to_ascii_lowercase())
    };
    let check_deprecated = opts.enable_deprecated_api_lint && lint_allowed("DeprecatedApi");
    let check_shadow = opts.enable_local_shadow_lint && lint_allowed("LocalShadow");
    let check_unused = opts.enable_unused_local_lint && lint_allowed("LocalUnused");
    let check_types = opts.enable_type_checking && effective_mode != LuauTypeMode::Nocheck;
    let type_severity = match effective_mode {
        LuauTypeMode::Strict => ScriptDiagSeverity::Error,
        LuauTypeMode::Nonstrict | LuauTypeMode::Nocheck => ScriptDiagSeverity::Warning,
    };

    let mut declared_locals: Vec<(String, usize)> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut deprecated_funcs: HashSet<String> = HashSet::new();
    let mut var_types: HashMap<String, String> = HashMap::new();
    let mut fn_params: HashMap<String, Vec<(String, Option<String>)>> = HashMap::new();
    let mut fn_returns: HashMap<String, String> = HashMap::new();
    let mut pending_deprecated = false;
    let mut current_fn_ret: Option<String> = None;
    let mut fn_block_depth: i32 = 0;

    for (idx, raw_line) in src.lines().enumerate() {
        let line_no = idx + 1;
        let code = strip_inline_comment(raw_line);
        let trimmed = code.trim();
        if trimmed.is_empty() {
            continue;
        }

        if trimmed.starts_with('@') {
            let attr_word: String = trimmed[1..]
                .chars()
                .take_while(|c| is_ident_char(*c))
                .collect();
            if attr_word == "deprecated" {
                pending_deprecated = true;
            }
            continue;
        }

        if check_deprecated {
            for (legacy, modern) in [
                ("wait(", "task.wait("),
                ("spawn(", "task.spawn("),
                ("delay(", "task.delay("),
                ("ypcall(", "pcall("),
                ("LoadLibrary(", "require("),
            ] {
                if let Some(pos) = trimmed.find(legacy) {
                    let prev = pos.checked_sub(1).and_then(|p| trimmed.as_bytes().get(p)).copied();
                    let boundary = prev.is_none_or(|b| !b.is_ascii_alphanumeric() && b != b'_' && b != b'.' && b != b':');
                    if boundary {
                        out.push(ScriptDiagnostic {
                            line: line_no,
                            code: "W001",
                            severity: ScriptDiagSeverity::Warning,
                            message: format!("DeprecatedApi: `{legacy})` is deprecated — use `{modern})`"),
                        });
                        break;
                    }
                }
            }

            for (legacy, modern) in [
                (":remove(", ":Destroy("),
                (":Remove(", ":Destroy("),
                (":children(", ":GetChildren("),
                (":findFirstChild(", ":FindFirstChild("),
                (".className", ".ClassName"),
                (":connect(", ":Connect("),
            ] {
                if trimmed.contains(legacy) {
                    out.push(ScriptDiagnostic {
                        line: line_no,
                        code: "W002",
                        severity: ScriptDiagSeverity::Warning,
                        message: format!("DeprecatedApi: `{legacy}` is deprecated — use `{modern}`"),
                    });
                    break;
                }
            }
        }

        let fn_decl_rest = trimmed
            .strip_prefix("export function ")
            .or_else(|| trimmed.strip_prefix("local function "))
            .or_else(|| trimmed.strip_prefix("function "));

        if let Some(rest) = fn_decl_rest {
            let name_end = rest.find('(').unwrap_or(rest.len());
            let fn_name = rest[..name_end].trim().to_string();
            if pending_deprecated && !fn_name.is_empty() {
                deprecated_funcs.insert(fn_name.clone());
            }
            pending_deprecated = false;

            if let (Some(open), Some(close)) = (rest.find('('), rest.rfind(')')) {
                if close > open {
                    let params_str = &rest[open + 1..close];
                    let mut parsed_params = Vec::new();
                    for p in split_top_level_args(params_str) {
                        if let Some((pname, pty)) = p.split_once(':') {
                            let pn = pname.trim().to_string();
                            let norm = normalize_luau_type(pty);
                            if let Some(ref nt) = norm {
                                var_types.insert(pn.clone(), nt.clone());
                            }
                            parsed_params.push((pn, norm));
                        } else if !p.is_empty() {
                            parsed_params.push((p.trim().to_string(), None));
                        }
                    }
                    if !fn_name.is_empty() {
                        fn_params.insert(fn_name.clone(), parsed_params);
                    }
                    let after_close = rest[close + 1..].trim();
                    if let Some(ret_raw) = after_close.strip_prefix(':') {
                        let ret_token = ret_raw.split_whitespace().next().unwrap_or("");
                        if let Some(norm_ret) = normalize_luau_type(ret_token) {
                            if !fn_name.is_empty() {
                                fn_returns.insert(fn_name.clone(), norm_ret.clone());
                            }
                            current_fn_ret = Some(norm_ret);
                            fn_block_depth = 1;
                        }
                    }
                }
            }
            if trimmed.ends_with(" end") || trimmed == "end" {
                current_fn_ret = None;
                fn_block_depth = 0;
            }
            continue;
        }
        pending_deprecated = false;

        if current_fn_ret.is_some() {
            if trimmed.starts_with("if ")
                || trimmed.starts_with("for ")
                || trimmed.starts_with("while ")
                || trimmed.starts_with("do")
                || trimmed.contains(" function(")
            {
                if !trimmed.ends_with(" end") {
                    fn_block_depth += 1;
                }
            }
            if check_types {
                if let Some(ret_expr) = trimmed.strip_prefix("return ") {
                    if let Some(ref expected_ret) = current_fn_ret {
                        if let Some(actual_ret) = infer_static_expr_type(ret_expr, &var_types, &fn_returns) {
                            if !is_type_compatible(expected_ret, &actual_ret) {
                                out.push(ScriptDiagnostic {
                                    line: line_no,
                                    code: "T003",
                                    severity: type_severity,
                                    message: format!(
                                        "Type mismatch in return: expected `{expected_ret}`, got `{actual_ret}`"
                                    ),
                                });
                            }
                        }
                    }
                }
            }
            if trimmed == "end" || trimmed.starts_with("end ") || trimmed.starts_with("end)") {
                fn_block_depth -= 1;
                if fn_block_depth <= 0 {
                    current_fn_ret = None;
                    fn_block_depth = 0;
                }
            }
        }

        if check_deprecated && !deprecated_funcs.is_empty() {
            for dep_name in &deprecated_funcs {
                let call_pat = format!("{dep_name}(");
                if let Some(pos) = trimmed.find(&call_pat) {
                    let prev = pos.checked_sub(1).and_then(|p| trimmed.as_bytes().get(p)).copied();
                    let boundary = prev.is_none_or(|b| !b.is_ascii_alphanumeric() && b != b'_');
                    if boundary {
                        out.push(ScriptDiagnostic {
                            line: line_no,
                            code: "W001",
                            severity: ScriptDiagSeverity::Warning,
                            message: format!("DeprecatedApi: `{dep_name}` is marked @deprecated"),
                        });
                    }
                }
            }
        }

        if let Some(rest) = trimmed
            .strip_prefix("local ")
            .or_else(|| trimmed.strip_prefix("const "))
        {
            let rest = rest.trim_start();
            if !rest.starts_with("function ") {
                let name: String = rest
                    .chars()
                    .take_while(|c| is_ident_char(*c))
                    .collect();
                if !name.is_empty() && !name.starts_with('_') {
                    if seen_names.contains(&name) {
                        if check_shadow {
                            out.push(ScriptDiagnostic {
                                line: line_no,
                                code: "W003",
                                severity: ScriptDiagSeverity::Warning,
                                message: format!("LocalShadow: local `{name}` shadows an earlier declaration"),
                            });
                        }
                    } else {
                        seen_names.insert(name.clone());
                        declared_locals.push((name.clone(), line_no));
                    }
                }
                if check_types && !name.is_empty() {
                    let after_name = rest[name.len()..].trim_start();
                    if let Some(after_colon) = after_name.strip_prefix(':') {
                        let (ty_part, rhs_opt) = match after_colon.split_once('=') {
                            Some((t, r)) => (t.trim(), Some(r.trim())),
                            None => (after_colon.trim(), None),
                        };
                        if let Some(expected) = normalize_luau_type(ty_part) {
                            var_types.insert(name.clone(), expected.clone());
                            if let Some(rhs) = rhs_opt {
                                if let Some(actual) = infer_static_expr_type(rhs, &var_types, &fn_returns) {
                                    if !is_type_compatible(&expected, &actual) {
                                        out.push(ScriptDiagnostic {
                                            line: line_no,
                                            code: "T001",
                                            severity: type_severity,
                                            message: format!(
                                                "Type mismatch for `{name}`: expected `{expected}`, got `{actual}`"
                                            ),
                                        });
                                    }
                                }
                            }
                        }
                    } else if let Some(rhs) = after_name.strip_prefix('=') {
                        if let Some(inferred) = infer_static_expr_type(rhs, &var_types, &fn_returns) {
                            var_types.entry(name).or_insert(inferred);
                        }
                    }
                }
            }
        } else if check_types {
            if let Some((lhs_raw, rhs_raw)) = trimmed.split_once('=') {
                if !rhs_raw.starts_with('=') && !lhs_raw.ends_with(['~', '<', '>', '!']) {
                    let lhs = lhs_raw.trim();
                    if lhs.chars().all(is_ident_char) && lhs.chars().next().is_some_and(is_ident_start) {
                        if let Some(expected) = var_types.get(lhs).cloned() {
                            if let Some(actual) = infer_static_expr_type(rhs_raw, &var_types, &fn_returns) {
                                if !is_type_compatible(&expected, &actual) {
                                    out.push(ScriptDiagnostic {
                                        line: line_no,
                                        code: "T002",
                                        severity: type_severity,
                                        message: format!(
                                            "Type mismatch assigning `{lhs}`: expected `{expected}`, got `{actual}`"
                                        ),
                                    });
                                }
                            }
                        }
                    }
                }
            }
            for (callee, params) in &fn_params {
                let pat = format!("{callee}(");
                if let Some(pos) = trimmed.find(&pat) {
                    let prev = pos.checked_sub(1).and_then(|p| trimmed.as_bytes().get(p)).copied();
                    let boundary = prev.is_none_or(|b| !b.is_ascii_alphanumeric() && b != b'_' && b != b'.' && b != b':');
                    if boundary {
                        let args_start = pos + pat.len();
                        if let Some(rel_end) = trimmed[args_start..].rfind(')') {
                            let args = split_top_level_args(&trimmed[args_start..args_start + rel_end]);
                            for (arg_idx, (param_name, expected_opt)) in params.iter().enumerate() {
                                if let (Some(expected), Some(arg_expr)) = (expected_opt, args.get(arg_idx)) {
                                    if let Some(actual) = infer_static_expr_type(arg_expr, &var_types, &fn_returns) {
                                        if !is_type_compatible(expected, &actual) {
                                            out.push(ScriptDiagnostic {
                                                line: line_no,
                                                code: "T004",
                                                severity: type_severity,
                                                message: format!(
                                                    "Type mismatch for parameter `{param_name}` of `{callee}`: expected `{expected}`, got `{actual}`"
                                                ),
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if check_unused {
        for (name, decl_line) in declared_locals {
            if count_ident_occurrences(src, &name) <= 1 {
                out.push(ScriptDiagnostic {
                    line: decl_line,
                    code: "W004",
                    severity: ScriptDiagSeverity::Warning,
                    message: format!("LocalUnused: unused local variable `{name}`"),
                });
            }
        }
    }

    out.sort_by_key(|d| (d.severity != ScriptDiagSeverity::Error, d.line));
    out
}

fn count_ident_occurrences(src: &str, ident: &str) -> usize {
    let bytes = src.as_bytes();
    let needle = ident.as_bytes();
    if needle.is_empty() || bytes.len() < needle.len() {
        return 0;
    }
    let is_id = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut count = 0usize;
    let mut i = 0usize;
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let before_ok = i == 0 || !is_id(bytes[i - 1]);
            let after_ok = i + needle.len() == bytes.len() || !is_id(bytes[i + needle.len()]);
            if before_ok && after_ok {
                count += 1;
                if count >= 2 {
                    return count;
                }
            }
            i += needle.len();
        } else {
            i += 1;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_dot_work_completes_workspace() {
        let (ctx, items) = build_completions("game.Work", 9, None, None, &[], &[]).unwrap();
        assert_eq!(ctx.replace_start, 5);
        assert!(items.iter().any(|i| i.label == "Workspace"));
        assert!(items.iter().any(|i| i.label == "workspace"));
    }

    #[test]
    fn getservice_string_completion() {
        let src = r#"local rs = game:GetService("Repli"#;
        let (ctx, items) = build_completions(src, src.len(), None, None, &[], &[]).unwrap();
        assert_eq!(ctx.prefix, "Repli");
        assert!(items.iter().any(|i| i.label == "ReplicatedStorage"));
    }

    #[test]
    fn inferred_local_vector3_and_signal() {
        let src = "local v = Vector3.new(1, 2, 3)\nv.Mag";
        let (_, items) = build_completions(src, src.len(), None, None, &[], &[]).unwrap();
        assert!(items.iter().any(|i| i.label == "Magnitude"));
    }

    #[test]
    fn if_local_if_const_while_local_inference_and_optional_unwrap() {
        // `if local` unwraps `Color3?` -> `Color3` inside body
        let src_prefix = "local maybeColor: Color3? = nil\nif local col = maybeColor then\n    co";
        let (_, items) = build_completions(src_prefix, src_prefix.len(), None, None, &[], &[]).unwrap();
        let col_item = items.iter().find(|i| i.label == "col").expect("col should be in scope");
        assert_eq!(col_item.detail, "Color3", "expected unwrapped Color3, got {}", col_item.detail);

        // `if local` member completion on unwrapped `Color3?`
        let src_mem = "local maybeColor: Color3? = nil\nif local col = maybeColor then\n    col:Get";
        let (_, items) = build_completions(src_mem, src_mem.len(), None, None, &[], &[]).unwrap();
        assert!(items.iter().any(|i| i.label == "GetLuminance"));

        // `if const` with `Vector3?`
        let src_const = "if const pos: Vector3? = getPos() then\n    pos.Mag";
        let (_, items) = build_completions(src_const, src_const.len(), None, None, &[], &[]).unwrap();
        assert!(items.iter().any(|i| i.label == "Magnitude"));

        // `while local` with `BasePart?`
        let src_while = "while local part: BasePart? = nextPart() do\n    part.Trans";
        let (_, items) = build_completions(src_while, src_while.len(), None, None, &[], &[]).unwrap();
        assert!(items.iter().any(|i| i.label == "Transparency"));

        // `const` and `export` keywords + snippets
        let (_, kw_items) = build_completions("con", 3, None, None, &[], &[]).unwrap();
        assert!(kw_items.iter().any(|i| i.label == "const" && i.kind == AcKind::Keyword));
        let (_, exp_items) = build_completions("exp", 3, None, None, &[], &[]).unwrap();
        assert!(exp_items.iter().any(|i| i.label == "export" && i.kind == AcKind::Keyword));
        assert!(exp_items.iter().any(|i| i.label == "export function" && i.kind == AcKind::Keyword));
    }

    #[test]
    fn export_module_completions_and_cyclic_require_guard() {
        use rbx_dom_weak::{InstanceBuilder, types::Variant};

        let mut doc = Document::new_place();
        let rs_ref = doc
            .find_child(doc.dom.root_ref(), "ReplicatedStorage")
            .expect("ReplicatedStorage should exist");

        let mod_a_src = r#"
local ModB = require(script.Parent.ModB)
export const MAX_PLAYERS = 32
export local accentColor = Color3.fromRGB(0, 170, 255)
export function greet(name: string): string
    return "hi " .. name
end
"#;
        let mod_b_src = r#"
local ModA = require(script.Parent.ModA)
export const VERSION = "2.0"
export function ping()
    return true
end
"#;
        let caller_src = "local M = require(script.Parent.ModA)
M.";

        let mod_a_ref = doc.dom.insert(
            rs_ref,
            InstanceBuilder::new("ModuleScript")
                .with_name("ModA")
                .with_property("Source", Variant::String(mod_a_src.to_string())),
        );
        let _mod_b_ref = doc.dom.insert(
            rs_ref,
            InstanceBuilder::new("ModuleScript")
                .with_name("ModB")
                .with_property("Source", Variant::String(mod_b_src.to_string())),
        );
        let caller_ref = doc.dom.insert(
            rs_ref,
            InstanceBuilder::new("Script")
                .with_name("Main")
                .with_property("Source", Variant::String(caller_src.to_string())),
        );

        // Caller requiring ModA (which cyclically requires ModB -> ModA) must terminate and list all exports.
        let (_, items) = build_completions(
            caller_src,
            caller_src.len(),
            Some(&doc),
            Some(caller_ref),
            &[],
            &[],
        )
        .expect("M. should produce module export completions");
        assert!(items.iter().any(|i| i.label == "MAX_PLAYERS" && i.kind == AcKind::Property));
        assert!(items.iter().any(|i| i.label == "accentColor" && i.kind == AcKind::Property));
        assert!(items.iter().any(|i| i.label == "greet" && i.kind == AcKind::Method));

        // Chaining through exported Color3 value: `M.accentColor:Get`
        let chain_src = "local M = require(script.Parent.ModA)
M.accentColor:Get";
        let (_, chain_items) = build_completions(
            chain_src,
            chain_src.len(),
            Some(&doc),
            Some(caller_ref),
            &[],
            &[],
        )
        .expect("M.accentColor:Get should complete Color3 methods");
        assert!(chain_items.iter().any(|i| i.label == "GetContrastingColor"));

        // Direct self-cycle inside ModA (`local Self = require(script)`) must terminate cleanly.
        let self_cycle_src = "local Self = require(script)
local B = require(script.Parent.ModB)
B.";
        let (_, b_items) = build_completions(
            self_cycle_src,
            self_cycle_src.len(),
            Some(&doc),
            Some(mod_a_ref),
            &[],
            &[],
        )
        .expect("B. should complete ModB exports even with cyclic require back to ModA");
        assert!(b_items.iter().any(|i| i.label == "VERSION"));
        assert!(b_items.iter().any(|i| i.label == "ping"));
    }

    #[test]
    fn color3_nov_2026_methods_and_datamodel_server_region() {
        let (_, items) = build_completions("Color3:Get", 10, None, None, &[], &[]).unwrap();
        assert!(items.iter().any(|i| i.label == "GetLuminance" && i.kind == AcKind::Method));
        assert!(items.iter().any(|i| i.label == "GetContrastRatio" && i.kind == AcKind::Method));
        assert!(items.iter().any(|i| i.label == "GetContrastingColor" && i.kind == AcKind::Method));

        let (_, dm_items) = build_completions("game.Server", 11, None, None, &[], &[]).unwrap();
        assert!(dm_items.iter().any(|i| i.label == "ServerRegion" && i.kind == AcKind::Property && i.detail == "string"));
    }
}
