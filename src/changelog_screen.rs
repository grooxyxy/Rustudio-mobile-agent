//! Fullscreen post-update GitHub Changelog screen.
//!
//! Shown once after the user upgrades Rustudio to a newer version (never on
//! brand-new fresh installs). Fetches the matching GitHub Release body in a
//! background thread and renders its Markdown cleanly in a touch-friendly
//! fullscreen overlay. If no matching release exists, the release body is
//! empty, or the device is offline, stays completely silent and invisible.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, CornerRadius, FontId, RichText, Sense, Stroke, Vec2};

use crate::studio_ui::theme;

const RELEASES_FEED: &str = "https://api.github.com/repos/GoyDevv/Rustudio-Android/releases";
const ANIM_DURATION_SECS: f32 = 0.22;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangelogAction {
    None,
    Finished,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdSpan {
    Text(String),
    Bold(String),
    Italic(String),
    BoldItalic(String),
    Code(String),
    Link { text: String, url: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdBlock {
    Heading { level: u8, spans: Vec<MdSpan> },
    Bullet { indent: usize, spans: Vec<MdSpan> },
    Numbered { indent: usize, number: String, spans: Vec<MdSpan> },
    Quote { spans: Vec<MdSpan> },
    CodeBlock { code: String },
    Separator,
    Paragraph { spans: Vec<MdSpan> },
}

#[derive(Debug, Clone)]
pub struct ChangelogRelease {
    pub version: String,
    pub title: Option<String>,
    pub published_date: Option<String>,
    pub page_url: Option<String>,
    pub blocks: Vec<MdBlock>,
}

#[derive(Clone)]
enum Stage {
    Hidden,
    Loading,
    Ready(ChangelogRelease),
}

pub struct ChangelogScreen {
    stage: Arc<Mutex<Stage>>,
    dismissed: bool,
    shown_at: Option<Instant>,
}

impl Default for ChangelogScreen {
    fn default() -> Self {
        Self::hidden()
    }
}

/// Normalizes a version string or GitHub release tag so equivalent forms match
/// reliably: e.g. `v1.0.9r5`, `v1.0.9-r5`, `1.0.9-r5`, and `1.0.9R5` all
/// normalize to `"1.0.9-r5"`.
pub fn normalize_version_tag(tag: &str) -> String {
    let trimmed = tag.trim();
    let no_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let no_build = no_v.split('+').next().unwrap_or(no_v).trim();
    let lower = no_build.to_ascii_lowercase();

    // Normalize compact revision tags without a hyphen: `1.0.9r5` -> `1.0.9-r5`.
    if !lower.contains('-') {
        if let Some(pos) = lower.rfind('r') {
            let (head, tail) = lower.split_at(pos);
            let digits = &tail[1..];
            if !head.is_empty()
                && head.chars().last().is_some_and(|c| c.is_ascii_digit())
                && !digits.is_empty()
                && digits.chars().all(|c| c.is_ascii_digit())
            {
                return format!("{head}-{tail}");
            }
        }
    }

    lower
}

/// Returns `true` ONLY when the user upgraded the app from an earlier version:
/// - `last_seen_version` is `Some(prev)` (non-empty) and differs from `current_version`
///   after tag normalization, OR
/// - `last_seen_version` is `None` (or empty) AND `has_existing_user_data` is `true`
///   (so existing users upgrading from a release before `last_seen_version` existed
///   still see the changelog, while brand-new fresh installs do NOT).
pub fn should_show_post_update_changelog(
    last_seen_version: Option<&str>,
    current_version: &str,
    has_existing_user_data: bool,
) -> bool {
    let cur = normalize_version_tag(current_version);
    if cur.is_empty() {
        return false;
    }
    match last_seen_version.map(str::trim).filter(|s| !s.is_empty()) {
        Some(prev) => normalize_version_tag(prev) != cur,
        None => has_existing_user_data,
    }
}

/// Heuristic check for whether this device already has persisted Rustudio user
/// data from a previous installation (distinguishing an upgrade from `r4` vs. a
/// brand-new fresh install).
pub fn has_existing_user_data() -> bool {
    let cfg_dir = rustudio_core::paths::config().join("rustudio");
    cfg_dir.join("rustudio-settings.json").is_file()
        || cfg_dir.join("recent.txt").is_file()
        || cfg_dir.join("layout.json").is_file()
}

impl ChangelogScreen {
    /// Creates an inert, hidden changelog screen (used when no changelog should show).
    pub fn hidden() -> Self {
        Self {
            stage: Arc::new(Mutex::new(Stage::Hidden)),
            dismissed: true,
            shown_at: None,
        }
    }

    /// Starts the non-blocking post-update changelog check if the user updated.
    /// Does nothing and stays completely invisible on fresh installs or same-version launches.
    pub fn start(
        last_seen_version: Option<&str>,
        current_version: &str,
        has_existing_user_data: bool,
    ) -> Self {
        if !should_show_post_update_changelog(
            last_seen_version,
            current_version,
            has_existing_user_data,
        ) {
            return Self::hidden();
        }
        if std::env::var_os("RUSTUDIO_NO_UPDATE_CHECK").is_some() {
            return Self::hidden();
        }

        let stage = Arc::new(Mutex::new(Stage::Loading));
        let bg_stage = Arc::clone(&stage);
        let version = current_version.to_string();

        std::thread::Builder::new()
            .name("changelog fetch".to_string())
            .spawn(move || {
                let next = match fetch_release_for_version(&version) {
                    Some(release) => Stage::Ready(release),
                    None => Stage::Hidden,
                };
                if let Ok(mut guard) = bg_stage.lock() {
                    *guard = next;
                }
            })
            .ok();

        Self {
            stage,
            dismissed: false,
            shown_at: None,
        }
    }

    /// True only when a matching release with non-empty notes has loaded and
    /// the user has not clicked **Finish** yet.
    pub fn is_visible(&self) -> bool {
        if self.dismissed {
            return false;
        }
        matches!(&*self.stage.lock().unwrap_or_else(|e| e.into_inner()), Stage::Ready(_))
    }

    /// Renders the fullscreen post-update changelog overlay when ready.
    /// Returns [`ChangelogAction::Finished`] when the user taps **Finish**.
    pub fn show(&mut self, ctx: &egui::Context) -> ChangelogAction {
        if self.dismissed {
            return ChangelogAction::None;
        }
        let release = {
            let guard = self.stage.lock().unwrap_or_else(|e| e.into_inner());
            match &*guard {
                Stage::Ready(rel) => rel.clone(),
                Stage::Loading | Stage::Hidden => return ChangelogAction::None,
            }
        };

        let now = Instant::now();
        let shown_at = *self.shown_at.get_or_insert(now);
        let raw_t = (now.saturating_duration_since(shown_at).as_secs_f32() / ANIM_DURATION_SECS)
            .clamp(0.0, 1.0);
        // Smooth ease-out cubic entrance; zero repaint requests once settled!
        let anim = 1.0 - (1.0 - raw_t).powi(3);
        if raw_t < 1.0 {
            ctx.request_repaint();
        }

        let pal = theme::current();
        let screen = ctx.content_rect();
        let mut action = ChangelogAction::None;
        let slide_y = (1.0 - anim) * 18.0;

        egui::Area::new(egui::Id::new("post_update_changelog_screen"))
            .fixed_pos(screen.min)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.set_min_size(screen.size());
                ui.set_max_size(screen.size());

                // Fullscreen themed backdrop consuming pointer events underneath.
                let bg_resp = ui.allocate_rect(screen, Sense::click_and_drag());
                ui.painter().rect_filled(
                    bg_resp.rect,
                    0.0,
                    pal.canvas.gamma_multiply(0.92 + 0.08 * anim),
                );

                // Spacious centered column with safe horizontal & vertical margins.
                let col_w = (screen.width() - 32.0).clamp(280.0, 620.0);
                let top_pad = (screen.height() * 0.04).clamp(16.0, 36.0) + slide_y;
                let bottom_pad = (screen.height() * 0.035).clamp(16.0, 32.0);
                let col_x = screen.center().x - col_w * 0.5;
                let col_rect = egui::Rect::from_min_max(
                    egui::pos2(col_x, screen.min.y + top_pad),
                    egui::pos2(col_x + col_w, (screen.max.y - bottom_pad).max(screen.min.y + top_pad + 180.0)),
                );

                ui.scope_builder(egui::UiBuilder::new().max_rect(col_rect), |ui| {
                    ui.set_width(col_w);
                    ui.multiply_opacity(anim);

                    // ---- Header: Rustudio logo + "What's New in Rustudio {version}" ----
                    ui.vertical_centered(|ui| {
                        crate::icons::logo(ui, 44.0);
                        ui.add_space(10.0);
                        ui.label(
                            RichText::new(format!("What's New in Rustudio {}", release.version))
                                .size(24.0)
                                .strong()
                                .color(pal.text),
                        );

                        // Optional release subtitle / date / GitHub link row.
                        let has_meta = release.published_date.is_some()
                            || release.page_url.is_some()
                            || release.title.is_some();
                        if has_meta {
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                if let Some(title) = release.title.as_deref() {
                                    ui.label(
                                        RichText::new(title)
                                            .size(12.5)
                                            .color(pal.text_muted),
                                    );
                                }
                                if let Some(date) = release.published_date.as_deref() {
                                    if release.title.is_some() {
                                        ui.label(RichText::new("·").size(12.5).color(pal.text_dim));
                                    }
                                    ui.label(
                                        RichText::new(date)
                                            .size(12.5)
                                            .color(pal.text_muted),
                                    );
                                }
                                if let Some(url) = release.page_url.as_deref() {
                                    if release.title.is_some() || release.published_date.is_some() {
                                        ui.label(RichText::new("·").size(12.5).color(pal.text_dim));
                                    }
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("View on GitHub")
                                                    .size(12.5)
                                                    .color(pal.accent),
                                            )
                                            .frame(false),
                                        )
                                        .clicked()
                                    {
                                        ctx.open_url(egui::OpenUrl::new_tab(url));
                                    }
                                }
                            });
                        }
                    });

                    ui.add_space(16.0);

                    // Reserve exact room for the pinned Finish footer button.
                    let footer_h = 62.0;
                    let scroll_card_h = (ui.available_height() - footer_h).max(120.0);

                    // ---- Scrollable Markdown Release Body Card ----
                    egui::Frame::new()
                        .fill(pal.card)
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(egui::Margin::symmetric(18, 16))
                        .show(ui, |ui| {
                            ui.set_width((col_w - 36.0).max(200.0));
                            ui.set_min_height((scroll_card_h - 32.0).max(96.0));
                            ui.set_max_height((scroll_card_h - 32.0).max(96.0));

                            egui::ScrollArea::vertical()
                                .id_salt("changelog_screen_scroll")
                                .scroll_source(egui::scroll_area::ScrollSource::ALL)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.with_layout(
                                        egui::Layout::top_down(egui::Align::LEFT),
                                        |ui| {
                                            ui.spacing_mut().item_spacing.y = 6.0;
                                            render_markdown_blocks(ui, ctx, &release.blocks, &pal);
                                            ui.add_space(8.0);
                                        },
                                    );
                                });
                        });

                    ui.add_space(16.0);

                    // ---- Prominent Full-Width Finish Button ----
                    if finish_button(ui, col_w, &pal).clicked() {
                        self.dismissed = true;
                        action = ChangelogAction::Finished;
                    }
                });
            });

        action
    }
}

