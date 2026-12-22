//! Placing GUIs on the screen (ScreenGui, SurfaceGui, BillboardGui), painting
//! them, and the mouse / keyboard: hover, clicks, text boxes, scrolling and
//! GuiService selection.

use egui::epaint::{TessellationOptions, Tessellator};
use egui::Shape;
use glam::Mat3;

use super::walk::{padded, Aff, Down, Walk};
use super::*;
use rustudio_core::math::Xform;
use rustudio_core::mech;
use rustudio_render::scene::{vec3_of, xform_of};

/// The GUI's debugging switches (read once).
#[derive(Clone, Copy)]
enum DebugEnv {
    /// RUSTUDIO_GUI_CACHE_WHY: say why each GUI was walked.
    Why,
    /// RUSTUDIO_GUI_CACHE_VERIFY: walk kept GUIs anyway (and once more
    /// without memos) and compare.
    Verify,
    /// RUSTUDIO_GUI_LAYOUT_VERIFY: compare the kept layout with a fresh one.
    LayoutVerify,
    /// RUSTUDIO_GUI_BLACK_BG: ScreenGuis over black (GUI-only captures).
    BlackBg,
}

fn debug_env(e: DebugEnv) -> bool {
    static ON: std::sync::OnceLock<[bool; 4]> = std::sync::OnceLock::new();
    ON.get_or_init(|| {
        ["RUSTUDIO_GUI_CACHE_WHY", "RUSTUDIO_GUI_CACHE_VERIFY", "RUSTUDIO_GUI_LAYOUT_VERIFY", "RUSTUDIO_GUI_BLACK_BG"]
            .map(|n| std::env::var_os(n).is_some())
    })[e as usize]
}

/// The LocalPlayer's PlayerGui (where play-mode ScreenGuis live).
pub(super) fn local_player_gui(d: &Document) -> Option<Ref> {
    d.find_child(d.dom.root_ref(), "Players").and_then(|p| match d.prop(p, "LocalPlayer") {
        Some(Variant::Ref(lp)) if d.exists(lp) => d.find_child(lp, "PlayerGui"),
        _ => None,
    })
}

/// A ScreenGui's output from the frame it was last walked: its triangles
/// on the screen, what can be clicked, and its Stats counts. Drawn again as
/// it is until a journal mark touches its tree or something it was drawn
/// with changes (hover, focus, selection, the font atlas, the view).
///
/// Studio does the same: each GuiBase2d's LayoutNode keeps dirty bits
/// (LayoutDirty, ViewportDirty, MarkedForViewportUpdate, ChildSort,
/// IntrinsicSize, ContentSize…; names at Studio, dumped by
/// Studio), layout runs only for dirty nodes, and the vertices sit in
/// a retained Graphics::GuiCluster per layer collector (an ISuperCluster,
/// vtable Studio) that is refilled only when marked (the frame stats
/// time UILayout, FillGuiVertices and Render2d apart, Studio).
pub(super) struct RootCache {
    key: [u32; 14],
    shapes: Vec<Shape>,
    hits: Vec<Hit>,
    /// Stats.UI2D: draw calls, triangles.
    ui2d: (u64, u64),
    vfs: Vec<Ref>,
    /// SurfaceGuis / BillboardGuis: the canvas triangles (with their
    /// bounds for the view test) and hit boxes, mapped again each frame.
    citems: Vec<(Rect, Arc<Mesh>)>,
    lhits: Vec<walk::LocalHit>,
}

/// A previously projected edit billboard. If the camera returns to this
/// exact canvas size, update its projection without revisiting the GUI tree.
struct BillboardCanvas {
    output: RootCache,
    boxes: Vec<(Ref, GuiBox)>,
    reads: Vec<(Ref, Ref)>,
    children: Vec<Ref>,
}

#[derive(Default)]
pub(super) struct BillboardArchive {
    canvases: Vec<BillboardCanvas>,
    reads: rustc_hash::FxHashSet<Ref>,
}

/// The state outside the document that cached GUIs were drawn with.
#[derive(Default)]
pub(super) struct CacheWith {
    hovered: HashSet<Ref>,
    pressed: [Option<Ref>; 3],
    focus: Option<Ref>,
    selected: Option<Ref>,
    selected_core: Option<Ref>,
    selection_visible: bool,
    atlas: [usize; 2],
    fill: f32,
    /// Font files and families egui knows: a font added rebuilds egui's
    /// atlas from scratch (glyphs move) at the next frame.
    fonts: (usize, usize),
    ppp: f32,
    pub(super) core_scale: f32,
    pub(super) adorn_screen_rects: Vec<Rect>,
}

/// What a GUI root is drawn onto.
#[derive(Clone, Copy)]
pub(crate) enum Target {
    /// Screen: canvas (0,0) at `origin`, uniformly scaled by `scale` (1.0 in playtest / normal edit).
    Screen { origin: Pos2, scale: f32 },
    /// A part's face: canvas corners top-left, top-right, bottom-left (world).
    Surface { tl: Vec3, tr: Vec3, bl: Vec3 },
    /// Billboard: canvas centred on this screen point (its world anchor).
    Billboard(Pos2, Vec3),
}

#[derive(Clone, Copy, Debug)]
struct DevicePresetSpec {
    label: &'static str,
    /// Logical points (matching Playtest's `Camera.ViewportSize` / egui points).
    width: u32,
    height: u32,
    /// Logical safe-area insets `[left, top, right, bottom]` in landscape / portrait.
    safe_landscape: [f32; 4],
    safe_portrait: [f32; 4],
    /// Whether this preset emulates a touch-first mobile/tablet device.
    touch: bool,
}

const DEVICE_PRESETS: &[DevicePresetSpec] = &[
    DevicePresetSpec {
        label: "Desktop 1080p (16:9)",
        width: 1920,
        height: 1080,
        safe_landscape: [0.0, 0.0, 0.0, 0.0],
        safe_portrait: [0.0, 0.0, 0.0, 0.0],
        touch: false,
    },
    DevicePresetSpec {
        label: "iPhone 15 (19.5:9)",
        width: 852,
        height: 393,
        safe_landscape: [59.0, 0.0, 59.0, 21.0],
        safe_portrait: [0.0, 59.0, 0.0, 34.0],
        touch: true,
    },
    DevicePresetSpec {
        label: "Pixel 7 (20:9)",
        width: 914,
        height: 412,
        safe_landscape: [36.0, 0.0, 0.0, 16.0],
        safe_portrait: [0.0, 36.0, 0.0, 24.0],
        touch: true,
    },
    DevicePresetSpec {
        label: "iPad Pro (4:3)",
        width: 1366,
        height: 1024,
        safe_landscape: [0.0, 24.0, 0.0, 20.0],
        safe_portrait: [0.0, 24.0, 0.0, 20.0],
        touch: true,
    },
];

#[derive(Clone, Copy, Debug)]
struct DeviceEmulatorConfig {
    enabled: bool,
    preset: usize,
    landscape: bool,
    /// Optional explicit scale (`None` = Fit to viewport, `Some(s)` = fixed scale clamped to fit).
    scale: Option<f32>,
}

impl Default for DeviceEmulatorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            preset: 0,
            landscape: true,
            scale: None,
        }
    }
}

static DEVICE_EMULATOR_ENABLED_ATOMIC: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static DEVICE_EMULATOR_TOUCH_ATOMIC: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn sync_device_emulator_atomics(cfg: DeviceEmulatorConfig) {
    let touch = cfg.enabled
        && DEVICE_PRESETS
            .get(cfg.preset)
            .map(|s| s.touch)
            .unwrap_or(false);
    DEVICE_EMULATOR_ENABLED_ATOMIC.store(cfg.enabled, std::sync::atomic::Ordering::Relaxed);
    DEVICE_EMULATOR_TOUCH_ATOMIC.store(touch, std::sync::atomic::Ordering::Relaxed);
}

fn device_emulator_state() -> &'static std::sync::RwLock<DeviceEmulatorConfig> {
    static STATE: std::sync::OnceLock<std::sync::RwLock<DeviceEmulatorConfig>> =
        std::sync::OnceLock::new();
    STATE.get_or_init(|| std::sync::RwLock::new(DeviceEmulatorConfig::default()))
}

struct Root {
    /// Drawn over the world (AlwaysOnTop, ScreenGuis), not depth-tested.
    on_top: bool,
    /// LightInfluence / Brightness: the colour factor (gamma space).
    light: f32,
    order: i64,
    dist: f32,
    gui: Ref,
    target: Target,
    canvas: [f32; 2],
    abs_offset: [f32; 2],
    clip_safe: bool,
    /// Whether this root belongs to CoreGui.
    is_core: bool,
}

fn rect_bits(r: Rect) -> [u32; 4] {
    [
        r.min.x.to_bits(),
        r.min.y.to_bits(),
        r.max.x.to_bits(),
        r.max.y.to_bits(),
    ]
}

impl Gui {
    /// True while a button is held by either mouse or touch.
    pub(super) fn is_pressed(&self, r: Ref) -> bool {
        self.pressed.iter().any(|p| *p == Some(r))
            || self.touch_fingers.values().any(|f| f.pressed == Some(r))
    }

    pub(super) fn any_pressed(&self) -> Option<Ref> {
        self.pressed[0]
            .or(self.pressed[1])
            .or_else(|| self.touch_fingers.values().find_map(|f| f.pressed))
    }

    fn start_scrollbar_drag(t: &Hit, sb: ScrollBarHit, p: Pos2) -> ScrollBarDrag {
        let axis_vec = if sb.vertical {
            t.quad[3] - t.quad[0]
        } else {
            t.quad[1] - t.quad[0]
        };
        let thumb_screen_len = axis_vec.length();
        let axis = if thumb_screen_len > 1e-4 {
            axis_vec / thumb_screen_len
        } else if sb.vertical {
            egui::vec2(0.0, 1.0)
        } else {
            egui::vec2(1.0, 0.0)
        };
        let scale = if sb.thumb_len > 0.0 && thumb_screen_len > 0.0 {
            thumb_screen_len / sb.thumb_len
        } else {
            1.0
        };
        let screen_travel = (sb.track_travel * scale).max(1e-3);
        let start_cp = sb.current_cp.clamp(0.0, sb.max_scroll);
        ScrollBarDrag {
            r: t.r,
            vertical: sb.vertical,
            axis,
            start_proj: p.to_vec2().dot(axis),
            start_cp,
            canvas_per_px: sb.max_scroll / screen_travel,
            max_scroll: sb.max_scroll,
            current_cp: start_cp,
            remainder: 0.0,
        }
    }

    fn step_scrollbar_drag(drag: &mut ScrollBarDrag, dp: Pos2) -> Option<[f32; 2]> {
        let proj = dp.to_vec2().dot(drag.axis);
        let target_cp = (drag.start_cp + (proj - drag.start_proj) * drag.canvas_per_px)
            .clamp(0.0, drag.max_scroll);
        let applied = target_cp - drag.current_cp;
        if applied.abs() <= 0.0 {
            return None;
        }
        drag.current_cp = target_cp;
        let total = applied + drag.remainder;
        let step = total.round();
        drag.remainder = total - step;
        (step != 0.0).then(|| if drag.vertical { [0.0, step] } else { [step, 0.0] })
    }

    /// Drops TextBox keyboard focus without firing FocusLost (the session
    /// it belonged to has ended: Play stopping with the chat bar focused
    /// would otherwise leave the editor's keys going to a box that's gone).
    pub fn drop_focus(&mut self) {
        self.focus = None;
        self.tb_cursor = -1;
        self.tb_sel = -1;
        self.tb_selecting = None;
        self.tb_held_key = None;
        self.scrollbar_drag = None;
        self.dragging = None;
        self.pressed = [None; 2];
        self.touch_fingers.clear();
        let mut sh = super::share();
        sh.focus = None;
        sh.pressed = None;
        sh.touch_down = false;
        sh.focus_req.clear();
        sh.focus_events.clear();
    }

    /// Drops local TextBox focus without clearing shared `focus_events`
    /// (used when Android keyboard dismissal already queued `FocusLost`).
    pub fn clear_local_focus(&mut self) {
        self.focus = None;
        self.tb_cursor = -1;
        self.tb_sel = -1;
        self.tb_selecting = None;
        self.tb_held_key = None;
    }

    /// Keeps the list of SurfaceGuis / BillboardGuis under Workspace from the
    /// document's journal: scanning Place B's 116k instances for them was
    /// 8 ms a frame. Call before `draw`.
    pub fn sync_roots(&mut self, d: &mut Document) {
        let _p = rustudio_core::bench::scope("gui_roots");
        let marks = d.marks_for(doc::Reader::Gui);
        self.cache_marks(d, &marks);
        let ws = d.workspace();
        let layer = |d: &Document, r: Ref| {
            d.dom
                .get_by_ref(r)
                .is_some_and(|i| i.class == "SurfaceGui" || i.class == "BillboardGui")
                && ws.is_some_and(|w| d.is_ancestor(w, r))
        };
        // Adornments under the LocalPlayer's PlayerGui come from the same
        // journal (scanning that subtree every frame was 4 ms in Place E); a new
        // PlayerGui (LocalPlayer set, respawn) is scanned once.
        let pg = local_player_gui(d);
        self.messages.sync(d, &marks, pg);
        let pg_new = pg != self.adorn_pg_of || d.id != self.roots_doc;
        if pg_new || !matches!(marks, doc::Marks::Some(_)) {
            self.adorn_pg_of = pg;
            self.adorn_pg = match pg {
                Some(pg) => d
                    .subtree(pg)
                    .into_iter()
                    .filter(|r| d.class_of(*r).is_some_and(|c| super::adorn::is_adornment(&c)))
                    .collect(),
                None => HashSet::new(),
            };
            self.adorn_pg_order = None;
        }
        match marks {
            doc::Marks::Some(marks) if d.id == self.roots_doc => {
                for m in marks {
                    let doc::Mark::Tree(t) = m else { continue };
                    for r in d.subtree(t) {
                        let adorn = d.dom.get_by_ref(r).is_some_and(|i| super::adorn::is_adornment(&i.class));
                        if adorn && ws.is_some_and(|w| d.is_ancestor(w, r)) {
                            self.adorn_roots.insert(r);
                        } else {
                            self.adorn_roots.remove(&r);
                        }
                        let in_pg = adorn && pg.is_some_and(|p| d.is_ancestor(p, r));
                        let changed = if in_pg { self.adorn_pg.insert(r) } else { self.adorn_pg.remove(&r) };
                        if changed {
                            self.adorn_pg_order = None;
                        }
                        self.surface_specs.remove(&r);
                        self.root_props.remove(&r);
                        let keep = layer(d, r);
                        let has = self.world_roots_set.contains(&r);
                        if keep && !has {
                            self.world_roots_set.insert(r);
                            self.world_roots.push(r);
                        } else if !keep && has {
                            self.world_roots_set.remove(&r);
                            self.world_roots.retain(|x| *x != r);
                            self.root_boxes.remove(&r);
                        }
                    }
                }
            }
            _ => {
                self.roots_doc = d.id;
                self.surface_specs.clear();
                self.root_props.clear();
                self.surface_geo.clear();
                self.world_roots = match ws {
                    Some(ws) => d
                        .dom
                        .descendants_of(ws)
                        .filter(|i| i.class == "SurfaceGui" || i.class == "BillboardGui")
                        .map(|i| i.referent())
                        .collect(),
                    None => Vec::new(),
                };
                self.world_roots_set = self.world_roots.iter().copied().collect();
                self.adorn_roots = match ws {
                    Some(ws) => d
                        .dom
                        .descendants_of(ws)
                        .filter(|i| super::adorn::is_adornment(&i.class))
                        .map(|i| i.referent())
                        .collect(),
                    None => HashSet::new(),
                };
                self.root_boxes.clear();
                self.layout.clear();
                self.layout_from.clear();
                self.layout_changed = true;
            }
        }
    }

    /// Lightweight sync for a plugin DockWidget / QWidget `Gui`
    /// (`Roots::Widget`): only invalidates its own 2D caches from journal
    /// marks without scanning CoreGui or Workspace for 3D world layers /
    /// handle adornments (which only the CoreGui overlay draws).
    pub fn sync_widget(&mut self, d: &Document, marks: &doc::Marks) {
        let _p = rustudio_core::bench::scope("gui_roots_widget");
        self.cache_marks(d, marks);
        if !matches!(marks, doc::Marks::Some(_)) || d.id != self.roots_doc {
            self.roots_doc = d.id;
            self.surface_specs.clear();
            self.root_props.clear();
            self.surface_geo.clear();
            self.root_boxes.clear();
            self.layout.clear();
            self.layout_from.clear();
            self.layout_changed = true;
        }
    }

    /// `sync_roots` for a plugin `Gui` (Roots::CoreGui / Widget): the
    /// journal's marks come from the caller (one reader for all plugin
    /// GUIs: src/plugin_host/widgets_ui.rs). Keeps the BillboardGuis /
    /// SurfaceGuis under CoreGui and the handle adornments under CoreGui or
    /// Workspace (Studio draws a plugin's handles in the edit view).
    pub fn has_synced(&self) -> bool {
        self.roots_doc != 0
    }

    pub fn sync_plugin(&mut self, d: &Document, marks: &doc::Marks) {
        let _p = rustudio_core::bench::scope("gui_roots_plugin");
        self.cache_marks(d, marks);
        let root = d.dom.root_ref();
        let core = d.find_child(root, "CoreGui");
        let ws = d.workspace();
        let under = |r: Ref| core.is_some_and(|c| d.is_ancestor(c, r)) || ws.is_some_and(|w| d.is_ancestor(w, r));
        let layer = |r: Ref| {
            d.dom.get_by_ref(r).is_some_and(|i| i.class == "SurfaceGui" || i.class == "BillboardGui")
                && core.is_some_and(|c| d.is_ancestor(c, r))
        };
        match marks {
            doc::Marks::Some(marks) if d.id == self.roots_doc => {
                for m in marks {
                    let doc::Mark::Tree(t) = m else { continue };
                    for r in d.subtree(*t) {
                        let adorn = d.class_of(r).is_some_and(|c| super::adorn::is_adornment(&c));
                        if adorn && under(r) {
                            self.adorn_roots.insert(r);
                        } else {
                            self.adorn_roots.remove(&r);
                        }
                        self.surface_specs.remove(&r);
                        self.root_props.remove(&r);
                        let keep = layer(r);
                        let has = self.world_roots_set.contains(&r);
                        if keep && !has {
                            self.world_roots_set.insert(r);
                            self.world_roots.push(r);
                        } else if !keep && has {
                            self.world_roots_set.remove(&r);
                            self.world_roots.retain(|x| *x != r);
                            self.root_boxes.remove(&r);
                        }
                    }
                    // (a removed subtree: its entries go)
                    if !d.exists(*t) {
                        self.adorn_roots.remove(t);
                    }
                }
                self.adorn_roots.retain(|r| d.exists(*r) && under(*r));
            }
            _ => {
                self.roots_doc = d.id;
                self.surface_specs.clear();
                self.root_props.clear();
                self.surface_geo.clear();
                let scan = |top: Option<Ref>| -> Vec<Ref> {
                    top.map(|t| d.dom.descendants_of(t).map(|i| i.referent()).collect()).unwrap_or_default()
                };
                let core_list = scan(core);
                self.world_roots = core_list.iter().copied().filter(|r| layer(*r)).collect();
                self.world_roots_set = self.world_roots.iter().copied().collect();
                self.adorn_roots = core_list
                    .into_iter()
                    .chain(scan(ws))
                    .filter(|r| d.class_of(*r).is_some_and(|c| super::adorn::is_adornment(&c)))
                    .collect();
                self.root_boxes.clear();
                self.layout.clear();
                self.layout_from.clear();
                self.layout_changed = true;
            }
        }
    }

