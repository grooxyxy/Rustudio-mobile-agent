//! What each Studio menu and ribbon item does in rustudio, and whether it
//! is available (src/studio_ui.rs lists them). Anything rustudio can't do
//! yet is disabled rather than faked.


use egui::{Rect, RichText, Sense, Vec2};
use rbx_dom_weak::types::{Ref, Variant};

use crate::app::{Editor, PendingAction, Tab, Tool};
use rustudio_render::render::MeshKind;
use crate::studio_ui::{menu_rect_key, menu_shortcuts, RunType, MENUS, M};

/// Studio's File menu is 233 px wide (checks/ui/studio/menu-File.png);
/// the account menu uses this width.
pub const MENU_W: f32 = 228.0;

/// One menu item as Studio draws it: a check column, the label, and the
/// shortcut left-aligned in a column after the menu's longest label.
pub fn menu_item(ui: &mut egui::Ui, label: &str, shortcut: &str, enabled: bool, checked: Option<bool>) -> egui::Response {
    menu_item_at(ui, label, shortcut, enabled, checked, MENU_W - 70.0, MENU_W)
}

pub(crate) fn menu_item_at(ui: &mut egui::Ui, label: &str, shortcut: &str, enabled: bool, checked: Option<bool>, col: f32, w: f32) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 22.0), sense);
    let p = ui.painter();
    if enabled && resp.hovered() {
        p.rect_filled(r, 2.0, crate::studio_ui::theme::current().hover);
    }
    let c = if enabled { crate::studio_ui::theme::current().text } else { crate::studio_ui::theme::current().text_dim };
    if checked == Some(true) {
        let cr = Rect::from_center_size(egui::pos2(r.min.x + 11.0, r.center().y), Vec2::splat(14.0));
        rustudio_engine::ti::paint(p, cr, "check", c);
    }
    let font = egui::FontId::proportional(13.0);
    p.text(egui::pos2(r.min.x + 24.0, r.center().y), egui::Align2::LEFT_CENTER, label, font.clone(), c);
    if !shortcut.is_empty() {
        let shortcut = crate::studio_ui::shortcut_label(shortcut);
        p.text(egui::pos2(r.min.x + col, r.center().y), egui::Align2::LEFT_CENTER, shortcut, font, c);
    }
    resp
}

/// A menu's shortcut column and width, from its longest label and shortcut.
fn menu_metrics(ui: &egui::Ui, items: &[M]) -> (f32, f32) {
    let font = egui::FontId::proportional(13.0);
    let width = |t: &str| ui.fonts_mut(|f| f.layout_no_wrap(t.to_string(), font.clone(), crate::studio_ui::theme::current().text).size().x);
    let (mut label, mut sc) = (0.0f32, 0.0f32);
    for m in items {
        match m {
            M::I(l, k, _) => {
                label = label.max(width(l));
                sc = sc.max(width(&crate::studio_ui::shortcut_label(k)));
            }
            M::Sub(l, _) => label = label.max(width(l) + 16.0),
            M::S => {}
        }
    }
    let col = 24.0 + label + 28.0;
    (col, (col + sc + 16.0).max(150.0))
}

/// A submenu title, indented like the items beside it (their check column).
fn sub_label(label: &str) -> egui::RichText {
    RichText::new(format!("\u{2007}\u{2007}\u{2007}{label}")).size(13.0)
}