fn finish_button(ui: &mut egui::Ui, width: f32, pal: &theme::ThemePalette) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 46.0), Sense::click());
    let p = ui.painter();
    let fill = if resp.is_pointer_button_down_on() {
        pal.accent.gamma_multiply(0.85)
    } else if resp.hovered() {
        pal.accent_hover
    } else {
        pal.accent
    };
    p.rect_filled(rect, CornerRadius::same(10), fill);

    let font = FontId::proportional(15.0);
    let galley = p.layout_no_wrap("Finish".to_string(), font, pal.text_on_accent);
    let icon_sz = 17.0;
    let gap = 8.0;
    let total_w = icon_sz + gap + galley.size().x;
    let start_x = rect.center().x - total_w * 0.5;
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(start_x + icon_sz * 0.5, rect.center().y),
        Vec2::splat(icon_sz),
    );
    rustudio_engine::ti::paint(p, icon_rect, "check", pal.text_on_accent);
    p.galley(
        egui::pos2(start_x + icon_sz + gap, rect.center().y - galley.size().y * 0.5),
        galley,
        pal.text_on_accent,
    );
    resp
}

// ------------------------------------------------------------------ GitHub Fetch

fn http_agent() -> ureq::Agent {
    rustudio_account::http::agent(
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(rustudio_account::http::CONNECT_TIMEOUT))
            .timeout_global(Some(Duration::from_secs(20)))
            .max_idle_connections_per_host(rustudio_account::http::MAX_IDLE_CONNECTIONS_PER_HOST)
            .max_idle_connections(rustudio_account::http::MAX_IDLE_CONNECTIONS)
            .user_agent(concat!("rustudio/", env!("CARGO_PKG_VERSION")))
            .build(),
    )
}