    /// Drops the kept output of every ScreenGui a mark touches: a property of
    /// something its walk read, or an instance added, moved or removed where
    /// that walk listed the children (or that it read itself).
    fn cache_marks(&mut self, d: &Document, marks: &doc::Marks) {
        // A SurfaceGui's own placement properties (`SurfaceSpec`): any of
        // its properties written drops its entry; reparenting drops it in
        // `sync_roots` / `sync_plugin` (Tree marks).
        // (and a root's own RootProps the same way)
        if !self.surface_specs.is_empty() || !self.root_props.is_empty() {
            match marks {
                doc::Marks::Some(marks) if d.id == self.roots_doc => {
                    for mark in marks {
                        if let doc::Mark::Prop(r, _) = mark {
                            self.surface_specs.remove(r);
                            self.root_props.remove(r);
                        }
                    }
                }
                _ => {
                    self.surface_specs.clear();
                    self.root_props.clear();
                    self.surface_geo.clear();
                }
            }
        }
        if !self.billboard_model_centers.is_empty() {
            match marks {
                doc::Marks::Some(marks) if d.id == self.roots_doc => {
                    for mark in marks {
                        match *mark {
                            doc::Mark::Tree(_) => {
                                self.billboard_model_centers.clear();
                                break;
                            }
                            doc::Mark::Prop(r, name) if matches!(name.as_str(), "CFrame" | "Position" | "Orientation" | "Rotation" | "Size") => {
                                let mut part = r;
                                while let Some(inst) = d.dom.get_by_ref(part) {
                                    self.billboard_model_centers.remove(&part);
                                    part = inst.parent();
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => self.billboard_model_centers.clear(),
            }
        }
        let marks = match marks {
            doc::Marks::Some(m) if d.id == self.roots_doc => m,
            _ => {
                self.clear_billboard_canvases();
                self.cache.clear();
                self.memo.clear();
                return;
            }
        };
        if self.cache_owner.is_empty() && self.billboard_archive_owner.is_empty() {
            return;
        }
        let why_on = debug_env(DebugEnv::Why);
        for m in marks {
            let r = match *m {
                doc::Mark::Prop(r, _) | doc::Mark::Tree(r) => r,
            };
            self.invalidate_billboard_archive(r);
            let (read, listed) = match *m {
                doc::Mark::Prop(r, _) => (self.cache_owner.get(&r).map(|o| (o.0, o.1)), None),
                doc::Mark::Tree(r) => {
                    let parent = d.dom.get_by_ref(r).map(|i| i.parent());
                    if let Some(parent) = parent {
                        self.invalidate_billboard_archive(parent);
                    }
                    (self.cache_owner.get(&r).map(|o| (o.0, o.1)), parent.and_then(|p| self.cache_kids.get(&p).map(|g| (*g, p))))
                }
            };
            // The objects whose memos it touches: itself and up, the one that
            // read it and up (it may be gone, or read from elsewhere: a
            // ViewportFrame's camera), the parent that listed it and up.
            if let Some((g, by)) = read {
                self.memo_up(d, r, g);
                self.memo_up(d, by, g);
            }
            if let Some((g, p)) = listed {
                self.memo_up(d, p, g);
            }
            let is_canvas_pos_only = matches!(*m, doc::Mark::Prop(_, n) if n.as_str() == "CanvasPosition");
            if !is_canvas_pos_only {
                self.acs_cache.clear();
            }
            let hit = read.map(|x| x.0).or(listed.map(|x| x.0));
            if let Some(g) = hit {
                if self.cache.remove(&g).is_some() && why_on {
                    let what = match *m {
                        doc::Mark::Prop(_, n) => n.to_string(),
                        doc::Mark::Tree(_) => "<tree>".to_string(),
                    };
                    let class = d.class_of(r).map(|c| c.to_string()).unwrap_or_default();
                    self.cache_why.insert(g, format!("mark {class} {} {what}", name_of(d, r)));
                }
            }
        }
    }

    /// RUSTUDIO_GUI_CACHE_VERIFY: GUI `g` walked again (`shapes` / `hits` on
    /// the screen, `citems` / `lhits` in its canvas) against what was kept.
    #[allow(clippy::too_many_arguments)]
    fn cache_verify(
        &self,
        d: &Document,
        g: Ref,
        k: &RootCache,
        screen: bool,
        shapes: &[Shape],
        hits: &[Hit],
        citems: &[(Rect, Arc<Mesh>)],
        lhits: &[walk::LocalHit],
    ) {
        let same_mesh = |a: &Mesh, b: &Mesh| {
            a.texture_id == b.texture_id
                && a.indices == b.indices
                && a.vertices.len() == b.vertices.len()
                && a.vertices.iter().zip(&b.vertices).all(|(x, y)| x.pos == y.pos && x.uv == y.uv && x.color == y.color)
        };
        let same_shape = |a: &Shape, b: &Shape| match (a, b) {
            (Shape::Mesh(a), Shape::Mesh(b)) => same_mesh(a, b),
            _ => false,
        };
        let same_hit = |a: &Hit, b: &Hit| a.r == b.r && a.quad == b.quad && a.clip == b.clip && a.sink == b.sink && a.scroll_ancestor == b.scroll_ancestor && a.scrollbar == b.scrollbar && a.opaque_core == b.opaque_core;
        let same_lhit = |a: &walk::LocalHit, b: &walk::LocalHit| a.r == b.r && a.rect == b.rect && a.clip == b.clip && a.sink == b.sink && a.scroll_ancestor == b.scroll_ancestor && a.scrollbar == b.scrollbar;
        let (n_shape, n_hit) = if screen {
            (
                (k.shapes.len() != shapes.len()).then_some(usize::MAX).or_else(|| k.shapes.iter().zip(shapes).position(|(a, b)| !same_shape(a, b))),
                (k.hits.len() != hits.len()).then_some(usize::MAX).or_else(|| k.hits.iter().zip(hits).position(|(a, b)| !same_hit(a, b))),
            )
        } else {
            (
                (k.citems.len() != citems.len()).then_some(usize::MAX).or_else(|| k.citems.iter().zip(citems).position(|(a, b)| a.0 != b.0 || !same_mesh(&a.1, &b.1))),
                (k.lhits.len() != lhits.len()).then_some(usize::MAX).or_else(|| k.lhits.iter().zip(lhits).position(|(a, b)| !same_lhit(a, b))),
            )
        };
        let same = n_shape.is_none() && n_hit.is_none();
        rustudio_core::bench::add(if same { "gui_verify_same" } else { "gui_verify_differ" }, 0.0, 1);
        if !same {
            eprintln!(
                "[guiverify] {} differs from its kept output: first differing triangles {:?}, hit {:?} (usize::MAX: counts differ; {} / {} screen shapes, {} / {} canvas items)",
                name_of(d, g),
                n_shape,
                n_hit,
                k.shapes.len(),
                shapes.len(),
                k.citems.len(),
                citems.len(),
            );
        }
    }

    /// Whether `layout` changed since this was last asked (the viewport
    /// hands it to the game only then).
    pub fn take_layout_change(&mut self) -> bool {
        std::mem::take(&mut self.layout_changed)
    }

    /// Keeps what ScreenGui `g`'s walk read (`walk_reads`, `walk_kids`) for
    /// `cache_marks`, in place of what its last walk read.
    fn cache_own(&mut self, g: Ref) {
        self.own_gen = self.own_gen.wrapping_add(1);
        let gen = self.own_gen;
        let mut reads = std::mem::take(&mut self.walk_reads);
        let kids = std::mem::take(&mut self.walk_kids);
        reads.push((g, g));
        for (x, by) in &reads {
            self.cache_owner.insert(*x, (g, *by, gen));
        }
        let old = self.cache_owned.remove(&g);
        if let Some((old_reads, old_kids)) = &old {
            // What this walk no longer read (under something hidden now, or
            // gone): its entry goes, and so do the memos of it and of what
            // read it, which nothing would keep up to date while unread.
            for (x, by) in old_reads {
                if self.cache_owner.get(x).is_some_and(|o| o.0 == g && o.2 != gen) {
                    self.cache_owner.remove(x);
                    self.memo.remove(x);
                    self.memo.remove(by);
                }
            }
            for x in old_kids {
                if self.cache_kids.get(x) == Some(&g) {
                    self.cache_kids.remove(x);
                }
            }
        }
        for x in &kids {
            self.cache_kids.insert(*x, g);
        }
        self.cache_owned.insert(g, (reads, kids));
    }

    /// Scales the V of every kept font-atlas triangle by `s` (a power of
    /// two: exact). Memos whose triangles are shared elsewhere are dropped.
    fn rescale_font_uvs(&mut self, s: f32) {
        fn mesh(m: &mut Arc<Mesh>, s: f32) {
            if m.texture_id == egui::TextureId::default() {
                for v in &mut Arc::make_mut(m).vertices {
                    v.uv.y *= s;
                }
            }
        }
        fn root(c: &mut RootCache, s: f32) {
            for shape in &mut c.shapes {
                if let Shape::Mesh(m) = shape {
                    mesh(m, s);
                }
            }
            for (_, m) in &mut c.citems {
                mesh(m, s);
            }
        }
        for c in self.cache.values_mut() {
            root(c, s);
        }
        for archive in self.billboard_canvases.values_mut() {
            for canvas in &mut archive.canvases {
                root(&mut canvas.output, s);
            }
        }
        self.memo.retain(|_, memo| {
            memo.segs.iter_mut().all(|seg| {
                let walk::Seg::Own { items, .. } = seg else { return true };
                items.iter_mut().all(|it| match Arc::get_mut(&mut it.tess) {
                    Some(lock) => {
                        if let Some(Some((_, m))) = lock.get_mut() {
                            mesh(m, s);
                        }
                        true
                    }
                    None => false,
                })
            })
        });
    }

    pub(crate) fn clear_billboard_canvases(&mut self) {
        self.billboard_canvases.clear();
        self.billboard_archive_owner.clear();
    }

    fn invalidate_billboard_archive(&mut self, touched: Ref) {
        let Some(gui) = self.billboard_archive_owner.get(&touched).copied() else { return };
        self.drop_billboard_archive(gui);
    }

    fn drop_billboard_archive(&mut self, gui: Ref) {
        if let Some(archive) = self.billboard_canvases.remove(&gui) {
            for read in archive.reads {
                if self.billboard_archive_owner.get(&read) == Some(&gui) {
                    self.billboard_archive_owner.remove(&read);
                }
            }
        }
    }

    fn reuse_billboard_canvas(&mut self, g: Ref, key: [u32; 14]) {
        const BILLBOARD_ROOTS: usize = 128;
        const CANVASES_PER_ROOT: usize = 8;
        const VERTICES_PER_CANVAS: usize = 4096;
        if self.cache.get(&g).is_some_and(|c| c.key == key) {
            return;
        }
        let previous = self.billboard_canvases.get_mut(&g).and_then(|archive| {
            let index = archive.canvases.iter().position(|canvas| canvas.output.key == key)?;
            Some(archive.canvases.remove(index))
        });
        if self.billboard_canvases.len() < BILLBOARD_ROOTS || self.billboard_canvases.contains_key(&g) {
            let archive = self.cache.get(&g).is_some_and(|c| {
                c.vfs.is_empty() && c.citems.iter().map(|(_, mesh)| mesh.vertices.len()).sum::<usize>() <= VERTICES_PER_CANVAS
            });
            if archive {
                if let (Some(output), Some(boxes), Some((reads, children))) = (
                    self.cache.remove(&g), self.root_boxes.get(&g), self.cache_owned.get(&g),
                ) {
                    let archive = self.billboard_canvases.entry(g).or_default();
                    for r in reads.iter().map(|(r, _)| *r).chain(children.iter().copied()) {
                        if archive.reads.insert(r) {
                            self.billboard_archive_owner.insert(r, g);
                        }
                    }
                    if archive.canvases.len() == CANVASES_PER_ROOT {
                        archive.canvases.remove(0);
                    }
                    archive.canvases.push(BillboardCanvas {
                        output, boxes: boxes.clone(), reads: reads.clone(), children: children.clone(),
                    });
                }
            }
        }
        if let Some(previous) = previous {
            if self.billboard_canvases.get(&g).is_some_and(|archive| archive.canvases.is_empty()) {
                self.drop_billboard_archive(g);
            }
            for r in self.layout_from.remove(&g).unwrap_or_default() {
                if r != g { self.layout.remove(&r); }
            }
            self.layout.extend(previous.boxes.iter().copied());
            self.layout_from.insert(g, previous.boxes.iter().map(|(r, _)| *r).collect());
            self.root_boxes.insert(g, previous.boxes);
            self.layout_changed = true;
            self.walk_reads = previous.reads;
            self.walk_kids = previous.children;
            self.cache_own(g);
            self.cache.insert(g, previous.output);
            rustudio_core::bench::add("gui_billboard_canvas_hit", 0.0, 1);
        }
    }

    /// Drops the memos of `from` and every object above it, up to GUI `g`.
    fn memo_up(&mut self, d: &Document, from: Ref, g: Ref) {
        let mut c = from;
        while c.is_some() && c != g {
            self.memo.remove(&c);
            match d.dom.get_by_ref(c) {
                Some(i) => c = i.parent(),
                None => break,
            }
        }
    }

    /// The outside state cached GUIs were drawn with changed: drop those it
    /// touches (hover / press / focus / selection), or all (font atlas).
    fn cache_check(&mut self, ctx: &egui::Context, d: &Document, render_state: Option<&egui_wgpu::RenderState>) {
        let ppp = ctx.pixels_per_point();
        let (atlas, fill, fonts) = ctx.fonts(|f| {
            let defs = f.definitions();
            (f.font_image_size(), f.font_atlas_fill_ratio(), (defs.font_data.len(), defs.families.len()))
        });
        let gs = d.find_child(d.dom.root_ref(), "GuiService");
        let selected = gs.and_then(|gs| match d.prop(gs, "SelectedObject") {
            Some(Variant::Ref(r)) if d.exists(r) => Some(r),
            _ => None,
        });
        let selected_core = gs.and_then(|gs| match d.prop(gs, "SelectedCoreObject") {
            Some(Variant::Ref(r)) if d.exists(r) => Some(r),
            _ => None,
        });
        let selection_visible = super::share().selection_visible;
        let now = CacheWith {
            hovered: self.hovered.clone(),
            pressed: [self.pressed[0], self.pressed[1], self.touch_fingers.values().find_map(|f| f.pressed)],
            focus: self.focus,
            selected,
            selected_core,
            selection_visible,
            atlas,
            fill,
            fonts,
            ppp,
            core_scale: self.cache_with.core_scale,
            adorn_screen_rects: std::mem::take(&mut self.cache_with.adorn_screen_rects),
        };
        let was = std::mem::replace(&mut self.cache_with, now);
        if let Some(rs) = render_state {
            // Large first-use clears can hold wgpu's submission lock while
            // the driver allocates backing pages, even on the prewarm worker.
            // Prepare the starting atlas and its first doubling. Larger
            // allocations are made by the existing upload path if needed.
            const MAX_PREWARM_TEXELS: usize = 16 * 1024 * 1024;
            let [width, height] = atlas;
            let texels = width * height;
            if texels > 0 && texels <= MAX_PREWARM_TEXELS {
                let key = rustudio_render::world_gui::mip_copy_key(width as u32, height as u32);
                egui_wgpu::prewarm::prewarm_once(&rs.device, &rs.queue, key);
            }
            if height > 0 && height < width && texels <= MAX_PREWARM_TEXELS / 2 {
                let (w, h) = (width as u32, height as u32 * 2);
                let keys = [rustudio_render::world_gui::font_atlas_key(w, h), rustudio_render::world_gui::mip_copy_key(w, h)];
                for key in keys {
                    egui_wgpu::prewarm::prewarm(&rs.device, &rs.queue, key);
                }
            }
        }
        // Memos of objects that are gone (now and then).
        self.memo_frames += 1;
        if self.memo_frames % 600 == 0 {
            self.memo.retain(|r, _| d.exists(*r));
            self.text_fit.retain_drawn(|r| d.exists(r));
        }
        // egui's atlas only grew taller (it doubles): the kept triangles'
        // font UVs are texel × (1 / height), so scaling their V by the
        // power-of-two ratio gives, bit for bit, what tessellating again
        // would. Everything else stays kept.
        let grew = was.atlas[0] != 0
            && atlas[0] == was.atlas[0]
            && atlas[1] > was.atlas[1]
            && (atlas[1] / was.atlas[1].max(1)).is_power_of_two()
            && atlas[1] % was.atlas[1].max(1) == 0
            && fill >= was.fill
            && fonts == was.fonts
            && ppp == was.ppp;
        if grew {
            rustudio_core::bench::add("gui_atlas_grow", 0.0, 1);
            if std::env::var_os("RUSTUDIO_ATLAS_TRACE").is_some() {
                eprintln!("[atlas] grew {:?} -> {:?}: kept GUIs rescaled", was.atlas, atlas);
            }
            self.rescale_font_uvs(was.atlas[1] as f32 / atlas[1] as f32);
        }
        if atlas != was.atlas {
            // (textures made ahead for sizes the atlas has passed go; the
            // current size's may still be waiting to be taken this frame)
            let (w, h) = (atlas[0] as u32, atlas[1] as u32);
            use rustudio_render::world_gui::{font_atlas_key, mip_copy_key};
            egui_wgpu::prewarm::drop_except(&[font_atlas_key(w, h), mip_copy_key(w, h), font_atlas_key(w, h * 2), mip_copy_key(w, h * 2)]);
        }
        // (egui's atlas grew wider, or started over: glyph UVs moved)
        if !grew && (atlas != was.atlas || fill < was.fill || fonts != was.fonts || ppp != was.ppp) {
            rustudio_core::bench::add("gui_atlas_reset", 0.0, 1);
            if std::env::var_os("RUSTUDIO_ATLAS_TRACE").is_some() {
                eprintln!("[atlas] {:?} -> {:?} fill {} -> {} fonts {:?} -> {:?}", was.atlas, atlas, was.fill, fill, was.fonts, fonts);
            }
            if fonts != was.fonts || ppp != was.ppp {
                self.text_fit = Default::default();
            } else if atlas[0] != was.atlas[0] || fill < was.fill {
                // Height growth changes normalized mesh UVs below, but not
                // the pixel coordinates stored by the galleys.
                self.text_fit.clear_galleys();
            }
            self.memo.clear();
            self.cache.clear();
            self.clear_billboard_canvases();
            return;
        }
        let now = &self.cache_with;
        let vis_changed = now.selection_visible != was.selection_visible;
        let touched: Vec<Ref> = now
            .hovered
            .symmetric_difference(&was.hovered)
            .copied()
            .chain(now.pressed.into_iter().chain(was.pressed).flatten().filter(|_| now.pressed != was.pressed))
            .chain([now.focus, was.focus].into_iter().flatten().filter(|_| now.focus != was.focus))
            .chain([now.selected, was.selected].into_iter().flatten().filter(|_| vis_changed || now.selected != was.selected))
            .chain([now.selected_core, was.selected_core].into_iter().flatten().filter(|_| vis_changed || now.selected_core != was.selected_core))
            .collect();
        for r in touched {
            self.invalidate_billboard_archive(r);
            if let Some((g, _, _)) = self.cache_owner.get(&r).copied() {
                self.cache.remove(&g);
                self.memo_up(d, r, g);
            }
        }
        // UIPageLayout jumps / tweens mutate GuiShare::pages outside the DOM.
        let (pages_rev, page_lays) = {
            let sh = super::share();
            if sh.pages_rev != self.pages_rev {
                (sh.pages_rev, sh.pages.keys().copied().collect::<Vec<_>>())
            } else {
                (self.pages_rev, Vec::new())
            }
        };
        if pages_rev != self.pages_rev {
            self.pages_rev = pages_rev;
            let prev = std::mem::replace(&mut self.last_pages, page_lays.clone());
            for lay in page_lays.into_iter().chain(prev) {
                let target = if self.cache_owner.contains_key(&lay) {
                    Some(lay)
                } else {
                    d.dom.get_by_ref(lay).map(|i| i.parent()).filter(|p| p.is_some())
                };
                if let Some(t) = target {
                    if let Some((g, _, _)) = self.cache_owner.get(&t).copied() {
                        self.cache.remove(&g);
                        self.memo_up(d, t, g);
                    }
                }
            }
        }
    }

    /// Computes effective device safe insets relative to `rect` inside `win_rect`.
    /// Returns `[0; 4]` in Edit mode so docked Studio viewports are never clipped by phone cutouts.
    pub(crate) fn device_emulator_safe_insets() -> [f32; 4] {
        let cfg = device_emulator_state()
            .read()
            .map(|c| *c)
            .unwrap_or_default();
        if !cfg.enabled {
            return [0.0; 4];
        }
        let spec = DEVICE_PRESETS
            .get(cfg.preset)
            .unwrap_or(&DEVICE_PRESETS[0]);
        if cfg.landscape {
            spec.safe_landscape
        } else {
            spec.safe_portrait
        }
    }

    pub fn active_display_scale(rect: Rect, playing: bool) -> f32 {
        if !Self::device_emulator_enabled() || rect.width() <= 1.0 || rect.height() <= 1.0 {
            return 1.0;
        }
        let screen = Self::active_screen_rect(rect, playing);
        let (lw, lh) = Self::device_emulator_resolution();
        let sx = screen.width() / (lw.max(1) as f32);
        let sy = screen.height() / (lh.max(1) as f32);
        sx.min(sy).clamp(0.05, 4.0)
    }

    pub(crate) fn effective_safe_insets(playing: bool, rect: Rect, win_rect: Rect) -> [f32; 4] {
        if Self::device_emulator_enabled() {
            return Self::device_emulator_safe_insets();
        }
        if !playing {
            return [0.0; 4];
        }
        let [raw_l, raw_t, raw_r, raw_b] = crate::runtime::domains::gui_input::device_safe_insets();
        [
            (win_rect.min.x + raw_l - rect.min.x).max(0.0),
            (win_rect.min.y + raw_t - rect.min.y).max(0.0),
            (rect.max.x - (win_rect.max.x - raw_r)).max(0.0),
            (rect.max.y - (win_rect.max.y - raw_b)).max(0.0),
        ]
    }

    /// Returns whether the Device Emulator is currently enabled (Edit or Playtest).
    #[inline]
    pub fn device_emulator_enabled() -> bool {
        DEVICE_EMULATOR_ENABLED_ATOMIC.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Returns whether the Device Emulator is enabled with a touch device preset (phone/tablet).
    #[inline]
    pub fn device_emulator_is_touch() -> bool {
        DEVICE_EMULATOR_TOUCH_ATOMIC.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Returns whether the given preset index is a touch device preset.
    pub fn device_emulator_preset_is_touch(idx: usize) -> bool {
        DEVICE_PRESETS.get(idx).is_some_and(|s| s.touch)
    }

    /// Enables or disables the Device Emulator.
    pub fn set_device_emulator_enabled(enabled: bool) {
        if let Ok(mut c) = device_emulator_state().write() {
            c.enabled = enabled;
            sync_device_emulator_atomics(*c);
        } else {
            DEVICE_EMULATOR_ENABLED_ATOMIC.store(enabled, std::sync::atomic::Ordering::Relaxed);
            if !enabled {
                DEVICE_EMULATOR_TOUCH_ATOMIC.store(false, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }

    /// Toggles the Device Emulator and returns the new state.
    pub fn toggle_device_emulator() -> bool {
        if let Ok(mut c) = device_emulator_state().write() {
            c.enabled = !c.enabled;
            sync_device_emulator_atomics(*c);
            c.enabled
        } else {
            false
        }
    }

    /// Returns the active Device Emulator preset index.
    pub fn device_emulator_preset() -> usize {
        device_emulator_state()
            .read()
            .map(|c| c.preset.min(DEVICE_PRESETS.len().saturating_sub(1)))
            .unwrap_or(0)
    }

    /// Sets the active Device Emulator preset index.
    pub fn set_device_emulator_preset(idx: usize) {
        if let Ok(mut c) = device_emulator_state().write() {
            c.preset = idx.min(DEVICE_PRESETS.len().saturating_sub(1));
            sync_device_emulator_atomics(*c);
        }
    }

    /// Returns the optional explicit scale (`None` = Fit to viewport).
    pub fn device_emulator_scale() -> Option<f32> {
        device_emulator_state()
            .read()
            .map(|c| c.scale)
            .unwrap_or(None)
    }

    /// Sets the optional explicit scale (`None` = Fit to viewport).
    pub fn set_device_emulator_scale(scale: Option<f32>) {
        if let Ok(mut c) = device_emulator_state().write() {
            c.scale = scale.map(|s| s.clamp(0.25, 2.0));
        }
    }

    /// Cycles the Device Emulator scale mode: Fit -> 50% -> 75% -> 100% -> Fit.
    pub fn cycle_device_emulator_scale() -> Option<f32> {
        if let Ok(mut c) = device_emulator_state().write() {
            c.scale = match c.scale {
                None => Some(0.5),
                Some(s) if s < 0.65 => Some(0.75),
                Some(s) if s < 0.9 => Some(1.0),
                _ => None,
            };
            c.scale
        } else {
            None
        }
    }

    /// Returns the number of built-in Device Emulator presets.
    pub fn device_emulator_preset_count() -> usize {
        DEVICE_PRESETS.len()
    }

    /// Returns the display label of a Device Emulator preset.
    pub fn device_emulator_preset_label(idx: usize) -> &'static str {
        DEVICE_PRESETS
            .get(idx)
            .unwrap_or(&DEVICE_PRESETS[0])
            .label
    }

    /// Returns whether the Device Emulator is in landscape orientation.
    pub fn device_emulator_landscape() -> bool {
        device_emulator_state()
            .read()
            .map(|c| c.landscape)
            .unwrap_or(true)
    }

    /// Sets the Device Emulator orientation (`true` = landscape, `false` = portrait).
    pub fn set_device_emulator_landscape(landscape: bool) {
        if let Ok(mut c) = device_emulator_state().write() {
            c.landscape = landscape;
        }
    }

    /// Flips Device Emulator orientation between landscape and portrait and returns the new `landscape` state.
    pub fn toggle_device_emulator_orientation() -> bool {
        if let Ok(mut c) = device_emulator_state().write() {
            c.landscape = !c.landscape;
            c.landscape
        } else {
            true
        }
    }

    /// Returns the active Device Emulator logical resolution `(width, height)` in the current orientation.
    pub fn device_emulator_resolution() -> (u32, u32) {
        let cfg = device_emulator_state()
            .read()
            .map(|c| *c)
            .unwrap_or_default();
        let spec = DEVICE_PRESETS
            .get(cfg.preset)
            .unwrap_or(&DEVICE_PRESETS[0]);
        if cfg.landscape {
            (spec.width, spec.height)
        } else {
            (spec.height, spec.width)
        }
    }

    /// Computes `(screen_rect, chassis_rect)` for the active Device Emulator preset
    /// inside `rect`, reserving clean clearance for the top emulator control bar,
    /// outer chassis padding (including side hardware buttons), device bezel, and
    /// monitor stand (for Desktop 1080p when vertical space permits).
    fn compute_device_emulator_rects(rect: Rect, cfg: DeviceEmulatorConfig) -> (Rect, Rect) {
        let preset_idx = cfg.preset.min(DEVICE_PRESETS.len().saturating_sub(1));
        let spec = DEVICE_PRESETS
            .get(preset_idx)
            .unwrap_or(&DEVICE_PRESETS[0]);
        let (w, h) = if cfg.landscape {
            (spec.width as f32, spec.height as f32)
        } else {
            (spec.height as f32, spec.width as f32)
        };
        let target_aspect = (w / h.max(1.0)).max(0.1);

        // Keep clear of the floating top control bar without clipping.
        let top_bar = if rect.height() > 96.0 {
            36.0
        } else if rect.height() > 60.0 {
            28.0
        } else {
            0.0
        };
        let avail = Rect::from_min_max(
            Pos2::new(rect.left(), rect.top() + top_bar),
            rect.max,
        );
        let avail_w = avail.width().max(1.0);
        let avail_h = avail.height().max(1.0);

        // On tiny viewports, fall back to a tight aspect fit so geometry never inverts.
        if avail_w < 72.0 || avail_h < 72.0 {
            let (fit_w, fit_h) = if avail_w / avail_h > target_aspect {
                (avail_h * target_aspect, avail_h)
            } else {
                (avail_w, avail_w / target_aspect)
            };
            let screen = Rect::from_center_size(
                avail.center(),
                egui::vec2(fit_w.round().max(1.0), fit_h.round().max(1.0)),
            );
            return (screen, screen);
        }

        let min_avail = avail_w.min(avail_h);
        let outer_pad_x = (avail_w * 0.025).clamp(8.0, 20.0);
        let outer_pad_top = (avail_h * 0.022).clamp(6.0, 16.0);
        let outer_pad_bot = (avail_h * 0.022).clamp(6.0, 16.0);

        // Preset-specific bezel thickness `(left, top, right, bottom)` and extra bottom stand room.
        let (bezel_l, bezel_t, bezel_r, bezel_b, extra_stand) = match preset_idx {
            // Desktop 1080p: slim monitor bezel, slightly taller chin, minimalist stand below.
            0 => {
                let slim = (min_avail * 0.022).clamp(5.0, 10.0).round();
                let chin = (min_avail * 0.044).clamp(11.0, 18.0).round();
                let stand = if avail_h >= 180.0 {
                    (avail_h * 0.075).clamp(18.0, 32.0).round()
                } else {
                    0.0
                };
                (slim, slim, slim, chin, stand)
            }
            // iPhone 15: uniform sleek bezel + metallic titanium outer chassis.
            1 => {
                let b = (min_avail * 0.036).clamp(7.0, 14.0).round();
                (b, b, b, b, 0.0)
            }
            // Pixel 7: sleek matte bezel.
            2 => {
                let b = (min_avail * 0.032).clamp(6.0, 13.0).round();
                (b, b, b, b, 0.0)
            }
            // iPad Pro: uniform symmetrical tablet bezel.
            _ => {
                let b = (min_avail * 0.042).clamp(9.0, 18.0).round();
                (b, b, b, b, 0.0)
            }
        };

        let max_screen_w = (avail_w - 2.0 * outer_pad_x - bezel_l - bezel_r).max(16.0);
        let max_screen_h =
            (avail_h - outer_pad_top - outer_pad_bot - extra_stand - bezel_t - bezel_b).max(16.0);

        let (mut fit_w, mut fit_h) = if max_screen_w / max_screen_h > target_aspect {
            (max_screen_h * target_aspect, max_screen_h)
        } else {
            (max_screen_w, max_screen_w / target_aspect)
        };
        if let Some(req_scale) = cfg.scale {
            let s = req_scale.clamp(0.25, 2.0);
            let sw = w * s;
            let sh = h * s;
            if sw <= max_screen_w && sh <= max_screen_h {
                fit_w = sw;
                fit_h = sh;
            }
        }
        let fit_w = fit_w.round().max(1.0);
        let fit_h = fit_h.round().max(1.0);

        let chassis_w = fit_w + bezel_l + bezel_r;
        let chassis_h = fit_h + bezel_t + bezel_b;
        let center_x = avail.center().x;
        let center_y = (avail.center().y - extra_stand * 0.5).round();
        let chassis_rect = Rect::from_center_size(
            Pos2::new(center_x.round(), center_y),
            egui::vec2(chassis_w, chassis_h),
        );
        let screen_rect = Rect::from_min_max(
            Pos2::new(chassis_rect.left() + bezel_l, chassis_rect.top() + bezel_t),
            Pos2::new(chassis_rect.right() - bezel_r, chassis_rect.bottom() - bezel_b),
        );
        (screen_rect, chassis_rect)
    }

    /// Returns `Some((screen_rect, chassis_rect))` when the Edit-mode Device Emulator is enabled,
    /// or `None` when disabled or the viewport is degenerate.
    pub fn device_emulator_frame_rects(rect: Rect) -> Option<(Rect, Rect)> {
        if rect.width() <= 1.0 || rect.height() <= 1.0 {
            return None;
        }
        let cfg = device_emulator_state()
            .read()
            .map(|c| *c)
            .unwrap_or_default();
        if !cfg.enabled {
            return None;
        }
        Some(Self::compute_device_emulator_rects(rect, cfg))
    }

    /// Active screen rect for `StarterGui` / `PlayerGui`.
    /// - In Play mode (`playing == true`), always returns `rect` verbatim.
    /// - In Edit mode with the Device Emulator enabled, returns the aspect-fitted
    ///   simulated screen rect inset inside the physical device bezel below the
    ///   compact emulator top bar.
    /// - In normal Edit mode (Device Emulator OFF), returns `rect` verbatim for
    ///   standard viewport aspect ratios (`0.45 <= w/h <= 2.0`), and smoothly clamps
    ///   extreme ultra-wide strips (e.g. ~4.5:1 on landscape Android when side panels
    ///   are minimized) or ultra-narrow vertical strips into a centered sub-rect so
    ///   `UDim2` Scale-based `StarterGui` elements never stretch horizontally or squash
    ///   vertically — without drawing any permanent phone/PC frame or letterbox border.
    pub fn active_screen_rect(rect: Rect, playing: bool) -> Rect {
        if rect.width() <= 1.0 || rect.height() <= 1.0 {
            return rect;
        }
        if let Some((screen, _)) = Self::device_emulator_frame_rects(rect) {
            return screen;
        }
        if playing {
            return rect;
        }
        // 2:1 (18:9) sits cleanly between 16:9 desktop (1.78) and 20:9 phone (2.22),
        // keeping standard desktop viewports untouched while preventing 2x-3x horizontal
        // stretching on ultra-wide Android edit strips. 0.45 matches 9:20 portrait phones.
        const MAX_EDIT_ASPECT: f32 = 2.4;
        const MIN_EDIT_ASPECT: f32 = 0.45;
        let w = rect.width();
        let h = rect.height();
        let aspect = w / h;
        if aspect > MAX_EDIT_ASPECT {
            let target_w = (h * MAX_EDIT_ASPECT).round().clamp(1.0, w);
            let left = rect.left() + ((w - target_w) * 0.5).round();
            Rect::from_min_size(Pos2::new(left, rect.top()), egui::vec2(target_w, h))
        } else if aspect < MIN_EDIT_ASPECT {
            let target_h = (w / MIN_EDIT_ASPECT).round().clamp(1.0, h);
            let top = rect.top() + ((h - target_h) * 0.5).round();
            Rect::from_min_size(Pos2::new(rect.left(), top), egui::vec2(w, target_h))
        } else {
            rect
        }
    }

    pub(crate) fn screen_root(
        &self,
        rect: Rect,
        insets: Option<u32>,
        inset: f32,
        safe_insets: [f32; 4],
        playing: bool,
    ) -> (Target, [f32; 2], [f32; 2]) {
        let screen = Self::active_screen_rect(rect, playing);
        let emulated = Self::device_emulator_enabled();
        let (logical_w, logical_h, scale) = if emulated && screen.width() > 1.0 && screen.height() > 1.0 {
            let (rw, rh) = Self::device_emulator_resolution();
            let lw = rw.max(1) as f32;
            let lh = rh.max(1) as f32;
            let sc = (screen.width() / lw).min(screen.height() / lh).clamp(0.05, 4.0);
            (lw, lh, sc)
        } else {
            (screen.width(), screen.height(), 1.0)
        };
        let [sl, st, sr, sb] = safe_insets;
        let top_ref = if playing || emulated { mech::GUI_TOP_INSET } else { 0.0 };
        match insets {
            Some(0) => (
                Target::Screen { origin: screen.min, scale },
                [logical_w, logical_h],
                [0.0, -top_ref],
            ),
            Some(1) => {
                let w = (logical_w - sl - sr).max(0.0);
                let h = (logical_h - st - sb).max(0.0);
                (
                    Target::Screen {
                        origin: Pos2::new(screen.left() + sl * scale, screen.top() + st * scale),
                        scale,
                    },
                    [w, h],
                    [sl, st - top_ref],
                )
            }
            Some(3) => {
                let bar = self.topbar_inset.unwrap_or_else(|| {
                    crate::gui::fallback_topbar_inset(logical_w, self.topbar_chat.unwrap_or(true))
                });
                let min_x = bar.min.x.max(sl);
                let max_x = bar.max.x.min(logical_w - sr).max(min_x);
                let min_y = bar.min.y.max(st);
                let max_y = bar.max.y.max(min_y);
                (
                    Target::Screen {
                        origin: screen.min + egui::vec2(min_x * scale, min_y * scale),
                        scale,
                    },
                    [max_x - min_x, max_y - min_y],
                    [min_x, min_y - top_ref],
                )
            }
            _ => {
                let top = inset.max(st);
                let w = (logical_w - sl - sr).max(0.0);
                let h = (logical_h - top - sb).max(0.0);
                (
                    Target::Screen {
                        origin: Pos2::new(screen.left() + sl * scale, screen.top() + top * scale),
                        scale,
                    },
                    [w, h],
                    [sl, top - top_ref],
                )
            }
        }
    }

    /// Screen-space bounding rects of painted StarterGui objects for Edit-mode
    /// single-gesture touch select-and-drag.
    pub fn edit_selectable_rects(&self, clip_rect: Rect) -> Vec<Rect> {
        let mut out = Vec::new();
        for h in &self.hits {
            if !h.painted || h.scrollbar.is_some() {
                continue;
            }
            let mut r = Rect::NOTHING;
            for &p in &h.quad {
                r.extend_with(p);
            }
            if let Some(c) = h.clip {
                let mut cr = Rect::NOTHING;
                for &p in &c {
                    cr.extend_with(p);
                }
                r = r.intersect(cr);
            }
            r = r.intersect(clip_rect);
            if r.is_positive() {
                out.push(r);
            }
        }
        out
    }

    /// Unique painted `GuiObject` refs whose screen-space bounds intersect `area` (for 2D marquee selection).
    pub fn objects_in_rect(&self, area: Rect) -> Vec<Ref> {
        let mut out = Vec::new();
        for h in &self.hits {
            if !h.painted || h.scrollbar.is_some() {
                continue;
            }
            let mut r = Rect::NOTHING;
            for &p in &h.quad {
                r.extend_with(p);
            }
            if let Some(c) = h.clip {
                let mut cr = Rect::NOTHING;
                for &p in &c {
                    cr.extend_with(p);
                }
                r = r.intersect(cr);
            }
            if r.intersects(area) && !out.contains(&h.r) {
                out.push(h.r);
            }
        }
        out
    }

    /// Draws every GUI in view and remembers what can be clicked.
    pub fn draw(&mut self, ctx: &egui::Context, painter: &egui::Painter, mut inp: DrawIn<'_>) {
        self.vf_live.clear();
        self.image_use_tick = self.image_use_tick.wrapping_add(1).max(1);
        self.hits.clear();
        let mut hits_dirty = false;
        self.world_batches.clear();
        self.poll_images(ctx);
        self.cache_check(ctx, inp.doc, inp.render_state);
        let verify = debug_env(DebugEnv::Verify);
        self.text_fit.begin_frame(ctx, !verify && !inp.fixed_step);
        if self.retry_missing_faces(inp.store) {
            self.memo.clear();
            self.cache.clear();
            self.clear_billboard_canvases();
        }
        if inp.roots == Roots::View {
            self.preload_faces(ctx, inp.store, inp.doc);
        }
        self.fx_frame(inp.doc);
        if (inp.playing && inp.roots == Roots::View) || inp.roots == Roots::CoreGui {
            let _a = rustudio_core::bench::scope("gui_adorn");
            self.draw_adornments(ctx, inp.doc, inp.cam, inp.rect, inp.store, inp.doc_dir, painter);
        }
        if inp.roots == Roots::View && inp.playing {
            self.draw_messages(ctx, painter, inp.store, inp.doc, inp.rect);
        }
        let pre = rustudio_core::bench::scope("gui_pre");
        let d = inp.doc;
        let root = d.dom.root_ref();
        let rect = inp.rect;
        let mut roots: Vec<Root> = Vec::new();

        // ScreenGuis: the LocalPlayer's PlayerGui while playing; StarterGui
        // (ShowDevelopmentGui) while editing, as Studio shows them.
        let screen_parent = if inp.roots != Roots::View {
            None
        } else if inp.playing {
            d.find_child(root, "Players")
                .and_then(|p| match d.prop(p, "LocalPlayer") {
                    Some(Variant::Ref(lp)) if d.exists(lp) => d.find_child(lp, "PlayerGui"),
                    _ => None,
                })
        } else {
            d.find_child(root, "StarterGui")
                .filter(|sg| boolp(d, *sg, "ShowDevelopmentGui", true))
        };
        let mut layered: Vec<Ref> = Vec::new();
        if let Some(pg) = screen_parent {
            let mut stack = children(d, pg);
            stack.reverse();
            while let Some(g) = stack.pop() {
                let Some(class) = d.class_of(g) else { continue };
                if !boolp(d, g, "Enabled", true) {
                    continue;
                }
                match class.as_str() {
                    "ScreenGui" => {
                        // ScreenInsets None / DeviceSafeInsets (IgnoreGuiInset, which
                        // doc.rs derives from it both ways): the whole view.
                        // TopbarSafeInsets: the top bar's free area, GuiService.TopbarInset
                        // (right of Roblox's buttons, the bar's height) — TopbarPlus's
                        // ScreenGui, whose icons sit at Y scale 0.5 of it, next to the
                        // chat button.
                        let si = enum_u32(d.prop(g, "ScreenInsets"));
                        let emulate_play_insets = inp.playing || (inp.roots == Roots::View && Self::device_emulator_enabled());
                        let eff_safe = Self::effective_safe_insets(inp.playing, rect, ctx.viewport_rect());
                        let clip_safe = emulate_play_insets
                            && matches!(si, Some(1))
                            && boolp(d, g, "ClipToDeviceSafeArea", true);
                        let ignore = !emulate_play_insets || matches!(si, Some(0) | Some(1));
                        let inset = if ignore { 0.0 } else { mech::GUI_TOP_INSET };
                        let (target, canvas, abs_offset) = self.screen_root(rect, si, inset, eff_safe, inp.playing);
                        roots.push(Root {
                            on_top: true,
                            light: 1.0,
                            order: 1_000_000 + num(d, g, "DisplayOrder", 0.0) as i64,
                            dist: 0.0,
                            gui: g,
                            target,
                            canvas,
                            abs_offset,
                            clip_safe,
                            is_core: false,
                        });
                        // BillboardGuis / SurfaceGuis kept in a ScreenGui (the
                        // proximity prompts' ProximityPrompts gui) draw at
                        // their Adornee.
                        for c in children(d, g) {
                            if matches!(d.class_of(c).as_deref(), Some("BillboardGui" | "SurfaceGui"))
                                && boolp(d, c, "Enabled", true)
                                && matches!(d.prop(c, "Adornee"), Some(Variant::Ref(a)) if d.exists(a))
                            {
                                layered.push(c);
                            }
                        }
                    }
                    "SurfaceGui" | "BillboardGui" => layered.push(g),
                    "Folder" => {
                        let mut sub = children(d, g);
                        sub.reverse();
                        stack.extend(sub);
                    }
                    _ => {}
                }
            }
        }
        // CoreGui during Play: Roblox's built-in in-experience UIs (ExperienceChat,
        // bubbleChat BillboardGuis, top-bar chat toggle) live in CoreGui, respecting
        // ScreenInsets / DisplayOrder just like PlayerGui.
        if inp.playing && inp.roots == Roots::View {
            if let Some(core) = d.find_child(root, "CoreGui") {
                let mut stack: Vec<Ref> = children(d, core);
                stack.reverse();
                while let Some(g) = stack.pop() {
                    let Some(class) = d.class_of(g) else { continue };
                    match class.as_str() {
                        "ScreenGui" => {
                            if !boolp(d, g, "Enabled", true) {
                                continue;
                            }
                            let si = enum_u32(d.prop(g, "ScreenInsets"));
                            // CoreGui manages its own safe-area padding and relies on full-viewport
                            // scrims (e.g., SettingsShield) painting edge-to-edge behind cutouts.
                            let clip_safe = false;
                            let ignore = !inp.playing || matches!(si, Some(0) | Some(1));
                            let inset = if ignore { 0.0 } else { mech::GUI_TOP_INSET };
                            let (target, canvas, abs_offset) = self.screen_root(rect, si, inset, [0.0; 4], inp.playing);
                            roots.push(Root {
                                on_top: true,
                                light: 1.0,
                                order: 2_000_000 + num(d, g, "DisplayOrder", 0.0) as i64,
                                dist: 0.0,
                                gui: g,
                                target,
                                canvas,
                                abs_offset,
                                clip_safe,
                                is_core: true,
                            });
                            // Nested ScreenGuis (e.g. CoreGui.ExperienceChat.bubbleChat)
                            // and BillboardGuis / SurfaceGuis inside CoreGui ScreenGuis.
                            let mut sub: Vec<Ref> = children(d, g);
                            sub.reverse();
                            for c in sub {
                                match d.class_of(c).as_deref() {
                                    Some("BillboardGui" | "SurfaceGui") => {
                                        if boolp(d, c, "Enabled", true)
                                            && matches!(d.prop(c, "Adornee"), Some(Variant::Ref(a)) if d.exists(a))
                                        {
                                            layered.push(c);
                                        }
                                    }
                                    Some("ScreenGui" | "Folder") => stack.push(c),
                                    _ => {}
                                }
                            }
                        }
                        "BillboardGui" | "SurfaceGui" => {
                            if boolp(d, g, "Enabled", true)
                                && matches!(d.prop(g, "Adornee"), Some(Variant::Ref(a)) if d.exists(a))
                            {
                                layered.push(g);
                            }
                        }
                        "Folder" => {
                            let mut k = children(d, g);
                            k.reverse();
                            stack.extend(k);
                        }
                        _ => {}
                    }
                }
            }
        }
        match inp.roots {
            Roots::View => {
                self.cache_with.core_scale = 1.0;
            }
            Roots::Widget(w) => {
                self.cache_with.core_scale = 1.0;
                if d.exists(w) {
                    roots.push(Root {
                        on_top: true,
                        light: 1.0,
                        order: 0,
                        dist: 0.0,
                        gui: w,
                        target: Target::Screen { origin: rect.min, scale: 1.0 },
                        canvas: [rect.width(), rect.height()],
                        abs_offset: [0.0, 0.0],
                            clip_safe: false,
                            is_core: false,
                    });
                }
            }
            // CoreGui in the edit viewport: its ScreenGuis (directly in it or
            // in Folders) cover the whole view with no inset (F46: the
            // viewport's size, IgnoreGuiInset false).
            Roots::CoreGui => {
                let core_scale = if cfg!(target_os = "android") && rect.width() < 768.0 && rect.width() > 0.0 {
                    (rect.width() / 768.0).clamp(0.55, 1.0)
                } else {
                    1.0
                };
                self.cache_with.core_scale = core_scale;
                if let Some(core) = d.find_child(root, "CoreGui") {
                    let core_canvas = [rect.width() / core_scale, rect.height() / core_scale];
                    let mut stack: Vec<Ref> = children(d, core);
                    stack.reverse();
                    while let Some(g) = stack.pop() {
                        let Some(class) = d.class_of(g) else { continue };
                        if class == "ScreenGui" {
                            if boolp(d, g, "Enabled", true) {
                                roots.push(Root {
                                    on_top: true,
                                    light: 1.0,
                                    order: 1_000_000 + num(d, g, "DisplayOrder", 0.0) as i64,
                                    dist: 0.0,
                                    gui: g,
                                    target: Target::Screen { origin: rect.min, scale: core_scale },
                                    canvas: core_canvas,
                                    abs_offset: [0.0, 0.0],
                                    clip_safe: false,
                                    is_core: true,
                                });
                                let mut sub: Vec<Ref> = children(d, g);
                                sub.reverse();
                                for c in sub {
                                    if matches!(d.class_of(c).as_deref(), Some("ScreenGui" | "Folder")) {
                                        stack.push(c);
                                    }
                                }
                            }
                        } else if !doc::is_a(&class, "LayerCollector") && !doc::is_a(&class, "GuiObject") {
                            let mut k = children(d, g);
                            k.reverse();
                            stack.extend(k);
                        }
                    }
                }
            }
        }
        // (the cached SurfaceGuis' properties need the journal `sync_roots`
        // / `sync_plugin` read for this document)
        let specs_ok = d.id == self.roots_doc;
        if !specs_ok {
            self.surface_specs.clear();
            self.root_props.clear();
            self.surface_geo.clear();
        }
        let first_world = layered.len();
        layered.extend(self.world_roots.iter().copied().filter(|g| {
            !matches!(inp.roots, Roots::Widget(_)) && d.exists(*g) && match self.surface_specs.get(g) {
                Some(spec) => spec.enabled,
                None => boolp(d, *g, "Enabled", true),
            }
        }));
        drop(pre);
        let place = rustudio_core::bench::scope("gui_place");
        let world_rect = if inp.playing && inp.roots == Roots::View {
            Self::active_screen_rect(rect, true)
        } else {
            rect
        };
        let view_proj = inp.cam.view_proj(world_rect);
        let mut billboard_light = None;
        let mut light_terms = None;
        for (i, g) in layered.into_iter().enumerate() {
            // SurfaceGuis under Workspace: their own properties from the
            // last frame unless the journal touched them, the part's
            // placement read now.
            let spec = (specs_ok && i >= first_world)
                .then(|| {
                    let fresh = self.surface_specs.get(&g).is_some_and(|s| s.current(d));
                    if !fresh {
                        let spec = SurfaceSpec::read(d, g)?;
                        self.surface_specs.insert(g, spec);
                    }
                    self.surface_specs.get(&g).copied()
                })
                .flatten();
            let placed = match spec {
                Some(spec) => {
                    let geo = self.surface_geo.entry(g).or_default();
                    spec.place_kept(d, inp.cam, geo).map(|p| (p, spec.on_top, spec.light_props, spec.z_offset))
                }
                None => place_3d(d, inp.cam, &view_proj, world_rect, g, &mut self.billboard_model_centers).map(|p| {
                    let on_top = boolp(d, g, "AlwaysOnTop", false);
                    let light_props = if on_top { [0.0; 2] } else { light_props(d, g) };
                    (p, on_top, light_props, num(d, g, "ZOffset", 0.0) as i64)
                }),
            };
            if let Some(((target, canvas, dist), on_top, light_props, z_offset)) = placed {
                let light = if on_top {
                    1.0
                } else {
                    world_gui_light(light_props, || {
                        let terms = *light_terms.get_or_insert_with(|| SceneLight::of(d));
                        match target {
                            Target::Surface { tl, tr, bl } => terms.on(Some((bl - tl).cross(tr - tl).normalize_or_zero())),
                            _ => *billboard_light.get_or_insert_with(|| terms.on(Some(-inp.cam.forward()))),
                        }
                    })
                };
                roots.push(Root {
                    on_top,
                    light,
                    order: if on_top { 500_000 } else { 0 } + z_offset,
                    dist,
                    gui: g,
                    target,
                    canvas,
                    abs_offset: [0.0, 0.0],
                            clip_safe: false,
                    is_core: false,
                });
            }
        }
        // Back to front: 3D GUIs (far first, AlwaysOnTop after), then ScreenGuis by DisplayOrder.
        if roots.len() > 1 {
            let _sort = rustudio_core::bench::scope("gui_z_sort");
            roots.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| b.dist.total_cmp(&a.dist)));
        }
        drop(place);

        // The renderer's reverse-Z projection: the depth the world GUI pass tests.
        let view_proj_rz = inp.cam.view_proj_reverse_z(world_rect);
        // (No prepared discs: they only speed up small circles; lazily initialized on cache miss.)
        let mut tess: Option<Tessellator> = None;
        let mut out: Vec<Shape> = Vec::new();
        // World GUI triangles in root order: each world root's own batches,
        // or a SurfaceGui reprojection job run after the loop (on several
        // threads when there are many vertices), appended in this order.
        let mut world_parts: Vec<WorldPart> = Vec::new();
        let mut surface_jobs: Vec<SurfaceJob> = Vec::new();
        let surface_view = SurfaceView {
            view_proj,
            view_proj_rz,
            cam_pos: inp.cam.pos,
            rect: world_rect,
            ppp: ctx.pixels_per_point(),
        };
        let mut cached_roots = 0;
        let mut triangle_counts = [0, 0, 0];
        let mut drawn_roots: Vec<Ref> = Vec::with_capacity(roots.len());
        // (RUSTUDIO_GUI_CACHE_WHY: say why each GUI was walked)
        let why_on = debug_env(DebugEnv::Why);
        let mut cur_roots: Vec<Ref> = Vec::with_capacity(roots.len());
        for root in roots {
            let g = root.gui;
            cur_roots.push(g);
            let read_props = || {
                let class = d.class_of(g).unwrap_or_default();
                let class = class.as_str();
                RootProps {
                    // ZIndexBehavior: Global 0, Sibling 1 (Roblox Studio defaults ScreenGui to Sibling).
                    global_z: enum_u32(d.prop(g, "ZIndexBehavior")).unwrap_or(if class == "ScreenGui" { 1 } else { 0 }) == 0,
                    screen_gui: class == "ScreenGui",
                    clips: doc::is_a(class, "PluginGui")
                        || boolp(d, g, "ClipsDescendants", class == "SurfaceGui"),
                    active: if class == "SurfaceGui" {
                        boolp(d, g, "Active", true)
                    } else if class == "BillboardGui" {
                        boolp(d, g, "Active", false)
                    } else {
                        true
                    },
                }
            };
            // (kept while the journal is this document's: see cache_marks)
            let RootProps { global_z, screen_gui, clips, active: root_active } = if specs_ok {
                *self.root_props.entry(g).or_insert_with(read_props)
            } else {
                read_props()
            };
            let canvas_rect =
                Rect::from_min_size(Pos2::ZERO, egui::vec2(root.canvas[0], root.canvas[1]));
            let clip = if screen_gui {
                // The view, in the canvas's coordinates: a ScreenGui's content
                // is not held to its inset box (Roblox: a Frame at Y offset
                // −58 in a CoreUISafeInsets gui shows under the top bar;
                // TopbarPlus's dropdowns hang below its TopbarSafeInsets gui).
                match root.target {
                    Target::Screen { origin: o, scale } => {
                        let inv = if scale > 1e-4 { 1.0 / scale } else { 1.0 };
                        let screen_clip_rect = if inp.roots == Roots::View {
                            Self::active_screen_rect(rect, inp.playing)
                        } else {
                            rect
                        };
                        let base = Rect::from_min_max(
                            Pos2::ZERO + (screen_clip_rect.min - o) * inv,
                            Pos2::ZERO + (screen_clip_rect.max - o) * inv,
                        );
                        if root.clip_safe {
                            let [sl, st, sr, sb] = Self::effective_safe_insets(inp.playing, rect, ctx.viewport_rect());
                            if sl > 0.0 || st > 0.0 || sr > 0.0 || sb > 0.0 {
                                let safe_view = Rect::from_min_max(
                                    Pos2::new(screen_clip_rect.min.x + sl * scale, screen_clip_rect.min.y + st * scale),
                                    Pos2::new(
                                        (screen_clip_rect.max.x - sr * scale).max(screen_clip_rect.min.x + sl * scale),
                                        (screen_clip_rect.max.y - sb * scale).max(screen_clip_rect.min.y + st * scale),
                                    ),
                                );
                                base.intersect(Rect::from_min_max(
                                    Pos2::ZERO + (safe_view.min - o) * inv,
                                    Pos2::ZERO + (safe_view.max - o) * inv,
                                ))
                            } else {
                                base
                            }
                        } else {
                            base
                        }
                    }
                    _ => canvas_rect,
                }
            } else if clips {
                canvas_rect
            } else {
                Rect::EVERYTHING
            };
            let root_box = GuiBox {
                pos: root.abs_offset,
                size: root.canvas,
                rot: 0.0,
                ..Default::default()
            };
            if self.layout.get(&g) != Some(&root_box) {
                self.layout.insert(g, root_box);
                self.layout_changed = true;
            }
            drawn_roots.push(g);
            // A clipped SurfaceGui that can't colour a pixel of the view
            // (off to the side, or too far to cover a pixel centre) isn't
            // walked: scripts keep reading its last layout (its canvas
            // doesn't depend on the camera).
            if let Target::Surface { tl, tr, bl } = root.target {
                if clip != Rect::EVERYTHING && !surface_in_view(&view_proj, rect, ctx.pixels_per_point(), tl, tr, bl) {
                    // (its entries from its last walk stay in `layout`)
                    rustudio_core::bench::add("gui_unseen", 0.0, 1);
                    continue;
                }
            }
            if !inp.playing && clip != Rect::EVERYTHING {
                if let Target::Billboard(center, _) = root.target {
                    let projected = Rect::from_center_size(center, canvas_rect.size());
                    if !projected.expand(1.0 / ctx.pixels_per_point()).intersects(rect) {
                        rustudio_core::bench::add("gui_unseen", 0.0, 1);
                        continue;
                    }
                }
            }
            // A ScreenGui nothing touched since it was walked is drawn from
            // what that walk made.
            // A GUI nothing touched since it was walked is drawn from what
            // that walk made: a ScreenGui's screen triangles as they are, a
            // SurfaceGui's / BillboardGui's canvas triangles projected again.
            let screen_root = matches!(root.target, Target::Screen { .. });
            let key = {
                let (ox, oy, sc, kind) = match root.target {
                    Target::Screen { origin: o, scale } => (o.x, o.y, scale, 0.0),
                    Target::Surface { .. } => (0.0, 0.0, 1.0, 1.0),
                    Target::Billboard(..) => (0.0, 0.0, 1.0, 2.0),
                };
                [
                    ox, oy, root.canvas[0], root.canvas[1], root.abs_offset[0], root.abs_offset[1],
                    clip.min.x, clip.min.y, clip.max.x, clip.max.y, ctx.pixels_per_point(),
                    global_z as u32 as f32, kind, sc,
                ]
                .map(f32::to_bits)
            };
            // (RUSTUDIO_GUI_CACHE_VERIFY: walk it anyway and compare)
            if !verify && matches!(root.target, Target::Billboard(..)) {
                self.reuse_billboard_canvas(g, key);
            }
            let mut kept: Option<RootCache> = None;
            let mut reuse: Option<RootCache> = None;
            if let Some(c) = self.cache.get(&g).filter(|c| c.key == key) {
                // (its ViewportFrames' images are the renderer's, updated in
                // place: kept unless one got a new texture)
                let vfs_ok = c.vfs.iter().all(|v| {
                    let now = self.vf_tex.get(v).filter(|t| Some(&t.1) == self.vf_size.get(v)).map(|t| t.0);
                    self.vf_walked.get(v).is_some_and(|w| *w == now && now.is_some())
                });
                if vfs_ok {
                    self.vf_live.extend(c.vfs.iter().copied());
                    if let std::collections::hash_map::Entry::Vacant(entry) = self.layout_from.entry(g) {
                        if let Some(boxes) = self.root_boxes.get(&g) {
                            self.layout.extend(boxes.iter().copied());
                            entry.insert(boxes.iter().map(|(r, _)| *r).collect());
                            self.layout_changed = true;
                        }
                    }
                }
                if vfs_ok && verify {
                    kept = self.cache.remove(&g);
                } else if vfs_ok && screen_root {
                    let c = self.cache.get(&g).unwrap();
                    out.extend(c.shapes.iter().cloned());
                    self.hits.extend(c.hits.iter().cloned());
                    crate::runtime::domains::services::perf::draw(crate::runtime::domains::services::perf::UI2D, c.ui2d.0, c.ui2d.1);
                    cached_roots += 1;
                    continue;
                } else if vfs_ok {
                    reuse = self.cache.remove(&g);
                    cached_roots += 1;
                }
            }
            let (target, canvas) = (root.target, root.canvas);
            // World GUIs go to the renderer's pass (depth-tested, lit and
            // tone-mapped with the scene, as Studio's); AlwaysOnTop ones and
            // ScreenGuis to egui over the view (Studio draws AlwaysOnTop
            // colours as they are: tools/fidelity gui-depth).
            let world = !matches!(target, Target::Screen { .. }) && !root.on_top;
            let light = root.light;
            // A canvas point's reverse-Z depth (SurfaceGui: its world point;
            // BillboardGui: its anchor's).
            // (and its distance from the camera, for fog).
            // (a world point's)
            let depth_at = |w: Vec3| -> (f32, f32) {
                let c = view_proj_rz * w.extend(1.0);
                let dist = (w - inp.cam.pos).length();
                (if c.w <= 1e-6 { 1.0 } else { c.z / c.w }, dist)
            };
            // A SurfaceGui canvas point's world point.
            let surface_point = |p: Pos2| -> Option<Vec3> {
                let Target::Surface { tl, tr, bl } = target else {
                    return None;
                };
                let (u, v) = (p.x / canvas[0].max(1.0), p.y / canvas[1].max(1.0));
                Some(tl + (tr - tl) * u + (bl - tl) * v)
            };
            let depth_of = |p: Pos2| -> (f32, f32) {
                let w = match target {
                    Target::Surface { .. } => surface_point(p).expect("a surface"),
                    Target::Billboard(_, at) => at,
                    Target::Screen { .. } => return (1.0, 0.0),
                };
                depth_at(w)
            };
            // A world point's screen position and clip-space w.
            let project_w = |world: Vec3| -> Option<(Pos2, f32)> {
                let clip = view_proj * world.extend(1.0);
                if clip.w <= 1e-4 {
                    return None;
                }
                let ndc = clip.truncate() / clip.w;
                Some((
                    Pos2::new(
                        rect.min.x + (ndc.x + 1.0) * 0.5 * rect.width(),
                        rect.min.y + (1.0 - ndc.y) * 0.5 * rect.height(),
                    ),
                    clip.w,
                ))
            };
            let project = |world: Vec3| project_w(world).map(|(p, _)| p);
            // SurfaceGuis: a canvas point's screen position and w.
            let surface = |p: Pos2| -> Option<(Pos2, f32)> { project_w(surface_point(p)?) };
            let billboard_origin = match target {
                Target::Billboard(center, _) => center - egui::vec2(canvas[0] * 0.5, canvas[1] * 0.5),
                _ => Pos2::ZERO,
            };
            let map = |p: Pos2| -> Option<Pos2> {
                match target {
                    Target::Screen { origin: o, scale } => Some(o + p.to_vec2() * scale),
                    Target::Billboard(..) => Some(billboard_origin + p.to_vec2()),
                    Target::Surface { .. } => project(surface_point(p)?),
                }
            };
            let perspective = matches!(target, Target::Surface { .. });
            let ppp = ctx.pixels_per_point();
            // Whether an item can colour any pixel of the view, in two
            // halves: its bounds (turned, clipped) in the canvas, kept with
            // its triangles (None: nothing to draw)...
            let canvas_bounds = |it: &walk::Item| -> Option<Rect> {
                // (+ the tessellator's feathering, 1 / ppp canvas units)
                let b = it.shape.visual_bounding_rect();
                if !b.is_positive() {
                    return None;
                }
                let b = b.expand(1.0 / ppp);
                let c = [b.left_top(), b.right_top(), b.right_bottom(), b.left_bottom()]
                    .map(|p| it.aff.apply(p));
                let mut b = Rect::from_points(&c);
                if it.clip != Rect::EVERYTHING {
                    b = b.intersect(it.clip);
                    if !b.is_positive() {
                        return None;
                    }
                }
                Some(b)
            };
            // ... and, each frame, those bounds on screen must overlap the
            // view and hold a pixel centre (the GUI pass has no MSAA, so a
            // triangle with none draws nothing). Unknown (behind the
            // camera) counts as yes.
            let on_screen = |b: Rect| -> bool {
                let mut s = Rect::NOTHING;
                for p in [b.left_top(), b.right_top(), b.right_bottom(), b.left_bottom()] {
                    match map(p) {
                        Some(q) => s.extend_with(q),
                        None => return true,
                    }
                }
                let s = s.intersect(rect);
                // A pixel centre (i + 0.5) / ppp inside on both axes.
                s.is_positive() && contains_pixel_center(s.min.x, s.max.x, ppp)
                    && contains_pixel_center(s.min.y, s.max.y, ppp)
            };
            let (out_from, hits_from) = (out.len(), self.hits.len());
            // The walk and the canvas triangles (or the kept ones).
            self.text_fit.set_screen(screen_root);
            let (citems, lhits) = match reuse.as_mut() {
                Some(c) => (std::mem::take(&mut c.citems), std::mem::take(&mut c.lhits)),
                None => {
                    self.cache.remove(&g);
                    self.no_cache = None;
                    self.walk_vfs.clear();
                    self.walk_reads.clear();
                    self.walk_kids.clear();
                    // Its old entries make way for what this walk writes.
                    for r in self.layout_from.remove(&g).unwrap_or_default() {
                        if r != g {
                            self.layout.remove(&r);
                        }
                    }
                    let walk_scope = rustudio_core::bench::scope("gui_walk");
                    let mut w = Walk {
                        gui: self,
                        ctx,
                        input: &mut inp,
                        items: Vec::new(),
                        hits: Vec::new(),
                        seq: 0,
                        boxes: Vec::new(),
                        global_z,
                        abs_offset: root.abs_offset,
                        screen: match root.target {
                            Target::Screen { origin: p, .. } => Some(p),
                            _ => None,
                        },
                        cur: Ref::none(),
                        rec: Vec::new(),
                        replaying: 0,
                        table_cells: HashMap::new(),
                    };
                    // A UIScale under the GUI itself scales offsets and text, not
                    // the canvas (Studio: RoundResultsGui at 1.5 keeps its
                    // full-screen Background, labels 1.5x, still centred).
                    let root_scale = root_ui_scale(d, g);
                    w.children(
                        g,
                        padded(d, g, canvas_rect, root_scale),
                        Down {
                            aff: Aff::ID,
                            clip,
                            alpha: 1.0,
                            tint: [1.0, 1.0, 1.0],
                            scale: root_scale,
                            z: 0,
                            turn: 0.0,
                            interactable: true,
                            scroll_ancestor: None,
                        },
                    );
                    drop(walk_scope);
                    let _mesh_scope = rustudio_core::bench::scope("gui_mesh");
                    let mut items = std::mem::take(&mut w.items);
                    let mut hits = std::mem::take(&mut w.hits);
                    let boxes = std::mem::take(&mut w.boxes);
                    if verify {
                        // The same walk without memos must give the same.
                        let saved = (self.no_cache, self.walk_reads.len(), self.walk_kids.len(), self.walk_vfs.len());
                        self.memo_off = true;
                        let mut w = Walk {
                            gui: self,
                            ctx,
                            input: &mut inp,
                            items: Vec::new(),
                            hits: Vec::new(),
                            seq: 0,
                            boxes: Vec::new(),
                            global_z,
                            abs_offset: root.abs_offset,
                            screen: match root.target {
                                Target::Screen { origin: p, .. } => Some(p),
                                _ => None,
                            },
                            cur: Ref::none(),
                            rec: Vec::new(),
                            replaying: 0,
                            table_cells: HashMap::new(),
                        };
                        w.children(g, padded(d, g, canvas_rect, root_ui_scale(d, g)), Down { aff: Aff::ID, clip, alpha: 1.0, tint: [1.0, 1.0, 1.0], scale: root_ui_scale(d, g), z: 0, turn: 0.0, interactable: true, scroll_ancestor: None });
                        let (items2, hits2, boxes2) = (std::mem::take(&mut w.items), std::mem::take(&mut w.hits), std::mem::take(&mut w.boxes));
                        self.memo_off = false;
                        self.no_cache = saved.0;
                        self.walk_reads.truncate(saved.1);
                        self.walk_kids.truncate(saved.2);
                        self.walk_vfs.truncate(saved.3);
                        let tess_of = |tess: &mut Tessellator, it: &walk::Item| {
                            let mut m = Mesh::default();
                            tess.tessellate_shape(it.shape.clone(), &mut m);
                            (m.vertices.iter().map(|v| (v.pos, v.uv, v.color)).collect::<Vec<_>>(), m.indices, m.texture_id)
                        };
                        let mut bad: Option<String> = None;
                        if items.len() != items2.len() {
                            bad = Some(format!("{} / {} items", items.len(), items2.len()));
                        } else {
                            let tess_ref = tess.get_or_insert_with(|| {
                                Tessellator::new(
                                    ctx.pixels_per_point(),
                                    TessellationOptions::default(),
                                    ctx.fonts(|f| f.font_image_size()),
                                    Vec::new(),
                                )
                            });
                            for (i, (a, b)) in items.iter().zip(&items2).enumerate() {
                                if a.z != b.z || a.seq != b.seq || a.clip != b.clip || !a.aff.same(&b.aff) || tess_of(tess_ref, a) != tess_of(tess_ref, b) {
                                    let path = |r: Ref| {
                                        let mut n = Vec::new();
                                        let mut c = r;
                                        while let Some(i) = d.dom.get_by_ref(c) {
                                            if c == g || n.len() > 8 {
                                                break;
                                            }
                                            n.push(i.name.clone());
                                            c = i.parent();
                                        }
                                        n.reverse();
                                        n.join(".")
                                    };
                                    let (ta, tb) = (tess_of(tess_ref, a), tess_of(tess_ref, b));
                                    bad = Some(format!(
                                        "item {i} by {} / {}: z {} {} seq {} {} clip {:?} {:?} verts {:?} / {:?}",
                                        path(a.by), path(b.by), a.z, b.z, a.seq, b.seq, a.clip, b.clip,
                                        &ta.0[..ta.0.len().min(4)], &tb.0[..tb.0.len().min(4)]
                                    ));
                                    break;
                                }
                            }
                        }
                        let same_hit = |a: &walk::LocalHit, b: &walk::LocalHit| a.r == b.r && a.rect == b.rect && a.clip == b.clip && a.sink == b.sink && a.button == b.button && a.painted == b.painted && a.aff.same(&b.aff) && a.scroll_ancestor == b.scroll_ancestor && a.scrollbar == b.scrollbar;
                        if bad.is_none() && (hits.len() != hits2.len() || !hits.iter().zip(&hits2).all(|(a, b)| same_hit(a, b))) {
                            bad = Some(format!("hits {} / {}", hits.len(), hits2.len()));
                        }
                        if bad.is_none() && boxes != boxes2 {
                            bad = Some(format!("boxes {} / {}", boxes.len(), boxes2.len()));
                        }
                        rustudio_core::bench::add(if bad.is_none() { "gui_verify_memo_same" } else { "gui_verify_memo_differ" }, 0.0, 1);
                        if let Some(b) = bad {
                            eprintln!("[guiverify] {}: memo walk differs from a full walk: {b}", name_of(d, g));
                        }
                    }
                    self.layout_from.insert(g, boxes.iter().map(|b| b.0).collect());
                    if self.root_boxes.get(&g) != Some(&boxes) {
                        self.layout_changed = true;
                    }
                    self.root_boxes.insert(g, boxes);
                    // (what it read: for the marks that drop kept output)
                    self.cache_own(g);
                    if global_z {
                        items.sort_by_key(|i| (i.z, i.seq));
                        hits.sort_by_key(|h| (h.z, h.seq));
                    }
                    let _tess = rustudio_core::bench::scope("gui_tessellate");
                    let mut citems = Vec::with_capacity(items.len());
                    for it in &items {
                        let kept = it.tess.get_or_init(|| {
                            let b = canvas_bounds(it)?;
                            let mut mesh = Mesh::default();
                            let tess_ref = tess.get_or_insert_with(|| {
                                Tessellator::new(
                                    ctx.pixels_per_point(),
                                    TessellationOptions::default(),
                                    ctx.fonts(|f| f.font_image_size()),
                                    Vec::new(),
                                )
                            });
                            tess_ref.tessellate_shape(it.shape.clone(), &mut mesh);
                            if mesh.is_empty() {
                                return None;
                            }
                            if !it.aff.is_id() {
                                for v in &mut mesh.vertices {
                                    v.pos = it.aff.apply(v.pos);
                                }
                            }
                            if it.clip != Rect::EVERYTHING {
                                mesh = clip_mesh(mesh, it.clip);
                            }
                            Some((b, Arc::new(mesh)))
                        });
                        let Some((b, mesh)) = kept else { continue };
                        // (a ScreenGui's view test needs no camera: done now)
                        if screen_root && !on_screen(*b) {
                            continue;
                        }
                        citems.push((*b, mesh.clone()));
                    }
                    (citems, hits)
                }
            };
            let project_scope = (!citems.is_empty()).then(|| rustudio_core::bench::scope("gui_project_mesh"));
            let mut ui2d = (0u64, 0u64);
            let mut last_texture = None;
            let mut n_in = 0;
            let mut n_out = 0;
            let billboard_depth = match target {
                Target::Billboard(..) if world => Some(depth_of(Pos2::ZERO)),
                _ => None,
            };
            let mut projected: Vec<Pos2> = Vec::new();
            let mut world_part: Vec<rustudio_render::world_gui::GuiBatch> = Vec::new();
            // (world SurfaceGuis: reprojected by `SurfaceView::project`
            // after the loop, the same arithmetic)
            let surface_items: &[(Rect, Arc<Mesh>)] = if let (true, true, Target::Surface { tl, tr, bl }) = (perspective, world, target) {
                world_parts.push(WorldPart::Job(surface_jobs.len()));
                surface_jobs.push(SurfaceJob { tl, tr, bl, canvas, light, items: citems.clone() });
                &[]
            } else {
                &citems
            };
            for (bounds, retained) in surface_items {
                if !screen_root && !on_screen(*bounds) {
                    continue;
                }
                n_in += retained.indices.len() as u64 / 3;
                let subdivided;
                // (the vertices' screen positions when subdivide already
                // projected them for its test)
                projected.clear();
                let mesh = if perspective {
                    subdivided = subdivide(retained, mech::GUI_SURFACE_AFFINE_ERR_PX, rect, &surface, &mut projected);
                    subdivided.as_ref()
                } else {
                    retained.as_ref()
                };
                let projected = (projected.len() == mesh.vertices.len()).then_some(projected.as_slice());
                n_out += mesh.indices.len() as u64 / 3;
                if mesh.is_empty() {
                    continue;
                }
                if world {
                    let width = rect.width().max(1.0);
                    let height = rect.height().max(1.0);
                    let vertex = |v: &Vertex, p: Pos2, (depth, dist)| rustudio_render::world_gui::GuiVertex {
                        ndc: [
                            (p.x - rect.min.x) / width * 2.0 - 1.0,
                            1.0 - (p.y - rect.min.y) / height * 2.0,
                        ],
                        depth,
                        uv: [v.uv.x, v.uv.y],
                        color: v.color.to_array(),
                        light: [light; 3],
                        dist,
                        alpha_mul: 1.0,
                        ..Default::default()
                    };
                    if let Some(depth) = billboard_depth {
                        // All triangles share the billboard's translation and depth.
                        let verts = mesh.vertices.iter().map(|v| {
                            vertex(v, billboard_origin + v.pos.to_vec2(), depth)
                        });
                        rustudio_render::world_gui::push(&mut world_part, mesh.texture_id, verts, &mesh.indices);
                    } else {
                        let verts: Option<Vec<_>> = mesh.vertices.iter().enumerate().map(|(i, v)| {
                            let p = match projected {
                                Some(p) => p[i],
                                None => map(v.pos)?,
                            };
                            Some(vertex(v, p, depth_of(v.pos)))
                        }).collect();
                        if let Some(verts) = verts {
                            rustudio_render::world_gui::push(&mut world_part, mesh.texture_id, verts, &mesh.indices);
                        }
                    }
                } else {
                    // Screen roots are already clipped to the canvas. Retain one
                    // mesh per consecutive texture run, preserving alpha order.
                    if let Target::Screen { origin, scale } = target {
                        if out.len() > out_from {
                            if let Some(Shape::Mesh(last)) = out.last_mut() {
                                if last.texture_id == mesh.texture_id {
                                    let last = Arc::make_mut(last);
                                    let offset = last.vertices.len() as u32;
                                    last.indices.extend(mesh.indices.iter().map(|i| offset + i));
                                    last.vertices.extend(mesh.vertices.iter().map(|vertex| Vertex {
                                        pos: origin + vertex.pos.to_vec2() * scale,
                                        ..*vertex
                                    }));
                                    ui2d.1 += (mesh.indices.len() / 3) as u64;
                                    continue;
                                }
                            }
                        }
                    }
                    let mut mesh = mesh.clone();
                    if !mesh.vertices.iter_mut().all(|v| {
                        if let Some(p) = map(v.pos) {
                            v.pos = p;
                            true
                        } else {
                            false
                        }
                    }) {
                        continue;
                    }
                    ui2d.1 += (mesh.indices.len() / 3) as u64;
                    ui2d.0 += (last_texture.replace(mesh.texture_id) != Some(mesh.texture_id)) as u64;
                    out.push(Shape::Mesh(mesh.into()));
                }
            }
            if ui2d.0 > 0 {
                crate::runtime::domains::services::perf::draw(crate::runtime::domains::services::perf::UI2D, ui2d.0, ui2d.1);
            }
            if !world_part.is_empty() {
                world_parts.push(WorldPart::Batches(world_part));
            }
            triangle_counts[perspective as usize] += n_in;
            triangle_counts[2] += n_out;
            drop(project_scope);
            let hit_scope = (!lhits.is_empty()).then(|| rustudio_core::bench::scope("gui_project_hits"));
            let max_w = rect.width() * 0.95;
            let max_h = rect.height() * 0.95;
            for h in if !inp.playing || root_active { &lhits[..] } else { &[] } {
                let corners = [
                    h.rect.left_top(),
                    h.rect.right_top(),
                    h.rect.right_bottom(),
                    h.rect.left_bottom(),
                ]
                .map(|p| h.aff.apply(p));
                let project_quad = |[a, b, c, d]: [Pos2; 4]| Some([map(a)?, map(b)?, map(c)?, map(d)?]);
                let Some(quad) = project_quad(corners) else { continue };
                let clip = h.clip.and_then(|c| {
                    project_quad([c.left_top(), c.right_top(), c.right_bottom(), c.left_bottom()])
                });
                let opaque_core = if root.is_core && (h.painted || h.scrolling) && h.scrollbar.is_none() {
                    let visible = boolp(d, h.r, "Visible", true);
                    let bg_alpha = (1.0 - num(d, h.r, "BackgroundTransparency", 0.0)).clamp(0.0, 1.0);
                    if visible && (h.scrolling || bg_alpha > 0.01) {
                        let (mut min_x, mut max_x) = (f32::MAX, f32::MIN);
                        let (mut min_y, mut max_y) = (f32::MAX, f32::MIN);
                        for q in quad {
                            min_x = min_x.min(q.x);
                            max_x = max_x.max(q.x);
                            min_y = min_y.min(q.y);
                            max_y = max_y.max(q.y);
                        }
                        !(max_x - min_x >= max_w && max_y - min_y >= max_h)
                    } else {
                        false
                    }
                } else {
                    false
                };
                self.hits.push(Hit {
                    r: h.r,
                    quad,
                    clip,
                    button: h.button,
                    textbox: h.textbox,
                    sink: h.sink,
                    active: h.active,
                    scrolling: h.scrolling,
                    scroll_ancestor: h.scroll_ancestor,
                    page_layout: h.page_layout,
                    drag: h.drag,
                    painted: h.painted,
                    scrollbar: h.scrollbar,
                    opaque_core,
                });
            }
            hits_dirty = true;
            drop(hit_scope);
            if let Some(mut c) = reuse {
                // (drawn from what was kept: keep it)
                c.citems = citems;
                c.lhits = lhits;
                self.cache.insert(g, c);
                continue;
            }
            if let Some(k) = kept.take() {
                self.cache_verify(d, g, &k, screen_root, &out[out_from..], &self.hits[hits_from..], &citems, &lhits);
            }
            if self.no_cache.is_none() {
                let (shapes, hits) = if screen_root {
                    (out[out_from..].to_vec(), self.hits[hits_from..].to_vec())
                } else {
                    (Vec::new(), Vec::new())
                };
                let (citems, lhits) = if screen_root { (Vec::new(), Vec::new()) } else { (citems, lhits) };
                self.cache.insert(
                    g,
                    RootCache {
                        key,
                        shapes,
                        hits,
                        ui2d,
                        vfs: std::mem::take(&mut self.walk_vfs),
                        citems,
                        lhits,
                    },
                );
            } else {
                rustudio_core::bench::add("gui_uncached", 0.0, 1);
            }
            if why_on {
                eprintln!(
                    "[guiwhy] {} walked: {}",
                    name_of(d, g),
                    match (self.no_cache, self.cache_why.remove(&g)) {
                        (Some(v), _) => format!("kept out: {v}"),
                        (_, Some(w)) => w,
                        _ => "new or view changed".to_string(),
                    }
                );
            }
        }
        if hits_dirty || cur_roots != self.last_drawn_roots {
            self.last_drawn_roots = cur_roots;
            self.hits_gen = self.hits_gen.wrapping_add(1);
        }
        // The world SurfaceGuis' triangles, then every world root's in order.
        {
            let _p = (!surface_jobs.is_empty()).then(|| rustudio_core::bench::scope("gui_project_surfaces"));
            let mut done = surface_view.project_all(&surface_jobs);
            for o in &done {
                triangle_counts[1] += o.n_in;
                triangle_counts[2] += o.n_out;
            }
            for part in world_parts {
                let batches = match part {
                    WorldPart::Batches(b) => b,
                    WorldPart::Job(i) => std::mem::take(&mut done[i].batches),
                };
                for b in batches {
                    let Some(texture) = b.texture else { continue };
                    rustudio_render::world_gui::push(&mut self.world_batches, texture, b.vertices, &b.indices);
                }
            }
        }
        // (RUSTUDIO_GUI_BATCH_HASH: print a hash of the frame's world GUI
        // triangles, to compare builds frame by frame without the 3D view)
        static BATCH_HASH: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *BATCH_HASH.get_or_init(|| std::env::var_os("RUSTUDIO_GUI_BATCH_HASH").is_some()) {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for b in &self.world_batches {
                b.texture.hash(&mut h);
                for v in &b.vertices {
                    for f in v.ndc.iter().chain([&v.depth]).chain(&v.uv).chain(&v.light).chain([&v.dist]) {
                        f.to_bits().hash(&mut h);
                    }
                    v.color.hash(&mut h);
                }
                b.indices.hash(&mut h);
            }
            eprintln!("[guihash] {} {}", self.world_batches.iter().map(|b| b.indices.len()).sum::<usize>(), h.finish());
        }
        let deferred = self.text_fit.take_deferred();
        if deferred > 0 {
            rustudio_core::bench::add("gui_text_deferred", 0.0, deferred);
            ctx.request_repaint();
        }
        rustudio_core::bench::add("gui_cached", 0.0, cached_roots);
        for (name, count) in ["gui_tris_flat", "gui_tris_surface_in", "gui_tris_out"].into_iter().zip(triangle_counts) {
            rustudio_core::bench::add(name, 0.0, count);
        }
        // GUIs drawn last frame and not now: their entries go.
        let was = std::mem::take(&mut self.layout_roots);
        let now: rustc_hash::FxHashSet<Ref> = drawn_roots.iter().copied().collect();
        let mut gone: rustc_hash::FxHashSet<Ref> = Default::default();
        for g in was.iter().filter(|g| !now.contains(*g) && gone.insert(**g)) {
            for r in self.layout_from.remove(g).unwrap_or_default() {
                self.layout.remove(&r);
            }
            self.layout.remove(g);
            self.layout_changed = true;
        }
        if debug_env(DebugEnv::Verify) || debug_env(DebugEnv::LayoutVerify) {
            // The layout as a fresh frame would write it.
            let mut fresh: HashMap<Ref, GuiBox> = HashMap::new();
            for g in &drawn_roots {
                for (r, b) in self.root_boxes.get(g).into_iter().flatten() {
                    fresh.insert(*r, *b);
                }
            }
            for g in &drawn_roots {
                if let Some(b) = self.layout.get(g) {
                    fresh.insert(*g, *b);
                }
            }
            let same = fresh == self.layout;
            rustudio_core::bench::add(if same { "gui_verify_layout_same" } else { "gui_verify_layout_differ" }, 0.0, 1);
            if !same {
                eprintln!("[guiverify] layout: {} kept, {} fresh", self.layout.len(), fresh.len());
            }
        }
        self.layout_roots = drawn_roots;
        rustudio_core::bench::add("gui_memo_hit", 0.0, std::mem::take(&mut self.memo_hits));
        rustudio_core::bench::add("gui_memo_walk", 0.0, std::mem::take(&mut self.memo_walks));
        self.drawn = out.len();
        if rustudio_core::profiler::active() {
            use rustudio_core::profiler::{counter, Cat};
            counter("GUI items drawn", Cat::Gui, out.len() as f64);
            counter("GUI layers", Cat::Gui, self.layout_roots.len() as f64);
        }
        let _paint = rustudio_core::bench::scope("gui_paint");
        let clipped = painter.with_clip_rect(rect);
        // (RUSTUDIO_GUI_BLACK_BG: ScreenGuis over black, to compare GUI
        // captures without the 3D view's frame-to-frame differences)
        if debug_env(DebugEnv::BlackBg) {
            clipped.rect_filled(rect, 0.0, Color32::BLACK);
        }
        clipped.extend(out);
    }

    /// Pointer over the viewport: hover, clicks and the wheel. Queues events;
    /// returns true when the GUI took the input (no 3D picking or clicks).
    /// Some GUI object has the pointer over it (MouseEnter without a Leave yet).
    pub fn has_hover(&self) -> bool {
        !self.hovered.is_empty()
    }

    /// Pointer is currently over a GUI object that sinks clicks (`Active`, button, or TextBox).
    pub fn pointer_over_sink(&self) -> bool {
        self.last_over_sink
    }

    pub fn pointer_layer_ok(&self, ctx: &egui::Context, resp_layer: egui::LayerId, p: Pos2) -> bool {
        ctx.layer_id_at(p).is_none_or(|l| {
            l == resp_layer
                || (resp_layer.order == egui::Order::Background && l.order == egui::Order::Background)
                || (self.pass_through_layers.contains(&l) && self.core_hit_at(p).is_some())
        })
    }

    pub fn core_hit_at(&self, p: Pos2) -> Option<Ref> {
        self.hits
            .iter()
            .rev()
            .find(|h| {
                (h.painted || h.button || h.textbox || h.sink)
                    && point_in_quad(&h.quad, p)
                    && h.clip.is_none_or(|c| point_in_quad(&c, p))
            })
            .map(|h| h.r)
    }

    /// The last frame's mouse wheel was consumed by a GUI object.
    pub fn wheel_sunk(&self) -> bool {
        self.last_wheel_sunk
    }

    /// Whether a mouse wheel at screen point `p` lands on a GUI object that
    /// consumes scroll / pointer input (an Active/sink object, ScrollingFrame, or UIPageLayout).
    pub fn sinks_wheel_at(&self, p: Pos2) -> bool {
        self.hits.iter().rev().any(|h| {
            (h.sink || h.scrolling || h.scroll_ancestor.is_some() || h.page_layout.is_some())
                && point_in_quad(&h.quad, p)
                && h.clip.is_none_or(|c| point_in_quad(&c, p))
        })
    }

    /// Whether `pos` lands on an interactive GUI control (`sink` or `ScrollingFrame`)
    /// or a visible, painted, non-fullscreen `CoreGui` panel with `bg_alpha > 0.01`.
    pub fn has_interactive_or_opaque_core_at(&self, pos: egui::Pos2) -> bool {
        self.hits.iter().rev().any(|h| {
            if !(point_in_quad(&h.quad, pos) && h.clip.is_none_or(|c| point_in_quad(&c, pos))) {
                return false;
            }
            if h.button || h.textbox || h.scrollbar.is_some() || h.drag || h.scrolling || h.sink {
                return true;
            }
            (h.painted || h.scrolling) && h.opaque_core
        })
    }

    /// A drag from elsewhere (Explorer instances) let go at `p` over this
    /// plugin GUI: nothing here was pressed, so only the top object that
    /// takes clicks hears MouseButton1Up (a button) and InputEnded
    /// (MouseButton1); no Click or Activated (Studio 0.747,
    /// checks/plugins/ref/captures/xdrag.txt S1, S4).
    pub fn drop_release(&mut self, p: Pos2, rect: Rect) {
        let Some(t) = self
            .hits
            .iter()
            .rev()
            .find(|h| h.sink && point_in_quad(&h.quad, p) && h.clip.is_none_or(|c| point_in_quad(&c, p)))
            .cloned()
        else {
            return;
        };
        let inset = self.input_inset.unwrap_or(mech::GUI_TOP_INSET);
        let scale = self.core_scale();
        let (x, y) = ((p.x - rect.left()) / scale, (p.y - rect.top() - inset) / scale);
        if t.button {
            self.events.push(GuiEvent::Fire(t.r, "MouseButton1Up", vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)]));
        }
        self.events.push(GuiEvent::Fire(t.r, "InputEnded", vec![GuiArg::Input { button: 1, began: false, x, y }]));
    }

    /// Fingers on the game's GUIs (the input layer's game fingers,
    /// src/touch_input.rs; the mouse path in `input` never sees them).
    /// Each finger is one InputObject (UserInputType.Touch) for its life:
    /// what is under it hears InputBegan / InputChanged / InputEnded with
    /// it and MouseEnter / MouseMoved / MouseLeave as it would the mouse;
    /// a button it lands on MouseButton1Down, and the lift on that button
    /// MouseButton1Up, MouseButton1Click and Activated (Roblox: Activated
    /// only when the button is Active; an Active = false button clicks but
    /// doesn't take the finger from the world or the input actions, which
    /// the PlayerModule's thumbstick frame relies on). A quick, still
    /// finger is a TouchTap on what it touched. Returns each event for
    /// UserInputService and the input action system (play.rs), in order.
    pub fn touch_input(&mut self, touches: &[GuiTouch], rect: Rect) -> Vec<TouchOut> {
        use crate::gui::{TouchFinger, TouchState};
        let inset = self.input_inset.unwrap_or(mech::GUI_TOP_INSET);
        let emulated = self.input_inset.is_none() && Self::device_emulator_enabled();
        let active_rect = if emulated {
            Self::active_screen_rect(rect, true)
        } else {
            rect
        };
        let scale = if emulated {
            Self::active_display_scale(rect, true)
        } else {
            self.core_scale()
        };
        let gui_xy = |p: Pos2| {
            if emulated {
                ((p.x - active_rect.left()) / scale, (p.y - active_rect.top()) / scale - inset)
            } else {
                ((p.x - active_rect.left()) / scale, (p.y - active_rect.top() - inset) / scale)
            }
        };
        let mut out = Vec::with_capacity(touches.len());
        for t in touches {
            let (x, y) = gui_xy(t.pos);
            let all_under: Vec<Hit> = self
                .hits
                .iter()
                .filter(|h| h.scrollbar.is_none() && point_in_quad(&h.quad, t.pos) && h.clip.is_none_or(|c| point_in_quad(&c, t.pos)))
                .cloned()
                .collect();
            // Occlusion barrier: a non-scrolling modal Active Frame or TextBox (such as
            // SettingsHub) blocks touches from leaking through to buttons behind it (like
            // TouchGui.JumpButton), without slicing off ancestor ScrollingFrames or buttons.
            let occlude_idx = all_under
                .iter()
                .rposition(|h| h.textbox || (h.active && !h.button && !h.scrolling))
                .unwrap_or(0);
            // Only occlude behind a modal non-button Active frame if there isn't a
            // direct parent GuiButton right below a decorative Active child label.
            let under: Vec<Hit> = all_under[occlude_idx..].to_vec();
            let now: HashSet<Ref> = under.iter().map(|h| h.r).collect();
            let input = |state: TouchState, dx: f32, dy: f32| GuiArg::Touch { id: t.id, state, x, y, dx, dy };
            match t.state {
                TouchState::Begin => {
                    let sb_hit = self
                        .hits
                        .iter()
                        .rev()
                        .find(|h| h.scrollbar.is_some() && point_in_quad(&h.quad, t.pos) && h.clip.is_none_or(|c| point_in_quad(&c, t.pos)))
                        .cloned();
                    let max_w = active_rect.width() * 0.95;
                    let max_h = active_rect.height() * 0.95;
                    let is_visible_ui = |h: &Hit| -> bool {
                        if !h.painted {
                            return false;
                        }
                        let (mut min_x, mut max_x) = (f32::MAX, f32::MIN);
                        let (mut min_y, mut max_y) = (f32::MAX, f32::MIN);
                        for q in h.quad {
                            min_x = min_x.min(q.x);
                            max_x = max_x.max(q.x);
                            min_y = min_y.min(q.y);
                            max_y = max_y.max(q.y);
                        }
                        !(max_x - min_x >= max_w && max_y - min_y >= max_h)
                    };
                    let top_sink = under
                        .iter()
                        .rev()
                        .find(|h| {
                            h.textbox
                                || h.active
                                || h.drag
                                || h.scrolling
                                || h.scroll_ancestor.is_some()
                                || h.opaque_core
                                || is_visible_ui(h)
                        })
                        .cloned();
                    let top_press = under
                        .iter()
                        .rev()
                        .find(|h| h.sink && (h.button || h.textbox))
                        .or_else(|| under.iter().rev().find(|h| h.textbox || h.active || h.button || h.drag))
                        .cloned();
                    // A finger anywhere else ends text editing (unless IME is mid-resize settle).
                    if !crate::touch_input::is_ime_resizing() {
                    if let Some(f) = self.focus.filter(|f| sb_hit.is_some() || top_press.as_ref().is_none_or(|t| t.r != *f)) {
                        let mut sh = super::share();
                        sh.focus_events.push((f, false, false, Some((1, x, y))));
                        sh.focus = None;
                        sh.tb_cursor.insert(f, -1);
                        sh.tb_sel.insert(f, -1);
                        self.focus = None;
                        self.tb_cursor = -1;
                        self.tb_sel = -1;
                        self.tb_selecting = None;
                        self.tb_held_key = None;
                    }
                    }
                    let now_t = std::time::Instant::now();
                    if let Some(ref sh_hit) = sb_hit {
                        if let Some(sb) = sh_hit.scrollbar {
                            let drag = Self::start_scrollbar_drag(sh_hit, sb, t.pos);
                            self.events.push(GuiEvent::ScrollDrag(sh_hit.r, [0.0, 0.0]));
                            self.touch_fingers.insert(
                                t.id,
                                TouchFinger {
                                    x,
                                    y,
                                    start: (x, y),
                                    since: now_t,
                                    sunk: true,
                                    pressed: None,
                                    under: HashSet::new(),
                                    began_on: Vec::new(),
                                    scroll: None,
                                    scrolled: true,
                                    scrollbar_drag: Some(drag),
                                    dragging: None,
                                    speed: (0.0, 0.0),
                                    moved_at: now_t,
                                },
                            );
                            out.push(TouchOut { id: t.id, state: t.state, x, y, dx: 0.0, dy: 0.0, sunk: true, began_on: Vec::new() });
                            continue;
                        }
                    }
                    for h in &under {
                        self.events.push(GuiEvent::Fire(h.r, "MouseEnter", vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)]));
                        self.events.push(GuiEvent::Fire(h.r, "InputBegan", vec![input(TouchState::Begin, 0.0, 0.0)]));
                    }
                    let mut pressed = None;
                    if let Some(top) = &top_press {
                        if top.button {
                            self.events.push(GuiEvent::GuiStateChanged(top.r));
                            self.events.push(GuiEvent::Fire(top.r, "MouseButton1Down", vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)]));
                            pressed = Some(top.r);
                            super::share().pressed = Some(top.r);
                        }
                        if top.textbox {
                            let caret = self.textbox_pos_from_screen(top.r, t.pos);
                            if self.focus != Some(top.r) {
                                self.focus = Some(top.r);
                                self.tb_text = None;
                                self.tb_doc_base = None;
                                self.tb_sel = -1;
                                self.tb_held_key = None;
                                if let Some(c) = caret {
                                    self.tb_cursor = c as i32;
                                }
                                let mut sh = super::share();
                                sh.tb_focus_click = caret.map(|cp| (top.r, cp));
                                sh.focus_events.push((top.r, true, false, Some((1, x, y))));
                                sh.focus = Some(top.r);
                                if let Some(c) = caret {
                                    sh.tb_cursor.insert(top.r, c as i32);
                                }
                                sh.tb_sel.insert(top.r, -1);
                            } else if let Some(c) = caret {
                                // Re-tap on already-focused TextBox repositions the caret.
                                self.tb_cursor = c as i32;
                                self.tb_sel = -1;
                                let mut sh = super::share();
                                sh.tb_cursor.insert(top.r, c as i32);
                                sh.tb_sel.insert(top.r, -1);
                                drop(sh);
                                self.events.push(GuiEvent::TextBoxUpdate {
                                    r: top.r,
                                    text: None,
                                    cursor: Some(c as i32),
                                    selection: Some(-1),
                                });
                            }
                        }
                    }
                    let began_on: Vec<Ref> = under.iter().filter(|h| h.button).map(|h| h.r).collect();
                    let sunk = top_sink.is_some();
                    // The top ScrollingFrame under it scrolls with it (as on
                    // a phone; whether the camera turns too stays with
                    // Active, like Roblox: a frame with Active off lets the
                    // finger through to the camera while it scrolls).
                    let top_i = under.iter().rposition(|h| h.sink);
                    let dragging = under
                        .iter()
                        .enumerate()
                        .rev()
                        .find(|(i, h)| h.drag && top_i.is_none_or(|ti| *i >= ti))
                        .map(|(_, h)| h.r);
                    if let Some(d) = dragging {
                        super::share().drags.push((d, 0, x, y));
                    }
                    let scroll = if dragging.is_some() {
                        None
                    } else {
                        under
                            .iter()
                            .rev()
                            .find_map(|h| h.scrolling.then_some(h.r).or(h.scroll_ancestor))
                    };
                    if let Some(sf) = scroll {
                        // (a finger landing stops the canvas gliding)
                        self.events.push(GuiEvent::ScrollDrag(sf, [0.0, 0.0]));
                    }
                    let finger_sunk = sunk || dragging.is_some() || scroll.is_some();
                    self.touch_fingers.insert(
                        t.id,
                        TouchFinger {
                            x,
                            y,
                            start: (x, y),
                            since: now_t,
                            sunk: finger_sunk,
                            pressed,
                            under: now,
                            began_on: began_on.clone(),
                            scroll,
                            scrolled: false,
                            scrollbar_drag: None,
                            dragging,
                            speed: (0.0, 0.0),
                            moved_at: now_t,
                        },
                    );
                    out.push(TouchOut { id: t.id, state: t.state, x, y, dx: 0.0, dy: 0.0, sunk: finger_sunk, began_on });
                }
                TouchState::Change => {
                    let Some(f) = self.touch_fingers.get_mut(&t.id) else { continue };
                    let (dx, dy) = (x - f.x, y - f.y);
                    f.x = x;
                    f.y = y;
                    if let Some(mut drag) = f.scrollbar_drag {
                        if let Some(delta) = Self::step_scrollbar_drag(&mut drag, t.pos) {
                            self.events.push(GuiEvent::ScrollDrag(drag.r, delta));
                        }
                        f.scrollbar_drag = Some(drag);
                        let (sunk, began_on) = (f.sunk, f.began_on.clone());
                        out.push(TouchOut { id: t.id, state: t.state, x, y, dx, dy, sunk, began_on });
                        continue;
                    }
                    if let Some(d) = f.dragging {
                        super::share().drags.push((d, 1, x, y));
                    }
                    if let Some(sf) = f.scroll {
                        let far = ((x - f.start.0).powi(2) + (y - f.start.1).powi(2)).sqrt();
                        let scroll_slop = mech::TOUCH_TAP_SLOP_PX.max(16.0);
                        if !f.scrolled && far > scroll_slop {
                            f.scrolled = true;
                            if let Some(pr) = f.pressed {
                                if super::share().pressed == Some(pr) {
                                    super::share().pressed = None;
                                }
                                self.events.push(GuiEvent::GuiStateChanged(pr));
                            }
                            let tot_dx = x - f.start.0;
                            let tot_dy = y - f.start.1;
                            if tot_dx != 0.0 || tot_dy != 0.0 {
                                self.events.push(GuiEvent::ScrollDrag(sf, [-tot_dx, -tot_dy]));
                            }
                        } else if f.scrolled && (dx != 0.0 || dy != 0.0) {
                            // The canvas moves against the finger, by the
                            // finger's own pixels (direction-limited where it
                            // is applied: ScrollingDirection).
                            self.events.push(GuiEvent::ScrollDrag(sf, [-dx, -dy]));
                        }
                        // Its speed: the last move over its time, blended
                        // with what came before (a flick is the last few
                        // moves; a finger that stopped before lifting
                        // flings nothing).
                        let now_t = std::time::Instant::now();
                        let dt = now_t.duration_since(f.moved_at).as_secs_f32().max(1.0 / 240.0);
                        let (vx, vy) = (dx / dt, dy / dt);
                        let k = mech::GUI_TOUCH_FLING_BLEND;
                        f.speed = (f.speed.0 + (vx - f.speed.0) * k, f.speed.1 + (vy - f.speed.1) * k);
                        f.moved_at = now_t;
                    }
                    for h in &under {
                        if f.under.contains(&h.r) {
                            self.events.push(GuiEvent::Fire(h.r, "MouseMoved", vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)]));
                            self.events.push(GuiEvent::Fire(h.r, "InputChanged", vec![input(TouchState::Change, dx, dy)]));
                        } else {
                            self.events.push(GuiEvent::Fire(h.r, "MouseEnter", vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)]));
                        }
                    }
                    for r in f.under.difference(&now) {
                        self.events.push(GuiEvent::Fire(*r, "MouseLeave", vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)]));
                    }
                    f.under = now;
                    let (sunk, began_on) = (f.sunk, f.began_on.clone());
                    out.push(TouchOut { id: t.id, state: t.state, x, y, dx, dy, sunk, began_on });
                }
                TouchState::End | TouchState::Cancel => {
                    let Some(f) = self.touch_fingers.remove(&t.id) else { continue };
                    let (dx, dy) = (x - f.x, y - f.y);
                    if let Some(d) = f.dragging {
                        super::share().drags.push((d, 2, x, y));
                    }
                    if f.scrollbar_drag.is_some() {
                        out.push(TouchOut { id: t.id, state: t.state, x, y, dx, dy, sunk: f.sunk, began_on: f.began_on });
                        continue;
                    }
                    for h in &under {
                        self.events.push(GuiEvent::Fire(h.r, "InputEnded", vec![input(t.state, dx, dy)]));
                    }
                    // Lifted from a ScrollingFrame it dragged: the canvas
                    // keeps its speed and slows down, unless the finger had
                    // stopped (its last move is older than a frame or two) or
                    // the touch was cancelled.
                    if t.state == TouchState::End {
                        if let (Some(sf), true) = (f.scroll, f.scrolled) {
                            let fresh = f.moved_at.elapsed() <= std::time::Duration::from_millis(mech::GUI_TOUCH_FLING_HOLD_MS);
                            let (vx, vy) = if fresh { f.speed } else { (0.0, 0.0) };
                            if vx.abs() + vy.abs() > mech::GUI_TOUCH_FLING_MIN_PX_S {
                                self.events.push(GuiEvent::Fling(sf, [-vx, -vy]));
                            }
                        }
                    }
                    if let Some(pr) = f.pressed {
                        if super::share().pressed == Some(pr) {
                            super::share().pressed = self.any_pressed();
                        }
                        self.events.push(GuiEvent::GuiStateChanged(pr));
                        if t.state == TouchState::End {
                            if let Some(h) = self.hits.iter().find(|h| h.r == pr && h.button).cloned() {
                                self.events.push(GuiEvent::Fire(pr, "MouseButton1Up", vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)]));
                                let top = under
                                    .iter()
                                    .rev()
                                    .find(|h| h.sink && (h.button || h.textbox))
                                    .or_else(|| under.iter().rev().find(|h| h.textbox || h.active || h.button || h.drag));
                                let drift = ((x - f.start.0).powi(2) + (y - f.start.1).powi(2)).sqrt();
                                let hit_ok = top.is_some_and(|t| t.r == pr)
                                    || (drift <= mech::TOUCH_TAP_SLOP_PX.max(16.0)
                                        && all_under.iter().any(|u| u.r == pr));
                                // (a finger that scrolled the list the button
                                // is in was scrolling, not clicking)
                                if hit_ok && !f.scrolled {
                                    self.events.push(GuiEvent::Fire(pr, "MouseButton1Click", vec![]));
                                    if h.active {
                                        self.events.push(GuiEvent::Fire(pr, "Activated", vec![input(TouchState::End, dx, dy), GuiArg::Num(1.0)]));
                                    }
                                    self.last_click = Some(pr);
                                }
                            }
                        }
                    }
                    // A quick, still finger: GuiObject.TouchTap(touchPositions).
                    let still = ((x - f.start.0).powi(2) + (y - f.start.1).powi(2)).sqrt() <= mech::TOUCH_TAP_SLOP_PX;
                    if t.state == TouchState::End && still && f.since.elapsed() <= std::time::Duration::from_millis(mech::TOUCH_TAP_MS) {
                        for h in &under {
                            self.events.push(GuiEvent::Fire(h.r, "TouchTap", vec![GuiArg::Points(vec![(x, y)])]));
                        }
                    }
                    for r in f.under.union(&now) {
                        self.events.push(GuiEvent::Fire(*r, "MouseLeave", vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)]));
                    }
                    out.push(TouchOut { id: t.id, state: t.state, x, y, dx, dy, sunk: f.sunk, began_on: f.began_on });
                }
            }
        }
        super::share().touch_down = !self.touch_fingers.is_empty();
        out
    }

    /// Whether a finger is on the GUI (the mouse path leaves the pressed
    /// button to it then).
    pub fn touch_down(&self) -> bool {
        !self.touch_fingers.is_empty()
    }

    pub fn core_scale(&self) -> f32 {
        if self.cache_with.core_scale > 0.0 {
            self.cache_with.core_scale
        } else {
            1.0
        }
    }

    pub fn adornment_at(&self, p: Pos2, slop: f32) -> bool {
        self.cache_with
            .adorn_screen_rects
            .iter()
            .any(|r| r.expand(slop).contains(p))
    }

    pub fn adorn_screen_rects(&self) -> &[Rect] {
        &self.cache_with.adorn_screen_rects
    }

    pub fn input(&mut self, ctx: &egui::Context, resp: &egui::Response, rect: Rect) -> bool {
        let has_wheel_event = ctx.input(|i| {
            i.raw
                .events
                .iter()
                .any(|e| matches!(e, egui::Event::MouseWheel { delta, .. } if *delta != egui::Vec2::ZERO))
        });
        let pointer_active = self.dragging.is_some()
            || self.scrollbar_drag.is_some()
            || self.pressed[0].is_some()
            || self.pressed[1].is_some()
            || has_wheel_event
            || ctx.input(|i| {
                i.pointer.primary_down()
                    || i.pointer.secondary_down()
                    || i.pointer.any_pressed()
                    || i.pointer.any_released()
            });
        let emulated = self.input_inset.is_none() && Self::device_emulator_enabled();
        let active_rect = if emulated {
            Self::active_screen_rect(rect, true)
        } else {
            rect
        };
        let event_button_pos = ctx.input(|i| {
            i.events.iter().rev().find_map(|e| match e {
                egui::Event::PointerButton { pos, .. } if active_rect.contains(*pos) => Some(*pos),
                _ => None,
            })
        });
        let raw_pointer = self
            .pointer_override
            .or(event_button_pos)
            .or(resp.hover_pos())
            .or_else(|| {
                pointer_active
                    .then(|| ctx.input(|i| i.pointer.interact_pos().or_else(|| i.pointer.latest_pos())))
                    .flatten()
            });
        let pointer = raw_pointer.filter(|p| active_rect.contains(*p));
        let under: Vec<Hit> = match pointer {
            Some(p) => self
                .hits
                .iter()
                .filter(|h| {
                    point_in_quad(&h.quad, p) && h.clip.is_none_or(|c| point_in_quad(&c, p))
                })
                .cloned()
                .collect(),
            None => Vec::new(),
        };
        let top_sink = under.iter().rev().find(|h| h.sink).cloned();
        let top = if top_sink.as_ref().is_some_and(|h| h.scrollbar.is_some()) {
            top_sink.clone()
        } else {
            let barrier = under
                .iter()
                .rposition(|h| h.sink && !h.button && !h.textbox && !h.scrolling)
                .unwrap_or(0);
            under[barrier..]
                .iter()
                .rev()
                .find(|h| h.sink && (h.button || h.textbox))
                .cloned()
                .or_else(|| top_sink.clone())
        };
        self.last_over_sink = top_sink.is_some() || self.scrollbar_drag.is_some();
        self.last_wheel_sunk = false;
        // GUI coordinates: from the view's top-left, below the top bar inset (as InputObject.Position).
        let inset = self.input_inset.unwrap_or(mech::GUI_TOP_INSET);
        // Plugin GUIs (dock widgets, CoreGui in the edit view) follow Studio's
        // edit-mode order (checks/plugins/widgets/captures): the pointer coming
        // in is an InputBegan (MouseMovement), MouseButton1Down comes before
        // InputBegan, MouseButton1Click before MouseButton1Up, Activated's
        // click count is 0.
        let plugin = self.input_inset.is_some();
        let scale = if emulated {
            Self::active_display_scale(rect, true)
        } else {
            self.core_scale()
        };
        let gui_xy = |p: Pos2| {
            if emulated {
                ((p.x - active_rect.left()) / scale, (p.y - active_rect.top()) / scale - inset)
            } else {
                ((p.x - active_rect.left()) / scale, (p.y - active_rect.top() - inset) / scale)
            }
        };
        let now: HashSet<Ref> = under.iter().map(|h| h.r).collect();
        let moved = ctx.input(|i| i.pointer.delta() != egui::Vec2::ZERO);
        if let Some(p) = pointer {
            let (x, y) = gui_xy(p);
            for h in &under {
                if h.scrollbar.is_some() {
                    continue;
                }
                if !self.hovered.contains(&h.r) {
                    self.events.push(GuiEvent::Fire(
                        h.r,
                        "MouseEnter",
                        vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)],
                    ));
                    self.events.push(GuiEvent::Fire(
                        h.r,
                        "InputBegan",
                        vec![GuiArg::Input { button: 0, began: true, x, y }],
                    ));
                    self.events.push(GuiEvent::GuiStateChanged(h.r));
                } else if moved {
                    self.events.push(GuiEvent::Fire(
                        h.r,
                        "MouseMoved",
                        vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)],
                    ));
                    self.events.push(GuiEvent::Fire(
                        h.r,
                        "InputChanged",
                        vec![GuiArg::Input { button: 0, began: false, x, y }],
                    ));
                }
            }
        }
        let (lx, ly) = pointer.map(gui_xy).unwrap_or((0.0, 0.0));
        if moved {
            if let (Some(d), Some(p)) = (self.dragging, pointer.or(raw_pointer)) {
                let (x, y) = gui_xy(p);
                super::share().drags.push((d, 1, x, y));
            }
            if let (Some(tb), Some(p)) = (self.tb_selecting, pointer.or(raw_pointer)) {
                if self.focus == Some(tb) && ctx.input(|i| i.pointer.primary_down()) {
                    if let Some(pos) = self.textbox_pos_from_screen(tb, p) {
                        if let Some(layout) = self.tb_layouts.get(&tb) {
                            let mut st = textbox::TextBoxState {
                                text: layout.text.clone(),
                                cursor: self.tb_cursor,
                                selection_start: self.tb_sel,
                                focused: true,
                                editable: true,
                                multi_line: false,
                                clear_text_on_focus: false,
                            };
                            let out = st.apply(textbox::EditAction::DragTo { pos });
                            if out.changed_cursor || out.changed_selection {
                                self.tb_cursor = st.cursor;
                                self.tb_sel = st.selection_start;
                                self.tb_blink = ui_time(ctx);
                                let mut sh = super::share();
                                sh.tb_cursor.insert(tb, st.cursor);
                                sh.tb_sel.insert(tb, st.selection_start);
                                drop(sh);
                                self.events.push(GuiEvent::TextBoxUpdate {
                                    r: tb,
                                    text: None,
                                    cursor: out.changed_cursor.then_some(st.cursor),
                                    selection: out.changed_selection.then_some(st.selection_start),
                                });
                            }
                        }
                    }
                }
            }
        }
        for r in self.hovered.difference(&now) {
            self.events.push(GuiEvent::Fire(
                *r,
                "MouseLeave",
                vec![GuiArg::Num(lx as f64), GuiArg::Num(ly as f64)],
            ));
            self.events.push(GuiEvent::Fire(
                *r,
                "InputEnded",
                vec![GuiArg::Input { button: 0, began: false, x: lx, y: ly }],
            ));
            self.events.push(GuiEvent::GuiStateChanged(*r));
        }
        {
            let mut sh = super::share();
            for r in self.hovered.difference(&now) {
                sh.hovered.remove(r);
            }
            sh.hovered.extend(now.iter().copied());
            sh.buttons = ctx.input(|i| {
                [
                    i.pointer.primary_down(),
                    i.pointer.secondary_down(),
                    i.pointer.middle_down(),
                ]
            });
        }
        self.hovered = now;

        let mut took = top.is_some() && (resp.clicked() || resp.secondary_clicked());
        if let Some(mut drag) = self.scrollbar_drag {
            if ctx.input(|i| i.pointer.primary_down()) {
                took = true;
                let drag_pos = pointer.or_else(|| {
                    ctx.input(|i| i.pointer.interact_pos().or_else(|| i.pointer.latest_pos()))
                });
                if let Some(dp) = drag_pos {
                    if let Some(delta) = Self::step_scrollbar_drag(&mut drag, dp) {
                        self.events.push(GuiEvent::ScrollDrag(drag.r, delta));
                    }
                }
                self.scrollbar_drag = Some(drag);
            }
        }
        let presses: Vec<(egui::PointerButton, bool)> = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::PointerButton {
                        button, pressed, ..
                    } => Some((*button, *pressed)),
                    _ => None,
                })
                .collect()
        });
        let had_press = !presses.is_empty();
        for (button, pressed) in presses {
            let b = match button {
                egui::PointerButton::Primary => 1u8,
                egui::PointerButton::Secondary => 2,
                _ => continue,
            };
            let p = if pressed {
                let Some(p) = pointer else { continue };
                p
            } else {
                match pointer {
                    Some(p) => p,
                    None => {
                        let idx = if b == 1 { 0 } else { 1 };
                        let had_active = self.pressed[idx].is_some()
                            || (b == 1
                                && (self.dragging.is_some()
                                    || self.scrollbar_drag.is_some()
                                    || self.tb_selecting.is_some()
                                    || super::share().adorn_hot));
                        if !had_active {
                            continue;
                        }
                        raw_pointer.unwrap_or(active_rect.center())
                    }
                }
            };
            {
                let mut sh = super::share();
                let gui_hit = if plugin { self.last_over_sink } else { top.is_some() };
                sh.mouse_edges.push((b, pressed, gui_hit));
                if sh.mouse_edges.len() > 64 {
                    sh.mouse_edges.remove(0);
                }
            }
            let (x, y) = gui_xy(p);
            let input = GuiArg::Input {
                button: b,
                began: pressed,
                x,
                y,
            };
            if pressed {
                if std::env::var_os("RUSTUDIO_GUI_TRACE").is_some() {
                    let q = |h: &Hit| format!("{:?}{} {:.0},{:.0} {:.0}x{:.0}", h.r, if h.textbox { " textbox" } else if h.button { " button" } else { "" }, h.quad[0].x, h.quad[0].y, h.quad[2].x - h.quad[0].x, h.quad[2].y - h.quad[0].y);
                    eprintln!(
                        "[gui] press {b} at {x:.0},{y:.0}: top {:?}; sinks under: [{}]",
                        top.as_ref().map(q),
                        under.iter().filter(|h| h.sink).map(q).collect::<Vec<_>>().join("; ")
                    );
                }
                // Clicking anywhere else ends text editing (unless IME is mid-resize settle).
                if !crate::touch_input::is_ime_resizing() {
                if let Some(f) = self
                    .focus
                    .filter(|f| top.as_ref().is_none_or(|t| t.r != *f))
                {
                    // The scripts fire FocusLost (crates/rustudio-engine/src/domains/gui_input.rs).
                    let mut sh = super::share();
                    sh.focus_events.push((f, false, false, Some((b, x, y))));
                    sh.focus = None;
                    sh.tb_cursor.insert(f, -1);
                    sh.tb_sel.insert(f, -1);
                    self.focus = None;
                    self.tb_cursor = -1;
                    self.tb_sel = -1;
                    self.tb_selecting = None;
                    self.tb_held_key = None;
                }
                }
                // Clicking a ScrollingFrame scrollbar thumb begins thumb dragging and consumes
                // the click so it does not leak to underlying GUI buttons.
                if b == 1 {
                    if let Some((t, sb)) = top.as_ref().and_then(|t| t.scrollbar.map(|sb| (t, sb))) {
                        self.scrollbar_drag = Some(Self::start_scrollbar_drag(t, sb, p));
                        self.events.push(GuiEvent::ScrollDrag(t.r, [0.0, 0.0]));
                        took = true;
                        continue;
                    }
                }
                let began_at = self.events.len();
                for h in &under {
                    if h.scrollbar.is_some() {
                        continue;
                    }
                    self.events
                        .push(GuiEvent::Fire(h.r, "InputBegan", vec![input.clone()]));
                }
                // A left press starts dragging the top-most draggable object
                // that nothing in front of it took.
                if b == 1 {
                    let top_i = under.iter().rposition(|h| h.sink);
                    let drag = under
                        .iter()
                        .enumerate()
                        .rev()
                        .find(|(i, h)| h.drag && top_i.is_none_or(|t| *i >= t))
                        .map(|(_, h)| h.r);
                    if let Some(d) = drag {
                        self.dragging = Some(d);
                        super::share().drags.push((d, 0, x, y));
                        took = true;
                    }
                }
                if let Some(t) = &top {
                    took = true;
                    let idx = if b == 1 { 0 } else { 1 };
                    self.pressed[idx] = Some(t.r);
                    super::share().pressed = Some(t.r);
                    self.events.push(GuiEvent::GuiStateChanged(t.r));
                    if t.button {
                        let ev = GuiEvent::Fire(
                            t.r,
                            if b == 1 {
                                "MouseButton1Down"
                            } else {
                                "MouseButton2Down"
                            },
                            vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)],
                        );
                        if plugin {
                            self.events.insert(began_at, ev);
                        } else {
                            self.events.push(ev);
                        }
                    }
                    if t.textbox && b == 1 {
                        let now_s = ui_time(ctx);
                        let click_pos = self.textbox_pos_from_screen(t.r, p);
                        let is_dbl = self.tb_last_click.is_some_and(|(lr, lt, lp)| {
                            lr == t.r && (now_s - lt) <= 0.4 && (lp - p).length() <= 6.0
                        });
                        self.tb_last_click = if is_dbl { None } else { Some((t.r, now_s, p)) };
                        self.tb_blink = now_s;
                        if self.focus != Some(t.r) {
                            self.focus = Some(t.r);
                            let pos = click_pos.unwrap_or(1);
                            self.tb_cursor = pos as i32;
                            self.tb_sel = -1;
                            self.tb_selecting = Some(t.r);
                            self.tb_held_key = None;
                            let mut sh = super::share();
                            sh.tb_focus_click = click_pos.map(|cp| (t.r, cp));
                            sh.focus_events.push((t.r, true, false, Some((b, x, y))));
                            sh.focus = Some(t.r);
                            sh.tb_cursor.insert(t.r, self.tb_cursor);
                            sh.tb_sel.insert(t.r, -1);
                        } else if let (Some(pos), Some(layout)) = (click_pos, self.tb_layouts.get(&t.r)) {
                            let shift = ctx.input(|i| i.modifiers.shift);
                            let mut st = textbox::TextBoxState {
                                text: layout.text.clone(),
                                cursor: self.tb_cursor,
                                selection_start: self.tb_sel,
                                focused: true,
                                editable: true,
                                multi_line: false,
                                clear_text_on_focus: false,
                            };
                            let action = if is_dbl {
                                textbox::EditAction::DoubleClickAt { pos }
                            } else {
                                self.tb_selecting = Some(t.r);
                                textbox::EditAction::ClickAt { pos, shift }
                            };
                            let out = st.apply(action);
                            if out.changed_cursor || out.changed_selection {
                                self.tb_cursor = st.cursor;
                                self.tb_sel = st.selection_start;
                                let mut sh = super::share();
                                sh.tb_cursor.insert(t.r, st.cursor);
                                sh.tb_sel.insert(t.r, st.selection_start);
                                drop(sh);
                                self.events.push(GuiEvent::TextBoxUpdate {
                                    r: t.r,
                                    text: None,
                                    cursor: out.changed_cursor.then_some(st.cursor),
                                    selection: out.changed_selection.then_some(st.selection_start),
                                });
                            }
                        }
                    }
                }
            } else {
                if b == 1 {
                    self.tb_selecting = None;
                    if self.scrollbar_drag.take().is_some() {
                        took = true;
                        continue;
                    }
                    if let Some(d) = self.dragging.take() {
                        super::share().drags.push((d, 2, x, y));
                    }
                }
                for h in &under {
                    if h.scrollbar.is_some() {
                        continue;
                    }
                    self.events
                        .push(GuiEvent::Fire(h.r, "InputEnded", vec![input.clone()]));
                }
                let idx = if b == 1 { 0 } else { 1 };
                if let Some(pr) = self.pressed[idx].take() {
                    super::share().pressed = self.any_pressed();
                    self.events.push(GuiEvent::GuiStateChanged(pr));
                    took = true;
                    if let Some(h) = self.hits.iter().find(|h| h.r == pr && h.button).cloned() {
                        let up_at = self.events.len();
                        self.events.push(GuiEvent::Fire(
                            pr,
                            if b == 1 {
                                "MouseButton1Up"
                            } else {
                                "MouseButton2Up"
                            },
                            vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)],
                        ));
                        if plugin && top.as_ref().is_some_and(|t| t.r == pr) {
                            // Click, Up, Activated (count 0)
                            let up = self.events.remove(up_at);
                            self.events.push(GuiEvent::Fire(pr, if b == 1 { "MouseButton1Click" } else { "MouseButton2Click" }, vec![]));
                            self.events.push(up);
                            if b == 1 && h.active {
                                self.events.push(GuiEvent::Fire(pr, "Activated", vec![input.clone(), GuiArg::Num(0.0)]));
                            }
                            self.last_click = Some(pr);
                        } else if top.as_ref().is_some_and(|t| t.r == pr) {
                            self.events.push(GuiEvent::Fire(
                                pr,
                                if b == 1 {
                                    "MouseButton1Click"
                                } else {
                                    "MouseButton2Click"
                                },
                                vec![],
                            ));
                            if b == 1 && h.active {
                                self.events.push(GuiEvent::Fire(
                                    pr,
                                    "Activated",
                                    vec![input.clone(), GuiArg::Num(1.0)],
                                ));
                            }
                            self.last_click = Some(pr);
                        }
                    }
                }
            }
        }
        if self.scrollbar_drag.is_some() && !ctx.input(|i| i.pointer.primary_down()) {
            self.scrollbar_drag = None;
        }
        // The wheel over a ScrollingFrame scrolls it: ScrollWheelDeltaAmount
        // (100) pixels per notch for line/page wheels; Point deltas (touch
        // scroll / trackpad) route 1:1 through ScrollDrag without 2.5x scaling.
        let (point_delta, notch_wheel) = ctx.input(|i| {
            let mut pt = egui::Vec2::ZERO;
            let mut notch = egui::Vec2::ZERO;
            for e in &i.raw.events {
                if let egui::Event::MouseWheel { unit, delta, .. } = e {
                    match unit {
                        egui::MouseWheelUnit::Point => {
                            pt += *delta;
                        }
                        egui::MouseWheelUnit::Line => {
                            notch += *delta * mech::GUI_SCROLL_PX_PER_NOTCH;
                        }
                        egui::MouseWheelUnit::Page => {
                            notch += *delta * (mech::GUI_SCROLL_PX_PER_NOTCH * 3.0);
                        }
                    }
                }
            }
            (pt, notch)
        });
        let any_wheel = point_delta != egui::Vec2::ZERO || notch_wheel != egui::Vec2::ZERO;
        let wheel_y = if notch_wheel.y != 0.0 { notch_wheel.y } else { point_delta.y };
        if moved || had_press || any_wheel {
            // Mouse activity hides the keyboard/gamepad selection cursor (matching Roblox).
            super::share().selection_visible = false;
        }
        if any_wheel
            && (self.pointer_override.is_some_and(|p| rect.contains(p))
                || pointer.is_some_and(|p| ctx.layer_id_at(p).is_none_or(|l| l == resp.layer_id)))
        {
            // Every object under the pointer hears the notch (MouseWheelForward
            // / Backward and InputChanged with a MouseWheel InputObject).
            if wheel_y != 0.0 {
                if let Some(p) = pointer {
                    let (x, y) = gui_xy(p);
                    let fwd = wheel_y > 0.0;
                    for h in &under {
                        if h.scrollbar.is_some() {
                            continue;
                        }
                        self.events.push(GuiEvent::Fire(
                            h.r,
                            if fwd { "MouseWheelForward" } else { "MouseWheelBackward" },
                            vec![GuiArg::Num(x as f64), GuiArg::Num(y as f64)],
                        ));
                        self.events.push(GuiEvent::Fire(
                            h.r,
                            "InputChanged",
                            vec![GuiArg::Input { button: if fwd { 3 } else { 4 }, began: false, x, y }],
                        ));
                    }
                }
            }
            if let Some(sf_r) = under
                .iter()
                .rev()
                .find_map(|h| h.scrolling.then_some(h.r).or(h.scroll_ancestor))
            {
                if point_delta != egui::Vec2::ZERO {
                    self.events.push(GuiEvent::ScrollDrag(sf_r, [-point_delta.x / scale, -point_delta.y / scale]));
                }
                if notch_wheel != egui::Vec2::ZERO {
                    self.events.push(GuiEvent::Scroll(sf_r, [-notch_wheel.x / scale, -notch_wheel.y / scale]));
                }
                took = true;
                self.last_wheel_sunk = true;
            } else if let Some(pl) = under.iter().rev().find_map(|h| h.page_layout) {
                let axis = if wheel_y != 0.0 {
                    wheel_y
                } else if notch_wheel.x != 0.0 {
                    notch_wheel.x
                } else {
                    point_delta.x
                };
                if axis != 0.0 {
                    super::share().page_scrolls.push((pl, if axis > 0.0 { -1 } else { 1 }));
                }
                took = true;
                self.last_wheel_sunk = true;
            } else if top.is_some() {
                took = true;
                self.last_wheel_sunk = true;
            }
        }
        took
    }

    /// Maps a screen pointer position `p` into a 1-based UTF-8 byte offset inside `tb`'s text.
    fn textbox_pos_from_screen(&self, tb: Ref, p: Pos2) -> Option<usize> {
        let layout = self.tb_layouts.get(&tb)?;
        if layout.is_placeholder || layout.text.is_empty() {
            return Some(1);
        }
        let origin = layout.screen_origin?;
        let canvas_p = Pos2::new(p.x - origin.x, p.y - origin.y);
        // (For unrotated ScreenGui TextBoxes, aff is identity; for rotated, invert 2x2)
        let local_p = if layout.aff.is_id() {
            canvas_p
        } else {
            layout.aff.inv_apply(canvas_p)
        };
        let rel = local_p - layout.text_origin;
        let cc = layout.galley.cursor_from_pos(rel);
        let char_idx: usize = cc.index.into();
        let byte_pos = layout
            .text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(layout.text.len());
        Some(byte_pos + 1)
    }

    /// True when the currently focused `TextBox` is visible, editable, reasonably
    /// sized (> 4px), and inside `view_rect` (if known) — i.e., a real user input
    /// field that should open Android's soft keyboard. Returns `false` for hidden,
    /// transparent, tiny (<= 4px), or off-screen shortcut-capture sinks such as
    /// Eclipse Animator's 1x1 `EclipseFocusSink`/`Sink` TextBox.
    pub fn focused_textbox_wants_soft_keyboard(&self, doc: &Document, view_rect: Option<Rect>) -> bool {
        let Some(r) = self.focus else { return false };
        let Some(inst) = doc.dom.get_by_ref(r) else { return false };
        if inst.class.as_str() != "TextBox" {
            return false;
        }
        if matches!(doc.prop(r, "TextEditable"), Some(Variant::Bool(false))) {
            return false;
        }
        // Any hidden GuiObject or disabled LayerCollector ancestor suppresses the soft keyboard.
        let mut cur = r;
        for _ in 0..64 {
            let Some(node) = doc.dom.get_by_ref(cur) else { break };
            let cls = node.class.as_str();
            if matches!(cls, "ScreenGui" | "BillboardGui" | "SurfaceGui" | "DockWidgetPluginGui") {
                if matches!(doc.prop(cur, "Enabled"), Some(Variant::Bool(false))) {
                    return false;
                }
                break;
            }
            if matches!(doc.prop(cur, "Visible"), Some(Variant::Bool(false))) {
                return false;
            }
            let par = node.parent();
            if par.is_none() || par == cur {
                break;
            }
            cur = par;
        }
        let prop_f32 = |name: &str| -> f32 {
            match doc.prop(r, name) {
                Some(Variant::Float32(v)) => v,
                Some(Variant::Float64(v)) => v as f32,
                _ => 0.0,
            }
        };
        if prop_f32("TextTransparency") >= 0.99 && prop_f32("BackgroundTransparency") >= 0.99 {
            return false;
        }
        if let Some(b) = self.layout.get(&r) {
            if b.size[0] <= 4.0 || b.size[1] <= 4.0 {
                return false;
            }
            if let Some(vr) = view_rect.filter(|v| v.width() > 0.0 && v.height() > 0.0) {
                let tb_rect = Rect::from_min_size(
                    Pos2::new(b.pos[0], b.pos[1]),
                    egui::Vec2::new(b.size[0], b.size[1]),
                );
                let bounds = Rect::from_min_size(Pos2::ZERO, vr.size());
                if !tb_rect.intersects(bounds) {
                    return false;
                }
            }
        } else if let Some(Variant::UDim2(sz)) = doc.prop(r, "Size") {
            let tiny_x = sz.x.scale.abs() < 1e-4 && (sz.x.offset as f32) <= 4.0;
            let tiny_y = sz.y.scale.abs() < 1e-4 && (sz.y.offset as f32) <= 4.0;
            if tiny_x || tiny_y {
                return false;
            }
        }
        true
    }

    /// Editing the focused TextBox: full caret movement, selection, clipboard,
    /// word jumps/deletes, MultiLine, TextEditable, key repeat, and Enter/Escape.
    /// True while a TextBox has the keyboard.
    pub fn keyboard(&mut self, ctx: &egui::Context, doc: &Document) -> bool {
        // A focus a script takes from a key's InputBegan (the chat's "/"
        // hotkey calling CaptureFocus) doesn't receive that key's character,
        // as in Roblox. The script runs on the Play worker and the character
        // can come a frame or two after the key (IME commit), so remember the
        // last key's character and drop it once if it arrives soon after.
        const WINDOW: std::time::Duration = std::time::Duration::from_millis(250);
        let now = rustudio_core::sim_clock::now();
        let now_s = ui_time(ctx);
        ctx.input(|i| {
            for e in &i.raw.events {
                if let egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. } = e {
                    if !modifiers.ctrl && !modifiers.command && !modifiers.alt {
                        let sym = key.symbol_or_name();
                        self.last_key_char = (sym.len() == 1 && sym.as_bytes()[0].is_ascii_graphic()).then(|| (sym.to_lowercase(), now));
                    }
                }
            }
        });
        // Scripts' TextBox:CaptureFocus / ReleaseFocus (they fired the events).
        // Only consume focus/selection requests for TextBoxes owned by this Gui
        // (plus `None` clear requests), so `plugin_ui.core.keyboard` cannot steal
        // `CaptureFocus()` meant for a `DockWidgetPluginGui` TextBox.
        let (focus_reqs, script_sels) = {
            let mut sh = super::share();
            let mut mine_req = Vec::new();
            let mut keep_req = Vec::new();
            for req in sh.focus_req.drain(..) {
                let take = match req {
                    None => true,
                    Some(r) => self.layout.contains_key(&r) || self.hits.iter().any(|h| h.r == r),
                };
                if take {
                    mine_req.push(req);
                } else {
                    keep_req.push(req);
                }
            }
            sh.focus_req = keep_req;
            let mut mine_sel = Vec::new();
            let mut keep_sel = Vec::new();
            for sel in sh.tb_script_sel.drain(..) {
                let r = sel.0;
                if self.focus == Some(r)
                    || self.layout.contains_key(&r)
                    || self.hits.iter().any(|h| h.r == r)
                {
                    mine_sel.push(sel);
                } else {
                    keep_sel.push(sel);
                }
            }
            sh.tb_script_sel = keep_sel;
            (mine_req, mine_sel)
        };
        for req in focus_reqs {
            if req.is_some() && req != self.focus {
                self.swallow = self.last_key_char.take().filter(|(_, at)| now - *at < WINDOW);
                self.tb_blink = now_s;
                self.tb_held_key = None;
                if let Some(r) = req {
                    let sh = super::share();
                    let text_len = text_prop(doc, r, "Text").len() as i32;
                    self.tb_cursor = sh.tb_cursor.get(&r).copied().unwrap_or(text_len + 1);
                    self.tb_sel = sh.tb_sel.get(&r).copied().unwrap_or(-1);
                }
            } else if req.is_none() {
                self.tb_cursor = -1;
                self.tb_sel = -1;
                self.tb_selecting = None;
                self.tb_held_key = None;
            }
            self.focus = req;
        }
        if self.focus.is_some() && super::share().focus != self.focus {
            self.clear_local_focus();
        }
        for (r, cur, sel) in script_sels {
            if self.focus == Some(r) {
                if let Some(c) = cur {
                    self.tb_cursor = c;
                    self.tb_blink = now_s;
                }
                if let Some(s) = sel {
                    self.tb_sel = s;
                }
            }
        }
        if self.swallow.as_ref().is_some_and(|(_, at)| now - *at >= WINDOW) {
            self.swallow = None;
        }
        let Some(f) = self.focus else { return false };
        if !doc.exists(f) {
            self.focus = None;
            self.tb_text = None;
            self.tb_doc_base = None;
            self.tb_cursor = -1;
            self.tb_sel = -1;
            self.tb_selecting = None;
            self.tb_held_key = None;
            let mut sh = super::share();
            sh.focus = None;
            sh.tb_cursor.insert(f, -1);
            sh.tb_sel.insert(f, -1);
            return false;
        }
        // Use UI-authoritative `tb_text` while edits are in flight to the Play worker so a
        // stale mirrored `doc` snapshot (>16ms worker frame) never clamps `tb_cursor` back to 1.
        let doc_text = text_prop(doc, f, "Text");
        let cur_text = if let (Some((tr, pending)), Some((br, base))) = (self.tb_text.clone(), self.tb_doc_base.clone()) {
            if tr == f && br == f {
                if doc_text == pending {
                    self.tb_doc_base = Some((f, doc_text));
                    pending
                } else if doc_text != base {
                    self.tb_text = Some((f, doc_text.clone()));
                    self.tb_doc_base = Some((f, doc_text.clone()));
                    doc_text
                } else {
                    pending
                }
            } else {
                self.tb_text = Some((f, doc_text.clone()));
                self.tb_doc_base = Some((f, doc_text.clone()));
                doc_text
            }
        } else {
            self.tb_text = Some((f, doc_text.clone()));
            self.tb_doc_base = Some((f, doc_text.clone()));
            doc_text
        };
        let editable = boolp(doc, f, "TextEditable", true);
        let multi_line = boolp(doc, f, "MultiLine", false);
        let clear_on_focus = boolp(doc, f, "ClearTextOnFocus", true);
        if self.tb_cursor < 1 {
            self.tb_cursor = (cur_text.len() + 1) as i32;
        } else if (self.tb_cursor - 1) as usize > cur_text.len() {
            self.tb_cursor = (cur_text.len() + 1) as i32;
        }
        if self.tb_sel > (cur_text.len() + 1) as i32 {
            self.tb_sel = (cur_text.len() + 1) as i32;
        }
        let mut state = textbox::TextBoxState {
            text: cur_text,
            cursor: self.tb_cursor,
            selection_start: self.tb_sel,
            focused: true,
            editable,
            multi_line,
            clear_text_on_focus: clear_on_focus,
        };

        // Collect raw events (nothing else in the editor may have used them up).
        let raw_events: Vec<egui::Event> = ctx.input(|i| i.raw.events.clone());
        let saw_copy_ev = raw_events.iter().any(|e| matches!(e, egui::Event::Copy));
        let saw_cut_ev = raw_events.iter().any(|e| matches!(e, egui::Event::Cut));
        let saw_paste_ev = raw_events.iter().any(|e| matches!(e, egui::Event::Paste(_)));

        let key_to_action = |key: egui::Key, mods: egui::Modifiers, repeat: bool, multi: bool, clip: &str| -> Option<textbox::EditAction> {
            let cmd = mods.ctrl || mods.command;
            let word = cmd || (cfg!(target_os = "macos") && mods.alt);
            let shift = mods.shift;
            match key {
                egui::Key::ArrowLeft => Some(textbox::EditAction::Left { shift, word }),
                egui::Key::ArrowRight => Some(textbox::EditAction::Right { shift, word }),
                egui::Key::ArrowUp => Some(textbox::EditAction::Up { shift }),
                egui::Key::ArrowDown => Some(textbox::EditAction::Down { shift }),
                egui::Key::Home => Some(textbox::EditAction::Home { shift }),
                egui::Key::End => Some(textbox::EditAction::End { shift }),
                egui::Key::Backspace => Some(textbox::EditAction::Backspace { word }),
                egui::Key::Delete => Some(textbox::EditAction::Delete { word }),
                egui::Key::Enter => (!repeat || multi).then_some(textbox::EditAction::Enter),
                egui::Key::Escape => (!repeat).then_some(textbox::EditAction::Escape),
                egui::Key::A if cmd && !mods.alt => Some(textbox::EditAction::SelectAll),
                egui::Key::C if cmd && !mods.alt && !shift && !saw_copy_ev => Some(textbox::EditAction::Copy),
                egui::Key::X if cmd && !mods.alt && !shift && !saw_cut_ev => Some(textbox::EditAction::Cut),
                egui::Key::V if cmd && !mods.alt && !shift && !saw_paste_ev => {
                    Some(textbox::EditAction::Paste(clip.to_string()))
                }
                _ => None,
            }
        };
        let is_repeatable = |key: egui::Key| {
            matches!(
                key,
                egui::Key::ArrowLeft
                    | egui::Key::ArrowRight
                    | egui::Key::ArrowUp
                    | egui::Key::ArrowDown
                    | egui::Key::Backspace
                    | egui::Key::Delete
            )
        };

        let mut actions: Vec<textbox::EditAction> = Vec::new();
        for e in &raw_events {
            match e {
                egui::Event::Copy => actions.push(textbox::EditAction::Copy),
                egui::Event::Cut => actions.push(textbox::EditAction::Cut),
                egui::Event::Paste(s) => actions.push(textbox::EditAction::Paste(s.clone())),
                egui::Event::Text(t) => {
                    let mut s = t.as_str();
                    if let Some((c, _)) = self.swallow.as_ref() {
                        if let Some(rest) = s.strip_prefix(c.as_str()) {
                            s = rest;
                            self.swallow = None;
                        } else if !s.is_empty() {
                            self.swallow = None;
                        }
                    }
                    // Drop ASCII control characters (Ctrl+A/C/X/V on some platforms send \x01/\x03/\x18/\x16).
                    let clean: String = s
                        .chars()
                        .filter(|c| !c.is_control() || *c == '\t' || (*c == '\n' && multi_line))
                        .collect();
                    if !clean.is_empty() {
                        actions.push(textbox::EditAction::InsertText(clean));
                    }
                }
                egui::Event::Key { key, pressed: true, repeat, modifiers, .. } => {
                    if *repeat {
                        if let Some(held) = self.tb_held_key.as_mut() {
                            held.4 = true;
                        }
                    } else if is_repeatable(*key) {
                        self.tb_held_key = Some((*key, *modifiers, now_s, now_s, false));
                    }
                    if let Some(act) = key_to_action(*key, *modifiers, *repeat, multi_line, &self.tb_clipboard) {
                        actions.push(act);
                    }
                }
                egui::Event::Key { key, pressed: false, .. } => {
                    if self.tb_held_key.is_some_and(|(hk, ..)| hk == *key) {
                        self.tb_held_key = None;
                    }
                }
                _ => {}
            }
        }

        // Synthetic key repeat for held navigation/delete keys when the platform/harness
        // does not emit OS `repeat: true` events (400ms initial delay, 33ms repeat interval).
        if let Some((hk, hmods, pressed_at, last_rep, saw_os_rep)) = self.tb_held_key {
            if !saw_os_rep && (now_s - pressed_at) >= 0.40 && (now_s - last_rep) >= 0.033 {
                self.tb_held_key = Some((hk, hmods, pressed_at, now_s, false));
                if let Some(act) = key_to_action(hk, hmods, true, multi_line, &self.tb_clipboard) {
                    actions.push(act);
                }
            }
        }

        let mut lost_focus: Option<bool> = None;
        for act in actions {
            let out = state.apply(act);
            if let Some(copied) = out.copied {
                self.tb_clipboard = copied.clone();
                ctx.copy_text(copied);
            }
            if let Some(enter) = out.lost_focus {
                lost_focus = Some(enter);
                break;
            }
            if out.changed_cursor || out.changed_selection || out.changed_text {
                if out.changed_text {
                    self.tb_text = Some((f, state.text.clone()));
                }
                self.tb_cursor = state.cursor;
                self.tb_sel = state.selection_start;
                self.tb_blink = now_s;
                {
                    let mut sh = super::share();
                    sh.tb_cursor.insert(f, state.cursor);
                    sh.tb_sel.insert(f, state.selection_start);
                }
                self.events.push(GuiEvent::TextBoxUpdate {
                    r: f,
                    text: out.changed_text.then(|| state.text.clone()),
                    cursor: out.changed_cursor.then_some(state.cursor),
                    selection: out.changed_selection.then_some(state.selection_start),
                });
            }
        }

        if let Some(enter) = lost_focus {
            // Enter / Esc: the scripts fire FocusLost with the key's InputObject.
            let mut sh = super::share();
            sh.focus_events.push((f, false, enter, Some((0, 0.0, 0.0))));
            sh.focus = None;
            sh.tb_cursor.insert(f, -1);
            sh.tb_sel.insert(f, -1);
            self.focus = None;
            self.tb_cursor = -1;
            self.tb_sel = -1;
            self.tb_selecting = None;
            self.tb_held_key = None;
        }
        true
    }

    /// Keyboard navigation of GuiService.SelectedCoreObject / SelectedObject:
    /// `\` toggles UI navigation mode (when `UiNavigationKeyBindEnabled` is on),
    /// arrows move to the NextSelection* object or the nearest Selectable one
    /// that way; Enter activates it.
    pub fn navigate(&mut self, ctx: &egui::Context, doc: &Document) {
        if self.focus.is_some() || ctx.egui_wants_keyboard_input() {
            return;
        }
        let Some(gs) = doc.find_child(doc.dom.root_ref(), "GuiService") else {
            return;
        };
        let (dir, enter, toggle_nav) = ctx.input(|i| {
            use egui::Key::*;
            let d = if i.key_pressed(ArrowUp) {
                Some((0.0, -1.0, "NextSelectionUp"))
            } else if i.key_pressed(ArrowDown) {
                Some((0.0, 1.0, "NextSelectionDown"))
            } else if i.key_pressed(ArrowLeft) {
                Some((-1.0, 0.0, "NextSelectionLeft"))
            } else if i.key_pressed(ArrowRight) {
                Some((1.0, 0.0, "NextSelectionRight"))
            } else {
                None
            };
            (d, i.key_pressed(Enter), i.key_pressed(Backslash))
        });
        let selected_core = match doc.prop(gs, "SelectedCoreObject") {
            Some(Variant::Ref(r)) if doc.exists(r) => Some(r),
            _ => None,
        };
        let selected_game = match doc.prop(gs, "SelectedObject") {
            Some(Variant::Ref(r)) if doc.exists(r) => Some(r),
            _ => None,
        };
        let is_selectable = |h: &Hit| -> bool {
            if !boolp(doc, h.r, "Interactable", true) {
                return false;
            }
            match doc.prop(h.r, "Selectable") {
                Some(Variant::Bool(s)) => s,
                _ => h.button || h.textbox,
            }
        };
        if toggle_nav {
            let mut sh = super::share();
            if !sh.ui_nav_toggle_disabled {
                let core_menu = sh.core_menu_open;
                if core_menu {
                    let next = !sh.selection_visible;
                    sh.selection_visible = next;
                    drop(sh);
                    if next && selected_core.is_none() {
                        if let Some(h) = self.hits.iter().find(|h| is_selectable(h)) {
                            self.events.push(GuiEvent::SelectCore(Some(h.r)));
                        }
                    }
                } else if selected_game.is_some() {
                    sh.selection_visible = false;
                    drop(sh);
                    self.events.push(GuiEvent::Select(None));
                } else if let Some(h) = self.hits.iter().find(|h| is_selectable(h)) {
                    sh.selection_visible = true;
                    drop(sh);
                    self.events.push(GuiEvent::Select(Some(h.r)));
                }
            }
            return;
        }
        let core_menu = super::share().core_menu_open;
        let (sel, is_core) = if let Some(r) = selected_core.filter(|_| core_menu) {
            (r, true)
        } else if let Some(r) = selected_game {
            (r, false)
        } else if let Some(r) = selected_core.filter(|_| super::share().selection_visible) {
            (r, true)
        } else {
            return;
        };
        if enter
            && (!is_core || super::share().selection_visible)
            && doc
                .class_of(sel)
                .is_some_and(|c| doc::is_a(&c, "GuiButton"))
        {
            self.events
                .push(GuiEvent::Fire(sel, "MouseButton1Click", vec![]));
            self.events.push(GuiEvent::Fire(
                sel,
                "Activated",
                vec![
                    GuiArg::Input {
                        button: 0,
                        began: false,
                        x: 0.0,
                        y: 0.0,
                    },
                    GuiArg::Num(1.0),
                ],
            ));
        }
        let Some((dx, dy, prop)) = dir else { return };
        super::share().selection_visible = true;
        let emit_select = |events: &mut Vec<GuiEvent>, target: Ref| {
            if is_core {
                events.push(GuiEvent::SelectCore(Some(target)));
            } else {
                events.push(GuiEvent::Select(Some(target)));
            }
        };
        if let Some(Variant::Ref(n)) = doc.prop(sel, prop) {
            if doc.exists(n) {
                emit_select(&mut self.events, n);
                return;
            }
        }
        let Some(from) = self.layout.get(&sel).copied() else {
            return;
        };
        let c0 = (
            from.pos[0] + from.size[0] * 0.5,
            from.pos[1] + from.size[1] * 0.5,
        );
        let mut best: Option<(f32, Ref)> = None;
        for h in &self.hits {
            if h.r == sel {
                continue;
            }
            let Some(b) = self.layout.get(&h.r) else {
                continue;
            };
            if !is_selectable(h) {
                continue;
            }
            let c = (
                b.pos[0] + b.size[0] * 0.5 - c0.0,
                b.pos[1] + b.size[1] * 0.5 - c0.1,
            );
            let along = c.0 * dx + c.1 * dy;
            if along <= 1.0 {
                continue;
            }
            let cost = along + (c.0 * dy - c.1 * dx).abs() * 2.0;
            if best.is_none_or(|(bc, _)| cost < bc) {
                best = Some((cost, h.r));
            }
        }
        if let Some((_, r)) = best {
            emit_select(&mut self.events, r);
        }
    }

    /// The topmost GuiObject under a screen point (Studio selects it when
    /// clicked while editing). Empty transparent containers (a full-screen
    /// BackgroundTransparency=1 Frame holding a layout) are clicked through.
    pub fn object_at(&self, p: Pos2) -> Option<Ref> {
        self.hits
            .iter()
            .rev()
            .find(|h| {
                h.painted
                    && point_in_quad(&h.quad, p)
                    && h.clip.is_none_or(|c| point_in_quad(&c, p))
            })
            .map(|h| h.r)
    }

    /// Screen centre of a drawn GuiObject (the self-test clicks there).
    pub fn screen_center(&self, r: Ref) -> Option<Pos2> {
        let h = self.hits.iter().find(|h| h.r == r && h.scrollbar.is_none())?;
        Some((h.quad.iter().fold(egui::Vec2::ZERO, |a, p| a + p.to_vec2()) / 4.0).to_pos2())
    }

    /// Screen-space bounding rects of interactive non-ScrollingFrame controls
    /// (UIDragDetectors, scrollbars, and compact buttons/sliders) so touch input
    /// can route drags on them directly into `Mode::Press` instead of `Mode::Scroll`.
    pub fn direct_drag_rects(&self, clip_rect: Rect) -> Vec<Rect> {
        let key = (self.hits_gen, rect_bits(clip_rect));
        if let Some((k, cached)) = self.drag_rects_cache.borrow().as_ref() {
            if *k == key {
                return cached.clone();
            }
        }
        let mut out = Vec::new();
        let clip_area = (clip_rect.width() * clip_rect.height()).max(1.0);
        let scrolling_hits: Vec<(&Hit, Rect)> = self
            .hits
            .iter()
            .filter(|h| h.scrolling)
            .map(|h| {
                let mut sr = Rect::NOTHING;
                for &p in &h.quad {
                    sr.extend_with(p);
                }
                if let Some(c) = h.clip {
                    let mut cr = Rect::NOTHING;
                    for &p in &c {
                        cr.extend_with(p);
                    }
                    sr = sr.intersect(cr);
                }
                (h, sr.intersect(clip_rect))
            })
            .collect();
        for h in &self.hits {
            if h.scrolling || h.textbox {
                continue;
            }
            let is_slider_or_drag = h.drag || h.scrollbar.is_some();
            let is_active_panel = !is_slider_or_drag && !h.button && h.active && h.painted;
            if !is_slider_or_drag && !h.button && !is_active_panel {
                continue;
            }
            let mut r = Rect::NOTHING;
            for &p in &h.quad {
                r.extend_with(p);
            }
            if let Some(c) = h.clip {
                let mut cr = Rect::NOTHING;
                for &p in &c {
                    cr.extend_with(p);
                }
                r = r.intersect(cr);
            }
            r = r.intersect(clip_rect);
            if !r.is_positive() {
                continue;
            }
            if !is_slider_or_drag {
                let inside_scroll = h.scroll_ancestor.is_some()
                    || (!scrolling_hits.is_empty()
                        && scrolling_hits.iter().any(|(sf, _)| {
                            point_in_quad(&sf.quad, r.center())
                                && sf.clip.is_none_or(|c| point_in_quad(&c, r.center()))
                        }));
                if inside_scroll {
                    continue;
                }
                if is_active_panel {
                    if r.width() * r.height() > clip_area * 0.65 {
                        continue;
                    }
                    if scrolling_hits.iter().any(|(_, sr)| sr.is_positive() && sr.intersects(r)) {
                        continue;
                    }
                }
            }
            out.push(r);
        }
        *self.drag_rects_cache.borrow_mut() = Some((key, out.clone()));
        out
    }

    pub fn core_direct_drag_rects(&self, clip_rect: Rect) -> Vec<Rect> {
        let key = (self.hits_gen, rect_bits(clip_rect));
        if let Some((k, cached)) = self.core_drag_rects_cache.borrow().as_ref() {
            if *k == key {
                return cached.clone();
            }
        }
        let mut out = self.direct_drag_rects(clip_rect);
        if !self.hits.iter().any(|h| h.opaque_core) {
            *self.core_drag_rects_cache.borrow_mut() = Some((key, out.clone()));
            return out;
        }
        let clip_area = (clip_rect.width() * clip_rect.height()).max(1.0);
        let scrolling_hits: Vec<(&Hit, Rect)> = self
            .hits
            .iter()
            .filter(|h| h.scrolling)
            .map(|h| {
                let mut sr = Rect::NOTHING;
                for &p in &h.quad {
                    sr.extend_with(p);
                }
                if let Some(c) = h.clip {
                    let mut cr = Rect::NOTHING;
                    for &p in &c {
                        cr.extend_with(p);
                    }
                    sr = sr.intersect(cr);
                }
                (h, sr.intersect(clip_rect))
            })
            .collect();
        for h in &self.hits {
            if h.scrolling
                || h.textbox
                || h.drag
                || h.scrollbar.is_some()
                || h.button
                || (h.active && h.painted)
            {
                continue;
            }
            if !h.painted || !h.opaque_core {
                continue;
            }
            let mut r = Rect::NOTHING;
            for &p in &h.quad {
                r.extend_with(p);
            }
            if let Some(c) = h.clip {
                let mut cr = Rect::NOTHING;
                for &p in &c {
                    cr.extend_with(p);
                }
                r = r.intersect(cr);
            }
            r = r.intersect(clip_rect);
            if !r.is_positive() || r.width() * r.height() > clip_area * 0.65 {
                continue;
            }
            let overlaps_scroll = h.scroll_ancestor.is_some()
                || scrolling_hits.iter().any(|(sf, sr)| {
                    (sr.is_positive() && sr.intersects(r))
                        || (point_in_quad(&sf.quad, r.center())
                            && sf.clip.is_none_or(|c| point_in_quad(&c, r.center())))
                });
            if overlaps_scroll {
                continue;
            }
            out.push(r);
        }
        *self.core_drag_rects_cache.borrow_mut() = Some((key, out.clone()));
        out
    }

    /// Screen-space bounding rects of visible `ScrollingFrame`s (clipped to `clip_rect`).
    pub fn scrolling_frame_rects(&self, clip_rect: Rect) -> Vec<Rect> {
        let key = (self.hits_gen, rect_bits(clip_rect));
        if let Some((k, cached)) = self.scroll_rects_cache.borrow().as_ref() {
            if *k == key {
                return cached.clone();
            }
        }
        let mut out = Vec::new();
        for h in &self.hits {
            if !h.scrolling || h.scrollbar.is_some() {
                continue;
            }
            let mut r = Rect::NOTHING;
            for &p in &h.quad {
                r.extend_with(p);
            }
            if let Some(c) = h.clip {
                let mut cr = Rect::NOTHING;
                for &p in &c {
                    cr.extend_with(p);
                }
                r = r.intersect(cr);
            }
            r = r.intersect(clip_rect);
            if r.is_positive() {
                out.push(r);
            }
        }
        *self.scroll_rects_cache.borrow_mut() = Some((key, out.clone()));
        out
    }
}

