//! Studio panels and popups: Avatar Settings (File > Avatar Settings,
//! Avatar tab > Settings), the Insert Object popup (an Explorer row's "+",
//! Window > Insert Object, Ctrl+I) and View > Screenshot.
//!
//! Insert Object lists classes the way Studio's does: grouped by Studio's
//! own ReflectionMetadata ClassCategory (read at run time from the Studio
//! install, like the other Studio files in CREDITS.md), searchable, with
//! each class's icon. The Explorer also orders siblings by its ExplorerOrder.

use std::collections::HashMap;
use std::sync::OnceLock;

use egui::{RichText, Sense, Vec2};
use rbx_dom_weak::types::{Enum, Ref, Variant};

use crate::app::Editor;
use crate::studio_ui::InsertPopup;

#[path = "studio_tools_panels.rs"]
pub mod studio_tools_panels;

#[path = "anim_editor.rs"]
pub mod anim_editor;

#[derive(Default, Clone)]
pub struct ClassMeta {
    pub category: String,
    pub explorer_order: Option<i32>,
    /// ServiceVisibility (Always 0, Off 1, WithChildren 2), when set.
    pub service_visibility: Option<i32>,
}

/// Studio's ReflectionMetadata.xml, by class (empty until downloaded; never permanently latches empty).
pub fn class_meta() -> &'static HashMap<String, ClassMeta> {
    static M: OnceLock<HashMap<String, ClassMeta>> = OnceLock::new();
    static EMPTY: OnceLock<HashMap<String, ClassMeta>> = OnceLock::new();
    static LAST_TRY: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    if let Some(m) = M.get() {
        return m;
    }
    let mut guard = LAST_TRY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(m) = M.get() {
        return m;
    }
    if guard.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(2)) {
        return EMPTY.get_or_init(HashMap::new);
    }
    *guard = Some(std::time::Instant::now());
    let mut out = HashMap::new();
    if let Some(dir) = rustudio_core::default_scripts::studio_dir() {
        if let Ok(text) = std::fs::read_to_string(dir.join("ReflectionMetadata.xml")) {
            let field = |chunk: &str, name: &str| -> Option<String> {
                let key = format!("<string name=\"{name}\">");
                let i = chunk.find(&key)? + key.len();
                let j = chunk[i..].find("</string>")? + i;
                Some(chunk[i..j].to_string())
            };
            let field_tok = |chunk: &str, name: &str| -> Option<String> {
                let key = format!("<token name=\"{name}\">");
                let i = chunk.find(&key)? + key.len();
                let j = chunk[i..].find("</token>")? + i;
                Some(chunk[i..j].to_string())
            };
            for chunk in text.split("<Item class=\"ReflectionMetadataClass\"").skip(1) {
                let head = chunk.split("</Properties>").next().unwrap_or("");
                let Some(name) = field(head, "Name") else {
                    continue;
                };
                out.insert(
                    name,
                    ClassMeta {
                        category: field(head, "ClassCategory").unwrap_or_default(),
                        explorer_order: field(head, "ExplorerOrder").and_then(|v| v.trim().parse().ok()),
                        service_visibility: field_tok(head, "ServiceVisibility").and_then(|v| v.trim().parse().ok()),
                    },
                );
            }
        }
    }
    if !out.is_empty() {
        let _ = M.set(out);
        if let Some(m) = M.get() {
            return m;
        }
    }
    EMPTY.get_or_init(HashMap::new)
}

/// Studio's Explorer order for a class (lower first; classes without one last).
pub fn explorer_order(class: &str) -> i32 {
    class_meta()
        .get(class)
        .and_then(|m| m.explorer_order)
        .or_else(|| crate::service_visibility::builtin_service_meta(class).and_then(|m| m.explorer_order))
        .unwrap_or(i32::MAX)
}

