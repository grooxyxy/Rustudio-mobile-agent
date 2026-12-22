//! Roblox Studio PC-style pre-launch bootstrapper splash screen for Android.
//!
//! Runs before the Home/Start Page opens so the user sees:
//! 1. GitHub release update check (and in-place APK download + installer launch).
//! 2. First-launch Roblox Studio built-in content download with live package & MB progress
//!    (fast-paths cleanly when already cached so offline launches work without internet).
//! 3. Reflection API dump warmup, then smooth transition into Home/Editor.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use egui::{Color32, CornerRadius, FontId, Pos2, Rect, RichText, Stroke, Vec2};
use rustudio_core::studio_content::{self, DownloadUiStatus};

use crate::update::{UpdateStageKind, Updater};

const UPDATE_CHECK_SOFT_TIMEOUT: Duration = Duration::from_secs(5);
const API_LOAD_SOFT_TIMEOUT: Duration = Duration::from_secs(4);
const DONE_SETTLE_DELAY: Duration = Duration::from_millis(180);
const RARE_LOGO_THRESHOLD_PER_MILLE: u64 = 15;



#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    CheckingUpdates,
    UpdatePrompt,
    DownloadingUpdate,
    UpdateInstalled,
    UpdateFailed,
    CheckingAssets,
    DownloadingAssets,
    AssetsOffline(String),
    Finalizing(Instant),
    Done,
}

pub struct Bootstrapper {
    phase: Phase,
    started_at: Instant,
    phase_started: Instant,
    continued_offline: bool,
    assets_started: bool,
    use_rare_logo: bool,
}

impl Default for Bootstrapper {
    fn default() -> Self {
        Self::new()
    }
}