/// Where a SurfaceGui / BillboardGui is drawn, its canvas size and distance.
/// Whether a SurfaceGui canvas (corners top-left, top-right, bottom-left)
/// can colour a pixel of the view: on screen it must overlap the view and
/// hold a pixel centre. Behind the camera in part counts as yes.
fn surface_in_view(view_proj: &glam::Mat4, rect: Rect, ppp: f32, tl: Vec3, tr: Vec3, bl: Vec3) -> bool {
    let mut s = Rect::NOTHING;
    for p in [tl, tr, bl, tr + bl - tl] {
        let c = *view_proj * p.extend(1.0);
        if c.w <= 1e-4 {
            return true;
        }
        let ndc = c.truncate() / c.w;
        s.extend_with(Pos2::new(
            rect.min.x + (ndc.x + 1.0) * 0.5 * rect.width(),
            rect.min.y + (1.0 - ndc.y) * 0.5 * rect.height(),
        ));
    }
    // (+ a pixel for the tessellator's feathering)
    let s = s.expand(1.0 / ppp).intersect(rect);
    s.is_positive() && contains_pixel_center(s.min.x, s.max.x, ppp)
        && contains_pixel_center(s.min.y, s.max.y, ppp)
}

fn contains_pixel_center(lo: f32, hi: f32, ppp: f32) -> bool {
    let lo = lo * ppp - 0.5;
    let hi = hi * ppp - 0.5;
    hi - lo > 1.0 || hi.floor() >= lo.ceil()
}

