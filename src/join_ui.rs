//! The centred "Opening / Joining Team Create" dialog: the place's icon and
//! name, each step of the open with its time, and live counters (instances,
//! batches, time since the last data) so a slow join is visibly alive and a
//! stuck one is visibly stuck.

use std::time::{Duration, Instant};

use egui::{Color32, RichText};
use rustudio_net::live::{DiagLog, JoinStage};

use crate::app::Editor;
use crate::studio_ui::theme;

/// No data for this long during a step: say it may be stuck.
const STALL: Duration = Duration::from_secs(20);
/// Genuine HTTP silence during Matchmaking before flagging a stall.
const MATCHMAKING_STALL: Duration = Duration::from_secs(25);
/// Offer Open Local Copy and cold-server guidance once a stage runs this long.
const LOCAL_COPY_AFTER: Duration = Duration::from_secs(15);
/// Offer Open Local Copy earlier when a stage goes quiet.
const LOCAL_COPY_QUIET: Duration = Duration::from_secs(12);
/// Show a gentle download-progress reassurance on large places after this long.
const LARGE_DOWNLOAD_NOTICE: Duration = Duration::from_secs(20);

/// How long the "Copied!" confirmation remains visible after clicking Copy Log.
const COPY_CONFIRM_DURATION: Duration = Duration::from_secs(2);

pub struct JoinProgress {
    pub place: u64,
    pub universe: u64,
    pub version: Option<u64>,
    pub as_copy: bool,
    pub name: String,
    pub experience: String,
    started: Instant,
    /// The lookup (resolving the place, Team Create check) took this long.
    lookup: Option<Duration>,
    /// The join step under way (None: still looking the place up).
    stage: Option<JoinStage>,
    stage_started: Instant,
    done: Vec<(JoinStage, Duration)>,
    waiting: Option<(u32, String)>,
    pub packets: usize,
    pub instances: usize,
    pub recovered_errors: usize,
    batches: usize,
    last_data: Option<Instant>,
    pub error: Option<String>,
    failed_after: Option<Duration>,
    total_failed_after: Option<Duration>,
    diag: DiagLog,
    pub log_open: bool,
    copied_at: Option<Instant>,
}

impl JoinProgress {
    pub fn new(place: u64) -> Self {
        let now = Instant::now();
        let diag = DiagLog::with_started(now);
        diag.log_line(format!("Started opening place {place}"));
        JoinProgress {
            place,
            universe: 0,
            version: None,
            as_copy: false,
            name: String::new(),
            experience: String::new(),
            started: now,
            lookup: None,
            stage: None,
            stage_started: now,
            done: Vec::new(),
            waiting: None,
            packets: 0,
            instances: 0,
            recovered_errors: 0,
            batches: 0,
            last_data: None,
            error: None,
            failed_after: None,
            total_failed_after: None,
            diag,
            log_open: false,
            copied_at: None,
        }
    }

    pub fn diag_log(&self) -> &DiagLog {
        &self.diag
    }

    pub fn log_line(&self, msg: impl AsRef<str>) {
        self.diag.log_line(msg);
    }