impl Editor {
    /// (enabled, checked) of a menu / ribbon action.
    pub fn action_state(&self, a: &str) -> (bool, Option<bool>) {
        let sel = !self.game.doc.selection.is_empty();
        let playing = self.game.play.is_some();
        let edit = !playing;
        let open = |n: &str| Some(self.ui.panels_open.contains(n));
        match a {
            "new" | "open" | "open_roblox" | "open_folder" | "close_place" | "import_model" | "import_animation" | "import_image" | "import_audio" | "import_script" => (edit, None),
            "import_3d" => {
                if self.builtin_tools.plugins_enabled {
                    let (en, ck) = self.builtin_button_state("AssetImporter", Some("Mesh Importer"), Some("Import"));
                    if en {
                        return (edit, ck);
                    }
                }
                (edit, None)
            }
            "save" | "save_as" => (edit, None),
            "save_roblox" | "save_roblox_as" | "publish" | "publish_as" => {
                (edit && self.game.doc.kind == rustudio_core::doc::DocKind::Place, None)
            }
            "export_project" => (edit, None),
            "export_obj" | "export_gltf" => (edit && !self.game.scene.parts.is_empty(), None),
            "export_selection_obj" | "export_selection_glb" => {
                (edit && !self.game.doc.selection.is_empty() && !self.game.scene.parts.is_empty(), None)
            }
            "project_settings" => (edit, None),
            "manage_audience" => (self.game.doc.cloud.is_some() || self.live_team_create_ids().is_some(), None),
            "auto_saves" => (edit, None),
            "open_configs" | "beta_features" => (true, None),
            "experience_settings" | "account" | "add_account" => (true, None),
            "live_collaborators" | "invite_collaborators" => (true,None),
            "avatar_settings" => (true, open("Avatar Settings")),
            "terrain_editor" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::TerrainEditor) {
                    self.promoted_button_state("TerrainEditor")
                } else {
                    (true, open("Terrain Editor"))
                }
            }
            "toolbox" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::Toolbox) {
                    self.promoted_button_state("Toolbox")
                } else {
                    (true, open("Toolbox"))
                }
            }
            "asset_manager" => (true, open("Asset Manager")),
            "file_sync" => (true, open("File Sync")),
            "microprofiler" => (true, open("MicroProfiler")),
            a if a.starts_with("toolbox:") => (
                self.builtin_tools.use_native(rustudio_core::rustudio_settings::BuiltinTool::Toolbox),
                None,
            ),
            "character" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::RigBuilder) {
                    let (en, ck) = self.promoted_button_state("RigGenerator");
                    (edit && en, ck)
                } else {
                    (edit, Some(self.chars.open))
                }
            }
            a if a.starts_with("character:") => (
                edit && self.builtin_tools.use_native(rustudio_core::rustudio_settings::BuiltinTool::RigBuilder),
                None,
            ),
            "about" | "exit" | "restart" | "studio_settings" | "logs_folder" => (true, None),
            "customize_shortcuts" => (true, Some(self.plugin_bar.shortcuts.open)),
            a if a.starts_with("studio_settings:") || a.starts_with("studio_settings_fill:") || a.starts_with("ribbon_tab:") => (true, None),
            "undo" => (edit && self.game.doc.can_undo().is_some(), None),
            "redo" => (edit && self.game.doc.can_redo().is_some(), None),
            "cut" | "copy" | "duplicate" | "delete" => (edit && sel, None),
            "paste" | "paste_original" => (edit && self.clipboard.is_some(), None),
            "paste_into" | "paste_into_original" => (edit && self.clipboard.is_some() && sel, None),
            "group" | "group_folder" => (edit && sel, None),
            "ungroup" => (
                edit && self.game
                    .doc
                    .selection
                    .iter()
                    .any(|r| matches!(self.game.doc.class_of(*r).as_deref(), Some("Model" | "Folder"))),
                None,
            ),
            "lock" | "anchor" => {
                let any = !self.selected_parts_shared().is_empty();
                let prop = if a == "lock" { "Locked" } else { "Anchored" };
                (edit && any, Some(any && self.selected_parts_all(prop)))
            }
            "lock_tool" | "anchor_tool" => (edit && !self.selected_parts_shared().is_empty(), None),
            "default_instance" => (edit && sel, None),
            "format_document" | "format_selection" | "indent" | "unindent" => {
                (edit && self.active_script_tab().is_some(), None)
            }
            "reload_script" => (self.active_script_tab().is_some(), None),
            "script_back" | "script_fwd" => (self.scripts.bufs.len() > 1, None),
            "csg_union" | "csg_intersect" => (edit && self.can_csg_combine(), None),
            "csg_negate" => (edit && self.can_csg_negate(), None),
            "csg_separate" => (edit && self.can_csg_separate(), None),
            "unlock_all" | "select_all" => (edit, None),
            "zoom_in" | "zoom_out" => (true, None),
            "full_screen" => (true, Some(self.game.fullscreen)),
            "view_selector" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::ViewSelector) {
                    self.promoted_button_state("ViewSelector")
                } else {
                    (true, Some(self.ui.show_view_selector))
                }
            }
            "wind_direction" => {
                if self.builtin_tools.plugins_enabled {
                    self.builtin_button_state("WindControl", Some("windControl"), Some("WindControl"))
                } else {
                    (false, None)
                }
            }
            "player_emulator" => {
                if self.builtin_tools.plugins_enabled {
                    self.builtin_button_state("PlayerEmulator", Some("luaPlayerEmulatorToolbar"), Some("luaPlayerEmulatorButton"))
                } else {
                    (false, None)
                }
            }
            "align" | "align_tool" => {
                if self.builtin_tools.plugins_enabled {
                    let s = self.builtin_button_state("AlignmentTool", Some("Alignment"), Some("AlignTool"));
                    if s.0 {
                        return s;
                    }
                }
                (
                    true,
                    Some(self.is_tool_panel_open(
                        crate::studio_panels::studio_tools_panels::ToolPanel::AlignmentTool,
                    )),
                )
            }
            "collision_groups" => (
                true,
                Some(self.is_tool_panel_open(
                    crate::studio_panels::studio_tools_panels::ToolPanel::CollisionGroups,
                )),
            ),
            "material_manager" => {
                if self.builtin_tools.plugins_enabled {
                    let s = self.builtin_button_state("MaterialManager", Some("Edit"), Some("MaterialManager"));
                    if s.0 {
                        return s;
                    }
                }
                (true, None)
            }
            "clip_editor" => {
                if self.builtin_tools.plugins_enabled {
                    let s = self.builtin_button_state("AnimationClipEditor", Some("Animations"), Some("Animation Editor"));
                    if s.0 {
                        return s;
                    }
                }
                (
                    true,
                    Some(
                        self.ui.anim.anim_open
                            && self.ui.anim.mode == crate::studio_panels::anim_editor::AnimViewMode::Clip,
                    ),
                )
            }
            "graph_editor" => (
                true,
                Some(
                    self.ui.anim.anim_open
                        && self.ui.anim.mode == crate::studio_panels::anim_editor::AnimViewMode::Graph,
                ),
            ),
            "ru_animator" => (
                true,
                Some(self.ui.panels_open.contains("RuANIMATOR") || self.ui.anim.anim_open),
            ),
            "smart_bones" => (
                !playing,
                Some(self.ui.smart_bones.open),
            ),
            "avatar_setup" => {
                if self.builtin_tools.plugins_enabled {
                    let s = self.builtin_button_state("AvatarCompatibilityPreviewer", Some("AvatarPreviewer"), Some("previewAvatar"));
                    if s.0 {
                        return s;
                    }
                }
                (
                    true,
                    Some(self.is_avatar_tool_open(crate::studio_panels::anim_editor::AvatarToolPanel::AvatarSetup)),
                )
            }
            "accessory_editor" => (
                true,
                Some(self.is_avatar_tool_open(crate::studio_panels::anim_editor::AvatarToolPanel::AccessoryFitter)),
            ),
            "attach_part" => (
                true,
                Some(self.is_avatar_tool_open(crate::studio_panels::anim_editor::AvatarToolPanel::PartAttacher) || self.ui.anim.attach_drawer_open),
            ),
            "adaptive" => (
                true,
                Some(self.is_avatar_tool_open(crate::studio_panels::anim_editor::AvatarToolPanel::AdaptiveWrap)),
            ),
            "ugc_validation" => (
                true,
                Some(self.is_avatar_tool_open(crate::studio_panels::anim_editor::AvatarToolPanel::UgcValidation)),
            ),
            "style_editor" => {
                if self.builtin_tools.plugins_enabled {
                    let st = self.builtin_button_state("StyleEditor", Some("StyleEditor"), Some("StyleEditorToolbarButton"));
                    if st.0 {
                        st
                    } else {
                        (true, Some(self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::StyleEditor)))
                    }
                } else {
                    (true, Some(self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::StyleEditor)))
                }
            }
            "localization_tools" => {
                if self.builtin_tools.plugins_enabled {
                    self.builtin_button_state("LocalizationTools", Some("Localization"), Some("Tools"))
                } else {
                    (false, None)
                }
            }
            "drafts" => (true, Some(self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::Drafts))),
            "tag_editor" => (true, Some(self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::TagEditor))),
            "audio_discovery" => {
                if self.builtin_tools.plugins_enabled {
                    self.builtin_button_state("AudioDiscovery", Some("Audio Discovery"), Some("View Sounds"))
                } else {
                    (false, None)
                }
            }
            "pivot" => {
                if self.builtin_tools.plugins_enabled {
                    let (en, ck) = self.builtin_button_state("PivotEditor", Some("Pivot"), Some("EditPivot"));
                    if en {
                        return (edit && en, ck);
                    }
                }
                let has_target = self.game.doc.selection.iter().any(|&r| {
                    self.game.doc.class_of(r).is_some_and(|c| {
                        rustudio_core::doc::is_a(&c, "BasePart") || c == "Model"
                    })
                });
                (edit && has_target, None)
            }
            "pivot_reset" | "reset_pivot" => {
                if self.builtin_tools.plugins_enabled {
                    let (en, ck) = self.builtin_button_state("PivotEditor", Some("Pivot"), Some("ClearPivot"));
                    if en {
                        return (edit && en, ck);
                    }
                }
                let has_target = self.game.doc.selection.iter().any(|&r| {
                    self.game.doc.class_of(r).is_some_and(|c| {
                        rustudio_core::doc::is_a(&c, "BasePart") || c == "Model"
                    })
                });
                (edit && has_target, None)
            }
            "constraint" => {
                if self.builtin_tools.plugins_enabled {
                    let any = crate::plugin_host::builtin_lazy::CONSTRAINT_MENU_ITEMS
                        .iter()
                        .flatten()
                        .any(|(tb, _)| self.builtin_button_state("ConstraintTool", Some(tb), Some("Place")).0);
                    if any {
                        let active = crate::plugin_host::builtin_lazy::CONSTRAINT_MENU_ITEMS
                            .iter()
                            .flatten()
                            .any(|(tb, _)| self.builtin_button_state("ConstraintTool", Some(tb), Some("Place")).1 == Some(true));
                        return (edit && any, Some(active));
                    }
                }
                (edit && self.has_selected_parts(), None)
            }
            "constraint_menu" => (
                edit && (self.has_selected_parts()
                    || (self.builtin_tools.plugins_enabled
                        && self.builtin_plugin_button("ConstraintTool", None, None).is_some())),
                None,
            ),
            a if a.starts_with("constraint:") => {
                if self.builtin_tools.plugins_enabled {
                    let tb = &a["constraint:".len()..];
                    let (en, ck) = self.builtin_button_state("ConstraintTool", Some(tb), Some("Place"));
                    if en {
                        return (edit && en, ck);
                    }
                }
                (edit && self.has_selected_parts(), None)
            }
            "graphics_settings" => (true, Some(self.ui.graphics_settings)),
            "perf_overlay" => (true, Some(rustudio_core::rustudio_settings::perf_overlay_enabled())),
            "editor_joystick" => (true, Some(rustudio_core::rustudio_settings::joystick_enabled())),
            "mobile_floating_windows" => (true, Some(rustudio_core::rustudio_settings::mobile_floating_windows())),
            "virtual_mouse" => (true, Some(rustudio_core::rustudio_settings::virtual_mouse_enabled())),
            "device_simulator" => (true, Some(rustudio_engine::gui::Gui::device_emulator_enabled())),
            "show_grid" => (true, Some(self.show_grid)),
            "align_dragged" => (true, Some(self.align_dragged)),
            "dragger_menu" | "dragger_physical" | "dragger_geometric" => (true, None),
            "grid_2" => (self.show_grid, Some(self.ui.grid_size == 2.0)),
            "grid_4" => (self.show_grid, Some(self.ui.grid_size == 4.0)),
            "grid_16" => (self.show_grid, Some(self.ui.grid_size == 16.0)),
            "show_ui" => (true, Some(self.ui.show_gui)),
            "play_full" => (true, Some(self.ui.play_full)),
            "screenshot" => (true, None),
            "mute" => (true, Some(rustudio_engine::audio::muted())),
            "audio_preview" => {
                let target = (edit && self.game.doc.selection.len() == 1)
                    .then(|| self.game.doc.selection[0])
                    .filter(|r| matches!(self.game.doc.class_of(*r).as_deref(), Some("Sound" | "AudioPlayer")));
                match target {
                    Some(r) => (true, Some(self.game.edit_audio.preview_state(r).0)),
                    None => (false, None),
                }
            }
            "test" | "test_here" | "run" | "server_clients" => (!playing, None),
            "break_never" => (false, Some(true)),
            "toggle_client_server" | "client_viewport" => (
                self.game.play.as_ref().is_some_and(|p| p.mode == rustudio_engine::runtime::RunMode::Play),
                None,
            ),
            "server_viewport" => (
                self.game.play.as_ref().is_some_and(|p| p.mode == rustudio_engine::runtime::RunMode::Play),
                Some(self.game.play_view_target() == Some(rustudio_player::PlayViewTarget::Server)),
            ),
            "add_clients" => (self.game.can_add_play_client(), None),
            "stop" | "end_session" | "exit_client" => (playing, None),
            "panel_properties" => (true, open("Properties")),
            "panel_explorer" => (true, open("Explorer")),
            "panel_output" => (true, open("Output")),
            "insert_object" => (true, Some(self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::InsertObject))),
            "activity_history" => (true, Some(self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::ActivityHistory))),
            "find_in_place" => (true, Some(self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::FindInPlace))),
            "toggle_comment" => (edit && self.active_script_tab().is_some(), None),
            "goto_line" => (self.active_script_tab().is_some(), None),
            "object_browser" => (true, Some(self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::ObjectBrowser))),
            "breakpoints" => (true, Some(self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::Breakpoints))),
            "call_stack" => (true, Some(self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::CallStack))),
            "watch" => (true, Some(self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::Watch))),
            "script_analysis" => (true, Some(self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::ScriptAnalysis))),
            "script_activity" => (true, Some(self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::ScriptActivity))),
            "run_script" => (true, Some(self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::RunScript))),
            "task_scheduler" => (true, Some(self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::TaskScheduler))),
            "reset_layout" => (true, None),
            "dock_all" => (!self.ui.popped.is_empty() || !self.mobile_window_rects.is_empty(), None),
            "documentation" | "tutorials" | "developer_forum" | "studio_tour" => (true, None),
            "perf_diagnostics" | "perf_summary" | "stats" => {
                (true, Some(rustudio_core::rustudio_settings::perf_overlay_enabled()))
            }
            "render_stats" => (true, Some(self.ui.graphics_settings)),
            "physics_stats" => (true, open("MicroProfiler")),
            "manage_plugins" => (true, Some(self.plugin_store.ui.open)),
            a if a.starts_with("manage_plugins:") => (true, None),
            "import_local_plugin" => (true, None),
            "plugins_folder" => (true, None),
            "save_local_plugin" | "publish_plugin" => (edit && sel, None),
            "command_bar" => (true, Some(self.is_tool_panel_open(crate::studio_panels::studio_tools_panels::ToolPanel::CommandBar))),
            // Ribbon-only actions.
            "transform" => (true, None),
            "tool_select" | "tool_move" | "tool_scale" | "tool_rotate" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::Draggers) {
                    let stem = match a {
                        "tool_select" => "SelectDragger",
                        "tool_move" => "MoveDragger",
                        "tool_scale" => "ScaleDragger",
                        _ => "RotateDragger",
                    };
                    self.promoted_button_state(stem)
                } else {
                    (true, None)
                }
            }
            "part" | "part_block" | "part_sphere" | "part_wedge" | "part_corner" | "part_cylinder" => (edit, None),
            "gui" | "script" => (edit, None),
            "effect" => (edit, None),
            "color" | "texture_tool" => (edit && self.has_selected_parts(), None),
            "material" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::MaterialPicker) {
                    let (en, ck) = self.promoted_button_state("MaterialPicker");
                    (edit && en, ck)
                } else {
                    (edit && self.has_selected_parts(), None)
                }
            }
            "attachment" => {
                if self.builtin_tools.plugins_enabled
                    && self.builtin_plugin_button("ConstraintTool", Some("Attachment"), Some("Place")).is_some()
                {
                    let (en, ck) = self.builtin_button_state("ConstraintTool", Some("Attachment"), Some("Place"));
                    (edit && en, ck)
                } else {
                    (edit && self.has_selected_parts(), None)
                }
            }
            "weld" => {
                if self.builtin_tools.plugins_enabled
                    && self.builtin_plugin_button("ConstraintTool", Some("WeldConstraint"), Some("Place")).is_some()
                {
                    let (en, ck) = self.builtin_button_state("ConstraintTool", Some("WeldConstraint"), Some("Place"));
                    (edit && en, ck)
                } else {
                    (edit && self.selected_parts_shared().len() >= 2, None)
                }
            }
            "ui_frame" | "ui_label" | "ui_button" | "ui_input" | "ui_styling" => (edit, None),
            "ui_appearance" | "ui_layout" | "ui_constraint" => {
                (edit && self.gui_target().is_some(), None)
            }
            _ => (false, None),
        }
    }

    pub fn all_parts(&self, prop: &str) -> bool {
        self.parts_have(&self.selected_parts(), prop)
    }

    fn parts_have(&self, parts: &[Ref], prop: &str) -> bool {
        parts.iter()
            .all(|r| matches!(self.game.doc.prop(*r, prop), Some(Variant::Bool(true))))
    }

    /// Where a UI-tab insert goes: the first selected LayerCollector or GuiObject,
    /// walking up ancestors when a child UI modifier (UIStroke, UICorner, UIShadow, etc.) is selected.
    pub fn gui_target(&self) -> Option<Ref> {
        for &r in &self.game.doc.selection {
            let mut cur = Some(r);
            let mut guard = 0;
            while let Some(node) = cur {
                if node.is_none() || guard > 32 {
                    break;
                }
                if self.game.doc.class_of(node).is_some_and(|c| {
                    rustudio_core::doc::is_a(&c, "GuiObject") || rustudio_core::doc::is_a(&c, "LayerCollector")
                }) {
                    return Some(node);
                }
                // Only walk up from UIBase children (modifiers/layouts/constraints/styles).
                if node == r
                    && !self.game.doc.class_of(node).is_some_and(|c| rustudio_core::doc::is_a(&c, "UIBase"))
                {
                    break;
                }
                cur = self.game.doc.dom.get_by_ref(node).map(|i| i.parent());
                guard += 1;
            }
        }
        None
    }

    /// Returns the selected `LayerCollector`/`GuiObject` (or GUI ancestor of a selected
    /// UI child), falling back to reusing or auto-creating a `ScreenGui` under `StarterGui`.
    pub(crate) fn ensure_gui_target(&mut self) -> Ref {
        if let Some(t) = self.gui_target() {
            return t;
        }
        if let Some(&first) = self.game.doc.selection.first() {
            let mut cur = self.game.doc.dom.get_by_ref(first).map(|i| i.parent());
            while let Some(p) = cur {
                if p.is_none() {
                    break;
                }
                if self.game.doc.class_of(p).is_some_and(|c| {
                    rustudio_core::doc::is_a(&c, "GuiObject")
                        || rustudio_core::doc::is_a(&c, "LayerCollector")
                }) {
                    return p;
                }
                cur = self.game.doc.dom.get_by_ref(p).map(|i| i.parent());
            }
        }
        let sg = self.service("StarterGui");
        if let Some(existing) = self.game.doc.dom.get_by_ref(sg).and_then(|inst| {
            inst.children()
                .iter()
                .copied()
                .find(|&c| self.game.doc.class_of(c).as_deref() == Some("ScreenGui"))
        }) {
            return existing;
        }
        self.game.doc.insert(
            sg,
            rbx_dom_weak::InstanceBuilder::new("ScreenGui")
                .with_name("ScreenGui")
                .with_property("ZIndexBehavior", rbx_dom_weak::types::Enum::from_u32(1)),
        )
    }

    /// All currently selected instances that inherit from `GuiObject`.
    pub(crate) fn selected_gui_objects(&self) -> Vec<Ref> {
        self.game
            .doc
            .selection
            .iter()
            .copied()
            .filter(|&r| {
                self.game
                    .doc
                    .class_of(r)
                    .is_some_and(|c| rustudio_core::doc::is_a(&c, "GuiObject"))
            })
            .collect()
    }

    /// Anchors all selected `GuiObject`s to `(ax, ay)` of their parent: sets both
    /// `AnchorPoint = (ax, ay)` and `Position = UDim2.fromScale(ax, ay)` so tapping
    /// TL/TC/TR/ML/C/MR/BL/BC/BR immediately snaps the UI element into place.
    pub(crate) fn set_gui_anchor_point(&mut self, ax: f32, ay: f32) {
        let objs = self.selected_gui_objects();
        if objs.is_empty() {
            return;
        }
        let ap_val = Variant::Vector2(rbx_dom_weak::types::Vector2::new(ax, ay));
        let pos_val = Variant::UDim2(rbx_dom_weak::types::UDim2::new(
            rbx_dom_weak::types::UDim::new(ax, 0),
            rbx_dom_weak::types::UDim::new(ay, 0),
        ));
        let mut edits = Vec::with_capacity(objs.len() * 2);
        for r in objs {
            edits.push((r, rbx_dom_weak::ustr("AnchorPoint"), ap_val.clone()));
            edits.push((r, rbx_dom_weak::ustr("Position"), pos_val.clone()));
        }
        self.game.doc.set_props("Anchor GuiObject", edits, None);
    }

    /// Converts Position and Size of selected `GuiObject`s between Scale and Offset.
    pub(crate) fn convert_gui_scale_offset(&mut self, to_scale: bool) {
        let objs = self.selected_gui_objects();
        if objs.is_empty() {
            return;
        }
        let mut edits = Vec::with_capacity(objs.len() * 2);
        for r in objs {
            let pr = self.game.gui.parent_rect_of(&self.game.doc, r, self.game.viewport_rect);
            let ui_scale = self.game.gui.ancestor_ui_scale(&self.game.doc, r).max(1e-3);
            let pw = pr.width().max(1.0);
            let ph = pr.height().max(1.0);
            let conv = |u: rbx_dom_weak::types::UDim, parent_px: f32| {
                if to_scale {
                    let s = u.scale + (u.offset as f32 * ui_scale) / parent_px;
                    rbx_dom_weak::types::UDim::new((s * 10000.0).round() / 10000.0, 0)
                } else {
                    let px = (u.scale * parent_px) / ui_scale + u.offset as f32;
                    rbx_dom_weak::types::UDim::new(0.0, px.round() as i32)
                }
            };
            if let Some(Variant::UDim2(pos)) = self.game.doc.prop(r, "Position") {
                edits.push((
                    r,
                    rbx_dom_weak::ustr("Position"),
                    Variant::UDim2(rbx_dom_weak::types::UDim2::new(conv(pos.x, pw), conv(pos.y, ph))),
                ));
            }
            if let Some(Variant::UDim2(sz)) = self.game.doc.prop(r, "Size") {
                edits.push((
                    r,
                    rbx_dom_weak::ustr("Size"),
                    Variant::UDim2(rbx_dom_weak::types::UDim2::new(conv(sz.x, pw), conv(sz.y, ph))),
                ));
            }
        }
        if !edits.is_empty() {
            let label = if to_scale { "Convert GUI to Scale" } else { "Convert GUI to Offset" };
            self.game.doc.set_props(label, edits, None);
        }
    }

    /// Adjusts `ZIndex` on all selected `GuiObject`s by `delta`.
    pub(crate) fn bump_gui_zindex(&mut self, delta: i32) {
        let objs = self.selected_gui_objects();
        if objs.is_empty() {
            return;
        }
        let mut edits = Vec::with_capacity(objs.len());
        for r in objs {
            let cur = match self.game.doc.prop(r, "ZIndex") {
                Some(Variant::Int32(n)) => n,
                Some(Variant::Float32(f)) => f as i32,
                _ => 1,
            };
            edits.push((r, rbx_dom_weak::ustr("ZIndex"), Variant::Int32(cur.saturating_add(delta))));
        }
        self.game.doc.set_props("Adjust ZIndex", edits, None);
    }

    /// Centers all selected `GuiObject`s inside their parent with undo history.
    pub(crate) fn center_gui_in_parent(&mut self) {
        let objs = self.selected_gui_objects();
        if objs.is_empty() {
            return;
        }
        let anchor = Variant::Vector2(rbx_dom_weak::types::Vector2::new(0.5, 0.5));
        let pos = Variant::UDim2(rbx_dom_weak::types::UDim2::new(
            rbx_dom_weak::types::UDim::new(0.5, 0),
            rbx_dom_weak::types::UDim::new(0.5, 0),
        ));
        let mut edits = Vec::with_capacity(objs.len() * 2);
        for r in objs {
            edits.push((r, rbx_dom_weak::ustr("AnchorPoint"), anchor.clone()));
            edits.push((r, rbx_dom_weak::ustr("Position"), pos.clone()));
        }
        self.game.doc.set_props("Center in Parent", edits, None);
    }

    /// Fills parent bounds on all selected `GuiObject`s with undo history.
    pub(crate) fn fill_gui_parent(&mut self) {
        let objs = self.selected_gui_objects();
        if objs.is_empty() {
            return;
        }
        let anchor = Variant::Vector2(rbx_dom_weak::types::Vector2::new(0.0, 0.0));
        let pos = Variant::UDim2(rbx_dom_weak::types::UDim2::new(
            rbx_dom_weak::types::UDim::new(0.0, 0),
            rbx_dom_weak::types::UDim::new(0.0, 0),
        ));
        let size = Variant::UDim2(rbx_dom_weak::types::UDim2::new(
            rbx_dom_weak::types::UDim::new(1.0, 0),
            rbx_dom_weak::types::UDim::new(1.0, 0),
        ));
        let mut edits = Vec::with_capacity(objs.len() * 3);
        for r in objs {
            edits.push((r, rbx_dom_weak::ustr("AnchorPoint"), anchor.clone()));
            edits.push((r, rbx_dom_weak::ustr("Position"), pos.clone()));
            edits.push((r, rbx_dom_weak::ustr("Size"), size.clone()));
        }
        self.game.doc.set_props("Fill Parent", edits, None);
    }

    /// Inserts go into the first selected object, else Workspace (Studio).
    pub fn insert_parent(&self) -> Ref {
        self.game.doc.selection.first().copied().unwrap_or(self.game.doc.default_parent())
    }

    pub(crate) fn service(&self, name: &str) -> Ref {
        let root = self.game.doc.dom.root_ref();
        self.game.doc.find_child(root, name).unwrap_or(self.game.doc.default_parent())
    }

    fn set_on_parts(&mut self, label: &str, prop: &str, v: bool) {
        let edits = self
            .selected_parts()
            .into_iter()
            .map(|r| (r, rbx_dom_weak::ustr(prop), Variant::Bool(v)))
            .collect();
        self.game.doc.set_props(label, edits, None);
    }

    fn reset_selected_pivots(&mut self) {
        let identity = rustudio_core::math::Xform {
            pos: glam::Vec3::ZERO,
            rot: glam::Mat3::IDENTITY,
        }
        .to_cframe();
        let mut edits = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for &r in &self.game.doc.selection {
            let Some(cls) = self.game.doc.class_of(r) else {
                continue;
            };
            if rustudio_core::doc::is_a(&cls, "BasePart") {
                if seen.insert((r, "PivotOffset")) {
                    edits.push((r, rbx_dom_weak::ustr("PivotOffset"), Variant::CFrame(identity)));
                }
            } else if cls == "Model" {
                if seen.insert((r, "WorldPivotData")) {
                    edits.push((
                        r,
                        rbx_dom_weak::ustr("WorldPivotData"),
                        Variant::OptionalCFrame(None),
                    ));
                }
                if let Some(Variant::Ref(pp)) = self.game.doc.prop(r, "PrimaryPart") {
                    if self.game.doc.dom.get_by_ref(pp).is_some() && seen.insert((pp, "PivotOffset")) {
                        edits.push((pp, rbx_dom_weak::ustr("PivotOffset"), Variant::CFrame(identity)));
                    }
                }
            }
        }
        if !edits.is_empty() {
            self.game.doc.set_props("Reset Pivot", edits, None);
        }
    }

    /// Runs a menu or ribbon action (disabled ones do nothing).
    pub fn ui_action(&mut self, ctx: &egui::Context, a: &str) {
        if !a.starts_with("class:") && !self.action_state(a).0 {
            return;
        }
        match a {
            "live_collaborators" | "invite_collaborators" => self.cloud.live_collaborators_open=true,
            "new" => self.request(PendingAction::New),
            "close_place" => self.request(PendingAction::Close),
            "open" => self.request(PendingAction::Open(None)),
            "open_folder" => self.request(PendingAction::OpenFolder),
            "export_project" => self.open_export_dialog(),
            "project_settings" => self.open_settings_dialog(),
            "open_roblox" => {
                self.cloud.open = true;
                let client = self.game.account.shared_client();
                let tab = self.cloud.tab;
                self.cloud.refresh(client, tab);
            }
            "import_model" => self.insert_from_file(),
            "import_animation" => self.import_animation_dialog(),
            "import_image" => self.import_image_dialog(),
            "import_audio" => self.import_audio_dialog(),
            "import_script" => self.import_script_dialog(),
            "import_3d" => {
                if cfg!(target_os = "android")
                    || !self.trigger_builtin_plugin_button("AssetImporter", Some("Mesh Importer"), Some("Import"))
                {
                    self.import_3d_dialog();
                }
            }
            "export_obj" => self.export_obj_dialog(),
            "export_gltf" => self.export_gltf_dialog(),
            "export_selection_obj" => self.export_selection_obj(),
            "export_selection_glb" => self.export_selection_glb(),
            "manage_audience" => {
                let universe_id = self
                    .live_team_create_ids()
                    .map(|(u, _)| u)
                    .or_else(|| self.game.doc.cloud.as_ref().map(|c| c.universe_id));
                if let Some(uid) = universe_id {
                    let url = format!("https://create.roblox.com/dashboard/creations/experiences/{uid}/access");
                    crate::browser::open_url(ctx, &url);
                }
            }
            "auto_saves" => {
                let dir = rustudio_core::paths::data().join("AutoSaves");
                let _ = std::fs::create_dir_all(&dir);
                use crate::file_dialog::{Kind, Purpose};
                let d = crate::file_dialog::Request::new()
                    .set_title("Open Auto Save")
                    .set_directory(dir)
                    .add_filter("Roblox place or model", &["rbxl", "rbxlx", "rbxm", "rbxmx"]);
                self.dialogs.start(Purpose::OpenPlace, d, Kind::PickFile);
            }
            "open_configs" => self.open_configs_action(),
            "beta_features" => self.beta_features_open = true,
            "character" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::RigBuilder) {
                    self.trigger_promoted_plugin_button("RigGenerator");
                } else {
                    self.toggle_character_builder();
                }
            }
            a if a.starts_with("character:") => self.character_action(&a["character:".len()..]),
            // "Save to File": a place from Roblox goes to a file too (Ctrl+S
            // saves it to Roblox).
            "save" if self.game.doc.cloud.is_some() || self.live_team_create_ids().is_some() => match self.game.doc.path.clone() {
                Some(p) => self.save_to(p),
                None => self.save_as(),
            },
            "save" => self.save(),
            "save_as" => self.save_as(),
            "save_roblox" | "save_roblox_as" | "publish" | "publish_as" => {
                use rustudio_account::VersionType;
                let vt = match a {
                    "publish" | "publish_as" => VersionType::Published,
                    _ => VersionType::Saved,
                };
                let linked = self.game.doc.cloud.is_some() || self.live_team_create_ids().is_some();
                if matches!(a, "save_roblox_as" | "publish_as") || !linked {
                    self.open_roblox_destination(vt);
                } else if self.game.doc.cloud.as_ref().is_some_and(|o| o.local_copy) {
                    self.cloud.confirm_copy_save = Some(vt);
                } else {
                    self.save_cloud(vt, false);
                }
            }
            "account" => self.game.account.open = true,
            "add_account" => {
                self.game.account.open = true;
                self.game.account.adding = true;
            }
            "experience_settings" => self.cloud.settings_open = true,
            "avatar_settings" => self.ui.panel_requests.push((Tab::AvatarSettings, None)),
            "terrain_editor" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::TerrainEditor) {
                    self.trigger_promoted_plugin_button("TerrainEditor");
                } else {
                    self.ui.panel_requests.push((Tab::TerrainEditor, None));
                }
            }
            "toolbox" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::Toolbox) {
                    self.trigger_promoted_plugin_button("Toolbox");
                } else {
                    self.ui.panel_requests.push((Tab::Toolbox, None));
                }
            }
            "asset_manager" => self.ui.panel_requests.push((Tab::AssetManager, None)),
            "file_sync" => self.ui.panel_requests.push((Tab::FileSync, Some(true))),
            "microprofiler" => self.ui.panel_requests.push((Tab::Profiler, None)),
            a if a.starts_with("toolbox:") => self.toolbox_action(a),
            "about" => self.ui.about = true,
            "logs_folder" => {
                #[cfg(target_os = "android")]
                {
                    if let Some(log_path) = rustudio_core::diagnostics::path() {
                        match std::fs::read(log_path) {
                            Ok(bytes) => {
                                let name = log_path
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("rustudio-session.log");
                                match crate::android::crash_export::save_to_downloads_android(name, &bytes) {
                                    Ok(saved) => self.info(format!("Saved diagnostic log to {saved}")),
                                    Err(e) => self.error(format!("Could not export diagnostic log: {e}")),
                                }
                            }
                            Err(e) => self.error(format!("Could not read diagnostic log: {e}")),
                        }
                    } else {
                        self.info("Logs are stored in Android/data/com.logosforgestudios.rustudio/cache/rustudio/logs");
                    }
                }
                #[cfg(not(target_os = "android"))]
                {
                    if let Err(error) = rustudio_core::diagnostics::open_folder() {
                        self.error(format!("Could not open the logs folder: {error}"));
                    }
                }
            }
            "studio_settings" => self.ui.studio_settings.open = true,
            "customize_shortcuts" => self.plugin_bar.shortcuts.open = true,
            // Harness: open on a page ("studio_settings:Physics"), or filling
            // the window like the Vinegar captures ("studio_settings_fill:…").
            a if a.starts_with("studio_settings:") => self.ui.studio_settings.open_at(&a["studio_settings:".len()..], false),
            a if a.starts_with("studio_settings_fill:") => self.ui.studio_settings.open_at(&a["studio_settings_fill:".len()..], true),
            a if a.starts_with("ribbon_tab:") => {
                let want = &a["ribbon_tab:".len()..];
                if let Some(tab) = crate::studio_ui::RibbonTab::ALL
                    .into_iter()
                    .find(|t| t.label().eq_ignore_ascii_case(want))
                {
                    self.ui.tab = tab;
                }
            }
            "restart" => self.request(PendingAction::Restart),
            "exit" => self.request(PendingAction::Quit),
            "undo" | "redo" | "cut" | "copy" | "paste" | "paste_into" | "duplicate" | "delete" | "group"
            | "ungroup" => {
                self.run_action(a);
                if matches!(a, "cut" | "copy") {
                    self.note_os_clipboard(ctx);
                }
            }
            "paste_original" => self.run_action("paste"),
            "paste_into_original" => self.run_action("paste_into"),
            "group_folder" => {
                let sel = self.game.doc.selection.clone();
                if let Some(f) = self.game.doc.group_as(&sel, "Folder") {
                    self.select(vec![f]);
                }
            }
            "lock" => {
                let on = !self.all_parts("Locked");
                self.set_on_parts("Lock", "Locked", on);
            }
            "lock_tool" => self.set_on_parts("Lock", "Locked", true),
            "anchor" => {
                let on = !self.all_parts("Anchored");
                self.set_on_parts("Anchor", "Anchored", on);
            }
            "anchor_tool" => self.set_on_parts("Anchor", "Anchored", true),
            "default_instance" => self.save_default_instance(),
            "format_document" | "format_selection" => self.format_active_script(),
            "indent" => self.indent_active_script(false),
            "unindent" => self.indent_active_script(true),
            "reload_script" => self.reload_active_script(),
            "script_back" => self.cycle_script_tab(false),
            "script_fwd" => self.cycle_script_tab(true),
            "csg_union" => self.csg_combine(false),
            "csg_intersect" => self.csg_combine(true),
            "csg_negate" => self.csg_negate(),
            "csg_separate" => self.csg_separate(),
            "unlock_all" => {
                let edits: Vec<_> = self.game
                    .doc
                    .dom
                    .descendants()
                    .filter(|i| rustudio_core::doc::is_a(i.class.as_str(), "BasePart"))
                    .map(|i| (i.referent(), rbx_dom_weak::ustr("Locked"), Variant::Bool(false)))
                    .collect();
                self.game.doc.set_props("Unlock All", edits, None);
            }
            "select_all" => {
                // Studio: everything directly in Workspace but the camera and terrain.
                if let Some(ws) = self.game.doc.workspace() {
                    let kids: Vec<Ref> = self.game
                        .doc
                        .dom
                        .get_by_ref(ws)
                        .map(|i| i.children().to_vec())
                        .unwrap_or_default();
                    let all = kids
                        .into_iter()
                        .filter(|r| !matches!(self.game.doc.class_of(*r).as_deref(), Some("Camera" | "Terrain")))
                        .collect();
                    self.select(all);
                }
            }
            "zoom_in" => self.ui.zoom = (self.ui.zoom + 0.1).min(2.0),
            "zoom_out" => self.ui.zoom = (self.ui.zoom - 0.1).max(0.5),
            "graphics_settings" => self.ui.graphics_settings = !self.ui.graphics_settings,
            "perf_overlay" => {
                let on = !rustudio_core::rustudio_settings::perf_overlay_enabled();
                rustudio_core::rustudio_settings::set_perf_overlay_enabled(on);
            }
            "editor_joystick" => {
                let on = !rustudio_core::rustudio_settings::joystick_enabled();
                rustudio_core::rustudio_settings::set_joystick_enabled(on);
                self.joystick_config.enabled = on;
            }
            "mobile_floating_windows" => {
                let on = !rustudio_core::rustudio_settings::mobile_floating_windows();
                rustudio_core::rustudio_settings::set_mobile_floating_windows(on);
            }
            "virtual_mouse" => {
                let on = !rustudio_core::rustudio_settings::virtual_mouse_enabled();
                rustudio_core::rustudio_settings::set_virtual_mouse_enabled(on);
            }
            "device_simulator" => {
                rustudio_engine::gui::Gui::toggle_device_emulator();
            }
            "full_screen" => {
                self.game.fullscreen = !self.game.fullscreen;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.game.fullscreen));
            }
            "view_selector" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::ViewSelector) {
                    self.trigger_promoted_plugin_button("ViewSelector");
                } else {
                    self.ui.show_view_selector = !self.ui.show_view_selector;
                    rustudio_core::rustudio_settings::set_show_view_selector(self.ui.show_view_selector);
                }
            }
            "wind_direction" => {
                self.trigger_builtin_plugin_button("WindControl", Some("windControl"), Some("WindControl"));
            }
            "player_emulator" => {
                self.trigger_builtin_plugin_button("PlayerEmulator", Some("luaPlayerEmulatorToolbar"), Some("luaPlayerEmulatorButton"));
            }
            "align" | "align_tool" => {
                if !self.builtin_tools.plugins_enabled
                    || !self.trigger_builtin_plugin_button("AlignmentTool", Some("Alignment"), Some("AlignTool"))
                {
                    self.toggle_tool_panel(
                        crate::studio_panels::studio_tools_panels::ToolPanel::AlignmentTool,
                    );
                }
            }
            "collision_groups" => {
                self.toggle_tool_panel(
                    crate::studio_panels::studio_tools_panels::ToolPanel::CollisionGroups,
                );
            }
            "material_manager" => {
                if !self.builtin_tools.plugins_enabled
                    || !self.trigger_builtin_plugin_button("MaterialManager", Some("Edit"), Some("MaterialManager"))
                {
                    let ms = self.service("MaterialService");
                    self.select(vec![ms]);
                    self.ui.panel_requests.push((Tab::Properties, Some(true)));
                    self.info("Selected MaterialService in Properties");
                }
            }
            "material" => {
                if self.builtin_tools.use_roblox(rustudio_core::rustudio_settings::BuiltinTool::MaterialPicker) {
                    self.trigger_promoted_plugin_dropdown("MaterialPicker");
                }
            }
            "clip_editor" => {
                if self.builtin_tools.plugins_enabled {
                    let _ = self.trigger_builtin_plugin_button("AnimationClipEditor", Some("Animations"), Some("Animation Editor"));
                } else {
                    // Prompt to enable built-in Roblox plugins instead of hijacking RuANIMATOR
                    rustudio_core::log::tee_log("[Animation] Enable Built-in Roblox Plugins in Studio Settings to open Roblox Animation Editor (or use RuANIMATOR).");
                }
            }
            "graph_editor" => {
                let already_open = self.ui.panels_open.iter().any(|&p| p == "RuANIMATOR");
                let want = if already_open && self.ui.anim.mode == crate::studio_panels::anim_editor::AnimViewMode::Graph {
                    Some(false)
                } else {
                    Some(true)
                };
                self.ui.anim.mode = crate::studio_panels::anim_editor::AnimViewMode::Graph;
                self.ui.panel_requests.push((Tab::AnimEditor, want));
            }
            "ru_animator" => {
                let already_open = self.ui.panels_open.iter().any(|&p| p == "RuANIMATOR");
                let want = Some(!already_open);
                self.ui.anim.mode = crate::studio_panels::anim_editor::AnimViewMode::Clip;
                self.ui.panel_requests.push((Tab::AnimEditor, want));
            }
            "smart_bones" => {
                self.ui.smart_bones.open = !self.ui.smart_bones.open;
            }
            "avatar_setup" => {
                if !self.builtin_tools.plugins_enabled
                    || !self.trigger_builtin_plugin_button("AvatarCompatibilityPreviewer", Some("AvatarPreviewer"), Some("previewAvatar"))
                {
                    self.toggle_avatar_tool_panel(crate::studio_panels::anim_editor::AvatarToolPanel::AvatarSetup);
                }
            }
            "accessory_editor" => {
                self.toggle_avatar_tool_panel(crate::studio_panels::anim_editor::AvatarToolPanel::AccessoryFitter);
            }
            "attach_part" => {
                if self.ui.anim.anim_open {
                    self.ui.anim.attach_drawer_open = !self.ui.anim.attach_drawer_open;
                } else {
                    self.toggle_avatar_tool_panel(crate::studio_panels::anim_editor::AvatarToolPanel::PartAttacher);
                }
            }
            "adaptive" => {
                self.toggle_avatar_tool_panel(crate::studio_panels::anim_editor::AvatarToolPanel::AdaptiveWrap);
            }
            "ugc_validation" => {
                self.toggle_avatar_tool_panel(crate::studio_panels::anim_editor::AvatarToolPanel::UgcValidation);
            }
            "style_editor" => {
                let st = if self.builtin_tools.plugins_enabled {
                    self.builtin_button_state("StyleEditor", Some("StyleEditor"), Some("StyleEditorToolbarButton"))
                } else {
                    (false, None)
                };
                if st.0 {
                    self.trigger_builtin_plugin_button("StyleEditor", Some("StyleEditor"), Some("StyleEditorToolbarButton"));
                } else {
                    self.toggle_tool_panel(crate::studio_panels::studio_tools_panels::ToolPanel::StyleEditor);
                }
            }
            "localization_tools" => {
                self.trigger_builtin_plugin_button("LocalizationTools", Some("Localization"), Some("Tools"));
            }
            "drafts" => self.toggle_tool_panel(crate::studio_panels::studio_tools_panels::ToolPanel::Drafts),
            "tag_editor" => self.toggle_tool_panel(crate::studio_panels::studio_tools_panels::ToolPanel::TagEditor),
            "audio_discovery" => {
                self.trigger_builtin_plugin_button("AudioDiscovery", Some("Audio Discovery"), Some("View Sounds"));
            }
            "pivot" => {
                if !self.builtin_tools.plugins_enabled
                    || !self.trigger_builtin_plugin_button("PivotEditor", Some("Pivot"), Some("EditPivot"))
                {
                    self.center_selected_pivots();
                }
            }
            "pivot_reset" | "reset_pivot" => {
                if !self.builtin_tools.plugins_enabled
                    || !self.trigger_builtin_plugin_button("PivotEditor", Some("Pivot"), Some("ClearPivot"))
                {
                    self.reset_selected_pivots();
                }
            }
            "constraint_menu" => egui::Popup::open_id(ctx, egui::Id::new(crate::studio_ribbon::CONSTRAINT_MENU_ID)),
            a if a.starts_with("constraint:") => {
                let tb = &a["constraint:".len()..];
                if !self.builtin_tools.plugins_enabled
                    || !self.trigger_builtin_plugin_button("ConstraintTool", Some(tb), Some("Place"))
                {
                    self.insert_native_constraint(tb);
                }
            }
            "show_grid" => self.show_grid = !self.show_grid,
            "align_dragged" => self.align_dragged = !self.align_dragged,
            "dragger_menu" => egui::Popup::open_id(ctx, egui::Id::new(crate::studio_ribbon::DRAGGER_MENU_ID)),
            "dragger_physical" => self.physical_drag = true,
            "dragger_geometric" => self.physical_drag = false,
            "grid_2" => self.ui.grid_size = 2.0,
            "grid_4" => self.ui.grid_size = 4.0,
            "grid_16" => self.ui.grid_size = 16.0,
            "show_ui" => self.ui.show_gui = !self.ui.show_gui,
            "play_full" => self.ui.play_full = !self.ui.play_full,
            "screenshot" => {
                let dir = rustudio_core::paths::pictures();
                let _ = std::fs::create_dir_all(&dir);
                let secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                self.pending_user_shot = Some(dir.join(format!("rustudio-{secs}.png")));
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
            "mute" => {
                let on = !rustudio_engine::audio::muted();
                rustudio_engine::audio::set_muted_global(on);
                self.game.edit_audio.set_muted(on);
                if let Some(s) = self.game.play.as_mut() {
                    s.game.set_muted(on);
                }
            }
            "audio_preview" => self.run_action("audio_preview"),
            "test" => self.start_run(RunType::Test),
            "test_here" => self.start_run(RunType::TestHere),
            "run" => self.start_run(RunType::Run),
            "server_clients" => self.start_run(RunType::ServerClients),
            // Studio's Client / Server button: the other side of the running
            // Play in front (Explorer, viewport, the plugins' toolbars and
            // widgets); each Play still starts on the client.
            "toggle_client_server" => {
                let side = match self.game.play.as_ref().map(|p| p.showing) {
                    Some(rustudio_engine::runtime::Side::Client) => rustudio_engine::runtime::Side::Server,
                    _ => rustudio_engine::runtime::Side::Client,
                };
                self.show_play_side(side);
            }
            "client_viewport" => self.show_play_side(rustudio_engine::runtime::Side::Client),
            "server_viewport" => {
                let next = if self.game.play_view_target() == Some(rustudio_player::PlayViewTarget::Server) {
                    rustudio_engine::runtime::Side::Client
                } else {
                    rustudio_engine::runtime::Side::Server
                };
                self.show_play_side(next);
            }
            "add_clients" => {
                let _ = self.add_play_client();
            }
            "stop" | "end_session" | "exit_client" => self.stop_play(),
            "panel_properties" => self.ui.panel_requests.push((Tab::Properties, None)),
            "panel_explorer" => self.ui.panel_requests.push((Tab::Explorer, None)),
            "panel_output" => self.ui.panel_requests.push((Tab::Output, None)),
            "insert_object" => self.toggle_tool_panel(crate::studio_panels::studio_tools_panels::ToolPanel::InsertObject),
            "activity_history" => self.toggle_tool_panel(crate::studio_panels::studio_tools_panels::ToolPanel::ActivityHistory),
            "command_bar" => self.toggle_tool_panel(crate::studio_panels::studio_tools_panels::ToolPanel::CommandBar),
            "find_in_place" => self.toggle_tool_panel(crate::studio_panels::studio_tools_panels::ToolPanel::FindInPlace),
            "toggle_comment" => self.toggle_comment(ctx),
            "goto_line" => self.open_goto_line(),
            "object_browser" => self.toggle_tool_panel(crate::studio_panels::studio_tools_panels::ToolPanel::ObjectBrowser),
            "breakpoints" => self.toggle_tool_panel(crate::studio_panels::studio_tools_panels::ToolPanel::Breakpoints),
            "call_stack" => self.toggle_tool_panel(crate::studio_panels::studio_tools_panels::ToolPanel::CallStack),
            "watch" => self.toggle_tool_panel(crate::studio_panels::studio_tools_panels::ToolPanel::Watch),
            "script_analysis" => self.toggle_tool_panel(crate::studio_panels::studio_tools_panels::ToolPanel::ScriptAnalysis),
            "script_activity" => self.toggle_tool_panel(crate::studio_panels::studio_tools_panels::ToolPanel::ScriptActivity),
            "run_script" => self.toggle_tool_panel(crate::studio_panels::studio_tools_panels::ToolPanel::RunScript),
            "task_scheduler" => self.toggle_tool_panel(crate::studio_panels::studio_tools_panels::ToolPanel::TaskScheduler),
            "dock_all" => self.ui.dock_moves.push(crate::panels::DockMove::DockAll),
            "reset_layout" => {
                ctx.data_mut(|d| d.insert_temp(egui::Id::new("reset_dock"), true));
            }
            "documentation" => crate::browser::open_url(ctx, "https://create.roblox.com/docs"),
            "tutorials" => crate::browser::open_url(ctx, "https://create.roblox.com/docs/tutorials"),
            "developer_forum" => crate::browser::open_url(ctx, "https://devforum.roblox.com"),
            "studio_tour" => crate::browser::open_url(ctx, "https://create.roblox.com/docs/studio/overview"),
            "perf_diagnostics" | "perf_summary" | "stats" => {
                let on = !rustudio_core::rustudio_settings::perf_overlay_enabled();
                rustudio_core::rustudio_settings::set_perf_overlay_enabled(on);
            }
            "render_stats" => self.ui.graphics_settings = !self.ui.graphics_settings,
            "physics_stats" => self.ui.panel_requests.push((Tab::Profiler, None)),
            "manage_plugins" => self.plugin_store.ui.open = !self.plugin_store.ui.open,
            // Harness: Manage Plugins on a page ("manage_plugins:find:WORDS",
            // "manage_plugins:perms:ID").
            a if a.starts_with("manage_plugins:") => {
                self.plugin_store.ui.open = true;
                let rest = &a["manage_plugins:".len()..];
                if let Some(q) = rest.strip_prefix("find:") {
                    self.plugin_store.ui.find = true;
                    self.plugin_store.ui.query = q.to_string();
                    let client = self.game.account.shared_client();
                    self.plugin_store.search(client, q.to_string());
                } else if let Some(id) = rest.strip_prefix("perms:") {
                    self.plugin_store.ui.perms_page = Some(id.to_string());
                } else if let Some((on, id)) = rest.strip_prefix("enable:").map(|i| (true, i)).or_else(|| rest.strip_prefix("disable:").map(|i| (false, i))) {
                    // The Enabled switch on a plugin's card.
                    let client = self.game.account.shared_client();
                    self.plugin_store.set_enabled(client, id, on);
                }
            }
            "import_local_plugin" => self.import_local_plugin(),
            "plugins_folder" => crate::plugin_store::ui::open_plugins_folder(&mut self.plugin_store),
            "save_local_plugin" => self.save_local_plugin(),
            "publish_plugin" => self.publish_as_plugin(),
            "transform" => self.tool = self.tool.toggle(Tool::Transform),
            "tool_select" => self.trigger_dragger_or_native(Tool::Select, "SelectDragger"),
            "tool_move" => self.trigger_dragger_or_native(Tool::Move, "MoveDragger"),
            "tool_scale" => self.trigger_dragger_or_native(Tool::Scale, "ScaleDragger"),
            "tool_rotate" => self.trigger_dragger_or_native(Tool::Rotate, "RotateDragger"),
            "part" | "part_block" => self.insert_part(MeshKind::Block),
            "part_sphere" => self.insert_part(MeshKind::Ball),
            "part_wedge" => self.insert_part(MeshKind::Wedge),
            "part_corner" => self.insert_part(MeshKind::CornerWedge),
            "part_cylinder" => self.insert_part(MeshKind::Cylinder),
            "gui" => {
                let sg = self.service("StarterGui");
                self.insert_class("ScreenGui", sg);
            }
            "script" => {
                // Into the selection, else ServerScriptService (Studio's Script button).
                let p = match self.game.doc.selection.first() {
                    Some(r) => *r,
                    None => self.service("ServerScriptService"),
                };
                self.insert_class("Script", p);
            }
            "attachment" => {
                if self.builtin_tools.plugins_enabled
                    && self.trigger_builtin_plugin_button("ConstraintTool", Some("Attachment"), Some("Place"))
                {
                } else {
                    for p in self.selected_parts() {
                        self.insert_class("Attachment", p);
                    }
                }
            }
            "weld" => {
                if self.builtin_tools.plugins_enabled
                    && self.trigger_builtin_plugin_button("ConstraintTool", Some("WeldConstraint"), Some("Place"))
                {
                } else {
                    let parts = self.selected_parts();
                    if parts.len() >= 2 {
                        let (p0, p1) = (parts[0], parts[1]);
                        let builder = rbx_dom_weak::InstanceBuilder::new("WeldConstraint")
                            .with_name("WeldConstraint")
                            .with_property("Part0", Variant::Ref(p0))
                            .with_property("Part1", Variant::Ref(p1));
                        let w = self.game.doc.insert(p0, builder);
                        self.select(vec![w]);
                    }
                }
            }
            other => {
                if let Some(class) = other.strip_prefix("class:") {
                    let class = class.to_string();
                    if class == "ScreenGui" {
                        let sg = self.service("StarterGui");
                        self.insert_class(&class, sg);
                    } else if matches!(class.as_str(), "BillboardGui" | "SurfaceGui") {
                        let parent = self
                            .selected_parts()
                            .first()
                            .copied()
                            .unwrap_or_else(|| self.service("StarterGui"));
                        self.insert_class(&class, parent);
                    } else if matches!(
                        class.as_str(),
                        "StyleSheet" | "StyleRule" | "StyleLink" | "StyleDerive" | "StyleQuery"
                    ) {
                        let parent = match class.as_str() {
                            "StyleSheet" => self.service("ReplicatedStorage"),
                            "StyleLink" => self.ensure_gui_target(),
                            _ => self
                                .game
                                .doc
                                .selection
                                .first()
                                .copied()
                                .filter(|&r| self.game.doc.class_of(r).as_deref() == Some("StyleSheet"))
                                .unwrap_or_else(|| self.service("ReplicatedStorage")),
                        };
                        self.insert_class(&class, parent);
                    } else if class.starts_with("UI")
                        || class == "Path2D"
                        || rustudio_core::doc::is_a(&class, "GuiObject")
                        || rustudio_core::doc::is_a(&class, "UIBase")
                    {
                        let target = self.ensure_gui_target();
                        self.insert_class(&class, target);
                    } else if matches!(class.as_str(), "PointLight" | "SpotLight" | "SurfaceLight") {
                        let mut targets: Vec<Ref> = self
                            .game
                            .doc
                            .selection
                            .iter()
                            .copied()
                            .filter(|&r| {
                                self.game
                                    .doc
                                    .class_of(r)
                                    .as_deref()
                                    .is_some_and(|c| rustudio_core::doc::is_a(c, "BasePart") || c == "Attachment")
                            })
                            .collect();
                        if targets.is_empty() {
                            targets = self.selected_parts();
                        }
                        if targets.is_empty() {
                            let parent = self.insert_parent();
                            self.insert_class(&class, parent);
                        } else {
                            let mut inserted = Vec::with_capacity(targets.len());
                            for p in targets {
                                self.insert_class(&class, p);
                                if let Some(&r) = self.game.doc.selection.first() {
                                    inserted.push(r);
                                }
                            }
                            if inserted.len() > 1 {
                                self.select(inserted);
                            }
                        }
                    } else {
                        let parts = self.selected_parts();
                        if parts.is_empty() {
                            let parent = self.insert_parent();
                            self.insert_class(&class, parent);
                        } else {
                            for p in parts {
                                self.insert_class(&class, p);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Plugins > Save as Local Plugin: the selection as a model file in the
    /// local Plugins folder, named after the first selected object, then
    /// loaded at once (Studio).
    pub fn save_local_plugin(&mut self) {
        if self.game.doc.selection.is_empty() {
            self.warn("Select the plugin's objects in the Explorer first");
            return;
        }
        let name = self.game.doc.dom.get_by_ref(self.game.doc.selection[0]).map(|i| i.name.to_string()).unwrap_or_else(|| "Plugin".into());
        let _ = self.plugin_store.store.ensure_plugins_dir();
        let default = self.plugin_store.store.local_save_path(&name, "rbxmx");
        if std::env::var_os("RUSTUDIO_NO_DIALOGS").is_some() {
            self.save_local_plugin_to(default);
            return;
        }
        use crate::file_dialog::{Kind, Purpose};
        let d = crate::file_dialog::Request::new()
            .add_filter("Roblox model", &["rbxmx", "rbxm"])
            .set_directory(&self.plugin_store.store.plugins_dir)
            .set_file_name(default.file_name().map(|n| n.to_string_lossy()).as_deref().unwrap_or("Plugin.rbxm"));
        self.dialogs.start(Purpose::SaveLocalPlugin(self.game.doc.selection.clone()), d, Kind::SaveFile);
    }

    /// Writes the selection to `path` as a local plugin and loads it.
    pub fn save_local_plugin_to(&mut self, path: std::path::PathBuf) {
        let sel = self.game.doc.selection.clone();
        let xml = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("rbxmx"));
        let bytes = match self.game.doc.encode(&self.game.doc.top_level(&sel), xml) {
            Ok(b) => b,
            Err(e) => return self.error(format!("Save as Local Plugin: {e}")),
        };
        if let Err(e) = self.plugin_store.save_local(&path, &bytes) {
            self.error(format!("Save as Local Plugin: {e}"));
        }
    }

    /// Plugins > Import Plugin...: opens the Import Plugin dialog (From File, From GitHub Link,
    /// or Built-in Procedural Plugins like Camera Shakify).
    pub fn import_local_plugin(&mut self) {
        self.plugin_store.ui.import_dialog_open = true;
    }

    /// Opens the OS / in-app file picker for local `.rbxm`/`.rbxmx`/`.lua`/`.luau` plugins.
    pub fn open_local_plugin_file_picker(&mut self) {
        let _ = self.plugin_store.store.ensure_plugins_dir();
        let req = crate::file_dialog::Request::new()
            .set_title("Import Plugin")
            .add_filter("Roblox Plugin", &["rbxm", "rbxmx", "lua", "luau"]);
        self.dialogs.start_multi(crate::file_dialog::Purpose::ImportLocalPlugin, req);
    }

    /// Imports one or more local plugin files into the Plugins folder and loads them.
    pub fn import_local_plugins_from(&mut self, paths: Vec<std::path::PathBuf>) {
        for p in paths {
            match self.plugin_store.import_local_file(&p) {
                Ok((plugin, updated)) => {
                    let verb = if updated { "Updated" } else { "Imported" };
                    self.info(format!("{verb} plugin {} ({})", plugin.name, plugin.path.display()));
                }
                Err(e) => self.error(format!("Import Plugin: {e}")),
            }
        }
    }

    /// Plugins > Publish as Plugin: the confirm dialog (name, description,
    /// creator; new plugin or overwrite one the account owns), then the
    /// upload through the session.
    pub fn publish_as_plugin(&mut self) {
        if self.game.doc.selection.is_empty() {
            self.warn("Select the plugin's objects in the Explorer first");
            return;
        }
        if !self.game.account.signed_in() {
            self.warn("Sign in to publish a plugin (File > Account)");
            return;
        }
        let sel = self.game.doc.top_level(&self.game.doc.selection.clone());
        let rbxm = match self.game.doc.encode(&sel, false) {
            Ok(b) => b,
            Err(e) => return self.error(format!("Publish as Plugin: {e}")),
        };
        let name = self.game.doc.dom.get_by_ref(sel[0]).map(|i| i.name.to_string()).unwrap_or_default();
        let creator = self.game.account.shared_client().and_then(|c| c.lock().ok().and_then(|g| g.as_ref().map(|c| c.who()))).unwrap_or_default();
        self.plugin_store.ui.publish = Some(crate::plugin_store::ui::PublishDialog { name, description: String::new(), creator, overwrite: String::new(), rbxm, error: None });
    }

    /// Starts the selected kind of test session (Studio's Play button).
    pub fn start_run(&mut self, t: RunType) {
        use rustudio_engine::runtime::RunMode;
        if self.game.play.is_some() || self.game.is_starting_play() || !t.available() {
            return;
        }
        self.ui.run_type = t;
        match t {
            RunType::Test => {
                self.game.play_here = None;
                self.ui.multi_client_split_view = false;
                self.start_play(RunMode::Play);
            }
            RunType::TestHere => {
                // The character starts where the camera is (Studio's Test Here).
                self.game.play_here = Some(self.game.cam.pos);
                self.ui.multi_client_split_view = false;
                self.start_play(RunMode::Play);
            }
            RunType::Run => {
                self.game.play_here = None;
                self.ui.multi_client_split_view = false;
                self.start_play(RunMode::Run);
            }
            RunType::ServerClients => {
                self.game.play_here = None;
                let count = self.ui.server_client_count.clamp(1, 4);
                self.ui.multi_client_split_view = count > 1;
                self.start_play_with_clients(RunMode::Play, count);
            }
        }

        // switch window to main viewport when playtesting
        // (the dock lives on RustudioApp, which consumes this flag in ui())
        self.switch_to_viewport = true;
    }

    /// The menu bar: Studio's menus in Studio's order.
    pub fn studio_menu_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut chosen: Option<String> = None;
        egui::MenuBar::new().ui(ui, |ui| {
            for (title, items) in MENUS {
                let max_h = (ctx.content_rect().height() - 48.0).max(160.0);
                let r = ui.menu_button(*title, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt(("menu_bar_scroll", *title))
                        .max_height(max_h)
                        .auto_shrink([true, true])
                        .show(ui, |ui| {
                            self.menu_items(ui, items, &mut chosen);
                            if *title == "Plugins" {
                                // One submenu per plugin toolbar (src/plugin_host/ui_ribbon.rs).
                                self.plugins_menu_toolbars(ui);
                            }
                        });
                });
                self.ui_rects.insert(menu_rect_key(title), r.response.rect);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let dirty = if self.game.doc.dirty() { " •" } else { "" };
                // A place from Roblox: its experience and creator, and
                // whether Team Create is on (File > Experience Settings).
                let cloud = match &self.game.doc.cloud {
                    Some(o) => {
                        let tc = match self.cloud.status.as_ref().filter(|(u, _)| *u == o.universe_id) {
                            Some((_, s)) if s.enabled == Some(true) => " · Team Create on",
                            _ => "",
                        };
                        format!(" @ {} ({}) v{}{tc}", o.experience, o.creator_label(), o.version)
                    }
                    None => String::new(),
                };
                let r = ui.label(RichText::new(format!("{}{dirty}{cloud} - rustudio", self.game.doc.title)).color(crate::studio_ui::theme::current().text_dim));
                if let Some((u, s)) = self.cloud.status.as_ref().filter(|_| self.game.doc.cloud.is_some()) {
                    r.on_hover_text(self.describe_team_create_status(*u, s));
                }
            });
        });
        if let Some(a) = chosen {
            self.ui_action(&ctx, &a);
        }
    }

    fn menu_items(&mut self, ui: &mut egui::Ui, items: &'static [M], chosen: &mut Option<String>) {
        let (col, w) = menu_metrics(ui, items);
        ui.set_width(w);
        for m in items {
            match m {
                M::S => {
                    ui.separator();
                }
                M::I(label, sc, a) => {
                    let (en, ck) = self.action_state(a);
                    if menu_item_at(ui, label, sc, en, ck, col, w).clicked() {
                        *chosen = Some(a.to_string());
                        ui.close();
                    }
                }
                M::Sub("Recent", _) => {
                    let local = self.ui.recent.clone();
                    let had_local = !local.is_empty();
                    let cloud = self.cloud.cache.recent();
                    ui.add_enabled_ui(had_local || !cloud.is_empty(), |ui| {
                        ui.menu_button(sub_label("Recent"), |ui| {
                            if had_local {
                                let home = rustudio_core::paths::home();
                                for p in local {
                                    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                                    let label = match p.parent().filter(|d| !d.as_os_str().is_empty()) {
                                        Some(parent) if !name.is_empty() => {
                                            let p_str = match parent.strip_prefix(&home) {
                                                Ok(rel) if rel.as_os_str().is_empty() => "~".to_string(),
                                                Ok(rel) => format!("~/{}", rel.display()),
                                                Err(_) => parent.display().to_string(),
                                            };
                                            format!("{name}  —  {p_str}")
                                        }
                                        _ => p.display().to_string(),
                                    };
                                    if ui.button(label).on_hover_text(p.display().to_string()).clicked() {
                                        self.request(PendingAction::Open(Some(p)));
                                        ui.close();
                                    }
                                }
                            }
                            if !cloud.is_empty() {
                                if had_local {
                                    ui.separator();
                                }
                                ui.label(RichText::new("Roblox Places").small().strong().color(crate::studio_ui::theme::current().text_dim));
                                for r in cloud.into_iter().take(10) {
                                    let o = r.origin;
                                    let label = if !o.experience.is_empty() && o.experience != o.name {
                                        format!("{} ({})", o.name, o.experience)
                                    } else {
                                        o.name.clone()
                                    };
                                    let tip = format!(
                                        "{} by {}\nplace {} · universe {}",
                                        o.experience,
                                        o.creator_label(),
                                        o.place_id,
                                        o.universe_id
                                    );
                                    if ui.button(label).on_hover_text(tip).clicked() {
                                        self.open_cloud(o.place_id, None, false);
                                        ui.close();
                                    }
                                }
                            }
                        });
                    });
                }
                M::Sub(label, sub) => {
                    ui.menu_button(sub_label(label), |ui| {
                        self.menu_items(ui, sub, chosen);
                    });
                }
            }
        }
    }

    /// The menus' own accelerators (Ctrl+Shift+V, Alt+A, F11…), as actions.
    pub fn menu_shortcut_actions(&mut self, ctx: &egui::Context) -> Vec<&'static str> {
        let mut out = Vec::new();
        ctx.input_mut(|i| {
            // (only a key press can match a shortcut)
            if !i.events.iter().any(|e| matches!(e, egui::Event::Key { .. })) {
                return;
            }
            for &(k, a) in menu_shortcuts() {
                // Clipboard keys come as egui events; Del, F5, F8 and
                // Shift+F5 go through the editor's own paths.
                if matches!(a, "cut" | "copy" | "paste" | "test" | "run" | "stop" | "delete") {
                    continue;
                }
                if i.consume_shortcut(&k) {
                    out.push(a);
                }
            }
        });
        out
    }

    /// File > Studio Settings (Alt+S); keeps the Diagnostics counts current
    /// and writes changed settings.
    pub fn studio_settings_ui(&mut self, ctx: &egui::Context) {
        if self.ui.studio_settings.open {
            let instances = self.game.doc.dom.descendants_of(self.game.doc.dom.root_ref()).count() as i64;
            let (models, players) = match self.game.play.as_ref() {
                Some(p) if p.mode == rustudio_engine::runtime::RunMode::Play => (3, 1),
                Some(_) => (2, 0),
                None => (1, 0),
            };
            crate::studio_settings::set_live([instances, players, models, 0]);
        }
        self.ui.studio_settings.ui(ctx);
        crate::studio_settings::tick();
        rustudio_core::rustudio_settings::tick();
    }

    /// File > About rustudio.
    pub fn about_ui(&mut self, ctx: &egui::Context) {
        if !self.ui.about {
            return;
        }
        let mut open = true;
        egui::Window::new("About rustudio")
            .order(egui::Order::Foreground)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                crate::icons::logo(ui, 32.0);
                ui.label(RichText::new(format!("rustudio {}", env!("CARGO_PKG_VERSION"))).strong());
                ui.label("A native editor for Roblox places. Not made by Roblox.");
                ui.label("Icons: Tabler Icons (MIT). See CREDITS.md.");
            });
        self.ui.about = open;
    }
}


