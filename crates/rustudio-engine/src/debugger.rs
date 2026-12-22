//! Native Luau live debugger built directly on `mlua::ffi` (`lua_Callbacks::debugbreak`,
//! `lua_Callbacks::debugstep`, `lua_breakpoint`, `lua_singlestep`, `lua_getinfo`, `lua_getlocal`).
//!
//! Zero-overhead when no breakpoints are armed (one relaxed atomic load).
//! Zero-deadlock guarantee:
//! - Only pauses when running on the Play worker thread (`is_worker_thread()`).
//! - `abort_pause()` wakes the paused worker immediately on Stop Play / Drop.
//! - Locals inspection uses non-reentrant Luau C-API primitives (never invokes `__tostring`).

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{CStr, c_char, c_int};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use mlua::{Function, Lua, ffi};

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepAction {
    Continue,
    StepOver,
    StepInto,
    StepOut,
    Abort,
}

#[derive(Debug, Clone)]
pub struct LocalVar {
    pub name: String,
    pub value: String,
    pub ty: String,
}

#[derive(Debug, Clone)]
pub struct StackFrame {
    pub level: i32,
    pub source: String,
    pub name: String,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct PauseSnapshot {
    pub source: String,
    pub line: usize,
    pub stack: Vec<StackFrame>,
    pub locals: Vec<LocalVar>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakpointEntry {
    pub source: String,
    pub line: usize,
    pub enabled: bool,
}

// ---------------------------------------------------------------------------
// Thread-local worker marker (prevents ever deadlocking the UI thread)
// ---------------------------------------------------------------------------

thread_local! {
    static WORKER_THREAD: Cell<bool> = const { Cell::new(false) };
    static WORKER_GEN: Cell<u64> = const { Cell::new(0) };
    static PAUSE_ELAPSED_MS: Cell<u64> = const { Cell::new(0) };
    static LOCAL_STEPPING: Cell<bool> = const { Cell::new(false) };
}

static SESSION_GEN: AtomicU64 = AtomicU64::new(1);

pub fn set_worker_thread(on: bool) {
    WORKER_THREAD.with(|w| w.set(on));
    if on {
        let g = SESSION_GEN.load(Ordering::Acquire);
        WORKER_GEN.with(|wg| wg.set(g));
    }
}

#[inline]
pub fn is_worker_thread() -> bool {
    WORKER_THREAD.with(|w| w.get())
}

/// Consumes any wall-clock duration spent paused on the current thread so callers
/// can shift their script timeout budget accordingly.
pub fn take_paused_duration() -> Duration {
    let ms = PAUSE_ELAPSED_MS.with(|c| c.replace(0));
    Duration::from_millis(ms)
}

// ---------------------------------------------------------------------------
// Global debugger state
// ---------------------------------------------------------------------------

static ANY_BREAKPOINT: AtomicBool = AtomicBool::new(false);
static PAUSED: AtomicBool = AtomicBool::new(false);
static ABORTING: AtomicBool = AtomicBool::new(false);
static PAUSE_NEXT: AtomicBool = AtomicBool::new(false);
static BP_VERSION: AtomicU64 = AtomicU64::new(1);

struct Gate {
    mu: Mutex<GateState>,
    cv: Condvar,
}

struct GateState {
    paused: bool,
    action: Option<StepAction>,
    snapshot: Option<PauseSnapshot>,
}

fn gate() -> &'static Gate {
    static GATE: OnceLock<Gate> = OnceLock::new();
    GATE.get_or_init(|| Gate {
        mu: Mutex::new(GateState {
            paused: false,
            action: None,
            snapshot: None,
        }),
        cv: Condvar::new(),
    })
}

/// Breakpoints keyed by normalized script path (e.g. `"ServerScriptService.Script"`),
/// mapping 1-based line numbers to enabled/disabled state.
fn breakpoints_map() -> &'static Mutex<HashMap<String, BTreeMap<usize, bool>>> {
    static BPS: OnceLock<Mutex<HashMap<String, BTreeMap<usize, bool>>>> = OnceLock::new();
    BPS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn has_enabled_breakpoint(map: &HashMap<String, BTreeMap<usize, bool>>) -> bool {
    map.values().any(|lines| lines.values().any(|&en| en))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepMode {
    None,
    Into,
    Over { target_depth: i32, origin_line: i32 },
    Out { target_depth: i32 },
}

fn step_state() -> &'static Mutex<StepMode> {
    static STEP: OnceLock<Mutex<StepMode>> = OnceLock::new();
    STEP.get_or_init(|| Mutex::new(StepMode::None))
}

/// Normalize a Luau chunk name or script path into a consistent lookup key.
pub fn normalize_source(raw: &str) -> String {
    let s = raw.trim();
    let s = s.strip_prefix('=').unwrap_or(s);
    let s = s.strip_prefix('@').unwrap_or(s);
    let s = s.strip_prefix("game.").unwrap_or(s);
    s.to_string()
}

// ---------------------------------------------------------------------------
// Breakpoint management (called from Script Editor UI)
// ---------------------------------------------------------------------------

#[inline]
pub fn has_any_breakpoints() -> bool {
    ANY_BREAKPOINT.load(Ordering::Relaxed) || PAUSE_NEXT.load(Ordering::Relaxed)
}

#[inline]
pub fn bp_version() -> u64 {
    BP_VERSION.load(Ordering::Relaxed)
}

#[inline]
pub fn is_paused() -> bool {
    PAUSED.load(Ordering::Acquire)
}

pub fn toggle_breakpoint(source: &str, line: usize) -> bool {
    if line == 0 {
        return false;
    }
    let key = normalize_source(source);
    let mut map = breakpoints_map().lock().unwrap_or_else(|e| e.into_inner());
    let lines = map.entry(key.clone()).or_default();
    let added = if lines.contains_key(&line) {
        lines.remove(&line);
        false
    } else {
        lines.insert(line, true);
        true
    };
    if lines.is_empty() {
        map.remove(&key);
    }
    ANY_BREAKPOINT.store(has_enabled_breakpoint(&map), Ordering::Release);
    BP_VERSION.fetch_add(1, Ordering::AcqRel);
    added
}

pub fn set_breakpoint_enabled(source: &str, line: usize, enabled: bool) -> bool {
    let key = normalize_source(source);
    let mut map = breakpoints_map().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(lines) = map.get_mut(&key) {
        if let Some(flag) = lines.get_mut(&line) {
            *flag = enabled;
            ANY_BREAKPOINT.store(has_enabled_breakpoint(&map), Ordering::Release);
            BP_VERSION.fetch_add(1, Ordering::AcqRel);
            return true;
        }
    }
    false
}

pub fn remove_breakpoint(source: &str, line: usize) -> bool {
    let key = normalize_source(source);
    let mut map = breakpoints_map().lock().unwrap_or_else(|e| e.into_inner());
    let removed = if let Some(lines) = map.get_mut(&key) {
        let r = lines.remove(&line).is_some();
        if lines.is_empty() {
            map.remove(&key);
        }
        r
    } else {
        false
    };
    if removed {
        ANY_BREAKPOINT.store(has_enabled_breakpoint(&map), Ordering::Release);
        BP_VERSION.fetch_add(1, Ordering::AcqRel);
    }
    removed
}

pub fn set_all_breakpoints_enabled(enabled: bool) {
    let mut map = breakpoints_map().lock().unwrap_or_else(|e| e.into_inner());
    for lines in map.values_mut() {
        for flag in lines.values_mut() {
            *flag = enabled;
        }
    }
    ANY_BREAKPOINT.store(has_enabled_breakpoint(&map), Ordering::Release);
    BP_VERSION.fetch_add(1, Ordering::AcqRel);
}

pub fn all_breakpoints() -> Vec<BreakpointEntry> {
    let map = breakpoints_map().lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    for (source, lines) in map.iter() {
        for (&line, &enabled) in lines.iter() {
            out.push(BreakpointEntry {
                source: source.clone(),
                line,
                enabled,
            });
        }
    }
    out.sort_by(|a, b| a.source.cmp(&b.source).then_with(|| a.line.cmp(&b.line)));
    out
}

pub fn breakpoints_for(source: &str) -> BTreeSet<usize> {
    let key = normalize_source(source);
    breakpoints_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .map(|m| m.iter().filter_map(|(&line, &en)| en.then_some(line)).collect())
        .unwrap_or_default()
}

pub fn breakpoints_with_state_for(source: &str) -> BTreeMap<usize, bool> {
    let key = normalize_source(source);
    breakpoints_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
        .unwrap_or_default()
}

pub fn clear_all_breakpoints() {
    breakpoints_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    ANY_BREAKPOINT.store(false, Ordering::Release);
    BP_VERSION.fetch_add(1, Ordering::AcqRel);
}

pub fn request_pause_next() {
    PAUSE_NEXT.store(true, Ordering::Release);
}

pub fn pause_snapshot() -> Option<PauseSnapshot> {
    gate()
        .mu
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .snapshot
        .clone()
}

/// Resume the paused Play worker with the given stepping action.
pub fn resume(action: StepAction) {
    let g = gate();
    let mut st = g.mu.lock().unwrap_or_else(|e| e.into_inner());
    if st.paused {
        st.action = Some(action);
        g.cv.notify_all();
    }
}

/// Immediately unblocks any paused worker thread and prevents new pauses while stopping Play.
pub fn abort_pause() {
    SESSION_GEN.fetch_add(1, Ordering::AcqRel);
    ABORTING.store(true, Ordering::Release);
    PAUSE_NEXT.store(false, Ordering::Release);
    LOCAL_STEPPING.with(|ls| ls.set(false));
    if let Ok(mut sm) = step_state().lock() {
        *sm = StepMode::None;
    }
    let g = gate();
    let mut st = g.mu.lock().unwrap_or_else(|e| e.into_inner());
    st.action = Some(StepAction::Abort);
    st.paused = false;
    st.snapshot = None;
    PAUSED.store(false, Ordering::Release);
    g.cv.notify_all();
}

/// Reset abort state when starting a new Play session.
pub fn reset_for_play() {
    let g = SESSION_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    WORKER_GEN.with(|wg| wg.set(g));
    ABORTING.store(false, Ordering::Release);
    PAUSE_NEXT.store(false, Ordering::Release);
    LOCAL_STEPPING.with(|ls| ls.set(false));
    if let Ok(mut sm) = step_state().lock() {
        *sm = StepMode::None;
    }
    let g = gate();
    let mut st = g.mu.lock().unwrap_or_else(|e| e.into_inner());
    st.paused = false;
    st.action = None;
    st.snapshot = None;
    PAUSED.store(false, Ordering::Release);
}

// ---------------------------------------------------------------------------
// VM hook attachment & per-function breakpoint arming
// ---------------------------------------------------------------------------

/// Attach Luau's native `debugbreak` and `debugstep` callbacks to a VM.
pub fn attach(_lua: &Lua, callbacks: *mut ffi::lua_Callbacks) {
    if callbacks.is_null() {
        return;
    }
    unsafe {
        (*callbacks).debugbreak = Some(on_debug_break);
        (*callbacks).debugstep = Some(on_debug_step);
    }
}

/// Detach callbacks when a VM is dropped.
pub fn detach(callbacks: usize) {
    if callbacks == 0 {
        return;
    }
    unsafe {
        let cb = callbacks as *mut ffi::lua_Callbacks;
        (*cb).debugbreak = None;
        (*cb).debugstep = None;
    }
}

/// Arm any currently configured breakpoints for `source` directly onto a compiled Luau `Function`.
/// Uses `mlua::ffi::lua_breakpoint` on the function pushed onto the Lua stack.
fn starter_aliases(norm: &str) -> Vec<String> {
    let mut out = vec![norm.to_string()];
    if let Some(rest) = norm.strip_prefix("Players.") {
        if let Some((_, tail)) = rest.split_once('.') {
            if let Some(sub) = tail.strip_prefix("PlayerScripts.") {
                out.push(format!("StarterPlayer.StarterPlayerScripts.{sub}"));
            } else if let Some(sub) = tail.strip_prefix("PlayerGui.") {
                out.push(format!("StarterGui.{sub}"));
            } else if let Some(sub) = tail.strip_prefix("Backpack.") {
                out.push(format!("StarterPack.{sub}"));
            }
        }
    } else if let Some(rest) = norm.strip_prefix("Workspace.") {
        if let Some((_, sub)) = rest.split_once('.') {
            out.push(format!("StarterPlayer.StarterCharacterScripts.{sub}"));
        }
    }
    out
}

fn has_matching_breakpoint(norm_src: &str, line: usize) -> bool {
    let Ok(map) = breakpoints_map().lock() else { return false };
    for cand in starter_aliases(norm_src) {
        if map.get(&cand).is_some_and(|s| s.get(&line).copied().unwrap_or(false)) {
            return true;
        }
    }
    false
}

/// Returns true if a runtime paused source matches an editor script path
/// (including `StarterGui`/`StarterPlayerScripts`/`StarterCharacterScripts`/`StarterPack` clones).
pub fn source_matches(snap_source: &str, editor_source: &str) -> bool {
    if snap_source.is_empty() || editor_source.is_empty() {
        return false;
    }
    let norm_ed = normalize_source(editor_source);
    let norm_snap = normalize_source(snap_source);
    for cand in starter_aliases(&norm_snap) {
        if cand == norm_ed
            || cand.ends_with(&format!(".{norm_ed}"))
            || norm_ed.ends_with(&format!(".{cand}"))
        {
            return true;
        }
    }
    false
}

pub fn arm_pause_next_if_requested(lua: &Lua) {
    if PAUSE_NEXT.load(Ordering::Acquire) && is_current_worker() {
        LOCAL_STEPPING.with(|ls| ls.set(true));
        unsafe {
            let _ = lua.exec_raw::<()>((), |state| {
                ffi::lua_singlestep(state, 1);
            });
        }
    }
}

pub fn arm_function_breakpoints(lua: &Lua, func: &Function, source: &str) {
    if !ANY_BREAKPOINT.load(Ordering::Relaxed) {
        return;
    }
    let norm = normalize_source(source);
    let mut lines = BTreeSet::new();
    {
        let map = breakpoints_map().lock().unwrap_or_else(|e| e.into_inner());
        for cand in starter_aliases(&norm) {
            if let Some(set) = map.get(&cand) {
                lines.extend(set.iter().filter_map(|(&line, &en)| en.then_some(line)));
            }
        }
    }
    if lines.is_empty() {
        return;
    }
    unsafe {
        let _ = lua.exec_raw::<()>(func.clone(), |state| {
            for &line in &lines {
                let _ = ffi::lua_breakpoint(state, -1, line as c_int, 1);
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Non-reentrant C-API stack & local inspection
// ---------------------------------------------------------------------------

unsafe fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() }
}

unsafe fn format_stack_value(state: *mut ffi::lua_State, idx: c_int) -> (String, String) {
    unsafe {
        let tp = ffi::lua_type(state, idx);
        let ty = cstr_to_string(ffi::lua_typename(state, tp));
        let val = match tp {
            ffi::LUA_TNIL => "nil".to_string(),
            ffi::LUA_TBOOLEAN => {
                if ffi::lua_toboolean(state, idx) != 0 {
                    "true".to_string()
                } else {
                    "false".to_string()
                }
            }
            ffi::LUA_TNUMBER => {
                let mut isnum: c_int = 0;
                let n = ffi::lua_tonumberx(state, idx, &mut isnum);
                if n.fract() == 0.0 && n.abs() < 1e15 {
                    format!("{}", n as i64)
                } else {
                    format!("{n:.4}")
                }
            }
            ffi::LUA_TSTRING => {
                let mut len: usize = 0;
                let p = ffi::lua_tolstring(state, idx, &mut len);
                if p.is_null() {
                    "\"\"".to_string()
                } else {
                    let bytes = std::slice::from_raw_parts(p as *const u8, len.min(96));
                    let s = String::from_utf8_lossy(bytes);
                    if len > 96 {
                        format!("\"{s}…\" ({len}B)")
                    } else {
                        format!("\"{s}\"")
                    }
                }
            }
            ffi::LUA_TTABLE => "table".to_string(),
            ffi::LUA_TFUNCTION => "function".to_string(),
            ffi::LUA_TUSERDATA => "userdata".to_string(),
            ffi::LUA_TTHREAD => "thread".to_string(),
            _ => ty.clone(),
        };
        (val, ty)
    }
}

unsafe fn capture_snapshot(state: *mut ffi::lua_State, top_source: String, top_line: usize) -> PauseSnapshot {
    unsafe {
        let mut stack = Vec::new();
        let depth = ffi::lua_stackdepth(state).min(32);
        let what = b"sln\0".as_ptr() as *const c_char;
        for level in 0..depth {
            let mut ar: ffi::lua_Debug = std::mem::zeroed();
            if ffi::lua_getinfo(state, level, what, &mut ar) == 0 {
                break;
            }
            let src = normalize_source(&cstr_to_string(ar.source));
            let name = cstr_to_string(ar.name);
            let line = ar.currentline.max(0) as usize;
            stack.push(StackFrame {
                level,
                source: if src.is_empty() { top_source.clone() } else { src },
                name: if name.is_empty() { "<chunk>".to_string() } else { name },
                line,
            });
        }

        let mut locals = Vec::new();
        let saved_top = ffi::lua_gettop(state);
        for n in 1..=48 {
            let name_ptr = ffi::lua_getlocal(state, 0, n);
            if name_ptr.is_null() {
                break;
            }
            let name = cstr_to_string(name_ptr);
            let (value, ty) = format_stack_value(state, -1);
            ffi::lua_settop(state, saved_top);
            if !name.starts_with('(') {
                locals.push(LocalVar { name, value, ty });
            }
        }
        ffi::lua_settop(state, saved_top);

        PauseSnapshot {
            source: top_source,
            line: top_line,
            stack,
            locals,
        }
    }
}

// ---------------------------------------------------------------------------
// Pause barrier (blocks worker thread until Continue / Step / Abort)
// ---------------------------------------------------------------------------

unsafe fn current_source_and_line(state: *mut ffi::lua_State, ar: *mut ffi::lua_Debug) -> (String, usize) {
    unsafe {
        let mut info: ffi::lua_Debug = std::mem::zeroed();
        let what = b"sl\0".as_ptr() as *const c_char;
        if ffi::lua_getinfo(state, 0, what, &mut info) != 0 {
            let src = normalize_source(&cstr_to_string(info.source));
            let line = if !ar.is_null() && (*ar).currentline > 0 {
                (*ar).currentline as usize
            } else {
                info.currentline.max(1) as usize
            };
            return (src, line);
        }
        let line = if !ar.is_null() { (*ar).currentline.max(1) as usize } else { 1 };
        (String::new(), line)
    }
}

#[inline]
fn is_current_worker() -> bool {
    is_worker_thread() && WORKER_GEN.with(|wg| wg.get()) == SESSION_GEN.load(Ordering::Acquire)
}

unsafe fn pause_here(state: *mut ffi::lua_State, ar: *mut ffi::lua_Debug) {
    if ABORTING.load(Ordering::Acquire) || !is_current_worker() {
        return;
    }
    unsafe {
        let (norm_src, line) = current_source_and_line(state, ar);
        let depth = ffi::lua_stackdepth(state);
        let snapshot = capture_snapshot(state, norm_src, line);

        let t0 = Instant::now();
        let g = gate();
        let action = {
            let mut st = g.mu.lock().unwrap_or_else(|e| e.into_inner());
            if ABORTING.load(Ordering::Acquire) {
                StepAction::Abort
            } else {
                st.paused = true;
                st.action = None;
                st.snapshot = Some(snapshot);
                PAUSED.store(true, Ordering::Release);
                loop {
                    if ABORTING.load(Ordering::Acquire) {
                        break StepAction::Abort;
                    }
                    if let Some(act) = st.action.take() {
                        break act;
                    }
                    let (guard, _) = g
                        .cv
                        .wait_timeout(st, Duration::from_millis(50))
                        .unwrap_or_else(|e| e.into_inner());
                    st = guard;
                }
            }
        };
        {
            let mut st = g.mu.lock().unwrap_or_else(|e| e.into_inner());
            st.paused = false;
            st.snapshot = None;
            PAUSED.store(false, Ordering::Release);
        }
        let elapsed_ms = t0.elapsed().as_millis() as u64;
        PAUSE_ELAPSED_MS.with(|c| c.set(c.get().saturating_add(elapsed_ms)));

        match action {
            StepAction::Continue | StepAction::Abort => {
                if let Ok(mut sm) = step_state().lock() {
                    *sm = StepMode::None;
                }
                if LOCAL_STEPPING.with(|ls| ls.replace(false)) {
                    ffi::lua_singlestep(state, 0);
                }
            }
            StepAction::StepInto => {
                if let Ok(mut sm) = step_state().lock() {
                    *sm = StepMode::Into;
                }
                LOCAL_STEPPING.with(|ls| ls.set(true));
                ffi::lua_singlestep(state, 1);
            }
            StepAction::StepOver => {
                if let Ok(mut sm) = step_state().lock() {
                    *sm = StepMode::Over {
                        target_depth: depth,
                        origin_line: line as i32,
                    };
                }
                LOCAL_STEPPING.with(|ls| ls.set(true));
                ffi::lua_singlestep(state, 1);
            }
            StepAction::StepOut => {
                if let Ok(mut sm) = step_state().lock() {
                    *sm = StepMode::Out {
                        target_depth: (depth - 1).max(0),
                    };
                }
                LOCAL_STEPPING.with(|ls| ls.set(true));
                ffi::lua_singlestep(state, 1);
            }
        }
    }
}

unsafe extern "C-unwind" fn on_debug_break(state: *mut ffi::lua_State, ar: *mut ffi::lua_Debug) {
    if ABORTING.load(Ordering::Relaxed) || !is_current_worker() {
        return;
    }
    unsafe {
        let (src, line) = current_source_and_line(state, ar);
        if !has_matching_breakpoint(&src, line) && !PAUSE_NEXT.swap(false, Ordering::AcqRel) {
            return;
        }
        pause_here(state, ar);
    }
}

unsafe extern "C-unwind" fn on_debug_step(state: *mut ffi::lua_State, ar: *mut ffi::lua_Debug) {
    if ABORTING.load(Ordering::Relaxed) || !is_current_worker() {
        if LOCAL_STEPPING.with(|ls| ls.replace(false)) {
            unsafe { ffi::lua_singlestep(state, 0) };
        }
        return;
    }
    unsafe {
        if PAUSE_NEXT.swap(false, Ordering::AcqRel) {
            pause_here(state, ar);
            return;
        }
        if !LOCAL_STEPPING.with(|ls| ls.get()) {
            // Single-stepping was enabled by script_profiler::exact, not the debugger.
            return;
        }
        let mode = step_state().lock().map(|m| *m).unwrap_or(StepMode::None);
        let depth = ffi::lua_stackdepth(state);
        let cur_line = if !ar.is_null() { (*ar).currentline } else { 0 };
        let should_stop = match mode {
            StepMode::None => {
                if LOCAL_STEPPING.with(|ls| ls.replace(false)) {
                    ffi::lua_singlestep(state, 0);
                }
                false
            }
            StepMode::Into => cur_line > 0,
            StepMode::Over {
                target_depth,
                origin_line,
            } => cur_line > 0 && (depth < target_depth || (depth == target_depth && cur_line != origin_line)),
            StepMode::Out { target_depth } => cur_line > 0 && depth <= target_depth,
        };
        if should_stop {
            pause_here(state, ar);
        }
    }
}
