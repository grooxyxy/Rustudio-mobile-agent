use std::collections::HashMap;
use std::time::Instant;

use egui::{FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use glam::{Mat3, Vec3};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::ustr;
use rustudio_core::math::Xform;
use rustudio_engine::ti;

use crate::app::{Editor, Tool};

use super::cache::TimelineDrawScratch;
use super::theme_ui::*;
use super::{
    anim_scroll_source, apply_timeline_pan_delta, clip_duration, compute_tree_col_width,
    evaluate_clip, inline_icon_btn, lookup_joint_value, mirror_joint_name, mirror_xform_lr,
    reverse_clip_in_doc, snap_time_to_fps, time_to_frame, AnimViewMode, KeyframeData,
    PoseEasingDirection, PoseEasingStyle, RigJointInfo, FPS_OPTIONS, SPEEDS,
};

impl Editor {
    pub fn focus_anim_target(&mut self) {
        self.game.scene.sync(&mut self.game.doc);
        let mut bounds: Option<(Vec3, Vec3)> = None;
        if let Some(rig_r) = self.ui.anim.rig_ref.filter(|r| self.game.doc.exists(*r)) {
            if let Some(sp) = self.game.scene.get(rig_r) {
                bounds = Some(crate::viewport::part_aabb(sp));
            }
            for inst in self.game.doc.dom.descendants_of(rig_r) {
                if let Some(sp) = self.game.scene.get(inst.referent()) {
                    let (mn, mx) = crate::viewport::part_aabb(sp);
                    bounds = Some(match bounds {
                        Some((bmin, bmax)) => (bmin.min(mn), bmax.max(mx)),
                        None => (mn, mx),
                    });
                }
            }
        }
        let target_bounds = bounds.or_else(|| self.selection_bounds());
        if let Some((mn, mx)) = target_bounds {
            let center = (mn + mx) * 0.5;
            let radius = ((mx - mn).length() * 0.5).max(1.5);
            self.game.cam.animate_focus(center, radius);
        }
    }

    pub fn show_anim_split_view(
        &mut self,
        ctx: &egui::Context,
        screen: egui::Rect,
    ) -> Option<egui::Rect> {
        if !self.ui.anim.anim_open || !self.ui.anim.split_view {
            if self.ui.anim.split_view_prev {
                self.ui.anim.split_view_prev = false;
                self.game.cam.target_ndc_offset = glam::Vec2::ZERO;
            }
            return None;
        }

        let m = 10.0;
        let is_landscape = screen.width() >= screen.height();
        let (card_rect, open_3d_rect) = if self.ui.anim.fullscreen_expanded {
            (screen.shrink(m), screen)
        } else if is_landscape {
            let card_w = (screen.width() * 0.48).clamp(280.0, (screen.width() - 160.0).max(280.0));
            let card = Rect::from_min_max(
                Pos2::new(screen.min.x + m, screen.min.y + m),
                Pos2::new(screen.min.x + card_w, screen.max.y - m),
            );
            let open = Rect::from_min_max(Pos2::new(card.max.x, screen.min.y), screen.max);
            (card, open)
        } else {
            let card_h = (screen.height() * 0.48).clamp(240.0, (screen.height() - 160.0).max(240.0));
            let card = Rect::from_min_max(
                Pos2::new(screen.min.x + m, screen.max.y - card_h),
                Pos2::new(screen.max.x - m, screen.max.y - m),
            );
            let open = Rect::from_min_max(screen.min, Pos2::new(screen.max.x, card.min.y));
            (card, open)
        };

        if self.ui.anim.fullscreen_expanded {
            self.game.cam.target_ndc_offset = glam::Vec2::ZERO;
        } else {
            let c = open_3d_rect.center();
            let ndc_x = ((c.x - screen.min.x) / screen.width().max(1.0)) * 2.0 - 1.0;
            let ndc_y = 1.0 - ((c.y - screen.min.y) / screen.height().max(1.0)) * 2.0;
            self.game.cam.target_ndc_offset = glam::Vec2::new(ndc_x, ndc_y);
        }

        if !self.ui.anim.split_view_prev {
            self.ui.anim.split_view_prev = true;
            self.focus_anim_target();
        }

        egui::Area::new(egui::Id::new("ruanim_split_view_card"))
            .order(egui::Order::Foreground)
            .fixed_pos(card_rect.min)
            .interactable(true)
            .show(ctx, |ui| {
                ui.set_min_size(card_rect.size());
                ui.set_max_size(card_rect.size());
                egui::Frame::new()
                    .fill(MAT_CARD)
                    .stroke(Stroke::new(1.0, MAT_BORDER))
                    .corner_radius(CARD_RADIUS)
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        let inner_sz = card_rect.size() - Vec2::splat(16.0);
                        ui.set_min_size(inner_sz.max(Vec2::splat(120.0)));
                        ui.set_max_size(inner_sz.max(Vec2::splat(120.0)));
                        self.anim_editor_body_ui(ui);
                    });
            });

        if !self.ui.anim.fullscreen_expanded {
            let pill_h = 40.0;
            let pill_w = 88.0;
            let pill_pos = Pos2::new(
                (open_3d_rect.max.x - pill_w - 14.0).max(open_3d_rect.min.x + 8.0),
                (open_3d_rect.max.y - pill_h - 14.0).max(open_3d_rect.min.y + 8.0),
            );
            let pill_resp = egui::Area::new(egui::Id::new("ruanim_split_orbit_recenter_pill"))
                .order(egui::Order::Foreground)
                .fixed_pos(pill_pos)
                .interactable(true)
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(MAT_CARD)
                        .stroke(Stroke::new(1.0, MAT_BORDER))
                        .corner_radius(CARD_RADIUS)
                        .inner_margin(egui::Margin::symmetric(6, 4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let orbit_on = self.ui.anim.orbit_mode;
                                let mode_icon = if orbit_on { "360" } else { "hand-move" };
                                if mat_icon_pill(
                                    ui,
                                    mode_icon,
                                    if orbit_on { "360 Orbit (tap for Pan)" } else { "Pan (tap for 360 Orbit)" },
                                    true,
                                    if orbit_on { MAT_LAVENDER } else { MAT_PEACH },
                                    true,
                                    Vec2::new(34.0, 32.0),
                                )
                                .clicked()
                                {
                                    self.ui.anim.orbit_mode = !self.ui.anim.orbit_mode;
                                }
                                if mat_icon_pill(
                                    ui,
                                    "focus",
                                    "Recenter camera on rig",
                                    false,
                                    MAT_LAVENDER,
                                    true,
                                    Vec2::new(34.0, 32.0),
                                )
                                .clicked()
                                {
                                    self.focus_anim_target();
                                }
                            });
                        });
                });
            self.game.touch.zones.direct_drag.push(pill_resp.response.rect);
        }

        Some(card_rect)
    }

    fn bake_active_clip(&mut self, rig_r: Ref, clip_r: Ref) {
        let kfs = self.anim_cached_kfs(clip_r);
        let joints = self.anim_cached_joints(rig_r);
        let dur = clip_duration(&kfs).max(self.ui.anim.timeline_length).clamp(0.05, 120.0);
        let fps = self.ui.anim.fps.clamp(1, 120);
        let total_frames = ((dur * fps as f32).round() as usize).clamp(1, 600);
        self.push_anim_undo(clip_r);
        for frame_idx in 0..=total_frames {
            let t = (frame_idx as f32 / fps as f32).min(dur);
            let evaluated = evaluate_clip(&kfs, t);
            for j in joints.iter() {
                if self.ui.anim.locked_joints.contains(&j.part1_name) {
                    continue;
                }
                if let Some(&xf) = lookup_joint_value(&evaluated, &j.part1_name, Some(j.motor_name.as_str())) {
                    self.write_joint_pose_inner(clip_r, t, &j.part1_name, xf, false);
                }
            }
        }
        self.apply_live_pose(rig_r, clip_r);
    }

    pub(super) fn anim_editor_body_ui(&mut self, ui: &mut egui::Ui) {
        self.sync_anim_selection();
        self.handle_anim_undo_redo_shortcuts(ui.ctx());
        if self.ui.anim.playing {
            ui.ctx().request_repaint();
        }

        let panel_w = ui.available_width().max(180.0);
        let panel_h = ui.available_height().max(90.0);
        let is_mobile = cfg!(target_os = "android") || panel_w < 760.0;
        let is_narrow = panel_w < 540.0;
        let pill_h = if is_mobile { 36.0 } else { 30.0 };
        let sq = Vec2::new(pill_h, pill_h);

        let rigs = self.anim_cached_rigs();
        let rig_r = self.ui.anim.rig_ref;
        let clips = self.anim_cached_clips(rig_r);
        let clip_r = self.ui.anim.clip_ref;

        let kfs_opt = clip_r.map(|cr| self.anim_cached_kfs(cr));
        if let Some(ref kfs) = kfs_opt {
            let kfs_dur = clip_duration(kfs);
            if kfs_dur > self.ui.anim.timeline_length {
                self.ui.anim.timeline_length = kfs_dur;
            }
        }
        let duration = self.ui.anim.timeline_length.clamp(0.1, 120.0);

        let mut picked_style: Option<PoseEasingStyle> = None;
        let mut picked_dir: Option<PoseEasingDirection> = None;
        let mut do_publish_roblox = false;
        let mut do_export_file = false;
        let mut do_save_anim_saves = false;
        let mut do_export_luau = false;
        let mut do_save_part_folder = false;
        let mut do_bake = false;

        egui::Frame::new()
            .fill(MAT_CARD)
            .corner_radius(CARD_RADIUS)
            .inner_margin(egui::Margin::same(4))
            .show(ui, |ui| {
                ui.set_min_size(Vec2::new((panel_w - 8.0).max(160.0), (panel_h - 8.0).max(80.0)));
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 5.0);

                egui::Frame::new()
                    .fill(MAT_HEADER)
                    .stroke(Stroke::new(1.0, MAT_BORDER))
                    .corner_radius(12.0)
                    .inner_margin(egui::Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        egui::ScrollArea::horizontal()
                            .id_salt("ruanim_mat_header_row")
                            .auto_shrink([false, true])
                            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                            .scroll_source(anim_scroll_source())
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    ui.set_min_height(pill_h);

                                    let (brand_r, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                                    rustudio_engine::ti::paint(ui.painter(), brand_r, "movie", MAT_LAVENDER);

                                    let is_rot = self.tool == Tool::Rotate;
                                    let is_mov = self.tool == Tool::Move;
                                    if mat_icon_pill(
                                        ui,
                                        "rotate-360",
                                        "Rotate limb gizmo",
                                        is_rot,
                                        MAT_PEACH,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.tool = Tool::Rotate;
                                    }
                                    if mat_icon_pill(
                                        ui,
                                        "arrows-move",
                                        "Move limb gizmo",
                                        is_mov,
                                        MAT_PEACH,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.tool = Tool::Move;
                                    }

                                    let (space_icon, space_tip) = if self.game.local_space {
                                        ("axis-x", "Local space (tap for World)")
                                    } else {
                                        ("world", "World space (tap for Local)")
                                    };
                                    if mat_icon_pill(
                                        ui,
                                        space_icon,
                                        space_tip,
                                        self.game.local_space,
                                        MAT_LAVENDER,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.game.local_space = !self.game.local_space;
                                    }

                                    let can_undo = self.can_anim_undo();
                                    let can_redo = self.can_anim_redo();
                                    if mat_icon_pill(
                                        ui,
                                        "arrow-back-up",
                                        "Undo animation edit (Ctrl+Z)",
                                        false,
                                        MAT_LAVENDER,
                                        can_undo,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.anim_undo();
                                    }
                                    if mat_icon_pill(
                                        ui,
                                        "arrow-forward-up",
                                        "Redo animation edit (Ctrl+Y)",
                                        false,
                                        MAT_LAVENDER,
                                        can_redo,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.anim_redo();
                                    }

                                    let time_label = if self.ui.anim.ruler_in_frames {
                                        let cf = time_to_frame(self.ui.anim.time, self.ui.anim.fps);
                                        let tf = time_to_frame(duration, self.ui.anim.fps);
                                        format!("F{cf} / {tf}")
                                    } else {
                                        format!("{:.2} / {:.2}s", self.ui.anim.time, duration)
                                    };
                                    let time_resp = mat_text_pill(
                                        ui,
                                        None,
                                        &time_label,
                                        "Clip length, FPS & playback speed",
                                        false,
                                        MAT_LAVENDER,
                                        true,
                                        pill_h,
                                    );
                                    egui::Popup::menu(&time_resp).show(|ui| {
                                        ui.set_min_width(210.0);
                                        ui.label(RichText::new("Timeline Settings").strong().color(MAT_LAVENDER));
                                        ui.add_space(4.0);
                                        ui.horizontal(|ui| {
                                            ui.label(RichText::new("Length:").color(MAT_TEXT_MUTED));
                                            let dv = ui.add(
                                                egui::DragValue::new(&mut self.ui.anim.timeline_length)
                                                    .range(0.1..=120.0)
                                                    .speed(0.05)
                                                    .suffix("s")
                                                    .max_decimals(2),
                                            );
                                            if dv.changed() {
                                                self.ui.anim.timeline_length =
                                                    self.ui.anim.timeline_length.clamp(0.1, 120.0);
                                                if self.ui.anim.time > self.ui.anim.timeline_length {
                                                    self.ui.anim.time = self.ui.anim.timeline_length;
                                                }
                                            }
                                        });
                                        ui.add_space(4.0);
                                        ui.label(RichText::new("Frame Rate (FPS)").small().color(MAT_TEXT_MUTED));
                                        ui.horizontal(|ui| {
                                            for f in FPS_OPTIONS {
                                                if mat_text_pill(
                                                    ui,
                                                    None,
                                                    &format!("{f}"),
                                                    "",
                                                    self.ui.anim.fps == f,
                                                    MAT_LAVENDER,
                                                    true,
                                                    28.0,
                                                )
                                                .clicked()
                                                {
                                                    self.ui.anim.fps = f;
                                                }
                                            }
                                        });
                                        ui.add_space(4.0);
                                        ui.label(RichText::new("Playback Speed").small().color(MAT_TEXT_MUTED));
                                        ui.horizontal_wrapped(|ui| {
                                            for s in SPEEDS {
                                                if mat_text_pill(
                                                    ui,
                                                    None,
                                                    &format!("{s}x"),
                                                    "",
                                                    (self.ui.anim.speed - s).abs() < 0.01,
                                                    MAT_LAVENDER,
                                                    true,
                                                    28.0,
                                                )
                                                .clicked()
                                                {
                                                    self.ui.anim.speed = s;
                                                }
                                            }
                                        });
                                        ui.add_space(4.0);
                                        if mat_menu_row(
                                            ui,
                                            "timeline",
                                            "Show Ruler in Frames",
                                            Some(self.ui.anim.ruler_in_frames),
                                        ) {
                                            self.ui.anim.ruler_in_frames = !self.ui.anim.ruler_in_frames;
                                        }
                                        if mat_menu_row(
                                            ui,
                                            "layout-grid",
                                            "Show Timeline Grid",
                                            Some(self.ui.anim.show_grid),
                                        ) {
                                            self.ui.anim.show_grid = !self.ui.anim.show_grid;
                                        }
                                        ui.add_space(4.0);
                                        ui.label(
                                            egui::RichText::new("Grid Density")
                                                .size(10.5)
                                                .color(MAT_TEXT_DIM),
                                        );
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            for &(code, lbl) in &[(0u8, "Sparse"), (1u8, "Normal"), (2u8, "Dense")] {
                                                let active_d = self.ui.anim.grid_density == code;
                                                if mat_text_pill(
                                                    ui,
                                                    None,
                                                    lbl,
                                                    "",
                                                    active_d,
                                                    MAT_LAVENDER,
                                                    true,
                                                    26.0,
                                                )
                                                .clicked()
                                                {
                                                    self.ui.anim.grid_density = code;
                                                }
                                            }
                                        });
                                    });

                                    if mat_icon_pill(
                                        ui,
                                        "layout-sidebar",
                                        "Split-Screen Dock-Left view",
                                        self.ui.anim.split_view,
                                        MAT_PEACH,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.ui.anim.split_view = !self.ui.anim.split_view;
                                        if !self.ui.anim.split_view {
                                            self.ui.anim.split_view_prev = false;
                                            self.ui.anim.fullscreen_expanded = false;
                                            self.game.cam.target_ndc_offset = glam::Vec2::ZERO;
                                        }
                                    }

                                    let fs_icon = if self.ui.anim.fullscreen_expanded {
                                        "minimize"
                                    } else {
                                        "maximize"
                                    };
                                    if mat_icon_pill(
                                        ui,
                                        fs_icon,
                                        "Expand / restore RuAnimator",
                                        self.ui.anim.fullscreen_expanded,
                                        MAT_LAVENDER,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.ui.anim.fullscreen_expanded = !self.ui.anim.fullscreen_expanded;
                                    }

                                    if mat_icon_pill(
                                        ui,
                                        "x",
                                        "Close RuAnimator",
                                        false,
                                        MAT_DANGER,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.ui.anim.anim_open = false;
                                        self.ui.anim.split_view = false;
                                        self.ui.anim.split_view_prev = false;
                                        self.ui.anim.fullscreen_expanded = false;
                                        self.game.cam.target_ndc_offset = glam::Vec2::ZERO;
                                        self.stop_anim_preview();
                                    }
                                });
                            });
                    });

                if self.ui.anim.import_bar_open
                    || self.ui.anim.import_rx.is_some()
                    || self.ui.anim.import_status.is_some()
                {
                    egui::Frame::new()
                        .fill(MAT_HEADER)
                        .stroke(Stroke::new(1.0, MAT_BORDER))
                        .corner_radius(10.0)
                        .inner_margin(egui::Margin::symmetric(8, 5))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new("Import ID:").small().color(MAT_TEXT_MUTED));
                                let importing = self.ui.anim.import_rx.is_some();
                                let resp = ui.add_enabled(
                                    !importing,
                                    egui::TextEdit::singleline(&mut self.ui.anim.import_asset_input)
                                        .hint_text("rbxassetid://123456...")
                                        .desired_width(150.0),
                                );
                                let enter_pressed =
                                    resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                if mat_text_pill(
                                    ui,
                                    Some("download"),
                                    "Fetch",
                                    "",
                                    true,
                                    MAT_LAVENDER,
                                    !importing,
                                    28.0,
                                )
                                .clicked()
                                    || (enter_pressed && !importing)
                                {
                                    self.start_import_animation();
                                }
                                if importing {
                                    ui.spinner();
                                }
                                if let Some(status) = self.ui.anim.import_status.as_deref() {
                                    let col = if status.starts_with("Imported") {
                                        MAT_LAVENDER
                                    } else if status.starts_with("Fetching") {
                                        MAT_TEXT_MUTED
                                    } else {
                                        MAT_PEACH
                                    };
                                    ui.label(RichText::new(status).small().color(col));
                                }
                                if inline_icon_btn(ui, "x", "Close import bar", MAT_TEXT_DIM, Vec2::splat(24.0))
                                    .clicked()
                                {
                                    self.ui.anim.import_bar_open = false;
                                    if self.ui.anim.import_rx.is_none() {
                                        self.ui.anim.import_status = None;
                                    }
                                }
                            });
                        });
                }

                if self.ui.anim.attach_drawer_open {
                    egui::Frame::new()
                        .fill(MAT_HEADER)
                        .stroke(Stroke::new(1.0, MAT_BORDER))
                        .corner_radius(10.0)
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            self.attach_part_panel_ui(ui);
                        });
                }

                let Some(rig_r) = rig_r else {
                    let rem = ui.available_size();
                    ui.allocate_ui_with_layout(
                        Vec2::new(rem.x.max(160.0), rem.y.max(48.0)),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(
                                    "No Rig or target selected. Select any Rig, Part, MeshPart, or Model in Workspace to animate.",
                                )
                                .color(MAT_TEXT_MUTED),
                            );
                        },
                    );
                    return;
                };

                let Some(clip_r) = clip_r else {
                    let rem = ui.available_size();
                    ui.allocate_ui_with_layout(
                        Vec2::new(rem.x.max(160.0), rem.y.max(48.0)),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("No KeyframeSequence selected.").color(MAT_TEXT_MUTED));
                                if mat_text_pill(
                                    ui,
                                    Some("plus"),
                                    "New Clip",
                                    "Create a new animation clip",
                                    true,
                                    MAT_LAVENDER,
                                    true,
                                    pill_h,
                                )
                                .clicked()
                                {
                                    self.create_new_clip(rig_r);
                                }
                            });
                        },
                    );
                    return;
                };

                let kfs = kfs_opt.unwrap_or_else(|| self.anim_cached_kfs(clip_r));
                let joints = self.anim_cached_joints(rig_r);

                let near_kf = kfs
                    .iter()
                    .filter(|k| k.kf_ref.is_some() && (k.time - self.ui.anim.time).abs() < 0.05)
                    .min_by(|a, b| {
                        (a.time - self.ui.anim.time)
                            .abs()
                            .partial_cmp(&(b.time - self.ui.anim.time).abs())
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                let near_kf_time = near_kf.map(|k| k.time);
                let sel_joint_motor = self.ui.anim.selected_joint.as_deref().and_then(|sj| {
                    joints
                        .iter()
                        .find(|j| j.part1_name == sj)
                        .map(|j| j.motor_name.as_str())
                });
                let cur_pose_for_easing = near_kf.and_then(|kf| {
                    self.ui
                        .anim
                        .selected_joint
                        .as_deref()
                        .and_then(|sj| kf.lookup_name(sj, sel_joint_motor))
                        .or_else(|| kf.poses.values().next())
                });
                let cur_style = cur_pose_for_easing
                    .map(|p| p.easing_style)
                    .unwrap_or(PoseEasingStyle::Linear);
                let cur_dir = cur_pose_for_easing
                    .map(|p| p.easing_dir)
                    .unwrap_or(PoseEasingDirection::In);

                egui::Frame::new()
                    .fill(MAT_HEADER)
                    .stroke(Stroke::new(1.0, MAT_BORDER))
                    .corner_radius(12.0)
                    .inner_margin(egui::Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        egui::ScrollArea::horizontal()
                            .id_salt("ruanim_mat_transport_row")
                            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                            .scroll_source(anim_scroll_source())
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    ui.set_min_height(pill_h);

                                    let collapse_icon = if self.ui.anim.timeline_collapsed {
                                        "chevron-right"
                                    } else {
                                        "chevron-down"
                                    };
                                    if mat_icon_pill(
                                        ui,
                                        collapse_icon,
                                        "Collapse / expand timeline body",
                                        self.ui.anim.timeline_collapsed,
                                        MAT_LAVENDER,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.ui.anim.timeline_collapsed = !self.ui.anim.timeline_collapsed;
                                    }

                                    let clip_menu_resp = mat_icon_pill(
                                        ui,
                                        "dots",
                                        "Clip, Rig & Animation tools",
                                        false,
                                        MAT_LAVENDER,
                                        true,
                                        sq,
                                    );
                                    let rig_entries = self.anim_rig_combo_entries(&rigs);
                                    egui::Popup::menu(&clip_menu_resp).show(|ui| {
                                        ui.set_min_width(220.0);
                                        egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                                            ui.label(RichText::new("Active Rig").small().color(MAT_TEXT_DIM));
                                            for (r, name) in rig_entries.iter() {
                                                let active = self.ui.anim.rig_ref == Some(*r);
                                                if mat_menu_row(ui, "bone", name, Some(active)) {
                                                    self.stop_anim_preview();
                                                    self.ui.anim.rig_ref = Some(*r);
                                                    self.ui.anim.clip_ref = None;
                                                    self.ui.anim.selected_joint = None;
                                                    ui.close();
                                                }
                                            }
                                            ui.separator();
                                            ui.label(RichText::new("Clips").small().color(MAT_TEXT_DIM));
                                            for (c, name) in clips.iter() {
                                                let active = self.ui.anim.clip_ref == Some(*c);
                                                if mat_menu_row(ui, "timeline", name, Some(active)) {
                                                    self.ui.anim.clip_ref = Some(*c);
                                                    self.ui.anim.time = 0.0;
                                                    self.ui.anim.ping_pong_reverse = false;
                                                    self.ui.anim.play_reverse = false;
                                                    self.sync_timeline_to_clip(*c);
                                                    if let Some(Variant::Bool(l)) = self.game.doc.prop(*c, "Loop") {
                                                        self.ui.anim.looping = l;
                                                    }
                                                    self.apply_live_pose(rig_r, *c);
                                                    ui.close();
                                                }
                                            }
                                            ui.separator();
                                            if mat_menu_row(ui, "plus", "New Clip", None) {
                                                self.create_new_clip(rig_r);
                                                ui.close();
                                            }
                                            if mat_menu_row(ui, "copy", "Duplicate Clip", None) {
                                                self.duplicate_active_clip(rig_r, clip_r);
                                                ui.close();
                                            }
                                            if mat_menu_row(ui, "folder", "Save to AnimSaves", None) {
                                                do_save_anim_saves = true;
                                                ui.close();
                                            }
                                            if mat_menu_row(ui, "download", "Import rbxassetid://", None) {
                                                self.ui.anim.import_bar_open = !self.ui.anim.import_bar_open;
                                                ui.close();
                                            }
                                            if mat_menu_row(ui, "cloud-upload", "Publish to Roblox...", None) {
                                                do_publish_roblox = true;
                                                ui.close();
                                            }
                                            if mat_menu_row(ui, "device-floppy", "Export File (.rbxm)...", None) {
                                                do_export_file = true;
                                                ui.close();
                                            }
                                            if mat_menu_row(ui, "code", "Export Part Script (Luau)", None) {
                                                do_export_luau = true;
                                                ui.close();
                                            }
                                            if mat_menu_row(ui, "folder", "Save Part Track Folder", None) {
                                                do_save_part_folder = true;
                                                ui.close();
                                            }
                                            ui.separator();
                                            if mat_menu_row(ui, "flip-horizontal", "Mirror Pose L/R", None) {
                                                if self.ui.anim.pose_clipboard.is_none() {
                                                    self.copy_current_pose(&kfs);
                                                }
                                                self.paste_pose_at_playhead(rig_r, clip_r, true);
                                                ui.close();
                                            }
                                            if mat_menu_row(ui, "arrows-left-right", "Reverse Clip", None) {
                                                self.push_anim_undo(clip_r);
                                                if reverse_clip_in_doc(&mut self.game.doc, clip_r) {
                                                    self.apply_live_pose(rig_r, clip_r);
                                                } else {
                                                    self.ui.anim.undo_stack.pop();
                                                }
                                                ui.close();
                                            }
                                            if mat_menu_row(ui, "keyframe-filled", "Bake Clip to FPS", None) {
                                                do_bake = true;
                                                ui.close();
                                            }
                                            ui.separator();
                                            if mat_menu_row(
                                                ui,
                                                "arrow-bar-to-down",
                                                "Floor Collision",
                                                Some(self.ui.anim.floor_collision),
                                            ) {
                                                self.ui.anim.floor_collision = !self.ui.anim.floor_collision;
                                                self.ui.anim.cached_floor_y = None;
                                                self.apply_live_pose(rig_r, clip_r);
                                            }
                                            if mat_menu_row(
                                                ui,
                                                "player-record-filled",
                                                "Auto-Key",
                                                Some(self.ui.anim.auto_key),
                                            ) {
                                                self.ui.anim.auto_key = !self.ui.anim.auto_key;
                                            }
                                            if mat_menu_row(
                                                ui,
                                                "magnet",
                                                "Snap to Frames",
                                                Some(self.ui.anim.snap_frames),
                                            ) {
                                                self.ui.anim.snap_frames = !self.ui.anim.snap_frames;
                                            }
                                            ui.separator();
                                            ui.label(RichText::new("Speed").small().color(MAT_TEXT_DIM));
                                            ui.horizontal_wrapped(|ui| {
                                                for s in SPEEDS {
                                                    if mat_text_pill(
                                                        ui,
                                                        None,
                                                        &format!("{s}x"),
                                                        "",
                                                        (self.ui.anim.speed - s).abs() < 0.01,
                                                        MAT_LAVENDER,
                                                        true,
                                                        28.0,
                                                    )
                                                    .clicked()
                                                    {
                                                        self.ui.anim.speed = s;
                                                    }
                                                }
                                            });
                                        });
                                    });

                                    if mat_icon_pill(
                                        ui,
                                        "player-skip-back-filled",
                                        "Jump to start",
                                        false,
                                        MAT_LAVENDER,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.ui.anim.time = 0.0;
                                        self.ui.anim.ping_pong_reverse = false;
                                        self.ui.anim.play_reverse = false;
                                        self.ui.anim.playing = false;
                                        self.ui.anim.last_tick = None;
                                        self.apply_live_pose(rig_r, clip_r);
                                    }
                                    if mat_icon_pill(
                                        ui,
                                        "player-track-prev-filled",
                                        "Previous keyframe",
                                        false,
                                        MAT_LAVENDER,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.jump_prev_keyframe(rig_r, clip_r, &kfs);
                                    }
                                    let playing_rev = self.ui.anim.playing && self.ui.anim.play_reverse;
                                    if mat_icon_pill(
                                        ui,
                                        "chevron-left",
                                        "Play Reverse",
                                        playing_rev,
                                        MAT_LAVENDER,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        if playing_rev {
                                            self.ui.anim.playing = false;
                                            self.ui.anim.play_reverse = false;
                                            self.ui.anim.last_tick = None;
                                        } else {
                                            self.ui.anim.playing = true;
                                            self.ui.anim.play_reverse = true;
                                            self.ui.anim.last_tick = Some(Instant::now());
                                            if self.ui.anim.time <= 0.001 {
                                                self.ui.anim.time = duration;
                                            }
                                            self.apply_live_pose(rig_r, clip_r);
                                            ui.ctx().request_repaint();
                                        }
                                    }
                                    let playing_fwd = self.ui.anim.playing && !self.ui.anim.play_reverse;
                                    if mat_icon_pill(
                                        ui,
                                        if playing_fwd {
                                            "player-pause-filled"
                                        } else {
                                            "player-play-filled"
                                        },
                                        if playing_fwd { "Pause" } else { "Play" },
                                        playing_fwd,
                                        MAT_LAVENDER,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        if playing_fwd {
                                            self.ui.anim.playing = false;
                                            self.ui.anim.last_tick = None;
                                        } else {
                                            self.ui.anim.playing = true;
                                            self.ui.anim.play_reverse = false;
                                            self.ui.anim.last_tick = Some(Instant::now());
                                            if self.ui.anim.time >= duration && !self.ui.anim.ping_pong {
                                                self.ui.anim.time = 0.0;
                                            }
                                            self.apply_live_pose(rig_r, clip_r);
                                            ui.ctx().request_repaint();
                                        }
                                    }
                                    if mat_icon_pill(
                                        ui,
                                        "player-track-next-filled",
                                        "Next keyframe",
                                        false,
                                        MAT_LAVENDER,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.jump_next_keyframe(rig_r, clip_r, &kfs);
                                    }
                                    if mat_icon_pill(
                                        ui,
                                        "player-skip-forward-filled",
                                        "Jump to end",
                                        false,
                                        MAT_LAVENDER,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.ui.anim.time = duration;
                                        self.ui.anim.playing = false;
                                        self.ui.anim.play_reverse = false;
                                        self.ui.anim.last_tick = None;
                                        self.apply_live_pose(rig_r, clip_r);
                                    }
                                    if mat_icon_pill(
                                        ui,
                                        "repeat",
                                        "Loop playback",
                                        self.ui.anim.looping,
                                        MAT_LAVENDER,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.ui.anim.looping = !self.ui.anim.looping;
                                        self.game.doc.set_props(
                                            "Toggle Animation Loop",
                                            vec![(clip_r, ustr("Loop"), Variant::Bool(self.ui.anim.looping))],
                                            None,
                                        );
                                    }

                                    ui.add_space(4.0);

                                    let dope_on = self.ui.anim.mode == AnimViewMode::Clip;
                                    let curves_on = self.ui.anim.mode == AnimViewMode::Graph;
                                    let ik_on = self.ui.anim.ik_mode;
                                    if mat_icon_pill(
                                        ui,
                                        "timeline",
                                        "DopeSheet timeline",
                                        dope_on,
                                        MAT_LAVENDER,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.ui.anim.mode = AnimViewMode::Clip;
                                    }
                                    if mat_icon_pill(
                                        ui,
                                        "chart-line",
                                        "Curve Graph Editor",
                                        curves_on,
                                        MAT_LAVENDER,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.ui.anim.mode = AnimViewMode::Graph;
                                    }
                                    if mat_icon_pill(
                                        ui,
                                        "bone",
                                        "Interactive Limb IK solver (drag hands/feet)",
                                        ik_on,
                                        MAT_LAVENDER,
                                        true,
                                        sq,
                                    )
                                    .clicked()
                                    {
                                        self.ui.anim.ik_mode = !self.ui.anim.ik_mode;
                                        if self.ui.anim.ik_mode {
                                            self.tool = Tool::Move;
                                        }
                                    }

                                    let gear_resp = mat_icon_pill(
                                        ui,
                                        "settings",
                                        "Drawers, Easing & Playback Options",
                                        false,
                                        MAT_LAVENDER,
                                        true,
                                        sq,
                                    );
                                    egui::Popup::menu(&gear_resp).show(|ui| {
                                        ui.set_min_width(215.0);
                                        if mat_menu_row(
                                            ui,
                                            "adjustments",
                                            "Pose Inspector Drawer",
                                            Some(self.ui.anim.pose_drawer_open),
                                        ) {
                                            self.ui.anim.pose_drawer_open = !self.ui.anim.pose_drawer_open;
                                        }
                                        if mat_menu_row(
                                            ui,
                                            "link-plus",
                                            "Attach Part / Weapon",
                                            Some(self.ui.anim.attach_drawer_open),
                                        ) {
                                            self.ui.anim.attach_drawer_open = !self.ui.anim.attach_drawer_open;
                                        }
                                        if mat_menu_row(
                                            ui,
                                            "timeline",
                                            "Camera & VFX Tracks",
                                            Some(self.ui.anim.cam_vfx_drawer_open),
                                        ) {
                                            self.ui.anim.cam_vfx_drawer_open = !self.ui.anim.cam_vfx_drawer_open;
                                        }
                                        if mat_menu_row(
                                            ui,
                                            "arrows-exchange",
                                            "Ping-Pong Playback",
                                            Some(self.ui.anim.ping_pong),
                                        ) {
                                            self.ui.anim.ping_pong = !self.ui.anim.ping_pong;
                                            self.ui.anim.ping_pong_reverse = false;
                                        }
                                        if mat_menu_row(
                                            ui,
                                            "player-stop-filled",
                                            "Stop & Restore Rest Pose",
                                            None,
                                        ) {
                                            self.ui.anim.time = 0.0;
                                            self.ui.anim.play_reverse = false;
                                            self.ui.anim.ping_pong_reverse = false;
                                            self.stop_anim_preview();
                                            ui.close();
                                        }
                                        ui.separator();
                                        ui.label(RichText::new("Keyframe Easing").small().color(MAT_TEXT_DIM));
                                        ui.horizontal(|ui| {
                                            egui::ComboBox::from_id_salt("mat_easing_style")
                                                .selected_text(RichText::new(cur_style.label()).color(cur_style.color()))
                                                .width(88.0)
                                                .show_ui(ui, |ui| {
                                                    for s in PoseEasingStyle::ALL {
                                                        if ui
                                                            .selectable_label(
                                                                cur_style == s,
                                                                RichText::new(s.label()).color(s.color()),
                                                            )
                                                            .clicked()
                                                        {
                                                            picked_style = Some(s);
                                                        }
                                                    }
                                                });
                                            egui::ComboBox::from_id_salt("mat_easing_dir")
                                                .selected_text(cur_dir.label())
                                                .width(68.0)
                                                .show_ui(ui, |ui| {
                                                    for d in PoseEasingDirection::ALL {
                                                        if ui.selectable_label(cur_dir == d, d.label()).clicked() {
                                                            picked_dir = Some(d);
                                                        }
                                                    }
                                                });
                                        });
                                    });
                                });
                            });
                    });

                if do_publish_roblox {
                    let cname = self
                        .game
                        .doc
                        .dom
                        .get_by_ref(clip_r)
                        .map(|i| i.name.clone())
                        .unwrap_or_else(|| "Animation".into());
                    self.open_publish_dialog("Animation", vec![clip_r], cname);
                } else if do_export_file {
                    self.export_active_clip(clip_r);
                } else if do_save_anim_saves {
                    self.save_clip_to_anim_saves(rig_r, clip_r);
                } else if do_export_luau {
                    self.export_part_anim_luau_script(rig_r, clip_r);
                } else if do_save_part_folder {
                    self.save_part_track_folder(rig_r, clip_r);
                } else if do_bake {
                    self.bake_active_clip(rig_r, clip_r);
                }

                if picked_style.is_some() || picked_dir.is_some() {
                    self.push_anim_undo(clip_r);
                    let t = near_kf_time.unwrap_or_else(|| {
                        snap_time_to_fps(self.ui.anim.time, self.ui.anim.fps, self.ui.anim.snap_frames)
                    });
                    self.set_keyframe_easing(clip_r, t, picked_style, picked_dir);
                    self.apply_live_pose(rig_r, clip_r);
                }

                if self.ui.anim.cam_vfx_drawer_open {
                    self.cam_and_vfx_drawer_ui(ui);
                }

                if self.ui.anim.timeline_collapsed {
                    return;
                }

                let avail_w = ui.available_width().max(220.0);
                let avail_h = ui.available_height().max(90.0);

                if is_narrow && self.ui.anim.pose_drawer_open {
                    egui::Frame::new()
                        .fill(MAT_TRACK_ODD)
                        .stroke(Stroke::new(1.0, MAT_BORDER))
                        .corner_radius(12.0)
                        .inner_margin(egui::Margin::same(6))
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("ruanim_mobile_pose_scroll")
                                .scroll_source(anim_scroll_source())
                                .min_scrolled_height(0.0)
                                .max_height((avail_h - 14.0).max(40.0))
                                .show(ui, |ui| {
                                    self.pose_inspector_ui(ui, rig_r, clip_r, &joints, &kfs);
                                });
                        });
                    return;
                }

                let show_side_pose = !is_narrow && self.ui.anim.pose_drawer_open;
                let pose_w = if show_side_pose {
                    (avail_w * 0.32).clamp(195.0, 245.0)
                } else {
                    0.0
                };
                let main_w = (avail_w - if show_side_pose { pose_w + 6.0 } else { 0.0 }).max(200.0);

                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(
                        Vec2::new(main_w, avail_h),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| match self.ui.anim.mode {
                            AnimViewMode::Clip => {
                                self.eclipse_dope_sheet_ui(
                                    ui, rig_r, clip_r, &joints, &kfs, duration, is_mobile,
                                );
                            }
                            AnimViewMode::Graph => {
                                self.graph_editor_right_ui(ui, rig_r, clip_r, &joints, &kfs, duration);
                            }
                        },
                    );

                    if show_side_pose {
                        ui.add_space(6.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(pose_w, avail_h),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                egui::Frame::new()
                                    .fill(MAT_TRACK_ODD)
                                    .stroke(Stroke::new(1.0, MAT_BORDER))
                                    .corner_radius(12.0)
                                    .inner_margin(egui::Margin::same(6))
                                    .show(ui, |ui| {
                                        egui::ScrollArea::vertical()
                                            .id_salt("ruanim_side_pose_scroll")
                                            .scroll_source(anim_scroll_source())
                                            .min_scrolled_height(0.0)
                                            .max_height((avail_h - 14.0).max(40.0))
                                            .show(ui, |ui| {
                                                self.pose_inspector_ui(ui, rig_r, clip_r, &joints, &kfs);
                                            });
                                    });
                            },
                        );
                    }
                });
            });
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn eclipse_dope_sheet_ui(
        &mut self,
        ui: &mut egui::Ui,
        rig_r: Ref,
        clip_r: Ref,
        joints: &[RigJointInfo],
        kfs: &[KeyframeData],
        duration: f32,
        is_mobile: bool,
    ) {
        let total_w = ui.available_width().max(200.0);
        let inner_w = (total_w - 6.0).max(194.0);
        let tree_w = compute_tree_col_width(inner_w, self.ui.anim.tree_col_width, is_mobile);
        let lane_view_w = (inner_w - tree_w).max(96.0);
        let zoom = self.ui.anim.timeline_zoom.clamp(1.0, 16.0);
        let pad_x = 14.0;
        let visible_track_w = (lane_view_w - pad_x * 2.0).max(72.0);
        let full_track_w = visible_track_w * zoom;
        let max_pan_px = (full_track_w - visible_track_w).max(0.0);
        self.ui.anim.timeline_pan = self.ui.anim.timeline_pan.clamp(0.0, 1.0);

        let ruler_h = if is_mobile { 26.0 } else { 22.0 };
        let summary_h = if is_mobile { 34.0 } else { 26.0 };
        let row_h = if is_mobile { 36.0 } else { 26.0 };
        let scrollbar_h = if is_mobile { 24.0 } else { 18.0 };
        let hit_radius = if is_mobile { 16.0 } else { 10.5 };
        let dragging_kf_ref = self.ui.anim.dragging_kf.map(|(r, _, _)| r);

        let rig_name = self
            .game
            .doc
            .dom
            .get_by_ref(rig_r)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| "Rig".into());

        let mut scrub_to: Option<f32> = None;
        let mut select_kf_time: Option<f32> = None;
        let mut start_drag_kf: Option<(Ref, f32)> = None;
        let mut quick_key_joint: Option<String> = None;
        let mut reset_pose_joint: Option<String> = None;
        let mut mirror_joint_action: Option<String> = None;
        let mut copy_joint_action: Option<String> = None;
        let mut paste_joint_action: Option<String> = None;
        let mut toggle_pin_ik: Option<String> = None;
        let mut select_joint_row: Option<(String, Ref)> = None;
        let mut toggle_collapse: Option<String> = None;
        let mut toggle_lock: Option<String> = None;
        let mut toggle_mute: Option<String> = None;
        let mut insert_summary_key = false;

        let pan_px = self.ui.anim.timeline_pan * max_pan_px;
        let time_to_x = |origin_x: f32, t: f32| -> f32 {
            origin_x + pad_x + (t / duration).clamp(0.0, 1.0) * full_track_w - pan_px
        };
        let x_to_time = |origin_x: f32, x: f32| -> f32 {
            let rel = (x - (origin_x + pad_x) + pan_px) / full_track_w.max(1.0);
            (rel.clamp(0.0, 1.0)) * duration
        };

        let min_tick_px = if is_mobile { 54.0 } else { 44.0 };
        let fps = self.ui.anim.fps.max(1);
        let ruler_in_frames = self.ui.anim.ruler_in_frames;
        let step_t: f32 = if ruler_in_frames {
            let frame_steps: [u32; 9] = [1, 2, 5, 10, 15, 30, 60, 120, 300];
            let mut chosen = 300.0 / fps as f32;
            for fs in frame_steps {
                let dt = fs as f32 / fps as f32;
                if (dt / duration) * full_track_w >= min_tick_px {
                    chosen = dt;
                    break;
                }
            }
            chosen
        } else {
            let sec_steps: [f32; 11] = [0.05, 0.1, 0.2, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0];
            let mut chosen = 30.0;
            for ss in sec_steps {
                if (ss / duration) * full_track_w >= min_tick_px {
                    chosen = ss;
                    break;
                }
            }
            chosen
        };

        egui::Frame::new()
            .fill(MAT_TRACK_ODD)
            .stroke(Stroke::new(1.0, MAT_BORDER))
            .corner_radius(12.0)
            .inner_margin(egui::Margin::same(2))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(0.0, 0.0);

                let frame_origin = ui.cursor().min;
                let frame_avail_h = ui.available_height().max(80.0);
                let lane_col_rect = Rect::from_min_size(
                    Pos2::new(frame_origin.x + tree_w, frame_origin.y + ruler_h),
                    Vec2::new(lane_view_w, (frame_avail_h - ruler_h - scrollbar_h).max(40.0)),
                );
                if max_pan_px > 0.5 && self.ui.anim.dragging_kf.is_none() {
                    if ui.rect_contains_pointer(lane_col_rect) {
                        let (sd, shift) = ui.input(|i| (i.smooth_scroll_delta, i.modifiers.shift));
                        if shift && sd.y.abs() > 0.05 {
                            self.ui.anim.timeline_pan =
                                apply_timeline_pan_delta(self.ui.anim.timeline_pan, sd.y, max_pan_px);
                            ui.input_mut(|i| {
                                i.smooth_scroll_delta.y = 0.0;
                            });
                            ui.ctx().request_repaint();
                        } else if sd.x.abs() > 0.05 && sd.x.abs() >= sd.y.abs() * 0.85 {
                            self.ui.anim.timeline_pan =
                                apply_timeline_pan_delta(self.ui.anim.timeline_pan, sd.x, max_pan_px);
                            ui.input_mut(|i| {
                                i.smooth_scroll_delta.x = 0.0;
                                if sd.x.abs() > sd.y.abs() * 1.5 {
                                    i.smooth_scroll_delta.y = 0.0;
                                }
                            });
                            ui.ctx().request_repaint();
                        }
                    }
                }

                ui.horizontal(|ui| {
                    let (h_rect, _) = ui.allocate_exact_size(Vec2::new(tree_w, ruler_h), Sense::hover());
                    let hp = ui.painter_at(h_rect);
                    hp.rect_filled(h_rect, 0.0, MAT_HEADER);
                    hp.line_segment(
                        [Pos2::new(h_rect.min.x, h_rect.max.y), Pos2::new(h_rect.max.x, h_rect.max.y)],
                        Stroke::new(1.0, MAT_BORDER),
                    );
                    hp.line_segment(
                        [Pos2::new(h_rect.max.x, h_rect.min.y), Pos2::new(h_rect.max.x, h_rect.max.y)],
                        Stroke::new(1.0, MAT_BORDER),
                    );
                    hp.text(
                        Pos2::new(h_rect.min.x + 8.0, h_rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        format!("Joints ({})", joints.len()),
                        FontId::proportional(11.5),
                        MAT_TEXT_MUTED,
                    );

                    let split_rect = Rect::from_min_max(
                        Pos2::new(h_rect.max.x - 6.0, h_rect.min.y),
                        Pos2::new(h_rect.max.x + 4.0, h_rect.max.y),
                    );
                    let split_resp = ui.interact(
                        split_rect,
                        ui.id().with("ruanim_tree_col_splitter"),
                        Sense::click_and_drag(),
                    );
                    self.game.touch.zones.direct_drag.push(split_rect);
                    if split_resp.hovered() || split_resp.dragged() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                        hp.line_segment(
                            [Pos2::new(h_rect.max.x - 0.5, h_rect.min.y), Pos2::new(h_rect.max.x - 0.5, h_rect.max.y)],
                            Stroke::new(2.0, MAT_LAVENDER),
                        );
                    }
                    if split_resp.double_clicked() {
                        self.ui.anim.tree_col_width = None;
                    } else if split_resp.dragged() {
                        let new_w = tree_w + split_resp.drag_delta().x;
                        self.ui.anim.tree_col_width =
                            Some(compute_tree_col_width(inner_w, Some(new_w), is_mobile));
                    }

                    let (r_rect, r_resp) =
                        ui.allocate_exact_size(Vec2::new(lane_view_w, ruler_h), Sense::click_and_drag());
                    self.game.touch.zones.direct_drag.push(r_rect);
                    let rp = ui.painter_at(r_rect);
                    rp.rect_filled(r_rect, 0.0, MAT_HEADER);
                    rp.line_segment(
                        [Pos2::new(r_rect.min.x, r_rect.max.y), Pos2::new(r_rect.max.x, r_rect.max.y)],
                        Stroke::new(1.0, MAT_BORDER),
                    );

                    self.ui.anim.draw_scratch.grid_t.clear();
                    self.ui.anim.draw_scratch.grid_x.clear();
                    let eff_step_t = match self.ui.anim.grid_density {
                        0 => step_t * 2.0,
                        2 => (step_t * 0.5).max(1.0 / (fps as f32).max(1.0)),
                        _ => step_t,
                    };
                    let mut t_cur = 0.0_f32;
                    let mut guard = 0usize;
                    while t_cur <= duration + 1e-4 && guard < 512 {
                        guard += 1;
                        let x = time_to_x(r_rect.min.x, t_cur.min(duration));
                        if x >= r_rect.min.x - 24.0 && x <= r_rect.max.x + 24.0 {
                            self.ui.anim.draw_scratch.grid_t.push(t_cur.min(duration));
                            self.ui.anim.draw_scratch.grid_x.push(x);
                            rp.line_segment(
                                [Pos2::new(x, r_rect.max.y - 6.0), Pos2::new(x, r_rect.max.y)],
                                Stroke::new(1.0, MAT_BORDER),
                            );
                            let lbl = self
                                .ui
                                .anim
                                .draw_scratch
                                .format_tick_label(t_cur.min(duration), fps, ruler_in_frames);
                            rp.text(
                                Pos2::new(x, r_rect.min.y + 4.0),
                                egui::Align2::CENTER_TOP,
                                lbl,
                                FontId::proportional(9.5),
                                MAT_TEXT_DIM,
                            );
                        }
                        t_cur += eff_step_t;
                    }

                    let px = time_to_x(r_rect.min.x, self.ui.anim.time);
                    if px >= r_rect.min.x && px <= r_rect.max.x {
                        let mut cap_mesh = egui::Mesh::default();
                        cap_mesh.colored_vertex(Pos2::new(px - 6.0, r_rect.min.y + 3.0), MAT_LAVENDER);
                        cap_mesh.colored_vertex(Pos2::new(px + 6.0, r_rect.min.y + 3.0), MAT_LAVENDER);
                        cap_mesh.colored_vertex(Pos2::new(px, r_rect.max.y - 2.0), MAT_LAVENDER);
                        cap_mesh.add_triangle(0, 1, 2);
                        rp.add(egui::Shape::mesh(cap_mesh));
                    }

                    if r_resp.clicked() || r_resp.dragged() {
                        if let Some(pos) = r_resp.interact_pointer_pos() {
                            let raw_t = x_to_time(r_rect.min.x, pos.x);
                            scrub_to = Some(snap_time_to_fps(
                                raw_t,
                                self.ui.anim.fps,
                                self.ui.anim.snap_frames,
                            ));
                        }
                    }
                });

                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(
                        Vec2::new(tree_w, summary_h),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            let bg = ui.max_rect();
                            let mp = ui.painter();
                            mp.rect_filled(bg, 0.0, MAT_SELECTED);
                            mp.line_segment(
                                [Pos2::new(bg.min.x, bg.max.y), Pos2::new(bg.max.x, bg.max.y)],
                                Stroke::new(1.0, MAT_BORDER),
                            );
                            mp.line_segment(
                                [Pos2::new(bg.max.x, bg.min.y), Pos2::new(bg.max.x, bg.max.y)],
                                Stroke::new(1.0, MAT_BORDER),
                            );
                            ui.add_space(6.0);
                            let sum_lbl = format!("Summary ({rig_name})");
                            let max_w = (tree_w - 38.0).max(40.0);
                            ui.add_sized(
                                Vec2::new(max_w, summary_h - 4.0),
                                egui::Label::new(
                                    RichText::new(sum_lbl)
                                        .strong()
                                        .size(11.0)
                                        .color(MAT_TEXT),
                                )
                                .truncate(),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_space(4.0);
                                if mat_icon_pill(
                                    ui,
                                    "plus",
                                    "Add keyframe at playhead",
                                    false,
                                    MAT_LAVENDER,
                                    true,
                                    Vec2::splat((summary_h - 6.0).clamp(20.0, 28.0)),
                                )
                                .clicked()
                                {
                                    insert_summary_key = true;
                                }
                            });
                        },
                    );

                    let (m_rect, m_resp) =
                        ui.allocate_exact_size(Vec2::new(lane_view_w, summary_h), Sense::click_and_drag());
                    let lp = ui.painter_at(m_rect);
                    lp.rect_filled(m_rect, 0.0, MAT_HEADER);
                    lp.line_segment(
                        [Pos2::new(m_rect.min.x, m_rect.max.y), Pos2::new(m_rect.max.x, m_rect.max.y)],
                        Stroke::new(1.0, MAT_BORDER),
                    );

                    if self.ui.anim.show_grid {
                        for &gx in &self.ui.anim.draw_scratch.grid_x {
                            if gx >= m_rect.min.x && gx <= m_rect.max.x {
                                lp.line_segment(
                                    [Pos2::new(gx, m_rect.min.y), Pos2::new(gx, m_rect.max.y)],
                                    Stroke::new(0.75, MAT_BORDER_SUBTLE),
                                );
                            }
                        }
                    }

                    let cy = m_rect.center().y;
                    let mut sum_mesh = egui::Mesh::default();
                    for kf in kfs {
                        let kt = match self.ui.anim.dragging_kf {
                            Some((dr, _, cur_t)) if dr == kf.kf_ref => cur_t,
                            _ => kf.time,
                        };
                        let x = time_to_x(m_rect.min.x, kt);
                        if x < m_rect.min.x - 10.0 || x > m_rect.max.x + 10.0 {
                            continue;
                        }
                        let is_sel = dragging_kf_ref == Some(kf.kf_ref)
                            || self
                                .ui
                                .anim
                                .selected_kf_time
                                .is_some_and(|st| (kt - st).abs() < 0.012);
                        let r = if is_sel { 6.2 } else { 5.0 };
                        let fill = if is_sel { MAT_KEY_SEL } else { MAT_KEY_SUM };
                        TimelineDrawScratch::push_diamond(
                            &mut sum_mesh,
                            x,
                            cy,
                            r,
                            if is_sel { 1.6 } else { 1.0 },
                            fill,
                            MAT_CARD,
                        );
                    }
                    if !sum_mesh.vertices.is_empty() {
                        lp.add(egui::Shape::mesh(sum_mesh));
                    }

                    let px = time_to_x(m_rect.min.x, self.ui.anim.time);
                    if px >= m_rect.min.x && px <= m_rect.max.x {
                        lp.line_segment(
                            [Pos2::new(px, m_rect.min.y), Pos2::new(px, m_rect.max.y)],
                            Stroke::new(1.75, MAT_LAVENDER),
                        );
                    }

                    if m_resp.drag_started() {
                        if let Some(pos) = m_resp.interact_pointer_pos() {
                            let hit = kfs
                                .iter()
                                .filter(|kf| kf.kf_ref.is_some())
                                .min_by(|a, b| {
                                    let da = (time_to_x(m_rect.min.x, a.time) - pos.x).abs();
                                    let db = (time_to_x(m_rect.min.x, b.time) - pos.x).abs();
                                    da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
                                })
                                .filter(|kf| (time_to_x(m_rect.min.x, kf.time) - pos.x).abs() <= hit_radius);
                            if let Some(kf) = hit {
                                start_drag_kf = Some((kf.kf_ref, kf.time));
                                select_kf_time = Some(kf.time);
                                scrub_to = Some(kf.time);
                            } else {
                                scrub_to = Some(snap_time_to_fps(
                                    x_to_time(m_rect.min.x, pos.x),
                                    self.ui.anim.fps,
                                    self.ui.anim.snap_frames,
                                ));
                            }
                        }
                    } else if m_resp.dragged() {
                        if let Some(pos) = m_resp.interact_pointer_pos() {
                            let raw_t = x_to_time(m_rect.min.x, pos.x);
                            let new_t = snap_time_to_fps(raw_t, self.ui.anim.fps, self.ui.anim.snap_frames);
                            if let Some((kr, orig_t, _)) = self.ui.anim.dragging_kf {
                                self.ui.anim.dragging_kf = Some((kr, orig_t, new_t));
                                self.game.doc.set_prop_live(kr, ustr("Time"), Variant::Float32(new_t));
                                select_kf_time = Some(new_t);
                            }
                            scrub_to = Some(new_t);
                        }
                    } else if m_resp.clicked() {
                        if let Some(pos) = m_resp.interact_pointer_pos() {
                            let hit = kfs
                                .iter()
                                .min_by(|a, b| {
                                    let da = (time_to_x(m_rect.min.x, a.time) - pos.x).abs();
                                    let db = (time_to_x(m_rect.min.x, b.time) - pos.x).abs();
                                    da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
                                })
                                .filter(|kf| (time_to_x(m_rect.min.x, kf.time) - pos.x).abs() <= hit_radius);
                            if let Some(kf) = hit {
                                select_kf_time = Some(kf.time);
                                scrub_to = Some(kf.time);
                            } else {
                                scrub_to = Some(x_to_time(m_rect.min.x, pos.x));
                                self.ui.anim.selected_kf_time = None;
                            }
                        }
                    }
                });

                let tree_rows = self.anim_cached_tree(rig_r, joints);
                let scroll_h = (ui.available_height() - scrollbar_h - 2.0).max(52.0);

                if tree_rows.is_empty() {
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("No Motor6D / AnimationConstraint / Bone joints found on this rig.")
                            .color(MAT_TEXT_DIM),
                    );
                } else {
                    egui::ScrollArea::vertical()
                        .id_salt("ruanim_dope_tracks_scroll")
                        .scroll_source(anim_scroll_source())
                        .min_scrolled_height(0.0)
                        .max_height(scroll_h)
                        .auto_shrink([false, false])
                        .show_rows(ui, row_h, tree_rows.len(), |ui, row_range| {
                            ui.spacing_mut().item_spacing = Vec2::new(0.0, 0.0);
                            let mut diamond_mesh = egui::Mesh::default();
                            let mut grid_rect: Option<Rect> = None;
                            let first_row = row_range.start;

                            for visual_idx in row_range.clone() {
                                let row = &tree_rows[visual_idx];
                                let j = &joints[row.joint_idx];
                                let is_sel_joint =
                                    self.ui.anim.selected_joint.as_deref() == Some(j.part1_name.as_str());
                                let is_locked = self.ui.anim.locked_joints.contains(&j.part1_name);
                                let is_muted = self.ui.anim.muted_joints.contains(&j.part1_name);
                                let is_collapsed = self.ui.anim.collapsed_joints.contains(&j.part1_name);
                                let is_pinned_ik = self.ui.anim.pinned_ik_joints.contains(&j.part1_name);

                                let row_bg = if is_sel_joint {
                                    MAT_SELECTED
                                } else if visual_idx % 2 == 0 {
                                    MAT_TRACK_EVEN
                                } else {
                                    MAT_TRACK_ODD
                                };

                                ui.horizontal(|ui| {
                                    ui.allocate_ui_with_layout(
                                        Vec2::new(tree_w, row_h),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            let cell_rect = ui.max_rect();
                                            let cp = ui.painter();
                                            cp.rect_filled(cell_rect, 0.0, row_bg);
                                            cp.line_segment(
                                                [
                                                    Pos2::new(cell_rect.min.x, cell_rect.max.y),
                                                    Pos2::new(cell_rect.max.x, cell_rect.max.y),
                                                ],
                                                Stroke::new(0.5, MAT_BORDER_SUBTLE),
                                            );
                                            cp.line_segment(
                                                [
                                                    Pos2::new(cell_rect.max.x, cell_rect.min.y),
                                                    Pos2::new(cell_rect.max.x, cell_rect.max.y),
                                                ],
                                                Stroke::new(1.0, MAT_BORDER),
                                            );

                                            let indent = (row.depth as f32 * 8.0).min(24.0);
                                            ui.add_space(4.0 + indent);

                                            if row.has_children {
                                                let chev = if is_collapsed {
                                                    "chevron-right"
                                                } else {
                                                    "chevron-down"
                                                };
                                                if inline_icon_btn(
                                                    ui,
                                                    chev,
                                                    "Expand / collapse child joints",
                                                    MAT_TEXT_DIM,
                                                    Vec2::new(16.0, row_h - 4.0),
                                                )
                                                .clicked()
                                                {
                                                    toggle_collapse = Some(j.part1_name.clone());
                                                }
                                            } else {
                                                ui.add_space(10.0);
                                            }

                                            let name_col = if is_muted {
                                                MAT_TEXT_DIM
                                            } else if is_locked {
                                                MAT_EVENT_AMBER
                                            } else if is_pinned_ik {
                                                MAT_PEACH
                                            } else if is_sel_joint {
                                                MAT_LAVENDER
                                            } else {
                                                MAT_TEXT
                                            };
                                            let menu_w = if is_mobile { 28.0 } else { 22.0 };
                                            let max_lbl_w = (tree_w - indent - menu_w - 22.0).max(34.0);
                                            let mut lbl_rt = RichText::new(&j.part1_name)
                                                .size(if is_mobile { 12.0 } else { 11.0 })
                                                .color(name_col);
                                            if is_muted {
                                                lbl_rt = lbl_rt.strikethrough();
                                            }
                                            if ui
                                                .add_sized(
                                                    Vec2::new(max_lbl_w, row_h - 4.0),
                                                    egui::Button::new(lbl_rt).frame(false).truncate(),
                                                )
                                                .on_hover_text(format!(
                                                    "{} ({} -> {})",
                                                    j.motor_name, j.part0_name, j.part1_name
                                                ))
                                                .clicked()
                                            {
                                                select_joint_row = Some((j.part1_name.clone(), j.part1));
                                            }

                                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                ui.add_space(3.0);
                                                let jmenu = inline_icon_btn(
                                                    ui,
                                                    "dots",
                                                    "Joint actions",
                                                    if is_sel_joint { MAT_LAVENDER } else { MAT_TEXT_MUTED },
                                                    Vec2::new(menu_w, row_h - 6.0),
                                                );
                                                egui::Popup::menu(&jmenu).show(|ui| {
                                                    ui.set_min_width(185.0);
                                                    if mat_menu_row(ui, "keyframe-filled", "Add Key", None) {
                                                        quick_key_joint = Some(j.part1_name.clone());
                                                        ui.close();
                                                    }
                                                    if mat_menu_row(ui, "restore", "Reset Pose", None) {
                                                        reset_pose_joint = Some(j.part1_name.clone());
                                                        ui.close();
                                                    }
                                                    if mat_menu_row(ui, "flip-horizontal", "Mirror L/R", None) {
                                                        mirror_joint_action = Some(j.part1_name.clone());
                                                        ui.close();
                                                    }
                                                    if mat_menu_row(ui, "copy", "Copy Pose", None) {
                                                        copy_joint_action = Some(j.part1_name.clone());
                                                        ui.close();
                                                    }
                                                    if mat_menu_row(ui, "clipboard", "Paste Pose", None) {
                                                        paste_joint_action = Some(j.part1_name.clone());
                                                        ui.close();
                                                    }
                                                    ui.separator();
                                                    if mat_menu_row(ui, "lock", "Lock Joint", Some(is_locked)) {
                                                        toggle_lock = Some(j.part1_name.clone());
                                                        ui.close();
                                                    }
                                                    if mat_menu_row(ui, "eye-off", "Mute Joint", Some(is_muted)) {
                                                        toggle_mute = Some(j.part1_name.clone());
                                                        ui.close();
                                                    }
                                                    if mat_menu_row(ui, "pin", "Pin IK", Some(is_pinned_ik)) {
                                                        toggle_pin_ik = Some(j.part1_name.clone());
                                                        ui.close();
                                                    }
                                                });
                                            });
                                        },
                                    );

                                    let (lane_rect, _) = ui.allocate_exact_size(
                                        Vec2::new(lane_view_w, row_h),
                                        Sense::hover(),
                                    );
                                    grid_rect = Some(match grid_rect {
                                        Some(g) => g.union(lane_rect),
                                        None => lane_rect,
                                    });
                                    let lp = ui.painter_at(lane_rect);
                                    lp.rect_filled(lane_rect, 0.0, row_bg);
                                    lp.line_segment(
                                        [
                                            Pos2::new(lane_rect.min.x, lane_rect.max.y),
                                            Pos2::new(lane_rect.max.x, lane_rect.max.y),
                                        ],
                                        Stroke::new(0.5, MAT_BORDER_SUBTLE),
                                    );

                                    if self.ui.anim.show_grid {
                                        for &gx in &self.ui.anim.draw_scratch.grid_x {
                                            if gx >= lane_rect.min.x && gx <= lane_rect.max.x {
                                                lp.line_segment(
                                                    [Pos2::new(gx, lane_rect.min.y), Pos2::new(gx, lane_rect.max.y)],
                                                    Stroke::new(0.75, MAT_BORDER_SUBTLE),
                                                );
                                            }
                                        }
                                    }

                                    let cy = lane_rect.center().y;
                                    for kf in kfs {
                                        let Some(pose) = kf.lookup_joint(j) else {
                                            continue;
                                        };
                                        if pose.weight <= 0.0 {
                                            continue;
                                        }
                                        let kt = match self.ui.anim.dragging_kf {
                                            Some((dr, _, cur_t)) if dr == kf.kf_ref => cur_t,
                                            _ => kf.time,
                                        };
                                        let x = time_to_x(lane_rect.min.x, kt);
                                        if x < lane_rect.min.x - 10.0 || x > lane_rect.max.x + 10.0 {
                                            continue;
                                        }
                                        let is_sel = dragging_kf_ref == Some(kf.kf_ref)
                                            || (is_sel_joint
                                                && self
                                                    .ui
                                                    .anim
                                                    .selected_kf_time
                                                    .is_some_and(|st| (kt - st).abs() < 0.012));
                                        let fill = if is_muted {
                                            MAT_TEXT_DIM
                                        } else if is_sel {
                                            MAT_KEY_SEL
                                        } else {
                                            MAT_KEY_NORM
                                        };
                                        let r = if is_sel { 6.0 } else { 4.8 };
                                        TimelineDrawScratch::push_diamond(
                                            &mut diamond_mesh,
                                            x,
                                            cy,
                                            r,
                                            if is_sel { 1.5 } else { 1.0 },
                                            fill,
                                            MAT_CARD,
                                        );
                                    }
                                });
                            }

                            if let Some(gr) = grid_rect {
                                let gp = ui.painter_at(gr);
                                if !diamond_mesh.vertices.is_empty() {
                                    gp.add(egui::Shape::mesh(diamond_mesh));
                                }
                                let px = time_to_x(gr.min.x, self.ui.anim.time);
                                if px >= gr.min.x && px <= gr.max.x {
                                    gp.line_segment(
                                        [Pos2::new(px, gr.min.y), Pos2::new(px, gr.max.y)],
                                        Stroke::new(1.75, MAT_LAVENDER),
                                    );
                                }

                                let grid_resp = ui.interact(
                                    gr,
                                    ui.id().with("ruanim_single_grid_hit"),
                                    Sense::click(),
                                );

                                let (prim_pressed, prim_down, pointer_pos) = ui.input(|i| {
                                    (
                                        i.pointer.primary_pressed(),
                                        i.pointer.primary_down(),
                                        i.pointer.interact_pos(),
                                    )
                                });

                                if prim_pressed {
                                    if let Some(pos) = pointer_pos.filter(|p| gr.contains(*p)) {
                                        let rel_row = ((pos.y - gr.min.y) / row_h).floor().max(0.0) as usize;
                                        let v_idx = first_row + rel_row;
                                        if let Some(row) = tree_rows.get(v_idx) {
                                            let j = &joints[row.joint_idx];
                                            let is_locked = self.ui.anim.locked_joints.contains(&j.part1_name);
                                            let hit_kf = kfs
                                                .iter()
                                                .filter(|kf| {
                                                    kf.kf_ref.is_some()
                                                        && kf.lookup_joint(j).is_some_and(|p| p.weight > 0.0)
                                                })
                                                .min_by(|a, b| {
                                                    let da = (time_to_x(gr.min.x, a.time) - pos.x).abs();
                                                    let db = (time_to_x(gr.min.x, b.time) - pos.x).abs();
                                                    da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
                                                })
                                                .filter(|kf| (time_to_x(gr.min.x, kf.time) - pos.x).abs() <= hit_radius);
                                            if let Some(kf) = hit_kf {
                                                select_joint_row = Some((j.part1_name.clone(), j.part1));
                                                select_kf_time = Some(kf.time);
                                                scrub_to = Some(kf.time);
                                                if !is_locked {
                                                    start_drag_kf = Some((kf.kf_ref, kf.time));
                                                }
                                            }
                                        }
                                    }
                                }

                                if prim_down && self.ui.anim.dragging_kf.is_some() {
                                    if let Some(pos) = pointer_pos {
                                        let raw_t = x_to_time(gr.min.x, pos.x);
                                        let new_t = snap_time_to_fps(
                                            raw_t,
                                            self.ui.anim.fps,
                                            self.ui.anim.snap_frames,
                                        );
                                        if let Some((kr, orig_t, _)) = self.ui.anim.dragging_kf {
                                            self.ui.anim.dragging_kf = Some((kr, orig_t, new_t));
                                            self.game.doc.set_prop_live(
                                                kr,
                                                ustr("Time"),
                                                Variant::Float32(new_t),
                                            );
                                            scrub_to = Some(new_t);
                                            select_kf_time = Some(new_t);
                                        }
                                    }
                                }

                                if grid_resp.clicked() {
                                    if let Some(pos) = grid_resp.interact_pointer_pos() {
                                        let rel_row = ((pos.y - gr.min.y) / row_h).floor().max(0.0) as usize;
                                        let v_idx = first_row + rel_row;
                                        if let Some(row) = tree_rows.get(v_idx) {
                                            let j = &joints[row.joint_idx];
                                            select_joint_row = Some((j.part1_name.clone(), j.part1));
                                            let hit_kf = kfs
                                                .iter()
                                                .filter(|kf| kf.lookup_joint(j).is_some_and(|p| p.weight > 0.0))
                                                .min_by(|a, b| {
                                                    let da = (time_to_x(gr.min.x, a.time) - pos.x).abs();
                                                    let db = (time_to_x(gr.min.x, b.time) - pos.x).abs();
                                                    da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
                                                })
                                                .filter(|kf| (time_to_x(gr.min.x, kf.time) - pos.x).abs() <= hit_radius);
                                            if let Some(kf) = hit_kf {
                                                select_kf_time = Some(kf.time);
                                                scrub_to = Some(kf.time);
                                            } else {
                                                scrub_to = Some(x_to_time(gr.min.x, pos.x));
                                                self.ui.anim.selected_kf_time = None;
                                            }
                                        }
                                    }
                                }
                            }
                        });
                }

                ui.horizontal(|ui| {
                    let (left_foot, _) = ui.allocate_exact_size(Vec2::new(tree_w, scrollbar_h), Sense::hover());
                    let lfp = ui.painter_at(left_foot);
                    lfp.rect_filled(left_foot, 0.0, MAT_HEADER);
                    lfp.line_segment(
                        [Pos2::new(left_foot.max.x, left_foot.min.y), Pos2::new(left_foot.max.x, left_foot.max.y)],
                        Stroke::new(1.0, MAT_BORDER),
                    );
                    lfp.text(
                        Pos2::new(left_foot.min.x + 8.0, left_foot.center().y),
                        egui::Align2::LEFT_CENTER,
                        format!("{:.1}x", self.ui.anim.timeline_zoom),
                        FontId::proportional(10.0),
                        MAT_TEXT_DIM,
                    );

                    let (bar_rect, bar_resp) =
                        ui.allocate_exact_size(Vec2::new(lane_view_w, scrollbar_h), Sense::click_and_drag());
                    self.game.touch.zones.direct_drag.push(bar_rect);
                    let bp = ui.painter_at(bar_rect);
                    bp.rect_filled(bar_rect, 0.0, MAT_HEADER);
                    let track_rect = bar_rect.shrink2(Vec2::new(8.0, 3.5));
                    bp.rect_filled(track_rect, 6.0, MAT_CARD);
                    bp.rect_stroke(track_rect, 6.0, Stroke::new(1.0, MAT_BORDER), egui::StrokeKind::Inside);

                    let vis_frac = (1.0 / self.ui.anim.timeline_zoom.clamp(1.0, 16.0)).clamp(0.06, 1.0);
                    let win_start = self.ui.anim.timeline_pan.clamp(0.0, 1.0) * (1.0 - vis_frac);
                    let win_end = (win_start + vis_frac).min(1.0);
                    let tw = track_rect.width().max(1.0);
                    let thumb_x0 = track_rect.min.x + win_start * tw;
                    let thumb_x1 = (track_rect.min.x + win_end * tw).max(thumb_x0 + 22.0);
                    let thumb_rect = Rect::from_min_max(
                        Pos2::new(thumb_x0, track_rect.min.y + 1.0),
                        Pos2::new(thumb_x1.min(track_rect.max.x), track_rect.max.y - 1.0),
                    );
                    bp.rect_filled(thumb_rect, 5.0, MAT_SELECTED);
                    bp.rect_stroke(thumb_rect, 5.0, Stroke::new(1.0, MAT_LAVENDER), egui::StrokeKind::Inside);

                    let grip_h = (thumb_rect.height() * 0.55).max(5.0);
                    let gcy = thumb_rect.center().y;
                    bp.line_segment(
                        [
                            Pos2::new(thumb_rect.min.x + 6.0, gcy - grip_h * 0.5),
                            Pos2::new(thumb_rect.min.x + 6.0, gcy + grip_h * 0.5),
                        ],
                        Stroke::new(2.0, MAT_LAVENDER),
                    );
                    bp.line_segment(
                        [
                            Pos2::new(thumb_rect.max.x - 6.0, gcy - grip_h * 0.5),
                            Pos2::new(thumb_rect.max.x - 6.0, gcy + grip_h * 0.5),
                        ],
                        Stroke::new(2.0, MAT_LAVENDER),
                    );

                    if bar_resp.double_clicked() {
                        self.ui.anim.timeline_zoom = 1.0;
                        self.ui.anim.timeline_pan = 0.0;
                        self.ui.anim.pan_bar_drag = None;
                    } else if bar_resp.drag_started() {
                        if let Some(pos) = bar_resp.interact_pointer_pos() {
                            let handle_zone = 12.0;
                            let mode = if (pos.x - thumb_rect.min.x).abs() <= handle_zone {
                                1u8
                            } else if (pos.x - thumb_rect.max.x).abs() <= handle_zone {
                                2u8
                            } else {
                                0u8
                            };
                            self.ui.anim.pan_bar_drag = Some((mode, pos.x, win_start, win_end));
                        }
                    } else if bar_resp.dragged() {
                        if let (Some(pos), Some((mode, start_x, orig_s, orig_e))) =
                            (bar_resp.interact_pointer_pos(), self.ui.anim.pan_bar_drag)
                        {
                            let df = (pos.x - start_x) / tw;
                            let min_span = 1.0 / 16.0;
                            let (ns, ne) = match mode {
                                1 => {
                                    let s = (orig_s + df).clamp(0.0, orig_e - min_span);
                                    (s, orig_e)
                                }
                                2 => {
                                    let e = (orig_e + df).clamp(orig_s + min_span, 1.0);
                                    (orig_s, e)
                                }
                                _ => {
                                    let span = (orig_e - orig_s).clamp(min_span, 1.0);
                                    let s = (orig_s + df).clamp(0.0, 1.0 - span);
                                    (s, s + span)
                                }
                            };
                            let span = (ne - ns).clamp(min_span, 1.0);
                            self.ui.anim.timeline_zoom = (1.0 / span).clamp(1.0, 16.0);
                            self.ui.anim.timeline_pan = if span < 0.999 {
                                (ns / (1.0 - span)).clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                        }
                    } else if bar_resp.drag_stopped() {
                        self.ui.anim.pan_bar_drag = None;
                    }
                });
            });

        if insert_summary_key {
            self.push_anim_undo(clip_r);
            let t = snap_time_to_fps(self.ui.anim.time, self.ui.anim.fps, self.ui.anim.snap_frames);
            self.ensure_keyframe_at(clip_r, t);
            self.ui.anim.selected_kf_time = Some(t);
        }
        if let Some(name) = toggle_collapse {
            if !self.ui.anim.collapsed_joints.remove(&name) {
                self.ui.anim.collapsed_joints.insert(name);
            }
        }
        if let Some(name) = toggle_lock {
            if !self.ui.anim.locked_joints.remove(&name) {
                self.ui.anim.locked_joints.insert(name);
            }
        }
        if let Some(name) = toggle_mute {
            if !self.ui.anim.muted_joints.remove(&name) {
                self.ui.anim.muted_joints.insert(name);
            }
            self.apply_live_pose(rig_r, clip_r);
        }
        if let Some(name) = toggle_pin_ik {
            if !self.ui.anim.pinned_ik_joints.remove(&name) {
                self.ui.anim.pinned_ik_joints.insert(name);
            }
        }
        if let Some((jname, part1_r)) = select_joint_row {
            self.ui.anim.selected_joint = Some(jname);
            self.ui.anim.pose_euler_cache = None;
            if self.game.doc.exists(part1_r) {
                self.game.doc.selection = vec![part1_r];
                if self.tool == Tool::Select {
                    self.tool = if self.ui.anim.ik_mode {
                        Tool::Move
                    } else {
                        Tool::Rotate
                    };
                }
            }
        }
        if let Some(jname) = quick_key_joint {
            if !self.ui.anim.locked_joints.contains(&jname) {
                self.push_anim_undo(clip_r);
                let t = snap_time_to_fps(self.ui.anim.time, self.ui.anim.fps, self.ui.anim.snap_frames);
                let evaluated = evaluate_clip(kfs, self.ui.anim.time);
                let motor_alias = joints
                    .iter()
                    .find(|jj| jj.part1_name == jname)
                    .map(|jj| jj.motor_name.as_str());
                let xf = lookup_joint_value(&evaluated, &jname, motor_alias)
                    .copied()
                    .unwrap_or(Xform {
                        pos: Vec3::ZERO,
                        rot: Mat3::IDENTITY,
                    });
                self.write_joint_pose_inner(clip_r, t, &jname, xf, false);
                self.ui.anim.selected_joint = Some(jname);
                self.ui.anim.selected_kf_time = Some(t);
                self.apply_live_pose(rig_r, clip_r);
            }
        }
        if let Some(jname) = reset_pose_joint {
            if !self.ui.anim.locked_joints.contains(&jname) {
                self.push_anim_undo(clip_r);
                let t = snap_time_to_fps(self.ui.anim.time, self.ui.anim.fps, self.ui.anim.snap_frames);
                let id = Xform {
                    pos: Vec3::ZERO,
                    rot: Mat3::IDENTITY,
                };
                self.write_joint_pose_inner(clip_r, t, &jname, id, false);
                self.ui.anim.selected_joint = Some(jname);
                self.ui.anim.selected_kf_time = Some(t);
                self.apply_live_pose(rig_r, clip_r);
            }
        }
        if let Some(jname) = mirror_joint_action {
            if let Some(target_name) = mirror_joint_name(&jname) {
                if !self.ui.anim.locked_joints.contains(&target_name) {
                    self.push_anim_undo(clip_r);
                    let t = snap_time_to_fps(self.ui.anim.time, self.ui.anim.fps, self.ui.anim.snap_frames);
                    let evaluated = evaluate_clip(kfs, self.ui.anim.time);
                    let motor_alias = joints
                        .iter()
                        .find(|jj| jj.part1_name == jname)
                        .map(|jj| jj.motor_name.as_str());
                    let xf = lookup_joint_value(&evaluated, &jname, motor_alias)
                        .copied()
                        .unwrap_or(Xform {
                            pos: Vec3::ZERO,
                            rot: Mat3::IDENTITY,
                        });
                    self.write_joint_pose_inner(clip_r, t, &target_name, mirror_xform_lr(xf), false);
                    self.apply_live_pose(rig_r, clip_r);
                }
            }
        }
        if let Some(jname) = copy_joint_action {
            let evaluated = evaluate_clip(kfs, self.ui.anim.time);
            let motor_alias = joints
                .iter()
                .find(|jj| jj.part1_name == jname)
                .map(|jj| jj.motor_name.as_str());
            let xf = lookup_joint_value(&evaluated, &jname, motor_alias)
                .copied()
                .unwrap_or(Xform {
                    pos: Vec3::ZERO,
                    rot: Mat3::IDENTITY,
                });
            let mut map = HashMap::new();
            map.insert(jname, xf);
            self.ui.anim.pose_clipboard = Some(map);
        }
        if let Some(jname) = paste_joint_action {
            if !self.ui.anim.locked_joints.contains(&jname) {
                if let Some(cb) = self.ui.anim.pose_clipboard.as_ref() {
                    let xf_opt = cb.get(&jname).copied().or_else(|| cb.values().next().copied());
                    if let Some(xf) = xf_opt {
                        self.push_anim_undo(clip_r);
                        let t =
                            snap_time_to_fps(self.ui.anim.time, self.ui.anim.fps, self.ui.anim.snap_frames);
                        self.write_joint_pose_inner(clip_r, t, &jname, xf, false);
                        self.apply_live_pose(rig_r, clip_r);
                    }
                }
            }
        }
        if let Some((kr, kt)) = start_drag_kf {
            self.push_anim_undo(clip_r);
            self.ui.anim.dragging_kf = Some((kr, kt, kt));
        }
        if let Some(st) = select_kf_time {
            self.ui.anim.selected_kf_time = Some(st);
        }
        if let Some(nt) = scrub_to {
            self.ui.anim.time = nt.clamp(0.0, duration);
            self.ui.anim.playing = false;
            self.ui.anim.play_reverse = false;
            self.ui.anim.last_tick = None;
            self.ui.anim.pose_euler_cache = None;
            self.apply_live_pose(rig_r, clip_r);
        }

        if !ui.input(|i| i.pointer.primary_down()) && self.ui.anim.dragging_kf.is_some() {
            if let Some((kf_r, orig_t, new_t)) = self.ui.anim.dragging_kf.take() {
                if (new_t - orig_t).abs() > 1e-4 {
                    self.game.doc.record_props(
                        "Retime Keyframe",
                        vec![(
                            kf_r,
                            ustr("Time"),
                            Some(Variant::Float32(orig_t)),
                            Variant::Float32(new_t),
                        )],
                    );
                } else {
                    self.ui.anim.undo_stack.pop();
                }
                self.apply_live_pose(rig_r, clip_r);
            }
        }
    }
}
