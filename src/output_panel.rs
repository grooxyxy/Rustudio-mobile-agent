//! The Output panel, as Studio's (checks/ui/studio/output*.png, the Studio
//! an offline Studio runs): a toolbar with "All Messages", "All Contexts", a Filter
//! field, the clear button and a "⋯" menu (Show Timestamp off, Show Context
//! off, Show Source on, Studio's defaults), then monospace lines:
//!
//!   [bar] [HH:MM:SS.mmm  ]message - Script:line
//!
//! Colours as Studio picks them (, see
//! docs/MECHANICS.md): a table of theme colours indexed by message type — Log
//! MainText (188, 190, 200), Information InfoText (143, 180, 255), Warning
//! WarningText (245, 118, 48), Error ErrorText (231, 87, 80), System
//! SensitiveText (223, 106, 247) — with types above Information DemiBold
//! (Builder Mono has no semi-bold face: Bold). The context bar
//! is one &nbsp; on #00CC67 (server) or #349AD5 (client),
//! then one more &nbsp;; lines 15 px apart. Log lines keep rustudio's
//! stored form ("[Server] msg  —  Path.To.Script:12", which the harnesses
//! read); this only draws them.

use egui::{Color32, FontId, RichText, Sense, Vec2};

use crate::app::{Editor, Level, LogLine};
use rustudio_engine::runtime::{error_origin, STACK_MARK};

#[allow(dead_code)]
pub const PRINT: Color32 = Color32::from_rgb(188, 190, 200);
#[allow(dead_code)]
pub const WARN: Color32 = Color32::from_rgb(245, 118, 48);
#[allow(dead_code)]
pub const ERROR: Color32 = Color32::from_rgb(231, 87, 80);
#[allow(dead_code)]
pub const INFO: Color32 = Color32::from_rgb(143, 180, 255);
#[allow(dead_code)]
pub const SERVER_BAR: Color32 = Color32::from_rgb(0, 204, 103);
#[allow(dead_code)]
pub const CLIENT_BAR: Color32 = Color32::from_rgb(52, 154, 213);
const LINE_H: f32 = 15.0;

/// Studio Settings > Output > Output Font: its size (10 pt = 13 px, with
/// LINE_H rows), and the row height that goes with it.
fn mono_px() -> f32 {
    crate::studio_settings::font_px("Studio", "Output Font")
}

pub(crate) fn line_h() -> f32 {
    (LINE_H * mono_px() / 13.0).round()
}

fn mono_font() -> FontId {
    FontId::monospace(mono_px())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Print,
    Info,
    Warn,
    Error,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Context {
    None,
    Server,
    Client,
}

/// One stored line taken apart the way Studio shows it.
pub struct Shown<'a> {
    pub kind: Kind,
    pub context: Context,
    pub message: &'a str,
    /// "Script:line" (the last part of the source path), when there is one.
    pub source: Option<String>,
    /// Full `(script_path, line)` when known, used for click-to-jump.
    pub source_full: Option<(String, u32)>,
}

/// A clickable script reference span in a rendered output line (char offsets).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptLink {
    pub start_char: usize,
    pub end_char: usize,
    pub script: String,
    pub line: u32,
}

fn parse_path_line(loc: &str) -> Option<(String, u32)> {
    let (path, line_str) = loc.rsplit_once(':')?;
    let path = path.trim();
    if path.is_empty() || !line_str.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let line: u32 = line_str.parse().ok()?;
    (line >= 1).then(|| (path.to_string(), line))
}

fn short_loc(loc: &str) -> String {
    // "Players.Player.PlayerScripts.Client.MapPreload:30" → "MapPreload:30"
    let (path, line) = match loc.rsplit_once(':') {
        Some((p, n)) if n.chars().all(|c| c.is_ascii_digit()) => (p, Some(n)),
        _ => (loc, None),
    };
    let short = path.rsplit('.').next().unwrap_or(path);
    match line {
        Some(n) => format!("{short}:{n}"),
        None => short.to_string(),
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_valid_script_path(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    s.split('.').all(|seg| {
        let b = seg.as_bytes();
        !b.is_empty() && is_ident_start(b[0]) && b.iter().all(|&c| is_ident_char(c))
    })
}

/// Scans `text` for clickable `ScriptName:Line`, `Path.To.Script:Line`, and
/// `Script 'Path.To.Script', Line N` references, returning spans as
/// `(byte_start, byte_end, script_path, line)`.
fn scan_script_refs_bytes(text: &str) -> Vec<(usize, usize, String, u32)> {
    let mut out: Vec<(usize, usize, String, u32)> = Vec::new();
    let bytes = text.as_bytes();

    // Pattern 1: `'Path.To.Script', Line 123` (Roblox stack frames)
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\'' {
            if let Some(rel_end) = text[i + 1..].find('\'') {
                let q_end = i + 1 + rel_end;
                let path = &text[i + 1..q_end];
                let after = &text[q_end + 1..];
                if let Some(rest) = after.strip_prefix(", Line ") {
                    let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
                    if digits_len > 0 && !path.is_empty() {
                        if let Ok(line) = rest[..digits_len].parse::<u32>() {
                            if line >= 1 {
                                let span_end = q_end + 1 + ", Line ".len() + digits_len;
                                out.push((i, span_end, path.to_string(), line));
                                i = span_end;
                                continue;
                            }
                        }
                    }
                }
            }
        }
        i += 1;
    }

    // Pattern 2: `Path.To.Script:Line` or `ScriptName:Line`
    let mut colon = 0;
    while colon < bytes.len() {
        if bytes[colon] == b':' {
            // Digits immediately after ':'
            let mut end = colon + 1;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            let valid_after = end > colon + 1
                && !(end < bytes.len() && bytes[end] == b':' && bytes.get(end + 1).is_some_and(|b| b.is_ascii_digit()))
                && !bytes.get(end).is_some_and(|&b| is_ident_char(b));
            if valid_after {
                // Walk backwards across identifier segments separated by '.'
                let mut start = colon;
                while start > 0 && (is_ident_char(bytes[start - 1]) || bytes[start - 1] == b'.') {
                    start -= 1;
                }
                // Trim leading dots
                while start < colon && bytes[start] == b'.' {
                    start += 1;
                }
                let boundary_ok = start == 0 || !matches!(bytes[start - 1], b'/' | b':');
                let candidate = &text[start..colon];
                if boundary_ok && is_valid_script_path(candidate) {
                    if let Ok(line) = text[colon + 1..end].parse::<u32>() {
                        if line >= 1 {
                            let overlaps = out.iter().any(|(a, b, _, _)| start < *b && end > *a);
                            if !overlaps {
                                out.push((start, end, candidate.to_string(), line));
                            }
                        }
                    }
                }
                colon = end;
                continue;
            }
        }
        colon += 1;
    }

    out.sort_by_key(|(a, _, _, _)| *a);
    out
}

pub fn parse(l: &LogLine) -> Shown<'_> {
    let mut t = l.text.as_str();
    let context = if let Some(rest) = t.strip_prefix("[Server] ") {
        t = rest;
        Context::Server
    } else if let Some(rest) = t.strip_prefix("[Client] ") {
        t = rest;
        Context::Client
    } else {
        Context::None
    };
    // Stack lines: blue, without the context bar (as Studio draws them).
    let (t, stack) = match t.strip_prefix(STACK_MARK) {
        Some(rest) => (rest, true),
        None => (t, false),
    };
    let (message, source, source_full) = match t.rsplit_once("  —  ") {
        Some((m, loc)) => (m, Some(short_loc(loc)), parse_path_line(loc)),
        // An error names its script in front: "Full.Name:3: boom - Name:3".
        None if l.level == Level::Error => match error_origin(t) {
            Some((p, n)) => (t, Some(short_loc(&format!("{p}:{n}"))), Some((p.to_string(), n))),
            None => (t, None, None),
        },
        None => (t, None, None),
    };
    if stack {
        return Shown { kind: Kind::Info, context: Context::None, message, source, source_full };
    }
    // Script output (from a side, or with a source) prints in the normal
    // colour; rustudio's own lines are Studio's blue info lines.
    let kind = match l.level {
        Level::Warn => Kind::Warn,
        Level::Error => Kind::Error,
        Level::Info if context != Context::None || source.is_some() => Kind::Print,
        Level::Info => Kind::Info,
    };
    Shown { kind, context, message, source, source_full }
}