/// Per-member ReflectionMetadata: (PropertyOrder, Browsable), by (class, member).
/// Never permanently latches empty so Android picks up ReflectionMetadata.xml once unpacked/downloaded.
pub fn member_meta() -> &'static HashMap<(String, String), (Option<i32>, bool)> {
    static M: OnceLock<HashMap<(String, String), (Option<i32>, bool)>> = OnceLock::new();
    static EMPTY: OnceLock<HashMap<(String, String), (Option<i32>, bool)>> = OnceLock::new();
    static LAST_TRY: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    if let Some(m) = M.get() {
        return m;
    }
    let mut guard = LAST_TRY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(m) = M.get() {
        return m;
    }
    if guard.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(2)) {
        return EMPTY.get_or_init(HashMap::new);
    }
    *guard = Some(std::time::Instant::now());
    let mut out = HashMap::new();
    if let Some(dir) = rustudio_core::default_scripts::studio_dir() {
        if let Ok(text) = std::fs::read_to_string(dir.join("ReflectionMetadata.xml")) {
            let field = |chunk: &str, tag: &str, name: &str| -> Option<String> {
                let key = format!("<{tag} name=\"{name}\">");
                let i = chunk.find(&key)? + key.len();
                let j = chunk[i..].find('<')? + i;
                Some(chunk[i..j].to_string())
            };
            for chunk in text.split("<Item class=\"ReflectionMetadataClass\"").skip(1) {
                let head = chunk.split("</Properties>").next().unwrap_or("");
                let Some(class) = field(head, "string", "Name") else {
                    continue;
                };
                for mem in chunk.split("<Item class=\"ReflectionMetadataMember\"").skip(1) {
                    let mh = mem.split("</Properties>").next().unwrap_or("");
                    let Some(name) = field(mh, "string", "Name") else {
                        continue;
                    };
                    let order = field(mh, "string", "PropertyOrder").and_then(|v| v.trim().parse().ok());
                    let browsable = field(mh, "bool", "Browsable")
                        .or_else(|| field(mh, "string", "Browsable"))
                        .is_none_or(|v| !v.trim().eq_ignore_ascii_case("false"));
                    out.insert((class.clone(), name), (order, browsable));
                }
            }
        }
    }
    if !out.is_empty() {
        let _ = M.set(out);
        if let Some(m) = M.get() {
            return m;
        }
    }
    EMPTY.get_or_init(HashMap::new)
}

const PANEL_ANIM_SECS: f32 = 0.155;

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

#[inline]
fn lerp_color(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
    let lerp = |u: u8, v: u8| -> u8 { (u as f32 + (v as f32 - u as f32) * t).round() as u8 };
    egui::Color32::from_rgba_unmultiplied(
        lerp(a.r(), b.r()),
        lerp(a.g(), b.g()),
        lerp(a.b(), b.b()),
        lerp(a.a(), b.a()),
    )
}

#[inline]
fn starts_with_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    haystack.len() >= needle.len()
        && haystack.as_bytes()[..needle.len()].eq_ignore_ascii_case(needle.as_bytes())
}

#[inline]
fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let nb = needle.as_bytes();
    haystack.as_bytes().windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb))
}

#[derive(Default)]
struct InsertClassCache {
    query: String,
    meta_len: usize,
    api_ready: bool,
    initialized: bool,
    /// Cached `(class_name, category)` pairs already filtered and sorted for `query`.
    entries: Vec<(&'static str, &'static str)>,
}

/// StarterPlayer.GameSettingsAvatar (Enum.GameAvatarType): R6 0, R15 1, PlayerChoice 2.
const AVATAR_TYPES: [(&str, u32, &str); 3] = [
    ("R15", 1, "Characters use the R15 body (15 parts)."),
    ("R6", 0, "Characters use the classic R6 body (6 parts)."),
    ("Player Choice", 2, "Each player's own avatar decides (rustudio: your avatar when signed in, else R15)."),
];

impl Editor {
    fn starter_player(&self) -> Option<Ref> {
        let root = self.game.doc.dom.root_ref();
        self.game.doc.find_child(root, "StarterPlayer")
    }

    /// The place's avatar type (StarterPlayer.GameSettingsAvatar), Studio's default R15.
    fn avatar_body_rules(&self) -> Option<Ref> {
        self.game.doc.find_avatar_body_rules()
    }

    pub fn avatar_type(&self) -> u32 {
        self.starter_player()
            .and_then(|sp| rustudio_render::scene::enum_u32(self.game.doc.prop(sp, "GameSettingsAvatar")))
            .or_else(|| {
                self.avatar_body_rules()
                    .and_then(|b| rustudio_render::scene::enum_u32(self.game.doc.prop(b, "AvatarType")))
            })
            .unwrap_or(1)
    }

