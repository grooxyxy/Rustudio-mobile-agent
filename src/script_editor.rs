//! Script editor tabs: Luau syntax highlighting, line numbers, live compile
//! check, fullscreen maximize, Portrait/Landscape orientation toggle,
//! touch-friendly Luau autocomplete, and smart bracket/quote/block auto-closing.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId, RichText, Stroke};
use rbx_dom_weak::types::{Ref, Variant};

use crate::app::Editor;
use crate::icons;
use rustudio_engine::runtime;

const KEYWORDS: &[&str] = &[
    "and", "break", "const", "continue", "do", "else", "elseif", "end", "false", "for",
    "function", "if", "in", "local", "nil", "not", "or", "repeat", "return", "then", "true",
    "type", "until", "while",
];

const GLOBALS: &[&str] = &[
    "game",
    "workspace",
    "Workspace",
    "script",
    "Instance",
    "Vector3",
    "Vector2",
    "CFrame",
    "Color3",
    "BrickColor",
    "UDim",
    "UDim2",
    "TweenInfo",
    "RaycastParams",
    "Enum",
    "task",
    "print",
    "warn",
    "error",
    "require",
    "typeof",
    "type",
    "math",
    "string",
    "table",
    "pcall",
    "xpcall",
    "pairs",
    "ipairs",
    "next",
    "select",
    "tostring",
    "tonumber",
    "setmetatable",
    "getmetatable",
    "assert",
    "wait",
    "spawn",
    "delay",
    "tick",
    "time",
    "coroutine",
    "buffer",
    "bit32",
    "utf8",
    "os",
    "debug",
    "self",
    "shared",
    "_G",
    "rawget",
    "rawset",
    "rawequal",
    "unpack",
];

// ------------------------------------------------------------------ autocomplete catalog

use crate::luau_intellisense::{AcContext, AcItem, AcKind};

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

/// Scrapes declared local variables, function names, and loop/parameter
/// identifiers from Luau source text.
fn scrape_dynamic_identifiers(src: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push = |name: &str| {
        if name.len() >= 2
            && !KEYWORDS.contains(&name)
            && !GLOBALS.contains(&name)
            && seen.insert(name.to_string())
        {
            found.push(name.to_string());
        }
    };

    for raw_line in src.lines() {
        let line = strip_line_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        // `export function foo(a, b)`, `local function foo(a, b)`, `function foo(a, b)`, `function Mod:Bar(a)`
        if let Some(rest) = line
            .strip_prefix("export function ")
            .or_else(|| line.strip_prefix("local function "))
            .or_else(|| line.strip_prefix("function "))
        {
            let rest = rest.trim_start();
            let name_end = rest
                .find(|c: char| !is_ident_char(c) && c != '.' && c != ':')
                .unwrap_or(rest.len());
            let full = &rest[..name_end];
            // Record the final identifier segment (and the base if plain).
            for seg in full.split(|c| c == '.' || c == ':') {
                if seg.chars().next().is_some_and(is_ident_start) {
                    push(seg);
                }
            }
            if let Some(open) = rest.find('(') {
                if let Some(close) = rest[open + 1..].find(')') {
                    let params = &rest[open + 1..open + 1 + close];
                    for p in params.split(',') {
                        let p = p.split(':').next().unwrap_or("").trim();
                        if p.chars().next().is_some_and(is_ident_start)
                            && p.chars().all(is_ident_char)
                        {
                            push(p);
                        }
                    }
                }
            }
            continue;
        }
        // `if local x = ... then`, `elseif local x = ... then`, `if const x = ... then`,
        // `elseif const x = ... then`, `while local x = ... do`, `while const x = ... do`
        if let Some(rest) = line
            .strip_prefix("if local ")
            .or_else(|| line.strip_prefix("if const "))
            .or_else(|| line.strip_prefix("elseif local "))
            .or_else(|| line.strip_prefix("elseif const "))
            .or_else(|| line.strip_prefix("while local "))
            .or_else(|| line.strip_prefix("while const "))
        {
            let lhs = rest.split('=').next().unwrap_or(rest);
            for var in lhs.split(',') {
                let name = var.split(':').next().unwrap_or("").trim();
                if name.chars().next().is_some_and(is_ident_start)
                    && name.chars().all(is_ident_char)
                {
                    push(name);
                }
            }
            continue;
        }
        // `export local a = ...`, `export const A = ...`, `local a, b = ...`, `const a, b = ...`
        if let Some(rest) = line
            .strip_prefix("export local ")
            .or_else(|| line.strip_prefix("export const "))
            .or_else(|| line.strip_prefix("local "))
            .or_else(|| line.strip_prefix("const "))
        {
            let lhs = rest.split('=').next().unwrap_or(rest);
            for var in lhs.split(',') {
                let name = var.split(':').next().unwrap_or("").trim();
                if name.chars().next().is_some_and(is_ident_start)
                    && name.chars().all(is_ident_char)
                {
                    push(name);
                }
            }
            // Also scrape inline `if local x = ... then` / `if const x = ... then` expressions on RHS.
            if let Some((_, rhs)) = rest.split_once('=') {
                let rhs = rhs.trim();
                if let Some(cond_rest) = rhs
                    .strip_prefix("if local ")
                    .or_else(|| rhs.strip_prefix("if const "))
                {
                    let inner_lhs = cond_rest.split('=').next().unwrap_or(cond_rest);
                    for var in inner_lhs.split(',') {
                        let name = var.split(':').next().unwrap_or("").trim();
                        if name.chars().next().is_some_and(is_ident_start)
                            && name.chars().all(is_ident_char)
                        {
                            push(name);
                        }
                    }
                }
            }
            continue;
        }
        // Anonymous `function(a, b)` callbacks (e.g. `:Connect(function(player, id)`)
        if let Some(fn_pos) = line.find("function(").or_else(|| line.find("function (")) {
            let after_fn = &line[fn_pos..];
            if let Some(open) = after_fn.find('(') {
                if let Some(close) = after_fn[open + 1..].find(')') {
                    let params = &after_fn[open + 1..open + 1 + close];
                    for p in params.split(',') {
                        let p = p.split(':').next().unwrap_or("").trim();
                        if p.chars().next().is_some_and(is_ident_start)
                            && p.chars().all(is_ident_char)
                        {
                            push(p);
                        }
                    }
                }
            }
        }
        // `for i, v in ...` or `for i = 1, 10 do`
        if let Some(rest) = line.strip_prefix("for ") {
            let lhs = rest
                .split(" in ")
                .next()
                .and_then(|s| s.split('=').next())
                .unwrap_or("");
            for var in lhs.split(',') {
                let name = var.split(':').next().unwrap_or("").trim();
                if name.chars().next().is_some_and(is_ident_start)
                    && name.chars().all(is_ident_char)
                {
                    push(name);
                }
            }
        }
    }
    found
}

/// Builds ranked 1:1 Roblox Studio Luau IntelliSense completions for `src` at `cursor`.
fn build_completions_with_doc(
    src: &str,
    cursor: usize,
    doc: Option<&rustudio_core::doc::Document>,
    script_ref: Option<Ref>,
    plugin_items: &[(String, String)],
) -> Option<(AcContext, Vec<AcItem>)> {
    let dynamic = scrape_dynamic_identifiers(src);
    crate::luau_intellisense::build_completions(
        src,
        cursor,
        doc,
        script_ref,
        plugin_items,
        &dynamic,
    )
}

#[cfg(test)]
fn build_completions(
    src: &str,
    cursor: usize,
    plugin_items: &[(String, String)],
) -> Option<(AcContext, Vec<AcItem>)> {
    build_completions_with_doc(src, cursor, None, None, plugin_items)
}

// ------------------------------------------------------------------ auto-closing & smart blocks

/// Strips a trailing single-line `-- ...` comment outside of string literals.
fn strip_line_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' || b == b'`' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn ends_with_keyword(s: &str, kw: &str) -> bool {
    if !s.ends_with(kw) {
        return false;
    }
    let prefix_len = s.len() - kw.len();
    if prefix_len == 0 {
        return true;
    }
    s[..prefix_len]
        .chars()
        .next_back()
        .is_none_or(|c| !is_ident_char(c))
}

/// Checks if `line` (a single line before Enter) opens a Luau block and returns
/// the corresponding closing keyword (`"end"` or `"until "`).
fn line_block_closer(raw_line: &str) -> Option<&'static str> {
    let trimmed = strip_line_comment(raw_line).trim();
    if trimmed.is_empty() {
        return None;
    }
    // `elseif ... then` continues an existing `if` block; do not insert another `end`.
    if trimmed.starts_with("elseif")
        && trimmed
            .as_bytes()
            .get(6)
            .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_')
    {
        return None;
    }
    if ends_with_keyword(trimmed, "repeat") {
        return Some("until ");
    }
    if ends_with_keyword(trimmed, "then") || ends_with_keyword(trimmed, "do") {
        return Some("end");
    }
    // Function header ending with `)` (or return type annotation like `): number`) without `end` on the same line.
    if !ends_with_keyword(trimmed, "end") {
        let tokens = tokenize(trimmed);
        let has_fn = tokens
            .iter()
            .any(|(r, t)| *t == Tok::Keyword && &trimmed[r.clone()] == "function");
        let has_end = tokens
            .iter()
            .any(|(r, t)| *t == Tok::Keyword && &trimmed[r.clone()] == "end");
        if has_fn && !has_end && trimmed.contains('(') && trimmed.contains(')') {
            return Some("end");
        }
    }
    None
}

/// Computes `(end_balance, repeat_balance)` across the whole Luau script.
/// Positive means there are more unclosed openers than closers.
fn block_balance(src: &str) -> (isize, isize) {
    let mut end_bal: isize = 0;
    let mut repeat_bal: isize = 0;
    let mut prev_sig: Option<(Tok, &str)> = None;
    for (range, tok) in tokenize(src) {
        let text = &src[range];
        if tok == Tok::Comment || (tok == Tok::Plain && text.trim().is_empty()) {
            continue;
        }
        if tok == Tok::Keyword {
            match text {
                // In Luau: `if ... then`, `for ... do`, `while ... do`, bare `do`,
                // and `function ...` each close with `end`. Counting `do` covers
                // `for`, `while`, and bare `do` without double-counting.
                // Skip `if` expressions (preceded by `=`, `(`, `,`, `{`, `return`, `and`, `or`, `not`, etc.).
                "if" => {
                    let is_if_expr = matches!(
                        prev_sig,
                        Some((Tok::Op, "=" | "(" | "," | "{" | "[" | "+" | "-" | "*" | "/" | ".."))
                            | Some((Tok::Keyword, "return" | "and" | "or" | "not"))
                    );
                    if !is_if_expr {
                        end_bal += 1;
                    }
                }
                "do" | "function" => end_bal += 1,
                "end" => end_bal -= 1,
                "repeat" => repeat_bal += 1,
                "until" => repeat_bal -= 1,
                _ => {}
            }
        }
        prev_sig = Some((tok, text));
    }
    (end_bal, repeat_bal)
}

fn matching_closer(open: char) -> Option<char> {
    match open {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '"' => Some('"'),
        '\'' => Some('\''),
        _ => None,
    }
}

fn is_closing_pair_char(c: char) -> bool {
    matches!(c, ')' | ']' | '}' | '"' | '\'')
}

/// Checks if `raw_line` continues an existing block and should indent the next
/// line without inserting a new closing keyword (`else`, `elseif ... then`).
fn line_opens_indent(raw_line: &str) -> bool {
    let trimmed = strip_line_comment(raw_line).trim();
    if trimmed.is_empty() {
        return false;
    }
    if ends_with_keyword(trimmed, "else") {
        return true;
    }
    if trimmed.starts_with("elseif")
        && trimmed
            .as_bytes()
            .get(6)
            .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_')
        && ends_with_keyword(trimmed, "then")
    {
        return true;
    }
    false
}

/// Applies smart newline auto-indentation and Luau block/bracket auto-closing
/// when a manual newline (`\n`) was just inserted ending at `new_cursor`.
///
/// Works for both single-char desktop `Key::Enter` and Android IME commits
/// (e.g. composing word + `\n` or replacing a selection with `\n` in one frame)
/// while rejecting multi-line pastes and backspaces.
fn apply_newline_auto_indent(
    prev_text: &str,
    new_text: &str,
    new_cursor: usize,
) -> Option<(String, usize)> {
    let prev_chars: Vec<char> = prev_text.chars().collect();
    let mut new_chars: Vec<char> = new_text.chars().collect();

    if new_cursor == 0 || new_cursor > new_chars.len() || new_chars[new_cursor - 1] != '\n' {
        return None;
    }

    // Verify that the suffix after `new_cursor` is unchanged and that the edit
    // inserted a short single-newline chunk ending right at `new_cursor`.
    let tail_len = new_chars.len() - new_cursor;
    if prev_chars.len() < tail_len
        || prev_chars[prev_chars.len() - tail_len..] != new_chars[new_cursor..]
    {
        return None;
    }
    let max_prefix = new_cursor.min(prev_chars.len() - tail_len);
    let prefix = prev_chars
        .iter()
        .zip(new_chars.iter())
        .take(max_prefix)
        .take_while(|(a, b)| a == b)
        .count();
    if prefix >= new_cursor {
        // Nothing new was inserted before `new_cursor` (e.g. Backspace landed after `\n`).
        return None;
    }
    let inserted = &new_chars[prefix..new_cursor];
    // Reject multi-line pastes or large single-line pastes ending in `\n`.
    if inserted.len() > 32 || inserted[..inserted.len() - 1].contains(&'\n') {
        return None;
    }

    let line_end = new_cursor - 1;
    let mut line_start = line_end;
    while line_start > 0 && new_chars[line_start - 1] != '\n' {
        line_start -= 1;
    }
    let prev_line: String = new_chars[line_start..line_end].iter().collect();
    let parent_indent: String = prev_line
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let indent_unit = if parent_indent.contains('\t') { "\t" } else { "    " };
    let middle_indent = format!("{parent_indent}{indent_unit}");
    let next_ch = new_chars.get(new_cursor).copied();

    // 1. Opening bracket (`{`, `(`, `[`): split pair if closing bracket is right after cursor,
    //    otherwise indent the new line one level deeper.
    let last_code_char = strip_line_comment(&prev_line).trim_end().chars().last();
    if let Some(open @ ('{' | '(' | '[')) = last_code_char {
        if next_ch == matching_closer(open) {
            let insert_str = format!("{middle_indent}\n{parent_indent}");
            let cursor_offset = middle_indent.chars().count();
            let insert_chars: Vec<char> = insert_str.chars().collect();
            new_chars.splice(new_cursor..new_cursor, insert_chars);
            return Some((new_chars.into_iter().collect(), new_cursor + cursor_offset));
        }
        let cursor_offset = middle_indent.chars().count();
        let insert_chars: Vec<char> = middle_indent.chars().collect();
        new_chars.splice(new_cursor..new_cursor, insert_chars);
        return Some((new_chars.into_iter().collect(), new_cursor + cursor_offset));
    }

    // 2. Luau block opener (`then`, `do`, `function(...)`, `repeat`):
    //    insert closer + indent when unbalanced, or indent one level deeper when already balanced.
    if let Some(closer) = line_block_closer(&prev_line) {
        let (end_bal, repeat_bal) = block_balance(new_text);
        let unbalanced = match closer {
            "until " => repeat_bal > 0,
            _ => end_bal > 0,
        };
        let cursor_offset = middle_indent.chars().count();
        if unbalanced {
            let insert_str = format!("{middle_indent}\n{parent_indent}{closer}");
            let insert_chars: Vec<char> = insert_str.chars().collect();
            new_chars.splice(new_cursor..new_cursor, insert_chars);
            return Some((new_chars.into_iter().collect(), new_cursor + cursor_offset));
        }
        let insert_chars: Vec<char> = middle_indent.chars().collect();
        new_chars.splice(new_cursor..new_cursor, insert_chars);
        return Some((new_chars.into_iter().collect(), new_cursor + cursor_offset));
    }

    // 3. Block continuation opener (`else`, `elseif ... then`): indent one level deeper.
    if line_opens_indent(&prev_line) {
        let cursor_offset = middle_indent.chars().count();
        let insert_chars: Vec<char> = middle_indent.chars().collect();
        new_chars.splice(new_cursor..new_cursor, insert_chars);
        return Some((new_chars.into_iter().collect(), new_cursor + cursor_offset));
    }

    // 4. Preserve parent indentation on normal Enter if indented.
    if !parent_indent.is_empty() {
        let indent_chars: Vec<char> = parent_indent.chars().collect();
        let len = indent_chars.len();
        new_chars.splice(new_cursor..new_cursor, indent_chars);
        return Some((new_chars.into_iter().collect(), new_cursor + len));
    }

    None
}

/// Applies auto-closing brackets/quotes, smart skip-over, smart backspace on
/// empty pairs, and smart Luau block auto-close / auto-indent on Enter by
/// diffing the text before and after a single `TextEdit` frame.
///
/// Returns `Some((updated_text, new_cursor_char_index))` if a transform applied.
fn apply_auto_edit(
    prev_text: &str,
    prev_cursor: usize,
    new_text: &str,
    new_cursor: usize,
) -> Option<(String, usize)> {
    let prev_chars: Vec<char> = prev_text.chars().collect();
    let mut new_chars: Vec<char> = new_text.chars().collect();

    // Case 1: Single character inserted at `prev_cursor` (`new_cursor == prev_cursor + 1`).
    if new_chars.len() == prev_chars.len() + 1 && new_cursor == prev_cursor + 1 && new_cursor >= 1 {
        let ch = new_chars[new_cursor - 1];
        let next_ch = new_chars.get(new_cursor).copied();
        let prev_ch = if new_cursor >= 2 {
            Some(new_chars[new_cursor - 2])
        } else {
            None
        };

        // 1a. Smart skip-over: typing a closing char right before an identical closing char.
        if is_closing_pair_char(ch) && next_ch == Some(ch) {
            // For quotes, avoid skipping if escaped (`\"`).
            if !(matches!(ch, '"' | '\'') && prev_ch == Some('\\')) {
                new_chars.remove(new_cursor - 1);
                return Some((new_chars.into_iter().collect(), new_cursor));
            }
        }

        // 1b. Auto-closing opening bracket or quote.
        if let Some(close) = matching_closer(ch) {
            let is_quote = matches!(ch, '"' | '\'');
            let skip_quote = is_quote
                && (prev_ch.is_some_and(|c| c == '\\' || is_ident_char(c))
                    || next_ch.is_some_and(is_ident_char));
            let skip_bracket = !is_quote && next_ch.is_some_and(is_ident_char);
            if !skip_quote && !skip_bracket {
                new_chars.insert(new_cursor, close);
                return Some((new_chars.into_iter().collect(), new_cursor));
            }
        }

        // 1c. Smart Luau block auto-close & auto-indent on Enter (`\n`).
        if ch == '\n' {
            return apply_newline_auto_indent(prev_text, new_text, new_cursor);
        }
    }

    // Case 2: Smart backspace deleting an empty pair `()`, `[]`, `{}`, `""`, `''`.
    if new_chars.len() + 1 == prev_chars.len()
        && prev_cursor == new_cursor + 1
        && new_cursor < prev_chars.len()
    {
        let deleted = prev_chars[new_cursor];
        if let Some(expected_close) = matching_closer(deleted) {
            if new_chars.get(new_cursor).copied() == Some(expected_close) {
                new_chars.remove(new_cursor);
                return Some((new_chars.into_iter().collect(), new_cursor));
            }
        }
    }

    // Case 3: Multi-character / Android IME commit ending with a single newline (`\n`).
    if new_cursor >= 1 && new_chars.get(new_cursor - 1) == Some(&'\n') {
        return apply_newline_auto_indent(prev_text, new_text, new_cursor);
    }

    None
}

// ------------------------------------------------------------------ syntax highlighting

#[derive(Debug, Clone, Copy, PartialEq)]
enum Tok {
    Plain,
    Keyword,
    Global,
    Str,
    Num,
    Comment,
    Op,
    Directive,
    Attribute,
    Type,
}

const LUAU_TYPE_NAMES: &[&str] = &[
    "number", "string", "boolean", "table", "any", "unknown", "never", "thread", "buffer",
    "Vector3", "Vector2", "CFrame", "Color3", "UDim2", "UDim", "Instance", "BasePart",
    "Model", "Player", "Script", "LocalScript", "ModuleScript", "EnumItem",
    "RBXScriptSignal", "RBXScriptConnection",
];

/// Splits Luau source into coloured spans (byte ranges).
fn tokenize(src: &str) -> Vec<(std::ops::Range<usize>, Tok)> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    // `[[ ... ]]` / `[==[ ... ]==]` long brackets; returns the end index.
    let long_bracket = |at: usize| -> Option<usize> {
        if b.get(at) != Some(&b'[') {
            return None;
        }
        let mut j = at + 1;
        let mut level = 0;
        while b.get(j) == Some(&b'=') {
            level += 1;
            j += 1;
        }
        if b.get(j) != Some(&b'[') {
            return None;
        }
        let close: String = format!("]{}]", "=".repeat(level));
        Some(
            src[j + 1..]
                .find(&close)
                .map(|p| j + 1 + p + close.len())
                .unwrap_or(src.len()),
        )
    };
    while i < b.len() {
        let c = b[i];
        let start = i;
        if c == b'-' && b.get(i + 1) == Some(&b'-') {
            let is_long = long_bracket(i + 2);
            i = is_long
                .unwrap_or_else(|| src[i..].find('\n').map(|p| i + p).unwrap_or(src.len()));
            let is_directive = is_long.is_none()
                && b.get(start + 2) == Some(&b'!')
                && {
                    let dir_word = src[start + 3..i]
                        .trim_start()
                        .split_whitespace()
                        .next()
                        .unwrap_or("");
                    matches!(
                        dir_word,
                        "strict" | "nonstrict" | "nocheck" | "native" | "nolint" | "optimize"
                    )
                };
            out.push((start..i, if is_directive { Tok::Directive } else { Tok::Comment }));
        } else if c == b'@'
            && b.get(i + 1).is_some_and(|ch| ch.is_ascii_alphabetic() || *ch == b'_')
        {
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push((start..i, Tok::Attribute));
        } else if c == b'"' || c == b'\'' || c == b'`' {
            i += 1;
            while i < b.len() && b[i] != c && b[i] != b'\n' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(b.len());
            out.push((start..i, Tok::Str));
        } else if let Some(end) = (c == b'[').then(|| long_bracket(i)).flatten() {
            i = end;
            out.push((start..i, Tok::Str));
        } else if c.is_ascii_digit()
            || (c == b'.' && b.get(i + 1).is_some_and(|d| d.is_ascii_digit()))
        {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.' || b[i] == b'_') {
                i += 1;
            }
            out.push((start..i, Tok::Num));
        } else if c.is_ascii_alphabetic() || c == b'_' {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let word = &src[start..i];
            let after_dot = start > 0 && (b[start - 1] == b'.' || b[start - 1] == b':');
            let is_export_kw = word == "export" && !after_dot && {
                let rest = src[i..].trim_start_matches([' ', '\t']);
                let next_end = rest
                    .find(|c: char| !is_ident_char(c))
                    .unwrap_or(rest.len());
                matches!(&rest[..next_end], "local" | "const" | "function" | "type")
            };
            let is_type_pos = !after_dot && LUAU_TYPE_NAMES.contains(&word) && {
                let before = src[..start].trim_end_matches([' ', '\t']);
                let after = src[i..].trim_start_matches([' ', '\t']);
                let preceded_by_type_op = before.ends_with(':')
                    || before.ends_with("->")
                    || before.ends_with('|')
                    || before.ends_with('&');
                let followed_by_call = after.starts_with('(') || after.starts_with('.');
                preceded_by_type_op && !followed_by_call
            };
            let t = if KEYWORDS.contains(&word) || is_export_kw {
                Tok::Keyword
            } else if is_type_pos {
                Tok::Type
            } else if GLOBALS.contains(&word) && !after_dot {
                Tok::Global
            } else {
                Tok::Plain
            };
            out.push((start..i, t));
        } else if c.is_ascii_punctuation() {
            i += 1;
            out.push((start..i, Tok::Op));
        } else {
            // Whitespace and anything else (including multi-byte UTF-8).
            i += 1;
            while i < b.len() && !src.is_char_boundary(i) {
                i += 1;
            }
            out.push((start..i, Tok::Plain));
        }
    }
    out
}