/// The run of same-kind characters (word chars, spaces, or one other mark)
/// around `c` on line `c.0`.
fn word_at(text: &str, c: TextPos) -> (TextPos, TextPos) {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return (c, c);
    }
    let class = |ch: char| {
        if ch.is_alphanumeric() || ch == '_' {
            0
        } else if ch == '\n' {
            3
        } else if ch.is_whitespace() {
            1
        } else {
            2
        }
    };
    let mut at = c.1.min(chars.len() - 1);
    // Past the end of a line: the word just before it.
    if class(chars[at]) == 3 && at > 0 && class(chars[at - 1]) != 3 {
        at -= 1;
    }
    let k = class(chars[at]);
    if k >= 2 {
        return ((c.0, at), (c.0, at + 1));
    }
    let mut a = at;
    while a > 0 && class(chars[a - 1]) == k {
        a -= 1;
    }
    let mut b = at + 1;
    while b < chars.len() && class(chars[b]) == k {
        b += 1;
    }
    ((c.0, a), (c.0, b))
}

/// The line of a (maybe multi-line) message around `c`, its break included
/// when one follows.
fn line_at(text: &str, c: TextPos) -> (TextPos, TextPos) {
    let mut start = 0;
    for seg in text.split('\n') {
        let end = start + seg.chars().count();
        if c.1 <= end {
            let n = text.chars().count();
            return ((c.0, start), (c.0, (end + 1).min(n)));
        }
        start = end + 1;
    }
    ((c.0, 0), (c.0, text.chars().count()))
}