fn place_3d(
    d: &Document,
    cam: &Camera,
    view_proj: &glam::Mat4,
    rect: Rect,
    g: Ref,
    model_centers: &mut HashMap<Ref, Option<(Vec3, Vec3)>>,
) -> Option<(Target, [f32; 2], f32)> {
    let class = d.class_of(g)?;
    let adornee = match d.prop(g, "Adornee") {
        Some(Variant::Ref(a)) if d.exists(a) => Some(a),
        _ => None,
    };
    let host = adornee.unwrap_or(d.dom.get_by_ref(g)?.parent());
    let host_class = d.class_of(host)?;
    if class == "SurfaceGui" {
        if !doc::is_a(&host_class, "BasePart") {
            return None;
        }
        let spec = SurfaceSpec::read(d, g)?;
        return spec.place(d, cam);
    }
    // BillboardGui: over a part, attachment or model.
    let part_position = |r| match d.prop(r, "CFrame") {
        Some(Variant::CFrame(cf)) => Some(Vec3::new(cf.position.x, cf.position.y, cf.position.z)),
        _ => None,
    };
    let part_half = |r| {
        let sz = vec3_of(d.prop(r, "Size")).unwrap_or(Vec3::new(4.0, 1.0, 2.0));
        if let Some(xf) = xform_of(d, r) {
            let h = sz * 0.5;
            xf.rot.x_axis.abs() * h.x + xf.rot.y_axis.abs() * h.y + xf.rot.z_axis.abs() * h.z
        } else {
            sz * 0.5
        }
    };
    let (base, half_ext) = if doc::is_a(&host_class, "BasePart") {
        (part_position(host)?, part_half(host))
    } else if doc::is_a(&host_class, "Attachment") {
        let xf = rustudio_core::attachment::world(d, host, host_class == "Bone")?;
        (xf.pos, Vec3::ZERO)
    } else if doc::is_a(&host_class, "Model") {
        (*model_centers.entry(host).or_insert_with(|| {
            let mut lo = Vec3::splat(f32::INFINITY);
            let mut hi = Vec3::splat(f32::NEG_INFINITY);
            let mut any = false;
            for i in d.dom.descendants_of(host) {
                if doc::is_a(&i.class, "BasePart") && i.class != "Terrain" {
                    let r = i.referent();
                    if let Some(pos) = part_position(r) {
                        let ext = part_half(r);
                        lo = lo.min(pos - ext);
                        hi = hi.max(pos + ext);
                        any = true;
                    }
                }
            }
            any.then(|| ((lo + hi) * 0.5, (hi - lo) * 0.5))
        }))?
    } else {
        return None;
    };
    let world_off = vec3_of(d.prop(g, "StudsOffsetWorldSpace")).unwrap_or(Vec3::ZERO);
    let cam_off = vec3_of(d.prop(g, "StudsOffset")).unwrap_or(Vec3::ZERO);
    let ext_world = vec3_of(d.prop(g, "ExtentsOffsetWorldSpace")).unwrap_or(Vec3::ZERO);
    let ext_cam = vec3_of(d.prop(g, "ExtentsOffset")).unwrap_or(Vec3::ZERO);
    let p = base
        + world_off
        + ext_world * half_ext
        + cam.right() * (cam_off.x + ext_cam.x * half_ext.x)
        + cam.up() * (cam_off.y + ext_cam.y * half_ext.y)
        - cam.forward() * (cam_off.z + ext_cam.z * half_ext.z);
    let dist = (p - cam.pos).length();
    let max = num(d, g, "MaxDistance", 0.0);
    if max > 0.0 && max.is_finite() && dist > max {
        return None;
    }
    let clip = *view_proj * p.extend(1.0);
    if clip.w <= 1e-4 {
        return None;
    }
    let ndc = clip.truncate() / clip.w;
    let c = Pos2::new(
        rect.min.x + (ndc.x + 1.0) * 0.5 * rect.width(),
        rect.min.y + (1.0 - ndc.y) * 0.5 * rect.height(),
    );
    let s = udim2(d, g, "Size");
    // Size: scale in studs, offset in pixels.
    // (by view-space depth, not distance: Studio's 230 px at 10 studs
    // off-axis is depth's 229.76, distance's would be 229.46)
    let depth = (p - cam.pos).dot(cam.forward());
    let px_per_stud =
        rect.height() / (2.0 * depth.max(0.01) * (cam.fov_deg.to_radians() * 0.5).tan());
    // Whole pixels, rounded, as Studio's AbsoluteSize (Studio 2026-11-16, a
    // 4 x 0.75-stud tag: 80x15 at 30 studs, 7.5 → 8, 2.25 → 2, 0.9 → 1;
    // descendants lay out in the rounded box, and sub-pixel motion changes
    // nothing — the test place's 200 NPC name tags re-walked every frame on
    // ~1e-6 stud jitter).
    let raw_canvas = [(s[0] * px_per_stud + s[1]).round(), (s[2] * px_per_stud + s[3]).round()];
    if raw_canvas[0] <= 0.0 || raw_canvas[1] <= 0.0 {
        return None;
    }
    let canvas = [raw_canvas[0].min(8192.0), raw_canvas[1].min(8192.0)];
    // SizeOffset shifts the billboard center in fractions of its rendered size
    // (+X right, +Y up in Roblox's screen-space offset convention).
    let size_off = vec2(d, g, "SizeOffset", [0.0, 0.0]);
    let c = Pos2::new(c.x + size_off[0] * canvas[0], c.y - size_off[1] * canvas[1]);
    Some((Target::Billboard(c, p), canvas, dist))
}

