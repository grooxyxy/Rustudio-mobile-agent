//! Where dock panels open, and panels popped out into their own OS windows.
//!
//! Placement: a table (`PLACEMENTS`), one row per panel, of where Studio
//! docks it by default. Only the 3D view and script tabs share the centre
//! tab group; everything else docks around it (Output at the bottom,
//! Explorer / Properties at the right, Toolbox / Terrain Editor at the
//! left) or goes back where it was last (`Home`, kept with the layout).
//! The rows follow app/STUDIO-PANELS.md (a survey of Studio 0.744: shipped
//! plugins' DockWidgetPluginGuiInfo InitialDockState plus what the live
//! Studio showed); update them from there.
//!
//! Pop-out: each tab has a button next to its close × (vendor/egui_dock,
//! `TabViewer::show_pop_out_button`) that moves it into its own OS window
//! (an egui immediate viewport: its own surface on the wgpu renderer, so it
//! can sit on another monitor). Inside such a window the same button docks
//! the tab back, and closing the window docks all of its tabs back. A
//! popped window holds its own `DockState`, so several tabs can share one
//! (tab menu > Move to window) and be split / rearranged inside it; a tab
//! dragged out of a dock (egui_dock's floating window) becomes a popped
//! window too. Each window has a stable app id, `rustudio-panel-<key>`
//! (Wayland app_id / X11 WM_CLASS), so a window manager rule can pin it to
//! a monitor where the window can't place itself (Wayland).

use std::collections::HashMap;

use egui_dock::{DockState, Node, NodeIndex, SurfaceIndex, TabPath};
use serde::{Deserialize, Serialize};

use crate::app::Tab;

/// Which side of the 3D view a panel docks on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spot {
    /// The centre tab group, with the 3D view (scripts only).
    Center,
    /// A column left of everything, full height.
    Left,
    /// A column right of everything, full height.
    Right,
    /// Under the 3D view (between the side columns).
    Bottom,
    /// A narrow strip under everything, full width (the Command Bar).
    BottomFull,
    /// Across the centre column, above the 3D view's tab group (a plugin
    /// widget docked Top: ).
    Top,
}

/// A spot relative to another panel (by key), tried before the side.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Near {
    /// A tab in the same group as this panel.
    TabWith(&'static str),
    /// A new group under this panel's group, taking `1 - f` of it.
    Below(&'static str, f32),
    /// A new group above this panel's group, taking `f` of it.
    Above(&'static str, f32),
}

/// One panel's row: where it opens.
#[derive(Debug, Clone, Copy)]
pub struct Placement {
    /// `Tab::key` (also the popped window's app id: `rustudio-panel-<key>`).
    pub key: &'static str,
    pub title: &'static str,
    pub spot: Spot,
    /// Tried in order before falling back to `spot`.
    pub near: &'static [Near],
    /// Share of the window a new side group takes (Left / Right / Bottom).
    pub size: f32,
    /// Studio opens it floating rather than docked: rustudio opens it as a
    /// popped-out window.
    pub floats: bool,
}

const fn row(key: &'static str, title: &'static str, spot: Spot, near: &'static [Near], size: f32) -> Placement {
    Placement { key, title, spot, near, size, floats: false }
}

const fn float(key: &'static str, title: &'static str) -> Placement {
    Placement { key, title, spot: Spot::Bottom, near: &[], size: 0.3, floats: true }
}

use Near::{Above, Below, TabWith};
use Spot::{Bottom, BottomFull, Center, Left, Right};

/// Studio's default dock spots, from app/STUDIO-PANELS.md. A panel with no
/// `near` match joins a group already on its side (bottom tools tab
/// together with Output, left tools with the Toolbox, …), else splits a
/// new one off. Rows for panels rustudio doesn't have yet are here so they
/// open in the right place when they're added.
pub const PLACEMENTS: &[Placement] = &[
    // Documents: the centre group.
    row("viewport", "Viewport", Center, &[], 0.0),
    row("script", "Script", Center, &[], 0.0),
    row("subplace", "Place", Center, &[], 0.0),
    row("object_browser", "Object Browser", Center, &[], 0.0),
    // Left (top): Explorer & Toolbox tabbed together; Left (bottom): Output under Explorer.
    // Right: Properties, Asset Manager, and Terrain Editor tabbed together.
    row("explorer", "Explorer", Left, &[Above("output", 0.62)], 0.24),
    row("properties", "Properties", Right, &[TabWith("asset_manager"), TabWith("terrain_editor")], 0.24),
    row("asset_manager", "Asset Manager", Right, &[TabWith("properties"), TabWith("terrain_editor")], 0.24),
    row("terrain_editor", "Terrain Editor", Right, &[TabWith("properties"), TabWith("asset_manager")], 0.24),
    row("file_sync", "File Sync", Right, &[TabWith("properties")], 0.24),
    row("tag_editor", "Tag Editor", Right, &[], 0.2),
    row("collision_groups", "Collision Groups", Right, &[], 0.24),
    row("live_collaborators", "Live Collaborators", Right, &[], 0.2),
    row("controller_emulator", "Controller Emulator", Right, &[], 0.2),
    row("style_editor", "Style Editor", Right, &[], 0.24),
    // Left.
    row("toolbox", "Toolbox", Left, &[TabWith("explorer")], 0.24),
    row("output", "Output", Left, &[Below("explorer", 0.62), Below("toolbox", 0.62)], 0.24),
    row("find_in_place", "Find in Place", Left, &[], 0.2),
    row("align", "Align", Left, &[], 0.18),
    row("insert_object", "Insert Object", Left, &[], 0.18),
    row("perf_diagnostics", "Performance Diagnostics", Left, &[], 0.2),
    row("script_activity", "Script Activity", Left, &[], 0.22),
    row("task_scheduler", "Task Scheduler", Left, &[], 0.22),
    row("localization_tools", "Localization Tools", Left, &[], 0.2),
    row("activity_history", "Activity History", Left, &[], 0.2),
    row("drafts", "Drafts", Left, &[], 0.2),
    row("material_generator", "Material Generator", Left, &[], 0.22),
    row("player_emulator", "Player Emulator", Left, &[], 0.2),
    row("accessory_editor", "Accessory", Left, &[], 0.2),
    row("avatar_setup", "Setup", Left, &[], 0.22),
    // Bottom, under the 3D view (Animation Editor / RuANIMATOR and bottom tool groups).
    row("avatar_settings", "Avatar Settings", Bottom, &[TabWith("output")], 0.24),
    row("script_analysis", "Script Analysis", Bottom, &[TabWith("output")], 0.22),
    row("run_script", "Run Script", Bottom, &[TabWith("output")], 0.24),
    row("breakpoints", "Breakpoints", Bottom, &[TabWith("watch"), TabWith("call_stack")], 0.22),
    row("watch", "Watch", Bottom, &[TabWith("breakpoints"), TabWith("call_stack")], 0.22),
    row("call_stack", "Call Stack", Bottom, &[TabWith("breakpoints"), TabWith("watch")], 0.22),
    row("material_manager", "Material Manager", Bottom, &[], 0.22),
    row("clip_editor", "Animation Editor", Bottom, &[], 0.25),
    row("ru_animator", "RuANIMATOR", Bottom, &[], 0.32),
    row("scene_analysis", "Scene Analysis", Bottom, &[], 0.22),
    // A narrow full-width strip under all the panes.
    row("command_bar", "Command Bar", BottomFull, &[], 0.05),
    // Studio opens these floating.
    float("manage_plugins", "Manage Plugins"),
    float("version_history", "Version History"),
    float("microprofiler", "MicroProfiler"),
];

/// Where Studio docks a plugin's DockWidgetPluginGui for its
/// InitialDockState (measured in Studio, screen ui-docks-toolbars-main.jpg):
/// Left in a group of its own at the bottom of the left column (under the
/// Toolbox / Terrain Editor), Right under Properties, Top across the centre
/// column above the 3D view, Bottom across the whole window under the
/// panes, Float in its own window. Further widgets with the same state tab
/// with the first (`place`).
pub fn plugin_placement(key: &'static str, state: &str) -> Placement {
    const LEFT: &[Near] = &[Below("terrain_editor", 0.62), Below("toolbox", 0.62)];
    const RIGHT: &[Near] = &[Below("properties", 0.55)];
    match state {
        "Left" => row(key, "Plugin", Left, LEFT, 0.15),
        "Right" => row(key, "Plugin", Right, RIGHT, 0.1),
        "Top" => row(key, "Plugin", Spot::Top, &[], 0.16),
        "Bottom" => row(key, "Plugin", BottomFull, &[], 0.16),
        _ => float(key, "Plugin"),
    }
}

/// The row for `key` (unknown keys dock at the bottom).
pub fn placement(key: &str) -> Placement {
    if let Some((k, state)) = crate::plugin_host::widgets_ui::slot_placement(key) {
        return plugin_placement(k, &state);
    }
    PLACEMENTS
        .iter()
        .copied()
        .find(|p| p.key == key)
        .unwrap_or(row("other", "Panel", Spot::Bottom, &[], 0.24))
}


/// Which edge rail a minimized/collapsed panel docks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RailSide {
    Left,
    Right,
    Bottom,
}

/// Minimum usable width in logical points for left/right docked side panels.
pub const SIDE_PANEL_MIN_PX: f32 = 175.0;
/// Minimum fraction of workspace width for left/right docked side panels.
pub const SIDE_PANEL_MIN_FRAC: f32 = 0.15;
/// Maximum fraction of workspace width for left/right docked side panels.
pub const SIDE_PANEL_MAX_FRAC: f32 = 0.42;
/// Minimum fraction of workspace width reserved for the 3D viewport.
pub const VIEWPORT_MIN_WIDTH_FRAC: f32 = 0.28;
/// Minimum fraction of workspace height for bottom docked panels.
pub const BOTTOM_PANEL_MIN_FRAC: f32 = 0.14;
/// Maximum fraction of workspace height for bottom docked panels.
pub const BOTTOM_PANEL_MAX_FRAC: f32 = 0.50;

/// Returns the Tabler vector icon name for a panel key.
pub fn tab_icon_name(key: &str) -> &'static str {
    match key {
        "viewport" => "cube",
        "subplace" => "world",
        "explorer" => "list-tree",
        "toolbox" => "packages",
        "properties" => "adjustments-horizontal",
        "asset_manager" => "folders",
        "terrain_editor" => "mountain",
        "output" => "terminal-2",
        "clip_editor" | "anim_editor" | "ru_animator" => "movie",
        "script" => "file-code",
        "file_sync" => "refresh-dot",
        "avatar_settings" | "character_builder" | "avatar_setup" | "accessory_editor" => "user-cog",
        "microprofiler" | "perf_diagnostics" => "gauge",
        "find_in_place" | "find_replace" => "search",
        "mcp" => "plug",
        "command_bar" => "terminal",
        "breakpoints" => "point",
        "call_stack" => "stack-2",
        "watch" => "eye",
        "tag_editor" | "style_editor" | "material_manager" | "material_generator" => "tools",
        _ => "puzzle",
    }
}