    /// Sets the place's avatar type (undoable, saved with the place).
    /// Studio's setter (, on
    /// StarterPlayer, category "Character", value at with
    /// the component at) returns at once when the value
    /// is unchanged: no change is recorded, so no undo step either.
    pub fn set_avatar_type(&mut self, v: u32) {
        if v > 2 {
            return;
        }
        let root = self.game.doc.dom.root_ref();
        let sp = self.starter_player();
        let sp_matches = sp.is_none_or(|sp| {
            rustudio_render::scene::enum_u32(self.game.doc.prop(sp, "GameSettingsAvatar")) == Some(v)
        });
        let settings_existing = self.game.doc.find_child(root, "AvatarSettings");
        let stray_direct = settings_existing.and_then(|s| self.game.doc.find_child(s, "AvatarBodyRules"));
        let nested_rules = settings_existing
            .and_then(|s| self.game.doc.find_child(s, "AvatarRules"))
            .and_then(|r| self.game.doc.find_child(r, "AvatarBodyRules"));
        let rules_matches = stray_direct.is_none()
            && nested_rules.is_some_and(|b| {
                rustudio_render::scene::enum_u32(self.game.doc.prop(b, "AvatarType")) == Some(v)
            });
        if sp_matches && rules_matches {
            return;
        }
        let settings = settings_existing.unwrap_or_else(|| {
            self.game.doc.insert(
                root,
                rbx_dom_weak::InstanceBuilder::new("AvatarSettings").with_name("AvatarSettings"),
            )
        });
        // Remove any stray orphaned direct child AvatarSettings/AvatarBodyRules from earlier builds.
        while let Some(stray) = self.game.doc.find_child(settings, "AvatarBodyRules") {
            if self.game.doc.remove(&[stray]) == 0 {
                break;
            }
        }
        let avatar_rules = self.game.doc.find_child(settings, "AvatarRules").unwrap_or_else(|| {
            self.game.doc.insert(
                settings,
                rbx_dom_weak::InstanceBuilder::new("AvatarRules").with_name("DefaultAvatarRules"),
            )
        });
        let body_rules = self.game.doc.find_child(avatar_rules, "AvatarBodyRules").unwrap_or_else(|| {
            self.game.doc.insert(
                avatar_rules,
                rbx_dom_weak::InstanceBuilder::new("AvatarBodyRules").with_name("AvatarBodyRules"),
            )
        });
        let mut edit = Vec::with_capacity(2);
        if let Some(sp) = sp {
            edit.push((sp, rbx_dom_weak::ustr("GameSettingsAvatar"), Variant::Enum(Enum::from_u32(v))));
        }
        edit.push((body_rules, rbx_dom_weak::ustr("AvatarType"), Variant::Enum(Enum::from_u32(v))));
        self.game.doc.set_props("Avatar Type", edit, None);
    }