/// Byte range of a 1-based line.
fn line_range(src: &str, line: usize) -> Option<std::ops::Range<usize>> {
    let mut start = 0;
    for (n, l) in src.split('\n').enumerate() {
        if n + 1 == line {
            return Some(start..start + l.len());
        }
        start += l.len() + 1;
    }
    None
}

/// Finds all non-overlapping occurrences of `query` in `text`, returning
/// `(byte_range, char_range)` pairs. Safe for arbitrary UTF-8.
pub(crate) fn find_matches_in_text(
    text: &str,
    query: &str,
    match_case: bool,
) -> Vec<(std::ops::Range<usize>, std::ops::Range<usize>)> {
    if query.is_empty() {
        return Vec::new();
    }
    if match_case {
        let mut out = Vec::new();
        let mut cur_byte = 0usize;
        let mut cur_char = 0usize;
        let q_chars = query.chars().count();
        for (b_start, m) in text.match_indices(query) {
            cur_char += text[cur_byte..b_start].chars().count();
            cur_byte = b_start;
            let b_end = b_start + m.len();
            out.push((b_start..b_end, cur_char..cur_char + q_chars));
        }
        return out;
    }
    if query.is_ascii() {
        let mut out = Vec::new();
        let tb = text.as_bytes();
        let qb = query.as_bytes();
        let qlen = qb.len();
        if qlen > tb.len() {
            return out;
        }
        let mut i = 0usize;
        let mut cur_byte = 0usize;
        let mut cur_char = 0usize;
        while i + qlen <= tb.len() {
            if tb[i..i + qlen].eq_ignore_ascii_case(qb) {
                cur_char += text[cur_byte..i].chars().count();
                cur_byte = i;
                out.push((i..i + qlen, cur_char..cur_char + qlen));
                i += qlen;
            } else {
                i += 1;
            }
        }
        return out;
    }
    let q_lower: Vec<char> = query.to_lowercase().chars().collect();
    if q_lower.is_empty() {
        return Vec::new();
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let text_len = text.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let mut qi = 0usize;
        let mut j = i;
        while j < chars.len() && qi < q_lower.len() {
            let mut ok = true;
            for lc in chars[j].1.to_lowercase() {
                if qi < q_lower.len() && lc == q_lower[qi] {
                    qi += 1;
                } else {
                    ok = false;
                    break;
                }
            }
            if !ok {
                break;
            }
            j += 1;
        }
        if qi == q_lower.len() && j > i {
            let b_start = chars[i].0;
            let b_end = if j < chars.len() { chars[j].0 } else { text_len };
            out.push((b_start..b_end, i..j));
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

/// Replaces all non-overlapping occurrences of `query` with `replacement` in `text`.
/// Returns `(updated_text, replacement_count)`.
pub(crate) fn replace_all_in_text(
    text: &str,
    query: &str,
    replacement: &str,
    match_case: bool,
) -> (String, usize) {
    let matches = find_matches_in_text(text, query, match_case);
    if matches.is_empty() {
        return (text.to_string(), 0);
    }
    let count = matches.len();
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;
    for (b_range, _) in matches {
        out.push_str(&text[last..b_range.start]);
        out.push_str(replacement);
        last = b_range.end;
    }
    out.push_str(&text[last..]);
    (out, count)
}

/// Toggles `-- ` Luau line comments on the current line or all lines spanned by
/// `sel_start..=sel_end` (character indices). Returns `(new_text, new_lo, new_hi)`.
fn toggle_comment_lines(text: &str, sel_start: usize, sel_end: usize) -> (String, usize, usize) {
    let total_chars = text.chars().count();
    let lo = sel_start.min(sel_end).min(total_chars);
    let hi = sel_start.max(sel_end).min(total_chars);

    let lines: Vec<&str> = text.split('\n').collect();
    let mut line_starts: Vec<usize> = Vec::with_capacity(lines.len());
    let mut acc = 0usize;
    for l in &lines {
        line_starts.push(acc);
        acc += l.chars().count() + 1;
    }

    let find_line = |ci: usize| -> usize {
        match line_starts.binary_search(&ci) {
            Ok(idx) => idx,
            Err(idx) => idx.saturating_sub(1),
        }
    };

    let start_line = find_line(lo);
    let mut end_line = find_line(hi);
    if hi > lo && end_line > start_line && hi == line_starts[end_line] {
        end_line -= 1;
    }

    let single_line = start_line == end_line;
    let has_non_empty = (start_line..=end_line).any(|i| !lines[i].trim().is_empty());

    let all_commented = (start_line..=end_line)
        .filter(|&i| !has_non_empty || !lines[i].trim().is_empty())
        .all(|i| lines[i].trim_start().starts_with("--"));

    let min_indent: usize = if !all_commented && has_non_empty {
        (start_line..=end_line)
            .filter(|&i| !lines[i].trim().is_empty())
            .map(|i| lines[i].bytes().take_while(|&b| b == b' ' || b == b'\t').count())
            .min()
            .unwrap_or(0)
    } else {
        0
    };

    let mut new_lines: Vec<String> = Vec::with_capacity(lines.len());
    let mut edits: Vec<(usize, isize)> = Vec::with_capacity(lines.len());

    for (i, &line) in lines.iter().enumerate() {
        if i < start_line || i > end_line {
            new_lines.push(line.to_string());
            edits.push((0, 0));
            continue;
        }
        if all_commented {
            let indent = line.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
            let rest = &line[indent..];
            if let Some(after) = rest.strip_prefix("-- ") {
                new_lines.push(format!("{}{}", &line[..indent], after));
                edits.push((indent, -3));
            } else if let Some(after) = rest.strip_prefix("--") {
                new_lines.push(format!("{}{}", &line[..indent], after));
                edits.push((indent, -2));
            } else {
                new_lines.push(line.to_string());
                edits.push((0, 0));
            }
        } else if single_line || !line.trim().is_empty() {
            let col = min_indent.min(line.len());
            let mut s = String::with_capacity(line.len() + 3);
            s.push_str(&line[..col]);
            s.push_str("-- ");
            s.push_str(&line[col..]);
            new_lines.push(s);
            edits.push((col, 3));
        } else {
            new_lines.push(line.to_string());
            edits.push((0, 0));
        }
    }

    let new_text = new_lines.join("\n");
    let new_total = new_text.chars().count();

    let map_pos = |pos: usize| -> usize {
        let ln = find_line(pos);
        let delta_before: isize = edits[..ln].iter().map(|&(_, d)| d).sum();
        let (edit_col, line_delta) = edits[ln];
        let col = pos.saturating_sub(line_starts[ln]);
        let line_adj = if line_delta > 0 {
            if col >= edit_col { line_delta } else { 0 }
        } else if line_delta < 0 {
            let removed = (-line_delta) as usize;
            if col >= edit_col + removed {
                line_delta
            } else if col > edit_col {
                -((col - edit_col) as isize)
            } else {
                0
            }
        } else {
            0
        };
        let mapped = (pos as isize + delta_before + line_adj).max(0) as usize;
        mapped.min(new_total)
    };

    let new_lo = map_pos(lo);
    let new_hi = map_pos(hi);
    (new_text, new_lo, new_hi)
}

/// 1-based line number of `byte_idx` in `text`.
fn line_of_byte(text: &str, byte_idx: usize) -> usize {
    let end = byte_idx.min(text.len());
    text.as_bytes()[..end].iter().filter(|&&b| b == b'\n').count() + 1
}

/// A highlighted layout job; the error line gets a red wavy-looking underline.
pub fn highlight(src: &str, error_line: Option<usize>, font: FontId) -> LayoutJob {
    highlight_with_matches(src, error_line, font, &[], None)
}

fn highlight_with_matches(
    src: &str,
    error_line: Option<usize>,
    font: FontId,
    matches: &[std::ops::Range<usize>],
    active_match: Option<usize>,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    let err = error_line.and_then(|l| line_range(src, l));
    // Studio Settings > Script Editor > Theme (with automatic light-theme legibility when at schema defaults).
    let pal = crate::studio_ui::theme::current();
    let sc = crate::studio_settings::script_colors();
    let default_dark_bg = Color32::from_rgb(32, 34, 39);
    let default_dark_text = Color32::from_rgb(188, 190, 200);
    let use_light_syntax = pal.is_light && sc.background == default_dark_bg && sc.text == default_dark_text;
    let mut m_cursor = 0usize;
    for (range, tok) in tokenize(src) {
        let type_col = crate::studio_settings::color("Studio", "TypeColor", Color32::from_rgb(82, 139, 255));
        let color = if use_light_syntax {
            match tok {
                Tok::Plain => pal.text,
                Tok::Keyword => Color32::from_rgb(180, 45, 110),
                Tok::Global => pal.accent,
                Tok::Str => Color32::from_rgb(24, 128, 72),
                Tok::Num => Color32::from_rgb(176, 98, 16),
                Tok::Comment => pal.text_dim,
                Tok::Op => pal.text_muted,
                Tok::Directive => Color32::from_rgb(138, 43, 180),
                Tok::Attribute => Color32::from_rgb(176, 108, 12),
                Tok::Type => Color32::from_rgb(16, 124, 148),
            }
        } else {
            match tok {
                Tok::Plain => sc.text,
                Tok::Keyword => sc.keyword,
                Tok::Global => sc.builtin,
                Tok::Str => sc.string,
                Tok::Num => sc.number,
                Tok::Comment => sc.comment,
                Tok::Op => sc.operator,
                Tok::Directive => Color32::from_rgb(198, 120, 221),
                Tok::Attribute => Color32::from_rgb(229, 192, 123),
                Tok::Type => type_col,
            }
        };
        while m_cursor < matches.len() && matches[m_cursor].end <= range.start {
            m_cursor += 1;
        }
        // Split the token where it crosses into / out of the error line or find matches.
        let mut cuts = vec![range.start, range.end];
        if let Some(e) = &err {
            for p in [e.start, e.end] {
                if p > range.start && p < range.end {
                    cuts.push(p);
                }
            }
        }
        let mut mi = m_cursor;
        while mi < matches.len() && matches[mi].start < range.end {
            let m = &matches[mi];
            for p in [m.start, m.end] {
                if p > range.start && p < range.end {
                    cuts.push(p);
                }
            }
            mi += 1;
        }
        cuts.sort_unstable();
        cuts.dedup();
        for w in cuts.windows(2) {
            let (a, z) = (w[0], w[1]);
            if a == z {
                continue;
            }
            let on_err = err
                .as_ref()
                .is_some_and(|e| a >= e.start && z <= e.end && e.start != e.end);
            let mut match_bg: Option<Color32> = None;
            let mut mj = m_cursor;
            while mj < matches.len() && matches[mj].start < z {
                let m = &matches[mj];
                if a >= m.start && z <= m.end && m.start != m.end {
                    match_bg = Some(if active_match == Some(mj) {
                        Color32::from_rgba_unmultiplied(
                            pal.warning.r(),
                            pal.warning.g(),
                            pal.warning.b(),
                            if pal.is_light { 135 } else { 115 },
                        )
                    } else {
                        Color32::from_rgba_unmultiplied(
                            pal.warning.r(),
                            pal.warning.g(),
                            pal.warning.b(),
                            if pal.is_light { 70 } else { 55 },
                        )
                    });
                    break;
                }
                mj += 1;
            }
            let background = match_bg.unwrap_or_else(|| {
                if on_err {
                    pal.danger.linear_multiply(0.14)
                } else {
                    Color32::TRANSPARENT
                }
            });
            let fmt = TextFormat {
                font_id: font.clone(),
                color,
                italics: tok == Tok::Comment,
                underline: if on_err {
                    Stroke::new(1.5, pal.danger)
                } else {
                    Stroke::NONE
                },
                background,
                ..Default::default()
            };
            job.append(&src[a..z], 0.0, fmt);
        }
    }
    job
}

// ------------------------------------------------------------------ state structs

#[derive(Default)]
struct AutocompleteState {
    open: bool,
    items: Vec<AcItem>,
    selected: usize,
    /// True once the user explicitly navigates suggestions via arrow keys.
    user_navigated: bool,
    /// True when the typed token already exactly matches a locally defined identifier.
    exact_local_match: bool,
    replace_start: usize,
    /// Cursor index at which the popup was opened/updated.
    cursor: usize,
    /// Screen position for the popup anchor (bottom-left and top-left of caret).
    caret_bottom: Option<egui::Pos2>,
    caret_top: Option<egui::Pos2>,
    /// Consecutive Backspace presses/deletions.
    consecutive_backspaces: u8,
    /// Suppresses on-type autocomplete after 2 consecutive backspaces until
    /// the user types a non-whitespace identifier char or moves to a new word/line.
    suppressed_by_backspace: bool,
    suppressed_line: Option<usize>,
    suppressed_word_start: Option<usize>,
}

impl AutocompleteState {
    fn cursor_line_and_word_start(text: &str, cursor: usize) -> (usize, usize) {
        let chars: Vec<char> = text.chars().collect();
        let cur = cursor.min(chars.len());
        let mut line = 0usize;
        for &c in &chars[..cur] {
            if c == '\n' {
                line += 1;
            }
        }
        let mut ws = cur;
        while ws > 0 && is_ident_char(chars[ws - 1]) {
            ws -= 1;
        }
        (line, ws)
    }

    fn is_backspace_edit(
        prev_text: &str,
        prev_cursor: Option<usize>,
        new_text: &str,
        new_cursor: Option<usize>,
        backspace_key_pressed: bool,
    ) -> bool {
        let prev_chars: Vec<char> = prev_text.chars().collect();
        let new_chars: Vec<char> = new_text.chars().collect();
        if backspace_key_pressed && new_chars.len() <= prev_chars.len() {
            return true;
        }
        if let (Some(pc), Some(nc)) = (prev_cursor, new_cursor) {
            if nc < pc
                && new_chars.len() < prev_chars.len()
                && pc <= prev_chars.len()
                && nc <= new_chars.len()
                && prev_chars[..nc] == new_chars[..nc]
            {
                let suffix_normal = prev_chars[pc..] == new_chars[nc..];
                let suffix_smart_pair = pc + 1 <= prev_chars.len() && prev_chars[pc + 1..] == new_chars[nc..];
                if suffix_normal || suffix_smart_pair {
                    return true;
                }
            }
        }
        false
    }

    fn record_edit(
        &mut self,
        prev_text: &str,
        prev_cursor: Option<usize>,
        new_text: &str,
        new_cursor: Option<usize>,
        backspace_key_pressed: bool,
    ) {
        if Self::is_backspace_edit(prev_text, prev_cursor, new_text, new_cursor, backspace_key_pressed) {
            self.consecutive_backspaces = self.consecutive_backspaces.saturating_add(1);
            if self.consecutive_backspaces >= 2 {
                self.suppressed_by_backspace = true;
                self.open = false;
                self.items.clear();
                self.user_navigated = false;
                self.exact_local_match = false;
                if let Some(cur) = new_cursor {
                    let (line, ws) = Self::cursor_line_and_word_start(new_text, cur);
                    self.suppressed_line = Some(line);
                    self.suppressed_word_start = Some(ws);
                }
            }
            return;
        }
        self.consecutive_backspaces = 0;
        if self.suppressed_by_backspace {
            let chars: Vec<char> = new_text.chars().collect();
            let typed_ident = new_cursor.is_some_and(|cur| {
                let c = cur.min(chars.len());
                c > 0 && is_ident_char(chars[c - 1])
            });
            let moved_word_or_line = new_cursor.is_some_and(|cur| {
                let (line, ws) = Self::cursor_line_and_word_start(new_text, cur);
                self.suppressed_line != Some(line) || self.suppressed_word_start != Some(ws)
            });
            if typed_ident || moved_word_or_line {
                self.suppressed_by_backspace = false;
                self.suppressed_line = None;
                self.suppressed_word_start = None;
            }
        }
    }

    fn record_cursor_move(&mut self, text: &str, cursor: usize) {
        if cursor != self.cursor {
            self.consecutive_backspaces = 0;
        }
        if self.suppressed_by_backspace {
            let (line, ws) = Self::cursor_line_and_word_start(text, cursor);
            if self.suppressed_line != Some(line) || self.suppressed_word_start != Some(ws) {
                self.suppressed_by_backspace = false;
                self.suppressed_line = None;
                self.suppressed_word_start = None;
            }
        }
    }

    fn can_accept_on_enter_or_tab(&self) -> bool {
        self.open && !self.items.is_empty() && (!self.exact_local_match || self.user_navigated)
    }

    fn update_from_completions(
        &mut self,
        text: &str,
        cur: usize,
        ac_ctx: &AcContext,
        items: Vec<AcItem>,
        dynamic_locals: &[String],
    ) {
        let chars: Vec<char> = text.chars().collect();
        let end = cur.min(chars.len());
        let start = ac_ctx.replace_start.min(end);
        let typed: String = chars[start..end].iter().collect();
        let exact_local = !typed.is_empty()
            && (dynamic_locals.iter().any(|ident| ident == &typed)
                || items.iter().any(|it| it.kind == AcKind::Local && it.insert == typed));
        self.open = true;
        self.replace_start = ac_ctx.replace_start;
        self.cursor = cur;
        self.items = items;
        self.selected = 0;
        self.user_navigated = false;
        self.exact_local_match = exact_local;
    }
}

#[derive(Default, Clone)]
struct FindReplaceState {
    open: bool,
    show_replace: bool,
    query: String,
    replace: String,
    match_case: bool,
    active_match: usize,
    focus_find: bool,
    focus_replace: bool,
}

#[derive(Default, Clone)]
struct GotoLineState {
    open: bool,
    input: String,
    focus_input: bool,
}

pub struct ScriptBuf {
    pub text: String,
    last_doc_source: String,
    pub error: Option<(usize, String)>,
    pub diagnostics: Vec<crate::luau_intellisense::ScriptDiagnostic>,
    diag_settings_sig: (bool, u32, bool, bool, bool),
    checked: Option<String>,
    edited: Instant,
    /// Plugins' ScriptEditorService analysis results (line, message) and
    /// autocomplete items (label, text) for the text they were made for.
    plugin_diags: Vec<(i64, String)>,
    plugin_checked: Option<String>,
    completions: Vec<(String, String)>,
    /// Built-in + merged Luau autocomplete popup state.
    ac: AutocompleteState,
    /// In-editor Find & Replace bar state.
    find: FindReplaceState,
    /// In-editor Go to Line bar state.
    goto_bar: GotoLineState,
    /// Pending toggle-comment action triggered externally (e.g. from menu bar).
    pending_toggle_comment: bool,
}

#[derive(Default)]
pub struct ScriptTabs {
    pub bufs: HashMap<Ref, ScriptBuf>,
    /// Lines (1-based) to put the cursor on and scroll to once the tab
    /// draws (the profiler's "Open script at line N").
    pub goto: HashMap<Ref, usize>,
    /// Script currently maximized to fill the whole CentralPanel/screen.
    pub maximized: Option<Ref>,
    /// User's chosen orientation while actively editing a script
    /// (`true` = Portrait, `false` = Landscape).
    pub script_portrait: bool,
    /// Last orientation pushed to Android via `sync_orientation`.
    last_applied_portrait: Option<bool>,
    /// Portrait-only helper bar: when true, arrows and center-snap slider hold Shift to select text.
    pub portrait_select_mode: bool,
    /// Portrait-only helper bar: normalized offset in [-1.0, 1.0] for the spring-back cursor slider.
    pub portrait_slider_norm: f32,
    /// Portrait-only helper bar: accumulated fractional cursor steps while sliding.
    pub portrait_slide_accum: f32,
    /// Portrait-only helper bar: screen rect of the slider (registered in direct_drag).
    pub portrait_slider_rect: Option<egui::Rect>,
    /// Portrait-only helper bar: egui events queued for the next frame's raw_input_hook.
    pub portrait_queued_events: Vec<egui::Event>,
    /// True while the user is tapping/holding/dragging anything in the Portrait helper bar
    /// so Android never hides the soft keyboard during a bar button tap.
    pub portrait_bar_keep_kb: bool,
    /// Multi-frame hold counter keeping Gboard & editor focus alive across tap-release frames.
    pub portrait_bar_keep_kb_frames: u8,
    /// Brief status toast shown in the Script Editor toolbar: `(message, is_warning, created_at)`.
    pub save_toast: Option<(String, bool, Instant)>,
}

impl ScriptTabs {
    /// Opens the in-editor Find bar for script `r`.
    pub fn open_find(&mut self, r: Ref) {
        if let Some(buf) = self.bufs.get_mut(&r) {
            buf.find.open = true;
            buf.find.show_replace = false;
            buf.find.focus_find = true;
            buf.goto_bar.open = false;
        }
    }

    /// Opens the in-editor Find & Replace bar for script `r`.
    pub fn open_replace(&mut self, r: Ref) {
        if let Some(buf) = self.bufs.get_mut(&r) {
            buf.find.open = true;
            buf.find.show_replace = true;
            if buf.find.query.is_empty() {
                buf.find.focus_find = true;
            } else {
                buf.find.focus_replace = true;
            }
            buf.goto_bar.open = false;
        }
    }

    /// Opens the in-editor Go to Line bar for script `r`.
    pub fn open_goto_line(&mut self, r: Ref) {
        if let Some(buf) = self.bufs.get_mut(&r) {
            buf.goto_bar.open = true;
            buf.goto_bar.input.clear();
            buf.goto_bar.focus_input = true;
        }
    }

    /// Queues a Toggle Comment action on the current line / selection for script `r`.
    pub fn toggle_comment(&mut self, r: Ref) {
        if let Some(buf) = self.bufs.get_mut(&r) {
            buf.pending_toggle_comment = true;
        }
    }
}

fn apply_android_orientation(portrait: bool) {
    #[cfg(target_os = "android")]
    crate::android::orientation::set_portrait(portrait);
    #[cfg(not(target_os = "android"))]
    let _ = portrait;
}

impl Editor {
    /// Returns `true` when a Script Editor tab is currently maximized to
    /// fullscreen (and not suppressed by an active Playtest).
    pub fn is_script_maximized(&self) -> bool {
        self.maximized_script().is_some()
    }

    /// Returns the maximized script `Ref` if fullscreen Script Editor mode is
    /// active and the script still exists in the current DataModel.
    pub fn maximized_script(&self) -> Option<Ref> {
        if self.game.play.is_some() {
            return None;
        }
        self.scripts
            .maximized
            .filter(|&r| self.game.doc.dom.get_by_ref(r).is_some())
    }

    /// Explicitly sets or clears fullscreen Script Editor mode.
    pub fn set_script_maximized(&mut self, script: Option<Ref>) {
        self.scripts.maximized = script;
    }

    /// Renders the maximized Script Editor filling the provided `ui` (typically
    /// a fullscreen `CentralPanel` in `src/app.rs`). Returns `true` if a
    /// maximized script was rendered.
    pub fn maximized_script_ui(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(r) = self.maximized_script() else {
            if self.game.play.is_none() {
                self.scripts.maximized = None;
            }
            return false;
        };
        self.script_tab_ui(ui, r);
        true
    }

    /// Returns whether the user prefers Portrait orientation while scripting.
    pub fn is_script_portrait(&self) -> bool {
        self.scripts.script_portrait
    }

    /// Updates the desired Script Editor orientation preference.
    pub fn set_script_portrait(&mut self, portrait: bool) {
        self.scripts.script_portrait = portrait;
    }

    /// Synchronizes Android screen orientation with Script Editor activity:
    /// automatically locks back to Landscape (`set_portrait(false)`) whenever
    /// the user is NOT actively in the Script Editor (e.g. switches to the 3D
    /// viewport, closes/minimizes the script tab, or starts Playtest), and
    /// restores the user's chosen orientation when actively scripting.
    pub fn sync_orientation(&mut self, script_editor_active: bool) {
        let want_portrait =
            script_editor_active && self.game.play.is_none() && self.scripts.script_portrait;
        if self.scripts.last_applied_portrait != Some(want_portrait) {
            self.scripts.last_applied_portrait = Some(want_portrait);
            apply_android_orientation(want_portrait);
        }
    }

    /// Returns the currently active script tab's `Ref` if one is open and
    /// present in the current DataModel.
    pub fn active_script_tab(&self) -> Option<Ref> {
        self.maximized_script()
            .or_else(crate::plugin_host::script_docs::active)
            .filter(|&r| self.game.doc.dom.get_by_ref(r).is_some())
    }

    fn ensure_script_buf(&mut self, r: Ref) {
        if self.scripts.bufs.contains_key(&r) {
            return;
        }
        let source = match self.game.doc.prop(r, "Source") {
            Some(Variant::String(s)) => s,
            _ => String::new(),
        };
        self.scripts.bufs.insert(
            r,
            ScriptBuf {
                text: source.clone(),
                last_doc_source: source,
                error: None,
                diagnostics: Vec::new(),
                diag_settings_sig: (true, 0, true, true, true),
                checked: None,
                edited: Instant::now(),
                plugin_diags: Vec::new(),
                plugin_checked: None,
                completions: Vec::new(),
                ac: AutocompleteState::default(),
                find: FindReplaceState::default(),
                goto_bar: GotoLineState::default(),
                pending_toggle_comment: false,
            },
        );
    }

    /// Opens the in-editor Find bar for the active script tab.
    pub fn open_find(&mut self) {
        if let Some(r) = self.active_script_tab() {
            self.ensure_script_buf(r);
            self.scripts.open_find(r);
        }
    }

    /// Opens the in-editor Find & Replace bar for the active script tab.
    pub fn open_replace(&mut self) {
        if let Some(r) = self.active_script_tab() {
            self.ensure_script_buf(r);
            self.scripts.open_replace(r);
        }
    }

    /// Opens the in-editor Go to Line bar for the active script tab.
    pub fn open_goto_line(&mut self) {
        if let Some(r) = self.active_script_tab() {
            self.ensure_script_buf(r);
            self.scripts.open_goto_line(r);
        }
    }

    /// Toggles `-- ` comments on the active script tab's current line or selection.
    pub fn toggle_comment(&mut self, ctx: &egui::Context) {
        if let Some(r) = self.active_script_tab() {
            self.ensure_script_buf(r);
            self.scripts.toggle_comment(r);
            ctx.request_repaint();
        }
    }

    pub fn script_title(&self, r: Ref) -> String {
        match self.game.doc.dom.get_by_ref(r) {
            Some(i) => i.name.clone(),
            None => "Script".to_string(),
        }
    }

    /// Saves the current buffer/source of script `r` from Playtest mode back
    /// into the Edit DataModel (`play_saved_doc`), matching by `Ref` or
    /// hierarchical path (including StarterPlayerScripts / StarterGui /
    /// StarterPack / StarterCharacterScripts runtime clones).
    pub fn save_playtest_script_to_edit(&mut self, r: Ref) -> bool {
        if self.game.play.is_none() {
            return false;
        }
        let text = self
            .scripts
            .bufs
            .get(&r)
            .map(|b| b.text.clone())
            .or_else(|| match self.game.doc.prop(r, "Source") {
                Some(Variant::String(s)) => Some(s),
                _ => None,
            })
            .or_else(|| {
                self.game.play_saved_doc().and_then(|d| match d.prop(r, "Source") {
                    Some(Variant::String(s)) => Some(s),
                    _ => None,
                })
            });
        let Some(text) = text else {
            let msg = "Could not read script source to save to Edit mode".to_string();
            self.scripts.save_toast = Some((msg.clone(), true, Instant::now()));
            self.warn(msg);
            return false;
        };

        // Keep live Playtest doc in sync with buffer if present.
        if self.game.doc.dom.get_by_ref(r).is_some() {
            let cur_live = match self.game.doc.prop(r, "Source") {
                Some(Variant::String(s)) => Some(s),
                _ => None,
            };
            if cur_live.as_deref() != Some(text.as_str()) {
                self.game.doc.set_props(
                    "Edit script",
                    vec![(r, rbx_dom_weak::ustr("Source"), Variant::String(text.clone()))],
                    Some(format!("source:{r:?}")),
                );
                if let Some(b) = self.scripts.bufs.get_mut(&r) {
                    b.last_doc_source = text.clone();
                }
            }
        }

        let lookup = ScriptLookupInfo::from_doc(&self.game.doc, r);
        let res = match self.game.play_saved_doc_mut() {
            Some(edit_doc) => save_script_source_with_lookup(edit_doc, &lookup, &text),
            None => Err("Edit DataModel is unavailable".to_string()),
        };
        match res {
            Ok((_edit_ref, script_name)) => {
                let msg = format!("Saved {script_name} to Edit mode");
                self.scripts.save_toast = Some((msg.clone(), false, Instant::now()));
                self.info(msg);
                true
            }
            Err(err_msg) => {
                self.scripts.save_toast = Some((err_msg.clone(), true, Instant::now()));
                self.warn(err_msg);
                false
            }
        }
    }

    pub fn script_tab_ui(&mut self, ui: &mut egui::Ui, r: Ref) {
        // If a script tab was opened in Edit mode before starting Playtest,
        // seamlessly resolve it to its live Playtest counterpart by path.
        let r = if self.game.doc.dom.get_by_ref(r).is_none() {
            self.game
                .play_saved_doc()
                .and_then(|edit_doc| find_matching_script_in_edit_doc(edit_doc, &self.game.doc, r))
                .unwrap_or(r)
        } else {
            r
        };
        self.live_draft_toolbar(ui, r);
        let Some(inst) = self.game.doc.dom.get_by_ref(r) else {
            ui.add_space(12.0);
            let pal = crate::studio_ui::theme::current();
            ui.label(RichText::new("This script is not in the DataModel being shown (it may belong to the edit copy while playing).").color(pal.text_dim));
            return;
        };
        let class = inst.class.to_string();
        let source = match self.game.doc.prop(r, "Source") {
            Some(Variant::String(s)) => s,
            _ => String::new(),
        };
        let full_name = self.full_name(r);
        let follow_live_source = self.live_script_has_draft(r) == Some(false);
        // A tab on screen is an open ScriptEditorService document.
        if !crate::plugin_host::script_docs::is_open(r) {
            crate::plugin_host::script_docs::open(r, None, true);
        }
        let buf = self.scripts.bufs.entry(r).or_insert_with(|| ScriptBuf {
            text: source.clone(),
            last_doc_source: source.clone(),
            error: None,
            diagnostics: Vec::new(),
            diag_settings_sig: (true, 0, true, true, true),
            checked: None,
            edited: Instant::now(),
            plugin_diags: Vec::new(),
            plugin_checked: None,
            completions: Vec::new(),
            ac: AutocompleteState::default(),
            find: FindReplaceState::default(),
            goto_bar: GotoLineState::default(),
            pending_toggle_comment: false,
        });
        let editor_id = egui::Id::new(("script_text", r));
        let goto = self.scripts.goto.get(&r).copied();
        let find_id = egui::Id::new(("script_find_input", r));
        let replace_id = egui::Id::new(("script_replace_input", r));
        let goto_id = egui::Id::new(("script_goto_input", r));
        let focused = ui.ctx().memory(|m| m.has_focus(editor_id));
        let any_script_focus = focused
            || ui.ctx().memory(|m| {
                m.has_focus(find_id) || m.has_focus(replace_id) || m.has_focus(goto_id)
            });
        if any_script_focus {
            crate::plugin_host::script_docs::set_active(Some(r));
        }
        // Undo/redo, plugin edit, or Team Create change elsewhere: follow the document,
        // even while focused when the DataModel's Source diverged from our last seen doc source.
        if source != buf.last_doc_source || ((!focused || follow_live_source) && buf.text != source) {
            buf.text = source.clone();
            buf.last_doc_source = source.clone();
            buf.checked = None;
            buf.ac.open = false;
        }
        let enable_analysis = crate::studio_settings::flag("Studio", "Enable Script Analysis", true);
        let default_mode_idx = match crate::studio_settings::get("Studio", "DefaultTypeCheckMode") {
            Some(crate::studio_settings::Val::Enum(v)) => v,
            _ => 0,
        };
        let enable_type_checking = crate::studio_settings::flag("Studio", "EnableLuauTypeChecking", true);
        let enable_unused_lint = crate::studio_settings::flag("Studio", "EnableUnusedLocalLint", true);
        let enable_deprecated_lint = crate::studio_settings::flag("Studio", "EnableDeprecatedApiLint", true);
        let diag_sig = (
            enable_analysis,
            default_mode_idx,
            enable_type_checking,
            enable_unused_lint,
            enable_deprecated_lint,
        );
        let needs_recheck = buf.checked.as_deref() != Some(buf.text.as_str())
            || buf.diag_settings_sig != diag_sig;
        if needs_recheck && (buf.diag_settings_sig != diag_sig || buf.edited.elapsed() > Duration::from_millis(250)) {
            if enable_analysis {
                let default_mode = match default_mode_idx {
                    1 => crate::luau_intellisense::LuauTypeMode::Strict,
                    2 => crate::luau_intellisense::LuauTypeMode::Nocheck,
                    _ => crate::luau_intellisense::LuauTypeMode::Nonstrict,
                };
                let opts = crate::luau_intellisense::AnalysisOptions {
                    default_mode,
                    enable_type_checking,
                    enable_unused_local_lint: enable_unused_lint,
                    enable_deprecated_api_lint: enable_deprecated_lint,
                    enable_local_shadow_lint: true,
                };
                let diags = crate::luau_intellisense::analyze_script_with_options(&buf.text, &full_name, opts);
                buf.error = diags
                    .iter()
                    .find(|d| d.code == "E001")
                    .map(|d| (d.line, d.message.clone()));
                buf.diagnostics = diags;
            } else {
                buf.error = runtime::check_syntax(&buf.text, &full_name);
                buf.diagnostics.clear();
            }
            buf.checked = Some(buf.text.clone());
            buf.diag_settings_sig = diag_sig;
        }
        // Plugins' script analysis callbacks (ScriptEditorService), once
        // typing pauses too.
        let analyze = buf.plugin_checked.as_deref() != Some(buf.text.as_str())
            && buf.edited.elapsed() > Duration::from_millis(250);
        if analyze {
            buf.plugin_checked = Some(buf.text.clone());
            let diags = self
                .plugins
                .with_edit(&mut self.game.doc, |rt| {
                    let lua = &rt.lua;
                    if crate::plugin_host::api::script_editor::has_callbacks(lua).1 {
                        crate::plugin_host::api::script_editor::analyze(lua, r).unwrap_or_default()
                    } else {
                        Vec::new()
                    }
                })
                .unwrap_or_default();
            if let Some(b) = self.scripts.bufs.get_mut(&r) {
                b.plugin_diags = diags;
            }
        }

        let is_playing = self.game.play.is_some();
        let is_maximized = self.scripts.maximized == Some(r);
        let is_portrait = self.scripts.script_portrait;
        let mut toggle_maximize = false;
        let mut toggle_portrait = false;
        let mut save_to_edit = false;
        let active_toast = self
            .scripts
            .save_toast
            .as_ref()
            .filter(|(_, _, t)| t.elapsed() < Duration::from_secs(4))
            .map(|(m, is_warn, _)| (m.clone(), *is_warn));
        if active_toast.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        } else if self.scripts.save_toast.is_some() {
            self.scripts.save_toast = None;
        }

        let pal = crate::studio_ui::theme::current();
        let Some(buf) = self.scripts.bufs.get_mut(&r) else { return };

        // Top toolbar: script info + syntax status + Portrait/Landscape toggle + Maximize/Exit Fullscreen.
        egui::Frame::new()
            .fill(pal.bar)
            .inner_margin(egui::Margin::symmetric(8, 4))
            .show(ui, |ui| {
        ui.horizontal(|ui| {
            icons::class_icon(ui, &class, 16.0);
            ui.label(RichText::new(&full_name).strong().color(pal.text));
            ui.label(
                RichText::new(format!("{} lines", buf.text.lines().count().max(1)))
                    .small()
                    .color(pal.text_dim),
            );
            let err_count = buf
                .diagnostics
                .iter()
                .filter(|d| d.severity == crate::luau_intellisense::ScriptDiagSeverity::Error)
                .count();
            let warn_count = buf
                .diagnostics
                .iter()
                .filter(|d| d.severity == crate::luau_intellisense::ScriptDiagSeverity::Warning)
                .count();
            if err_count > 0 || warn_count > 0 {
                let (pill_bg, pill_fg, pill_text) = if err_count > 0 && warn_count > 0 {
                    (
                        Color32::from_rgba_unmultiplied(pal.danger.r(), pal.danger.g(), pal.danger.b(), 36),
                        pal.danger,
                        format!("{err_count}E · {warn_count}W"),
                    )
                } else if err_count > 0 {
                    (
                        Color32::from_rgba_unmultiplied(pal.danger.r(), pal.danger.g(), pal.danger.b(), 36),
                        pal.danger,
                        format!("{err_count}E"),
                    )
                } else {
                    (
                        Color32::from_rgba_unmultiplied(pal.warning.r(), pal.warning.g(), pal.warning.b(), 36),
                        pal.warning,
                        format!("{warn_count}W"),
                    )
                };
                let pill_resp = egui::Frame::new()
                    .fill(pill_bg)
                    .stroke(Stroke::new(1.0, pill_fg))
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(7, 2))
                    .show(ui, |ui| {
                        ui.label(RichText::new(pill_text).small().strong().color(pill_fg))
                    })
                    .response;
                pill_resp.on_hover_ui(|ui| {
                    for d in buf.diagnostics.iter().take(12) {
                        let col = if d.severity == crate::luau_intellisense::ScriptDiagSeverity::Error {
                            pal.danger
                        } else {
                            pal.warning
                        };
                        ui.label(
                            RichText::new(format!("L{} [{}] {}", d.line, d.code, d.message))
                                .small()
                                .color(col),
                        );
                    }
                    if buf.diagnostics.len() > 12 {
                        ui.label(
                            RichText::new(format!("... +{} more", buf.diagnostics.len() - 12))
                                .small()
                                .color(pal.text_dim),
                        );
                    }
                });
            }
            match &buf.error {
                Some((_, msg)) => {
                    ui.label(RichText::new(format!("⚠ {msg}")).color(pal.danger));
                }
                None if err_count == 0 && warn_count == 0 => {
                    let color = pal.success;
                    ui.label(rustudio_engine::ti::text("check", 12.0).color(color));
                    ui.label(RichText::new("no syntax errors").small().color(color));
                }
                None => {}
            }
            if let Some((ref toast_msg, is_warn)) = active_toast {
                let col = if is_warn { pal.warning } else { pal.success };
                ui.separator();
                ui.label(RichText::new(toast_msg).small().strong().color(col));
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Keep buttons clear of rounded phone corners / nav bar edge.
                if cfg!(target_os = "android") {
                    ui.add_space(16.0);
                }
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.spacing_mut().button_padding = egui::vec2(12.0, 6.0);
                let btn_h = if cfg!(target_os = "android") { 34.0 } else { 26.0 };
                let max_btn = if is_maximized {
                    egui::Button::new(RichText::new("⤡ Exit").size(13.0).strong().color(pal.text_on_accent))
                        .fill(pal.accent)
                        .min_size(egui::vec2(72.0, btn_h))
                } else {
                    egui::Button::new(RichText::new("⛶ Full").size(13.0).color(pal.text))
                        .fill(pal.pill_bg)
                        .min_size(egui::vec2(72.0, btn_h))
                };
                if ui
                    .add(max_btn)
                    .on_hover_text(if is_maximized { "Exit fullscreen" } else { "Maximize Script Editor" })
                    .clicked()
                {
                    toggle_maximize = true;
                }

                let orient_btn = if is_portrait {
                    egui::Button::new(RichText::new("↻ Port").size(13.0).strong().color(pal.text_on_accent))
                        .fill(pal.accent)
                        .min_size(egui::vec2(74.0, btn_h))
                } else {
                    egui::Button::new(RichText::new("↻ Land").size(13.0).color(pal.text))
                        .fill(pal.pill_bg)
                        .min_size(egui::vec2(74.0, btn_h))
                };
                if ui
                    .add(orient_btn)
                    .on_hover_text(if is_portrait { "Switch to Landscape" } else { "Switch to Portrait" })
                    .clicked()
                {
                    toggle_portrait = true;
                }

                let find_btn = if buf.find.open {
                    egui::Button::new(RichText::new("Find").size(13.0).strong().color(pal.text_on_accent))
                        .fill(pal.accent)
                        .min_size(egui::vec2(56.0, btn_h))
                } else {
                    egui::Button::new(RichText::new("Find").size(13.0).color(pal.text))
                        .fill(pal.pill_bg)
                        .min_size(egui::vec2(56.0, btn_h))
                };
                if ui
                    .add(find_btn)
                    .on_hover_text("Find & Replace (Ctrl+F / Ctrl+H)")
                    .clicked()
                {
                    if buf.find.open {
                        buf.find.open = false;
                    } else {
                        buf.find.open = true;
                        buf.find.show_replace = true;
                        buf.find.focus_find = true;
                        buf.goto_bar.open = false;
                        buf.ac.open = false;
                    }
                }

                let ac_enabled = crate::studio_settings::flag("Script Editor", "Autocomplete", true);
                let ac_btn = if ac_enabled {
                    egui::Button::new(RichText::new("AC").size(13.0).strong().color(pal.text_on_accent))
                        .fill(pal.accent)
                        .min_size(egui::vec2(40.0, btn_h))
                } else {
                    egui::Button::new(RichText::new("AC").size(13.0).color(pal.text_dim))
                        .fill(pal.pill_bg)
                        .min_size(egui::vec2(40.0, btn_h))
                };
                if ui
                    .add(ac_btn)
                    .on_hover_text(if ac_enabled {
                        "Autocomplete: On (click to disable)"
                    } else {
                        "Autocomplete: Off (click to enable)"
                    })
                    .clicked()
                {
                    let next = !ac_enabled;
                    crate::studio_settings::set(
                        "Script Editor",
                        "Autocomplete",
                        crate::studio_settings::Val::Bool(next),
                    );
                    if !next {
                        buf.ac.open = false;
                        buf.ac.items.clear();
                    }
                }

                if is_playing {
                    let save_btn = egui::Button::new(
                        RichText::new("Save to Edit").size(13.0).strong().color(pal.text_on_accent),
                    )
                    .fill(pal.accent)
                    .min_size(egui::vec2(92.0, btn_h));
                    if ui
                        .add(save_btn)
                        .on_hover_text("Save script edits back to Edit mode (Ctrl+S)")
                        .clicked()
                    {
                        save_to_edit = true;
                    }
                }

            });
        });
        });

        for (line, msg) in &buf.plugin_diags {
            ui.label(RichText::new(format!("⚠ line {line}: {msg}")).small().color(pal.danger));
        }
        ui.separator();

        let mut changed = false;
        let mut doc_undo_label: Option<&'static str> = None;
        let mut goto = goto;
        let mut scroll_to_line: Option<usize> = goto;
        let mut select_char_range: Option<(usize, usize)> = None;
        let mut do_toggle_comment = std::mem::take(&mut buf.pending_toggle_comment);

        // In-editor keyboard shortcuts (Ctrl+F, Ctrl+H, Ctrl+G, Ctrl+/, Esc).
        if any_script_focus || is_maximized {
            let sc_find = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::F);
            let sc_replace = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::H);
            let sc_goto = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::G);
            let sc_comment = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Slash);
            let sc_save = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::S);

            let prefill_selection = |ctx: &egui::Context, buf: &mut ScriptBuf| {
                if let Some(st) = egui::TextEdit::load_state(ctx, editor_id) {
                    if let Some(cr) = st.cursor.char_range() {
                        if !cr.is_empty() {
                            let [lo, hi] = cr.sorted_cursors();
                            let chars: Vec<char> = buf.text.chars().collect();
                            let a = lo.index.0.min(chars.len());
                            let b = hi.index.0.min(chars.len());
                            let sel: String = chars[a..b].iter().collect();
                            if !sel.is_empty() && !sel.contains('\n') {
                                buf.find.query = sel;
                                buf.find.active_match = 0;
                            }
                        }
                    }
                }
            };

            if ui.input_mut(|i| i.consume_shortcut(&sc_find)) {
                prefill_selection(ui.ctx(), buf);
                buf.find.open = true;
                buf.find.show_replace = false;
                buf.find.focus_find = true;
                buf.goto_bar.open = false;
                buf.ac.open = false;
            } else if ui.input_mut(|i| i.consume_shortcut(&sc_replace)) {
                prefill_selection(ui.ctx(), buf);
                buf.find.open = true;
                buf.find.show_replace = true;
                if buf.find.query.is_empty() {
                    buf.find.focus_find = true;
                } else {
                    buf.find.focus_replace = true;
                }
                buf.goto_bar.open = false;
                buf.ac.open = false;
            } else if ui.input_mut(|i| i.consume_shortcut(&sc_goto)) {
                buf.goto_bar.open = true;
                buf.goto_bar.input.clear();
                buf.goto_bar.focus_input = true;
                buf.ac.open = false;
            } else if is_playing && ui.input_mut(|i| i.consume_shortcut(&sc_save)) {
                save_to_edit = true;
            } else if ui.input_mut(|i| i.consume_shortcut(&sc_comment)) {
                do_toggle_comment = true;
            } else if !buf.ac.open
                && (buf.find.open || buf.goto_bar.open)
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            {
                buf.find.open = false;
                buf.goto_bar.open = false;
                ui.ctx().memory_mut(|m| m.request_focus(editor_id));
            }
        }

        // Apply Toggle Comment (`Ctrl+/` or View > Toggle Comment).
        if do_toggle_comment {
            let mut te_state = egui::TextEdit::load_state(ui.ctx(), editor_id).unwrap_or_default();
            let total_chars = buf.text.chars().count();
            let cur_range = te_state
                .cursor
                .char_range()
                .unwrap_or_else(|| egui::text::CCursorRange::one(egui::text::CCursor::new(0)));
            let [lo, hi] = cur_range.sorted_cursors();
            let a = lo.index.0.min(total_chars);
            let b = hi.index.0.min(total_chars);
            let (new_text, new_lo, new_hi) = toggle_comment_lines(&buf.text, a, b);
            if new_text != buf.text {
                let mut u = te_state.undoer();
                u.add_undo(&(cur_range, buf.text.clone()));
                te_state.set_undoer(u);
                buf.text = new_text;
                buf.edited = Instant::now();
                buf.ac.open = false;
                changed = true;
                doc_undo_label = Some("Toggle Comment");
                let new_range = if new_lo == new_hi {
                    egui::text::CCursorRange::one(egui::text::CCursor::new(new_lo))
                } else {
                    egui::text::CCursorRange::two(
                        egui::text::CCursor::new(new_lo),
                        egui::text::CCursor::new(new_hi),
                    )
                };
                te_state.cursor.set_char_range(Some(new_range));
                te_state.store(ui.ctx(), editor_id);
                ui.ctx().memory_mut(|m| m.request_focus(editor_id));
            }
        }

        // Inline Find & Replace bar.
        if buf.find.open {
            let mut matches = find_matches_in_text(&buf.text, &buf.find.query, buf.find.match_case);
            if matches.is_empty() {
                buf.find.active_match = 0;
            } else if buf.find.active_match >= matches.len() {
                buf.find.active_match = 0;
            }

            let mut jump_delta: Option<isize> = None;
            let mut do_replace_one = false;
            let mut do_replace_all = false;
            let mut close_find = false;
            let mut query_changed = false;

            egui::Frame::new()
                .fill(pal.bar)
                .stroke(Stroke::new(1.0, pal.border))
                .corner_radius(4.0)
                .inner_margin(egui::Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let arrow = if buf.find.show_replace { "▾" } else { "▸" };
                        if ui
                            .small_button(arrow)
                            .on_hover_text("Toggle Replace (Ctrl+H)")
                            .clicked()
                        {
                            buf.find.show_replace = !buf.find.show_replace;
                            if buf.find.show_replace {
                                buf.find.focus_replace = true;
                            }
                        }

                        let find_resp = ui.add(
                            egui::TextEdit::singleline(&mut buf.find.query)
                                .id(find_id)
                                .hint_text("Find…")
                                .desired_width(180.0),
                        );
                        if buf.find.focus_find {
                            ui.ctx().memory_mut(|m| m.request_focus(find_id));
                            buf.find.focus_find = false;
                        }
                        if find_resp.changed() {
                            query_changed = true;
                        }
                        if find_resp.lost_focus() {
                            let (enter, shift, esc) = ui.input(|i| {
                                (
                                    i.key_pressed(egui::Key::Enter),
                                    i.modifiers.shift,
                                    i.key_pressed(egui::Key::Escape),
                                )
                            });
                            if esc {
                                close_find = true;
                            } else if enter {
                                jump_delta = Some(if shift { -1 } else { 1 });
                                ui.ctx().memory_mut(|m| m.request_focus(find_id));
                            }
                        }

                        let mc_btn = if buf.find.match_case {
                            egui::Button::new(RichText::new("Aa").small().strong().color(pal.text_on_accent))
                                .fill(pal.accent)
                        } else {
                            egui::Button::new(RichText::new("Aa").small().color(pal.text))
                                .fill(pal.pill_bg)
                        };
                        if ui.add(mc_btn).on_hover_text("Match Case").clicked() {
                            buf.find.match_case = !buf.find.match_case;
                            query_changed = true;
                        }

                        let count_text = if buf.find.query.is_empty() {
                            String::new()
                        } else if matches.is_empty() {
                            "0 of 0".to_string()
                        } else {
                            format!("{} of {}", buf.find.active_match + 1, matches.len())
                        };
                        if !count_text.is_empty() {
                            let color = if matches.is_empty() {
                                pal.danger
                            } else {
                                pal.text_dim
                            };
                            ui.label(RichText::new(count_text).small().color(color));
                        }

                        if ui
                            .add_enabled(!matches.is_empty(), egui::Button::new("◀").small())
                            .on_hover_text("Previous Match (Shift+Enter)")
                            .clicked()
                        {
                            jump_delta = Some(-1);
                        }
                        if ui
                            .add_enabled(!matches.is_empty(), egui::Button::new("▶").small())
                            .on_hover_text("Next Match (Enter)")
                            .clicked()
                        {
                            jump_delta = Some(1);
                        }
                        if ui.small_button("✕").on_hover_text("Close (Esc)").clicked() {
                            close_find = true;
                        }
                    });

                    if buf.find.show_replace {
                        ui.horizontal(|ui| {
                            ui.add_space(22.0);
                            let repl_resp = ui.add(
                                egui::TextEdit::singleline(&mut buf.find.replace)
                                    .id(replace_id)
                                    .hint_text("Replace with…")
                                    .desired_width(180.0),
                            );
                            if buf.find.focus_replace {
                                ui.ctx().memory_mut(|m| m.request_focus(replace_id));
                                buf.find.focus_replace = false;
                            }
                            if repl_resp.lost_focus() {
                                let (enter, esc) = ui.input(|i| {
                                    (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape))
                                });
                                if esc {
                                    close_find = true;
                                } else if enter && !matches.is_empty() {
                                    do_replace_one = true;
                                    ui.ctx().memory_mut(|m| m.request_focus(replace_id));
                                }
                            }
                            if ui
                                .add_enabled(!matches.is_empty(), egui::Button::new("Replace").small())
                                .on_hover_text("Replace current match")
                                .clicked()
                            {
                                do_replace_one = true;
                            }
                            if ui
                                .add_enabled(!matches.is_empty(), egui::Button::new("Replace All").small())
                                .on_hover_text("Replace all matches in this script")
                                .clicked()
                            {
                                do_replace_all = true;
                            }
                        });
                    }
                });

            if query_changed {
                matches = find_matches_in_text(&buf.text, &buf.find.query, buf.find.match_case);
                buf.find.active_match = 0;
                if let Some((b_range, c_range)) = matches.first() {
                    scroll_to_line = Some(line_of_byte(&buf.text, b_range.start));
                    select_char_range = Some((c_range.start, c_range.end));
                }
            } else if let Some(delta) = jump_delta {
                if !matches.is_empty() {
                    let len = matches.len() as isize;
                    buf.find.active_match =
                        ((buf.find.active_match as isize + delta).rem_euclid(len)) as usize;
                    if let Some((b_range, c_range)) = matches.get(buf.find.active_match) {
                        scroll_to_line = Some(line_of_byte(&buf.text, b_range.start));
                        select_char_range = Some((c_range.start, c_range.end));
                    }
                }
            }

            if do_replace_one {
                if let Some((b_range, _)) = matches.get(buf.find.active_match).cloned() {
                    let mut te_state = egui::TextEdit::load_state(ui.ctx(), editor_id).unwrap_or_default();
                    let cur_range = te_state
                        .cursor
                        .char_range()
                        .unwrap_or_else(|| egui::text::CCursorRange::one(egui::text::CCursor::new(0)));
                    let mut u = te_state.undoer();
                    u.add_undo(&(cur_range, buf.text.clone()));
                    te_state.set_undoer(u);
                    te_state.store(ui.ctx(), editor_id);

                    let mut updated = String::with_capacity(buf.text.len() + buf.find.replace.len());
                    updated.push_str(&buf.text[..b_range.start]);
                    updated.push_str(&buf.find.replace);
                    updated.push_str(&buf.text[b_range.end..]);
                    buf.text = updated;
                    buf.edited = Instant::now();
                    buf.ac.open = false;
                    changed = true;
                    doc_undo_label = Some("Replace in script");

                    let next_matches = find_matches_in_text(&buf.text, &buf.find.query, buf.find.match_case);
                    if next_matches.is_empty() {
                        buf.find.active_match = 0;
                    } else {
                        buf.find.active_match %= next_matches.len();
                        let (nb, nc) = &next_matches[buf.find.active_match];
                        scroll_to_line = Some(line_of_byte(&buf.text, nb.start));
                        select_char_range = Some((nc.start, nc.end));
                    }
                }
            } else if do_replace_all {
                let (updated, count) = replace_all_in_text(
                    &buf.text,
                    &buf.find.query,
                    &buf.find.replace,
                    buf.find.match_case,
                );
                if count > 0 && updated != buf.text {
                    let mut te_state = egui::TextEdit::load_state(ui.ctx(), editor_id).unwrap_or_default();
                    let cur_range = te_state
                        .cursor
                        .char_range()
                        .unwrap_or_else(|| egui::text::CCursorRange::one(egui::text::CCursor::new(0)));
                    let mut u = te_state.undoer();
                    u.add_undo(&(cur_range, buf.text.clone()));
                    te_state.set_undoer(u);
                    te_state.store(ui.ctx(), editor_id);

                    buf.text = updated;
                    buf.edited = Instant::now();
                    buf.ac.open = false;
                    buf.find.active_match = 0;
                    changed = true;
                    doc_undo_label = Some("Replace All in script");
                }
            }

            if close_find {
                buf.find.open = false;
                ui.ctx().memory_mut(|m| m.request_focus(editor_id));
            }
        }

        // Inline Go to Line bar (`Ctrl+G` or Script > Go to Line).
        if buf.goto_bar.open {
            let total_lines = buf.text.split('\n').count().max(1);
            let mut commit_goto = false;
            let mut close_goto = false;

            egui::Frame::new()
                .fill(pal.bar)
                .stroke(Stroke::new(1.0, pal.border))
                .corner_radius(4.0)
                .inner_margin(egui::Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Go to Line:").small().color(pal.text_dim));
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut buf.goto_bar.input)
                                .id(goto_id)
                                .hint_text(format!("1–{total_lines}"))
                                .desired_width(110.0),
                        );
                        if buf.goto_bar.focus_input {
                            ui.ctx().memory_mut(|m| m.request_focus(goto_id));
                            buf.goto_bar.focus_input = false;
                        }
                        if resp.lost_focus() {
                            let (enter, esc) = ui.input(|i| {
                                (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape))
                            });
                            if esc {
                                close_goto = true;
                            } else if enter {
                                commit_goto = true;
                            }
                        }
                        if ui.small_button("Go").clicked() {
                            commit_goto = true;
                        }
                        if ui.small_button("✕").on_hover_text("Close (Esc)").clicked() {
                            close_goto = true;
                        }
                    });
                });

            if commit_goto {
                if let Ok(line_num) = buf.goto_bar.input.trim().parse::<usize>() {
                    let target = line_num.clamp(1, total_lines);
                    goto = Some(target);
                    scroll_to_line = Some(target);
                    buf.goto_bar.open = false;
                }
            } else if close_goto {
                buf.goto_bar.open = false;
                ui.ctx().memory_mut(|m| m.request_focus(editor_id));
            }
        }

        // Compute find match byte ranges for syntax highlight background markers.
        let (highlight_matches, highlight_active_match): (Vec<std::ops::Range<usize>>, Option<usize>) =
            if buf.find.open && !buf.find.query.is_empty() {
                let m = find_matches_in_text(&buf.text, &buf.find.query, buf.find.match_case);
                let active = (!m.is_empty()).then_some(buf.find.active_match.min(m.len().saturating_sub(1)));
                (m.into_iter().map(|(br, _)| br).collect(), active)
            } else {
                (Vec::new(), None)
            };

        let ac_enabled = crate::studio_settings::flag("Script Editor", "Autocomplete", true);
        if !ac_enabled {
            buf.ac.open = false;
            buf.ac.items.clear();
        }
        let backspace_key_pressed = focused && ui.ctx().input(|i| i.key_pressed(egui::Key::Backspace));

        // Intercept keyboard navigation for the autocomplete popup BEFORE
        // TextEdit consumes Enter/Tab/Arrows/Escape.
        let mut accept_ac_idx: Option<usize> = None;
        if focused && ac_enabled && buf.ac.open && !buf.ac.items.is_empty() {
            let count = buf.ac.items.len();
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)) {
                buf.ac.selected = (buf.ac.selected + 1) % count;
                buf.ac.user_navigated = true;
            } else if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)) {
                buf.ac.selected = (buf.ac.selected + count - 1) % count;
                buf.ac.user_navigated = true;
            } else if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
                buf.ac.open = false;
            } else if buf.ac.can_accept_on_enter_or_tab()
                && ui.input_mut(|i| {
                    i.consume_key(egui::Modifiers::NONE, egui::Key::Tab)
                        || i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                })
            {
                accept_ac_idx = Some(buf.ac.selected.min(count - 1));
            }
        }

        // Snapshot text and collapsed cursor before TextEdit runs so we can
        // apply auto-closing, smart skip-over, smart backspace, and block close.
        let prev_text = buf.text.clone();
        let prev_cursor = egui::TextEdit::load_state(ui.ctx(), editor_id)
            .and_then(|st| st.cursor.char_range())
            .and_then(|cr| {
                let (a, b) = (cr.primary.index.0, cr.secondary.index.0);
                (a == b).then_some(a)
            });

        // Studio Settings > Script Editor > Font (size), Background Color,
        // Text Wrapping.
        let font = FontId::monospace(crate::studio_settings::font_px("Studio", "Font"));
        let row_h = ui.fonts_mut(|f| f.row_height(&font));
        let wrap = crate::studio_settings::flag("Studio", "Text Wrapping", false);
        let settings_bg = crate::studio_settings::script_colors().background;
        // Fall back to the active ThemePalette's `script_bg` unless the user explicitly customized Studio Script Editor Background Color.
        let bg = if settings_bg == Color32::from_rgb(32, 34, 39) {
            pal.script_bg
        } else {
            settings_bg
        };
        ui.painter().rect_filled(ui.available_rect_before_wrap(), 0.0, bg);
        let error_line = buf.error.as_ref().map(|e| e.0);
        let mut caret_pos: Option<(egui::Pos2, egui::Pos2)> = None;
        let mut post_edit_cursor: Option<usize> = None;

        // Portrait-only horizontally scrollable helper bar docked directly at the
        // bottom of the Script Editor (sits right above the soft keyboard when open,
        // never clipped by content_rect, and strictly hidden in Landscape).
        let screen_rect = ui.ctx().viewport_rect();
        let show_portrait_bar = cfg!(target_os = "android") && screen_rect.height() > screen_rect.width();
        let mut bar_select_mode = self.scripts.portrait_select_mode;
        let mut bar_slider_norm = self.scripts.portrait_slider_norm;
        let mut bar_slide_accum = self.scripts.portrait_slide_accum;
        let mut bar_slider_rect: Option<egui::Rect> = None;
        let bar_events: Vec<egui::Event> = Vec::new();
        let mut bar_acted = false;
        let mut bar_keep_kb = false;

        if show_portrait_bar {
            let mut te_state = egui::TextEdit::load_state(ui.ctx(), editor_id).unwrap_or_default();
            let total_chars = buf.text.chars().count();
            let mut cur_range = te_state
                .cursor
                .char_range()
                .unwrap_or_else(|| egui::text::CCursorRange::one(egui::text::CCursor::new(total_chars)));
            let has_selection = !cur_range.is_empty();
            let dt = ui.ctx().input(|i| i.stable_dt).clamp(0.001, 0.1);
            let mut cursor_dirty = false;

            let move_vertical = |text: &str, idx: usize, delta_lines: isize| -> usize {
                let chars: Vec<char> = text.chars().collect();
                let idx = idx.min(chars.len());
                let mut line_starts = vec![0usize];
                for (i, &c) in chars.iter().enumerate() {
                    if c == '\n' {
                        line_starts.push(i + 1);
                    }
                }
                let line = match line_starts.binary_search(&idx) {
                    Ok(i) => i,
                    Err(i) => i.saturating_sub(1),
                };
                let col = idx - line_starts[line];
                let target_line = (line as isize + delta_lines).clamp(0, (line_starts.len() - 1) as isize) as usize;
                let start = line_starts[target_line];
                let mut end = if target_line + 1 < line_starts.len() {
                    line_starts[target_line + 1].saturating_sub(1)
                } else {
                    chars.len()
                };
                if end > start && chars[end - 1] == '\r' {
                    end -= 1;
                }
                (start + col).min(end)
            };

            let move_cursor = |cr: &mut egui::text::CCursorRange, next_idx: usize, select: bool| {
                let c = egui::text::CCursor::new(next_idx.min(total_chars));
                if select {
                    cr.primary = c;
                } else {
                    *cr = egui::text::CCursorRange::one(c);
                }
            };

            let bar_panel = egui::Panel::bottom(egui::Id::new(("script_portrait_helper_bar", r)))
                .exact_size(44.0)
                .frame(
                    egui::Frame::new()
                        .fill(pal.bar)
                        .stroke(egui::Stroke::new(1.0, pal.border))
                        .inner_margin(egui::Margin::symmetric(6, 5)),
                )
                .show(ui, |ui| {
                    egui::ScrollArea::horizontal()
                        .id_salt(("portrait_script_bar_scroll", r))
                        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                        .show(ui, |ui| {
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let btn_h = 32.0;

                                // 1. Directional arrows — mutate CCursorRange directly (instant, zero focus race!)
                                if ui.add(egui::Button::new(RichText::new("◀").size(14.0)).min_size(egui::vec2(36.0, btn_h))).clicked() {
                                    let next = cur_range.primary.index.0.saturating_sub(1);
                                    move_cursor(&mut cur_range, next, bar_select_mode);
                                    cursor_dirty = true;
                                    bar_acted = true;
                                }
                                if ui.add(egui::Button::new(RichText::new("▶").size(14.0)).min_size(egui::vec2(36.0, btn_h))).clicked() {
                                    let next = (cur_range.primary.index.0 + 1).min(total_chars);
                                    move_cursor(&mut cur_range, next, bar_select_mode);
                                    cursor_dirty = true;
                                    bar_acted = true;
                                }
                                if ui.add(egui::Button::new(RichText::new("▲").size(14.0)).min_size(egui::vec2(36.0, btn_h))).clicked() {
                                    let next = move_vertical(&buf.text, cur_range.primary.index.0, -1);
                                    move_cursor(&mut cur_range, next, bar_select_mode);
                                    cursor_dirty = true;
                                    bar_acted = true;
                                }
                                if ui.add(egui::Button::new(RichText::new("▼").size(14.0)).min_size(egui::vec2(36.0, btn_h))).clicked() {
                                    let next = move_vertical(&buf.text, cur_range.primary.index.0, 1);
                                    move_cursor(&mut cur_range, next, bar_select_mode);
                                    cursor_dirty = true;
                                    bar_acted = true;
                                }

                                // 2. Spring-back center-snap cursor slider — mutates CCursorRange directly!
                                let (track_rect, track_resp) = ui.allocate_exact_size(
                                    egui::vec2(140.0, btn_h),
                                    egui::Sense::click_and_drag(),
                                );
                                bar_slider_rect = Some(track_rect.expand(6.0));

                                if track_resp.dragged() {
                                    if let Some(pos) = track_resp.interact_pointer_pos() {
                                        let half = (track_rect.width() * 0.5 - 12.0).max(1.0);
                                        let norm = ((pos.x - track_rect.center().x) / half).clamp(-1.0, 1.0);
                                        bar_slider_norm = norm;
                                        let abs_n = norm.abs();
                                        if abs_n > 0.14 {
                                            let speed = 5.0 + 26.0 * ((abs_n - 0.14) / 0.86).powf(1.5);
                                            bar_slide_accum += norm.signum() * speed * dt;
                                            while bar_slide_accum >= 1.0 {
                                                bar_slide_accum -= 1.0;
                                                let next = (cur_range.primary.index.0 + 1).min(total_chars);
                                                move_cursor(&mut cur_range, next, bar_select_mode);
                                                cursor_dirty = true;
                                                bar_acted = true;
                                            }
                                            while bar_slide_accum <= -1.0 {
                                                bar_slide_accum += 1.0;
                                                let next = cur_range.primary.index.0.saturating_sub(1);
                                                move_cursor(&mut cur_range, next, bar_select_mode);
                                                cursor_dirty = true;
                                                bar_acted = true;
                                            }
                                        }
                                        ui.ctx().request_repaint();
                                    }
                                } else {
                                    if bar_slider_norm.abs() > 0.01 {
                                        bar_slider_norm = 0.0;
                                        ui.ctx().request_repaint();
                                    }
                                    bar_slide_accum = 0.0;
                                }

                                let p = ui.painter();
                                let track_bg = if bar_select_mode {
                                    pal.accent_soft
                                } else {
                                    pal.input_bg
                                };
                                p.rect_filled(track_rect, 15.0, track_bg);
                                p.rect_stroke(
                                    track_rect,
                                    15.0,
                                    egui::Stroke::new(
                                        1.0,
                                        if track_resp.dragged() { pal.accent } else { pal.border },
                                    ),
                                    egui::StrokeKind::Inside,
                                );
                                let cx = track_rect.center().x;
                                let cy = track_rect.center().y;
                                p.line_segment(
                                    [egui::Pos2::new(cx, track_rect.min.y + 6.0), egui::Pos2::new(cx, track_rect.max.y - 6.0)],
                                    egui::Stroke::new(1.0, pal.border_strong),
                                );
                                p.text(
                                    egui::Pos2::new(track_rect.min.x + 10.0, cy),
                                    egui::Align2::CENTER_CENTER,
                                    "‹",
                                    egui::FontId::proportional(13.0),
                                    pal.text_dim,
                                );
                                p.text(
                                    egui::Pos2::new(track_rect.max.x - 10.0, cy),
                                    egui::Align2::CENTER_CENTER,
                                    "›",
                                    egui::FontId::proportional(13.0),
                                    pal.text_dim,
                                );
                                let max_travel = (track_rect.width() * 0.5 - 14.0).max(1.0);
                                let thumb_x = cx + bar_slider_norm * max_travel;
                                let thumb_color = if bar_select_mode || track_resp.dragged() {
                                    pal.accent
                                } else {
                                    pal.text_muted
                                };
                                p.circle_filled(egui::Pos2::new(thumb_x, cy), 10.5, thumb_color);

                                // 3. Select toggle (holds selection anchor while sliding or tapping arrows)
                                let sel_btn = if bar_select_mode {
                                    egui::Button::new(RichText::new("Select").size(12.5).strong().color(pal.text_on_accent))
                                        .fill(pal.accent)
                                        .min_size(egui::vec2(58.0, btn_h))
                                } else {
                                    egui::Button::new(RichText::new("Select").size(12.5).color(pal.text))
                                        .fill(pal.pill_bg)
                                        .min_size(egui::vec2(58.0, btn_h))
                                };
                                if ui.add(sel_btn).clicked() {
                                    bar_select_mode = !bar_select_mode;
                                    bar_acted = true;
                                }

                                // 3b. Undo / Redo — direct TextEditUndoer operations!
                                {
                                    let cur_state = (cur_range, buf.text.clone());
                                    let undoer_snap = te_state.undoer();
                                    let can_undo = undoer_snap.has_undo(&cur_state);
                                    let can_redo = undoer_snap.has_redo(&cur_state);
                                    if ui
                                        .add_enabled(
                                            can_undo,
                                            egui::Button::new(RichText::new("Undo").size(12.5)).min_size(egui::vec2(52.0, btn_h)),
                                        )
                                        .clicked()
                                    {
                                        let mut u = te_state.undoer();
                                        if let Some((prev_r, prev_t)) = u.undo(&cur_state).cloned() {
                                            buf.text = prev_t;
                                            buf.edited = Instant::now();
                                            changed = true;
                                            cur_range = prev_r;
                                            te_state.set_undoer(u);
                                            cursor_dirty = true;
                                        }
                                        bar_select_mode = false;
                                        bar_acted = true;
                                    }
                                    if ui
                                        .add_enabled(
                                            can_redo,
                                            egui::Button::new(RichText::new("Redo").size(12.5)).min_size(egui::vec2(52.0, btn_h)),
                                        )
                                        .clicked()
                                    {
                                        let mut u = te_state.undoer();
                                        if let Some((next_r, next_t)) = u.redo(&cur_state).cloned() {
                                            buf.text = next_t;
                                            buf.edited = Instant::now();
                                            changed = true;
                                            cur_range = next_r;
                                            te_state.set_undoer(u);
                                            cursor_dirty = true;
                                        }
                                        bar_select_mode = false;
                                        bar_acted = true;
                                    }
                                }

                                // 4. Select All, Cut, Copy, Paste — direct buffer & clipboard operations!
                                if ui
                                    .add(egui::Button::new(RichText::new("Select All").size(12.5)).min_size(egui::vec2(74.0, btn_h)))
                                    .clicked()
                                {
                                    cur_range = egui::text::CCursorRange::two(
                                        egui::text::CCursor::new(0),
                                        egui::text::CCursor::new(total_chars),
                                    );
                                    cursor_dirty = true;
                                    bar_select_mode = false;
                                    bar_acted = true;
                                }
                                if ui
                                    .add_enabled(
                                        has_selection,
                                        egui::Button::new(RichText::new("Cut").size(12.5)).min_size(egui::vec2(48.0, btn_h)),
                                    )
                                    .clicked()
                                {
                                    let [lo, hi] = cur_range.sorted_cursors();
                                    let chars: Vec<char> = buf.text.chars().collect();
                                    let a = lo.index.0.min(chars.len());
                                    let b = hi.index.0.min(chars.len());
                                    let selected: String = chars[a..b].iter().collect();
                                    ui.ctx().copy_text(selected);
                                    let mut u = te_state.undoer();
                                    u.add_undo(&(cur_range, buf.text.clone()));
                                    te_state.set_undoer(u);
                                    buf.text = chars[..a].iter().chain(chars[b..].iter()).collect();
                                    buf.edited = Instant::now();
                                    changed = true;
                                    cur_range = egui::text::CCursorRange::one(egui::text::CCursor::new(a));
                                    cursor_dirty = true;
                                    bar_select_mode = false;
                                    bar_acted = true;
                                }
                                if ui
                                    .add_enabled(
                                        has_selection,
                                        egui::Button::new(RichText::new("Copy").size(12.5)).min_size(egui::vec2(52.0, btn_h)),
                                    )
                                    .clicked()
                                {
                                    let [lo, hi] = cur_range.sorted_cursors();
                                    let chars: Vec<char> = buf.text.chars().collect();
                                    let a = lo.index.0.min(chars.len());
                                    let b = hi.index.0.min(chars.len());
                                    let selected: String = chars[a..b].iter().collect();
                                    ui.ctx().copy_text(selected);
                                    bar_select_mode = false;
                                    bar_acted = true;
                                }
                                if ui
                                    .add(egui::Button::new(RichText::new("Paste").size(12.5)).min_size(egui::vec2(54.0, btn_h)))
                                    .clicked()
                                {
                                    #[cfg(target_os = "android")]
                                    let text = crate::android::clipboard::text_now()
                                        .or_else(crate::android::clipboard::text)
                                        .unwrap_or_default();
                                    #[cfg(not(target_os = "android"))]
                                    let text = String::new();
                                    if !text.is_empty() {
                                        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
                                        let [lo, hi] = cur_range.sorted_cursors();
                                        let chars: Vec<char> = buf.text.chars().collect();
                                        let a = lo.index.0.min(chars.len());
                                        let b = hi.index.0.min(chars.len());
                                        let ins: Vec<char> = normalized.chars().collect();
                                        let new_cur = a + ins.len();
                                        let mut u = te_state.undoer();
                                        u.add_undo(&(cur_range, buf.text.clone()));
                                        te_state.set_undoer(u);
                                        buf.text = chars[..a].iter().chain(ins.iter()).chain(chars[b..].iter()).collect();
                                        buf.edited = Instant::now();
                                        changed = true;
                                        cur_range = egui::text::CCursorRange::one(egui::text::CCursor::new(new_cur));
                                        cursor_dirty = true;
                                    }
                                    bar_select_mode = false;
                                    bar_acted = true;
                                }
                            });
                        });
                });
            if cursor_dirty {
                te_state.cursor.set_char_range(Some(cur_range));
                te_state.store(ui.ctx(), editor_id);
            }
            let bar_rect = bar_panel.response.rect;
            let pointer_in_bar = ui.ctx().input(|i| {
                (i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released() || i.pointer.any_click())
                    && i.pointer
                        .interact_pos()
                        .or_else(|| i.pointer.hover_pos())
                        .is_some_and(|p| bar_rect.expand(8.0).contains(p))
            });
            if bar_acted || pointer_in_bar {
                bar_keep_kb = true;
            }
        } else if cfg!(target_os = "android") {
            let mut te_state = egui::TextEdit::load_state(ui.ctx(), editor_id).unwrap_or_default();
            let total_chars = buf.text.chars().count();
            let mut cur_range = te_state
                .cursor
                .char_range()
                .unwrap_or_else(|| egui::text::CCursorRange::one(egui::text::CCursor::new(total_chars)));
            let has_selection = !cur_range.is_empty();
            let cur_state = (cur_range, buf.text.clone());
            let undoer_snap = te_state.undoer();
            let can_undo = undoer_snap.has_undo(&cur_state);
            let can_redo = undoer_snap.has_redo(&cur_state);
            let mut land_dirty = false;

            let land_bar = egui::ScrollArea::horizontal()
                .id_salt(("android_land_script_bar", r))
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let btn_h = 28.0;

                        if ui
                            .add_enabled(
                                can_undo,
                                egui::Button::new(RichText::new("Undo").size(12.0)).min_size(egui::vec2(50.0, btn_h)),
                            )
                            .on_hover_text("Undo (Ctrl+Z)")
                            .clicked()
                        {
                            let mut u = te_state.undoer();
                            if let Some((prev_r, prev_t)) = u.undo(&cur_state).cloned() {
                                buf.text = prev_t;
                                buf.edited = Instant::now();
                                changed = true;
                                cur_range = prev_r;
                                te_state.set_undoer(u);
                                land_dirty = true;
                            }
                            bar_acted = true;
                        }
                        if ui
                            .add_enabled(
                                can_redo,
                                egui::Button::new(RichText::new("Redo").size(12.0)).min_size(egui::vec2(50.0, btn_h)),
                            )
                            .on_hover_text("Redo (Ctrl+Y)")
                            .clicked()
                        {
                            let mut u = te_state.undoer();
                            if let Some((next_r, next_t)) = u.redo(&cur_state).cloned() {
                                buf.text = next_t;
                                buf.edited = Instant::now();
                                changed = true;
                                cur_range = next_r;
                                te_state.set_undoer(u);
                                land_dirty = true;
                            }
                            bar_acted = true;
                        }
                        if ui
                            .add_enabled(
                                has_selection,
                                egui::Button::new(RichText::new("Cut").size(12.0)).min_size(egui::vec2(44.0, btn_h)),
                            )
                            .clicked()
                        {
                            let [lo, hi] = cur_range.sorted_cursors();
                            let chars: Vec<char> = buf.text.chars().collect();
                            let a = lo.index.0.min(chars.len());
                            let b = hi.index.0.min(chars.len());
                            let selected: String = chars[a..b].iter().collect();
                            ui.ctx().copy_text(selected);
                            let mut u = te_state.undoer();
                            u.add_undo(&(cur_range, buf.text.clone()));
                            te_state.set_undoer(u);
                            buf.text = chars[..a].iter().chain(chars[b..].iter()).collect();
                            buf.edited = Instant::now();
                            changed = true;
                            cur_range = egui::text::CCursorRange::one(egui::text::CCursor::new(a));
                            land_dirty = true;
                            bar_acted = true;
                        }
                        if ui
                            .add_enabled(
                                has_selection,
                                egui::Button::new(RichText::new("Copy").size(12.0)).min_size(egui::vec2(48.0, btn_h)),
                            )
                            .clicked()
                        {
                            let [lo, hi] = cur_range.sorted_cursors();
                            let chars: Vec<char> = buf.text.chars().collect();
                            let a = lo.index.0.min(chars.len());
                            let b = hi.index.0.min(chars.len());
                            let selected: String = chars[a..b].iter().collect();
                            ui.ctx().copy_text(selected);
                            bar_acted = true;
                        }
                        if ui
                            .add(egui::Button::new(RichText::new("Paste").size(12.0)).min_size(egui::vec2(50.0, btn_h)))
                            .clicked()
                        {
                            #[cfg(target_os = "android")]
                            let text = crate::android::clipboard::text_now()
                                .or_else(crate::android::clipboard::text)
                                .unwrap_or_default();
                            #[cfg(not(target_os = "android"))]
                            let text = String::new();
                            if !text.is_empty() {
                                let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
                                let [lo, hi] = cur_range.sorted_cursors();
                                let chars: Vec<char> = buf.text.chars().collect();
                                let a = lo.index.0.min(chars.len());
                                let b = hi.index.0.min(chars.len());
                                let ins: Vec<char> = normalized.chars().collect();
                                let new_cur = a + ins.len();
                                let mut u = te_state.undoer();
                                u.add_undo(&(cur_range, buf.text.clone()));
                                te_state.set_undoer(u);
                                buf.text = chars[..a].iter().chain(ins.iter()).chain(chars[b..].iter()).collect();
                                buf.edited = Instant::now();
                                changed = true;
                                cur_range = egui::text::CCursorRange::one(egui::text::CCursor::new(new_cur));
                                land_dirty = true;
                            }
                            bar_acted = true;
                        }
                        if ui
                            .add(egui::Button::new(RichText::new("Select All").size(12.0)).min_size(egui::vec2(70.0, btn_h)))
                            .clicked()
                        {
                            cur_range = egui::text::CCursorRange::two(
                                egui::text::CCursor::new(0),
                                egui::text::CCursor::new(total_chars),
                            );
                            land_dirty = true;
                            bar_acted = true;
                        }
                        if ui
                            .add(egui::Button::new(RichText::new("Tab").size(12.0)).min_size(egui::vec2(42.0, btn_h)))
                            .on_hover_text("Insert 4-space indent")
                            .clicked()
                        {
                            let [lo, hi] = cur_range.sorted_cursors();
                            let chars: Vec<char> = buf.text.chars().collect();
                            let a = lo.index.0.min(chars.len());
                            let b = hi.index.0.min(chars.len());
                            let ins: Vec<char> = "    ".chars().collect();
                            let new_cur = a + ins.len();
                            let mut u = te_state.undoer();
                            u.add_undo(&(cur_range, buf.text.clone()));
                            te_state.set_undoer(u);
                            buf.text = chars[..a].iter().chain(ins.iter()).chain(chars[b..].iter()).collect();
                            buf.edited = Instant::now();
                            changed = true;
                            cur_range = egui::text::CCursorRange::one(egui::text::CCursor::new(new_cur));
                            land_dirty = true;
                            bar_acted = true;
                        }
                    });
                });
            ui.separator();
            if land_dirty {
                te_state.cursor.set_char_range(Some(cur_range));
                te_state.store(ui.ctx(), editor_id);
            }
            let land_rect = land_bar.inner_rect;
            let pointer_in_land = ui.ctx().input(|i| {
                (i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released() || i.pointer.any_click())
                    && i.pointer
                        .interact_pos()
                        .or_else(|| i.pointer.hover_pos())
                        .is_some_and(|p| land_rect.expand(8.0).contains(p))
            });
            if bar_acted || pointer_in_land {
                bar_keep_kb = true;
            }
        }

        let script_path = crate::mcp::tree::path(&self.game.doc, r);
        let script_bps = rustudio_engine::debugger::breakpoints_with_state_for(&script_path);
        let pause_snap = rustudio_engine::debugger::pause_snapshot();
        let paused_line_here = pause_snap
            .as_ref()
            .filter(|snap| rustudio_engine::debugger::source_matches(&snap.source, &script_path))
            .map(|snap| snap.line);
        let is_playing_now = self.game.is_playing();
        if pause_snap.is_some() || (is_playing_now && rustudio_engine::debugger::has_any_breakpoints()) {
            ui.horizontal_wrapped(|ui| {
                if let Some(ref snap) = pause_snap {
                    ui.label(
                        RichText::new(format!("⏸ Paused at {}:{}", snap.source, snap.line))
                            .strong()
                            .small()
                            .color(pal.warning),
                    );
                    if ui.small_button("▶ Continue").clicked() {
                        rustudio_engine::debugger::resume(rustudio_engine::debugger::StepAction::Continue);
                    }
                    if ui.small_button("⤵ Step Over").clicked() {
                        rustudio_engine::debugger::resume(rustudio_engine::debugger::StepAction::StepOver);
                    }
                    if ui.small_button("↓ Step Into").clicked() {
                        rustudio_engine::debugger::resume(rustudio_engine::debugger::StepAction::StepInto);
                    }
                    if ui.small_button("↑ Step Out").clicked() {
                        rustudio_engine::debugger::resume(rustudio_engine::debugger::StepAction::StepOut);
                    }
                    if !snap.locals.is_empty() {
                        let summary: String = snap
                            .locals
                            .iter()
                            .take(6)
                            .map(|v| format!("{}={}", v.name, v.value))
                            .collect::<Vec<_>>()
                            .join("  ");
                        ui.label(RichText::new(summary).monospace().small().color(pal.text_dim));
                    }
                } else {
                    let armed_here = script_bps.values().filter(|&&en| en).count();
                    ui.label(
                        RichText::new(format!("● Debugger armed ({} bp)", armed_here))
                            .small()
                            .color(pal.danger),
                    );
                    if ui.small_button("⏸ Pause").clicked() {
                        rustudio_engine::debugger::request_pause_next();
                    }
                }
            });
            ui.separator();
            if pause_snap.is_some() {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(60));
            }
        }

        egui::ScrollArea::both()
            .auto_shrink([false, false])
            .id_salt(("script_scroll", r))
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    // Line numbers + active line indicator.
                    let active_line_1based: Option<usize> = egui::TextEdit::load_state(ui.ctx(), editor_id)
                        .and_then(|st| st.cursor.char_range())
                        .map(|cr| {
                            let idx = cr.primary.index.0.min(buf.text.chars().count());
                            buf.text.chars().take(idx).filter(|&c| c == '\n').count() + 1
                        });
                    let lines = buf.text.split('\n').count().max(1);
                    let (atlas_size, atlas_fill, font_count) = ui.ctx().fonts(|f| {
                        (f.font_image_size(), f.font_atlas_fill_ratio(), f.definitions().font_data.len())
                    });
                    let atlas_gen: u64 = ui.ctx().data_mut(|d| {
                        let id = egui::Id::new("script_editor_atlas_gen");
                        let (mut gen, prev_size, prev_fill, prev_fonts) = d
                            .get_temp::<(u64, [usize; 2], f32, usize)>(id)
                            .unwrap_or((0, atlas_size, atlas_fill, font_count));
                        if atlas_size != prev_size || atlas_fill < prev_fill || font_count != prev_fonts {
                            gen = gen.wrapping_add(1);
                        }
                        d.insert_temp(id, (gen, atlas_size, atlas_fill, font_count));
                        gen
                    });
                    let atlas_sig = (atlas_gen, atlas_size, ui.ctx().pixels_per_point().to_bits());
                    let gutter_key = (
                        lines,
                        error_line,
                        active_line_1based,
                        font.size.to_bits(),
                        pal.danger.to_array(),
                        pal.text.to_array(),
                        pal.text_dim.to_array(),
                        atlas_sig,
                    );
                    let gutter_cache_id = egui::Id::new(("script_gutter_galley", r));
                    let cached_gutter: Option<Arc<egui::Galley>> = ui.ctx().data(|d| {
                        d.get_temp::<((usize, Option<usize>, Option<usize>, u32, [u8; 4], [u8; 4], [u8; 4], (u64, [usize; 2], u32)), Arc<egui::Galley>)>(gutter_cache_id)
                            .and_then(|(k, g)| (k == gutter_key).then_some(g))
                    });
                    let galley = if let Some(g) = cached_gutter {
                        g
                    } else {
                        let digits = lines.to_string().len().max(2);
                        let mut gutter = LayoutJob::default();
                        for n in 1..=lines {
                            let c = if Some(n) == error_line {
                                pal.danger
                            } else if Some(n) == active_line_1based {
                                pal.text
                            } else {
                                pal.text_dim
                            };
                            let nl = if n == lines { "" } else { "\n" };
                            gutter.append(
                                &format!("{n:>digits$}{nl}"),
                                0.0,
                                TextFormat {
                                    font_id: font.clone(),
                                    color: c,
                                    ..Default::default()
                                },
                            );
                        }
                        let g = ui.fonts_mut(|f| f.layout_job(gutter));
                        ui.ctx().data_mut(|d| {
                            d.insert_temp(gutter_cache_id, (gutter_key, Arc::clone(&g)));
                        });
                        g
                    };
                    let bp_pad = 14.0;
                    let (rect, gutter_resp) = ui.allocate_exact_size(
                        egui::vec2(galley.size().x + 10.0 + bp_pad, galley.size().y.max(row_h)),
                        egui::Sense::click(),
                    );
                    ui.painter().rect_filled(rect, 0.0, pal.script_gutter);
                    ui.painter().line_segment(
                        [rect.right_top(), rect.right_bottom()],
                        Stroke::new(1.0, pal.border_subtle),
                    );
                    let line_h = (galley.size().y / lines as f32).max(row_h);
                    if let Some(al) = active_line_1based {
                        if al >= 1 && al <= lines {
                            let ly = rect.min.y + 2.0 + (al as f32 - 1.0) * line_h;
                            let hl_rect = egui::Rect::from_min_size(
                                egui::pos2(rect.min.x, ly),
                                egui::vec2(ui.available_width().max(rect.width()), line_h),
                            );
                            ui.painter().rect_filled(hl_rect, 0.0, pal.script_line_highlight);
                        }
                    }
                    if gutter_resp.clicked() {
                        if let Some(pos) = gutter_resp.interact_pointer_pos() {
                            let clicked_line = (((pos.y - rect.min.y - 2.0) / line_h).floor() as isize + 1)
                                .clamp(1, lines as isize) as usize;
                            rustudio_engine::debugger::toggle_breakpoint(&script_path, clicked_line);
                        }
                    }
                    for (&bp_line, &bp_enabled) in &script_bps {
                        if bp_line >= 1 && bp_line <= lines {
                            let cy = rect.min.y + 2.0 + (bp_line as f32 - 0.5) * line_h;
                            let center = egui::pos2(rect.min.x + 8.0, cy);
                            if bp_enabled {
                                ui.painter().circle_filled(center, 4.5, pal.danger);
                            } else {
                                ui.painter().circle_stroke(center, 4.5, Stroke::new(1.5, pal.danger));
                            }
                        }
                    }
                    if let Some(pl) = paused_line_here {
                        if pl >= 1 && pl <= lines {
                            let cy = rect.min.y + 2.0 + (pl as f32 - 0.5) * line_h;
                            let tri = vec![
                                egui::pos2(rect.min.x + 4.0, cy - 4.5),
                                egui::pos2(rect.min.x + 13.0, cy),
                                egui::pos2(rect.min.x + 4.0, cy + 4.5),
                            ];
                            ui.painter().add(egui::Shape::convex_polygon(
                                tri,
                                pal.warning,
                                egui::Stroke::NONE,
                            ));
                        }
                    }
                    for d in &buf.diagnostics {
                        if d.line >= 1 && d.line <= lines {
                            let cy = rect.min.y + 2.0 + (d.line as f32 - 0.5) * line_h;
                            let col = if d.severity == crate::luau_intellisense::ScriptDiagSeverity::Error {
                                pal.danger
                            } else {
                                pal.warning
                            };
                            if !script_bps.contains_key(&d.line) {
                                ui.painter().circle_filled(
                                    egui::pos2(rect.min.x + 8.0, cy),
                                    3.2,
                                    col,
                                );
                            }
                        }
                    }
                    if let Some(hover_pos) = gutter_resp.hover_pos() {
                        let hovered_line = (((hover_pos.y - rect.min.y - 2.0) / line_h).floor() as isize + 1)
                            .clamp(1, lines as isize) as usize;
                        let line_diags: Vec<&crate::luau_intellisense::ScriptDiagnostic> = buf
                            .diagnostics
                            .iter()
                            .filter(|d| d.line == hovered_line)
                            .collect();
                        if !line_diags.is_empty() {
                            gutter_resp.on_hover_ui(|ui| {
                                for d in line_diags {
                                    let col = if d.severity == crate::luau_intellisense::ScriptDiagSeverity::Error {
                                        pal.danger
                                    } else {
                                        pal.warning
                                    };
                                    ui.label(
                                        RichText::new(format!("[{}] {}", d.code, d.message))
                                            .small()
                                            .color(col),
                                    );
                                }
                            });
                        }
                    }
                    ui.painter()
                        .galley(rect.min + egui::vec2(4.0 + bp_pad, 2.0), galley, pal.text_dim);

                    let hl_cache_id = egui::Id::new(("script_hl_galley", r));
                    let matches_hash = {
                        use std::hash::{Hash, Hasher};
                        let mut h = std::collections::hash_map::DefaultHasher::new();
                        highlight_matches.hash(&mut h);
                        highlight_active_match.hash(&mut h);
                        h.finish()
                    };
                    let theme_sig = (pal.script_bg.to_array(), pal.text.to_array(), pal.accent.to_array());
                    let mut layouter = |ui: &egui::Ui,
                                        text: &dyn egui::TextBuffer,
                                        wrap_w: f32|
                     -> Arc<egui::Galley> {
                        let s = text.as_str();
                        let text_hash = {
                            use std::hash::{Hash, Hasher};
                            let mut h = std::collections::hash_map::DefaultHasher::new();
                            s.hash(&mut h);
                            h.finish()
                        };
                        let key = (
                            text_hash,
                            s.len(),
                            error_line,
                            wrap,
                            if wrap { wrap_w.to_bits() } else { 0 },
                            font.size.to_bits(),
                            matches_hash,
                            theme_sig,
                            atlas_sig,
                        );
                        if let Some(g) = ui.ctx().data(|d| {
                            d.get_temp::<((u64, usize, Option<usize>, bool, u32, u32, u64, ([u8; 4], [u8; 4], [u8; 4]), (u64, [usize; 2], u32)), Arc<egui::Galley>)>(hl_cache_id)
                                .and_then(|(k, g)| (k == key).then_some(g))
                        }) {
                            return g;
                        }
                        let mut job = highlight_with_matches(
                            s,
                            error_line,
                            font.clone(),
                            &highlight_matches,
                            highlight_active_match,
                        );
                        if wrap {
                            job.wrap.max_width = wrap_w;
                        }
                        let g = ui.fonts_mut(|f| f.layout_job(job));
                        ui.ctx().data_mut(|d| {
                            d.insert_temp(hl_cache_id, (key, Arc::clone(&g)));
                        });
                        g
                    };
                    let prev_surrender = if bar_keep_kb && focused {
                        Some(ui.ctx().options_mut(|o| {
                            std::mem::replace(
                                &mut o.input_options.surrender_focus_on,
                                egui::SurrenderFocusOn::Never,
                            )
                        }))
                    } else {
                        None
                    };
                    let out = egui::TextEdit::multiline(&mut buf.text)
                        .id(editor_id)
                        .code_editor()
                        .frame(egui::Frame::NONE)
                        .desired_width(f32::INFINITY)
                        .desired_rows(lines.max(24))
                        .lock_focus(true)
                        .layouter(&mut layouter)
                        .show(ui);
                    if let Some(prev) = prev_surrender {
                        ui.ctx().options_mut(|o| o.input_options.surrender_focus_on = prev);
                    }
                    if !buf.diagnostics.is_empty() {
                        let te_rect = out.response.rect;
                        let painter = ui.painter_at(te_rect);
                        let src_lines: Vec<&str> = buf.text.split('\n').collect();
                        let char_w = ui.fonts_mut(|f| f.glyph_width(&font, ' ')).max(6.0);
                        let mut drawn_lines: std::collections::HashSet<usize> = std::collections::HashSet::new();
                        for d in &buf.diagnostics {
                            if d.line < 1 || d.line > src_lines.len() || !drawn_lines.insert(d.line) {
                                continue;
                            }
                            let raw_l = src_lines[d.line - 1];
                            let lead_ws = raw_l.chars().take_while(|c| *c == ' ' || *c == '\t').count();
                            let trimmed_len = raw_l.trim().chars().count().max(1);
                            let x0 = te_rect.min.x + (lead_ws as f32) * char_w;
                            let x1 = (x0 + (trimmed_len as f32) * char_w).min(te_rect.max.x - 4.0);
                            let y_base = te_rect.min.y + 2.0 + (d.line as f32) * line_h - 1.5;
                            let col = if d.severity == crate::luau_intellisense::ScriptDiagSeverity::Error {
                                pal.danger
                            } else {
                                pal.warning
                            };
                            let mut pts = Vec::new();
                            let step = 3.0f32;
                            let mut x = x0;
                            let mut up = true;
                            while x <= x1 {
                                pts.push(egui::pos2(x, y_base + if up { -1.2 } else { 1.2 }));
                                x += step;
                                up = !up;
                            }
                            if pts.len() >= 2 {
                                painter.add(egui::Shape::line(pts, Stroke::new(1.2, col)));
                            }
                        }
                        if let Some(hover_pos) = out.response.hover_pos() {
                            let hovered_line = (((hover_pos.y - te_rect.min.y - 2.0) / line_h).floor() as isize + 1)
                                .clamp(1, lines as isize) as usize;
                            let line_diags: Vec<&crate::luau_intellisense::ScriptDiagnostic> = buf
                                .diagnostics
                                .iter()
                                .filter(|d| d.line == hovered_line)
                                .collect();
                            if !line_diags.is_empty() {
                                egui::Tooltip::always_open(
                                    ui.ctx().clone(),
                                    ui.layer_id(),
                                    egui::Id::new(("script_diag_hover", r, hovered_line)),
                                    egui::PopupAnchor::Pointer,
                                )
                                .show(|ui| {
                                    for d in line_diags {
                                        let col = if d.severity == crate::luau_intellisense::ScriptDiagSeverity::Error {
                                            pal.danger
                                        } else {
                                            pal.warning
                                        };
                                        ui.label(
                                            RichText::new(format!("[{}] {}", d.code, d.message))
                                                .small()
                                                .color(col),
                                        );
                                    }
                                });
                            }
                        }
                    }
                    // The soft keyboard came up under the editor: the caret
                    // scrolls into the room left above it.
                    #[cfg(target_os = "android")]
                    crate::android::keyboard::reveal_cursor(ui, &out);

                    if let Some(cr) = out.cursor_range {
                        let mut cr_rect = out.galley.pos_from_cursor(cr.primary);
                        cr_rect.max.y = cr_rect.max.y.max(cr_rect.min.y + row_h);
                        let translated = cr_rect.translate(
                            out.galley_pos.to_vec2() - egui::vec2(out.galley.rect.left(), 0.0),
                        );
                        caret_pos = Some((translated.left_bottom(), translated.left_top()));
                        if bar_acted {
                            ui.scroll_to_rect(translated.expand2(egui::vec2(8.0, 8.0)), None);
                        }
                        let (a, b) = (cr.primary.index.0, cr.secondary.index.0);
                        if a == b {
                            post_edit_cursor = Some(a);
                        }
                    }

                    let resp = out.response.response;
                    if resp.changed() {
                        changed = true;
                        buf.edited = Instant::now();
                    }
                    if let Some(line) = scroll_to_line {
                        let y = resp.rect.top() + line.saturating_sub(1) as f32 * row_h;
                        ui.scroll_to_rect(
                            egui::Rect::from_min_size(
                                egui::pos2(resp.rect.left(), y),
                                egui::vec2(1.0, row_h),
                            ),
                            Some(egui::Align::Center),
                        );
                    }
                });
            });

        if let Some((bottom, top)) = caret_pos {
            buf.ac.caret_bottom = Some(bottom);
            buf.ac.caret_top = Some(top);
        }

        // Apply auto-closing brackets/quotes, smart skip-over, smart backspace,
        // and smart Luau block auto-close / auto-indent on Enter (including Android IME commits).
        let mut cursor_override: Option<usize> = None;
        if changed && !bar_acted && doc_undo_label.is_none() {
            if let Some(nc) = post_edit_cursor {
                let edited = if let Some(pc) = prev_cursor {
                    apply_auto_edit(&prev_text, pc, &buf.text, nc)
                } else {
                    apply_newline_auto_indent(&prev_text, &buf.text, nc)
                };
                if let Some((updated, new_cur)) = edited {
                    buf.text = updated;
                    post_edit_cursor = Some(new_cur);
                    cursor_override = Some(new_cur);
                }
            }
        }

        // Render touch-friendly Luau autocomplete popup when open.
        if buf.ac.open && !buf.ac.items.is_empty() {
            let popup_w = 270.0_f32;
            let row_height = 30.0_f32; // >= 28pt for Android touch ergonomics
            let visible_rows = buf.ac.items.len().min(7);
            let est_h = (visible_rows as f32 * row_height + 12.0).min(230.0);
            let screen = ui.ctx().content_rect();
            let base_bottom = buf.ac.caret_bottom.unwrap_or(screen.center());
            let base_top = buf.ac.caret_top.unwrap_or(base_bottom);
            let x = base_bottom.x.clamp(screen.left() + 6.0, (screen.right() - popup_w - 6.0).max(screen.left() + 6.0));
            let y = if base_bottom.y + 4.0 + est_h <= screen.bottom() - 8.0 {
                base_bottom.y + 4.0
            } else {
                (base_top.y - est_h - 4.0).max(screen.top() + 6.0)
            };

            let area_resp = egui::Area::new(egui::Id::new(("script_ac_popup", r)))
                .order(egui::Order::Foreground)
                .fixed_pos(egui::pos2(x, y))
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style())
                        .fill(pal.popup_bg)
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::same(4))
                        .show(ui, |ui| {
                            ui.set_min_width(popup_w);
                            ui.set_max_width(popup_w);
                            egui::ScrollArea::vertical()
                                .id_salt(("script_ac_scroll", r))
                                .max_height(220.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    for (idx, item) in buf.ac.items.iter().enumerate() {
                                        let is_sel = idx == buf.ac.selected
                                            && (!buf.ac.exact_local_match || buf.ac.user_navigated);
                                        let (rect, resp) = ui.allocate_exact_size(
                                            egui::vec2(popup_w - 8.0, row_height),
                                            egui::Sense::click(),
                                        );
                                        if is_sel || resp.hovered() {
                                            let fill = if is_sel {
                                                pal.selection
                                            } else {
                                                pal.hover
                                            };
                                            ui.painter().rect_filled(rect, 4.0, fill);
                                        }
                                        let (badge, badge_color) = item.kind.badge();
                                        let badge_rect = egui::Rect::from_min_size(
                                            egui::pos2(rect.left() + 4.0, rect.center().y - 9.0),
                                            egui::vec2(28.0, 18.0),
                                        );
                                        ui.painter().rect_filled(
                                            badge_rect,
                                            3.0,
                                            Color32::from_rgba_unmultiplied(
                                                badge_color.r(),
                                                badge_color.g(),
                                                badge_color.b(),
                                                if pal.is_light { 36 } else { 56 },
                                            ),
                                        );
                                        ui.painter().text(
                                            badge_rect.center(),
                                            egui::Align2::CENTER_CENTER,
                                            badge,
                                            FontId::monospace(10.0),
                                            badge_color,
                                        );
                                        let label_x = badge_rect.right() + 6.0;
                                        ui.painter().text(
                                            egui::pos2(label_x, rect.center().y),
                                            egui::Align2::LEFT_CENTER,
                                            &item.label,
                                            FontId::monospace(13.0),
                                            if is_sel { pal.selection_text } else { pal.text },
                                        );
                                        if !item.detail.is_empty() {
                                            ui.painter().text(
                                                egui::pos2(rect.right() - 6.0, rect.center().y),
                                                egui::Align2::RIGHT_CENTER,
                                                &item.detail,
                                                FontId::proportional(10.5),
                                                if is_sel { pal.selection_text } else { pal.text_dim },
                                            );
                                        }
                                        if resp.clicked() {
                                            accept_ac_idx = Some(idx);
                                        }
                                    }
                                });
                        });
                });

            // Dismiss popup if the user taps outside both the editor and the popup.
            if !focused
                && accept_ac_idx.is_none()
                && !area_resp.response.contains_pointer()
                && ui.input(|i| i.pointer.any_pressed())
            {
                buf.ac.open = false;
            }
        }

        // The cursor / selection as the plugins' ScriptDocument sees it
        // (Studio's 1-based line, character), and selections they set.
        let mut state = egui::TextEdit::load_state(ui.ctx(), editor_id);
        let mut word_end: Option<usize> = post_edit_cursor;
        if let Some(st) = state.as_mut() {
            if let Some(new_cur) = cursor_override {
                st.cursor.set_char_range(Some(egui::text::CCursorRange::one(
                    egui::text::CCursor::new(new_cur),
                )));
                st.clone().store(ui.ctx(), editor_id);
                word_end = Some(new_cur);
            }
            if let Some(cr) = st.cursor.char_range() {
                let (a, b) = (cr.primary.index.0, cr.secondary.index.0);
                let pa = crate::plugin_host::script_docs::pos_of(&buf.text, a);
                let pb = crate::plugin_host::script_docs::pos_of(&buf.text, b);
                crate::plugin_host::script_docs::set_selection(r, (pa.0, pa.1, pb.0, pb.1), true);
                if a == b {
                    word_end = Some(a);
                }
            }
        }

        // Apply accepted autocomplete suggestion (from tap or Tab/Enter).
        if let Some(idx) = accept_ac_idx {
            if let Some(item) = buf.ac.items.get(idx).cloned() {
                let chars: Vec<char> = buf.text.chars().collect();
                let end = word_end.unwrap_or(buf.ac.cursor).min(chars.len());
                let start = buf.ac.replace_start.min(end);
                let insert_chars: Vec<char> = item.insert.chars().collect();
                let new_cur = start + insert_chars.len();
                buf.text = chars[..start]
                    .iter()
                    .chain(insert_chars.iter())
                    .chain(chars[end..].iter())
                    .collect();
                buf.ac.open = false;
                buf.ac.items.clear();
                buf.completions.clear();
                buf.edited = Instant::now();
                changed = true;
                word_end = Some(new_cur);
                if let Some(st) = state.as_mut() {
                    st.cursor.set_char_range(Some(egui::text::CCursorRange::one(
                        egui::text::CCursor::new(new_cur),
                    )));
                    st.clone().store(ui.ctx(), editor_id);
                }
                ui.ctx().memory_mut(|m| m.request_focus(editor_id));
            }
        }

        // Apply Find match selection range to TextEdit without stealing focus from Find bar.
        if let (Some((sel_a, sel_b)), Some(st)) = (select_char_range, state.as_mut()) {
            st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(sel_a),
                egui::text::CCursor::new(sel_b),
            )));
            st.clone().store(ui.ctx(), editor_id);
        }

        // Track consecutive Backspaces (to suppress autocomplete after 2 backspaces)
        // and cursor movement to a new word/line (which re-enables autocomplete).
        if (changed || backspace_key_pressed) && accept_ac_idx.is_none() && doc_undo_label.is_none() {
            buf.ac.record_edit(&prev_text, prev_cursor, &buf.text, word_end, backspace_key_pressed);
        } else if let Some(cur) = word_end {
            buf.ac.record_cursor_move(&buf.text, cur);
        }

        // Manual Ctrl+Space autocomplete trigger (matches Roblox Studio).
        let manual_ac = ac_enabled
            && ui.ctx().memory(|m| m.has_focus(editor_id))
            && ui.ctx().input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::Space));
        if manual_ac {
            buf.ac.suppressed_by_backspace = false;
            buf.ac.consecutive_backspaces = 0;
            buf.ac.suppressed_line = None;
            buf.ac.suppressed_word_start = None;
        }
        // Update built-in autocomplete candidates whenever text changes or Ctrl+Space is pressed.
        if !ac_enabled {
            buf.ac.open = false;
            buf.ac.items.clear();
        } else if (changed || manual_ac) && accept_ac_idx.is_none() && doc_undo_label.is_none() {
            if buf.ac.suppressed_by_backspace && !manual_ac {
                buf.ac.open = false;
                buf.ac.items.clear();
            } else if let Some(cur) = word_end {
                let dynamic_locals = scrape_dynamic_identifiers(&buf.text);
                if let Some((ac_ctx, items)) = build_completions_with_doc(&buf.text, cur, Some(&self.game.doc), Some(r), &buf.completions) {
                    buf.ac.update_from_completions(&buf.text, cur, &ac_ctx, items, &dynamic_locals);
                } else {
                    buf.ac.open = false;
                    buf.ac.items.clear();
                }
            } else {
                buf.ac.open = false;
                buf.ac.items.clear();
            }
        }

        if focused && ui.ctx().input(|i| i.key_pressed(egui::Key::F12)) {
            if let Some(cur) = state
                .as_ref()
                .and_then(|st| st.cursor.char_range())
                .map(|cr| cr.primary.index.0)
            {
                match crate::luau_intellisense::go_to_definition(&buf.text, cur, Some(&self.game.doc), Some(r)) {
                    Some(crate::luau_intellisense::GoToTarget::Line(target_line)) => {
                        self.scripts.goto.insert(r, target_line);
                    }
                    Some(crate::luau_intellisense::GoToTarget::Script(target_ref)) => {
                        self.open_script.push(target_ref);
                    }
                    None => {}
                }
            }
        }
        if let (Some(line), Some(mut st)) = (goto, state.clone()) {
            // (the profiler's jump: the cursor at the line's start, focused)
            let at = crate::plugin_host::script_docs::index_of(&buf.text, line as i64, 1);
            st.cursor.set_char_range(Some(egui::text::CCursorRange::one(
                egui::text::CCursor::new(at),
            )));
            st.store(ui.ctx(), editor_id);
            ui.ctx().memory_mut(|m| m.request_focus(editor_id));
            self.scripts.goto.remove(&r);
        }
        if let Some((sel, mut st)) =
            crate::plugin_host::script_docs::take_selection_request(r).zip(state)
        {
            let a = crate::plugin_host::script_docs::index_of(&buf.text, sel.0, sel.1);
            let b = crate::plugin_host::script_docs::index_of(&buf.text, sel.2, sel.3);
            st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(b),
                egui::text::CCursor::new(a),
            )));
            st.store(ui.ctx(), editor_id);
        }

        if changed {
            let text = self
                .scripts
                .bufs
                .get(&r)
                .map(|b| b.text.clone())
                .unwrap_or_default();
            // ScriptEditorService's TextDocumentDidChange for the person's typing.
            if let Some(c) = crate::plugin_host::script_docs::diff(&source, &text) {
                crate::plugin_host::script_docs::changed(r, vec![c]);
            }
            // Plugins' autocomplete for the word being typed.
            let pos = word_end.map(|i| crate::plugin_host::script_docs::pos_of(&text, i));
            let (undo_label, merge_key) = match doc_undo_label {
                Some(label) => (label, None),
                None => ("Edit script", Some(format!("source:{r:?}"))),
            };
            self.game.doc.set_props(
                undo_label,
                vec![(r, rbx_dom_weak::ustr("Source"), Variant::String(text.clone()))],
                merge_key,
            );
            if let Some(b) = self.scripts.bufs.get_mut(&r) {
                b.last_doc_source = text.clone();
            }
            let typing_word = word_end.is_some_and(|word_end| {
                let c: Vec<char> = text.chars().collect();
                let i = word_end.min(c.len());
                i > 0
                    && (c[i - 1].is_alphanumeric()
                        || c[i - 1] == '_'
                        || c[i - 1] == '.'
                        || c[i - 1] == ':')
            });
            let items = match (pos, typing_word) {
                (Some((line, ch)), true) => self
                    .plugins
                    .with_edit(&mut self.game.doc, |rt| {
                        let lua = &rt.lua;
                        if crate::plugin_host::api::script_editor::has_callbacks(lua).0 {
                            crate::plugin_host::api::script_editor::autocomplete(lua, r, line, ch)
                                .unwrap_or_default()
                        } else {
                            Vec::new()
                        }
                    })
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            if let Some(b) = self.scripts.bufs.get_mut(&r) {
                b.completions = items;
                // Re-merge plugin items into the open popup if any arrived.
                if ac_enabled && !b.ac.suppressed_by_backspace && !b.completions.is_empty() && accept_ac_idx.is_none() {
                    if let Some(cur) = word_end {
                        let dynamic_locals = scrape_dynamic_identifiers(&b.text);
                        if let Some((ac_ctx, merged)) =
                            build_completions_with_doc(&b.text, cur, Some(&self.game.doc), Some(r), &b.completions)
                        {
                            b.ac.update_from_completions(&b.text, cur, &ac_ctx, merged, &dynamic_locals);
                        }
                    }
                }
            }
        }

        // Commit Portrait helper bar state and keep focus on the code editor after bar actions.
        self.scripts.portrait_select_mode = bar_select_mode;
        self.scripts.portrait_slider_norm = bar_slider_norm;
        self.scripts.portrait_slide_accum = bar_slide_accum;
        self.scripts.portrait_slider_rect = bar_slider_rect;
        if bar_acted || bar_keep_kb {
            self.scripts.portrait_bar_keep_kb_frames = 12;
        } else {
            self.scripts.portrait_bar_keep_kb_frames = self.scripts.portrait_bar_keep_kb_frames.saturating_sub(1);
        }
        let keep_kb_active = self.scripts.portrait_bar_keep_kb_frames > 0;
        self.scripts.portrait_bar_keep_kb = keep_kb_active;
        if !bar_events.is_empty() {
            self.scripts.portrait_queued_events.extend(bar_events);
        }
        if keep_kb_active {
            ui.ctx().memory_mut(|m| {
                if !m.has_focus(editor_id) {
                    m.request_focus(editor_id);
                }
                m.set_focus_lock_filter(
                    editor_id,
                    egui::EventFilter {
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        tab: true,
                        escape: false,
                    },
                );
            });
            ui.ctx().request_repaint();
        }

        // Apply toolbar button actions after mutable borrows of `buf` are done.
        if save_to_edit {
            self.save_playtest_script_to_edit(r);
        }
        if toggle_maximize {
            if is_maximized {
                self.scripts.maximized = None;
                self.scripts.portrait_bar_keep_kb = false;
                self.scripts.portrait_bar_keep_kb_frames = 0;
                if self.scripts.script_portrait {
                    self.scripts.script_portrait = false;
                    self.sync_orientation(true);
                }
            } else {
                self.scripts.maximized = Some(r);
            }
        }
        if toggle_portrait {
            let next_portrait = !is_portrait;
            self.scripts.script_portrait = next_portrait;
            // Portrait mode always opens the Script Editor fullscreen so dock panels
            // never squeeze or hide buttons behind them.
            if next_portrait {
                self.scripts.maximized = Some(r);
            }
            self.sync_orientation(true);
        }

        if buf_needs_repaint(self.scripts.bufs.get(&r)) {
            ui.ctx().request_repaint_after(Duration::from_millis(300));
        }
    }

    /// Opens the script at instance path `path` (as the profiler names it),
    /// at `line` if given. False when no script has that path.
    pub fn open_script_named(&mut self, path: &str, line: Option<u32>) -> bool {
        let found = self
            .game
            .doc
            .dom
            .descendants()
            .filter(|i| matches!(i.class.as_str(), "Script" | "LocalScript" | "ModuleScript"))
            .map(|i| i.referent())
            .find(|&r| self.full_name(r) == path);
        match found {
            Some(r) => {
                self.open_script.push(r);
                if let Some(l) = line {
                    self.scripts.goto.insert(r, l as usize);
                }
                true
            }
            None => {
                self.warn(format!("MicroProfiler: no script named {path} in the DataModel being shown"));
                false
            }
        }
    }

    /// Opens the script matching a debugger source path (handling StarterPlayer /
    /// StarterGui / StarterPack runtime clone aliases) and scrolls to `line` (1-based).
    pub fn open_debugger_source(&mut self, source: &str, line: Option<usize>) -> bool {
        let norm = rustudio_engine::debugger::normalize_source(source);
        if norm.is_empty() {
            return false;
        }
        let mut exact: Option<Ref> = None;
        let mut alias: Option<Ref> = None;
        for inst in self.game.doc.dom.descendants() {
            if !matches!(inst.class.as_str(), "Script" | "LocalScript" | "ModuleScript") {
                continue;
            }
            let r = inst.referent();
            let mcp_path = crate::mcp::tree::path(&self.game.doc, r);
            let full = self.full_name(r);
            if rustudio_engine::debugger::normalize_source(&mcp_path) == norm
                || rustudio_engine::debugger::normalize_source(&full) == norm
            {
                exact = Some(r);
                break;
            }
            if alias.is_none()
                && (rustudio_engine::debugger::source_matches(source, &mcp_path)
                    || rustudio_engine::debugger::source_matches(source, &full))
            {
                alias = Some(r);
            }
        }
        if let Some(r) = exact.or(alias) {
            self.open_script.push(r);
            if let Some(l) = line.filter(|&l| l > 0) {
                self.scripts.goto.insert(r, l);
            }
            true
        } else {
            false
        }
    }

    fn full_name(&self, r: Ref) -> String {
        let root = self.game.doc.dom.root_ref();
        let mut parts = Vec::new();
        let mut cur = r;
        while let Some(i) = self.game.doc.dom.get_by_ref(cur) {
            if cur == root {
                break;
            }
            parts.push(i.name.clone());
            cur = i.parent();
        }
        parts.reverse();
        parts.join(".")
    }
}