impl Editor {
    fn selected_csg_parts(&self) -> Vec<Ref> {
        self.game
            .doc
            .selection
            .iter()
            .copied()
            .filter(|&r| {
                self.game
                    .doc
                    .class_of(r)
                    .is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart") && c != "Terrain")
            })
            .collect()
    }

    pub(crate) fn can_csg_combine(&self) -> bool {
        self.selected_csg_parts().len() >= 2
    }

    pub(crate) fn can_csg_negate(&self) -> bool {
        self.selected_csg_parts().iter().any(|&r| {
            self.game
                .doc
                .class_of(r)
                .is_some_and(|c| c != "NegateOperation")
        })
    }

    pub(crate) fn can_csg_separate(&self) -> bool {
        self.game.doc.selection.iter().any(|&r| {
            self.game
                .doc
                .class_of(r)
                .is_some_and(|c| rustudio_core::doc::is_a(&c, "PartOperation"))
                && matches!(
                    self.game.doc.prop(r, "ChildData2"),
                    Some(Variant::SharedString(s)) if !s.data().is_empty()
                )
        })
    }

    fn csg_part_polys(&self, r: Ref) -> Result<(Vec<rustudio_engine::runtime::domains::geometry::csg::Poly>, rustudio_core::math::Xform), String> {
        use rustudio_engine::runtime::domains::geometry::csg;
        let doc = &self.game.doc;
        let class = doc.class_of(r).ok_or_else(|| "Unknown part".to_string())?;
        let class = class.as_str();
        let xf = rustudio_core::doc::xform_of(doc, r).ok_or_else(|| "Missing CFrame".to_string())?;
        let size = rustudio_core::doc::vec3_of(doc.prop(r, "Size")).unwrap_or(glam::Vec3::ONE);
        let color = match doc.prop(r, "Color") {
            Some(Variant::Color3uint8(c)) => [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0],
            Some(Variant::Color3(c)) => [c.r, c.g, c.b],
            Some(Variant::BrickColor(b)) => {
                let c = b.to_color3uint8();
                [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0]
            }
            _ => [163.0 / 255.0, 162.0 / 255.0, 165.0 / 255.0],
        };
        let shape = if class == "WedgePart" {
            csg::Shape::Wedge
        } else if class == "CornerWedgePart" {
            csg::Shape::CornerWedge
        } else if rustudio_core::doc::is_a(class, "Part") {
            match rustudio_core::doc::enum_u32(doc.prop(r, "Shape")) {
                Some(0) => csg::Shape::Ball,
                Some(2) => csg::Shape::Cylinder,
                Some(3) => csg::Shape::Wedge,
                Some(4) => csg::Shape::CornerWedge,
                _ => csg::Shape::Block,
            }
        } else if class == "TrussPart" {
            csg::Shape::Block
        } else if class == "MeshPart" || rustudio_core::doc::is_a(class, "PartOperation") {
            let mesh_id = if class == "MeshPart" {
                rustudio_core::doc::content_string(doc.prop(r, "MeshId"))
                    .or_else(|| rustudio_core::doc::content_string(doc.prop(r, "MeshContent")))
            } else {
                rustudio_core::mesh::union_mesh(doc, r).map(|m| m.id)
            };
            match mesh_id {
                Some(id) => {
                    let off = rustudio_core::mesh_bvh::union_offset(&id);
                    match rustudio_core::assets::mesh_triangles(&id) {
                        Some(t) => csg::Shape::Mesh(t, off),
                        None => return Err("CSG source mesh not loaded yet".into()),
                    }
                }
                None => csg::Shape::Block,
            }
        } else {
            return Err(format!("Unsupported part type: {class}"));
        };
        Ok((csg::part_polys(&shape, &xf, size, color), xf))
    }