    /// Formats the complete diagnostic report copied to the clipboard when the
    /// user clicks "Copy Log".
    pub fn format_diagnostic_report(&self) -> String {
        let stage_name = self
            .stage
            .map(|s| s.label())
            .unwrap_or("Looking up the place");
        let mode = if self.as_copy {
            match self.version {
                Some(v) => format!("Local Copy (version {v})"),
                None => "Local Copy".into(),
            }
        } else if self.joining() {
            "Team Create (Live)".into()
        } else {
            match self.version {
                Some(v) => format!("Cloud Place (version {v})"),
                None => "Cloud Place".into(),
            }
        };
        let status = if let Some(err) = &self.error {
            format!("Error: {err}")
        } else if let Some((n, msg)) = &self.waiting {
            if msg.is_empty() {
                format!("Waiting (check {n})")
            } else {
                format!("Waiting (check {n}): {msg}")
            }
        } else {
            "In progress".into()
        };
        let mut out = String::new();
        out.push_str("=== Rustudio Team Create Diagnostic Log ===
");
        out.push_str(&format!("Place ID: {}
", self.place));
        if self.universe != 0 {
            out.push_str(&format!("Universe ID: {}
", self.universe));
        }
        if !self.name.is_empty() {
            out.push_str(&format!("Place Name: {}
", self.name));
        }
        if !self.experience.is_empty() && self.experience != self.name {
            out.push_str(&format!("Experience: {}
", self.experience));
        }
        out.push_str(&format!("Mode: {mode}
"));
        out.push_str(&format!("Current Stage: {stage_name}
"));
        out.push_str(&format!("Elapsed: {}
", secs(self.elapsed())));
        out.push_str(&format!(
            "Counters: {} instances | {} packets | {} batches | {} recovered errors
",
            self.instances,
            self.packets.max(self.batches),
            self.batches,
            self.recovered_errors
        ));
        out.push_str(&format!("Status: {status}
"));
        out.push_str(&format!("--- Log ({} lines) ---
", self.diag.len()));
        out.push_str(&self.diag.format_text());
        out
    }

    pub fn with_open_options(mut self, version: Option<u64>, as_copy: bool) -> Self {
        self.version = version;
        self.as_copy = as_copy;
        self
    }

    pub fn progress(&mut self, packets: usize, instances: usize, recovered_errors: usize) {
        let advanced = packets > self.packets
            || instances > self.instances
            || recovered_errors > self.recovered_errors;
        if packets > 0 {
            self.stage(JoinStage::Receiving);
        }
        self.packets = self.packets.max(packets);
        self.instances = self.instances.max(instances);
        self.recovered_errors = self.recovered_errors.max(recovered_errors);
        if advanced {
            self.last_data = Some(Instant::now());
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.total_failed_after.unwrap_or_else(|| self.started.elapsed())
    }

    /// The place was looked up and has Team Create on.
    pub fn found(&mut self, universe: u64, name: &str, experience: &str) {
        self.universe = universe;
        self.name = name.to_string();
        self.experience = experience.to_string();
        self.diag.log_line(format!(
            "Place resolved: place={} universe={universe} name={name:?} experience={experience:?}",
            self.place
        ));
        if self.lookup.is_none() {
            self.lookup = Some(self.stage_started.elapsed());
            self.stage_started = Instant::now();
        }
    }

    pub fn stage(&mut self, s: JoinStage) {
        if self.lookup.is_none() {
            self.lookup = Some(self.stage_started.elapsed());
        }
        if let Some(c) = self.stage {
            if c == s {
                return;
            }
            if c > s {
                // Connection retry rolled back to an earlier stage (e.g. Connecting).
                self.done.retain(|(d, _)| *d < s);
                self.stage = Some(s);
                self.stage_started = Instant::now();
                self.waiting = None;
                self.last_data = None;
                if s < JoinStage::Receiving {
                    self.packets = 0;
                    self.instances = 0;
                    self.recovered_errors = 0;
                    self.batches = 0;
                }
                return;
            }
            self.done.push((c, self.stage_started.elapsed()));
        }
        self.stage = Some(s);
        self.stage_started = Instant::now();
        self.waiting = None;
        self.diag.log_line(format!("Stage -> {:?} ({})", s, s.label()));
    }

    pub fn waiting(&mut self, attempt: u32, message: String) {
        // Active HTTP 200 matchmaker polls mean Roblox is responding, even when
        // the waiting text repeats while a cold server boots; transport errors
        // and temporary HTTP 5xx retries leave `last_data` stale so prolonged
        // failures (> 25 s) surface a stall warning and Retry button.
        let is_transient_failure = message.contains("timed out")
            || message.contains("connection failed")
            || message.contains("Temporary server error");
        if !is_transient_failure {
            self.last_data = Some(Instant::now());
        }
        self.waiting = Some((attempt, message));
    }

    pub fn data(&mut self, instances: usize) {
        self.stage(JoinStage::Receiving);
        self.batches += 1;
        self.instances = instances;
        self.last_data = Some(Instant::now());
    }

    /// The open failed: the step under way stops its clock.
    pub fn fail(&mut self, e: String) {
        if self.error.is_none() {
            self.diag.log_line(format!("Failed: {e}"));
            self.failed_after = Some(self.stage_started.elapsed());
            self.total_failed_after = Some(self.started.elapsed());
            self.error = Some(e);
        }
    }

    fn joining(&self) -> bool {
        self.stage.is_some() || self.universe != 0
    }

    /// How long nothing has happened in the current step.
    fn quiet(&self) -> Duration {
        let since = self.last_data.map_or(self.stage_started, |t| t.max(self.stage_started));
        since.elapsed()
    }
}

fn secs(d: Duration) -> String {
    let s = d.as_secs_f32();
    if s < 60.0 { format!("{s:.1}s") } else { format!("{}m {:02}s", s as u64 / 60, s as u64 % 60) }
}

fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

enum Mark {
    Done(Duration),
    Now(Duration),
    Failed(Duration),
    Later,
}

fn step_row(ui: &mut egui::Ui, label: &str, mark: Mark, detail: Option<(String, Color32)>) {
    let pal = theme::current();
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(egui::vec2(w, 24.0), egui::Sense::hover());
    let ir = egui::Rect::from_center_size(egui::pos2(r.min.x + 9.0, r.center().y), egui::vec2(16.0, 16.0));
    let p = ui.painter();
    let (text, time) = match &mark {
        Mark::Done(d) => {
            rustudio_engine::ti::paint(p, ir, "circle-check-filled", pal.accent);
            (pal.text_dim, secs(*d))
        }
        Mark::Now(d) => {
            egui::Spinner::new().size(14.0).color(pal.text).paint_at(ui, ir);
            (pal.text, secs(*d))
        }
        Mark::Failed(d) => {
            rustudio_engine::ti::paint(p, ir, "circle-x-filled", pal.danger);
            (pal.text, secs(*d))
        }
        Mark::Later => {
            p.circle_stroke(ir.center(), 6.0, egui::Stroke::new(1.5, pal.divider));
            (pal.text_dim.gamma_multiply(0.7), String::new())
        }
    };
    let font = egui::FontId::proportional(13.0);
    p.text(egui::pos2(r.min.x + 28.0, r.center().y), egui::Align2::LEFT_CENTER, label, font.clone(), text);
    p.text(egui::pos2(r.max.x, r.center().y), egui::Align2::RIGHT_CENTER, time, egui::FontId::monospace(12.0), pal.text_dim);
    if let Some((d, c)) = detail {
        ui.horizontal(|ui| {
            ui.add_space(28.0);
            ui.add(egui::Label::new(RichText::new(d).size(12.0).color(c)).wrap());
        });
        ui.add_space(2.0);
    }
}

impl Editor {
    /// The dialog, while a place opens or a Team Create join runs.
    pub fn join_modal(&mut self, ctx: &egui::Context) {
        let Some(j) = &self.cloud.join else { return };
        let icon = self.cloud.icon(j.universe);
        let place_id = j.place;
        let universe_id = j.universe;
        let place_name = j.name.clone();
        let experience_name = j.experience.clone();
        let version = j.version;
        let as_copy = j.as_copy;
        let stage_elapsed = j.stage_started.elapsed();
        let stall_threshold = if j.stage == Some(JoinStage::Matchmaking) {
            MATCHMAKING_STALL
        } else {
            STALL
        };
        let stalled = j.error.is_none() && j.quiet() > stall_threshold;
        let cold_server_notice = j.error.is_none()
            && j.stage == Some(JoinStage::Matchmaking)
            && !stalled
            && stage_elapsed >= LOCAL_COPY_AFTER;
        let large_download_notice = j.error.is_none()
            && j.stage == Some(JoinStage::Receiving)
            && !stalled
            && stage_elapsed >= LARGE_DOWNLOAD_NOTICE;
        let show_retry = j.error.is_some() || stalled;
        let show_local_copy = j.joining()
            && !as_copy
            && (j.error.is_some()
                || stage_elapsed >= LOCAL_COPY_AFTER
                || j.quiet() >= LOCAL_COPY_QUIET);
        let pal = crate::studio_ui::theme::current();
        let log_open = j.log_open;
        let copied_recently = j
            .copied_at
            .is_some_and(|at| at.elapsed() < COPY_CONFIRM_DURATION);
        let log_count = j.diag.len();
        let log_lines = if log_open { j.diag.lines() } else { Vec::new() };
        let dropped_lines = if log_open { j.diag.dropped() } else { 0 };
        let max_modal_w = (ctx.content_rect().width() - 32.0).max(300.0);
        let modal_w = (if log_open { 460.0f32 } else { 400.0f32 }).min(max_modal_w);
        let mut cancel = false;
        let mut retry = false;
        let mut open_local_copy = false;
        let mut recover_project = false;
        let mut toggle_log = false;
        let mut copy_log = false;
        egui::Modal::new(egui::Id::new("join_modal"))
            .frame(
                egui::Frame::new()
                    .fill(pal.popup_bg)
                    .stroke(egui::Stroke::new(1.0, pal.border))
                    .corner_radius(8.0)
                    .inner_margin(22.0),
            )
            .show(ctx, |ui| {
                ui.set_width(modal_w);
                ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                // The place.
                ui.vertical_centered(|ui| {
                    let size = egui::vec2(96.0, 96.0);
                    match &icon {
                        Some(t) => {
                            ui.add(egui::Image::new(t).fit_to_exact_size(size).corner_radius(10.0));
                        }
                        None => {
                            let (r, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                            ui.painter().rect_filled(r, 10.0, pal.panel_alt);
                            rustudio_engine::ti::paint(ui.painter(), r.shrink(28.0), "world", pal.text_dim);
                        }
                    }
                    ui.add_space(14.0);
                    let title = if j.name.is_empty() { format!("Place {}", j.place) } else { j.name.clone() };
                    ui.label(RichText::new(title).size(17.0).strong().color(pal.text));
                    if !j.experience.is_empty() && j.experience != j.name {
                        ui.add_space(3.0);
                        ui.label(RichText::new(&j.experience).size(12.5).color(pal.text_dim));
                    }
                    ui.add_space(14.0);
                    let head = match (&j.error, j.joining()) {
                        (Some(_), true) => "Couldn't join Team Create",
                        (Some(_), false) => "Couldn't open the place",
                        (None, true) => "Joining Team Create…",
                        (None, false) => "Opening place…",
                    };
                    ui.label(RichText::new(head).size(14.0).color(if j.error.is_some() { pal.danger } else { pal.text }));
                });
                ui.add_space(16.0);

                // The steps.
                egui::Frame::new()
                    .fill(pal.canvas)
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let failed = j.error.is_some();
                        let lookup = match j.lookup {
                            Some(d) => Mark::Done(d),
                            None if failed => Mark::Failed(j.failed_after.unwrap_or_default()),
                            None => Mark::Now(stage_elapsed),
                        };
                        step_row(ui, "Looking up the place", lookup, None);
                        if !j.joining() {
                            return;
                        }
                        for s in JoinStage::ALL {
                            let mark = if let Some((_, d)) = j.done.iter().find(|(d, _)| *d == s) {
                                Mark::Done(*d)
                            } else if j.stage == Some(s) && failed {
                                Mark::Failed(j.failed_after.unwrap_or_default())
                            } else if j.stage == Some(s) {
                                Mark::Now(stage_elapsed)
                            } else {
                                Mark::Later
                            };
                            let now = matches!(mark, Mark::Now(_));
                            let detail = match s {
                                JoinStage::Matchmaking if now => Some(match &j.waiting {
                                    Some((n, m)) if !m.is_empty() => format!("{m} (check {n})"),
                                    Some((n, _)) => format!("Waiting for Roblox to start the server (check {n})"),
                                    None => "Requesting a Team Create server…".into(),
                                }),
                                JoinStage::Connecting if now => Some(match &j.waiting {
                                    Some((_, m)) if !m.is_empty() => m.clone(),
                                    _ => "Opening live connection to the Team Create server".into(),
                                }),
                                JoinStage::Handshake if now => Some(match &j.waiting {
                                    Some((_, m)) if !m.is_empty() => m.clone(),
                                    _ => "Waiting for the server to start sending the place".into(),
                                }),
                                JoinStage::Receiving if now || j.batches > 0 || j.packets > 0 => Some(format!(
                                    "{} instances · {} packets{}{}",
                                    thousands(j.instances),
                                    thousands(j.packets.max(j.batches)),
                                    if j.recovered_errors > 0 {
                                        format!(" · {} corrupt item{} skipped", j.recovered_errors, if j.recovered_errors == 1 { "" } else { "s" })
                                    } else {
                                        String::new()
                                    },
                                    j.last_data.filter(|_| now).map(|t| format!(" · last data {} ago", secs(t.elapsed()))).unwrap_or_default()
                                )),
                                _ => None,
                            };
                            step_row(ui, s.label(), mark, detail.map(|d| (d, pal.text_dim)));
                        }
                        if !failed && j.stage.is_some() && j.quiet() > stall_threshold {
                            ui.add_space(4.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!(
                                        "Nothing from Roblox for {}. The server may be slow to start; Retry, Open Local Copy, or Cancel.",
                                        secs(j.quiet())
                                    ))
                                    .size(12.0)
                                    .color(pal.warning),
                                )
                                .wrap(),
                            );
                        } else if cold_server_notice {
                            ui.add_space(4.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(
                                        "Roblox is still starting a cold Team Create server (this can take 25–60s). You can keep waiting or open a local copy."
                                    )
                                    .size(12.0)
                                    .color(pal.text_dim),
                                )
                                .wrap(),
                            );
                        } else if large_download_notice {
                            ui.add_space(4.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(
                                        "Still receiving place data from Roblox; large places can take a minute, or you can open a local copy."
                                    )
                                    .size(12.0)
                                    .color(pal.text_dim),
                                )
                                .wrap(),
                            );
                        }
                    });
                if let Some(e) = &j.error {
                    ui.add_space(10.0);
                    ui.add(egui::Label::new(RichText::new(e).size(12.5).color(pal.danger)).wrap());
                    let lower = e.to_ascii_lowercase();
                    if lower.contains("401")
                        || lower.contains("403")
                        || lower.contains("cannot collaborate")
                        || lower.contains("sign-in")
                        || lower.contains("sign in")
                        || lower.contains("won't give")
                        || lower.contains("cookie")
                    {
                        ui.add_space(6.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "Your Roblox session may have expired or this account lacks Team Create edit access. Try signing in again, or use Open Local Copy."
                                )
                                .size(12.0)
                                .color(pal.warning),
                            )
                            .wrap(),
                        );
                    }
                }

                // Diagnostic Log toggle & Copy Log bar (available in all states).
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let toggle_label = if log_open {
                        format!("Hide Log ({log_count})")
                    } else {
                        format!("Open Log ({log_count})")
                    };
                    let toggle_btn = egui::Button::new(
                        RichText::new(toggle_label).size(11.5).color(pal.text),
                    )
                    .fill(pal.pill_bg)
                    .stroke(egui::Stroke::new(1.0, pal.border))
                    .corner_radius(4.0)
                    .min_size(egui::vec2(88.0, 22.0));
                    if ui
                        .add(toggle_btn)
                        .on_hover_text("Toggle live Team Create diagnostic log")
                        .clicked()
                    {
                        toggle_log = true;
                    }
                    ui.add_space(6.0);
                    let copy_text = if copied_recently {
                        RichText::new("Copied!").size(11.5).color(pal.success).strong()
                    } else {
                        RichText::new("Copy Log").size(11.5).color(pal.text)
                    };
                    let copy_btn = egui::Button::new(copy_text)
                        .fill(pal.pill_bg)
                        .stroke(egui::Stroke::new(
                            1.0,
                            if copied_recently { pal.success } else { pal.border },
                        ))
                        .corner_radius(4.0)
                        .min_size(egui::vec2(74.0, 22.0));
                    if ui
                        .add(copy_btn)
                        .on_hover_text("Copy full diagnostic log to clipboard")
                        .clicked()
                    {
                        copy_log = true;
                    }
                });
                if log_open {
                    ui.add_space(6.0);
                    egui::Frame::new()
                        .fill(pal.input_bg)
                        .stroke(egui::Stroke::new(1.0, pal.border))
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            egui::ScrollArea::vertical()
                                .id_salt("join_diag_log")
                                .max_height(170.0)
                                .auto_shrink([false, false])
                                .stick_to_bottom(true)
                                .scroll_source(egui::scroll_area::ScrollSource::ALL)
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    if dropped_lines > 0 {
                                        ui.label(
                                            RichText::new(format!(
                                                "… ({dropped_lines} earlier line(s) truncated)"
                                            ))
                                            .font(egui::FontId::monospace(10.5))
                                            .color(pal.text_dim),
                                        );
                                    }
                                    if log_lines.is_empty() {
                                        ui.label(
                                            RichText::new("No diagnostic entries yet…")
                                                .font(egui::FontId::monospace(10.5))
                                                .color(pal.text_dim),
                                        );
                                    } else {
                                        for line in &log_lines {
                                            let lower = line.to_ascii_lowercase();
                                            let color = if lower.contains("failed")
                                                || lower.contains("error")
                                                || lower.contains("fatal")
                                                || lower.contains("timed out")
                                                || lower.contains("timeout")
                                                || lower.contains("panicked")
                                            {
                                                pal.danger
                                            } else if lower.contains("warn")
                                                || lower.contains("retry")
                                                || lower.contains("stall")
                                                || lower.contains("skipped")
                                                || lower.contains("backoff")
                                            {
                                                pal.warning
                                            } else if lower.contains("ready")
                                                || lower.contains("connected")
                                                || lower.contains(" ok")
                                            {
                                                pal.success
                                            } else {
                                                pal.text
                                            };
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(line)
                                                        .font(egui::FontId::monospace(10.5))
                                                        .color(color),
                                                )
                                                .wrap(),
                                            );
                                        }
                                    }
                                });
                        });
                }

                // Footer.
                ui.add_space(14.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
                    ui.label(
                        RichText::new(format!("Elapsed {}", secs(j.elapsed())))
                            .size(12.0)
                            .color(pal.text_dim),
                    );
                });
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
                    if show_local_copy {
                        let recover_btn = egui::Button::new(
                            RichText::new("Recover Project…")
                                .size(12.5)
                                .strong()
                                .color(pal.text_on_accent),
                        )
                        .fill(pal.accent)
                        .corner_radius(4.0)
                        .min_size(egui::vec2(124.0, 26.0));
                        if ui
                            .add(recover_btn)
                            .on_hover_text(
                                "Open the local copy and launch Project Recovery to unstick Team Create or save elsewhere",
                            )
                            .clicked()
                        {
                            recover_project = true;
                        }
                        if ui
                            .add(egui::Button::new("Open Local Copy").min_size(egui::vec2(118.0, 26.0)))
                            .on_hover_text("Download and open a local copy without waiting for Team Create")
                            .clicked()
                        {
                            open_local_copy = true;
                        }
                    }
                    if show_retry {
                        if ui
                            .add(egui::Button::new("Retry").min_size(egui::vec2(72.0, 26.0)))
                            .on_hover_text("Cancel this stalled or failed attempt and try opening again")
                            .clicked()
                        {
                            retry = true;
                        }
                    }
                    let label = if j.error.is_some() { "Close" } else { "Cancel" };
                    if ui
                        .add(egui::Button::new(label).min_size(egui::vec2(76.0, 26.0)))
                        .clicked()
                    {
                        cancel = true;
                    }
                });
            });
        if j.error.is_none() || copied_recently {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if copy_log {
            if let Some(j) = self.cloud.join.as_mut() {
                let report = j.format_diagnostic_report();
                ctx.copy_text(report);
                j.copied_at = Some(Instant::now());
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
        if toggle_log {
            if let Some(j) = self.cloud.join.as_mut() {
                j.log_open = !j.log_open;
            }
        }
        if recover_project {
            self.cancel_join();
            self.cloud.begin_pending_recovery(
                place_id,
                universe_id,
                place_name,
                experience_name,
            );
            self.open_cloud(place_id, None, true);
        } else if retry {
            self.cancel_join();
            self.open_cloud(place_id, version, as_copy);
        } else if open_local_copy {
            self.cancel_join();
            self.open_cloud(place_id, None, true);
        } else if cancel {
            self.cancel_join();
        }
    }

    /// Stops a join or open still under way (dropping the session cancels
    /// its worker) and closes the dialog.
    pub fn cancel_join(&mut self) {
        let failed = self.cloud.join.take().is_some_and(|j| j.error.is_some());
        if self.live_join_pending() {
            self.cloud.drop_live();
        }
        self.cloud.cancel_open();
        self.cloud.cancel_pending_recovery();
        if !failed {
            self.info("Cancelled opening the place");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_progress_log_line_redacts_and_formats_diagnostic_report() {
        let mut jp = JoinProgress::new(123456789).with_open_options(None, false);
        jp.found(987654, "locust", "Locust Experience");
        jp.stage(JoinStage::Connecting);
        jp.progress(42, 15, 1);
        jp.log_line("Header Cookie=.ROBLOSECURITY=_|WARNING:-DO-NOT-SHARE-THIS.--secretvalue");

        let report = jp.format_diagnostic_report();
        assert!(report.contains("Place ID: 123456789"), "{report}");
        assert!(report.contains("Universe ID: 987654"), "{report}");
        assert!(report.contains("Place Name: locust"), "{report}");
        assert!(report.contains("Counters: 15 instances | 42 packets"), "{report}");
        assert!(report.contains("1 recovered errors"), "{report}");
        assert!(!report.contains("DO-NOT-SHARE-THIS"), "cookie leaked in report: {report}");
        assert!(!report.contains("secretvalue"), "secret leaked in report: {report}");
        assert!(report.contains("<redacted>"), "{report}");
    }

    #[test]
    fn join_progress_captures_metadata_for_project_recovery() {
        let mut jp = JoinProgress::new(555001).with_open_options(None, false);
        jp.found(777002, "Main Place", "My Experience");
        jp.stage(JoinStage::Matchmaking);
        jp.fail("Matchmaking timed out".into());

        let mut cloud = crate::cloud_ui::CloudUi::new();
        cloud.begin_pending_recovery(jp.place, jp.universe, jp.name.clone(), jp.experience.clone());
        let rec = cloud.recovery.as_ref().expect("pending recovery recorded");
        assert_eq!(rec.place_id, 555001);
        assert_eq!(rec.universe_id, 777002);
        assert_eq!(rec.name, "Main Place");
        assert_eq!(rec.experience, "My Experience");
        assert!(!rec.open);
        assert!(!cloud.has_modal_open());

        cloud.cancel_pending_recovery();
        assert!(cloud.recovery.is_none());
    }
}