pub(crate) fn is_script_class(class: &str) -> bool {
    matches!(class, "Script" | "LocalScript" | "ModuleScript")
}

/// Returns the dot-separated DataModel path of `r` (e.g. `ServerScriptService.MyScript`).
pub(crate) fn instance_path_in_doc(doc: &rustudio_core::doc::Document, r: Ref) -> Option<String> {
    doc.dom.get_by_ref(r)?;
    let root = doc.dom.root_ref();
    let mut parts = Vec::new();
    let mut cur = r;
    while let Some(i) = doc.dom.get_by_ref(cur) {
        if cur == root {
            break;
        }
        parts.push(i.name.clone());
        cur = i.parent();
    }
    parts.reverse();
    Some(parts.join("."))
}

/// Maps a Playtest script path to candidate Edit DataModel paths, handling
/// exact paths as well as runtime clones under `Players.<Name>` and `Workspace.<Name>`.
pub(crate) fn candidate_edit_paths(play_path: &str) -> Vec<String> {
    let mut out = vec![play_path.to_string()];
    let parts: Vec<&str> = play_path.split('.').collect();
    if parts.len() >= 4 && parts[0] == "Players" {
        let rest = parts[3..].join(".");
        match parts[2] {
            "PlayerScripts" => out.push(format!("StarterPlayer.StarterPlayerScripts.{rest}")),
            "PlayerGui" => out.push(format!("StarterGui.{rest}")),
            "Backpack" => out.push(format!("StarterPack.{rest}")),
            _ => {}
        }
    } else if parts.len() >= 3 && parts[0] == "Workspace" {
        let rest = parts[2..].join(".");
        out.push(format!("StarterPlayer.StarterCharacterScripts.{rest}"));
    }
    out
}