/// Returns the default edge rail (`Left`, `Right`, or `Bottom`) for a panel key.
pub fn default_rail_side(key: &str) -> RailSide {
    match key {
        "explorer"
        | "toolbox"
        | "align"
        | "insert_object"
        | "drafts"
        | "activity_history"
        | "localization_tools"
        | "player_emulator" => RailSide::Left,
        "properties"
        | "asset_manager"
        | "terrain_editor"
        | "file_sync"
        | "mcp"
        | "avatar_settings"
        | "character_builder"
        | "avatar_setup"
        | "accessory_editor"
        | "tag_editor"
        | "collision_groups"
        | "live_collaborators"
        | "controller_emulator"
        | "style_editor" => RailSide::Right,
        "output"
        | "clip_editor"
        | "anim_editor"
        | "find_in_place"
        | "find_replace"
        | "command_bar"
        | "script_analysis"
        | "run_script"
        | "breakpoints"
        | "watch"
        | "call_stack"
        | "material_manager"
        | "scene_analysis"
        | "microprofiler"
        | "perf_diagnostics"
        | "script_activity"
        | "task_scheduler" => RailSide::Bottom,
        other => match placement(other).spot {
            Spot::Left => RailSide::Left,
            Spot::Right => RailSide::Right,
            Spot::Bottom | Spot::BottomFull | Spot::Top | Spot::Center => RailSide::Bottom,
        },
    }
}

/// Infers which edge rail a currently-docked `tab` belongs to based on its live
/// position relative to `Tab::Viewport` in the dock tree (falling back to
/// [`default_rail_side`] when not docked or when in its default bottom-oriented slot).
pub fn infer_rail_side(dock: &DockState<Tab>, tab: &Tab) -> RailSide {
    let default_side = default_rail_side(tab.key());
    let tree = dock.main_surface();
    let Some((tab_node, _)) = tree.find_tab(tab) else {
        return default_side;
    };
    let Some((vp_node, _)) = tree.find_tab(&Tab::Viewport) else {
        return default_side;
    };
    if tab_node == vp_node {
        return default_side;
    }

    // Collect ancestors from tab_node up to root, tracking which child branch we came from.
    let mut tab_ancestors: Vec<(NodeIndex, bool)> = Vec::new();
    let mut cur = tab_node;
    while let Some(p) = cur.parent() {
        tab_ancestors.push((p, cur.is_left()));
        cur = p;
    }

    // Walk up from vp_node until we hit the lowest common ancestor with tab_node.
    let mut vp_cur = vp_node;
    while let Some(p) = vp_cur.parent() {
        if let Some(&(_, tab_on_left)) = tab_ancestors.iter().find(|(anc, _)| *anc == p) {
            return match &tree[p] {
                Node::Vertical(_) => {
                    if !tab_on_left {
                        RailSide::Bottom
                    } else {
                        default_side
                    }
                }
                Node::Horizontal(_) => {
                    if tab_on_left {
                        // Bottom-default tools (e.g. Output under Explorer) stay on the Bottom rail
                        // unless explicitly dragged to the right side of the viewport.
                        if default_side == RailSide::Bottom {
                            RailSide::Bottom
                        } else {
                            RailSide::Left
                        }
                    } else {
                        RailSide::Right
                    }
                }
                _ => default_side,
            };
        }
        vp_cur = p;
    }

    default_side
}

/// Clamps left, right, and bottom dock splitter fractions on every frame/drag so:
/// - Left and right side panels stay between `max(175px, 15%)` and `42%` of workspace width,
///   while guaranteeing the 3D viewport always retains at least `28%` of workspace width.
/// - Bottom panels stay between `14%` and `50%` of workspace height.
pub fn clamp_dock_splits(dock: &mut DockState<Tab>, workspace_size: egui::Vec2) {
    let ws_w = workspace_size.x;
    let ws_h = workspace_size.y;
    if !ws_w.is_finite() || !ws_h.is_finite() || ws_w <= 1.0 || ws_h <= 1.0 {
        return;
    }

    let tree = dock.main_surface_mut();
    let len = tree.len();
    if len == 0 {
        return;
    }

    fn subtree_has_viewport(tree: &egui_dock::Tree<Tab>, n: NodeIndex, memo: &mut [Option<bool>]) -> bool {
        if n.0 >= tree.len() {
            return false;
        }
        if let Some(v) = memo[n.0] {
            return v;
        }
        let has = match &tree[n] {
            Node::Leaf(l) => l.tabs().iter().any(|t| matches!(t, Tab::Viewport)),
            Node::Horizontal(_) | Node::Vertical(_) => {
                subtree_has_viewport(tree, n.left(), memo)
                    || subtree_has_viewport(tree, n.right(), memo)
            }
            Node::Empty => false,
        };
        memo[n.0] = Some(has);
        has
    }

    let mut memo = vec![None; len];
    let _ = subtree_has_viewport(tree, NodeIndex::root(), &mut memo);

    fn clamp_node(
        tree: &mut egui_dock::Tree<Tab>,
        memo: &[Option<bool>],
        n: NodeIndex,
        node_w: f32,
        node_h: f32,
        ws_w: f32,
        ws_h: f32,
    ) {
        if n.0 >= tree.len() || node_w <= 1.0 || node_h <= 1.0 {
            return;
        }
        let l = n.left();
        let r = n.right();
        let left_has_vp = l.0 < memo.len() && memo[l.0].unwrap_or(false);
        let right_has_vp = r.0 < memo.len() && memo[r.0].unwrap_or(false);

        match &mut tree[n] {
            Node::Horizontal(s) => {
                if !s.fraction.is_finite() {
                    s.fraction = 0.5;
                }
                if right_has_vp && !left_has_vp {
                    // Left side panel split.
                    let min_w = SIDE_PANEL_MIN_PX.max(ws_w * SIDE_PANEL_MIN_FRAC);
                    let max_w_side = ws_w * SIDE_PANEL_MAX_FRAC;
                    let max_w_vp = (node_w - ws_w * VIEWPORT_MIN_WIDTH_FRAC).max(0.0);
                    let max_w = max_w_side.min(max_w_vp);
                    let hi = (max_w / node_w).clamp(0.05, 0.95);
                    let lo = (min_w / node_w).clamp(0.05, hi);
                    s.fraction = s.fraction.clamp(lo, hi);
                } else if left_has_vp && !right_has_vp {
                    // Right side panel split.
                    let min_w = SIDE_PANEL_MIN_PX.max(ws_w * SIDE_PANEL_MIN_FRAC);
                    let max_w_side = ws_w * SIDE_PANEL_MAX_FRAC;
                    let max_w_vp = (node_w - ws_w * VIEWPORT_MIN_WIDTH_FRAC).max(0.0);
                    let max_w = max_w_side.min(max_w_vp);
                    let hi = (max_w / node_w).clamp(0.05, 0.95);
                    let lo = (min_w / node_w).clamp(0.05, hi);
                    let right_f = (1.0 - s.fraction).clamp(lo, hi);
                    s.fraction = 1.0 - right_f;
                } else {
                    s.fraction = s.fraction.clamp(SIDE_PANEL_MIN_FRAC, 1.0 - SIDE_PANEL_MIN_FRAC);
                }
                let f = s.fraction;
                clamp_node(tree, memo, l, node_w * f, node_h, ws_w, ws_h);
                clamp_node(tree, memo, r, node_w * (1.0 - f), node_h, ws_w, ws_h);
            }
            Node::Vertical(s) => {
                if !s.fraction.is_finite() {
                    s.fraction = 0.5;
                }
                if left_has_vp && !right_has_vp {
                    // Bottom panel split under Viewport.
                    let min_h = ws_h * BOTTOM_PANEL_MIN_FRAC;
                    let max_h = ws_h * BOTTOM_PANEL_MAX_FRAC;
                    let hi = (max_h / node_h).clamp(BOTTOM_PANEL_MIN_FRAC, 0.95).min(BOTTOM_PANEL_MAX_FRAC.max(max_h / node_h));
                    let lo = (min_h / node_h).clamp(0.05, hi);
                    let bottom_f = (1.0 - s.fraction).clamp(lo, hi);
                    s.fraction = 1.0 - bottom_f;
                } else if right_has_vp && !left_has_vp {
                    // Top panel split above Viewport.
                    s.fraction = s.fraction.clamp(BOTTOM_PANEL_MIN_FRAC, BOTTOM_PANEL_MAX_FRAC);
                } else {
                    // Internal vertical split inside a side column (e.g. Explorer above Output).
                    s.fraction = s.fraction.clamp(BOTTOM_PANEL_MIN_FRAC, 1.0 - BOTTOM_PANEL_MIN_FRAC);
                }
                let f = s.fraction;
                clamp_node(tree, memo, l, node_w, node_h * f, ws_w, ws_h);
                clamp_node(tree, memo, r, node_w, node_h * (1.0 - f), ws_w, ws_h);
            }
            Node::Leaf(_) | Node::Empty => {}
        }
    }

    clamp_node(tree, &memo, NodeIndex::root(), ws_w, ws_h, ws_w, ws_h);
}

impl Tab {
    /// Tabler vector icon name for this tab (used in dock tab bars and edge rails).
    pub fn icon_name(&self) -> &'static str {
        tab_icon_name(self.key())
    }

    /// A stable name for the panel (placement row, saved homes, app ids).
    pub fn key(&self) -> &'static str {
        match self {
            Tab::Viewport => "viewport",
            Tab::Explorer => "explorer",
            Tab::Properties => "properties",
            Tab::Output => "output",
            Tab::AvatarSettings => "avatar_settings",
            Tab::TerrainEditor => "terrain_editor",
            Tab::AnimEditor => "ru_animator",
            Tab::Toolbox => "toolbox",
            Tab::AssetManager => "asset_manager",
            Tab::FileSync => "file_sync",
            Tab::Profiler => "microprofiler",
            Tab::Script(_) => "script",
            Tab::Subplace(_) => "subplace",
            Tab::Plugin(n) => crate::plugin_host::widgets_ui::slot_key(*n),
        }
    }
}

/// Where a panel sat last in the main window (so it goes back there).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Home {
    /// Complete last topology, including temporarily hidden groups (reserved map entry).
    Topology(String),
    Window(String),
    /// In a tab group with these panels.
    With(Vec<String>),
    /// Alone in a group split off next to these panels' group: `first`
    /// is whether it was the left / top half, `fraction` the split's.
    Split { next_to: Vec<String>, vertical: bool, first: bool, fraction: f32 },
}

fn node_of(tree: &egui_dock::Tree<Tab>, key: &str) -> Option<NodeIndex> {
    tree.find_tab_from(|t| t.key() == key).map(|(n, _)| n)
}