pub fn kind_color(k: Kind) -> Color32 {
    let pal = crate::studio_ui::theme::current();
    match k {
        Kind::Print => pal.output_print,
        Kind::Info => pal.output_info,
        Kind::Warn => pal.output_warn,
        Kind::Error => pal.output_error,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MessageFilter {
    All,
    Output,
    Info,
    Warnings,
    Errors,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ContextFilter {
    All,
    Server,
    Client,
}

/// A place in the output: (log line index, char in the line as shown).
pub type TextPos = (usize, usize);

/// Text selected across Output lines, as a text editor's: the whole log is
/// one selectable text (click / double / triple + drag, Ctrl+A, Ctrl+C).
#[derive(Default)]
pub struct OutputSelection {
    /// Where the selection started and where it ends now (either order).
    pub anchor: TextPos,
    pub head: TextPos,
    /// Mouse held after a press in the panel: 1 chars, 2 words, 3 lines,
    /// with the word / line first picked.
    drag: Option<(u8, TextPos, TextPos)>,
    /// Quick presses near one spot: time, place, count (1..=3).
    press: Option<(f64, egui::Pos2, u8)>,
}

pub struct OutputState {
    pub messages: MessageFilter,
    pub contexts: ContextFilter,
    pub show_output: bool,
    pub show_info: bool,
    pub show_warn: bool,
    pub show_error: bool,
    pub filter: String,
    pub show_timestamp: bool,
    pub show_context: bool,
    pub show_source: bool,
    pub collapse_duplicates: bool,
    pub pending_jump: Option<(String, u32)>,
    pub sel: OutputSelection,
    rows: OutputRows,
    galley_cache: OutputGalleyCache,
    pub(crate) log_generation: u64,
    copied_until: Option<f64>,
}

#[derive(Default)]
struct OutputGalleyCache {
    key: (u64, u32, u8, [u8; 4]),
    entries: std::collections::HashMap<usize, (std::sync::Arc<egui::Galley>, Vec<ScriptLink>)>,
}

#[derive(Default)]
struct OutputRows {
    filter: Option<(MessageFilter, ContextFilter, u8, String, bool)>,
    indexed: usize,
    shown: Vec<usize>,
    counts: Vec<usize>,
    tops: Vec<f32>,
    height: f32,
    row_height: f32,
    /// The widest line drawn so far (the content's width: long lines
    /// scroll sideways, as Studio's Output does).
    width: f32,
}

impl OutputRows {
    fn clear(&mut self) {
        self.indexed = 0;
        self.shown.clear();
        self.counts.clear();
        self.tops.clear();
        self.height = 0.0;
        self.width = 0.0;
    }
}

impl OutputState {
    /// The log dropped its first `n` lines: keep the selection on its text.
    pub fn log_drained(&mut self, n: usize) {
        self.rows.clear();
        self.log_generation = self.log_generation.wrapping_add(1);
        let s = &mut self.sel;
        let shift = |p: &mut TextPos| *p = if p.0 >= n { (p.0 - n, p.1) } else { (0, 0) };
        shift(&mut s.anchor);
        shift(&mut s.head);
        s.drag = None;
    }
    pub fn log_cleared(&mut self) {
        self.rows.clear();
        self.log_generation = self.log_generation.wrapping_add(1);
        self.copied_until = None;
        let s = &mut self.sel;
        s.anchor = (0, 0);
        s.head = (0, 0);
        s.drag = None;
    }
}

impl Default for OutputState {
    fn default() -> Self {
        OutputState {
            messages: MessageFilter::All,
            contexts: ContextFilter::All,
            show_output: true,
            show_info: true,
            show_warn: true,
            show_error: true,
            filter: String::new(),
            show_timestamp: false,
            show_context: false,
            show_source: true,
            collapse_duplicates: false,
            pending_jump: None,
            sel: OutputSelection::default(),
            rows: OutputRows::default(),
            galley_cache: OutputGalleyCache::default(),
            log_generation: 0,
            copied_until: None,
        }
    }
}

fn wanted(st: &OutputState, filter: &str, s: &Shown, l: &LogLine) -> bool {
    let box_ok = match s.kind {
        Kind::Print => st.show_output,
        Kind::Info => st.show_info,
        Kind::Warn => st.show_warn,
        Kind::Error => st.show_error,
    };
    let kind_ok = box_ok && match st.messages {
        MessageFilter::All => true,
        MessageFilter::Output => s.kind == Kind::Print,
        MessageFilter::Info => s.kind == Kind::Info,
        MessageFilter::Warnings => s.kind == Kind::Warn,
        MessageFilter::Errors => s.kind == Kind::Error,
    };
    let ctx_ok = match st.contexts {
        ContextFilter::All => true,
        ContextFilter::Server => s.context == Context::Server,
        ContextFilter::Client => s.context == Context::Client,
    };
    let text_ok = filter.is_empty() || l.text.to_lowercase().contains(filter);
    kind_ok && ctx_ok && text_ok
}

fn has_visible_output(st: &OutputState, lines: &[LogLine]) -> bool {
    let filter = st.filter.to_lowercase();
    lines.iter().any(|line| {
        let shown = parse(line);
        wanted(st, &filter, &shown, line)
    })
}

/// Formats all currently visible/filtered output lines in chronological order,
/// applying timestamp, context, source, and duplicate-collapse settings.
pub fn format_all_visible_output(st: &OutputState, lines: &[LogLine]) -> String {
    let filter = st.filter.to_lowercase();
    let mut visible: Vec<(&LogLine, Shown<'_>, usize)> = Vec::new();
    for line in lines {
        let shown = parse(line);
        if !wanted(st, &filter, &shown, line) {
            continue;
        }
        if st.collapse_duplicates {
            if let Some((prev, _, count)) = visible.last_mut() {
                if prev.level == line.level && prev.text == line.text {
                    *count += 1;
                    continue;
                }
            }
        }
        visible.push((line, shown, 1));
    }

    let mut out = String::new();
    for (idx, (line, shown, count)) in visible.into_iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if count > 1 {
            out.push_str(&format!("[x{count}] "));
        }
        if st.show_timestamp {
            out.push_str(&line.at);
            out.push_str("  ");
        }
        if st.show_context && shown.context != Context::None {
            let ctx = if shown.context == Context::Server { "Server" } else { "Client" };
            out.push_str(ctx);
            out.push_str(" - ");
        }
        out.push_str(shown.message);
        if st.show_source {
            if let Some(src) = &shown.source {
                out.push_str(" - ");
                out.push_str(src);
            }
        }
    }
    out
}

/// The line as one LayoutJob in Studio's colours (bold for warnings / errors),
/// together with clickable script-reference spans (in char offsets).
pub fn line_job_with_links(st: &OutputState, l: &LogLine, s: &Shown) -> (egui::text::LayoutJob, Vec<ScriptLink>) {
    let pal = crate::studio_ui::theme::current();
    let mut job = egui::text::LayoutJob::default();
    let mut links = Vec::new();
    let mut char_offset = 0usize;
    let mono = mono_font();
    let plain = |c: Color32| egui::TextFormat { font_id: mono.clone(), color: c, line_height: Some(line_h()), ..Default::default() };
    if st.show_timestamp {
        let ts = format!("{}  ", l.at);
        char_offset += ts.chars().count();
        job.append(&ts, 0.0, plain(pal.text_dim));
    }
    if st.show_context && s.context != Context::None {
        let c = if s.context == Context::Server { "Server" } else { "Client" };
        let ctx_s = format!("{c} - ");
        char_offset += ctx_s.chars().count();
        job.append(&ctx_s, 0.0, plain(pal.text_dim));
    }
    let mut fmt = plain(kind_color(s.kind));
    if matches!(s.kind, Kind::Warn | Kind::Error) {
        // (Studio draws them bold; egui's monospace has no bold face, so a
        // heavier look comes from the "bold" family when it is installed)
        fmt.font_id = FontId::new(mono_px(), egui::FontFamily::Name("mono-bold".into()));
    }
    let msg_refs = scan_script_refs_bytes(s.message);
    if msg_refs.is_empty() {
        char_offset += s.message.chars().count();
        job.append(s.message, 0.0, fmt);
    } else {
        let mut cursor = 0usize;
        for (a, b, script, line) in msg_refs {
            if a > cursor {
                let seg = &s.message[cursor..a];
                char_offset += seg.chars().count();
                job.append(seg, 0.0, fmt.clone());
            }
            let link_text = &s.message[a..b];
            let link_chars = link_text.chars().count();
            let mut link_fmt = fmt.clone();
            link_fmt.underline = egui::Stroke::new(1.0, link_fmt.color);
            job.append(link_text, 0.0, link_fmt);
            links.push(ScriptLink {
                start_char: char_offset,
                end_char: char_offset + link_chars,
                script,
                line,
            });
            char_offset += link_chars;
            cursor = b;
        }
        if cursor < s.message.len() {
            let tail = &s.message[cursor..];
            char_offset += tail.chars().count();
            job.append(tail, 0.0, fmt);
        }
    }
    if st.show_source {
        if let Some(src) = &s.source {
            job.append(" - ", 0.0, plain(pal.text_dim));
            char_offset += 3;
            let src_target = s.source_full.clone().or_else(|| parse_path_line(src));
            if let Some((script, line)) = src_target {
                let src_chars = src.chars().count();
                let mut src_fmt = plain(pal.output_info);
                src_fmt.underline = egui::Stroke::new(1.0, pal.output_info);
                job.append(src, 0.0, src_fmt);
                links.push(ScriptLink {
                    start_char: char_offset,
                    end_char: char_offset + src_chars,
                    script,
                    line,
                });
            } else {
                job.append(src, 0.0, plain(pal.text_dim));
            }
        }
    }
    (job, links)
}

/// The line as one LayoutJob in Studio's colours (bold for warnings / errors).
pub fn line_job(st: &OutputState, l: &LogLine, s: &Shown) -> egui::text::LayoutJob {
    line_job_with_links(st, l, s).0
}

impl Editor {
    pub fn output_ui(&mut self, ui: &mut egui::Ui) {
        let _p = rustudio_core::bench::scope("output_build");
        self.ui_rects.insert("output.panel", ui.max_rect());
        self.flush_output_changes();
        let pal = crate::studio_ui::theme::current();
        let st = &mut self.output_view;
        egui::Frame::new()
            .fill(pal.bar)
            .stroke(egui::Stroke::new(1.0, pal.border))
            .corner_radius(5.0)
            .inner_margin(egui::Margin::symmetric(5, 3))
            .show(ui, |ui| {
                let avail_w = ui.available_width();
                let narrow = avail_w < 360.0;
                let combo_w = if narrow {
                    ((avail_w - 8.0) * 0.5).clamp(68.0, 96.0)
                } else if avail_w < 440.0 {
                    82.0
                } else {
                    96.0
                };

                let show_combos = |ui: &mut egui::Ui, st: &mut OutputState| {
                    egui::ComboBox::from_id_salt("out_messages")
                        .width(combo_w)
                        .selected_text(match st.messages {
                            MessageFilter::All => "All Messages",
                            MessageFilter::Output => "Output",
                            MessageFilter::Info => "Info",
                            MessageFilter::Warnings => "Warnings",
                            MessageFilter::Errors => "Errors",
                        })
                        .show_ui(ui, |ui| {
                            for (v, n) in [
                                (MessageFilter::All, "All Messages"),
                                (MessageFilter::Output, "Output"),
                                (MessageFilter::Info, "Info"),
                                (MessageFilter::Warnings, "Warnings"),
                                (MessageFilter::Errors, "Errors"),
                            ] {
                                ui.selectable_value(&mut st.messages, v, n);
                            }
                        });
                    egui::ComboBox::from_id_salt("out_contexts")
                        .width(combo_w)
                        .selected_text(match st.contexts {
                            ContextFilter::All => "All Contexts",
                            ContextFilter::Server => "Server",
                            ContextFilter::Client => "Client",
                        })
                        .show_ui(ui, |ui| {
                            for (v, n) in [
                                (ContextFilter::All, "All Contexts"),
                                (ContextFilter::Server, "Server"),
                                (ContextFilter::Client, "Client"),
                            ] {
                                ui.selectable_value(&mut st.contexts, v, n);
                            }
                        });
                };

                let mut cleared = false;
                let mut copy_all = false;
                let has_visible = has_visible_output(st, &self.game.log);
                let mut show_filter_and_actions = |ui: &mut egui::Ui, st: &mut OutputState| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let more = ui
                            .add(egui::Button::new(String::default()).min_size(Vec2::new(24.0, 20.0)))
                            .on_hover_text("Output Settings");
                        rustudio_engine::ti::paint(ui.painter(), more.rect.shrink(2.0), "settings", pal.text);
                        egui::Popup::menu(&more)
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                            .show(|ui| {
                                if ui.checkbox(&mut st.show_timestamp, "Show Timestamp").changed() {
                                    st.log_generation = st.log_generation.wrapping_add(1);
                                }
                                if ui.checkbox(&mut st.show_context, "Show Context").changed() {
                                    st.log_generation = st.log_generation.wrapping_add(1);
                                }
                                if ui.checkbox(&mut st.show_source, "Show Source").changed() {
                                    st.log_generation = st.log_generation.wrapping_add(1);
                                }
                                if ui.checkbox(&mut st.collapse_duplicates, "Collapse Duplicates").changed() {
                                    st.log_generation = st.log_generation.wrapping_add(1);
                                }
                                // Studio Settings > Output > Clear Output On Start (the same setting).
                                let mut clear = crate::studio_settings::flag("Studio", "Clear Output On Start", true);
                                if ui.checkbox(&mut clear, "Clear On Play").changed() {
                                    crate::studio_settings::set(
                                        "Studio",
                                        "Clear Output On Start",
                                        crate::studio_settings::Val::Bool(clear),
                                    );
                                }
                                if let Some(path) = rustudio_core::diagnostics::path() {
                                    if ui.button("Copy Diagnostic Log Path").clicked() {
                                        ui.ctx().copy_text(path.display().to_string());
                                    }
                                }
                            });
                        let clear = ui
                            .add(egui::Button::new(String::default()).min_size(Vec2::new(24.0, 20.0)))
                            .on_hover_text("Clear Output");
                        rustudio_engine::ti::paint(ui.painter(), clear.rect.shrink(2.0), "trash", pal.text);
                        if clear.clicked() {
                            cleared = true;
                        }
                        let now = ui.input(|i| i.time);
                        let copied_recently = st.copied_until.is_some_and(|until| now < until);
                        if copied_recently {
                            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                        } else {
                            st.copied_until = None;
                        }
                        let copy_label = if copied_recently {
                            RichText::new("Copied!").small().color(pal.success)
                        } else {
                            RichText::new("Copy All").small()
                        };
                        let copy_btn = ui
                            .add_enabled(
                                has_visible,
                                egui::Button::new(copy_label).min_size(Vec2::new(56.0, 20.0)),
                            )
                            .on_hover_text("Copy All Visible Output");
                        if copy_btn.clicked() {
                            copy_all = true;
                        }
                        let filter_w = (ui.available_width() - 4.0).clamp(60.0, 220.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut st.filter)
                                .hint_text("Filter...")
                                .desired_width(filter_w),
                        );
                    });
                };

                if narrow {
                    egui::ScrollArea::horizontal()
                        .id_salt("out_toolbar_combos")
                        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                show_combos(ui, st);
                                ui.checkbox(&mut st.show_output, RichText::new("Output").small().color(pal.output_print));
                                ui.checkbox(&mut st.show_info, RichText::new("Info").small().color(pal.output_info));
                                ui.checkbox(&mut st.show_warn, RichText::new("Warn").small().color(pal.output_warn));
                                ui.checkbox(&mut st.show_error, RichText::new("Error").small().color(pal.output_error));
                            });
                        });
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        show_filter_and_actions(ui, st);
                    });
                } else {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        show_combos(ui, st);
                        ui.checkbox(&mut st.show_output, RichText::new("Output").small().color(pal.output_print));
                        ui.checkbox(&mut st.show_info, RichText::new("Info").small().color(pal.output_info));
                        ui.checkbox(&mut st.show_warn, RichText::new("Warn").small().color(pal.output_warn));
                        ui.checkbox(&mut st.show_error, RichText::new("Error").small().color(pal.output_error));
                        show_filter_and_actions(ui, st);
                    });
                }
                if cleared {
                    self.game.log.clear();
                    st.log_cleared();
                } else if copy_all {
                    let text = format_all_visible_output(st, &self.game.log);
                    if !text.is_empty() {
                        ui.ctx().copy_text(text);
                        st.copied_until = Some(ui.input(|i| i.time) + 1.5);
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                    }
                }
            });
        ui.add_space(2.0);
        self.hud.output_lines = log_view(ui, &mut self.output_view, &self.game.log);
        if let Some((script_ref, line)) = self.output_view.pending_jump.take() {
            self.jump_to_output_script(&script_ref, line);
        }
        let _ = RichText::new("");
    }

    fn jump_to_output_script(&mut self, script_ref: &str, line: u32) {
        let root = self.game.doc.dom.root_ref();
        let short_name = script_ref.rsplit('.').next().unwrap_or(script_ref);
        let suffix = format!(".{script_ref}");
        let mut exact = None;
        let mut by_suffix = None;
        let mut by_name = None;

        for inst in self.game.doc.dom.descendants() {
            if !matches!(inst.class.as_str(), "Script" | "LocalScript" | "ModuleScript") {
                continue;
            }
            let r = inst.referent();
            let mut parts = Vec::new();
            let mut cur = r;
            while let Some(node) = self.game.doc.dom.get_by_ref(cur) {
                if cur == root {
                    break;
                }
                parts.push(node.name.as_str());
                cur = node.parent();
            }
            parts.reverse();
            let full = parts.join(".");
            if full == script_ref {
                exact = Some(r);
                break;
            }
            if by_suffix.is_none()
                && (full.ends_with(&suffix) || script_ref.ends_with(&format!(".{full}")))
            {
                by_suffix = Some(r);
            }
            if by_name.is_none() && inst.name == short_name {
                by_name = Some(r);
            }
        }

        if let Some(r) = exact.or(by_suffix).or(by_name) {
            self.scripts.goto.insert(r, line as usize);
            self.open_script.push(r);
        }
    }
}