/// A SurfaceGui / BillboardGui's light (round 23, linear): Brightness where
/// LightInfluence is 0, the light on its face where it is 1, between in
/// between. The light: Ambient, OutdoorAmbient and the sun on the face
/// (0.5 × Lighting.Brightness × N·L), unshadowed and without local lights
/// (an estimate). The world GUI pass then tone-maps it with the scene.
/// (tools/fidelity gui-depth: Studio shows LightInfluence 0 colours through
/// its tone curve: red 255 → 224, Brightness 2 grey 0.4 → 148.)
fn world_gui_light([li, bright]: [f32; 2], scene_light: impl FnOnce() -> f32) -> f32 {
    if li <= 0.0 {
        return bright;
    }
    bright * (1.0 - li) + scene_light() * li
}

/// A world GUI's LightInfluence (0..1) and Brightness (≥ 0).
fn light_props(d: &Document, g: Ref) -> [f32; 2] {
    [num(d, g, "LightInfluence", 1.0).clamp(0.0, 1.0), num(d, g, "Brightness", 1.0).max(0.0)]
}

/// What a SurfaceGui's placement reads from itself and which part it is on
/// (`place_3d`). Kept from frame to frame (Gui::surface_specs, dropped by
/// the journal): a game's ~970 world SurfaceGuis read ~15 properties each a
/// frame for this. The part's CFrame and Size are read each frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SurfaceSpec {
    enabled: bool,
    host: Ref,
    /// The Adornee as set, and whether it existed (else the parent hosts).
    adornee: Option<(Ref, bool)>,
    face: u32,
    max_distance: f32,
    /// SizingMode PixelsPerStud: the PixelsPerStud; FixedSize: None.
    pixels_per_stud: Option<f32>,
    canvas_size: [f32; 2],
    on_top: bool,
    light_props: [f32; 2],
    z_offset: i64,
}