/// Returns the lowest common ancestor of `nodes` in a binary-heap-indexed `egui_dock::Tree`.
fn lowest_common_ancestor(nodes: &[NodeIndex]) -> Option<NodeIndex> {
    let mut iter = nodes.iter().copied();
    let mut lca = iter.next()?;
    for mut other in iter {
        let mut a = lca;
        while a != other {
            if a.0 > other.0 {
                a = a.parent()?;
            } else {
                other = other.parent()?;
            }
        }
        lca = a;
    }
    Some(lca)
}

fn fraction_ok(f: f32) -> f32 {
    if f.is_finite() { f.clamp(0.05, 0.95) } else { 0.5 }
}

/// Docks `tab` in the main window: scripts in the centre group, everything
/// else where it was last (`homes`) or where its `PLACEMENTS` row says;
/// never in the 3D view's group.
pub fn place(dock: &mut DockState<Tab>, tab: Tab, homes: &HashMap<String, Home>) {
    let no_floating_surfaces = dock
        .iter_surfaces_indexed()
        .all(|(i, s)| i.is_main() || s.is_empty());
    let has_plugin_tabs = dock.iter_all_tabs().any(|(_, t)| matches!(t, Tab::Plugin(_)));
    if no_floating_surfaces && !has_plugin_tabs {
        if let Some(Home::Topology(json)) = homes.get("__topology") {
            if let Ok(saved) = serde_json::from_str::<DockState<crate::layout_store::SavedTab>>(json) {
                let mut full = saved.map_tabs(|t| t.tab());
                let visible: Vec<Tab> = dock
                    .main_surface()
                    .tabs()
                    .copied()
                    .filter(|t| crate::layout_store::SavedTab::from_tab(t).is_some())
                    .collect();
                let mut projected = full.clone();
                retain_visible(&mut projected, |t| visible.contains(t));
                // Only replace the tree when `tab` was docked on the main surface in `__topology`
                // and the live main dock is still an exact projection of that topology.
                // A user move while another panel is hidden must never be undone.
                if full.find_main_surface_tab(&tab).is_some()
                    && topology_persistable(&projected) == topology_persistable(dock)
                {
                    // Preserve any open Script / Subplace tabs in the Viewport leaf.
                    let (ephemeral_vp_tabs, active_ephemeral) = dock
                        .find_main_surface_tab(&Tab::Viewport)
                        .and_then(|(vp_node, _)| dock.main_surface()[vp_node].get_leaf())
                        .map(|leaf| {
                            let active_tab = leaf.tabs().get(leaf.active.0).copied();
                            let ephem: Vec<Tab> = leaf
                                .tabs()
                                .iter()
                                .copied()
                                .filter(|t| matches!(t, Tab::Script(_) | Tab::Subplace(_)))
                                .collect();
                            let active_ephem =
                                active_tab.filter(|t| matches!(t, Tab::Script(_) | Tab::Subplace(_)));
                            (ephem, active_ephem)
                        })
                        .unwrap_or_default();

                    sync_fractions(&mut full, dock);
                    let mut restored = full;
                    retain_visible(&mut restored, |t| *t == tab || visible.contains(t));
                    if !ephemeral_vp_tabs.is_empty() {
                        if let Some((vp_node, _)) = restored.find_main_surface_tab(&Tab::Viewport) {
                            for et in ephemeral_vp_tabs {
                                restored.main_surface_mut()[vp_node].append_tab(et);
                            }
                            if let Some(active_et) = active_ephemeral {
                                if let Some(at) = restored.find_tab(&active_et) {
                                    let _ = restored.set_active_tab(at);
                                }
                            }
                        }
                    }
                    *dock = restored;
                    if let Some(at) = dock.find_tab(&tab) {
                        let _ = dock.set_active_tab(at);
                    }
                    return;
                }
            }
        }
    }
    let key = tab.key();
    let p = placement(key);
    let tree = dock.main_surface_mut();
    if tree.root_node().is_none_or(|n| n.is_empty()) {
        tree.push_to_first_leaf(tab);
        return;
    }
    let vp = node_of(tree, "viewport");
    if p.spot == Spot::Center {
        match vp {
            Some(n) => {
                tree.set_focused_node(n);
                tree.push_to_focused_leaf(tab);
            }
            None => tree.push_to_first_leaf(tab),
        }
        return;
    }
    // Where it was last.
    match homes.get(key) {
        Some(Home::With(with)) => {
            for k in with.iter().filter(|k| *k != "viewport" && *k != "script" && *k != "subplace") {
                if let Some(n) = node_of(tree, k) {
                    tree.set_focused_node(n);
                    tree.push_to_focused_leaf(tab);
                    return;
                }
            }
        }
        Some(Home::Split { next_to, vertical, first, fraction }) => {
            let present: Vec<NodeIndex> = next_to.iter().filter_map(|k| node_of(tree, k)).collect();
            if let Some(n) = lowest_common_ancestor(&present) {
                let f = fraction_ok(*fraction);
                let new = match (vertical, first) {
                    (true, true) => tree.split_above(n, f, vec![tab]),
                    (true, false) => tree.split_below(n, f, vec![tab]),
                    (false, true) => tree.split_left(n, f, vec![tab]),
                    (false, false) => tree.split_right(n, f, vec![tab]),
                };
                tree.set_focused_node(new[1]);
                return;
            }
        }
        _ => {}
    }
    // A plugin widget joins another of the same InitialDockState.
    if matches!(tab, Tab::Plugin(_)) {
        let mate = tree.iter().enumerate().find_map(|(i, n)| {
            let tabs = n.get_leaf()?.tabs();
            tabs.iter()
                .any(|t| matches!(t, Tab::Plugin(_)) && *t != tab && placement(t.key()).spot == p.spot && !placement(t.key()).floats)
                .then_some(NodeIndex(i))
        });
        if let Some(n) = mate {
            tree.set_focused_node(n);
            tree.push_to_focused_leaf(tab);
            return;
        }
    }
    // Next to the panels its row names.
    for near in p.near {
        match *near {
            Near::TabWith(k) => {
                if let Some(n) = node_of(tree, k) {
                    tree.set_focused_node(n);
                    tree.push_to_focused_leaf(tab);
                    return;
                }
            }
            Near::Below(k, f) => {
                if let Some(n) = node_of(tree, k) {
                    tree.split_below(n, fraction_ok(f), vec![tab]);
                    return;
                }
            }
            Near::Above(k, f) => {
                if let Some(n) = node_of(tree, k) {
                    tree.split_above(n, fraction_ok(f), vec![tab]);
                    return;
                }
            }
        }
    }
    // A group already on its side (not the 3D view's, not the Command Bar's).
    if p.spot != Spot::BottomFull && p.spot != Spot::Top && !matches!(tab, Tab::Plugin(_)) {
        let side = tree.iter().enumerate().find_map(|(i, n)| {
            let tabs = n.get_leaf()?.tabs();
            let same = tabs.iter().any(|t| {
                let q = placement(t.key());
                // (Explorer/Toolbox and Output stay separate vertical groups on Left;
                // Explorer and Properties stay separate columns.)
                let split_left_pair = (key == "output" && (t.key() == "explorer" || t.key() == "toolbox"))
                    || (t.key() == "output" && (key == "explorer" || key == "toolbox"));
                let pair = |k: &str| k == "explorer" || k == "properties";
                q.spot == p.spot && !q.floats && !split_left_pair && !(pair(key) && pair(t.key()))
            });
            let center = tabs.iter().any(|t| placement(t.key()).spot == Spot::Center);
            (same && !center).then_some(NodeIndex(i))
        });
        if let Some(n) = side {
            tree.set_focused_node(n);
            tree.push_to_focused_leaf(tab);
            return;
        }
    }
    // Its side of the 3D view. (split's fraction is the left / top child's.)
    let size = fraction_ok(p.size);
    match p.spot {
        Spot::BottomFull => {
            tree.split_below(NodeIndex::root(), 1.0 - size, vec![tab]);
        }
        Spot::Left => {
            tree.split_left(NodeIndex::root(), size, vec![tab]);
        }
        Spot::Right => {
            tree.split_right(NodeIndex::root(), 1.0 - size, vec![tab]);
        }
        Spot::Bottom | Spot::Center => {
            tree.split_below(vp.unwrap_or(NodeIndex::root()), 1.0 - size, vec![tab]);
        }
        Spot::Top => {
            tree.split_above(vp.unwrap_or(NodeIndex::root()), size, vec![tab]);
        }
    }
}

// Remove through the same collapse path as interactive closes. Batch retain
// can rebalance an empty sibling subtree differently from sequential closes.
fn retain_visible(dock: &mut DockState<Tab>, keep: impl Fn(&Tab) -> bool) {
    let removed: Vec<_> = dock.iter_all_tabs().filter(|(_, t)| !keep(t)).map(|(_, t)| *t).collect();
    for tab in removed {
        if let Some(at) = dock.find_tab(&tab) { dock.remove_tab(at); }
    }
}

/// Carry resized surviving splits into the remembered tree.
fn sync_fractions(full: &mut DockState<Tab>, live: &DockState<Tab>) {
    let visible = subtree_keys(live.main_surface(), NodeIndex::root());
    let t = full.main_surface_mut();
    for i in 0..t.len() {
        let n = NodeIndex(i);
        if !matches!(t[n], Node::Vertical(_) | Node::Horizontal(_)) { continue; }
        let keys = |tree: &egui_dock::Tree<Tab>, at| {
            let mut k = subtree_keys(tree, at);
            k.retain(|k| visible.contains(k));
            k.sort(); k
        };
        let left = keys(t, n.left());
        let right = keys(t, n.right());
        if left.is_empty() || right.is_empty() { continue; }
        for (j, node) in live.main_surface().iter().enumerate() {
            let same_axis = matches!(
                (&t[n], node),
                (Node::Vertical(_), Node::Vertical(_)) | (Node::Horizontal(_), Node::Horizontal(_))
            );
            if !same_axis { continue; }
            let fraction = match node { Node::Vertical(s) | Node::Horizontal(s) => s.fraction, _ => continue };
            let at = NodeIndex(j);
            if keys(live.main_surface(), at.left()) == left && keys(live.main_surface(), at.right()) == right {
                match &mut t[n] { Node::Vertical(s) | Node::Horizontal(s) => s.fraction = fraction, _ => {} }
                break;
            }
        }
    }
}

/// Stable topology for checking a projected tree against the live dock.
fn topology(dock: &DockState<Tab>) -> String {
    fn node(tree: &egui_dock::Tree<Tab>, n: NodeIndex) -> String {
        if n.0 >= tree.len() { return String::new(); }
        match &tree[n] {
            Node::Leaf(l) => format!("{:?}", l.tabs()),
            Node::Vertical(_) => format!("v({},{})", node(tree, n.left()), node(tree, n.right())),
            Node::Horizontal(_) => format!("h({},{})", node(tree, n.left()), node(tree, n.right())),
            Node::Empty => String::new(),
        }
    }
    node(dock.main_surface(), NodeIndex::root())
}