    /// The Avatar Settings panel (Studio: File > Avatar Settings).
    pub fn avatar_settings_ui(&mut self, ui: &mut egui::Ui) {
        let pal = crate::studio_ui::theme::current();
        ui.spacing_mut().interact_size.y = ui.spacing().interact_size.y.max(26.0);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(6.0);
                ui.label(RichText::new("Avatar Settings").strong().size(14.5).color(pal.text));
                ui.label(
                    RichText::new(
                        "Saved with the place (StarterPlayer.GameSettingsAvatar), so Play uses it here and in Roblox.",
                    )
                    .color(pal.text_muted)
                    .small(),
                );
                ui.add_space(10.0);

                // Section card: Avatar Type
                let cur = self.avatar_type();
                egui::Frame::new()
                    .fill(pal.card)
                    .stroke(egui::Stroke::new(1.0, pal.border))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new("Avatar Type").strong().color(pal.text));
                        ui.add_space(6.0);
                        ui.add_enabled_ui(self.game.play.is_none(), |ui| {
                            for (idx, (label, v, tip)) in AVATAR_TYPES.iter().enumerate() {
                                if idx > 0 {
                                    ui.add_space(6.0);
                                }
                                let selected = cur == *v;
                                let sel_t = ease_out_cubic(ui.ctx().animate_bool_with_time(
                                    ui.id().with(("avatar_sel", *v)),
                                    selected,
                                    0.15,
                                ));
                                let row_fill = lerp_color(pal.panel_alt, pal.selection, sel_t);
                                let row_stroke = lerp_color(pal.border, pal.accent, sel_t);
                                egui::Frame::new()
                                    .fill(row_fill)
                                    .stroke(egui::Stroke::new(1.0, row_stroke))
                                    .corner_radius(6.0)
                                    .inner_margin(egui::Margin::symmetric(10, 7))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        let r = ui
                                            .radio(selected, RichText::new(*label).strong().color(if selected { pal.selection_text } else { pal.text }))
                                            .on_hover_text(*tip);
                                        self.ui_rects.insert(avatar_type_key(*v), r.rect);
                                        if r.clicked() {
                                            self.set_avatar_type(*v);
                                        }
                                        ui.label(RichText::new(*tip).color(pal.text_muted).small());
                                    });
                            }
                        });
                        if self.game.play.is_some() {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("Stop Play mode to change Avatar Type.")
                                    .color(pal.warning)
                                    .small(),
                            );
                        }
                    });

                ui.add_space(10.0);

                // Section card: Active Play Rig
                let (rig, source) = self.game.rig_choice();
                let name = if rig == rustudio_engine::rig::RigType::R15 { "R15" } else { "R6" };
                egui::Frame::new()
                    .fill(pal.card)
                    .stroke(egui::Stroke::new(1.0, pal.border))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Next Play Rig:").strong().color(pal.text));
                            egui::Frame::new()
                                .fill(pal.accent)
                                .corner_radius(4.0)
                                .inner_margin(egui::Margin::symmetric(8, 2))
                                .show(ui, |ui| {
                                    ui.label(RichText::new(name).strong().color(pal.text_on_accent).small());
                                });
                            ui.label(
                                RichText::new(format!("(from the {})", source.label()))
                                    .color(pal.text_muted)
                                    .small(),
                            );
                        });
                    });
                ui.add_space(6.0);
            });
    }

    /// Opens Insert Object for `parent` at `at` (Studio's popup).
    pub fn open_insert_popup(&mut self, parent: Ref, at: egui::Pos2) {
        self.ui.insert_popup = Some(InsertPopup {
            parent,
            at,
            query: String::new(),
            opened_frame: self.game.frame_no,
        });
    }

    /// The Insert Object popup: a search field, then the classes that can
    /// be made, by Studio's category; Enter or a click inserts into the parent.
    pub fn insert_popup_ui(&mut self, ctx: &egui::Context) {
        self.studio_tools_windows_ui(ctx);
        self.anim_and_avatar_windows_ui(ctx);
        let anim_id = egui::Id::new("insert_object_popup_appear");
        let Some(mut pop) = self.ui.insert_popup.take() else {
            // Reset to 0.0 with duration 0.0 (zero idle repaints).
            let _ = ctx.animate_bool_with_time(anim_id, false, 0.0);
            return;
        };
        let appear_ease = ease_out_cubic(ctx.animate_bool_with_time(anim_id, true, PANEL_ANIM_SECS));
        let mut chosen: Option<String> = None;
        let mut close = false;
        let screen = ctx.content_rect().shrink(8.0);
        let popup_w = 240.0_f32.min(screen.width().max(180.0));
        let max_list_h = (screen.height() - 48.0).clamp(120.0, 400.0);
        let clamped_pos = egui::pos2(
            pop.at.x.clamp(screen.min.x, (screen.max.x - popup_w - 16.0).max(screen.min.x)),
            pop.at.y.clamp(screen.min.y, (screen.max.y - (max_list_h + 44.0).min(screen.height())).max(screen.min.y)),
        );
        let anim_pos = egui::pos2(clamped_pos.x, clamped_pos.y - (1.0 - appear_ease) * 6.0);
        let full_screen = ctx.content_rect();
        let backdrop = egui::Area::new(egui::Id::new("insert_object_popup_backdrop"))
            .order(egui::Order::Foreground)
            .fixed_pos(full_screen.min)
            .show(ctx, |ui| {
                ui.allocate_exact_size(full_screen.size(), Sense::click_and_drag()).1
            });
        let backdrop_layer = backdrop.response.layer_id;
        let area = egui::Area::new(egui::Id::new("insert_object_popup"))
            .order(egui::Order::Foreground)
            .fixed_pos(anim_pos)
            .show(ctx, |ui| {
                let popup_layer = ui.layer_id();
                ui.ctx().memory_mut(|m| m.areas_mut().set_sublayer(backdrop_layer, popup_layer));
                if appear_ease < 0.999 {
                    ui.multiply_opacity(0.25 + 0.75 * appear_ease);
                }
                let pal = crate::studio_ui::theme::current();
                egui::Frame::popup(ui.style())
                    .fill(pal.popup_bg)
                    .stroke(egui::Stroke::new(1.0, pal.border))
                    .corner_radius(8.0)
                    .show(ui, |ui| {
                    ui.set_width(popup_w);
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut pop.query)
                            .hint_text("Search object")
                            .desired_width((popup_w - 10.0).max(120.0)),
                    );
                    self.ui_rects.insert("insert.search", r.rect);
                    #[cfg(not(target_os = "android"))]
                    if pop.opened_frame + 1 >= self.game.frame_no {
                        r.request_focus();
                    }
                    let meta = class_meta();
                    let api = rustudio_core::api::get();
                    let q_empty = pop.query.is_empty();
                    let suggested: &[&str] = if q_empty {
                        match self.game.doc.class_of(pop.parent).as_deref() {
                            Some("Lighting") => &[
                                "Sky", "Atmosphere", "BloomEffect", "BlurEffect",
                                "ColorCorrectionEffect", "DepthOfFieldEffect",
                                "SunRaysEffect", "ColorGradingEffect", "Clouds",
                            ],
                            Some("Terrain") => &["Clouds"],
                            Some("Attachment") => &[
                                "PointLight", "SpotLight", "SurfaceLight", "ParticleEmitter",
                                "BillboardGui", "Sound", "ProximityPrompt", "Beam", "Trail",
                                "Fire", "Smoke", "Sparkles",
                            ],
                            Some(pc) if rustudio_core::doc::is_a(pc, "BasePart") => &[
                                "PointLight", "SpotLight", "SurfaceLight", "ParticleEmitter",
                                "Attachment", "Decal", "Texture", "SurfaceGui",
                                "BillboardGui", "Sound", "ClickDetector", "ProximityPrompt",
                            ],
                            _ => &[],
                        }
                    } else {
                        &[]
                    };
                    thread_local! {
                        static CACHE: std::cell::RefCell<InsertClassCache> =
                            std::cell::RefCell::new(InsertClassCache::default());
                    }
                    CACHE.with(|cell| {
                        let mut cache = cell.borrow_mut();
                        let meta_len = meta.len();
                        let api_ready = api.is_some();
                        if !cache.initialized
                            || cache.query != pop.query
                            || cache.meta_len != meta_len
                            || cache.api_ready != api_ready
                        {
                            cache.query.clear();
                            cache.query.push_str(&pop.query);
                            cache.meta_len = meta_len;
                            cache.api_ready = api_ready;
                            cache.initialized = true;
                            cache.entries.clear();
                            let cat_of = |c: &str| -> &'static str {
                                meta.get(c)
                                    .map(|m| m.category.as_str())
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("Other")
                            };
                            let mut seen: std::collections::HashSet<&'static str> =
                                std::collections::HashSet::with_capacity(256);
                            for &c in rustudio_core::doc::db().classes.keys() {
                                if rustudio_core::doc::is_creatable(c)
                                    && contains_ignore_ascii_case(c, &pop.query)
                                    && seen.insert(c)
                                {
                                    cache.entries.push((c, cat_of(c)));
                                }
                            }
                            if let Some(api) = api {
                                for c in api.classes.keys() {
                                    let s: &'static str = c.as_str();
                                    if rustudio_core::doc::is_creatable(s)
                                        && contains_ignore_ascii_case(s, &pop.query)
                                        && seen.insert(s)
                                    {
                                        cache.entries.push((s, cat_of(s)));
                                    }
                                }
                            }
                            if q_empty {
                                cache.entries.sort_unstable_by(|a, b| a.1.cmp(b.1).then_with(|| a.0.cmp(b.0)));
                            } else {
                                let q = pop.query.as_str();
                                cache.entries.sort_unstable_by(|a, b| {
                                    (!starts_with_ignore_ascii_case(a.0, q))
                                        .cmp(&!starts_with_ignore_ascii_case(b.0, q))
                                        .then_with(|| a.0.len().cmp(&b.0.len()))
                                        .then_with(|| a.0.cmp(b.0))
                                });
                            }
                        }

                        if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            chosen = suggested
                                .first()
                                .copied()
                                .or_else(|| cache.entries.first().map(|(c, _)| *c))
                                .map(str::to_string);
                        }
                        egui::ScrollArea::vertical().max_height(max_list_h).show(ui, |ui| {
                            if !suggested.is_empty() {
                                ui.label(RichText::new("Suggested").color(pal.text_muted));
                                for &c in suggested {
                                    let (r, resp) = ui.allocate_exact_size(Vec2::new(230.0, 22.0), Sense::click());
                                    if resp.hovered() {
                                        ui.painter().rect_filled(r, 4.0, pal.hover);
                                    }
                                    let icon = egui::Rect::from_min_size(r.min + Vec2::new(2.0, 3.0), Vec2::splat(16.0));
                                    crate::icons::paint_class_icon(ui.painter(), icon, c);
                                    ui.painter().text(
                                        egui::pos2(r.min.x + 24.0, r.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        c,
                                        egui::FontId::proportional(13.0),
                                        pal.text,
                                    );
                                    if resp.clicked() {
                                        chosen = Some(c.to_string());
                                    }
                                }
                                ui.add_space(4.0);
                            }
                            let mut last: &str = "";
                            for &(c, k) in cache.entries.iter().take(400) {
                                if !suggested.is_empty() && suggested.contains(&c) {
                                    continue;
                                }
                                if q_empty && k != last {
                                    ui.label(RichText::new(k).color(pal.text_muted));
                                    last = k;
                                }
                                let (r, resp) = ui.allocate_exact_size(Vec2::new(230.0, 22.0), Sense::click());
                                if resp.hovered() {
                                    ui.painter().rect_filled(r, 4.0, pal.hover);
                                }
                                let icon = egui::Rect::from_min_size(r.min + Vec2::new(2.0, 3.0), Vec2::splat(16.0));
                                crate::icons::paint_class_icon(ui.painter(), icon, c);
                                ui.painter().text(
                                    egui::pos2(r.min.x + 24.0, r.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    c,
                                    egui::FontId::proportional(13.0),
                                    pal.text,
                                );
                                if resp.clicked() {
                                    chosen = Some(c.to_string());
                                }
                            }
                        });
                    });
                });
            });
        let can_dismiss = pop.opened_frame + 1 < self.game.frame_no;
        let outside = can_dismiss
            && (backdrop.inner.clicked()
                || backdrop.inner.drag_started()
                || (ctx.input(|i| i.pointer.any_pressed())
                    && !ctx.pointer_interact_pos().is_some_and(|p| area.response.rect.contains(p))));
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) || outside {
            close = true;
        }
        if let Some(c) = chosen {
            self.insert_class(&c, pop.parent);
        } else if !close {
            self.ui.insert_popup = Some(pop);
        }
    }

    /// View > Screenshot: the window as a PNG in ~/Pictures.
    pub fn user_screenshot_tick(&mut self, ctx: &egui::Context) {
        if self.pending_user_shot.is_none() {
            return;
        }
        let shot = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let (Some(image), Some(path)) = (shot, self.pending_user_shot.clone()) {
            self.pending_user_shot = None;
            match crate::app::save_png(&image, &path) {
                Ok(()) => self.info(format!("Screenshot saved to {}", path.display())),
                Err(e) => self.warn(format!("Screenshot failed: {e}")),
            }
        }
    }
}

pub fn avatar_type_key(v: u32) -> &'static str {
    match v {
        0 => "avatar.R6",
        1 => "avatar.R15",
        _ => "avatar.PlayerChoice",
    }
}

#[cfg(test)]
mod tests {
    /// Studio's metadata, when the install is there: services order like
    /// its Explorer (Workspace, Players, Lighting… before the rest).
    #[test]
    fn explorer_order_from_studio() {
        if super::class_meta().is_empty() {
            return;
        }
        let o = super::explorer_order;
        assert!(o("Workspace") < o("Players") && o("Players") < o("Lighting"));
        assert!(o("Camera") < o("Part"));
        assert_eq!(super::class_meta()["ClickDetector"].category, "3D Interfaces");
    }
}