fn fetch_release_for_version(current_version: &str) -> Option<ChangelogRelease> {
    let url = std::env::var("RUSTUDIO_CHANGELOG_URL").unwrap_or_else(|_| RELEASES_FEED.into());
    let (status, bytes) = rustudio_account::http::retry_idempotent(
        None,
        |_| {
            let mut resp = http_agent()
                .get(&url)
                .header("Accept", "application/vnd.github+json")
                .call()?;
            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                return Ok((status, Vec::new()));
            }
            let bytes = resp
                .body_mut()
                .with_config()
                .limit(4 * 1024 * 1024)
                .read_to_vec()?;
            Ok((status, bytes))
        },
        |(status, _)| Some(*status),
    )
    .ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    find_matching_release(&json, current_version)
}

/// Finds the GitHub release in a `/releases` JSON array matching `current_version`
/// after tag normalization. Returns `None` if no matching non-draft release exists
/// or if its `body` is empty.
pub fn find_matching_release(
    releases_json: &serde_json::Value,
    current_version: &str,
) -> Option<ChangelogRelease> {
    let want = normalize_version_tag(current_version);
    if want.is_empty() {
        return None;
    }

    let items: Vec<&serde_json::Value> = if let Some(arr) = releases_json.as_array() {
        arr.iter().collect()
    } else if releases_json.is_object() {
        vec![releases_json]
    } else {
        return None;
    };

    for item in items {
        if item["draft"].as_bool() == Some(true) {
            continue;
        }
        let Some(tag) = item["tag_name"].as_str() else {
            continue;
        };
        if normalize_version_tag(tag) != want {
            continue;
        }
        let body = item["body"].as_str().map(str::trim).unwrap_or("");
        if body.is_empty() {
            return None;
        }
        let blocks = parse_markdown_blocks(body);
        if blocks.is_empty() {
            return None;
        }
        let display_ver = tag.trim().trim_start_matches(['v', 'V']).to_string();
        let raw_title = item["name"].as_str().map(str::trim).filter(|s| !s.is_empty());
        let title = raw_title
            .filter(|t| normalize_version_tag(t) != want)
            .map(ToString::to_string);
        let published_date = item["published_at"]
            .as_str()
            .and_then(|s| s.split('T').next())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let page_url = item["html_url"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        return Some(ChangelogRelease {
            version: if display_ver.is_empty() {
                current_version.to_string()
            } else {
                display_ver
            },
            title,
            published_date,
            page_url,
            blocks,
        });
    }

    None
}

// ------------------------------------------------------------------ Markdown Parser

/// Parses a GitHub release Markdown body into structured blocks.
pub fn parse_markdown_blocks(input: &str) -> Vec<MdBlock> {
    let mut blocks = Vec::new();
    let mut para_buf: Vec<String> = Vec::new();
    let mut in_code_block = false;
    let mut code_lines: Vec<String> = Vec::new();

    let flush_para = |buf: &mut Vec<String>, out: &mut Vec<MdBlock>| {
        if !buf.is_empty() {
            let joined = buf.join(" ");
            let trimmed = joined.trim();
            if !trimmed.is_empty() {
                out.push(MdBlock::Paragraph {
                    spans: parse_inline_markdown(trimmed),
                });
            }
            buf.clear();
        }
    };

    for raw_line in input.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();

        if trimmed.starts_with("```") {
            flush_para(&mut para_buf, &mut blocks);
            if in_code_block {
                blocks.push(MdBlock::CodeBlock {
                    code: code_lines.join("\n"),
                });
                code_lines.clear();
                in_code_block = false;
            } else {
                in_code_block = true;
            }
            continue;
        }

        if in_code_block {
            code_lines.push(line.to_string());
            continue;
        }

        if trimmed.is_empty() {
            flush_para(&mut para_buf, &mut blocks);
            continue;
        }

        // Horizontal rule: `---`, `***`, `___` (3+ identical chars).
        if is_horizontal_rule(trimmed) {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MdBlock::Separator);
            continue;
        }

        // Headings: `# `, `## `, `### `, `#### `.
        if let Some((level, rest)) = parse_heading(trimmed) {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MdBlock::Heading {
                level,
                spans: parse_inline_markdown(rest),
            });
            continue;
        }

        // Blockquotes: `> ...`
        if let Some(rest) = trimmed.strip_prefix("> ").or_else(|| trimmed.strip_prefix('>')) {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MdBlock::Quote {
                spans: parse_inline_markdown(rest.trim()),
            });
            continue;
        }

        // Unordered bullet list (`- `, `* `, `+ `) with leading indentation support.
        if let Some((indent, rest)) = parse_bullet(line) {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MdBlock::Bullet {
                indent,
                spans: parse_inline_markdown(rest),
            });
            continue;
        }

        // Ordered numbered list (`1. `, `2. `) with leading indentation support.
        if let Some((indent, number, rest)) = parse_numbered(line) {
            flush_para(&mut para_buf, &mut blocks);
            blocks.push(MdBlock::Numbered {
                indent,
                number,
                spans: parse_inline_markdown(rest),
            });
            continue;
        }

        para_buf.push(trimmed.to_string());
    }

    if in_code_block && !code_lines.is_empty() {
        blocks.push(MdBlock::CodeBlock {
            code: code_lines.join("\n"),
        });
    }
    flush_para(&mut para_buf, &mut blocks);
    blocks
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let chars: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    chars.len() >= 3 && matches!(chars[0], '-' | '*' | '_') && chars.iter().all(|&c| c == chars[0])
}