#[derive(Clone, Debug)]
struct ScriptLookupInfo {
    r: Ref,
    path: Option<String>,
    class: Option<String>,
    name: Option<String>,
}

impl ScriptLookupInfo {
    fn from_doc(doc: &rustudio_core::doc::Document, r: Ref) -> Self {
        let inst = doc.dom.get_by_ref(r);
        Self {
            r,
            path: instance_path_in_doc(doc, r),
            class: inst.map(|i| i.class.to_string()),
            name: inst.map(|i| i.name.clone()),
        }
    }
}

fn find_matching_script_by_lookup(
    edit_doc: &rustudio_core::doc::Document,
    lookup: &ScriptLookupInfo,
) -> Option<Ref> {
    // 1. Direct Ref match (preserved Refs or Edit-mode tab Refs).
    if let Some(inst) = edit_doc.dom.get_by_ref(lookup.r) {
        if is_script_class(inst.class.as_str()) {
            let class_ok = lookup.class.as_deref().is_none_or(|c| c == inst.class.as_str());
            let name_ok = lookup.name.as_deref().is_none_or(|n| n == inst.name.as_str());
            if class_ok && name_ok {
                return Some(lookup.r);
            }
        }
    }
    // 2. Hierarchical path match (including Starter* runtime clone remappings).
    let play_path = lookup.path.as_deref()?;
    for cand in candidate_edit_paths(play_path) {
        let mut fallback: Option<Ref> = None;
        for inst in edit_doc.dom.descendants() {
            if !is_script_class(inst.class.as_str()) {
                continue;
            }
            let cand_ref = inst.referent();
            if instance_path_in_doc(edit_doc, cand_ref).as_deref() == Some(cand.as_str()) {
                if lookup.class.as_deref() == Some(inst.class.as_str()) {
                    return Some(cand_ref);
                }
                if fallback.is_none() {
                    fallback = Some(cand_ref);
                }
            }
        }
        if fallback.is_some() {
            return fallback;
        }
    }
    None
}