    fn build_csg_instance(
        &self,
        main: Ref,
        class: &str,
        name: &str,
        piece: &rustudio_engine::runtime::domains::geometry::ops::Piece,
        child_data: Vec<u8>,
        negate_tint: bool,
    ) -> rbx_dom_weak::InstanceBuilder {
        const COPIED: &[&str] = &[
            "Anchored", "Archivable", "CanCollide", "CanQuery", "CanTouch", "CastShadow",
            "CollisionGroup", "CollisionGroupId", "Color", "CustomPhysicalProperties",
            "EnableFluidForces", "Locked", "Massless", "Material", "MaterialVariant",
            "MaterialVariantSerialized", "Reflectance", "RootPriority", "Transparency",
            "BackSurface", "BottomSurface", "FrontSurface", "LeftSurface", "RightSurface", "TopSurface",
        ];
        let mut b = rbx_dom_weak::InstanceBuilder::new(class).with_name(name);
        if let Some(inst) = self.game.doc.dom.get_by_ref(main) {
            for k in COPIED {
                if let Some(v) = inst.properties.get(&rbx_dom_weak::ustr(k)) {
                    b = b.with_property(*k, v.clone());
                }
            }
        }
        let s = piece.size;
        b = b
            .with_property("CFrame", Variant::CFrame(piece.xf.to_cframe()))
            .with_property("Size", Variant::Vector3(rbx_dom_weak::types::Vector3::new(s.x, s.y, s.z)))
            .with_property("InitialSize", Variant::Vector3(rbx_dom_weak::types::Vector3::new(s.x, s.y, s.z)))
            .with_property("MeshData2", Variant::SharedString(rbx_dom_weak::types::SharedString::new(piece.blob.clone())))
            .with_property("ChildData2", Variant::SharedString(rbx_dom_weak::types::SharedString::new(child_data)))
            .with_property("UsePartColor", Variant::Bool(false))
            .with_property("TriangleCount", Variant::Int32(piece.tris as i32))
            .with_property("CollisionFidelity", Variant::Enum(rbx_dom_weak::types::Enum::from_u32(0)))
            .with_property("RenderFidelity", Variant::Enum(rbx_dom_weak::types::Enum::from_u32(0)));
        if negate_tint {
            b = b
                .with_property("Transparency", Variant::Float32(0.25))
                .with_property("Color", Variant::Color3uint8(rbx_dom_weak::types::Color3uint8::new(218, 70, 70)));
        }
        b
    }