impl SurfaceSpec {
    /// None: not a SurfaceGui on a part (it draws nowhere).
    fn read(d: &Document, g: Ref) -> Option<SurfaceSpec> {
        if d.class_of(g)? != "SurfaceGui" {
            return None;
        }
        let adornee = match d.prop(g, "Adornee") {
            Some(Variant::Ref(a)) if !a.is_none() => Some((a, d.exists(a))),
            _ => None,
        };
        let host = match adornee {
            Some((a, true)) => a,
            _ => d.dom.get_by_ref(g)?.parent(),
        };
        if !doc::is_a(&d.class_of(host)?, "BasePart") {
            return None;
        }
        let on_top = boolp(d, g, "AlwaysOnTop", false);
        Some(SurfaceSpec {
            enabled: boolp(d, g, "Enabled", true),
            host,
            adornee,
            face: enum_u32(d.prop(g, "Face")).unwrap_or(5),
            max_distance: num(d, g, "MaxDistance", 0.0),
            pixels_per_stud: (enum_u32(d.prop(g, "SizingMode")).unwrap_or(0) == 1)
                .then(|| num(d, g, "PixelsPerStud", 50.0)),
            canvas_size: vec2(d, g, "CanvasSize", [800.0, 600.0]),
            on_top,
            light_props: if on_top { [0.0; 2] } else { light_props(d, g) },
            z_offset: num(d, g, "ZOffset", 0.0) as i64,
        })
    }