/// Finds the script in `edit_doc` corresponding to `play_ref` in `play_doc`.
pub(crate) fn find_matching_script_in_edit_doc(
    play_doc: &rustudio_core::doc::Document,
    edit_doc: &rustudio_core::doc::Document,
    play_ref: Ref,
) -> Option<Ref> {
    let lookup = ScriptLookupInfo::from_doc(play_doc, play_ref);
    find_matching_script_by_lookup(edit_doc, &lookup)
}

fn save_script_source_with_lookup(
    edit_doc: &mut rustudio_core::doc::Document,
    lookup: &ScriptLookupInfo,
    source: &str,
) -> Result<(Ref, String), String> {
    let Some(edit_ref) = find_matching_script_by_lookup(edit_doc, lookup) else {
        let label = lookup
            .name
            .clone()
            .or_else(|| lookup.path.clone())
            .unwrap_or_else(|| "Script".to_string());
        return Err(format!("Could not find {label} in Edit mode"));
    };
    let script_name = edit_doc
        .dom
        .get_by_ref(edit_ref)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Script".to_string());
    edit_doc.set_props(
        "Save script from Playtest",
        vec![(edit_ref, rbx_dom_weak::ustr("Source"), Variant::String(source.to_string()))],
        None,
    );
    Ok((edit_ref, script_name))
}