/// Stable topology of persistable (non-ephemeral) tabs on the main surface,
/// ignoring open `Script` / `Subplace` / `Plugin` tabs so they never break topology matching.
fn topology_persistable(dock: &DockState<Tab>) -> String {
    fn node(tree: &egui_dock::Tree<Tab>, n: NodeIndex) -> String {
        if n.0 >= tree.len() { return String::new(); }
        match &tree[n] {
            Node::Leaf(l) => {
                let tabs: Vec<Tab> = l
                    .tabs()
                    .iter()
                    .copied()
                    .filter(|t| crate::layout_store::SavedTab::from_tab(t).is_some())
                    .collect();
                format!("{tabs:?}")
            }
            Node::Vertical(_) => format!("v({},{})", node(tree, n.left()), node(tree, n.right())),
            Node::Horizontal(_) => format!("h({},{})", node(tree, n.left()), node(tree, n.right())),
            Node::Empty => String::new(),
        }
    }
    node(dock.main_surface(), NodeIndex::root())
}

/// Zero-allocation structural fingerprint of the main dock surface (nodes, tab keys, split fractions).
fn dock_fingerprint(dock: &DockState<Tab>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let tree = dock.main_surface();
    tree.len().hash(&mut h);
    for node in tree.iter() {
        match node {
            Node::Empty => 0u8.hash(&mut h),
            Node::Leaf(l) => {
                1u8.hash(&mut h);
                l.tabs().len().hash(&mut h);
                for t in l.tabs() {
                    t.key().hash(&mut h);
                }
            }
            Node::Vertical(s) => {
                2u8.hash(&mut h);
                s.fraction.to_bits().hash(&mut h);
            }
            Node::Horizontal(s) => {
                3u8.hash(&mut h);
                s.fraction.to_bits().hash(&mut h);
            }
        }
    }
    h.finish()
}

/// Notes where each panel in the main window sits (call every frame).
pub fn record_homes(dock: &DockState<Tab>, homes: &mut HashMap<String, Home>) {
    use std::cell::Cell;
    thread_local! {
        static LAST_RECORD: Cell<(usize, usize, usize, usize, u64)> = const { Cell::new((0, 0, 0, 0, 0)) };
    }
    let fp = dock_fingerprint(dock);
    let homes_ptr = homes as *const HashMap<String, Home> as usize;
    let topo_sig = match homes.get("__topology") {
        Some(Home::Topology(s)) => (s.as_ptr() as usize, s.len()),
        _ => (0, 0),
    };
    let sig = (homes_ptr, homes.len(), topo_sig.0, topo_sig.1, fp);
    if topo_sig.1 > 0 && LAST_RECORD.with(|c| c.get() == sig) {
        return;
    }

    let mut topo_action: Option<Option<DockState<crate::layout_store::SavedTab>>> = None;
    if let Some(Home::Topology(json)) = homes.get("__topology") {
        if let Ok(saved) = serde_json::from_str::<DockState<crate::layout_store::SavedTab>>(json) {
            let mut full = saved.map_tabs(|t| t.tab());
            let has_hidden = full.iter_all_tabs().any(|(_, t)| dock.find_tab(t).is_none());
            if has_hidden {
                let visible_persistable: Vec<Tab> = dock
                    .main_surface()
                    .tabs()
                    .copied()
                    .filter(|t| crate::layout_store::SavedTab::from_tab(t).is_some())
                    .collect();
                let all_live_in_full = visible_persistable
                    .iter()
                    .all(|t| full.find_main_surface_tab(t).is_some());
                if all_live_in_full {
                    let mut projected = full.clone();
                    retain_visible(&mut projected, |t| visible_persistable.contains(t));
                    if topology_persistable(&projected) == topology_persistable(dock) {
                        // Sync any resized split fractions into the remembered topology.
                        sync_fractions(&mut full, dock);
                        topo_action = Some(Some(crate::layout_store::saved_dock(&full)));
                    }
                    // Else: user rearranged surviving panels while another was hidden;
                    // refresh `__topology` to the live layout below.
                } else {
                    // A new panel was opened while another was hidden; keep the saved snapshot.
                    topo_action = Some(None);
                }
            }
        }
    }
    match topo_action {
        None => {
            if let Ok(json) = serde_json::to_string(&crate::layout_store::saved_dock(dock)) {
                homes.insert("__topology".into(), Home::Topology(json));
            }
        }
        Some(Some(updated)) => {
            if let Ok(json) = serde_json::to_string(&updated) {
                homes.insert("__topology".into(), Home::Topology(json));
            }
        }
        Some(None) => {}
    }

    let tree = dock.main_surface();
    for (n, node) in tree.iter().enumerate().map(|(i, n)| (NodeIndex(i), n)) {
        let Some(leaf) = node.get_leaf() else { continue };
        let keys: Vec<&'static str> = leaf.tabs().iter().map(|t| t.key()).collect();
        for &k in &keys {
            if k == "viewport" || k == "script" {
                continue;
            }
            let others: Vec<String> = keys.iter().filter(|o| **o != k && **o != "script").map(|o| o.to_string()).collect();
            let home = if !others.is_empty() {
                Home::With(others)
            } else if let Some(parent) = n.parent() {
                let sibling = if n.is_left() { parent.right() } else { parent.left() };
                let (vertical, fraction) = match &tree[parent] {
                    Node::Vertical(s) => (true, s.fraction),
                    Node::Horizontal(s) => (false, s.fraction),
                    _ => continue,
                };
                let next_to = subtree_keys(tree, sibling);
                if next_to.is_empty() {
                    continue;
                }
                Home::Split { next_to, vertical, first: n.is_left(), fraction }
            } else {
                continue;
            };
            homes.insert(k.to_string(), home);
        }
    }
    let topo_sig_after = match homes.get("__topology") {
        Some(Home::Topology(s)) => (s.as_ptr() as usize, s.len()),
        _ => (0, 0),
    };
    LAST_RECORD.with(|c| c.set((homes_ptr, homes.len(), topo_sig_after.0, topo_sig_after.1, fp)));
}

/// The panels in a subtree, nearest the split first.
fn subtree_keys(tree: &egui_dock::Tree<Tab>, at: NodeIndex) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![at];
    while let Some(n) = stack.pop() {
        if n.0 >= tree.len() {
            continue;
        }
        match &tree[n] {
            Node::Leaf(l) => {
                for t in l.tabs() {
                    let k = t.key();
                    if k != "script" && !out.iter().any(|o| o == k) {
                        out.push(k.to_string());
                    }
                }
            }
            Node::Vertical(_) | Node::Horizontal(_) => {
                stack.push(n.right());
                stack.push(n.left());
            }
            Node::Empty => {}
        }
    }
    out
}

/// A panel window: one or more tabs out of the main window.
pub struct Popped {
    /// `output`, `output-2`, …: the app id is `rustudio-panel-<key>`.
    pub key: String,
    pub dock: DockState<Tab>,
    /// Inner size and outer position in logical pixels, as last seen
    /// (the position is None where the platform won't say: Wayland).
    pub size: [f32; 2],
    pub pos: Option<[f32; 2]>,
    /// What the window was opened with (kept fixed so egui doesn't keep
    /// moving the window to where it already is).
    open_size: [f32; 2],
    open_pos: Option<[f32; 2]>,
    /// Raise / focus it next frame.
    pub focus: bool,
    /// Hyprland: where the compositor had it (floating, monitor
    /// position, size, workspace), and the saved one still to apply once
    /// the window shows up (src/hypr.rs).
    pub wm: Option<crate::hypr::Placement>,
    pub wm_restore: Option<crate::hypr::Placement>,
    /// Frames in a row the window couldn't be shown (app.rs panel_windows
    /// docks its tabs back after mech::PANEL_WINDOW_MAX_FAILS).
    pub fails: u32,
    /// Hyprland was told this window's size and place before it opened.
    pub preplaced: bool,
}

impl Popped {
    pub fn new(key: String, dock: DockState<Tab>, size: [f32; 2], pos: Option<[f32; 2]>) -> Self {
        let size = sane_size(size);
        let pos = pos.filter(|p| p.iter().all(|v| v.is_finite()));
        Popped { key, dock, size, pos, open_size: size, open_pos: pos, focus: false, wm: None, wm_restore: None, fails: 0, preplaced: false }
    }
    /// The size and place the window asks for when it opens.
    pub fn open_size(&self) -> [f32; 2] {
        self.open_size
    }
    pub fn open_pos(&self) -> Option<[f32; 2]> {
        self.open_pos
    }
    pub fn viewport_id(&self) -> egui::ViewportId {
        egui::ViewportId::from_hash_of(("rustudio-panel", &self.key))
    }
    pub fn app_id(&self) -> String {
        format!("rustudio-panel-{}", self.key)
    }
    /// The window title: the panel it was opened for.
    pub fn title(&self) -> String {
        if let Some(t) = crate::plugin_host::widgets_ui::window_title(&self.key) {
            return t;
        }
        let base = self.key.split('-').next().unwrap_or(&self.key);
        format!("{} — rustudio", placement(base).title)
    }
    pub fn builder(&self) -> egui::ViewportBuilder {
        let mut b = egui::ViewportBuilder::default()
            .with_title(self.title())
            .with_app_id(self.app_id())
            .with_inner_size(self.open_size)
            .with_min_inner_size([160.0, 100.0]);
        if let Some(p) = self.open_pos {
            b = b.with_position(p);
        }
        b
    }
    pub fn tabs(&self) -> Vec<Tab> {
        self.dock.iter_all_tabs().map(|(_, t)| *t).collect()
    }
    /// Notes the window's size and position (inside its viewport).
    pub fn track(&mut self, ctx: &egui::Context) {
        let zoom = ctx.zoom_factor();
        let (inner, outer, minimized) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect, v.outer_rect, v.minimized.unwrap_or(false) || v.fullscreen.unwrap_or(false))
        });
        if minimized {
            return;
        }
        // Hyprland: put a reopened window back where it was, then keep up
        // with where the user moves it.
        let class = self.app_id();
        match self.wm_restore.take() {
            Some(p) => {
                if !crate::hypr::restore(&class, &p) {
                    self.wm_restore = Some(p);
                    ctx.request_repaint_after(std::time::Duration::from_millis(250));
                }
            }
            None => {
                if let Some(p) = crate::hypr::seen(&class) {
                    self.wm = Some(p);
                }
            }
        }
        if let Some(r) = inner {
            let s = r.size() * zoom;
            if s.x >= 50.0 && s.y >= 50.0 {
                self.size = [s.x.round(), s.y.round()];
            }
        }
        if let Some(o) = outer {
            self.pos = Some([(o.min.x * zoom).round(), (o.min.y * zoom).round()]);
        }
    }
}

fn sane_size(s: [f32; 2]) -> [f32; 2] {
    if s.iter().all(|v| v.is_finite() && *v >= 50.0) {
        [s[0].min(8000.0), s[1].min(8000.0)]
    } else {
        [420.0, 320.0]
    }
}

