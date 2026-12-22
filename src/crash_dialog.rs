//! Touch-friendly egui modal dialog displayed on startup when a crash from
//! the previous session was detected.
//!
//! Allows the user to inspect a scrollable monospace preview of the crash
//! report, export it as a `.txt` file (Android SAF `ACTION_CREATE_DOCUMENT`
//! via `crate::android::crash_export::export_crash_txt_saf`, or `rfd` save
//! dialog on desktop), copy the full text to the clipboard, or dismiss &
//! archive the crash report.

use crate::crash::{self, CrashReport};
use crate::studio_ui::theme;

#[cfg(not(target_os = "android"))]
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Banner state displayed inside the crash dialog after an action.
#[derive(Clone, Debug)]
enum StatusBanner {
    Success(String),
    Info(String),
    Error(String),
}

/// Persistent UI state for the "Previous Session Crashed" modal dialog.
pub struct CrashDialogState {
    report: Option<CrashReport>,
    open: bool,
    status: Option<StatusBanner>,
    #[cfg(not(target_os = "android"))]
    desktop_export_rx: Option<Receiver<Result<String, Option<String>>>>,
}

impl Default for CrashDialogState {
    fn default() -> Self {
        Self::from_pending_crash()
    }
}

impl CrashDialogState {
    /// Checks for a pending crash from the previous session and opens the
    /// modal automatically if one exists.
    pub fn from_pending_crash() -> Self {
        let report = crash::take_pending_crash();
        let open = report.is_some();
        Self {
            report,
            open,
            status: None,
            #[cfg(not(target_os = "android"))]
            desktop_export_rx: None,
        }
    }

    /// Creates a closed dialog without checking disk (useful for headless/tests).
    pub fn empty() -> Self {
        Self {
            report: None,
            open: false,
            status: None,
            #[cfg(not(target_os = "android"))]
            desktop_export_rx: None,
        }
    }

    /// Manually opens the dialog with a specific crash report.
    pub fn open_report(&mut self, report: CrashReport) {
        self.report = Some(report);
        self.open = true;
        self.status = None;
    }

    /// Returns whether the crash dialog is currently open.
    pub fn is_open(&self) -> bool {
        self.open && self.report.is_some()
    }

    /// Renders the crash dialog modal if open. Call once per frame in `RustudioApp::update`.
    pub fn show(&mut self, ctx: &egui::Context) {
        self.poll_export_feedback();

        if !self.open {
            return;
        }
        let Some(report) = self.report.clone() else {
            self.open = false;
            return;
        };

        let pal = theme::current();
        let screen = ctx.content_rect();
        let modal_w = (screen.width() - 32.0).clamp(320.0, 680.0);
        let modal_h = (screen.height() - 48.0).clamp(300.0, 560.0);

        let mut dismiss_clicked = false;
        let mut export_clicked = false;
        let mut copy_clicked = false;

        let win_frame = egui::Frame::new()
            .fill(pal.popup_bg)
            .stroke(egui::Stroke::new(1.0, pal.border))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::same(14))
            .shadow(egui::epaint::Shadow {
                offset: [0, 8],
                blur: 24,
                spread: 0,
                color: egui::Color32::from_black_alpha(if pal.is_light { 45 } else { 140 }),
            });