    /// Real BSP-tree Solid Modeling: Union (subtracting any NegateOperations) or Intersect.
    pub(crate) fn csg_combine(&mut self, intersect: bool) {
        use rustudio_engine::runtime::domains::geometry::{csg, ops};
        let parts = self.selected_csg_parts();
        if parts.len() < 2 {
            self.warn("Select at least 2 parts to Union or Intersect");
            return;
        }
        let mut positives = Vec::new();
        let mut negatives = Vec::new();
        for &r in &parts {
            if self.game.doc.class_of(r).as_deref() == Some("NegateOperation") {
                negatives.push(r);
            } else {
                positives.push(r);
            }
        }
        if positives.is_empty() {
            self.warn("Select at least 1 solid part along with NegateOperation(s)");
            return;
        }
        if intersect && positives.len() < 2 {
            self.warn("Select at least 2 solid parts to Intersect");
            return;
        }
        let main = positives[0];
        let parent = self
            .game
            .doc
            .dom
            .get_by_ref(main)
            .map(|i| i.parent())
            .unwrap_or_else(|| self.game.doc.default_parent());
        let (mut acc, xf) = match self.csg_part_polys(main) {
            Ok(v) => v,
            Err(e) => return self.error(format!("CSG failed: {e}")),
        };
        for &r in &positives[1..] {
            let (p, _) = match self.csg_part_polys(r) {
                Ok(v) => v,
                Err(e) => return self.error(format!("CSG failed: {e}")),
            };
            acc = if intersect {
                csg::intersect(acc, p)
            } else {
                csg::union(acc, p)
            };
        }
        if !intersect {
            for &r in &negatives {
                let (p, _) = match self.csg_part_polys(r) {
                    Ok(v) => v,
                    Err(e) => return self.error(format!("CSG failed: {e}")),
                };
                acc = csg::subtract(acc, p);
            }
        }
        let tris = csg::triangles(&acc);
        if tris.is_empty() {
            self.warn("CSG result is empty");
            return;
        }
        let piece = match ops::piece(&tris, xf.rot) {
            Ok(p) => p,
            Err(e) => return self.error(format!("CSG failed: {e}")),
        };
        let child_data = self.game.doc.encode(&parts, false).unwrap_or_default();
        let (class, name) = if intersect {
            ("IntersectOperation", "Intersection")
        } else {
            ("UnionOperation", "Union")
        };
        let builder = self.build_csg_instance(main, class, name, &piece, child_data, false);
        let new_ref = self.game.doc.insert(parent, builder);
        let merged_set: std::collections::HashSet<Ref> = parts.iter().copied().collect();
        let mut joint_rebinds: Vec<(Ref, rbx_dom_weak::Ustr, Variant)> = Vec::new();
        for inst in self.game.doc.dom.descendants() {
            let ir = inst.referent();
            if merged_set.contains(&ir) || ir == new_ref {
                continue;
            }
            for key in ["Part0", "Part1", "Part0Internal", "Part1Internal"] {
                let uk = rbx_dom_weak::ustr(key);
                if let Some(Variant::Ref(target)) = inst.properties.get(&uk) {
                    if merged_set.contains(target) {
                        joint_rebinds.push((ir, uk, Variant::Ref(new_ref)));
                    }
                }
            }
        }
        if !joint_rebinds.is_empty() {
            self.game.doc.set_props("Rebind CSG joints", joint_rebinds, None);
        }
        self.game.doc.remove(&parts);
        self.select(vec![new_ref]);
        self.info(format!("Created {name} ({} triangles)", piece.tris));
    }