    /// Still what `read` would give: the journal drops it on any write to
    /// the GUI or a reparent; an Adornee appearing or going is checked here.
    fn current(&self, d: &Document) -> bool {
        self.adornee.is_none_or(|(a, existed)| d.exists(a) == existed) && d.exists(self.host)
    }

    /// Where it is drawn this frame: its canvas corners on the part's face,
    /// canvas size and distance; None when the face looks away or it is
    /// beyond MaxDistance.
    fn place(&self, d: &Document, cam: &Camera) -> Option<(Target, [f32; 2], f32)> {
        let host = self.host;
        let xf = xform_of(d, host)?;
        let h = vec3_of(d.prop(host, "Size")).unwrap_or(Vec3::ONE) * 0.5;
        // Face (NormalId): Right 0, Top 1, Back 2, Left 3, Bottom 4, Front 5 → (normal, canvas right, canvas up).
        let (n, right, up) = match self.face {
            0 => (Vec3::X, -Vec3::Z, Vec3::Y),
            1 => (Vec3::Y, Vec3::X, -Vec3::Z),
            2 => (Vec3::Z, Vec3::X, Vec3::Y),
            3 => (-Vec3::X, Vec3::Z, Vec3::Y),
            4 => (-Vec3::Y, Vec3::X, Vec3::Z),
            _ => (-Vec3::Z, -Vec3::X, Vec3::Y),
        };
        let (wr, hu) = ((right * h).length(), (up * h).length());
        let centre = n * (n * h).length() + n * mech::GUI_SURFACE_LIFT;
        let mid = xf.apply(centre);
        // Only seen from in front of the face.
        if (xf.rot * n).dot(cam.pos - mid) <= 0.0 {
            return None;
        }
        let max = self.max_distance;
        let dist = (mid - cam.pos).length();
        if max > 0.0 && dist > max {
            return None;
        }
        // SizingMode: FixedSize 0 (CanvasSize), PixelsPerStud 1.
        let canvas = match self.pixels_per_stud {
            Some(pps) => [wr * 2.0 * pps, hu * 2.0 * pps],
            None => self.canvas_size,
        };
        let tl = xf.apply(centre - right * wr + up * hu);
        let tr = xf.apply(centre + right * wr + up * hu);
        let bl = xf.apply(centre - right * wr - up * hu);
        Some((Target::Surface { tl, tr, bl }, canvas, dist))
    }

    /// `place`, from `geo` while the host part's CFrame and Size are the
    /// same bit for bit as when it was worked out (only the camera tests
    /// run again; the same arithmetic, so the same result).
    fn place_kept(&self, d: &Document, cam: &Camera, geo: &mut Option<SurfaceGeo>) -> Option<(Target, [f32; 2], f32)> {
        thread_local! {
            static KEYS: (rbx_dom_weak::Ustr, rbx_dom_weak::Ustr) =
                (rbx_dom_weak::ustr("CFrame"), rbx_dom_weak::ustr("Size"));
        }
        let (kc, ks) = KEYS.with(|k| *k);
        let inst = d.dom.get_by_ref(self.host)?;
        let (Some(Variant::CFrame(cf)), Some(Variant::Vector3(size))) = (inst.properties.get(&kc), inst.properties.get(&ks)) else {
            *geo = None;
            return self.place(d, cam);
        };
        let o = &cf.orientation;
        let key = SurfaceGeoKey {
            cframe: [
                cf.position.x, cf.position.y, cf.position.z,
                o.x.x, o.x.y, o.x.z, o.y.x, o.y.y, o.y.z, o.z.x, o.z.y, o.z.z,
            ].map(f32::to_bits),
            size: [size.x, size.y, size.z].map(f32::to_bits),
            spec: *self,
        };
        if geo.as_ref().is_none_or(|g| g.key != key) {
            *geo = SurfaceGeo::new(self, d, key);
        }
        let g = geo.as_ref()?;
        // Only seen from in front of the face.
        if g.facing.dot(cam.pos - g.mid) <= 0.0 {
            return None;
        }
        let max = self.max_distance;
        let dist = (g.mid - cam.pos).length();
        if max > 0.0 && dist > max {
            return None;
        }
        Some((Target::Surface { tl: g.tl, tr: g.tr, bl: g.bl }, g.canvas, dist))
    }
}

/// A world root's place in the frame's world GUI triangles (`Gui::draw`).
enum WorldPart {
    Batches(Vec<rustudio_render::world_gui::GuiBatch>),
    Job(usize),
}

/// A world SurfaceGui's kept canvas triangles to project this frame.
struct SurfaceJob {
    tl: Vec3,
    tr: Vec3,
    bl: Vec3,
    canvas: [f32; 2],
    light: f32,
    items: Vec<(Rect, Arc<Mesh>)>,
}

#[derive(Default)]
struct SurfaceOut {
    batches: Vec<rustudio_render::world_gui::GuiBatch>,
    n_in: u64,
    n_out: u64,
}

/// What projecting a world SurfaceGui reads from the frame (the same
/// arithmetic `Gui::draw`'s closures use for every other root).
struct SurfaceView {
    view_proj: glam::Mat4,
    view_proj_rz: glam::Mat4,
    cam_pos: Vec3,
    rect: Rect,
    ppp: f32,
}

impl SurfaceView {
    /// A canvas point's world point.
    fn point(&self, j: &SurfaceJob, p: Pos2) -> Vec3 {
        let (u, v) = (p.x / j.canvas[0].max(1.0), p.y / j.canvas[1].max(1.0));
        j.tl + (j.tr - j.tl) * u + (j.bl - j.tl) * v
    }

    /// A world point's screen position and clip-space w.
    fn project_w(&self, world: Vec3) -> Option<(Pos2, f32)> {
        let rect = self.rect;
        let clip = self.view_proj * world.extend(1.0);
        if clip.w <= 1e-4 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        Some((
            Pos2::new(
                rect.min.x + (ndc.x + 1.0) * 0.5 * rect.width(),
                rect.min.y + (1.0 - ndc.y) * 0.5 * rect.height(),
            ),
            clip.w,
        ))
    }

    /// A world point's reverse-Z depth and distance from the camera.
    fn depth_at(&self, w: Vec3) -> (f32, f32) {
        let c = self.view_proj_rz * w.extend(1.0);
        let dist = (w - self.cam_pos).length();
        (if c.w <= 1e-6 { 1.0 } else { c.z / c.w }, dist)
    }

    /// Whether canvas bounds `b` can colour a pixel of the view (unknown,
    /// behind the camera, counts as yes).
    fn on_screen(&self, j: &SurfaceJob, b: Rect) -> bool {
        let mut s = Rect::NOTHING;
        for p in [b.left_top(), b.right_top(), b.right_bottom(), b.left_bottom()] {
            match self.project_w(self.point(j, p)) {
                Some((q, _)) => s.extend_with(q),
                None => return true,
            }
        }
        let s = s.intersect(self.rect);
        s.is_positive() && contains_pixel_center(s.min.x, s.max.x, self.ppp)
            && contains_pixel_center(s.min.y, s.max.y, self.ppp)
    }

    /// One SurfaceGui's triangles in the view (split where perspective
    /// would bend them: `subdivide_known`), as world GUI vertices.
    fn project(&self, j: &SurfaceJob) -> SurfaceOut {
        let mut out = SurfaceOut::default();
        let rect = self.rect;
        let mut known: Vec<(Pos2, Vec3)> = Vec::new();
        let mut seen: Vec<Option<(Pos2, Vec3)>> = Vec::new();
        let seen_at = |p: Pos2| -> Option<(Pos2, f32, Vec3)> {
            let w = self.point(j, p);
            let (p, cw) = self.project_w(w)?;
            Some((p, cw, w))
        };
        let width = rect.width().max(1.0);
        let height = rect.height().max(1.0);
        let vertex = |v: &Vertex, p: Pos2, (depth, dist): (f32, f32)| rustudio_render::world_gui::GuiVertex {
            ndc: [
                (p.x - rect.min.x) / width * 2.0 - 1.0,
                1.0 - (p.y - rect.min.y) / height * 2.0,
            ],
            depth,
            uv: [v.uv.x, v.uv.y],
            color: v.color.to_array(),
            light: [j.light; 3],
            dist,
            alpha_mul: 1.0,
            ..Default::default()
        };
        for (bounds, retained) in &j.items {
            if !self.on_screen(j, *bounds) {
                continue;
            }
            out.n_in += retained.indices.len() as u64 / 3;
            known.clear();
            let (mut b, mut wlo, mut whi) = (Rect::NOTHING, f32::INFINITY, 0.0f32);
            let all = retained.vertices.iter().all(|v| {
                let w = self.point(j, v.pos);
                let Some((p, cw)) = self.project_w(w) else { return false };
                known.push((p, w));
                b.extend_with(p);
                wlo = wlo.min(cw);
                whi = whi.max(cw);
                true
            });
            let split = if all {
                subdivide_known(retained.as_ref(), mech::GUI_SURFACE_AFFINE_ERR_PX, rect, seen_at, b, wlo, whi, &mut seen)
            } else {
                // (behind the camera in part: drawn as nothing)
                None
            };
            let mesh = split.as_ref().unwrap_or(retained.as_ref());
            out.n_out += mesh.indices.len() as u64 / 3;
            if mesh.is_empty() || !all {
                continue;
            }
            match &split {
                None => {
                    let verts = mesh.vertices.iter().zip(&known).map(|(v, (p, w))| vertex(v, *p, self.depth_at(*w)));
                    rustudio_render::world_gui::push(&mut out.batches, mesh.texture_id, verts, &mesh.indices);
                }
                // (split: each new vertex as `subdivide_known` projected it;
                // one behind the camera drops the mesh)
                Some(mesh) => {
                    if seen.iter().all(Option::is_some) {
                        let verts = mesh.vertices.iter().zip(&seen).map(|(v, s)| {
                            let (p, w) = s.expect("all seen");
                            vertex(v, p, self.depth_at(w))
                        });
                        rustudio_render::world_gui::push(&mut out.batches, mesh.texture_id, verts, &mesh.indices);
                    }
                }
            }
        }
        out
    }

    /// Every job's triangles, in job order: on this thread, or split into
    /// runs of about equal vertex counts over a few threads when the frame
    /// has many (each job's output is the same either way).
    fn project_all(&self, jobs: &[SurfaceJob]) -> Vec<SurfaceOut> {
        // (RUSTUDIO_GUI_THREAD_VERTS: another share per thread, for tests)
        static PER_THREAD: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let per_thread = *PER_THREAD.get_or_init(|| {
            std::env::var("RUSTUDIO_GUI_THREAD_VERTS").ok().and_then(|v| v.parse().ok()).filter(|v| *v > 0).unwrap_or(8192)
        });
        let verts: Vec<usize> = jobs.iter().map(|j| j.items.iter().map(|(_, m)| m.vertices.len()).sum()).collect();
        let total: usize = verts.iter().sum();
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).saturating_sub(1).clamp(1, 4);
        let parts = (total / per_thread).clamp(1, threads);
        if parts == 1 || std::env::var_os("RUSTUDIO_GUI_ONE_THREAD").is_some() {
            return jobs.iter().map(|j| self.project(j)).collect();
        }
        // Contiguous runs of jobs, cut where the running vertex count passes
        // each share.
        let mut cuts = vec![0];
        let mut acc = 0;
        for (i, v) in verts.iter().enumerate() {
            acc += v;
            if acc * parts >= total * cuts.len() && cuts.len() < parts && i + 1 < jobs.len() {
                cuts.push(i + 1);
            }
        }
        cuts.push(jobs.len());
        let runs: Vec<&[SurfaceJob]> = cuts.windows(2).map(|w| &jobs[w[0]..w[1]]).collect();
        std::thread::scope(|scope| {
            let handles: Vec<_> = runs[1..]
                .iter()
                .map(|run| scope.spawn(move || run.iter().map(|j| self.project(j)).collect::<Vec<_>>()))
                .collect();
            let mut out: Vec<SurfaceOut> = runs[0].iter().map(|j| self.project(j)).collect();
            for h in handles {
                out.extend(h.join().expect("GUI projection thread"));
            }
            out
        })
    }
}

/// A drawn root's own properties the draw reads (gui.rs `root_props`).
#[derive(Clone, Copy)]
pub(crate) struct RootProps {
    global_z: bool,
    screen_gui: bool,
    clips: bool,
    active: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct SurfaceGeoKey {
    cframe: [u32; 12],
    size: [u32; 3],
    spec: SurfaceSpec,
}

/// What `SurfaceSpec::place` works out from the part alone (gui.rs
/// `surface_geo`): the face's outward normal and middle, the canvas
/// corners and size.
#[derive(Clone, Copy)]
pub(crate) struct SurfaceGeo {
    key: SurfaceGeoKey,
    facing: Vec3,
    mid: Vec3,
    tl: Vec3,
    tr: Vec3,
    bl: Vec3,
    canvas: [f32; 2],
}

impl SurfaceGeo {
    /// `SurfaceSpec::place`'s camera-free part, line for line.
    fn new(spec: &SurfaceSpec, d: &Document, key: SurfaceGeoKey) -> Option<SurfaceGeo> {
        let host = spec.host;
        let xf = xform_of(d, host)?;
        let h = vec3_of(d.prop(host, "Size")).unwrap_or(Vec3::ONE) * 0.5;
        let (n, right, up) = match spec.face {
            0 => (Vec3::X, -Vec3::Z, Vec3::Y),
            1 => (Vec3::Y, Vec3::X, -Vec3::Z),
            2 => (Vec3::Z, Vec3::X, Vec3::Y),
            3 => (-Vec3::X, Vec3::Z, Vec3::Y),
            4 => (-Vec3::Y, Vec3::X, Vec3::Z),
            _ => (-Vec3::Z, -Vec3::X, Vec3::Y),
        };
        let (wr, hu) = ((right * h).length(), (up * h).length());
        let centre = n * (n * h).length() + n * mech::GUI_SURFACE_LIFT;
        let mid = xf.apply(centre);
        let canvas = match spec.pixels_per_stud {
            Some(pps) => [wr * 2.0 * pps, hu * 2.0 * pps],
            None => spec.canvas_size,
        };
        Some(SurfaceGeo {
            key,
            facing: xf.rot * n,
            mid,
            tl: xf.apply(centre - right * wr + up * hu),
            tr: xf.apply(centre + right * wr + up * hu),
            bl: xf.apply(centre - right * wr - up * hu),
            canvas,
        })
    }
}

/// The light `world_gui_light` mixes in: Ambient, OutdoorAmbient and the sun
/// on a face with this normal, or, with no normal, the whole sun (Studio's
/// particle and trail shaders light without N·L, round 25). The Lighting
/// terms are read once for a frame's world GUIs.
#[derive(Clone, Copy)]
struct SceneLight {
    ambient: f32,
    /// The sun's irradiance (0 below the horizon) and its direction.
    sun: Option<(f32, Vec3)>,
}

impl SceneLight {
    fn of(d: &Document) -> SceneLight {
        let root = d.dom.root_ref();
        let lighting = d.find_child(root, "Lighting");
        let get = |k: &str| lighting.and_then(|l| d.prop(l, k));
        let rgb = |k: &str, dflt: [u8; 3]| -> [u8; 3] {
            match get(k) {
                Some(Variant::Color3(c)) => [c.r, c.g, c.b].map(|x| (x.clamp(0.0, 1.0) * 255.0) as u8),
                Some(Variant::Color3uint8(c)) => [c.r, c.g, c.b],
                _ => dflt,
            }
        };
        let luma = |v: Vec3| v.x * 0.299 + v.y * 0.587 + v.z * 0.114;
        let amb = rustudio_render::lighting::sq(rgb("Ambient", mech::AMBIENT));
        let out = rustudio_render::lighting::sq(rgb("OutdoorAmbient", mech::OUTDOOR_AMBIENT));
        let ambient = luma(amb) + (luma(out) - luma(amb)).max(0.0);
        let clock = rustudio_render::lighting::clock_hours(get("ClockTime"), get("TimeOfDay"));
        let lat = f32_of(get("GeographicLatitude")).unwrap_or(mech::GEOGRAPHIC_LATITUDE);
        let sun = rustudio_render::lighting::sun_direction(clock, lat);
        let brightness = f32_of(get("Brightness")).unwrap_or(mech::LIGHT_BRIGHTNESS);
        SceneLight {
            ambient,
            sun: (sun.y > 0.0).then(|| (mech::SUN_IRRADIANCE_PER_BRIGHTNESS * brightness, sun)),
        }
    }

    fn on(&self, normal: Option<Vec3>) -> f32 {
        let sun_light = match self.sun {
            Some((irradiance, sun)) => irradiance * normal.map_or(1.0, |n| n.dot(sun).max(0.0)),
            None => 0.0,
        };
        (self.ambient + sun_light).max(0.0)
    }
}


/// The Scale of a UIScale directly under a LayerCollector (1 without one).
fn root_ui_scale(d: &Document, g: Ref) -> f32 {
    child_of_class(d, g, "UIScale").map_or(1.0, |s| num(d, s, "Scale", 1.0))
}


#[cfg(test)]
mod surface_spec_tests {
    use super::*;
    use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
    use rbx_dom_weak::{ustr, InstanceBuilder};