fn parse_heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=4).contains(&hashes) {
        let rest = trimmed[hashes..].trim_start();
        if !rest.is_empty() && trimmed.as_bytes().get(hashes) == Some(&b' ') {
            return Some((hashes as u8, rest.trim_end_matches('#').trim()));
        }
    }
    None
}

fn leading_indent_level(line: &str) -> (usize, &str) {
    let mut spaces = 0usize;
    let mut byte_idx = 0usize;
    for (idx, ch) in line.char_indices() {
        match ch {
            ' ' => {
                spaces += 1;
                byte_idx = idx + 1;
            }
            '\t' => {
                spaces += 2;
                byte_idx = idx + 1;
            }
            _ => break,
        }
    }
    (spaces / 2, &line[byte_idx..])
}

fn parse_bullet(line: &str) -> Option<(usize, &str)> {
    let (indent, rest) = leading_indent_level(line);
    let after = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))
        .or_else(|| rest.strip_prefix("+ "))?;
    Some((indent, after.trim()))
}

fn parse_numbered(line: &str) -> Option<(usize, String, &str)> {
    let (indent, rest) = leading_indent_level(line);
    let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len == 0 {
        return None;
    }
    let after_digits = &rest[digits_len..];
    let after = after_digits.strip_prefix(". ")?;
    Some((indent, rest[..digits_len].to_string(), after.trim()))
}