    /// Real BSP-tree Solid Modeling: Negate selected part(s) into NegateOperation(s).
    pub(crate) fn csg_negate(&mut self) {
        use rustudio_engine::runtime::domains::geometry::{csg, ops};
        let parts: Vec<Ref> = self
            .selected_csg_parts()
            .into_iter()
            .filter(|&r| self.game.doc.class_of(r).as_deref() != Some("NegateOperation"))
            .collect();
        if parts.is_empty() {
            self.warn("Select at least 1 part to Negate");
            return;
        }
        let mut created = Vec::new();
        let mut to_remove = Vec::new();
        for r in parts {
            let parent = self
                .game
                .doc
                .dom
                .get_by_ref(r)
                .map(|i| i.parent())
                .unwrap_or_else(|| self.game.doc.default_parent());
            let (polys, xf) = match self.csg_part_polys(r) {
                Ok(v) => v,
                Err(e) => {
                    self.error(format!("Negate failed: {e}"));
                    continue;
                }
            };
            let tris = csg::triangles(&polys);
            let piece = match ops::piece(&tris, xf.rot) {
                Ok(p) => p,
                Err(e) => {
                    self.error(format!("Negate failed: {e}"));
                    continue;
                }
            };
            let child_data = self.game.doc.encode(&[r], false).unwrap_or_default();
            let builder = self.build_csg_instance(r, "NegateOperation", "NegativePart", &piece, child_data, true);
            let new_ref = self.game.doc.insert(parent, builder);
            created.push(new_ref);
            to_remove.push(r);
        }
        if !to_remove.is_empty() {
            self.game.doc.remove(&to_remove);
            self.select(created);
        }
    }