        egui::Modal::new(egui::Id::new("rustudio_crash_dialog"))
            .backdrop_color(pal.overlay_scrim)
            .frame(win_frame)
            .show(ctx, |ui| {
                ui.set_min_size(egui::vec2(modal_w, modal_h));
                ui.set_max_size(egui::vec2(
                    (screen.width() - 16.0).max(modal_w),
                    (screen.height() - 24.0).max(modal_h),
                ));
                ui.spacing_mut().item_spacing = egui::vec2(10.0, 8.0);
                ui.spacing_mut().button_padding = egui::vec2(14.0, 9.0);

                // Title + dismiss header row
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Previous Session Crashed")
                            .strong()
                            .size(16.0)
                            .color(pal.text),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("×").size(16.0).color(pal.text_muted),
                                )
                                .frame(false)
                                .min_size(egui::vec2(28.0, 28.0)),
                            )
                            .on_hover_text("Dismiss")
                            .clicked()
                        {
                            dismiss_clicked = true;
                        }
                    });
                });
                ui.separator();

                // Crash type & timestamp header
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new(&report.title)
                            .strong()
                            .size(15.0)
                            .color(pal.danger),
                    );
                    ui.label(
                        egui::RichText::new(format!("•  {}", report.timestamp))
                            .color(pal.text_muted)
                            .size(13.0),
                    );
                });

                if !report.summary.is_empty() {
                    ui.label(
                        egui::RichText::new(&report.summary)
                            .size(13.0)
                            .color(pal.text),
                    );
                }

                // Status feedback banner (export success / clipboard / error)
                if let Some(banner) = &self.status {
                    let (accent_col, text) = match banner {
                        StatusBanner::Success(m) => (pal.success, m.as_str()),
                        StatusBanner::Info(m) => (pal.info, m.as_str()),
                        StatusBanner::Error(m) => (pal.danger, m.as_str()),
                    };
                    let bg = accent_col.gamma_multiply(if pal.is_light { 0.14 } else { 0.22 });
                    let fg = if pal.is_light { pal.text } else { accent_col };
                    egui::Frame::NONE
                        .fill(bg)
                        .stroke(egui::Stroke::new(1.0, accent_col.gamma_multiply(0.55)))
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(egui::RichText::new(text).color(fg).size(12.5));
                        });
                }

                ui.separator();

                // Scrollable monospace preview of the crash report
                let preview_height = (ui.available_height() - 56.0).max(140.0);
                egui::Frame::NONE
                    .fill(pal.canvas)
                    .stroke(egui::Stroke::new(1.0, pal.border))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        egui::ScrollArea::both()
                            .id_salt("crash_report_preview_scroll")
                            .max_height(preview_height)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&report.full_text)
                                            .monospace()
                                            .size(11.5)
                                            .color(pal.text),
                                    )
                                    .selectable(true)
                                    .wrap_mode(egui::TextWrapMode::Extend),
                                );
                            });
                    });

                ui.add_space(4.0);

                // Touch-friendly action bar
                ui.horizontal_wrapped(|ui| {
                    let primary = egui::Button::new(
                        egui::RichText::new("Export Crash Report (.txt)")
                            .strong()
                            .color(pal.text_on_accent),
                    )
                    .fill(pal.accent)
                    .corner_radius(egui::CornerRadius::same(8))
                    .min_size(egui::vec2(190.0, 38.0));

                    if ui.add(primary).clicked() {
                        export_clicked = true;
                    }

                    let copy_btn = egui::Button::new(
                        egui::RichText::new("Copy Report").color(pal.text),
                    )
                    .fill(pal.pill_bg)
                    .stroke(egui::Stroke::new(1.0, pal.border))
                    .corner_radius(egui::CornerRadius::same(8))
                    .min_size(egui::vec2(115.0, 38.0));
                    if ui.add(copy_btn).clicked() {
                        copy_clicked = true;
                    }

                    let dismiss_btn = egui::Button::new(
                        egui::RichText::new("Dismiss").color(pal.text),
                    )
                    .fill(pal.pill_bg)
                    .stroke(egui::Stroke::new(1.0, pal.border))
                    .corner_radius(egui::CornerRadius::same(8))
                    .min_size(egui::vec2(96.0, 38.0));
                    if ui.add(dismiss_btn).clicked() {
                        dismiss_clicked = true;
                    }
                });
            });

        if export_clicked {
            self.trigger_export(ctx, &report);
        }
        if copy_clicked {
            ctx.copy_text(report.full_text.clone());
            #[cfg(target_os = "android")]
            crate::android::clipboard::set(report.full_text.clone());
            self.status = Some(StatusBanner::Success(
                "Copied full crash report to clipboard.".to_string(),
            ));
        }
        if dismiss_clicked {
            crash::dismiss_pending_crash();
            self.open = false;
            self.report = None;
            self.status = None;
        }
    }

    fn suggested_export_name(report: &CrashReport) -> String {
        let kind_tag = match report.kind {
            crash::CrashKind::Panic => "panic",
            crash::CrashKind::Signal => "signal",
        };
        let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
        format!("rustudio-{kind_tag}-crash-{ts}.txt")
    }

    fn trigger_export(&mut self, ctx: &egui::Context, report: &CrashReport) {
        let suggested_name = Self::suggested_export_name(report);

        #[cfg(target_os = "android")]
        {
            let _ = ctx;
            match crate::android::crash_export::export_crash_txt_saf(
                &suggested_name,
                report.full_text.clone(),
            ) {
                crate::android::crash_export::ExportStatus::Success(msg) => {
                    self.status = Some(StatusBanner::Success(msg));
                }
                crate::android::crash_export::ExportStatus::Cancelled => {
                    self.status = Some(StatusBanner::Info("Export cancelled.".to_string()));
                }
                crate::android::crash_export::ExportStatus::Error(err) => {
                    self.status = Some(StatusBanner::Error(err));
                }
            }
        }

        #[cfg(not(target_os = "android"))]
        {
            let dialog = rfd::AsyncFileDialog::new()
                .set_title("Export Crash Report")
                .set_file_name(&suggested_name)
                .add_filter("Text files", &["txt"]);
            let content = report.full_text.clone();
            let (tx, rx) = mpsc::channel();
            let repaint_ctx = ctx.clone();

            let spawned = std::thread::Builder::new()
                .name("crash-report-export".into())
                .spawn(move || {
                    let result = match pollster::block_on(dialog.save_file()) {
                        Some(handle) => {
                            let path = handle.path().to_path_buf();
                            match std::fs::write(&path, content.as_bytes()) {
                                Ok(()) => Ok(format!("Saved crash report to {}", path.display())),
                                Err(e) => Err(Some(format!(
                                    "Failed to write {}: {e}",
                                    path.display()
                                ))),
                            }
                        }
                        None => Err(None),
                    };
                    let _ = tx.send(result);
                    repaint_ctx.request_repaint();
                });

            match spawned {
                Ok(_) => {
                    self.desktop_export_rx = Some(rx);
                    self.status = Some(StatusBanner::Info(
                        "Choose a location to save the crash report...".to_string(),
                    ));
                }
                Err(e) => {
                    self.status = Some(StatusBanner::Error(format!(
                        "Could not open save dialog: {e}"
                    )));
                }
            }
        }
    }

    fn poll_export_feedback(&mut self) {
        #[cfg(target_os = "android")]
        {
            if let Some(st) = crate::android::crash_export::poll_export_status() {
                self.status = Some(match st {
                    crate::android::crash_export::ExportStatus::Success(m) => {
                        StatusBanner::Success(m)
                    }
                    crate::android::crash_export::ExportStatus::Cancelled => {
                        StatusBanner::Info("Export cancelled.".to_string())
                    }
                    crate::android::crash_export::ExportStatus::Error(e) => {
                        StatusBanner::Error(e)
                    }
                });
            }
        }

        #[cfg(not(target_os = "android"))]
        {
            let Some(rx) = &self.desktop_export_rx else {
                return;
            };
            match rx.try_recv() {
                Ok(Ok(msg)) => {
                    self.status = Some(StatusBanner::Success(msg));
                    self.desktop_export_rx = None;
                }
                Ok(Err(Some(err))) => {
                    self.status = Some(StatusBanner::Error(err));
                    self.desktop_export_rx = None;
                }
                Ok(Err(None)) => {
                    self.status = Some(StatusBanner::Info("Export cancelled.".to_string()));
                    self.desktop_export_rx = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.desktop_export_rx = None;
                }
            }
        }
    }
}