/// Parses inline Markdown formatting: `***bold italic***`, `**bold**`,
/// `*italic*`, `` `inline code` ``, and `[text](url)` links.
pub fn parse_inline_markdown(input: &str) -> Vec<MdSpan> {
    let mut spans = Vec::new();
    let mut buf = String::new();
    let bytes = input.as_bytes();
    let mut i = 0;

    let flush_text = |buf: &mut String, out: &mut Vec<MdSpan>| {
        if !buf.is_empty() {
            out.push(MdSpan::Text(std::mem::take(buf)));
        }
    };

    while i < bytes.len() {
        let rest = &input[i..];

        // Escaped character: `\*`, `` \` ``, `\[`
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = input[i + 1..].chars().next().unwrap();
            buf.push(next);
            i += 1 + next.len_utf8();
            continue;
        }

        // Inline code: `` `code` ``
        if bytes[i] == b'`' {
            if let Some(end_rel) = rest[1..].find('`') {
                let code = &rest[1..1 + end_rel];
                if !code.is_empty() {
                    flush_text(&mut buf, &mut spans);
                    spans.push(MdSpan::Code(code.to_string()));
                    i += 2 + end_rel;
                    continue;
                }
            }
        }

        // Link: `[text](url)`
        if bytes[i] == b'[' {
            if let Some(close_bracket) = rest[1..].find(']') {
                let after_bracket = &rest[1 + close_bracket + 1..];
                if let Some(after_paren) = after_bracket.strip_prefix('(') {
                    if let Some(close_paren) = after_paren.find(')') {
                        let text = &rest[1..1 + close_bracket];
                        let url = &after_paren[..close_paren];
                        if !text.is_empty() && !url.is_empty() {
                            flush_text(&mut buf, &mut spans);
                            spans.push(MdSpan::Link {
                                text: text.to_string(),
                                url: url.to_string(),
                            });
                            i += 1 + close_bracket + 1 + 1 + close_paren + 1;
                            continue;
                        }
                    }
                }
            }
        }

        // Bold + Italic: `***text***`
        if rest.starts_with("***") {
            if let Some(end_rel) = rest[3..].find("***") {
                let inner = &rest[3..3 + end_rel];
                if !inner.is_empty() {
                    flush_text(&mut buf, &mut spans);
                    spans.push(MdSpan::BoldItalic(inner.to_string()));
                    i += 6 + end_rel;
                    continue;
                }
            }
        }

        // Bold: `**text**` or `__text__`
        if rest.starts_with("**") || rest.starts_with("__") {
            let delim = &rest[..2];
            if let Some(end_rel) = rest[2..].find(delim) {
                let inner = &rest[2..2 + end_rel];
                if !inner.is_empty() {
                    flush_text(&mut buf, &mut spans);
                    spans.push(MdSpan::Bold(inner.to_string()));
                    i += 4 + end_rel;
                    continue;
                }
            }
        }

        // Italic: `*text*` (avoid eating list markers or spaces right after `*`).
        if bytes[i] == b'*' && !rest.starts_with("**") {
            if let Some(end_rel) = rest[1..].find('*') {
                let inner = &rest[1..1 + end_rel];
                if !inner.is_empty() && !inner.starts_with(' ') && !inner.ends_with(' ') {
                    flush_text(&mut buf, &mut spans);
                    spans.push(MdSpan::Italic(inner.to_string()));
                    i += 2 + end_rel;
                    continue;
                }
            }
        }

        let ch = rest.chars().next().unwrap();
        buf.push(ch);
        i += ch.len_utf8();
    }

    flush_text(&mut buf, &mut spans);
    spans
}