    /// Real Solid Modeling: Separate PartOperation(s) back into their original source parts from ChildData2.
    pub(crate) fn csg_separate(&mut self) {
        let targets: Vec<(Ref, Ref, Vec<u8>)> = self
            .game
            .doc
            .selection
            .iter()
            .copied()
            .filter_map(|r| {
                let is_op = self
                    .game
                    .doc
                    .class_of(r)
                    .is_some_and(|c| rustudio_core::doc::is_a(&c, "PartOperation"));
                if !is_op {
                    return None;
                }
                let Variant::SharedString(ss) = self.game.doc.prop(r, "ChildData2")? else {
                    return None;
                };
                if ss.data().is_empty() {
                    return None;
                }
                let parent = self
                    .game
                    .doc
                    .dom
                    .get_by_ref(r)
                    .map(|i| i.parent())
                    .unwrap_or_else(|| self.game.doc.default_parent());
                Some((r, parent, ss.data().to_vec()))
            })
            .collect();
        if targets.is_empty() {
            self.warn("Selected operation has no ChildData2 to separate");
            return;
        }
        let mut restored = Vec::new();
        let mut to_remove = Vec::new();
        for (op_ref, parent, bytes) in targets {
            let inserted = self.game.doc.paste(&bytes, parent, "Separate");
            if !inserted.is_empty() {
                restored.extend(inserted);
                to_remove.push(op_ref);
            }
        }
        if !to_remove.is_empty() {
            self.game.doc.remove(&to_remove);
            self.select(restored);
        }
    }

    /// Native Constraint inserter (works when Roblox built-in ConstraintTool plugin is off).
    fn insert_native_constraint(&mut self, class: &str) {
        let parts = self.selected_parts();
        let Some(&p0) = parts.first() else {
            self.warn("Select at least one part to insert a constraint");
            return;
        };
        let is_part_pair = matches!(class, "WeldConstraint" | "NoCollisionConstraint");
        if is_part_pair {
            let mut b = rbx_dom_weak::InstanceBuilder::new(class)
                .with_name(class)
                .with_property("Part0", Variant::Ref(p0));
            if let Some(&p1) = parts.get(1) {
                b = b.with_property("Part1", Variant::Ref(p1));
            }
            let c = self.game.doc.insert(p0, b);
            self.select(vec![c]);
            return;
        }
        let a0 = self.game.doc.insert(
            p0,
            rbx_dom_weak::InstanceBuilder::new("Attachment").with_name("Attachment0"),
        );
        let mut b = rbx_dom_weak::InstanceBuilder::new(class)
            .with_name(class)
            .with_property("Attachment0", Variant::Ref(a0));
        if let Some(&p1) = parts.get(1) {
            let a1 = self.game.doc.insert(
                p1,
                rbx_dom_weak::InstanceBuilder::new("Attachment").with_name("Attachment1"),
            );
            b = b.with_property("Attachment1", Variant::Ref(a1));
        }
        let c = self.game.doc.insert(p0, b);
        self.select(vec![c]);
    }