    #[test]
    fn surface_specs_follow_the_journal_and_place_like_before() {
        let mut d = Document::empty();
        let root = d.dom.root_ref();
        let ws = d.insert(root, InstanceBuilder::new("Workspace"));
        let at = |x: f32| CFrame::new(Vector3::new(x, 0.0, 0.0), Matrix3::identity());
        let part = d.insert(ws, InstanceBuilder::new("Part")
            .with_property("Size", Vector3::new(4.0, 2.0, 1.0))
            .with_property("CFrame", at(0.0)));
        let other = d.insert(ws, InstanceBuilder::new("Part")
            .with_property("Size", Vector3::new(8.0, 2.0, 1.0))
            .with_property("CFrame", at(20.0)));
        let sg = d.insert(part, InstanceBuilder::new("SurfaceGui"));
        let mut gui = Gui::default();
        gui.sync_roots(&mut d);
        assert!(gui.world_roots.contains(&sg));
        let mut cam = Camera::default();
        // In front of the Front face (−Z).
        cam.pos = Vec3::new(0.0, 0.0, -10.0);
        let spec = SurfaceSpec::read(&d, sg).unwrap();
        let Some((Target::Surface { tl, tr, bl }, canvas, dist)) = spec.place(&d, &cam) else { panic!() };
        assert_eq!(canvas, [800.0, 600.0]);
        assert!((dist - (10.0 - 0.5 - mech::GUI_SURFACE_LIFT)).abs() < 1e-4);
        assert!((tl - Vec3::new(2.0, 1.0, -0.5 - mech::GUI_SURFACE_LIFT)).length() < 1e-4, "{tl}");
        assert!((tr - Vec3::new(-2.0, 1.0, -0.5 - mech::GUI_SURFACE_LIFT)).length() < 1e-4, "{tr}");
        assert!((bl - Vec3::new(2.0, -1.0, -0.5 - mech::GUI_SURFACE_LIFT)).length() < 1e-4, "{bl}");
        // From behind the face it is not drawn.
        cam.pos = Vec3::new(0.0, 0.0, 10.0);
        assert!(spec.place(&d, &cam).is_none());
        cam.pos = Vec3::new(0.0, 0.0, -10.0);

        // A property write drops it; so does moving it to another part.
        gui.surface_specs.insert(sg, spec);
        d.set_prop_live(sg, ustr("PixelsPerStud"), Variant::Float32(10.0));
        gui.sync_roots(&mut d);
        assert!(!gui.surface_specs.contains_key(&sg));
        gui.surface_specs.insert(sg, spec);
        // The part's own CFrame and Size are read each frame.
        d.set_prop_live(part, ustr("CFrame"), Variant::CFrame(at(1.0)));
        gui.sync_roots(&mut d);
        assert_eq!(gui.surface_specs.get(&sg), Some(&spec));
        let moved = spec.place(&d, &cam).unwrap();
        assert!(matches!(moved.0, Target::Surface { tl, .. } if (tl.x - 3.0).abs() < 1e-4));
        // `place_kept` gives `place`'s result bit for bit, its kept corners
        // following the part's CFrame and Size.
        let bits = |p: Option<(Target, [f32; 2], f32)>| p.map(|(t, c, dist)| {
            let Target::Surface { tl, tr, bl } = t else { panic!() };
            ([tl, tr, bl].map(|v| v.to_array().map(f32::to_bits)), c.map(f32::to_bits), dist.to_bits())
        });
        let mut geo = None;
        let turned = Xform { pos: Vec3::new(1.5, -2.25, 0.3), rot: Mat3::from_euler(glam::EulerRot::XYZ, 0.3, -1.1, 0.7) }.to_cframe();
        for (cf, size, eye) in [
            (at(1.0), Vector3::new(4.0, 2.0, 1.0), Vec3::new(0.0, 0.0, -10.0)),
            (at(1.0), Vector3::new(4.0, 2.0, 1.0), Vec3::new(0.3, 1.7, -7.1)),
            (at(1.0), Vector3::new(4.0, 2.0, 1.0), Vec3::new(0.0, 0.0, 10.0)),
            (turned, Vector3::new(4.0, 2.0, 1.0), Vec3::new(0.3, 1.7, -7.1)),
            (turned, Vector3::new(3.0, 5.5, 0.2), Vec3::new(-6.0, 2.0, -3.0)),
            (turned, Vector3::new(3.0, 5.5, 0.2), Vec3::new(6.0, -2.0, 3.0)),
        ] {
            d.set_prop_live(part, ustr("CFrame"), Variant::CFrame(cf));
            d.set_prop_live(part, ustr("Size"), Variant::Vector3(size));
            cam.pos = eye;
            assert_eq!(bits(spec.place_kept(&d, &cam, &mut geo)), bits(spec.place(&d, &cam)), "{eye}");
        }
        cam.pos = Vec3::new(0.0, 0.0, -10.0);
        d.set_prop_live(part, ustr("CFrame"), Variant::CFrame(at(1.0)));
        d.set_prop_live(part, ustr("Size"), Variant::Vector3(Vector3::new(4.0, 2.0, 1.0)));
        d.reparent(&[sg], other);
        gui.sync_roots(&mut d);
        assert!(!gui.surface_specs.contains_key(&sg));
        let spec = SurfaceSpec::read(&d, sg).unwrap();
        assert_eq!(spec.host, other);
        // An Adornee that goes away hands the GUI back to its parent.
        gui.surface_specs.insert(sg, spec);
        d.set_prop_live(sg, ustr("Adornee"), Variant::Ref(part));
        gui.sync_roots(&mut d);
        let spec = SurfaceSpec::read(&d, sg).unwrap();
        assert_eq!(spec.host, part);
        assert!(spec.current(&d));
        d.dom.destroy(part);
        assert!(!spec.current(&d));
        assert_eq!(SurfaceSpec::read(&d, sg).map(|s| s.host), Some(other));
    }
}

#[cfg(test)]
mod surface_job_tests {
    use super::*;

    /// Splitting the frame's SurfaceGui jobs over threads returns, job for
    /// job and bit for bit, what projecting them in order on one thread does.
    #[test]
    fn threaded_surface_projection_matches_one_thread() {
        let mut cam = Camera::default();
        cam.pos = Vec3::new(3.0, 2.0, -12.0);
        let rect = Rect::from_min_size(Pos2::new(10.0, 20.0), egui::vec2(1280.0, 720.0));
        let view = SurfaceView {
            view_proj: cam.view_proj(rect),
            view_proj_rz: cam.view_proj_reverse_z(rect),
            cam_pos: cam.pos,
            rect,
            ppp: 1.0,
        };
        let mut seed = 7u32;
        let mut rnd = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32
        };
        let jobs: Vec<SurfaceJob> = (0..60)
            .map(|k| {
                let o = cam.pos + cam.forward() * (6.0 + rnd() * 30.0) + cam.right() * (rnd() * 30.0 - 15.0) + cam.up() * (rnd() * 10.0 - 5.0);
                let items = (0..1 + k % 5)
                    .map(|_| {
                        let mut m = Mesh::default();
                        for q in 0..400 {
                            let (x, y) = (rnd() * 760.0, rnd() * 560.0);
                            let e = if q % 50 == 0 { 400.0 } else { 30.0 };
                            let base = m.vertices.len() as u32;
                            for (dx, dy) in [(0.0, 0.0), (e, 0.0), (e, e), (0.0, e)] {
                                m.vertices.push(Vertex {
                                    pos: Pos2::new(x + dx, y + dy),
                                    uv: Pos2::new(rnd(), rnd()),
                                    color: Color32::from_rgba_premultiplied(q as u8, 200, 30, 255),
                                });
                            }
                            m.indices.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
                        }
                        (Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0)), Arc::new(m))
                    })
                    .collect();
                SurfaceJob {
                    tl: o,
                    tr: o + cam.right() * 8.0 + cam.forward() * (6.0 * rnd() - 3.0),
                    bl: o - cam.up() * 6.0 + cam.forward() * (30.0 * rnd()),
                    canvas: [800.0, 600.0],
                    light: 0.5 + rnd(),
                    items,
                }
            })
            .collect();
        let one: Vec<SurfaceOut> = jobs.iter().map(|j| view.project(j)).collect();
        let many = view.project_all(&jobs);
        assert_eq!(one.len(), many.len());
        let bytes = |o: &SurfaceOut| {
            o.batches
                .iter()
                .map(|b| (b.texture, format!("{:?}", b.vertices), b.indices.clone()))
                .collect::<Vec<_>>()
        };
        let mut drawn = 0;
        for (a, b) in one.iter().zip(&many) {
            assert_eq!((a.n_in, a.n_out), (b.n_in, b.n_out));
            assert_eq!(bytes(a), bytes(b));
            drawn += a.batches.iter().map(|b| b.indices.len()).sum::<usize>();
        }
        assert!(drawn > 100_000, "{drawn}");
        assert!(one.iter().any(|o| o.n_out > o.n_in), "some meshes split");
    }
}

#[cfg(test)]
mod billboard_canvas_tests {
    use super::*;

    #[test]
    fn archived_canvas_only_drops_for_a_relevant_property_mark() {
        let d = Document::empty();
        let root = Ref::new();
        let other_root = Ref::new();
        let label = Ref::new();
        let mut gui = Gui {
            roots_doc: d.id,
            ..Gui::default()
        };
        let output = || RootCache {
            key: [24; 14],
            shapes: Vec::new(),
            hits: Vec::new(),
            ui2d: (0, 0),
            vfs: Vec::new(),
            citems: Vec::new(),
            lhits: Vec::new(),
        };
        gui.cache.insert(root, output());
        gui.root_boxes.insert(root, Vec::new());
        gui.cache_owned.insert(root, (vec![(label, label)], vec![root]));
        gui.reuse_billboard_canvas(root, [36; 14]);
        gui.cache.insert(other_root, output());
        gui.root_boxes.insert(other_root, Vec::new());
        gui.cache_owned.insert(other_root, (vec![(other_root, other_root)], vec![other_root]));
        gui.reuse_billboard_canvas(other_root, [36; 14]);

        gui.cache_marks(&d, &doc::Marks::Some(vec![
            doc::Mark::Prop(Ref::new(), rbx_dom_weak::ustr("CFrame")),
        ]));
        assert!(gui.billboard_canvases.contains_key(&root));

        gui.cache_marks(&d, &doc::Marks::Some(vec![
            doc::Mark::Prop(label, rbx_dom_weak::ustr("Text")),
        ]));
        assert!(!gui.billboard_canvases.contains_key(&root));
        assert!(!gui.billboard_archive_owner.contains_key(&label));
        assert!(gui.billboard_canvases.contains_key(&other_root));
    }

    #[test]
    fn returning_to_a_canvas_restores_the_layout_and_dependencies() {
        let root = Ref::new();
        let child = Ref::new();
        let make_output = |key| RootCache {
            key, shapes: Vec::new(), hits: Vec::new(), ui2d: (0, 0),
            vfs: Vec::new(), citems: Vec::new(), lhits: Vec::new(),
        };
        let mut gui = Gui::default();
        let small_key = [24; 14];
        let large_key = [36; 14];
        let small = GuiBox { size: [24.0, 24.0], ..GuiBox::default() };
        let large = GuiBox { size: [36.0, 36.0], ..GuiBox::default() };
        gui.cache.insert(root, make_output(small_key));
        gui.root_boxes.insert(root, vec![(child, small)]);
        gui.cache_owned.insert(root, (vec![(child, child)], vec![root]));
        gui.reuse_billboard_canvas(root, large_key);

        gui.cache.insert(root, make_output(large_key));
        gui.layout.insert(child, large);
        gui.layout_from.insert(root, vec![child]);
        gui.root_boxes.insert(root, vec![(child, large)]);
        gui.reuse_billboard_canvas(root, small_key);

        assert_eq!(gui.cache[&root].key, small_key);
        assert_eq!(gui.layout[&child], small);
        assert_eq!(gui.cache_owner[&child].0, root);
    }
}

#[cfg(test)]
mod touch_scroll_tests {
    use super::*;

    fn hit(r: Ref, x0: f32, y0: f32, x1: f32, y1: f32, button: bool, scrolling: bool) -> Hit {
        Hit {
            r,
            quad: [Pos2::new(x0, y0), Pos2::new(x1, y0), Pos2::new(x1, y1), Pos2::new(x0, y1)],
            clip: None,
            button,
            textbox: false,
            sink: button,
            active: button,
            scrolling,
            scroll_ancestor: None,
            page_layout: None,
            drag: false,
            painted: true,
            scrollbar: None,
            opaque_core: false,
        }
    }

    /// A finger dragged over a ScrollingFrame scrolls it (the canvas
    /// follows the finger, then keeps going when the finger leaves moving),
    /// and the button it landed on in the list is not clicked by the lift.
    /// The frame has Active off: the finger is still the camera's (`sunk`
    /// comes from the button it landed on, as in Roblox).
    #[test]
    fn a_finger_drags_a_scrolling_frame_and_does_not_click_through_it() {
        let (sf, button) = (Ref::new(), Ref::new());
        let mut gui = Gui { input_inset: Some(0.0), ..Gui::default() };
        gui.hits.push(hit(sf, 0.0, 0.0, 200.0, 400.0, false, true));
        gui.hits.push(hit(button, 0.0, 0.0, 200.0, 50.0, true, false));
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let touch = |state, x: f32, y: f32| GuiTouch { id: 3, state, pos: Pos2::new(x, y) };
        let out = gui.touch_input(&[touch(TouchState::Begin, 100.0, 40.0)], rect);
        assert!(out[0].sunk && out[0].began_on == vec![button], "{:?} {:?}", out[0].sunk, out[0].began_on);
        assert!(gui.events.iter().any(|e| matches!(e, GuiEvent::ScrollDrag(r, [0.0, 0.0]) if *r == sf)), "{:?}", gui.events);
        gui.events.clear();
        gui.touch_input(&[touch(TouchState::Change, 100.0, 20.0)], rect);
        gui.touch_input(&[touch(TouchState::Change, 100.0, 10.0)], rect);
        let drags: Vec<[f32; 2]> = gui.events.iter().filter_map(|e| match e {
            GuiEvent::ScrollDrag(r, d) if *r == sf => Some(*d),
            _ => None,
        }).collect();
        assert_eq!(drags, vec![[0.0, 20.0], [0.0, 10.0]], "{:?}", gui.events);
        gui.events.clear();
        gui.touch_input(&[touch(TouchState::End, 100.0, 10.0)], rect);
        let names: Vec<&str> = gui.events.iter().filter_map(|e| match e {
            GuiEvent::Fire(r, n, _) if *r == button => Some(*n),
            _ => None,
        }).collect();
        assert!(names.contains(&"MouseButton1Up") && !names.contains(&"MouseButton1Click") && !names.contains(&"Activated"), "{names:?}");
        assert!(gui.events.iter().any(|e| matches!(e, GuiEvent::Fling(r, [_, vy]) if *r == sf && *vy > 0.0)), "{:?}", gui.events);
        assert!(gui.touch_fingers.is_empty());

        // A tap on the button, with the frame under it: a click, no scroll.
        gui.events.clear();
        gui.touch_input(&[touch(TouchState::Begin, 100.0, 40.0)], rect);
        gui.touch_input(&[touch(TouchState::Change, 102.0, 41.0)], rect);
        gui.touch_input(&[touch(TouchState::End, 102.0, 41.0)], rect);
        let names: Vec<&str> = gui.events.iter().filter_map(|e| match e {
            GuiEvent::Fire(r, n, _) if *r == button => Some(*n),
            _ => None,
        }).collect();
        assert!(names.contains(&"MouseButton1Click") && names.contains(&"Activated"), "{names:?}");
        assert!(!gui.events.iter().any(|e| matches!(e, GuiEvent::Fling(..))), "{:?}", gui.events);

        // A frame that doesn't scroll (ScrollingEnabled off: `scrolling`
        // false) is dragged over like any frame.
        gui.hits[0].scrolling = false;
        gui.events.clear();
        gui.touch_input(&[touch(TouchState::Begin, 100.0, 300.0)], rect);
        gui.touch_input(&[touch(TouchState::Change, 100.0, 200.0)], rect);
        gui.touch_input(&[touch(TouchState::End, 100.0, 200.0)], rect);
        assert!(!gui.events.iter().any(|e| matches!(e, GuiEvent::ScrollDrag(..) | GuiEvent::Fling(..))), "{:?}", gui.events);
    }
}

#[cfg(test)]
mod device_emulator_tests {
    use super::*;

    #[test]
    fn disabled_by_default_returns_full_viewport_and_no_frame() {
        let vp = Rect::from_min_size(Pos2::new(10.0, 20.0), egui::vec2(800.0, 480.0));
        Gui::set_device_emulator_enabled(false);
        assert_eq!(Gui::active_screen_rect(vp, false), vp);
        assert!(Gui::device_emulator_frame_rects(vp).is_none());
    }

    #[test]
    fn ultrawide_edit_viewport_clamps_starter_gui_aspect_without_emulator() {
        Gui::set_device_emulator_enabled(false);
        // Ultra-wide landscape Android edit strip (~4.5:1) when side panels are minimized.
        let strip = Rect::from_min_size(Pos2::new(12.0, 140.0), egui::vec2(950.0, 210.0));
        let fitted = Gui::active_screen_rect(strip, false);
        assert!(fitted.left() > strip.left() && fitted.right() < strip.right());
        assert_eq!(fitted.top(), strip.top());
        assert_eq!(fitted.bottom(), strip.bottom());
        let aspect = fitted.width() / fitted.height();
        assert!((aspect - 2.0).abs() < 0.02, "expected ~2.0 aspect, got {aspect:.3}");
        assert!((fitted.center().x - strip.center().x).abs() <= 1.0);
        // Playtest mode always uses the full viewport verbatim.
        assert_eq!(Gui::active_screen_rect(strip, true), strip);
        // Ultra-narrow vertical strip also clamps cleanly.
        let narrow = Rect::from_min_size(Pos2::new(0.0, 0.0), egui::vec2(120.0, 500.0));
        let fitted_v = Gui::active_screen_rect(narrow, false);
        assert_eq!(fitted_v.left(), narrow.left());
        assert_eq!(fitted_v.right(), narrow.right());
        assert!(fitted_v.top() > narrow.top() && fitted_v.bottom() < narrow.bottom());
        let aspect_v = fitted_v.width() / fitted_v.height();
        assert!((aspect_v - 0.45).abs() < 0.02, "expected ~0.45 aspect, got {aspect_v:.3}");
        assert_eq!(Gui::active_screen_rect(narrow, true), narrow);
    }

    #[test]
    fn scale_based_circle_button_stays_square_on_ultrawide_edit_strip() {
        Gui::set_device_emulator_enabled(false);
        // Mobile HUD circular ImageButton sized with pure UDim2 Scale (0.08 x 0.16 = 1:1 at 2:1).
        let strip = Rect::from_min_size(Pos2::new(0.0, 140.0), egui::vec2(950.0, 210.0));
        let gui = Gui::default();
        let (_target, canvas, _off) = gui.screen_root(strip, Some(0), 0.0, [0.0; 4], false);
        let btn_w = 0.08 * canvas[0];
        let btn_h = 0.16 * canvas[1];
        assert!(
            (btn_w / btn_h - 1.0).abs() < 0.02,
            "expected circular button (~1:1), got {btn_w:.1}x{btn_h:.1} on canvas {canvas:?}"
        );
    }

    #[test]
    fn all_presets_fit_inside_viewport_with_bezel_and_top_bar_clearance() {
        let vp = Rect::from_min_size(Pos2::new(0.0, 0.0), egui::vec2(960.0, 540.0));
        for preset in 0..DEVICE_PRESETS.len() {
            for landscape in [true, false] {
                let cfg = DeviceEmulatorConfig {
                    enabled: true,
                    preset,
                    landscape,
                    scale: None,
                };
                let (screen, chassis) = Gui::compute_device_emulator_rects(vp, cfg);
                assert!(chassis.left() >= vp.left(), "preset {preset} landscape={landscape} left clip");
                assert!(chassis.right() <= vp.right(), "preset {preset} landscape={landscape} right clip");
                assert!(chassis.top() >= vp.top() + 36.0, "preset {preset} landscape={landscape} overlaps top bar");
                assert!(chassis.bottom() <= vp.bottom(), "preset {preset} landscape={landscape} bottom clip");
                assert!(screen.left() > chassis.left() && screen.right() < chassis.right());
                assert!(screen.top() > chassis.top() && screen.bottom() < chassis.bottom());
                let spec = DEVICE_PRESETS[preset];
                let expected = if landscape {
                    spec.width as f32 / spec.height as f32
                } else {
                    spec.height as f32 / spec.width as f32
                };
                let actual = screen.width() / screen.height();
                assert!(
                    (actual - expected).abs() < 0.03,
                    "preset {preset} landscape={landscape}: expected aspect {expected:.3}, got {actual:.3}"
                );
            }
        }
    }

    #[test]
    fn device_emulator_stays_active_during_playtest_and_tracks_touch_presets() {
        let vp = Rect::from_min_size(Pos2::new(0.0, 0.0), egui::vec2(1280.0, 720.0));
        Gui::set_device_emulator_scale(None);
        Gui::set_device_emulator_preset(0); // Desktop 1080p
        Gui::set_device_emulator_landscape(true);
        Gui::set_device_emulator_enabled(true);
        assert!(!Gui::device_emulator_is_touch());
        let play_screen = Gui::active_screen_rect(vp, true);
        assert_ne!(play_screen, vp);
        assert!(Gui::active_display_scale(vp, true) < 1.0);

        Gui::set_device_emulator_preset(1); // iPhone 15
        assert!(Gui::device_emulator_is_touch());
        Gui::set_device_emulator_landscape(false);
        let portrait_screen = Gui::active_screen_rect(vp, true);
        assert!(portrait_screen.height() > portrait_screen.width());

        // Touch coordinate mapping maps screen-space points inside letterboxed rect to logical coords.
        let mut gui = Gui::default();
        let scale = Gui::active_display_scale(vp, true);
        let sample = Pos2::new(
            portrait_screen.left() + 100.0 * scale,
            portrait_screen.top() + (80.0 + mech::GUI_TOP_INSET) * scale,
        );
        let outs = gui.touch_input(
            &[GuiTouch {
                id: 99,
                state: crate::gui::TouchState::Begin,
                pos: sample,
            }],
            vp,
        );
        assert_eq!(outs.len(), 1);
        assert!((outs[0].x - 100.0).abs() < 0.5, "got x={}", outs[0].x);
        assert!((outs[0].y - 80.0).abs() < 0.5, "got y={}", outs[0].y);

        Gui::set_device_emulator_enabled(false);
        assert!(!Gui::device_emulator_is_touch());
        assert_eq!(Gui::active_screen_rect(vp, true), vp);
    }
}

#[cfg(test)]
mod direct_drag_rects_tests {
    use super::*;

    fn mk_hit(r: Ref, rect: Rect) -> Hit {
        Hit {
            r,
            quad: [
                Pos2::new(rect.min.x, rect.min.y),
                Pos2::new(rect.max.x, rect.min.y),
                Pos2::new(rect.max.x, rect.max.y),
                Pos2::new(rect.min.x, rect.max.y),
            ],
            clip: None,
            button: false,
            textbox: false,
            sink: false,
            active: false,
            scrolling: false,
            scroll_ancestor: None,
            page_layout: None,
            drag: false,
            painted: true,
            scrollbar: None,
            opaque_core: false,
        }
    }

    #[test]
    fn excludes_active_only_container_frames_and_keeps_buttons_scrollbars_draggables() {
        let vp = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let container_rect = vp;
        let btn_rect = Rect::from_min_size(Pos2::new(20.0, 20.0), egui::vec2(100.0, 40.0));
        let drag_rect = Rect::from_min_size(Pos2::new(160.0, 20.0), egui::vec2(80.0, 80.0));
        let sb_rect = Rect::from_min_size(Pos2::new(780.0, 50.0), egui::vec2(12.0, 120.0));

        let mut container = mk_hit(Ref::new(), container_rect);
        container.active = true;
        container.sink = true;

        let mut btn = mk_hit(Ref::new(), btn_rect);
        btn.button = true;
        btn.active = true;

        let mut draggable = mk_hit(Ref::new(), drag_rect);
        draggable.drag = true;

        let mut scrollbar = mk_hit(Ref::new(), sb_rect);
        scrollbar.scrollbar = Some(ScrollBarHit {
            vertical: true,
            max_scroll: 400.0,
            track_travel: 200.0,
            thumb_len: 120.0,
            current_cp: 0.0,
        });

        let mut gui = Gui::default();
        gui.hits.extend([container, btn, draggable, scrollbar]);

        let rects = gui.direct_drag_rects(vp);
        assert!(
            !rects.contains(&container_rect),
            "Active-only container Frame must not hijack direct_drag_rects"
        );
        assert_eq!(rects, vec![btn_rect, drag_rect, sb_rect]);
    }

    #[test]
    fn mouse_wheel_over_child_button_bubbles_to_scrolling_frame() {
        let vp = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 400.0));
        let sf = Ref::new();
        let btn = Ref::new();

        let mut sf_hit = mk_hit(sf, Rect::from_min_size(Pos2::new(20.0, 20.0), egui::vec2(200.0, 200.0)));
        sf_hit.scrolling = true;
        sf_hit.active = true;
        sf_hit.sink = true;

        let mut btn_hit = mk_hit(btn, Rect::from_min_size(Pos2::new(30.0, 30.0), egui::vec2(160.0, 40.0)));
        btn_hit.button = true;
        btn_hit.active = true;
        btn_hit.sink = true;
        btn_hit.scroll_ancestor = Some(sf);

        let mut gui = Gui::default();
        gui.hits.extend([sf_hit, btn_hit]);
        gui.pointer_override = Some(Pos2::new(80.0, 50.0));

        let ctx = egui::Context::default();
        let mut raw = egui::RawInput::default();
        raw.screen_rect = Some(vp);
        raw.events.push(egui::Event::PointerMoved(Pos2::new(80.0, 50.0)));
        raw.events.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: egui::vec2(0.0, -1.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        });
        let mut out = ctx.run_ui(raw, |ui| {
            let resp = ui.interact(vp, ui.id().with("vp"), egui::Sense::click_and_drag());
            let took = gui.input(ui.ctx(), &resp, vp);
            assert!(took, "mouse wheel over child button must be consumed by ScrollingFrame");
        });
        out.textures_delta.clear();

        assert!(gui.wheel_sunk(), "wheel_sunk must be true");
        assert!(
            gui.events.iter().any(|e| matches!(e, GuiEvent::Scroll(r, [_, dy]) if *r == sf && *dy > 0.0)),
            "expected GuiEvent::Scroll on enclosing ScrollingFrame, got {:?}",
            gui.events
        );
    }

    #[test]
    fn touch_drag_over_active_frame_and_button_inside_scrolling_frame_bubbles_scroll() {
        let vp = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 400.0));
        let sf = Ref::new();
        let card = Ref::new();
        let btn = Ref::new();
        let modal = Ref::new();

        let mut sf_hit = mk_hit(sf, Rect::from_min_size(Pos2::new(20.0, 20.0), egui::vec2(200.0, 200.0)));
        sf_hit.scrolling = true;

        // Active child Frame inside ScrollingFrame (must NOT block scroll bubbling).
        let mut card_hit = mk_hit(card, Rect::from_min_size(Pos2::new(30.0, 30.0), egui::vec2(180.0, 60.0)));
        card_hit.active = true;
        card_hit.sink = true;
        card_hit.scroll_ancestor = Some(sf);

        let mut btn_hit = mk_hit(btn, Rect::from_min_size(Pos2::new(40.0, 40.0), egui::vec2(120.0, 40.0)));
        btn_hit.button = true;
        btn_hit.active = true;
        btn_hit.sink = true;
        btn_hit.scroll_ancestor = Some(sf);

        let mut gui = Gui::default();
        gui.hits.extend([sf_hit.clone(), card_hit, btn_hit]);

        // Dragging on the child button inside the Active Frame must scroll the enclosing ScrollingFrame.
        let t = |state: TouchState, x: f32, y: f32| GuiTouch { id: 7, state, pos: Pos2::new(x, y) };
        gui.touch_input(&[t(TouchState::Begin, 80.0, 55.0)], vp);
        gui.touch_input(&[t(TouchState::Change, 80.0, 30.0)], vp);
        gui.touch_input(&[t(TouchState::End, 80.0, 30.0)], vp);

        assert!(
            gui.events.iter().any(|e| matches!(e, GuiEvent::ScrollDrag(r, [_, dy]) if *r == sf && *dy > 0.0)),
            "expected ScrollDrag on enclosing ScrollingFrame, got {:?}",
            gui.events
        );
        assert!(
            !gui.events.iter().any(|e| matches!(e, GuiEvent::Fire(r, "MouseButton1Click", _) if *r == btn)),
            "dragging to scroll must not fire button click"
        );

        // A modal Active Frame NOT inside the ScrollingFrame (scroll_ancestor = None) still blocks background scroll.
        let mut modal_hit = mk_hit(modal, Rect::from_min_size(Pos2::new(20.0, 20.0), egui::vec2(200.0, 200.0)));
        modal_hit.active = true;
        modal_hit.sink = true;
        gui.hits.clear();
        gui.events.clear();
        gui.hits.extend([sf_hit, modal_hit]);

        gui.touch_input(&[t(TouchState::Begin, 80.0, 55.0)], vp);
        gui.touch_input(&[t(TouchState::Change, 80.0, 30.0)], vp);
        gui.touch_input(&[t(TouchState::End, 80.0, 30.0)], vp);
        assert!(
            !gui.events.iter().any(|e| matches!(e, GuiEvent::ScrollDrag(..))),
            "modal Active Frame outside ScrollingFrame must block background scroll: {:?}",
            gui.events
        );
    }
}