impl Bootstrapper {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            phase: Phase::CheckingUpdates,
            started_at: now,
            phase_started: now,
            continued_offline: false,
            assets_started: false,
            use_rare_logo: roll_rare_logo(),
        }
    }

    pub fn is_active(&self) -> bool {
        self.phase != Phase::Done
    }

    pub fn continued_offline(&self) -> bool {
        self.continued_offline
    }

    fn enter(&mut self, next: Phase) {
        self.phase = next;
        self.phase_started = Instant::now();
    }

    fn advance_to_assets(&mut self) {
        if studio_content::is_fully_cached() {
            self.enter(Phase::Finalizing(Instant::now()));
            return;
        }
        self.enter(Phase::CheckingAssets);
    }

    fn start_asset_download(&mut self) {
        if !self.assets_started {
            self.assets_started = true;
            if crate::android::jni::network_available().unwrap_or(true) {
                studio_content::spawn_background_install_if_missing();
            } else {
                studio_content::set_offline_error(
                    "No internet connection detected. Connect to Wi-Fi or mobile data to download Roblox Studio's built-in assets (character rigs, player scripts, fonts, and textures) so you can use Rustudio offline later.",
                );
            }
        }
    }

    /// Drives the bootstrapper state machine and renders the full-screen Roblox Studio-style
    /// splash card. Call before `start_page_ui` while `is_active()` is true.
    pub fn show(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, updater: &mut Updater) {
        self.tick(updater);
        if self.phase == Phase::Done {
            ctx.request_repaint();
            return;
        }

        // Keep animating smoothly while checking, downloading, or finalizing.
        ctx.request_repaint_after(Duration::from_millis(33));

        let snap = updater.snapshot();
        let asset_prog = studio_content::download_progress();
        let pal = crate::studio_ui::theme::current();

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(pal.canvas))
            .show(ui, |ui| {
                let avail = ui.available_rect_before_wrap();
                let card_w = (avail.width() - 32.0).clamp(280.0, 460.0);
                let card_h: f32 = match &self.phase {
                    Phase::UpdatePrompt | Phase::UpdateFailed | Phase::AssetsOffline(_) => 290.0f32,
                    _ => 232.0f32,
                };
                let card_h = card_h.min((avail.height() - 24.0).max(190.0));
                let card_rect = Rect::from_center_size(avail.center(), Vec2::new(card_w, card_h));

                let painter = ui.painter();
                // Sharp, professional Roblox Studio-style window frame (no bubbly rounded corners).
                painter.rect_filled(card_rect, CornerRadius::same(2), pal.card);
                painter.rect_stroke(
                    card_rect,
                    CornerRadius::same(2),
                    Stroke::new(1.0, pal.border),
                    egui::StrokeKind::Inside,
                );

                // Crisp 2px top Studio blue accent bar.
                let strip = Rect::from_min_size(
                    card_rect.min,
                    Vec2::new(card_rect.width(), 2.0),
                );
                painter.rect_filled(strip, CornerRadius::ZERO, pal.accent);

                let inner = card_rect.shrink2(Vec2::new(24.0, 22.0));
                ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                    ui.vertical_centered(|ui| {
                        // Authentic Rustudio app logo (with rare 1.5% splash Easter egg).
                        if self.use_rare_logo {
                            crate::icons::rare_splash_logo(ui, 48.0);
                        } else {
                            crate::icons::logo(ui, 48.0);
                        }

                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("RUSTUDIO")
                                .font(FontId::proportional(21.0))
                                .strong()
                                .color(pal.text),
                        );
                        ui.label(
                            RichText::new(format!("v{}  |  Android Edition", env!("CARGO_PKG_VERSION")))
                                .font(FontId::monospace(11.0))
                                .color(pal.text_muted),
                        );
                        ui.add_space(16.0);

                        match self.phase.clone() {
                            Phase::CheckingUpdates => {
                                draw_progress_bar(ui, None, self.started_at.elapsed().as_secs_f32());
                                ui.add_space(10.0);
                                ui.label(RichText::new("Checking for updates…").size(13.0).color(pal.text));
                                ui.label(
                                    RichText::new("Verifying latest release & offline cache")
                                        .size(11.5)
                                        .color(pal.text_muted),
                                );
                            }
                            Phase::UpdatePrompt => {
                                let ver = snap.version.as_deref().unwrap_or("new version");
                                ui.label(
                                    RichText::new(format!("Update available: {ver}"))
                                        .size(14.5)
                                        .strong()
                                        .color(pal.text),
                                );
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new("Install the latest Rustudio release now before opening.")
                                        .size(12.0)
                                        .color(pal.text_muted),
                                );
                                ui.add_space(16.0);
                                ui.horizontal(|ui| {
                                    let btn_w = ((ui.available_width() - 10.0) * 0.5).max(110.0);
                                    if primary_button(ui, "Update Now", btn_w).clicked() {
                                        updater.start_install();
                                        self.enter(Phase::DownloadingUpdate);
                                    }
                                    ui.add_space(10.0);
                                    if secondary_button(ui, "Skip for Now", btn_w).clicked() {
                                        updater.skip_update();
                                        self.advance_to_assets();
                                    }
                                });
                            }
                            Phase::DownloadingUpdate => {
                                let frac = (snap.bytes_total > 0)
                                    .then(|| (snap.bytes_done as f32 / snap.bytes_total as f32).clamp(0.0, 1.0));
                                draw_progress_bar(ui, frac, self.started_at.elapsed().as_secs_f32());
                                ui.add_space(10.0);
                                let ver = snap.version.as_deref().unwrap_or("update");
                                ui.label(
                                    RichText::new(format!("Downloading Rustudio {ver}…"))
                                        .size(13.0)
                                        .color(pal.text),
                                );
                                let sub = format_bytes_progress(snap.bytes_done, snap.bytes_total);
                                ui.label(RichText::new(sub).size(11.5).color(pal.text_muted));
                            }
                            Phase::UpdateInstalled => {
                                draw_progress_bar(ui, Some(1.0), 0.0);
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new("Update ready to install")
                                        .size(13.5)
                                        .strong()
                                        .color(pal.text),
                                );
                                ui.label(
                                    RichText::new("Confirm the Android installer prompt to finish updating.")
                                        .size(11.5)
                                        .color(pal.text_muted),
                                );
                                ui.add_space(12.0);
                                ui.horizontal(|ui| {
                                    let btn_w = ((ui.available_width() - 10.0) * 0.5).max(110.0);
                                    if primary_button(ui, "Open Installer", btn_w).clicked() {
                                        updater.retry_install_prompt();
                                    }
                                    ui.add_space(10.0);
                                    if secondary_button(ui, "Continue", btn_w).clicked() {
                                        self.advance_to_assets();
                                    }
                                });
                            }
                            Phase::UpdateFailed => {
                                let err = snap.error.as_deref().unwrap_or("Update download failed.");
                                ui.label(
                                    RichText::new("Could not install update")
                                        .size(13.5)
                                        .strong()
                                        .color(pal.danger),
                                );
                                ui.add_space(4.0);
                                ui.label(RichText::new(truncate_str(err, 110)).size(11.5).color(pal.text_muted));
                                ui.add_space(14.0);
                                ui.horizontal(|ui| {
                                    let btn_w = ((ui.available_width() - 10.0) * 0.5).max(110.0);
                                    if primary_button(ui, "Retry", btn_w).clicked() {
                                        updater.start_install();
                                        self.enter(Phase::DownloadingUpdate);
                                    }
                                    ui.add_space(10.0);
                                    if secondary_button(ui, "Continue", btn_w).clicked() {
                                        self.advance_to_assets();
                                    }
                                });
                            }
                            Phase::CheckingAssets => {
                                draw_progress_bar(ui, None, self.started_at.elapsed().as_secs_f32());
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new("Checking Roblox Studio assets…")
                                        .size(13.0)
                                        .color(pal.text),
                                );
                                ui.label(
                                    RichText::new("Preparing offline-ready Studio packages")
                                        .size(11.5)
                                        .color(pal.text_muted),
                                );
                            }
                            Phase::DownloadingAssets => {
                                let byte_f = (asset_prog.bytes_total > 0).then(|| {
                                    (asset_prog.bytes_done as f32 / asset_prog.bytes_total as f32)
                                        .clamp(0.0, 1.0)
                                });
                                let frac = if asset_prog.packages_total > 0 {
                                    let pkg_f = asset_prog.packages_done as f32
                                        / asset_prog.packages_total as f32;
                                    Some((pkg_f.max(byte_f.unwrap_or(0.0) * 0.95)).clamp(0.03, 0.99))
                                } else {
                                    byte_f.map(|f| f.clamp(0.03, 0.99))
                                };
                                draw_progress_bar(ui, frac, self.started_at.elapsed().as_secs_f32());
                                ui.add_space(10.0);
                                let raw_stage = if asset_prog.stage.is_empty() {
                                    "Downloading Roblox Studio assets…"
                                } else {
                                    asset_prog.stage.as_str()
                                };
                                let stage = raw_stage
                                    .strip_prefix("Studio content: ")
                                    .unwrap_or(raw_stage);
                                ui.label(
                                    RichText::new(truncate_str(stage, 64))
                                        .size(13.0)
                                        .color(pal.text),
                                );
                                let detail = if asset_prog.packages_total > 0 && asset_prog.bytes_done > 0 {
                                    if asset_prog.bytes_total >= asset_prog.bytes_done && asset_prog.bytes_total > 0 {
                                        format!(
                                            "Package {}/{}  ·  {:.1} / {:.1} MB downloaded",
                                            asset_prog.packages_done.min(asset_prog.packages_total),
                                            asset_prog.packages_total,
                                            asset_prog.bytes_done as f64 / 1_048_576.0,
                                            asset_prog.bytes_total as f64 / 1_048_576.0,
                                        )
                                    } else {
                                        format!(
                                            "Package {}/{}  ·  {:.1} MB downloaded (saved for offline use)",
                                            asset_prog.packages_done.min(asset_prog.packages_total),
                                            asset_prog.packages_total,
                                            asset_prog.bytes_done as f64 / 1_048_576.0
                                        )
                                    }
                                } else if asset_prog.bytes_done > 0 {
                                    format_bytes_progress(asset_prog.bytes_done, asset_prog.bytes_total)
                                } else {
                                    "First-time setup — works offline once downloaded".to_string()
                                };
                                ui.label(RichText::new(detail).size(11.5).color(pal.text_muted));
                            }
                            Phase::AssetsOffline(err) => {
                                ui.label(
                                    RichText::new("First-Time Asset Setup Needed")
                                        .size(14.0)
                                        .strong()
                                        .color(pal.output_warn),
                                );
                                ui.add_space(4.0);
                                ui.label(RichText::new(truncate_str(&err, 130)).size(11.5).color(pal.text_muted));
                                ui.add_space(14.0);
                                ui.horizontal(|ui| {
                                    let btn_w = ((ui.available_width() - 10.0) * 0.5).max(110.0);
                                    if primary_button(ui, "Retry Download", btn_w).clicked() {
                                        self.assets_started = true;
                                        studio_content::retry_background_install();
                                        self.enter(Phase::DownloadingAssets);
                                    }
                                    ui.add_space(10.0);
                                    if secondary_button(ui, "Continue Offline", btn_w).clicked() {
                                        self.continued_offline = true;
                                        self.enter(Phase::Finalizing(Instant::now()));
                                    }
                                });
                            }
                            Phase::Finalizing(_) => {
                                draw_progress_bar(ui, Some(1.0), 0.0);
                                ui.add_space(10.0);
                                ui.label(RichText::new("Opening Rustudio…").size(13.0).color(pal.text));
                                ui.label(
                                    RichText::new("All checks complete — ready for offline & online use")
                                        .size(11.5)
                                        .color(pal.text_muted),
                                );
                            }
                            Phase::Done => {}
                        }
                    });
                });
            });
    }

    fn tick(&mut self, updater: &Updater) {
        let snap = updater.snapshot();
        match &self.phase {
            Phase::CheckingUpdates => {
                let offline = !crate::android::jni::network_available().unwrap_or(true);
                if offline || updater.is_snoozed() {
                    self.advance_to_assets();
                    return;
                }
                match snap.stage {
                    UpdateStageKind::Available => self.enter(Phase::UpdatePrompt),
                    UpdateStageKind::Downloading => self.enter(Phase::DownloadingUpdate),
                    UpdateStageKind::Installed => self.enter(Phase::UpdateInstalled),
                    UpdateStageKind::Failed => self.enter(Phase::UpdateFailed),
                    UpdateStageKind::Current => self.advance_to_assets(),
                    UpdateStageKind::Checking => {
                        if self.phase_started.elapsed() >= UPDATE_CHECK_SOFT_TIMEOUT {
                            self.advance_to_assets();
                        }
                    }
                }
            }
            Phase::UpdatePrompt => match snap.stage {
                UpdateStageKind::Downloading => self.enter(Phase::DownloadingUpdate),
                UpdateStageKind::Installed => self.enter(Phase::UpdateInstalled),
                UpdateStageKind::Failed => self.enter(Phase::UpdateFailed),
                UpdateStageKind::Current => self.advance_to_assets(),
                _ => {}
            },
            Phase::DownloadingUpdate => match snap.stage {
                UpdateStageKind::Installed => self.enter(Phase::UpdateInstalled),
                UpdateStageKind::Failed => self.enter(Phase::UpdateFailed),
                UpdateStageKind::Current => self.advance_to_assets(),
                _ => {}
            },
            Phase::UpdateInstalled | Phase::UpdateFailed => {}
            Phase::CheckingAssets => {
                if studio_content::is_fully_cached() {
                    self.enter(Phase::Finalizing(Instant::now()));
                    return;
                }
                self.start_asset_download();
                self.enter(Phase::DownloadingAssets);
            }
            Phase::DownloadingAssets => {
                if studio_content::is_fully_cached() {
                    self.enter(Phase::Finalizing(Instant::now()));
                    return;
                }
                match studio_content::download_ui_status() {
                    DownloadUiStatus::Ready => self.enter(Phase::Finalizing(Instant::now())),
                    DownloadUiStatus::OfflineError(err) => self.enter(Phase::AssetsOffline(err)),
                    DownloadUiStatus::Idle => {
                        // Download thread finished or was disabled by env var.
                        if self.phase_started.elapsed() >= Duration::from_secs(2) {
                            self.enter(Phase::Finalizing(Instant::now()));
                        }
                    }
                    DownloadUiStatus::Downloading(_) => {}
                }
            }
            Phase::AssetsOffline(_) => {
                if studio_content::is_fully_cached() || matches!(studio_content::download_ui_status(), DownloadUiStatus::Ready) {
                    self.enter(Phase::Finalizing(Instant::now()));
                }
            }
            Phase::Finalizing(entered) => {
                let api_ready = rustudio_core::api::is_loaded();
                let elapsed = entered.elapsed();
                if (api_ready && elapsed >= DONE_SETTLE_DELAY) || elapsed >= API_LOAD_SOFT_TIMEOUT {
                    self.enter(Phase::Done);
                }
            }
            Phase::Done => {}
        }
    }
}