    /// Centers WorldPivotData of selected Models to their bounding-box center (or resets PivotOffset on BaseParts).
    fn center_selected_pivots(&mut self) {
        let mut edits = Vec::new();
        let identity = rustudio_core::math::Xform {
            pos: glam::Vec3::ZERO,
            rot: glam::Mat3::IDENTITY,
        }
        .to_cframe();
        for &r in &self.game.doc.selection {
            let Some(cls) = self.game.doc.class_of(r) else { continue };
            if rustudio_core::doc::is_a(&cls, "BasePart") {
                edits.push((r, rbx_dom_weak::ustr("PivotOffset"), Variant::CFrame(identity)));
            } else if cls == "Model" {
                let mut lo = glam::Vec3::splat(f32::MAX);
                let mut hi = glam::Vec3::splat(f32::MIN);
                let mut any = false;
                for desc in self.game.doc.dom.descendants_of(r) {
                    if rustudio_core::doc::is_a(desc.class.as_str(), "BasePart") {
                        if let Some(xf) = rustudio_core::doc::xform_of(&self.game.doc, desc.referent()) {
                            let half = rustudio_core::doc::vec3_of(self.game.doc.prop(desc.referent(), "Size"))
                                .unwrap_or(glam::Vec3::ONE)
                                * 0.5;
                            lo = lo.min(xf.pos - half);
                            hi = hi.max(xf.pos + half);
                            any = true;
                        }
                    }
                }
                if any {
                    let center = (lo + hi) * 0.5;
                    let cf = rustudio_core::math::Xform {
                        pos: center,
                        rot: glam::Mat3::IDENTITY,
                    }
                    .to_cframe();
                    edits.push((r, rbx_dom_weak::ustr("WorldPivotData"), Variant::OptionalCFrame(Some(cf))));
                }
            }
        }
        if !edits.is_empty() {
            self.game.doc.set_props("Center Pivot", edits, None);
            self.info("Centered pivot on selection");
        }
    }

    /// Edit > Save as Default Instance: writes `<DefaultInstancesDir>/<ClassName>.rbxmx`.
    fn save_default_instance(&mut self) {
        let Some(&r) = self.game.doc.selection.first() else { return };
        let Some(class) = self.game.doc.class_of(r) else { return };
        let dir = match crate::studio_settings::get("Studio", "DefaultInstancesDir") {
            Some(crate::studio_settings::Val::Str(s)) if !s.is_empty() => std::path::PathBuf::from(s),
            _ => rustudio_core::paths::data().join("rustudio").join("DefaultInstances"),
        };
        if let Err(e) = std::fs::create_dir_all(&dir) {
            return self.error(format!("Save as Default Instance: {e}"));
        }
        let bytes = match self.game.doc.encode(&[r], true) {
            Ok(b) => b,
            Err(e) => return self.error(format!("Save as Default Instance: {e}")),
        };
        let path = dir.join(format!("{}.rbxmx", class.as_str()));
        match std::fs::write(&path, bytes) {
            Ok(()) => self.info(format!("Saved default {} to {}", class.as_str(), path.display())),
            Err(e) => self.error(format!("Save as Default Instance: {e}")),
        }
    }

    fn script_indent_unit() -> String {
        let spaces = crate::studio_settings::flag("Studio", "Indent Using Spaces", false);
        let width = (crate::studio_settings::num("Studio", "Tab Width", 4.0).round() as usize).clamp(1, 16);
        if spaces {
            " ".repeat(width)
        } else {
            "\t".to_string()
        }
    }

    fn apply_script_source(&mut self, r: Ref, label: &str, new_src: String) {
        if let Some(buf) = self.scripts.bufs.get_mut(&r) {
            if buf.text == new_src {
                return;
            }
            buf.text = new_src.clone();
        }
        self.game.doc.set_props(
            label,
            vec![(r, rbx_dom_weak::ustr("Source"), Variant::String(new_src))],
            None,
        );
    }

    fn format_active_script(&mut self) {
        let Some(r) = self.active_script_tab() else { return };
        let src = self
            .scripts
            .bufs
            .get(&r)
            .map(|b| b.text.clone())
            .or_else(|| match self.game.doc.prop(r, "Source") {
                Some(Variant::String(s)) => Some(s),
                _ => None,
            })
            .unwrap_or_default();
        let formatted = format_luau_source(&src, &Self::script_indent_unit());
        self.apply_script_source(r, "Format Document", formatted);
    }

    fn indent_active_script(&mut self, unindent: bool) {
        let Some(r) = self.active_script_tab() else { return };
        let src = self
            .scripts
            .bufs
            .get(&r)
            .map(|b| b.text.clone())
            .or_else(|| match self.game.doc.prop(r, "Source") {
                Some(Variant::String(s)) => Some(s),
                _ => None,
            })
            .unwrap_or_default();
        let updated = indent_luau_source(&src, &Self::script_indent_unit(), unindent);
        self.apply_script_source(r, if unindent { "Unindent" } else { "Indent" }, updated);
    }

    fn reload_active_script(&mut self) {
        let Some(r) = self.active_script_tab() else { return };
        let doc_src = match self.game.doc.prop(r, "Source") {
            Some(Variant::String(s)) => s,
            _ => String::new(),
        };
        if let Some(buf) = self.scripts.bufs.get_mut(&r) {
            buf.text = doc_src;
            buf.error = None;
        }
        self.info("Reloaded script buffer from DataModel");
    }

    fn cycle_script_tab(&mut self, forward: bool) {
        let mut refs: Vec<Ref> = self
            .scripts
            .bufs
            .keys()
            .copied()
            .filter(|&r| self.game.doc.dom.get_by_ref(r).is_some())
            .collect();
        if refs.len() < 2 {
            return;
        }
        refs.sort_by(|a, b| self.script_title(*a).cmp(&self.script_title(*b)));
        let cur = self.active_script_tab();
        let idx = cur.and_then(|c| refs.iter().position(|&x| x == c)).unwrap_or(0);
        let next = if forward {
            (idx + 1) % refs.len()
        } else {
            (idx + refs.len() - 1) % refs.len()
        };
        self.open_script.push(refs[next]);
    }
}

/// Strips single-line `--` comments and quoted string contents from a Luau line
/// so indentation keyword scanning is not fooled by words inside strings/comments.
fn strip_luau_strings_and_comments(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            out.push(' ');
            i += 1;
            continue;
        }
        if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            break;
        }
        if b == b'"' || b == b'\'' || b == b'`' {
            quote = Some(b);
            out.push(' ');
            i += 1;
            continue;
        }
        out.push(b as char);
        i += 1;
    }
    out
}

/// Formats Luau source code with consistent block indentation and clean trailing whitespace.
pub fn format_luau_source(src: &str, indent_unit: &str) -> String {
    let mut depth: usize = 0;
    let mut out = Vec::new();
    for raw_line in src.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            out.push(String::new());
            continue;
        }
        let code = strip_luau_strings_and_comments(trimmed);
        let tokens: Vec<&str> = code
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|t| !t.is_empty())
            .collect();
        let first_tok = tokens.first().copied().unwrap_or("");
        let starts_close = matches!(first_tok, "end" | "until" | "else" | "elseif")
            || trimmed.starts_with('}')
            || trimmed.starts_with(')');

        if starts_close {
            depth = depth.saturating_sub(1);
        }
        let mut line_out = String::with_capacity(depth * indent_unit.len() + trimmed.len());
        for _ in 0..depth {
            line_out.push_str(indent_unit);
        }
        line_out.push_str(trimmed);
        out.push(line_out);

        // Count opens vs closes on this line (excluding the leading close already accounted for).
        let mut opens: i32 = 0;
        let mut closes: i32 = 0;
        for (idx, &tok) in tokens.iter().enumerate() {
            match tok {
                "function" | "then" | "do" | "repeat" => opens += 1,
                "else" => {
                    if idx > 0 || starts_close {
                        opens += 1;
                    }
                }
                "end" | "until" => {
                    if !(idx == 0 && starts_close) {
                        closes += 1;
                    }
                }
                _ => {}
            }
        }
        // Account for `{`/`}` and `(`/`)` net balance.
        let mut brace_delta: i32 = 0;
        let mut first_char_close_handled = trimmed.starts_with('}') || trimmed.starts_with(')');
        for ch in code.chars() {
            match ch {
                '{' | '(' => brace_delta += 1,
                '}' | ')' => {
                    if first_char_close_handled {
                        first_char_close_handled = false;
                    } else {
                        brace_delta -= 1;
                    }
                }
                _ => {}
            }
        }
        let net = opens - closes + brace_delta;
        if net > 0 {
            depth = depth.saturating_add(net as usize);
        } else if net < 0 {
            depth = depth.saturating_sub((-net) as usize);
        }
    }
    let mut joined = out.join("\n");
    if src.ends_with('\n') && !joined.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

/// Indents or unindents every non-empty line in `src` by one `indent_unit`.
pub fn indent_luau_source(src: &str, indent_unit: &str, unindent: bool) -> String {
    let mut out = Vec::new();
    for line in src.lines() {
        if line.trim().is_empty() {
            out.push(String::new());
            continue;
        }
        if unindent {
            if let Some(rest) = line.strip_prefix(indent_unit) {
                out.push(rest.to_string());
            } else if let Some(rest) = line.strip_prefix('\t') {
                out.push(rest.to_string());
            } else {
                let spaces = line.bytes().take_while(|&b| b == b' ').count().min(indent_unit.len().max(1));
                out.push(line[spaces..].to_string());
            }
        } else {
            out.push(format!("{indent_unit}{line}"));
        }
    }
    let mut joined = out.join("\n");
    if src.ends_with('\n') && !joined.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

fn selection_export_stem(doc: &rustudio_core::doc::Document, sel: &[rbx_dom_weak::types::Ref]) -> String {
    let raw = sel
        .first()
        .and_then(|&r| doc.dom.get_by_ref(r))
        .map(|i| i.name.trim())
        .filter(|n| !n.is_empty())
        .unwrap_or("selection");
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim()
        .to_string();
    if cleaned.is_empty() {
        "selection".to_string()
    } else {
        cleaned
    }
}

impl Editor {
    /// Opens a Save dialog to export only the currently selected instance(s)
    /// and their descendants as a Wavefront `.obj` (+ `.mtl` + textures).
    pub fn export_selection_obj(&mut self) {
        use crate::file_dialog::{Kind, Purpose, Request};
        let sel = self.game.doc.selection.clone();
        if sel.is_empty() {
            self.warn("Select one or more objects to export as .obj.");
            return;
        }
        if !crate::export_3d::selection_has_parts(&self.game.doc, &self.game.scene, &sel) {
            self.warn("Nothing to export (no 3D parts in selection)");
            return;
        }
        let file = format!("{}.obj", selection_export_stem(&self.game.doc, &sel));
        let req = Request::export_obj("Export Selection as .obj", &file);
        self.dialogs.start(Purpose::ExportObj(sel), req, Kind::SaveFile);
    }

    /// Opens a Save dialog to export only the currently selected instance(s)
    /// and their descendants as a glTF 2.0 `.glb` (or `.gltf`).
    pub fn export_selection_glb(&mut self) {
        use crate::file_dialog::{Kind, Purpose, Request};
        let sel = self.game.doc.selection.clone();
        if sel.is_empty() {
            self.warn("Select one or more objects to export as .glb.");
            return;
        }
        if !crate::export_3d::selection_has_parts(&self.game.doc, &self.game.scene, &sel) {
            self.warn("Nothing to export (no 3D parts in selection)");
            return;
        }
        let file = format!("{}.glb", selection_export_stem(&self.game.doc, &sel));
        let req = Request::export_glb("Export Selection as .glb", &file);
        self.dialogs.start(Purpose::ExportGltf(sel), req, Kind::SaveFile);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn luau_formatter_indents_blocks_and_tables() {
        let raw = "local function greet(name)\nif name then\nprint(\"end then\")\nelse\nprint(\"hi\")\nend\nend\n";
        let expected = "local function greet(name)\n\tif name then\n\t\tprint(\"end then\")\n\telse\n\t\tprint(\"hi\")\n\tend\nend\n";
        assert_eq!(format_luau_source(raw, "\t"), expected);
    }

    #[test]
    fn luau_indent_and_unindent_roundtrip() {
        let raw = "local x = 1\n\nprint(x)\n";
        let indented = indent_luau_source(raw, "    ", false);
        assert_eq!(indented, "    local x = 1\n\n    print(x)\n");
        let unindented = indent_luau_source(&indented, "    ", true);
        assert_eq!(unindented, raw);
    }
}