// ------------------------------------------------------------------ Markdown Renderer

fn render_markdown_blocks(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    blocks: &[MdBlock],
    pal: &theme::ThemePalette,
) {
    for (idx, block) in blocks.iter().enumerate() {
        match block {
            MdBlock::Heading { level, spans } => {
                if idx > 0 {
                    ui.add_space(match level {
                        1 => 12.0,
                        2 => 10.0,
                        _ => 6.0,
                    });
                }
                let size = match level {
                    1 => 20.0,
                    2 => 16.5,
                    3 => 14.5,
                    _ => 13.5,
                };
                render_inline_spans(ui, ctx, spans, size, true, pal.text, pal);
                if *level <= 2 {
                    ui.add_space(2.0);
                    let (sep_rect, _) =
                        ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
                    ui.painter().rect_filled(sep_rect, 0.0, pal.divider);
                    ui.add_space(2.0);
                }
            }
            MdBlock::Bullet { indent, spans } => {
                let left_pad = (*indent as f32) * 16.0;
                let marker = match indent {
                    0 => "•",
                    1 => "◦",
                    _ => "▪",
                };
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if left_pad > 0.0 {
                        ui.add_space(left_pad);
                    }
                    ui.label(
                        RichText::new(marker)
                            .size(14.0)
                            .strong()
                            .color(pal.accent),
                    );
                    ui.vertical(|ui| {
                        render_inline_spans(ui, ctx, spans, 13.5, false, pal.text, pal);
                    });
                });
            }
            MdBlock::Numbered { indent, number, spans } => {
                let left_pad = (*indent as f32) * 16.0;
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if left_pad > 0.0 {
                        ui.add_space(left_pad);
                    }
                    ui.label(
                        RichText::new(format!("{number}."))
                            .size(13.5)
                            .strong()
                            .color(pal.accent),
                    );
                    ui.vertical(|ui| {
                        render_inline_spans(ui, ctx, spans, 13.5, false, pal.text, pal);
                    });
                });
            }
            MdBlock::Quote { spans } => {
                ui.horizontal_top(|ui| {
                    let (bar_rect, _) =
                        ui.allocate_exact_size(Vec2::new(3.0, 18.0), Sense::hover());
                    ui.painter()
                        .rect_filled(bar_rect, CornerRadius::same(2), pal.accent);
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        render_inline_spans(ui, ctx, spans, 13.0, false, pal.text_muted, pal);
                    });
                });
            }
            MdBlock::CodeBlock { code } => {
                ui.add_space(2.0);
                egui::Frame::new()
                    .fill(pal.panel_alt)
                    .stroke(Stroke::new(1.0, pal.border))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(code)
                                .monospace()
                                .size(12.0)
                                .color(pal.text),
                        );
                    });
                ui.add_space(2.0);
            }
            MdBlock::Separator => {
                ui.add_space(6.0);
                let (sep_rect, _) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
                ui.painter().rect_filled(sep_rect, 0.0, pal.divider);
                ui.add_space(6.0);
            }
            MdBlock::Paragraph { spans } => {
                render_inline_spans(ui, ctx, spans, 13.5, false, pal.text, pal);
            }
        }
    }
}