fn draw_progress_bar(ui: &mut egui::Ui, fraction: Option<f32>, time_secs: f32) {
    let pal = crate::studio_ui::theme::current();
    let w = ui.available_width().max(180.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 8.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(1), pal.slider_track);
    match fraction {
        Some(f) => {
            let fill_w = (rect.width() * f.clamp(0.0, 1.0)).max(6.0);
            let fill = Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
            painter.rect_filled(fill, CornerRadius::same(1), pal.accent);
        }
        None => {
            let bar_w = rect.width() * 0.32;
            let travel = rect.width() - bar_w;
            let phase = ((time_secs * 0.95) % 2.0 - 1.0).abs();
            let eased = phase * phase * (3.0 - 2.0 * phase);
            let fill = Rect::from_min_size(
                Pos2::new(rect.left() + travel * eased, rect.top()),
                Vec2::new(bar_w, rect.height()),
            );
            painter.rect_filled(fill, CornerRadius::same(1), pal.accent);
        }
    }
}

fn primary_button(ui: &mut egui::Ui, label: &str, width: f32) -> egui::Response {
    let pal = crate::studio_ui::theme::current();
    let btn = egui::Button::new(RichText::new(label).size(13.0).strong().color(pal.text_on_accent))
        .fill(pal.accent)
        .corner_radius(CornerRadius::same(2))
        .min_size(Vec2::new(width, 34.0));
    let resp = ui.add(btn);
    if resp.hovered() {
        ui.painter().rect_filled(
            resp.rect,
            CornerRadius::same(2),
            Color32::from_rgba_unmultiplied(pal.accent_hover.r(), pal.accent_hover.g(), pal.accent_hover.b(), 30),
        );
    }
    resp
}