/// A move between the main window and the panel windows (the tab
/// buttons and menus ask; RustudioApp does it at the end of the frame).
#[derive(Debug, Clone, PartialEq)]
pub enum DockMove {
    /// Into a new window of its own.
    PopOut(Tab),
    /// Back into the main window.
    DockBack(Tab),
    /// Into the panel window with this key.
    MoveTo(Tab, String),
    /// Every panel window's tabs back into the main window.
    DockAll,
    /// Into a floating window inside the main window (the tab's pop-out
    /// button, a rustudio choice: Studio floats it as its own OS window).
    Float(Tab),
    /// A floating window's tab back into the main dock.
    Unfloat(Tab),
}

/// The popped windows and where each panel lives in the main window.
#[derive(Default)]
pub struct Panels {
    pub popped: Vec<Popped>,
    pub homes: HashMap<String, Home>,
    /// Last known edge rail (`Left`, `Right`, or `Bottom`) for each minimized panel key.
    pub minimized_sides: HashMap<String, RailSide>,
    /// Temporarily expanded docked tab and its saved parent split `(tab, split_node, saved_fraction)`.
    pub expanded_split: Option<(Tab, NodeIndex, f32)>,
}

/// Where a tab is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Location {
    Main(TabPath),
    /// Window index, path in its dock.
    Popped(usize, TabPath),
}