fn render_inline_spans(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    spans: &[MdSpan],
    font_size: f32,
    force_strong: bool,
    base_color: Color32,
    pal: &theme::ThemePalette,
) {
    let has_links = spans.iter().any(|s| matches!(s, MdSpan::Link { .. }));

    if !has_links {
        let mut job = LayoutJob::default();
        job.wrap.max_width = ui.available_width().max(120.0);
        for span in spans {
            append_span_to_job(&mut job, span, font_size, force_strong, base_color, pal);
        }
        ui.label(job);
        return;
    }

    // When links are present, wrap inline so each link is individually clickable.
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(0.0, 2.0);
        for span in spans {
            match span {
                MdSpan::Link { text, url } => {
                    let resp = ui.add(
                        egui::Button::new(
                            RichText::new(text)
                                .size(font_size)
                                .underline()
                                .color(pal.accent),
                        )
                        .frame(false),
                    );
                    if resp.clicked() {
                        ctx.open_url(egui::OpenUrl::new_tab(url));
                    }
                    resp.on_hover_text(url);
                }
                other => {
                    let mut job = LayoutJob::default();
                    append_span_to_job(&mut job, other, font_size, force_strong, base_color, pal);
                    ui.label(job);
                }
            }
        }
    });
}

fn append_span_to_job(
    job: &mut LayoutJob,
    span: &MdSpan,
    font_size: f32,
    force_strong: bool,
    base_color: Color32,
    pal: &theme::ThemePalette,
) {
    let strong_color = pal.text;

    match span {
        MdSpan::Text(s) => {
            job.append(
                s,
                0.0,
                TextFormat {
                    font_id: FontId::proportional(font_size),
                    color: if force_strong { strong_color } else { base_color },
                    ..Default::default()
                },
            );
        }
        MdSpan::Bold(s) => {
            job.append(
                s,
                0.0,
                TextFormat {
                    font_id: FontId::proportional(font_size + 0.35),
                    color: strong_color,
                    ..Default::default()
                },
            );
        }
        MdSpan::Italic(s) => {
            job.append(
                s,
                0.0,
                TextFormat {
                    font_id: FontId::proportional(font_size),
                    color: if force_strong { strong_color } else { base_color },
                    italics: true,
                    ..Default::default()
                },
            );
        }
        MdSpan::BoldItalic(s) => {
            job.append(
                s,
                0.0,
                TextFormat {
                    font_id: FontId::proportional(font_size + 0.35),
                    color: strong_color,
                    italics: true,
                    ..Default::default()
                },
            );
        }
        MdSpan::Code(s) => {
            job.append(
                &format!(" {s} "),
                0.0,
                TextFormat {
                    font_id: FontId::monospace((font_size - 1.0).max(11.0)),
                    color: pal.accent_secondary,
                    background: pal.panel_alt,
                    ..Default::default()
                },
            );
        }
        MdSpan::Link { text, .. } => {
            job.append(
                text,
                0.0,
                TextFormat {
                    font_id: FontId::proportional(font_size),
                    color: pal.accent,
                    underline: Stroke::new(1.0, pal.accent),
                    ..Default::default()
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_version_tag_handles_v_prefix_and_compact_revisions() {
        assert_eq!(normalize_version_tag("v1.0.9r5"), "1.0.9-r5");
        assert_eq!(normalize_version_tag("v1.0.9-r5"), "1.0.9-r5");
        assert_eq!(normalize_version_tag("1.0.9-r5"), "1.0.9-r5");
        assert_eq!(normalize_version_tag("1.0.9r5"), "1.0.9-r5");
        assert_eq!(normalize_version_tag(" V1.0.9-R5 "), "1.0.9-r5");
        assert_eq!(normalize_version_tag("v1.0.9+build.7"), "1.0.9");
        assert_eq!(normalize_version_tag("v1.0.9-rc.1"), "1.0.9-rc.1");
    }

    #[test]
    fn should_show_post_update_changelog_distinguishes_updates_from_fresh_installs() {
        // Brand-new fresh install: must NOT show changelog.
        assert!(!should_show_post_update_changelog(None, "1.0.9-r5", false));
        assert!(!should_show_post_update_changelog(Some(""), "1.0.9-r5", false));

        // Existing user upgrading from a version before `last_seen_version` existed (e.g. r4 -> r5).
        assert!(should_show_post_update_changelog(None, "1.0.9-r5", true));

        // User updated from an older recorded version.
        assert!(should_show_post_update_changelog(Some("1.0.9-r4"), "1.0.9-r5", false));
        assert!(should_show_post_update_changelog(Some("v1.0.9r4"), "1.0.9-r5", true));

        // Same version (including equivalent tag forms): must NOT show again.
        assert!(!should_show_post_update_changelog(Some("1.0.9-r5"), "1.0.9-r5", true));
        assert!(!should_show_post_update_changelog(Some("v1.0.9r5"), "1.0.9-r5", true));
    }

    #[test]
    fn find_matching_release_matches_normalized_tags_and_skips_empty_or_draft() {
        let json = serde_json::json!([
            {
                "tag_name": "v1.0.9r6",
                "draft": true,
                "body": "Draft notes"
            },
            {
                "tag_name": "v1.0.9r5",
                "name": "Rustudio v1.0.9r5",
                "draft": false,
                "published_at": "2026-12-02T10:00:00Z",
                "html_url": "https://github.com/GoyDevv/Rustudio-Android/releases/tag/v1.0.9r5",
                "body": "## Highlights\n- Fixed **Discord RPC** with `notify_app_resumed()`"
            },
            {
                "tag_name": "v1.0.9r4",
                "draft": false,
                "body": "   "
            }
        ]);

        // Matches v1.0.9r5 against Cargo version 1.0.9-r5.
        let rel = find_matching_release(&json, "1.0.9-r5").expect("should match v1.0.9r5");
        assert_eq!(rel.version, "1.0.9r5");
        assert_eq!(rel.published_date.as_deref(), Some("2026-12-02"));
        assert!(!rel.blocks.is_empty());

        // Draft release is ignored.
        assert!(find_matching_release(&json, "1.0.9-r6").is_none());

        // Empty body hides gracefully.
        assert!(find_matching_release(&json, "1.0.9-r4").is_none());

        // Unknown version hides gracefully.
        assert!(find_matching_release(&json, "1.0.9-r99").is_none());
    }

    #[test]
    fn parse_inline_markdown_parses_bold_italic_code_and_links() {
        let spans = parse_inline_markdown(
            "Added **bold**, *italic*, `inline_code`, and [GitHub](https://github.com/GoyDevv/Rustudio-Android).",
        );
        assert_eq!(
            spans,
            vec![
                MdSpan::Text("Added ".to_string()),
                MdSpan::Bold("bold".to_string()),
                MdSpan::Text(", ".to_string()),
                MdSpan::Italic("italic".to_string()),
                MdSpan::Text(", ".to_string()),
                MdSpan::Code("inline_code".to_string()),
                MdSpan::Text(", and ".to_string()),
                MdSpan::Link {
                    text: "GitHub".to_string(),
                    url: "https://github.com/GoyDevv/Rustudio-Android".to_string(),
                },
                MdSpan::Text(".".to_string()),
            ]
        );
    }

    #[test]
    fn parse_markdown_blocks_parses_headings_nested_bullets_and_separators() {
        let md = "\
# Release 1.0.9-r5
## What's New
- Top item with **bold**
  - Nested item with `code`
---
### Notes
1. First step
";
        let blocks = parse_markdown_blocks(md);
        assert_eq!(blocks.len(), 7);
        assert!(matches!(blocks[0], MdBlock::Heading { level: 1, .. }));
        assert!(matches!(blocks[1], MdBlock::Heading { level: 2, .. }));
        assert!(matches!(blocks[2], MdBlock::Bullet { indent: 0, .. }));
        assert!(matches!(blocks[3], MdBlock::Bullet { indent: 1, .. }));
        assert_eq!(blocks[4], MdBlock::Separator);
        assert!(matches!(blocks[5], MdBlock::Heading { level: 3, .. }));
        assert!(matches!(blocks[6], MdBlock::Numbered { indent: 0, .. }));
    }
}