/// Saves `source` from a Playtest script `play_ref` back into `edit_doc`,
/// returning `(edit_ref, script_name)` on success.
#[cfg(test)]
pub(crate) fn save_script_source_to_edit_doc(
    play_doc: &rustudio_core::doc::Document,
    edit_doc: &mut rustudio_core::doc::Document,
    play_ref: Ref,
    source: &str,
) -> Result<(Ref, String), String> {
    let lookup = ScriptLookupInfo::from_doc(play_doc, play_ref);
    save_script_source_with_lookup(edit_doc, &lookup, source)
}

fn buf_needs_repaint(b: Option<&ScriptBuf>) -> bool {
    b.is_some_and(|b| b.checked.as_deref() != Some(b.text.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens() {
        let t = tokenize("local x = 5 -- hi\nprint(\"a\")");
        let kinds: Vec<Tok> = t
            .iter()
            .filter(|(_, k)| *k != Tok::Plain || false)
            .map(|(_, k)| *k)
            .collect();
        assert_eq!(kinds[0], Tok::Keyword);
        assert!(
            kinds.contains(&Tok::Num)
                && kinds.contains(&Tok::Comment)
                && kinds.contains(&Tok::Str)
                && kinds.contains(&Tok::Global)
        );
    }

    #[test]
    fn syntax_error_line() {
        let e = runtime::check_syntax("local a = 1\nlocal = 2\n", "Workspace.S").unwrap();
        assert_eq!(e.0, 2, "{e:?}");
    }

    #[test]
    fn autocomplete_keywords_and_stdlib() {
        let (ctx, items) = build_completions("loc", 3, &[]).unwrap();
        assert_eq!(ctx.replace_start, 0);
        assert!(items.iter().any(|i| i.label == "local" && i.kind == AcKind::Keyword));

        let (_, items) = build_completions("task.", 5, &[]).unwrap();
        assert!(items.iter().any(|i| i.label == "wait"));
        assert!(items.iter().any(|i| i.label == "spawn"));

        let (_, items) = build_completions("game:", 5, &[]).unwrap();
        assert!(items.iter().any(|i| i.label == "GetService"));
        assert!(items.iter().any(|i| i.label == "FindFirstChild"));
    }

    #[test]
    fn autocomplete_dynamic_identifiers() {
        let src = "local mySpeed = 16\nfunction jumpBoost(power)\nend\nmyS";
        let (_, items) = build_completions(src, src.len(), &[]).unwrap();
        assert!(items.iter().any(|i| i.label == "mySpeed" && i.kind == AcKind::Local));
    }

    #[test]
    fn auto_close_skip_and_backspace() {
        // Auto-close `(`
        let (t, c) = apply_auto_edit("print", 5, "print(", 6).unwrap();
        assert_eq!(t, "print()");
        assert_eq!(c, 6);

        // Smart skip-over `)`
        let (t, c) = apply_auto_edit("print()", 6, "print())", 7).unwrap();
        assert_eq!(t, "print()");
        assert_eq!(c, 7);

        // Smart backspace on empty `()`
        let (t, c) = apply_auto_edit("print()", 6, "print)", 5).unwrap();
        assert_eq!(t, "print");
        assert_eq!(c, 5);

        // Auto-close quotes & skip-over
        let (t, c) = apply_auto_edit("local s = ", 10, "local s = \"", 11).unwrap();
        assert_eq!(t, "local s = \"\"");
        assert_eq!(c, 11);
        let (t, c) = apply_auto_edit("local s = \"\"", 11, "local s = \"\"\"", 12).unwrap();
        assert_eq!(t, "local s = \"\"");
        assert_eq!(c, 12);
    }

    #[test]
    fn auto_close_luau_blocks() {
        // `if ... then`
        let (t, c) = apply_auto_edit("  if x then", 11, "  if x then\n", 12).unwrap();
        assert_eq!(t, "  if x then\n      \n  end");
        assert_eq!(c, 18);

        // `function foo()`
        let (t, c) = apply_auto_edit("local function foo()", 20, "local function foo()\n", 21).unwrap();
        assert_eq!(t, "local function foo()\n    \nend");
        assert_eq!(c, 25);

        // `repeat`
        let (t, c) = apply_auto_edit("repeat", 6, "repeat\n", 7).unwrap();
        assert_eq!(t, "repeat\n    \nuntil ");
        assert_eq!(c, 11);

        // Already balanced `if ... then ... end` should indent without inserting another `end`
        let (t, c) = apply_auto_edit("if x then\nend", 9, "if x then\n\nend", 10).unwrap();
        assert_eq!(t, "if x then\n    \nend");
        assert_eq!(c, 14);
        assert_eq!(t.matches("end").count(), 1);
    }

    #[test]
    fn find_and_replace_matches() {
        let src = "local foo = Foo + foo\nprint(FOO)";
        let m_ci = find_matches_in_text(src, "foo", false);
        assert_eq!(m_ci.len(), 4);
        let m_cs = find_matches_in_text(src, "foo", true);
        assert_eq!(m_cs.len(), 2);

        let (replaced, count) = replace_all_in_text(src, "foo", "bar", false);
        assert_eq!(count, 4);
        assert_eq!(replaced, "local bar = bar + bar\nprint(bar)");

        let (replaced_cs, count_cs) = replace_all_in_text(src, "foo", "bar", true);
        assert_eq!(count_cs, 2);
        assert_eq!(replaced_cs, "local bar = Foo + bar\nprint(FOO)");
    }

    #[test]
    fn toggle_comment_single_and_multi_line() {
        let (t, lo, hi) = toggle_comment_lines("    local x = 1", 8, 8);
        assert_eq!(t, "    -- local x = 1");
        assert_eq!((lo, hi), (11, 11));

        let (t2, lo2, hi2) = toggle_comment_lines(&t, lo, hi);
        assert_eq!(t2, "    local x = 1");
        assert_eq!((lo2, hi2), (8, 8));

        let multi = "  local a = 1\n  local b = 2\n  local c = 3";
        let (tm, mlo, mhi) = toggle_comment_lines(multi, 2, 26);
        assert_eq!(tm, "  -- local a = 1\n  -- local b = 2\n  local c = 3");
        let (tm2, _, _) = toggle_comment_lines(&tm, mlo, mhi);
        assert_eq!(tm2, multi);
    }

    #[test]
    fn highlights_const_and_contextual_export() {
        let src = "export const MAX = 10
export local x = 1
export function foo()
end
export type Foo = number
local export = 5
print(m.export)";
        let toks: Vec<(&str, Tok)> = tokenize(src)
            .into_iter()
            .map(|(r, k)| (&src[r], k))
            .filter(|(s, _)| !s.trim().is_empty())
            .collect();

        // First 4 `export` occurrences (before const/local/function/type) must be Tok::Keyword.
        let export_toks: Vec<Tok> = toks
            .iter()
            .filter(|(s, _)| *s == "export")
            .map(|(_, k)| *k)
            .collect();
        assert_eq!(
            export_toks,
            vec![
                Tok::Keyword,
                Tok::Keyword,
                Tok::Keyword,
                Tok::Keyword,
                Tok::Plain,
                Tok::Plain,
            ]
        );
        assert!(toks.iter().any(|(s, k)| *s == "const" && *k == Tok::Keyword));
    }

    #[test]
    fn auto_close_if_local_while_local_and_export_function() {
        // `if local x = foo() then`
        let (t, _) = apply_auto_edit(
            "if local x = foo() then",
            23,
            "if local x = foo() then
",
            24,
        )
        .unwrap();
        assert_eq!(t, "if local x = foo() then
    
end");

        // `elseif local y = bar() then` should NOT insert another `end`
        assert!(line_block_closer("elseif local y = bar() then").is_none());

        // `while local item = next() do`
        let (t, _) = apply_auto_edit(
            "while local item = next() do",
            28,
            "while local item = next() do
",
            29,
        )
        .unwrap();
        assert_eq!(t, "while local item = next() do
    
end");

        // `export function greet(name)`
        let (t, _) = apply_auto_edit(
            "export function greet(name)",
            27,
            "export function greet(name)
",
            28,
        )
        .unwrap();
        assert_eq!(t, "export function greet(name)
    
end");

        // `if local` expression should not unbalance block_balance
        let expr_src = "local v = if local x = opt then x else 0
if ok then
end";
        assert_eq!(block_balance(expr_src), (0, 0));
    }

    #[test]
    fn manual_newline_auto_indent_desktop_and_android_ime() {
        // Android IME commits "then\n" in a single frame (multi-char insert)
        let (t, c) = apply_auto_edit("if x ", 5, "if x then\n", 10).unwrap();
        assert_eq!(t, "if x then\n    \nend");
        assert_eq!(c, 14);

        // Android IME with composing selection (`prev_cursor == None`)
        let (t, c) = apply_newline_auto_indent("for i = 1, 10 ", "for i = 1, 10 do\n", 17).unwrap();
        assert_eq!(t, "for i = 1, 10 do\n    \nend");
        assert_eq!(c, 21);

        // `else` and `elseif ... then` indent one level deeper without adding `end`
        let (t, c) = apply_auto_edit("  else", 6, "  else\n", 7).unwrap();
        assert_eq!(t, "  else\n      ");
        assert_eq!(c, 13);

        let (t, c) = apply_auto_edit("  elseif y then", 15, "  elseif y then\n", 16).unwrap();
        assert_eq!(t, "  elseif y then\n      ");
        assert_eq!(c, 22);

        // Bracket pair `{|}` split on Enter
        let (t, c) = apply_auto_edit("local t = {}", 11, "local t = {\n}", 12).unwrap();
        assert_eq!(t, "local t = {\n    \n}");
        assert_eq!(c, 16);

        // Unclosed `{` or `(` indents one level deeper
        let (t, c) = apply_auto_edit("local t = {", 11, "local t = {\n", 12).unwrap();
        assert_eq!(t, "local t = {\n    ");
        assert_eq!(c, 16);

        let (t, c) = apply_auto_edit("call(", 5, "call(\n", 6).unwrap();
        assert_eq!(t, "call(\n    ");
        assert_eq!(c, 10);

        // Multi-line paste must NOT trigger auto-indent
        assert!(apply_newline_auto_indent("", "if x then\nprint(1)\n", 20).is_none());

        // Backspace landing right after an existing newline must NOT trigger auto-indent
        assert!(apply_newline_auto_indent("if x then\nx", "if x then\n", 10).is_none());
    }

    #[test]
    fn playtest_script_save_matches_by_path_and_marks_edit_doc_dirty() {
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_core::doc::Document;

        let service_or_insert = |doc: &mut Document, name: &str| -> Ref {
            let root = doc.dom.root_ref();
            doc.dom
                .get_by_ref(root)
                .unwrap()
                .children()
                .iter()
                .copied()
                .find(|&c| doc.dom.get_by_ref(c).is_some_and(|i| i.name == name))
                .unwrap_or_else(|| doc.insert(root, InstanceBuilder::new(name).with_name(name)))
        };

        let mut edit_doc = Document::new_place();
        let edit_sss = service_or_insert(&mut edit_doc, "ServerScriptService");
        let edit_script = edit_doc.insert(
            edit_sss,
            InstanceBuilder::new("Script")
                .with_name("MainLoop")
                .with_property("Source", Variant::String("print('old')".into())),
        );
        let edit_sp = service_or_insert(&mut edit_doc, "StarterPlayer");
        let edit_sps = edit_doc.insert(edit_sp, InstanceBuilder::new("StarterPlayerScripts").with_name("StarterPlayerScripts"));
        let edit_local = edit_doc.insert(
            edit_sps,
            InstanceBuilder::new("LocalScript")
                .with_name("ClientHud")
                .with_property("Source", Variant::String("print('hud old')".into())),
        );
        edit_doc.mark_saved_at(edit_doc.revision);
        assert!(!edit_doc.dirty());

        // Separate Playtest DataModel with distinct Refs (simulating cloned server/client DOM).
        let mut play_doc = Document::new_place();
        let play_sss = service_or_insert(&mut play_doc, "ServerScriptService");
        let play_script = play_doc.insert(
            play_sss,
            InstanceBuilder::new("Script")
                .with_name("MainLoop")
                .with_property("Source", Variant::String("print('new from playtest')".into())),
        );
        assert_ne!(play_script, edit_script);

        // Save by exact hierarchical path: ServerScriptService.MainLoop
        let (saved_ref, saved_name) = save_script_source_to_edit_doc(
            &play_doc,
            &mut edit_doc,
            play_script,
            "print('new from playtest')",
        )
        .expect("should match ServerScriptService.MainLoop");
        assert_eq!(saved_ref, edit_script);
        assert_eq!(saved_name, "MainLoop");
        assert_eq!(
            edit_doc.prop(edit_script, "Source"),
            Some(Variant::String("print('new from playtest')".into()))
        );
        assert!(edit_doc.dirty(), "Edit document must be marked dirty after saving script from Playtest");

        // Save by runtime-cloned path: Players.Player1.PlayerScripts.ClientHud -> StarterPlayer.StarterPlayerScripts.ClientHud
        let play_players = service_or_insert(&mut play_doc, "Players");
        let player1 = play_doc.insert(play_players, InstanceBuilder::new("Player").with_name("Player1"));
        let ps = play_doc.insert(player1, InstanceBuilder::new("PlayerScripts").with_name("PlayerScripts"));
        let play_local = play_doc.insert(
            ps,
            InstanceBuilder::new("LocalScript")
                .with_name("ClientHud")
                .with_property("Source", Variant::String("print('hud updated')".into())),
        );
        let (saved_local_ref, saved_local_name) = save_script_source_to_edit_doc(
            &play_doc,
            &mut edit_doc,
            play_local,
            "print('hud updated')",
        )
        .expect("should remap Players.Player1.PlayerScripts.ClientHud to StarterPlayerScripts");
        assert_eq!(saved_local_ref, edit_local);
        assert_eq!(saved_local_name, "ClientHud");
        assert_eq!(
            edit_doc.prop(edit_local, "Source"),
            Some(Variant::String("print('hud updated')".into()))
        );

        // Dynamically created script absent from Edit mode returns an error cleanly.
        let runtime_only = play_doc.insert(
            play_sss,
            InstanceBuilder::new("Script").with_name("RuntimeOnly"),
        );
        assert!(save_script_source_to_edit_doc(&play_doc, &mut edit_doc, runtime_only, "-- test").is_err());
    }

    #[test]
    fn autocomplete_two_consecutive_backspaces_suppress_until_new_ident_or_word() {
        let mut ac = AutocompleteState::default();
        ac.open = true;

        // 1st backspace: not suppressed yet.
        ac.record_edit("local iden", Some(10), "local ide", Some(9), true);
        assert_eq!(ac.consecutive_backspaces, 1);
        assert!(!ac.suppressed_by_backspace);

        // 2nd consecutive backspace: suppresses and closes popup.
        ac.record_edit("local ide", Some(9), "local id", Some(8), true);
        assert_eq!(ac.consecutive_backspaces, 2);
        assert!(ac.suppressed_by_backspace);
        assert!(!ac.open);

        // 3rd consecutive backspace (IME-style without Key::Backspace): stays suppressed.
        ac.record_edit("local id", Some(8), "local i", Some(7), false);
        assert_eq!(ac.consecutive_backspaces, 3);
        assert!(ac.suppressed_by_backspace);

        // Typing a non-whitespace identifier char lifts suppression.
        ac.record_edit("local i", Some(7), "local ix", Some(8), false);
        assert_eq!(ac.consecutive_backspaces, 0);
        assert!(!ac.suppressed_by_backspace);

        // Re-trigger 2 backspaces, then move to a new line -> lifts suppression.
        ac.record_edit("local ix", Some(8), "local i", Some(7), true);
        ac.record_edit("local i", Some(7), "local ", Some(6), true);
        assert!(ac.suppressed_by_backspace);
        ac.record_cursor_move("local \nfoo", 10);
        assert!(!ac.suppressed_by_backspace);
    }

    #[test]
    fn autocomplete_exact_local_identifier_does_not_auto_accept_on_enter_or_tab() {
        let src = "local function run(id)
    local idList = {}
    id";
        let cur = src.chars().count();
        let (ac_ctx, items) = build_completions(src, cur, &[]).expect("completions for id");
        let dynamic = scrape_dynamic_identifiers(src);
        assert!(dynamic.iter().any(|d| d == "id"), "id must be scraped from parameters");

        let mut ac = AutocompleteState::default();
        ac.update_from_completions(src, cur, &ac_ctx, items, &dynamic);
        assert!(ac.open);
        assert!(ac.exact_local_match, "typed token `id` is an exact local match");
        assert!(
            !ac.can_accept_on_enter_or_tab(),
            "Enter/Tab must not overwrite exact local identifier `id` without explicit navigation"
        );

        // Explicitly navigating with arrow keys enables Enter/Tab acceptance.
        ac.user_navigated = true;
        assert!(ac.can_accept_on_enter_or_tab());
    }

    #[test]
    fn autocomplete_studio_setting_alias_and_effect() {
        let idx = crate::studio_settings::index("Script Editor", "Autocomplete")
            .expect("Script Editor/Autocomplete alias must resolve");
        assert!(crate::studio_settings::has_effect(&crate::studio_settings::DEFS[idx]));
        let orig = crate::studio_settings::flag("Script Editor", "Autocomplete", true);
        crate::studio_settings::set(
            "Script Editor",
            "Autocomplete",
            crate::studio_settings::Val::Bool(false),
        );
        assert!(!crate::studio_settings::flag("Script Editor", "Autocomplete", true));
        assert!(!crate::studio_settings::flag("Studio", "Enable Autocomplete", true));
        crate::studio_settings::set(
            "Script Editor",
            "Autocomplete",
            crate::studio_settings::Val::Bool(orig),
        );
    }
}