fn secondary_button(ui: &mut egui::Ui, label: &str, width: f32) -> egui::Response {
    let pal = crate::studio_ui::theme::current();
    let btn = egui::Button::new(RichText::new(label).size(13.0).color(pal.text))
        .fill(pal.pill_bg)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(2))
        .min_size(Vec2::new(width, 34.0));
    ui.add(btn)
}

fn format_bytes_progress(done: u64, total: u64) -> String {
    let mb = |b: u64| b as f64 / 1_048_576.0;
    if total > 0 {
        let pct = ((done as f64 / total as f64) * 100.0).clamp(0.0, 100.0);
        format!("{:.1} / {:.1} MB ({:.0}%)", mb(done), mb(total), pct)
    } else if done > 0 {
        format!("{:.1} MB downloaded", mb(done))
    } else {
        "Connecting…".to_string()
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn is_rare_logo_hash(hash: u64) -> bool {
    (hash % 1000) < RARE_LOGO_THRESHOLD_PER_MILLE
}

fn roll_rare_logo() -> bool {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let hash = RandomState::new().hash_one((nanos, std::process::id()));
    is_rare_logo_hash(hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rare_logo_threshold_matches_1_5_percent() {
        assert!(is_rare_logo_hash(0));
        assert!(is_rare_logo_hash(14));
        assert!(!is_rare_logo_hash(15));
        assert!(!is_rare_logo_hash(999));
        assert!(is_rare_logo_hash(1000));
        assert!(is_rare_logo_hash(1014));
        assert!(!is_rare_logo_hash(1015));

        let hits = (0u64..10_000).filter(|&h| is_rare_logo_hash(h)).count();
        assert_eq!(hits, 150);
    }
}