impl Panels {
    pub fn remember_windows(&mut self) {
        if self.popped.is_empty() {
            return;
        }
        use std::cell::Cell;
        use std::hash::{Hash, Hasher};
        thread_local! {
            static LAST_REMEMBER: Cell<(usize, usize, u64)> = const { Cell::new((0, 0, 0)) };
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.popped.len().hash(&mut h);
        for w in &self.popped {
            w.key.hash(&mut h);
            dock_fingerprint(&w.dock).hash(&mut h);
            w.size[0].to_bits().hash(&mut h);
            w.size[1].to_bits().hash(&mut h);
            w.pos.map(|p| [p[0].to_bits(), p[1].to_bits()]).hash(&mut h);
            w.wm.is_some().hash(&mut h);
        }
        let fp = h.finish();
        let self_ptr = self as *const Self as usize;
        let sig = (self_ptr, self.homes.len(), fp);
        if LAST_REMEMBER.with(|c| c.get() == sig) {
            return;
        }
        for saved in crate::layout_store::saved_popped(self) {
            let key = format!("__window:{}", saved.key);
            let keep = match self.homes.get(&key) {
                Some(Home::Window(json)) => serde_json::from_str::<crate::layout_store::SavedPopped>(json).ok()
                    .is_some_and(|old| old.dock.iter_all_tabs().any(|(_, t)| saved.dock.find_tab(t).is_none())),
                _ => false,
            };
            if !keep {
                if let Ok(json) = serde_json::to_string(&saved) { self.homes.insert(key, Home::Window(json)); }
            }
        }
        LAST_REMEMBER.with(|c| c.set((self_ptr, self.homes.len(), fp)));
    }

    pub fn restore_window(&mut self, main: &DockState<Tab>, tab: Tab) -> bool {
        let saved = self.homes.values().find_map(|h| {
            let Home::Window(json) = h else { return None };
            let w = serde_json::from_str::<crate::layout_store::SavedPopped>(json).ok()?;
            w.dock.find_tab(&crate::layout_store::SavedTab::from_tab(&tab)?).map(|_| w)
        });
        let Some(saved) = saved else { return false };
        let mut full = saved.dock.map_tabs(|t| t.tab());
        if let Some(w) = self.popped.iter_mut().find(|w| w.key == saved.key) {
            let visible = w.tabs();
            let mut projection = full.clone();
            retain_visible(&mut projection, |t| visible.contains(t));
            if topology(&projection) != topology(&w.dock) { return false; }
            sync_fractions(&mut full, &w.dock);
            retain_visible(&mut full, |t| *t == tab || visible.contains(t));
            w.dock = full;
            w.focus = true;
        } else {
            retain_visible(&mut full, |t| *t == tab && main.find_tab(t).is_none());
            let mut w = Popped::new(saved.key, full, saved.size, saved.pos);
            w.wm_restore = saved.wm;
            self.popped.push(w);
        }
        true
    }

    pub fn locate(&self, main: &DockState<Tab>, tab: &Tab) -> Option<Location> {
        if let Some(p) = main.find_tab(tab) {
            return Some(Location::Main(p));
        }
        self.popped
            .iter()
            .enumerate()
            .find_map(|(i, w)| w.dock.find_tab(tab).map(|p| Location::Popped(i, p)))
    }

    /// A key not used by another window: `output`, `output-2`, ….
    pub fn free_key(&self, base: &str) -> String {
        let used = |k: &str| self.popped.iter().any(|w| w.key == k);
        if !used(base) {
            return base.to_string();
        }
        (2..).map(|n| format!("{base}-{n}")).find(|k| !used(k)).unwrap()
    }

    /// Takes a tab out of wherever it is (dropping a window left empty).
    pub fn take(&mut self, main: &mut DockState<Tab>, tab: &Tab) -> Option<Tab> {
        self.remember_windows();
        match self.locate(main, tab)? {
            Location::Main(p) => main.remove_tab(p),
            Location::Popped(i, p) => {
                let t = self.popped[i].dock.remove_tab(p);
                if self.popped[i].dock.iter_all_tabs().next().is_none() {
                    self.popped.remove(i);
                }
                t
            }
        }
    }

    /// Opens `tab` in a new panel window.
    pub fn pop_out(&mut self, tab: Tab, size: [f32; 2], pos: Option<[f32; 2]>) -> usize {
        let key = self.free_key(tab.key());
        self.popped.push(Popped::new(key, DockState::new(vec![tab]), size, pos));
        self.popped.len() - 1
    }

    /// Docks every tab of window `i` back into the main window.
    pub fn dock_back_window(&mut self, main: &mut DockState<Tab>, i: usize) {
        if i >= self.popped.len() {
            return;
        }
        let w = self.popped.remove(i);
        self.homes.remove(&format!("__window:{}", w.key));
        for t in w.tabs() {
            if main.find_tab(&t).is_none() {
                place(main, t, &self.homes);
            }
        }
    }

    /// Does one move. `size` / `pos`: a new window's (logical pixels).
    pub fn apply(&mut self, main: &mut DockState<Tab>, mv: DockMove, size: [f32; 2], pos: Option<[f32; 2]>) {
        // Explicit docking/moving supersedes remembered hidden-window placement.
        self.homes.retain(|_, h| !matches!(h, Home::Window(_)));
        match mv {
            DockMove::DockAll => {
                while !self.popped.is_empty() {
                    self.dock_back_window(main, 0);
                }
            }
            DockMove::PopOut(tab) => {
                if matches!(tab, Tab::Viewport | Tab::Subplace(_)) {
                    return;
                }
                // Already alone in a window: just raise it.
                if let Some(Location::Popped(i, _)) = self.locate(main, &tab) {
                    if self.popped[i].dock.iter_all_tabs().count() == 1 {
                        self.popped[i].focus = true;
                        return;
                    }
                }
                if let Some(t) = self.take(main, &tab) {
                    self.pop_out(t, size, pos);
                }
            }
            DockMove::DockBack(tab) => {
                if let Some(Location::Popped(..)) = self.locate(main, &tab) {
                    if let Some(t) = self.take(main, &tab) {
                        place(main, t, &self.homes);
                    }
                }
            }
            // (RustudioApp floats and unfloats with the tab's on-screen rect.)
            DockMove::Float(_) | DockMove::Unfloat(_) => {}
            DockMove::MoveTo(tab, key) => {
                let Some(dest) = self.popped.iter().position(|w| w.key == key) else { return };
                if let Some(Location::Popped(i, _)) = self.locate(main, &tab) {
                    if i == dest {
                        return;
                    }
                }
                if matches!(tab, Tab::Viewport | Tab::Subplace(_)) {
                    return;
                }
                let dest_key = self.popped[dest].key.clone();
                if let Some(t) = self.take(main, &tab) {
                    // `take` may have dropped an emptied window before it.
                    if let Some(w) = self.popped.iter_mut().find(|w| w.key == dest_key) {
                        w.dock.push_to_first_leaf(t);
                        w.focus = true;
                    }
                }
            }
        }
        self.homes.retain(|_, h| !matches!(h, Home::Window(_)));
    }

    /// Turns egui_dock's floating windows (a tab dragged out of a dock) in
    /// `dock` into panel windows. `origin`: the dock window's top-left on
    /// the screen, when known, to open each where it was dropped.
    pub fn adopt_floating(&mut self, dock: &mut DockState<Tab>, origin: Option<egui::Pos2>, zoom: f32) {
        let floating: Vec<SurfaceIndex> = dock
            .iter_surfaces_indexed()
            .filter(|(i, s)| !i.is_main() && !s.is_empty())
            .map(|(i, _)| i)
            .collect();
        for idx in floating.into_iter().rev() {
            let rect = dock.get_window_state(idx).and_then(|w| w.rect_or_next());
            let only_plugins = {
                let v: Vec<Tab> = dock[idx].tabs().copied().collect();
                !v.is_empty() && v.iter().all(|t| matches!(t, Tab::Plugin(_)))
            };
            if only_plugins {
                continue;
            }
            let Some(surface) = dock.remove_surface(idx) else { continue };
            let Some(tree) = surface.node_tree() else { continue };
            let mut tabs: Vec<Tab> = tree.tabs().copied().collect();

            // The 3D view and subplace tabs never leave the main window.
            let mut keep_in_main = Vec::new();
            tabs.retain(|t| {
                if matches!(t, Tab::Viewport | Tab::Subplace(_)) {
                    keep_in_main.push(*t);
                    false
                } else {
                    true
                }
            });
            for t in keep_in_main {
                place(dock, t, &self.homes);
            }
            let Some(first) = tabs.first().copied() else { continue };
            let mut new = DockState::new(vec![]);
            *new.main_surface_mut() = tree.clone();
            new.retain_tabs(|t| !matches!(t, Tab::Viewport | Tab::Subplace(_)));
            let size = rect
                .filter(|r| r.is_finite() && r.width() > 50.0)
                .map(|r| [r.width() * zoom, r.height() * zoom])
                .unwrap_or([420.0, 320.0]);
            let pos = match (origin, rect) {
                (Some(o), Some(r)) if r.is_finite() => Some([(o.x + r.min.x) * zoom, (o.y + r.min.y) * zoom]),
                _ => None,
            };
            let key = self.free_key(first.key());
            self.popped.push(Popped::new(key, new, size, pos));
        }
    }

    /// Records which edge rail `tab` should appear on when minimized from `dock`.
    pub fn record_minimized_side(&mut self, dock: &DockState<Tab>, tab: &Tab) {
        let side = infer_rail_side(dock, tab);
        self.minimized_sides.insert(tab.key().to_string(), side);
    }

    /// Returns the edge rail (`Left`, `Right`, or `Bottom`) for a minimized `tab`.
    pub fn rail_side_for(&self, tab: &Tab) -> RailSide {
        if let Some(&side) = self.minimized_sides.get(tab.key()) {
            return side;
        }
        default_rail_side(tab.key())
    }

    /// Toggles expanding a docked panel's parent split so the selected window is larger (55% of
    /// its container) on mobile/compact screens, restoring the exact previous split on second tap.
    pub fn toggle_expand(&mut self, dock: &mut DockState<Tab>, tab: Tab) -> bool {
        if matches!(tab, Tab::Viewport | Tab::Subplace(_)) {
            return false;
        }
        let prev = self.expanded_split.take();
        if let Some((prev_tab, split_idx, saved_frac)) = prev {
            let tree = dock.main_surface_mut();
            if let Some(node) = tree.iter_mut().nth(split_idx.0) {
                match node {
                    Node::Horizontal(s) | Node::Vertical(s) => s.fraction = saved_frac,
                    _ => {}
                }
            }
            if prev_tab == tab {
                return true;
            }
        }
        let Some(loc) = dock.find_tab(&tab) else {
            return false;
        };
        if !loc.surface.is_main() {
            return false;
        }
        let leaf_idx = loc.node;
        let Some(parent_idx) = leaf_idx.parent() else {
            return false;
        };
        let is_left = leaf_idx.is_left();
        let tree = dock.main_surface_mut();
        if let Some(node) = tree.iter_mut().nth(parent_idx.0) {
            match node {
                Node::Horizontal(s) | Node::Vertical(s) => {
                    let saved = s.fraction;
                    s.fraction = if is_left { 0.55 } else { 0.45 };
                    self.expanded_split = Some((tab, parent_idx, saved));
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    /// Records the panel's current topology/split home and collapse rail side, then removes it from `dock`.
    pub fn minimize(&mut self, dock: &mut DockState<Tab>, tab: Tab) -> bool {
        if matches!(tab, Tab::Viewport | Tab::Subplace(_)) {
            return false;
        }
        record_homes(dock, &mut self.homes);
        self.record_minimized_side(dock, &tab);
        if let Some(loc) = dock.find_tab(&tab) {
            dock.remove_tab(loc);
            true
        } else {
            false
        }
    }

    /// Restores a previously minimized panel back into `dock` at its exact saved side, split, fraction, and tab order.
    pub fn restore(&mut self, dock: &mut DockState<Tab>, tab: Tab) {
        if dock.find_tab(&tab).is_none() {
            place(dock, tab, &self.homes);
        }
    }

    /// Every tab in a panel window.
    pub fn popped_tabs(&self) -> impl Iterator<Item = Tab> + '_ {
        self.popped.iter().flat_map(|w| w.dock.iter_all_tabs().map(|(_, t)| *t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::default_dock;

    fn leaf_with_viewport(dock: &DockState<Tab>) -> Vec<Tab> {
        let (n, _) = dock.main_surface().find_tab(&Tab::Viewport).unwrap();
        dock.main_surface()[n].tabs().unwrap().to_vec()
    }

    fn remove(dock: &mut DockState<Tab>, t: Tab) {
        let p = dock.find_tab(&t).unwrap();
        dock.remove_tab(p);
    }

    #[test]
    fn hidden_floating_tabs_restore_window_and_order() {
        let mut p = Panels::default();
        let mut main = default_dock();
        p.apply(&mut main, DockMove::PopOut(Tab::Explorer), [510.0, 420.0], Some([60.0, 80.0]));
        p.apply(&mut main, DockMove::MoveTo(Tab::Properties, "explorer".into()), [1.0, 1.0], None);
        p.remember_windows();
        p.take(&mut main, &Tab::Explorer);
        p.take(&mut main, &Tab::Properties);
        assert!(p.popped.is_empty());
        assert!(p.restore_window(&main, Tab::Properties));
        assert!(p.restore_window(&main, Tab::Explorer));
        assert_eq!(p.popped[0].tabs(), vec![Tab::Explorer, Tab::Properties]);
        assert_eq!(p.popped[0].size, [510.0, 420.0]);
        assert_eq!(p.popped[0].pos, Some([60.0, 80.0]));
    }

    #[test]
    fn hidden_topology_survives_both_orders_and_persistence() {
        for custom in 0..3 {
            for reverse in [false, true] {
                let mut dock = default_dock();
                if custom == 1 {
                    remove(&mut dock, Tab::Explorer);
                    remove(&mut dock, Tab::Properties);
                    let children = dock.main_surface_mut().split_left(NodeIndex::root(), 0.31, vec![Tab::Properties]);
                    dock.main_surface_mut().split_below(children[1], 0.72, vec![Tab::Explorer]);
                } else if custom == 2 {
                    remove(&mut dock, Tab::Properties);
                    let (n, _) = dock.main_surface().find_tab(&Tab::Explorer).unwrap();
                    dock.main_surface_mut()[n].append_tab(Tab::Properties);
                }
                let fractions = |d: &DockState<Tab>| d.main_surface().iter().filter_map(|n| match n {
                    Node::Vertical(s) | Node::Horizontal(s) => Some(s.fraction), _ => None
                }).collect::<Vec<_>>();
                let expected_fractions = fractions(&dock);
                let expected = topology(&dock);
                let mut homes = HashMap::new();
                record_homes(&dock, &mut homes);
                remove(&mut dock, Tab::Explorer);
                record_homes(&dock, &mut homes);
                remove(&mut dock, Tab::Properties);
                record_homes(&dock, &mut homes);
                homes = serde_json::from_str(&serde_json::to_string(&homes).unwrap()).unwrap();
                let order = if reverse { [Tab::Properties, Tab::Explorer] } else { [Tab::Explorer, Tab::Properties] };
                for tab in order {
                    place(&mut dock, tab, &homes);
                    record_homes(&dock, &mut homes);
                }
                assert_eq!(topology(&dock), expected, "custom={custom}, reverse={reverse}");
                assert_eq!(fractions(&dock), expected_fractions);
                remove(&mut dock, Tab::Explorer);
                record_homes(&dock, &mut homes);
                place(&mut dock, Tab::Explorer, &homes);
                assert_eq!(topology(&dock), expected);
            }
        }
    }

    /// The organized default layout:
    /// - Left (top): Explorer & Toolbox tabbed together.
    /// - Left (bottom): Output directly underneath Explorer/Toolbox.
    /// - Right: Properties tabbed with Asset Manager & Terrain Editor.
    /// - Bottom (under Viewport): Animation Editor (RuANIMATOR).
    #[test]
    fn default_dock_from_table() {
        let mut dock = default_dock();
        assert_eq!(leaf_with_viewport(&dock), vec![Tab::Viewport]);
        {
            let t = dock.main_surface();
            let (vp, _) = t.find_tab(&Tab::Viewport).unwrap();
            let (ex, _) = t.find_tab(&Tab::Explorer).unwrap();
            let (pr, _) = t.find_tab(&Tab::Properties).unwrap();
            let (out, _) = t.find_tab(&Tab::Output).unwrap();
            // Explorer on the left (tabbed with Toolbox), Properties on the right.
            assert_ne!(ex.parent(), pr.parent());
            // Output directly underneath Explorer in the left column.
            assert_eq!(ex.parent(), out.parent());
            assert!(matches!(t[ex.parent().unwrap()], Node::Vertical(_)));
            assert_ne!(vp.parent(), out.parent());
            // Root is a horizontal split separating Left / Viewport / Right.
            assert!(matches!(t[NodeIndex::root()], Node::Horizontal(_)));
        }
        // Opening Asset Manager and Terrain Editor tabs them with Properties on the right.
        let homes = HashMap::new();
        place(&mut dock, Tab::AssetManager, &homes);
        place(&mut dock, Tab::TerrainEditor, &homes);
        place(&mut dock, Tab::AnimEditor, &homes);
        let t = dock.main_surface();
        let (pr, _) = t.find_tab(&Tab::Properties).unwrap();
        let (am, _) = t.find_tab(&Tab::AssetManager).unwrap();
        let (te, _) = t.find_tab(&Tab::TerrainEditor).unwrap();
        assert_eq!(pr, am, "Asset Manager should tab with Properties on the right");
        assert_eq!(pr, te, "Terrain Editor should tab with Properties on the right");
        // Animation Editor docks cleanly at the bottom under Viewport.
        let (vp, _) = t.find_tab(&Tab::Viewport).unwrap();
        let (anim, _) = t.find_tab(&Tab::AnimEditor).unwrap();
        assert_eq!(vp.parent(), anim.parent());
        assert!(matches!(t[vp.parent().unwrap()], Node::Vertical(_)));
    }

    /// Panels never open in the 3D view's tab group; scripts do.
    #[test]
    fn new_panels_avoid_the_game_view() {
        let homes = HashMap::new();
        let mut dock = DockState::new(vec![Tab::Viewport]);
        for t in [Tab::Output, Tab::Explorer, Tab::Properties, Tab::TerrainEditor, Tab::AvatarSettings] {
            place(&mut dock, t, &homes);
            assert_eq!(leaf_with_viewport(&dock), vec![Tab::Viewport], "{t:?} opened over the 3D view");
        }
        place(&mut dock, Tab::Script(rbx_dom_weak::types::Ref::new()), &homes);
        assert_eq!(leaf_with_viewport(&dock).len(), 2, "scripts open next to the 3D view");
        // Avatar Settings joins Output's group; Terrain Editor joins Properties on the right.
        let t = dock.main_surface();
        assert_eq!(t.find_tab(&Tab::AvatarSettings).unwrap().0, t.find_tab(&Tab::Output).unwrap().0);
        assert_eq!(t.find_tab(&Tab::TerrainEditor).unwrap().0, t.find_tab(&Tab::Properties).unwrap().0);
    }

    /// Closing a panel and opening it again puts it back where it was.
    #[test]
    fn reopen_goes_home() {
        let mut homes = HashMap::new();
        let mut dock = default_dock();
        // Output dragged into Explorer's group.
        remove(&mut dock, Tab::Output);
        let (ex, _) = dock.main_surface().find_tab(&Tab::Explorer).unwrap();
        dock.main_surface_mut()[ex].append_tab(Tab::Output);
        record_homes(&dock, &mut homes);
        remove(&mut dock, Tab::Output);
        place(&mut dock, Tab::Output, &homes);
        let t = dock.main_surface();
        assert_eq!(t.find_tab(&Tab::Output).unwrap().0, t.find_tab(&Tab::Explorer).unwrap().0);

        // Alone under the 3D view at 70 %: back at the same split.
        let mut homes = HashMap::new();
        let mut dock = DockState::new(vec![Tab::Viewport]);
        dock.main_surface_mut().split_below(NodeIndex::root(), 0.7, vec![Tab::Output]);
        record_homes(&dock, &mut homes);
        assert_eq!(
            homes.get("output"),
            Some(&Home::Split { next_to: vec!["viewport".into()], vertical: true, first: false, fraction: 0.7 })
        );
        remove(&mut dock, Tab::Output);
        place(&mut dock, Tab::Output, &homes);
        let t = dock.main_surface();
        let (out, _) = t.find_tab(&Tab::Output).unwrap();
        let parent = out.parent().unwrap();
        match &t[parent] {
            Node::Vertical(s) => assert!((s.fraction - 0.7).abs() < 1e-6),
            n => panic!("not a vertical split: {n:?}"),
        }
        assert_eq!(leaf_with_viewport(&dock), vec![Tab::Viewport]);
    }

    /// A home "with the 3D view" is never used (that's how panels ended
    /// up over the game).
    #[test]
    fn home_with_viewport_ignored() {
        let mut homes = HashMap::new();
        homes.insert("output".to_string(), Home::With(vec!["viewport".into()]));
        let mut dock = DockState::new(vec![Tab::Viewport]);
        place(&mut dock, Tab::Output, &homes);
        assert_eq!(leaf_with_viewport(&dock), vec![Tab::Viewport]);
    }

    /// Pop out, move another tab into the same window, dock back, close.
    #[test]
    fn pop_out_and_back() {
        let mut p = Panels::default();
        let mut dock = default_dock();
        record_homes(&dock, &mut p.homes);
        p.apply(&mut dock, DockMove::PopOut(Tab::Output), [500.0, 300.0], Some([1920.0, 40.0]));
        assert!(dock.find_tab(&Tab::Output).is_none());
        assert_eq!(p.popped.len(), 1);
        assert_eq!(p.popped[0].key, "output");
        assert_eq!(p.popped[0].app_id(), "rustudio-panel-output");
        assert_eq!(p.popped[0].pos, Some([1920.0, 40.0]));
        // The 3D view stays.
        p.apply(&mut dock, DockMove::PopOut(Tab::Viewport), [500.0, 300.0], None);
        assert!(dock.find_tab(&Tab::Viewport).is_some());
        assert_eq!(p.popped.len(), 1);
        // Properties joins Output's window.
        p.apply(&mut dock, DockMove::MoveTo(Tab::Properties, "output".into()), [1.0, 1.0], None);
        assert_eq!(p.popped[0].tabs(), vec![Tab::Output, Tab::Properties]);
        // Properties back in: on the right column again.
        p.apply(&mut dock, DockMove::DockBack(Tab::Properties), [1.0, 1.0], None);
        let t = dock.main_surface();
        assert!(t.find_tab(&Tab::Properties).is_some());
        // Closing the window docks Output back under Explorer on the left.
        p.dock_back_window(&mut dock, 0);
        assert!(p.popped.is_empty());
        let t = dock.main_surface();
        let (ex, _) = t.find_tab(&Tab::Explorer).unwrap();
        let (out, _) = t.find_tab(&Tab::Output).unwrap();
        assert_eq!(ex.parent(), out.parent());
        assert_eq!(leaf_with_viewport(&dock), vec![Tab::Viewport]);
    }

    /// A tab dragged out of the dock (egui_dock's floating window) becomes a panel window.
    #[test]
    fn dragged_out_becomes_window() {
        let mut p = Panels::default();
        let mut dock = default_dock();
        let at = dock.find_tab(&Tab::Output).unwrap();
        dock.detach_tab(at, egui::Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(400.0, 200.0)));
        p.adopt_floating(&mut dock, Some(egui::pos2(10.0, 20.0)), 1.0);
        assert_eq!(dock.iter_surfaces_indexed().filter(|(i, s)| !i.is_main() && !s.is_empty()).count(), 0);
        assert_eq!(p.popped.len(), 1);
        assert_eq!(p.popped[0].tabs(), vec![Tab::Output]);
        assert_eq!(p.popped[0].pos, Some([110.0, 70.0]));
        // egui_dock opens a tab dragged off the main dock at 80 % of its group.
        assert_eq!(p.popped[0].size, [320.0, 160.0]);
    }


    #[test]
    fn tab_icons_valid_and_distinct() {
        let core_tabs = [
            Tab::Viewport,
            Tab::Explorer,
            Tab::Toolbox,
            Tab::Properties,
            Tab::AssetManager,
            Tab::TerrainEditor,
            Tab::Output,
            Tab::AnimEditor,
            Tab::FileSync,
            Tab::AvatarSettings,
            Tab::Profiler,
            Tab::Script(rbx_dom_weak::types::Ref::new()),
            Tab::Subplace(1),
            Tab::Plugin(0),
        ];
        let mut seen = std::collections::HashSet::new();
        for tab in core_tabs {
            let icon = tab.icon_name();
            assert!(
                rustudio_engine::ti::has(icon),
                "missing Tabler icon `{icon}` for {tab:?}"
            );
            assert!(
                rustudio_engine::ti::glyph(icon).is_some(),
                "missing Tabler glyph `{icon}` for {tab:?}"
            );
            assert!(
                seen.insert(icon),
                "duplicate core Tabler icon `{icon}` for {tab:?}"
            );
        }
        for key in ["find_in_place", "find_replace", "mcp", "character_builder", "command_bar"] {
            let icon = tab_icon_name(key);
            assert!(rustudio_engine::ti::has(icon), "missing Tabler icon `{icon}` for `{key}`");
        }
        for p in PLACEMENTS {
            let icon = tab_icon_name(p.key);
            assert!(rustudio_engine::ti::has(icon), "missing Tabler icon `{icon}` for placement `{}`", p.key);
        }
    }

    #[test]
    fn minimized_rail_side_assignment_defaults_and_inferred() {
        // Default side mapping matches Studio edge rail conventions.
        assert_eq!(default_rail_side("explorer"), RailSide::Left);
        assert_eq!(default_rail_side("toolbox"), RailSide::Left);
        assert_eq!(default_rail_side("properties"), RailSide::Right);
        assert_eq!(default_rail_side("asset_manager"), RailSide::Right);
        assert_eq!(default_rail_side("terrain_editor"), RailSide::Right);
        assert_eq!(default_rail_side("file_sync"), RailSide::Right);
        assert_eq!(default_rail_side("mcp"), RailSide::Right);
        assert_eq!(default_rail_side("avatar_settings"), RailSide::Right);
        assert_eq!(default_rail_side("character_builder"), RailSide::Right);
        assert_eq!(default_rail_side("output"), RailSide::Bottom);
        assert_eq!(default_rail_side("clip_editor"), RailSide::Bottom);
        assert_eq!(default_rail_side("find_in_place"), RailSide::Bottom);

        // Live dock inference on default layout.
        let mut dock = default_dock();
        let homes = HashMap::new();
        place(&mut dock, Tab::AnimEditor, &homes);
        assert_eq!(infer_rail_side(&dock, &Tab::Explorer), RailSide::Left);
        assert_eq!(infer_rail_side(&dock, &Tab::Properties), RailSide::Right);
        assert_eq!(infer_rail_side(&dock, &Tab::Output), RailSide::Bottom);
        assert_eq!(infer_rail_side(&dock, &Tab::AnimEditor), RailSide::Bottom);

        // Moving Explorer to the right column updates its recorded rail side to Right.
        let mut panels = Panels::default();
        remove(&mut dock, Tab::Explorer);
        let (pr_node, _) = dock.main_surface().find_tab(&Tab::Properties).unwrap();
        dock.main_surface_mut()[pr_node].append_tab(Tab::Explorer);
        panels.record_minimized_side(&dock, &Tab::Explorer);
        assert_eq!(panels.rail_side_for(&Tab::Explorer), RailSide::Right);
    }

    #[test]
    fn clamp_dock_splits_enforces_side_viewport_and_bottom_bounds() {
        // 1. Left + Right + Bottom splits pushed to extreme values.
        let mut dock = default_dock();
        let homes = HashMap::new();
        place(&mut dock, Tab::AnimEditor, &homes);

        let ws = egui::vec2(1000.0, 600.0);

        // Crush left and right panels to 1% each and bottom to 2%.
        for node in dock.main_surface_mut().iter_mut() {
            match node {
                Node::Horizontal(s) => s.fraction = 0.01,
                Node::Vertical(s) => s.fraction = 0.98,
                _ => {}
            }
        }
        clamp_dock_splits(&mut dock, ws);

        // Helper to compute the exact width of any node in the horizontal/vertical split tree.
        fn node_size(tree: &egui_dock::Tree<Tab>, target: NodeIndex, ws: egui::Vec2) -> egui::Vec2 {
            let mut path = Vec::new();
            let mut cur = target;
            while let Some(p) = cur.parent() {
                path.push((p, cur.is_left()));
                cur = p;
            }
            let mut size = ws;
            for (p, is_left) in path.into_iter().rev() {
                match &tree[p] {
                    Node::Horizontal(s) => size.x *= if is_left { s.fraction } else { 1.0 - s.fraction },
                    Node::Vertical(s) => size.y *= if is_left { s.fraction } else { 1.0 - s.fraction },
                    _ => {}
                }
            }
            size
        }

        // Verify left >= 175px, right <= 42%, viewport >= 28%, and bottom >= 14%.
        let tree = dock.main_surface();
        let (ex_node, _) = tree.find_tab(&Tab::Explorer).unwrap();
        let (pr_node, _) = tree.find_tab(&Tab::Properties).unwrap();
        let (vp_node, _) = tree.find_tab(&Tab::Viewport).unwrap();
        let (anim_node, _) = tree.find_tab(&Tab::AnimEditor).unwrap();

        let ex_w = node_size(tree, ex_node, ws).x;
        let pr_w = node_size(tree, pr_node, ws).x;
        let vp_w = node_size(tree, vp_node, ws).x;
        let anim_h = node_size(tree, anim_node, ws).y;

        assert!(ex_w >= SIDE_PANEL_MIN_PX - 0.5 && ex_w <= ws.x * SIDE_PANEL_MAX_FRAC + 0.5, "ex_w={ex_w}");
        assert!(pr_w >= SIDE_PANEL_MIN_PX - 0.5 && pr_w <= ws.x * SIDE_PANEL_MAX_FRAC + 0.5, "pr_w={pr_w}");
        assert!(vp_w >= ws.x * VIEWPORT_MIN_WIDTH_FRAC - 0.5, "vp_w={vp_w}");
        assert!(
            anim_h >= ws.y * BOTTOM_PANEL_MIN_FRAC - 0.5 && anim_h <= ws.y * BOTTOM_PANEL_MAX_FRAC + 0.5,
            "anim_h={anim_h}"
        );

        // 2. Expand both left and right panels aggressively so they try to crush the viewport.
        let mut dock2 = default_dock();
        for (i, node) in dock2.main_surface_mut().iter_mut().enumerate() {
            let ni = NodeIndex(i);
            if let Node::Horizontal(s) = node {
                s.fraction = if ni == NodeIndex::root() { 0.15 } else { 0.90 };
            }
        }
        clamp_dock_splits(&mut dock2, ws);
        let t2 = dock2.main_surface();
        let (ex2, _) = t2.find_tab(&Tab::Explorer).unwrap();
        let (pr2, _) = t2.find_tab(&Tab::Properties).unwrap();
        let (vp2, _) = t2.find_tab(&Tab::Viewport).unwrap();
        let left_w = node_size(t2, ex2, ws).x;
        let right_w = node_size(t2, pr2, ws).x;
        let vp_w2 = node_size(t2, vp2, ws).x;
        assert!(left_w <= ws.x * SIDE_PANEL_MAX_FRAC + 0.5, "left_w={left_w}");
        assert!(right_w <= ws.x * SIDE_PANEL_MAX_FRAC + 0.5, "right_w={right_w}");
        assert!(vp_w2 >= ws.x * VIEWPORT_MIN_WIDTH_FRAC - 0.5, "viewport crushed: vp_w2={vp_w2}");

        // 3. Bottom panel trying to take 90% height is capped at 50%.
        let mut dock3 = DockState::new(vec![Tab::Viewport]);
        dock3.main_surface_mut().split_below(NodeIndex::root(), 0.10, vec![Tab::AnimEditor]);
        clamp_dock_splits(&mut dock3, ws);
        let bottom_share = match &dock3.main_surface()[NodeIndex::root()] {
            Node::Vertical(s) => 1.0 - s.fraction,
            _ => unreachable!(),
        };
        assert!((bottom_share - BOTTOM_PANEL_MAX_FRAC).abs() < 1e-4, "bottom_share={bottom_share}");
    }

    #[test]
    fn keys_unique() {
        let mut p = Panels::default();
        p.pop_out(Tab::Script(rbx_dom_weak::types::Ref::new()), [400.0, 300.0], None);
        p.pop_out(Tab::Script(rbx_dom_weak::types::Ref::new()), [400.0, 300.0], None);
        assert_eq!(p.popped[0].key, "script");
        assert_eq!(p.popped[1].key, "script-2");
        assert_eq!(p.popped[1].title(), "Script — rustudio");
    }

    #[test]
    fn minimize_and_restore_preserves_exact_side_split_fraction_and_tab_order() {
        let fractions = |d: &DockState<Tab>| {
            d.main_surface()
                .iter()
                .filter_map(|n| match n {
                    Node::Vertical(s) | Node::Horizontal(s) => Some(s.fraction),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let build_full_dock = || {
            let mut dock = default_dock();
            let none = HashMap::new();
            place(&mut dock, Tab::AnimEditor, &none);
            // Apply custom non-default fractions to verify exact fraction preservation.
            let tree = dock.main_surface_mut();
            let (pr_node, _) = tree.find_tab(&Tab::Properties).unwrap();
            if let Node::Horizontal(s) = &mut tree[pr_node.parent().unwrap()] {
                s.fraction = 0.71;
            }
            let (out_node, _) = tree.find_tab(&Tab::Output).unwrap();
            if let Node::Vertical(s) = &mut tree[out_node.parent().unwrap()] {
                s.fraction = 0.58;
            }
            let (anim_node, _) = tree.find_tab(&Tab::AnimEditor).unwrap();
            if let Node::Vertical(s) = &mut tree[anim_node.parent().unwrap()] {
                s.fraction = 0.69;
            }
            dock
        };

        // 1. Single-panel minimize & restore for Left (Explorer), Right (Properties),
        //    Bottom (AnimEditor), and stacked Left-bottom (Output under Explorer).
        for (tab, expected_rail) in [
            (Tab::Explorer, RailSide::Left),
            (Tab::Properties, RailSide::Right),
            (Tab::AnimEditor, RailSide::Bottom),
            (Tab::Output, RailSide::Bottom),
        ] {
            let mut dock = build_full_dock();
            let expected_topo = topology(&dock);
            let expected_fracs = fractions(&dock);
            let mut panels = Panels::default();
            record_homes(&dock, &mut panels.homes);

            assert!(panels.minimize(&mut dock, tab), "minimize {tab:?}");
            assert_eq!(panels.rail_side_for(&tab), expected_rail, "rail side for {tab:?}");
            assert!(dock.find_tab(&tab).is_none());
            // Simulate a frame passing while minimized.
            record_homes(&dock, &mut panels.homes);

            panels.restore(&mut dock, tab);
            assert_eq!(topology(&dock), expected_topo, "single restore topology mismatch for {tab:?}");
            assert_eq!(fractions(&dock), expected_fracs, "single restore fractions mismatch for {tab:?}");
            assert_eq!(leaf_with_viewport(&dock), vec![Tab::Viewport]);
        }

        // 2. Minimize ALL four panels (Explorer, Properties, AnimEditor, Output) and restore in multiple orders.
        let restore_orders: [&[Tab]; 4] = [
            &[Tab::Explorer, Tab::Properties, Tab::AnimEditor, Tab::Output],
            &[Tab::Output, Tab::AnimEditor, Tab::Properties, Tab::Explorer],
            &[Tab::Properties, Tab::Output, Tab::Explorer, Tab::AnimEditor],
            &[Tab::AnimEditor, Tab::Explorer, Tab::Output, Tab::Properties],
        ];
        for order in restore_orders {
            let mut dock = build_full_dock();
            let expected_topo = topology(&dock);
            let expected_fracs = fractions(&dock);
            let mut panels = Panels::default();
            record_homes(&dock, &mut panels.homes);

            for &tab in &[Tab::Explorer, Tab::Properties, Tab::AnimEditor, Tab::Output] {
                assert!(panels.minimize(&mut dock, tab));
                record_homes(&dock, &mut panels.homes);
            }
            for &tab in order {
                panels.restore(&mut dock, tab);
                record_homes(&dock, &mut panels.homes);
            }
            assert_eq!(topology(&dock), expected_topo, "multi restore topology mismatch for {order:?}");
            assert_eq!(fractions(&dock), expected_fracs, "multi restore fractions mismatch for {order:?}");
            // Verify Explorer is still at index 0 in the top-left leaf (before Toolbox).
            let (ex_node, ex_idx) = dock.main_surface().find_tab(&Tab::Explorer).unwrap();
            assert_eq!(ex_idx.0, 0, "Explorer tab order should stay first in its leaf");
            let (out_node, _) = dock.main_surface().find_tab(&Tab::Output).unwrap();
            assert_eq!(ex_node.parent(), out_node.parent(), "Output must remain stacked under Explorer");
        }
    }

    #[test]
    fn home_split_fallback_restores_right_and_bottom_columns_via_lca() {
        // Even if `__topology` is absent (e.g. a new panel was opened while Properties was minimized),
        // Home::Split must split the LCA of its sibling subtree rather than a single leaf like Explorer.
        let mut dock = default_dock();
        let mut panels = Panels::default();
        record_homes(&dock, &mut panels.homes);

        // Minimize Properties (Right column, fraction 0.76).
        assert!(panels.minimize(&mut dock, Tab::Properties));
        record_homes(&dock, &mut panels.homes);

        // Open Animation Editor while Properties is minimized (so live dock has a new tab not in `__topology`).
        place(&mut dock, Tab::AnimEditor, &panels.homes);
        record_homes(&dock, &mut panels.homes);

        // Restore Properties -> must still land on the RIGHT of the entire window, NOT next to Explorer!
        panels.restore(&mut dock, Tab::Properties);
        assert_eq!(infer_rail_side(&dock, &Tab::Properties), RailSide::Right);
        let t = dock.main_surface();
        let (pr_node, _) = t.find_tab(&Tab::Properties).unwrap();
        assert_eq!(pr_node.parent(), Some(NodeIndex::root()), "Properties must be a top-level right column");
        assert!(!pr_node.is_left(), "Properties must be on the right child of root");
        match &t[NodeIndex::root()] {
            Node::Horizontal(s) => assert!((s.fraction - 0.76).abs() < 1e-5, "fraction={}", s.fraction),
            other => panic!("expected Horizontal root, got {other:?}"),
        }
    }

    #[test]
    fn minimize_and_restore_preserves_open_script_tabs_and_resized_splits() {
        let mut dock = default_dock();
        let script = Tab::Script(rbx_dom_weak::types::Ref::new());
        let mut panels = Panels::default();
        place(&mut dock, script, &panels.homes);
        record_homes(&dock, &mut panels.homes);

        // Minimize Explorer while a Script tab is open next to Viewport.
        assert!(panels.minimize(&mut dock, Tab::Explorer));
        record_homes(&dock, &mut panels.homes);

        // Resize Properties while Explorer is minimized, then minimize Properties too.
        let (pr_node, _) = dock.main_surface().find_tab(&Tab::Properties).unwrap();
        if let Node::Horizontal(s) = &mut dock.main_surface_mut()[pr_node.parent().unwrap()] {
            s.fraction = 0.65;
        }
        record_homes(&dock, &mut panels.homes);
        assert!(panels.minimize(&mut dock, Tab::Properties));
        record_homes(&dock, &mut panels.homes);

        // Restore Properties then Explorer -> resized 0.65 fraction and open Script tab must both survive.
        panels.restore(&mut dock, Tab::Properties);
        panels.restore(&mut dock, Tab::Explorer);

        assert!(dock.find_tab(&script).is_some(), "open Script tab must survive restore");
        assert_eq!(leaf_with_viewport(&dock), vec![Tab::Viewport, script]);
        let (pr_node, _) = dock.main_surface().find_tab(&Tab::Properties).unwrap();
        match &dock.main_surface()[pr_node.parent().unwrap()] {
            Node::Horizontal(s) => assert!((s.fraction - 0.65).abs() < 1e-5, "resized fraction lost: {}", s.fraction),
            other => panic!("expected Horizontal split for Properties, got {other:?}"),
        }
    }
}

/// Script tabs belong to the replaced document; preserve all tool topology.
pub fn close_document_tabs(dock: &mut DockState<Tab>, panels: &mut Panels) {
    retain_visible(dock, |t| !matches!(t, Tab::Script(_)));
    for window in &mut panels.popped {
        retain_visible(&mut window.dock, |t| !matches!(t, Tab::Script(_)));
    }
    panels.popped.retain(|w| w.dock.iter_all_tabs().next().is_some());
}

#[test]
fn document_close_removes_scripts_preserving_tools() {
    let script = Tab::Script(rbx_dom_weak::types::Ref::new());
    let mut dock = DockState::new(vec![Tab::Viewport, script, Tab::Output]);
    let mut panels = Panels::default();
    panels.pop_out(script, [420.0, 520.0], None);
    close_document_tabs(&mut dock, &mut panels);
    assert!(dock.find_tab(&script).is_none());
    assert!(panels.popped.is_empty());
    assert!(dock.find_tab(&Tab::Viewport).is_some());
    assert!(dock.find_tab(&Tab::Output).is_some());
    place(&mut dock, script, &panels.homes);
    assert!(dock.find_tab(&script).is_some());
}