/// The lines, drawn and selectable as one text; returns how many were drawn.
pub fn log_view(ui: &mut egui::Ui, st: &mut OutputState, log: &[LogLine]) -> usize {
    let row_height = line_h();
    let mut index = std::mem::take(&mut st.rows);
    let mask = u8::from(st.show_output) | (u8::from(st.show_info) << 1) | (u8::from(st.show_warn) << 2) | (u8::from(st.show_error) << 3);
    let same_filter = index.filter.as_ref().is_some_and(|(messages, contexts, m, text, collapse)| {
        *messages == st.messages && *m == mask
            && *contexts == st.contexts
            && *text == st.filter
            && *collapse == st.collapse_duplicates
    });
    if !same_filter || index.indexed > log.len() || index.row_height != row_height {
        index.clear();
        index.filter = Some((st.messages, st.contexts, mask, st.filter.clone(), st.collapse_duplicates));
    }
    index.row_height = row_height;
    index.tops.pop();
    if index.indexed < log.len() {
        // Appends only inspect new messages. Clearing or draining the log
        // invalidates the index, as do the filters and Output Font.
        let filter = st.filter.to_lowercase();
        let unfiltered = st.messages == MessageFilter::All && st.contexts == ContextFilter::All && filter.is_empty();
        for (i, line) in log.iter().enumerate().skip(index.indexed) {
            if unfiltered || wanted(st, &filter, &parse(line), line) {
                if st.collapse_duplicates {
                    if let Some(&prev_i) = index.shown.last() {
                        if log[prev_i].level == line.level && log[prev_i].text == line.text {
                            if let Some(c) = index.counts.last_mut() {
                                *c += 1;
                            }
                            continue;
                        }
                    }
                }
                index.shown.push(i);
                index.counts.push(1);
                index.tops.push(index.height);
                index.height += row_height * (line.text.matches('\n').count() + 1) as f32;
            }
        }
        index.indexed = log.len();
    }
    index.tops.push(index.height);
    let (shown, counts, tops) = (&index.shown, &index.counts, &index.tops);
    let text_of = |st: &OutputState, i: usize| line_job(st, &log[i], &parse(&log[i])).text;
    let id = egui::Id::new("output_text");
    let mut drawn = 0;
    let mut widest = index.width;
    egui::ScrollArea::both()
        .auto_shrink([false, false])
        .scroll_source(egui::scroll_area::ScrollSource { drag: if cfg!(target_os = "android") { egui::scroll_area::DragScroll::Never } else { egui::scroll_area::DragScroll::OnTouch }, ..Default::default() })
        .stick_to_bottom(true)
        .show_viewport(ui, |ui, viewport| {
            let total = *tops.last().unwrap_or(&0.0);
            let (content, _) = ui.allocate_exact_size(Vec2::new(ui.available_width().max(widest), total), Sense::hover());
            let view = ui.clip_rect();
            // Under the lines (they only sense hover), above nothing: the
            // scroll bar is added after and stays on top.
            let resp = ui.interact(view, id, Sense::click_and_drag());
            let first = tops.partition_point(|&t| t <= viewport.min.y).saturating_sub(1);
            let last = tops.partition_point(|&t| t < viewport.max.y).min(shown.len());
            let pal = crate::studio_ui::theme::current();
            let px = mono_px();
            let badge_font = FontId::monospace((px - 1.5).max(9.0));
            let flags_mask = u8::from(st.show_timestamp)
                | (u8::from(st.show_context) << 1)
                | (u8::from(st.show_source) << 2);
            let cache_key = (st.log_generation, px.to_bits(), flags_mask, pal.output_print.to_array());
            if st.galley_cache.key != cache_key {
                st.galley_cache.key = cache_key;
                st.galley_cache.entries.clear();
            }
            let space = ui.fonts_mut(|f| f.glyph_width(&mono_font(), ' '));
            let mut rows = Vec::new();
            for k in first..last {
                let i = shown[k];
                let count = counts.get(k).copied().unwrap_or(1);
                let l = &log[i];
                let s = parse(l);
                let (galley, links) = if let Some((g, ln)) = st.galley_cache.entries.get(&i) {
                    (g.clone(), ln.clone())
                } else {
                    let (job, ln) = line_job_with_links(st, l, &s);
                    let g = ui.fonts_mut(|f| f.layout_job(job));
                    if st.galley_cache.entries.len() >= 512 {
                        st.galley_cache.entries.clear();
                    }
                    st.galley_cache.entries.insert(i, (g.clone(), ln.clone()));
                    (g, ln)
                };
                let top = content.min.y + tops[k];
                let bar = egui::Rect::from_min_size(egui::pos2(content.min.x, top), Vec2::new(space, row_height));
                let bar_color = match s.context {
                    Context::Server => Some(pal.success),
                    Context::Client => Some(pal.info),
                    Context::None => None,
                };
                if let Some(c) = bar_color {
                    ui.painter().rect_filled(bar, 0.0, c);
                }
                let slot = ui.painter().add(egui::Shape::Noop);
                let mut text_x = content.min.x + 2.0 * space + 2.0 * ui.spacing().item_spacing.x;
                if count > 1 {
                    let badge_text = format!("x{count}");
                    let badge_font = badge_font.clone();
                    let badge_galley = ui.fonts_mut(|f| f.layout_no_wrap(badge_text, badge_font, pal.text_on_accent));
                    let badge_size = Vec2::new(badge_galley.size().x + 8.0, (row_height - 2.0).max(11.0));
                    let badge_rect = egui::Rect::from_min_size(
                        egui::pos2(text_x, top + (row_height - badge_size.y) * 0.5),
                        badge_size,
                    );
                    ui.painter().rect_filled(badge_rect, badge_size.y * 0.5, pal.accent);
                    ui.painter().galley(
                        egui::pos2(badge_rect.min.x + 4.0, badge_rect.center().y - badge_galley.size().y * 0.5),
                        badge_galley,
                        pal.text_on_accent,
                    );
                    text_x = badge_rect.max.x + space;
                }
                let pos = egui::pos2(text_x, top);
                ui.painter().galley(pos, galley.clone(), pal.output_print);
                widest = widest.max(pos.x - content.min.x + galley.size().x + space);
                rows.push((i, tops[k + 1] - tops[k], top, pos, galley, slot, space, links));
                drawn += 1;
            }

            // Pointer → (line, char) on the lines drawn this frame;
            // above / below them clamps to the first / last.
            let at = |p: egui::Pos2| -> Option<TextPos> {
                let (first, last) = (rows.first()?, rows.last()?);
                if p.y < first.2 {
                    return Some((first.0, 0));
                }
                let row = rows.iter().rev().find(|r| p.y >= r.2).unwrap_or(last);
                if p.y >= row.2 + row.1 && std::ptr::eq(row, last) {
                    return Some((row.0, row.4.text().chars().count()));
                }
                let c = row.4.cursor_from_pos(p - row.3).index.0;
                Some((row.0, c))
            };
            let (pressed, released, down, ptr, now, shift) = ui.input(|i| {
                (
                    i.pointer.primary_pressed(),
                    i.pointer.primary_released(),
                    i.pointer.primary_down(),
                    i.pointer.interact_pos(),
                    i.time,
                    i.modifiers.shift,
                )
            });
            let link_at = |p: egui::Pos2| -> Option<(String, u32)> {
                let row = rows.iter().find(|r| p.y >= r.2 && p.y < r.2 + r.1)?;
                if p.x < row.3.x || p.x > row.3.x + row.4.size().x {
                    return None;
                }
                let c = row.4.cursor_from_pos(p - row.3).index.0;
                row.7
                    .iter()
                    .find(|lnk| c >= lnk.start_char && c < lnk.end_char)
                    .map(|lnk| (lnk.script.clone(), lnk.line))
            };
            let hovered_link = if resp.hovered() {
                ptr.and_then(|p| link_at(p))
            } else {
                None
            };
            if resp.hovered() {
                if hovered_link.is_some() {
                    ui.set_cursor_icon(egui::CursorIcon::PointingHand);
                } else {
                    ui.set_cursor_icon(egui::CursorIcon::Text);
                }
            }
            let text_on = |line: usize| rows.iter().find(|r| r.0 == line).map(|r| r.4.text().to_string());
            let sel = &mut st.sel;
            let hit = ptr.and_then(|p| at(p).map(|c| (p, c)));
            if let (true, Some((p, c))) = (pressed && resp.hovered(), hit) {
                ui.memory_mut(|m| m.request_focus(id));
                let count = match sel.press {
                    Some((t, q, n)) if now - t < 0.4 && q.distance(p) < 6.0 => n % 3 + 1,
                    _ => 1,
                };
                sel.press = Some((now, p, count));
                let text = text_on(c.0).unwrap_or_default();
                let (a, b) = match count {
                    1 if shift => (sel.anchor, c),
                    1 => (c, c),
                    2 => word_at(&text, c),
                    _ => line_at(&text, c),
                };
                sel.anchor = a;
                sel.head = b;
                sel.drag = Some((count, a, b));
                if count == 1 && shift {
                    sel.drag = Some((1, a, a));
                }
            } else if let (true, Some((mode, a, b)), Some((p, c))) = (down, sel.drag, hit) {
                // Dragging: grow by chars, words or lines from the press.
                let (h0, h1) = match mode {
                    1 => (c, c),
                    2 => word_at(&text_on(c.0).unwrap_or_default(), c),
                    _ => line_at(&text_on(c.0).unwrap_or_default(), c),
                };
                (sel.anchor, sel.head) = if mode == 1 {
                    (a, c)
                } else if h0 < a {
                    (b, h0)
                } else {
                    (a, h1.max(b))
                };
                // Past the top / bottom edge: scroll along.
                let dy = if p.y < view.top() {
                    view.top() - p.y
                } else if p.y > view.bottom() {
                    view.bottom() - p.y
                } else {
                    0.0
                };
                if dy != 0.0 {
                    ui.scroll_with_delta(Vec2::new(0.0, dy.clamp(-row_height * 2.0, row_height * 2.0)));
                    ui.ctx().request_repaint();
                }
            }
            if released && resp.hovered() && sel.anchor == sel.head {
                if sel.press.is_some_and(|(_, _, n)| n == 1) {
                    if let Some(target) = hovered_link {
                        st.pending_jump = Some(target);
                    }
                }
            }
            if !down {
                sel.drag = None;
            }
            // Clicking anywhere else gives the keyboard back.
            if ui.input(|i| i.pointer.any_pressed()) && !resp.hovered() && ui.memory(|m| m.has_focus(id)) {
                ui.memory_mut(|m| m.surrender_focus(id));
            }

            // Paint the selection under each drawn line.
            let (lo, hi) = if sel.anchor <= sel.head { (sel.anchor, sel.head) } else { (sel.head, sel.anchor) };
            if lo != hi {
                let fill = ui.visuals().selection.bg_fill;
                for (i, _, top, pos, galley, slot, space, _) in &rows {
                    if *i < lo.0 || *i > hi.0 {
                        continue;
                    }
                    let n = galley.text().chars().count();
                    let a = if *i == lo.0 { lo.1.min(n) } else { 0 };
                    let b = if *i == hi.0 { hi.1.min(n) } else { n };
                    let x = |c: usize| pos.x + galley.pos_from_cursor(egui::text::CCursor::new(c)).min.x;
                    // One rect per line of the message; a selection running on
                    // past a line covers its line break too.
                    let mut shapes = Vec::new();
                    let mut start = 0;
                    for (k, seg) in galley.text().split('\n').enumerate() {
                        let len = seg.chars().count();
                        let (sa, sb) = (a.max(start), b.min(start + len));
                        let runs_on = b > start + len && (start + len < n || *i < hi.0);
                        if sa <= sb && (sa < sb || runs_on) {
                            let y = top + row_height * k as f32;
                            let end = x(sb) + if runs_on { *space } else { 0.0 };
                            let r = egui::Rect::from_min_max(egui::pos2(x(sa), y), egui::pos2(end, y + row_height));
                            shapes.push(egui::Shape::rect_filled(r, 0.0, fill));
                        }
                        start += len + 1;
                    }
                    ui.painter().set(*slot, egui::Shape::Vec(shapes));
                }
            }
        });

    // Keys while the Output has the keyboard: Ctrl+A, Ctrl+C, Esc.
    if ui.memory(|m| m.has_focus(id)) {
        let (all, copy, esc) = ui.input_mut(|i| {
            (
                i.consume_shortcut(&egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::A)),
                i.events.iter().any(|e| matches!(e, egui::Event::Copy | egui::Event::Cut)),
                i.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
            )
        });
        if let (true, Some(&f), Some(&l)) = (all, shown.first(), shown.last()) {
            st.sel.anchor = (f, 0);
            st.sel.head = (l, text_of(st, l).chars().count());
        }
        if esc {
            st.sel.head = st.sel.anchor;
        }
        if copy {
            let (lo, hi) = if st.sel.anchor <= st.sel.head { (st.sel.anchor, st.sel.head) } else { (st.sel.head, st.sel.anchor) };
            if lo != hi {
                let mut out = String::new();
                for &i in shown.iter().filter(|&&i| i >= lo.0 && i <= hi.0) {
                    let t = text_of(st, i);
                    let n = t.chars().count();
                    let a = if i == lo.0 { lo.1.min(n) } else { 0 };
                    let b = if i == hi.0 { hi.1.min(n) } else { n };
                    if !out.is_empty() || i > lo.0 {
                        out.push('\n');
                    }
                    out.extend(t.chars().skip(a).take(b.saturating_sub(a)));
                }
                ui.ctx().copy_text(out.trim_start_matches('\n').to_string());
            }
        }
    }
    index.width = widest;
    st.rows = index;
    drawn
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(level: Level, text: &str) -> LogLine {
        LogLine { at: "20:50:23.591".into(), level, text: text.into() }
    }

    /// Lines take Studio's kinds, contexts and "Script:line" sources.
    #[test]
    fn studio_line_format() {
        let p = line(Level::Info, "[Server] hello from a script  —  ServerScriptService.RefScript:1");
        let s = parse(&p);
        assert!(s.kind == Kind::Print && s.context == Context::Server);
        assert_eq!(s.message, "hello from a script");
        assert_eq!(s.source.as_deref(), Some("RefScript:1"));
        let wl = line(Level::Warn, "[Client] careful  —  Players.Player.PlayerScripts.RefLocal:2");
        let w = parse(&wl);
        assert!(w.kind == Kind::Warn && w.context == Context::Client);
        let il = line(Level::Info, "Opened place.rbxl (39 instances)");
        let i = parse(&il);
        assert!(i.kind == Kind::Info && i.source.is_none());
        let el = line(Level::Error, "[Server] ServerScriptService.RefScript:3: boom");
        let e = parse(&el);
        assert!(e.kind == Kind::Error);
        assert_eq!(e.source.as_deref(), Some("RefScript:3"));
        let sl = line(Level::Info, &format!("[Server] {STACK_MARK}Script 'ServerScriptService.RefScript', Line 3  —  ServerScriptService.RefScript:3"));
        let k = parse(&sl);
        assert!(k.kind == Kind::Info && k.context == Context::None);
        assert_eq!(k.message, "Script 'ServerScriptService.RefScript', Line 3");
        let mut st = OutputState::default();
        let text: String = line_job(&st, &p, &s).text;
        assert_eq!(text, "hello from a script - RefScript:1");
        st.show_timestamp = true;
        assert_eq!(line_job(&st, &p, &s).text, "20:50:23.591  hello from a script - RefScript:1");
    }

    /// Drives `log_view` headless with mouse / key events.
    struct View {
        ctx: egui::Context,
        t: f64,
        st: OutputState,
        log: Vec<LogLine>,
        copied: Option<String>,
    }

    impl View {
        fn new() -> Self {
            let log = vec![
                line(Level::Info, "[Server] hello world  —  ServerScriptService.A:1"),
                line(Level::Info, "[Client] second line here  —  Players.B:2"),
                line(Level::Warn, "[Server] third warning  —  ServerScriptService.C:3"),
            ];
            let ctx = egui::Context::default();
            rustudio_engine::ti::install(&ctx);
            let mut v = View { ctx, t: 0.0, st: OutputState::default(), log, copied: None };
            v.frame(vec![]);
            v.frame(vec![]);
            v
        }
        fn frame(&mut self, events: Vec<egui::Event>) {
            let input = egui::RawInput {
                time: Some(self.t),
                events,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(800.0, 300.0))),
                ..Default::default()
            };
            let (st, log) = (&mut self.st, &self.log);
            let mut fo = self.ctx.run_ui(input, |ui| {
                log_view(ui, st, log);
            });
            fo.textures_delta.clear();
            for c in fo.platform_output.commands {
                if let egui::OutputCommand::CopyText(s) = c {
                    self.copied = Some(s);
                }
            }
            self.t += 1.0 / 60.0;
        }
        /// Screen point of char `c` on shown line `row` (monospace).
        fn at(&self, row: usize, c: usize) -> egui::Pos2 {
            let w = self.ctx.fonts_mut(|f| f.glyph_width(&mono_font(), 'x'));
            // Bar, gap, space, gap, then the text.
            let gap = self.ctx.global_style().spacing.item_spacing.x;
            egui::pos2(2.0 * w + 2.0 * gap + w * (c as f32 + 0.3), line_h() * (row as f32 + 0.5))
        }
        fn btn(&mut self, p: egui::Pos2, down: bool) {
            self.frame(vec![egui::Event::PointerButton {
                pos: p,
                button: egui::PointerButton::Primary,
                pressed: down,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        fn drag(&mut self, from: egui::Pos2, to: egui::Pos2) {
            for i in 1..=8 {
                self.frame(vec![egui::Event::PointerMoved(from + (to - from) * (i as f32 / 8.0))]);
            }
        }
        fn copy(&mut self) -> String {
            self.copied = None;
            self.frame(vec![egui::Event::Copy]);
            self.copied.clone().unwrap_or_default()
        }
    }

    #[test]
    fn select_across_lines_and_copy() {
        let mut v = View::new();
        let (p, q) = (v.at(0, 6), v.at(1, 6));
        v.frame(vec![egui::Event::PointerMoved(p)]);
        v.btn(p, true);
        v.drag(p, q);
        v.btn(q, false);
        assert_eq!(v.copy(), "world - A:1\nsecond");
    }

    #[test]
    fn double_click_word_and_drag_words() {
        let mut v = View::new();
        let p = v.at(0, 7);
        v.frame(vec![egui::Event::PointerMoved(p)]);
        v.btn(p, true);
        v.btn(p, false);
        v.btn(p, true);
        v.frame(vec![]);
        v.frame(vec![]);
        assert_eq!(v.copy(), "world");
        let q = v.at(1, 2);
        v.drag(p, q);
        v.btn(q, false);
        assert_eq!(v.copy(), "world - A:1\nsecond");
    }

    #[test]
    fn triple_click_line_and_drag_lines() {
        let mut v = View::new();
        let p = v.at(1, 3);
        v.frame(vec![egui::Event::PointerMoved(p)]);
        for _ in 0..2 {
            v.btn(p, true);
            v.btn(p, false);
        }
        v.btn(p, true);
        assert_eq!(v.copy(), "second line here - B:2");
        let q = v.at(2, 1);
        v.drag(p, q);
        v.btn(q, false);
        assert_eq!(v.copy(), "second line here - B:2\nthird warning - C:3");
    }

    #[test]
    fn ctrl_a_selects_everything() {
        let mut v = View::new();
        let p = v.at(0, 1);
        v.frame(vec![egui::Event::PointerMoved(p)]);
        v.btn(p, true);
        v.btn(p, false);
        v.frame(vec![egui::Event::Key {
            key: egui::Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        }]);
        assert_eq!(v.copy(), "hello world - A:1\nsecond line here - B:2\nthird warning - C:3");
    }

    #[test]
    fn filtered_output_indexes_appends_and_rebuilds_after_drain() {
        let mut v = View::new();
        v.st.contexts = ContextFilter::Server;
        v.frame(vec![]);
        assert_eq!(v.st.rows.shown, [0, 2]);

        v.log.push(line(Level::Warn, "[Client] hidden warning"));
        v.log.push(line(Level::Info, "[Server] extra line\ncontinued"));
        v.frame(vec![]);
        assert_eq!(v.st.rows.shown, [0, 2, 4]);
        assert_eq!(v.st.rows.height, 4.0 * v.st.rows.row_height);

        v.log.drain(..2);
        v.st.log_drained(2);
        v.frame(vec![]);
        assert_eq!(v.st.rows.shown, [0, 2]);
        assert_eq!(v.st.rows.height, 3.0 * v.st.rows.row_height);
    }

    #[test]
    fn multi_line_messages_take_their_height() {
        let mut v = View::new();
        v.log.insert(1, line(Level::Info, "[Server] banner top\nbanner mid\nbanner end  —  ServerScriptService.D:4"));
        v.st.log_cleared();
        v.frame(vec![]);
        // Visual rows: 0 hello, 1-3 banner, 4 second line.
        let p = v.at(4, 1);
        v.frame(vec![egui::Event::PointerMoved(p)]);
        for _ in 0..3 {
            v.btn(p, true);
            v.btn(p, false);
        }
        assert_eq!(v.copy(), "second line here - B:2");
        // Triple-click the banner's middle line, drag to its last.
        let (p, q) = (v.at(2, 2), v.at(3, 2));
        v.frame(vec![egui::Event::PointerMoved(p)]);
        v.frame(vec![]);
        v.t += 1.0;
        for _ in 0..2 {
            v.btn(p, true);
            v.btn(p, false);
        }
        v.btn(p, true);
        assert_eq!(v.copy(), "banner mid\n");
        v.drag(p, q);
        v.btn(q, false);
        assert_eq!(v.copy(), "banner mid\nbanner end - D:4");
        // Char drag from the banner's top into the next message.
        let (p, q) = (v.at(1, 7), v.at(4, 6));
        v.t += 1.0;
        v.frame(vec![egui::Event::PointerMoved(p)]);
        v.btn(p, true);
        v.drag(p, q);
        v.btn(q, false);
        assert_eq!(v.copy(), "top\nbanner mid\nbanner end - D:4\nsecond");
    }

    #[test]
    fn format_all_visible_output_respects_filters_and_flags() {
        let lines = vec![
            line(Level::Info, "[Server] boot ok  —  ServerScriptService.Main:10"),
            line(Level::Info, "[Server] boot ok  —  ServerScriptService.Main:10"),
            line(Level::Warn, "[Client] low fps  —  Players.Local.Hud:42"),
            line(Level::Error, "[Server] ServerScriptService.Main:55: nil index"),
            line(Level::Info, "Engine ready"),
        ];

        // Default flags: show_source=true, show_timestamp=false, show_context=false, collapse_duplicates=false
        let mut st = OutputState::default();
        assert_eq!(
            format_all_visible_output(&st, &lines),
            concat!(
                "boot ok - Main:10\n",
                "boot ok - Main:10\n",
                "low fps - Hud:42\n",
                "ServerScriptService.Main:55: nil index - Main:55\n",
                "Engine ready",
            )
        );

        // Enable timestamp, context, collapse_duplicates; disable source
        st.show_timestamp = true;
        st.show_context = true;
        st.show_source = false;
        st.collapse_duplicates = true;
        assert_eq!(
            format_all_visible_output(&st, &lines),
            concat!(
                "[x2] 20:50:23.591  Server - boot ok\n",
                "20:50:23.591  Client - low fps\n",
                "20:50:23.591  Server - ServerScriptService.Main:55: nil index\n",
                "20:50:23.591  Engine ready",
            )
        );

        // Context + message + text filtering
        st.contexts = ContextFilter::Server;
        st.show_error = false;
        assert_eq!(
            format_all_visible_output(&st, &lines),
            "[x2] 20:50:23.591  Server - boot ok"
        );

        st.contexts = ContextFilter::All;
        st.show_error = true;
        st.messages = MessageFilter::Warnings;
        st.filter = "FPS".into();
        assert_eq!(
            format_all_visible_output(&st, &lines),
            "20:50:23.591  Client - low fps"
        );

        // Nothing matches
        st.filter = "nonexistent".into();
        assert_eq!(format_all_visible_output(&st, &lines), "");
        assert!(!has_visible_output(&st, &lines));
    }
}
