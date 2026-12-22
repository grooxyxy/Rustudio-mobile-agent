//! Room for the soft keyboard. winit never resizes an Android window for
//! the keyboard (the manifest's `adjustResize` moves NativeActivity's
//! content rect; the surface egui draws on stays the whole screen, and on
//! Android 11+ a window's frame is never resized for the keyboard at all:
//! the keyboard is an inset, `WindowInsets.Type.ime()`, that the app lays
//! itself out around), so the field being typed into sat behind it. While
//! a text field has the focus the keyboard's height is read from the window
//! insets ([`jni::keyboard_height_later`](super::jni::keyboard_height_later))
//! and
//!
//! * the editor's panels are laid out above it and the text bar over it
//!   (text_bar.rs: Cut / Copy / Paste / Select all; [`Keyboard::shrink`]
//!   takes that much — [`Keyboard::room`] — off the root `Ui` in `App::ui`,
//!   so the dock, the 3D view and the status bar move up as `adjustResize`
//!   would move an Android view)
//!   — unless a game's TextBox is typed into: the keyboard then lies over
//!   the window as it does over a phone's games, and the 3D view slides up
//!   by what shows the box above it (`Editor::keyboard_pan` in
//!   src/viewport.rs, from `Editor::keyboard_cover`; the panels above the
//!   keyboard left a landscape phone a view a few lines tall, the box
//!   squeezed or off it under the status bar). The game's scripts read
//!   the keyboard's place as `UserInputService.OnScreenKeyboardVisible /
//!   Position / Size`;
//! * it is egui's bottom safe-area inset, so windows, menus and popups keep
//!   to the area above it too ([`Keyboard::before_frame`]) — again not
//!   while a game's TextBox is typed into: egui lays its bottom panels out
//!   above the inset, and the status bar rose with the keyboard over the
//!   box the view had just slid up to show; the inset stays 0 then
//!   ([`Keyboard::cover`] tells the view how much the keyboard covers);
//! * the frame the room changes, [`reveal`] is true: the field being typed
//!   into scrolls itself into view (properties.rs `text_cell`, the script
//!   editor: [`reveal_cursor`]), as Android scrolls a focused EditText.
//!
//! The height is asked of the Java main thread every [`POLL`] while a text
//! field has the focus or the keyboard was up at the last look, without
//! waiting for the answer (it comes a frame or two later); at other times
//! nothing runs. egui keeps the last safe-area inset it was given, so the
//! inset is set every frame, zero included.
//!
//! The keyboard is shown and hidden from here ([`Keyboard::end_frame`]),
//! not by egui-winit. egui-winit shows it while egui reports an IME field
//! (`PlatformOutput::ime`: a focused `TextEdit`) and hides and shows it
//! again whenever egui asks for an IME interruption, which every
//! `request_focus` is — egui's own `TextEdit` makes one for the tap that
//! focuses it and for every tap that moves its caret, so the keyboard
//! opened, closed and opened again on each. Here the IME output is taken
//! out of the frame's output at its end, so egui-winit never asks winit
//! for the keyboard, and the activity is asked directly
//! (`AndroidApp::show_soft_input` / `hide_soft_input`, what winit's
//! `set_ime_allowed` does) when what wants it changes: a focused egui text
//! field ([`focused_text`]) or a Roblox TextBox with the focus (the game's
//! in Play, a plugin widget's: `gui::share().focus`), which egui-winit
//! never showed it for. It is asked up at once and down once nothing has
//! wanted it for [`HIDE_AFTER`] (a field losing the focus for a frame, or
//! the focus moving from one field to the next, keeps it up, as Android
//! keeps it between EditTexts).
//!
//! The readings are not followed blindly, or the layout flaps. The
//! keyboard's own slide in and out reads as 0 for a few polls, as does the
//! hide and show of a focus move. So while a text field keeps the focus:
//!
//! * the room is made as soon as a height is read (the keyboard slides in
//!   after the focus; its final height is reported from the start);
//! * a 0 reading takes nothing away for [`HIDDEN_FOR`]; past that, with the
//!   field the keyboard was up for still focused, the user hid the keyboard
//!   (Back, its own hide key) — which is invisible to the app otherwise,
//!   and nothing would bring the keyboard back but another tap — so the
//!   field's focus is released here (a TextBox's: FocusLost): the edit
//!   ends (its text kept) as the user meant, the room goes with it, and a
//!   tap starts it again;
//! * another height (the keyboard's suggestions strip or symbols page)
//!   is taken once it has been read [`STEADY_READS`] times running.
//!
//! With no text field focused the first 0 reading takes the room away:
//! the keyboard has been hidden. Each change is logged (`adb logcat -s
//! rustudio`: "soft keyboard ...").

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use egui::{SafeAreaInsets, epaint::MarginF32};

use super::jni::{KeyboardAnswer, KeyboardState};

/// How often the height is read while it matters.
const POLL: Duration = Duration::from_millis(100);
/// The keyboard read as down this long while the field it was up for
/// keeps the focus: the user hid it. Longer than its slide out and back
/// in for an IME interruption (two animations of about 200 ms) and than
/// the hide and show of a focus move between fields.
const HIDDEN_FOR: Duration = Duration::from_millis(600);
/// A new height while the keyboard is up is taken after this many
/// readings running (one reading can be mid-change).
const STEADY_READS: u32 = 2;
/// A question the main thread hasn't answered in this long is given up
/// on (it is busy with a pause or a configuration change) and asked again.
const GIVE_UP: Duration = Duration::from_secs(1);
/// Points the panels keep however tall the keyboard is.
const MIN_HEIGHT: f32 = 120.0;
/// Nothing has wanted the keyboard this long: it is asked down. Longer
/// than a field's focus is away between two frames or two fields.
const HIDE_AFTER: Duration = Duration::from_millis(250);
/// Grace period after asking the soft keyboard to open during which `follow()`
/// will never force-surrender focus due to transient `visible=false` readings.
const OPEN_GRACE: Duration = Duration::from_millis(1500);
/// Debounce window for transient `WindowFocused(false)` blips during IME attach.
const UNFOCUS_DEBOUNCE: Duration = Duration::from_millis(500);
/// Short settle window after a significant keyboard height change so trailing
/// pointer events from layout shifts do not drop text focus.
const RESIZE_GRACE: Duration = Duration::from_millis(350);

/// Set for the frame after the room for the keyboard changed (`reveal`).
static CHANGED: AtomicBool = AtomicBool::new(false);
/// Set when the user hides the soft keyboard while a Roblox TextBox has focus,
/// so plugin / game GUIs immediately drop their local focus on the next frame.
static TEXTBOX_RELEASED: AtomicBool = AtomicBool::new(false);

/// Returns `true` once after the soft keyboard dismissed a focused Roblox TextBox.
pub fn take_textbox_released() -> bool {
    TEXTBOX_RELEASED.swap(false, Ordering::AcqRel)
}

#[derive(Default)]
pub struct Keyboard {
    polled: Option<Instant>,
    /// The question out to the main thread, and when it was asked.
    asked: Option<(Instant, KeyboardAnswer)>,
    /// Whether the soft keyboard is currently visible (including floating keyboards with height 0).
    visible: bool,
    /// True once the current keyboard session has reported a docked bottom inset
    /// (>= 20% of viewport height and >= 120 pt). Floating keyboards never set
    /// this, so transient `visible=false, height=0` insets from floating Gboard
    /// do not force-release TextBox/TextEdit focus.
    seen_docked: bool,
    /// The height the panels make room for, in pixels (0: none).
    height_px: i32,
    /// The last state read, and how many times running it was read.
    last_read: Option<(KeyboardState, u32)>,
    /// Last `(visible, bottom_inset_px)` pushed by API 30+ `OnApplyWindowInsetsListener`.
    last_pushed_ime: Option<(bool, i32)>,
    /// Once API 30+ push inset events arrive, stop letting stale 100 ms polls overwrite `last_read`.
    push_insets_seen: bool,
    /// When the keyboard was last asked to open (for `OPEN_GRACE`).
    opened_at: Option<Instant>,
    /// When a `WindowFocused(false)` event began (debounced so IME attach blips don't reset state).
    unfocused_since: Option<Instant>,
    /// When `height_px` last changed significantly (for `RESIZE_GRACE`).
    last_resize_at: Option<Instant>,
    /// Since when the readings have been down while visible / room is made.
    zero_since: Option<Instant>,
    /// What the keyboard is up for.
    up_for: Option<Want>,
    /// Since when something has wanted the keyboard (for the log's timings).
    focus_since: Option<Instant>,
    /// The activity was last asked to show (true) or hide the keyboard.
    shown: bool,
    /// The text field or TextBox that last held focus while the keyboard was shown.
    last_want: Option<Want>,
    /// Suppress re-opening the keyboard for this focus target right after the
    /// user dismissed it (prevents plugin TextBox infinite re-open loops).
    suppress_reopen: Option<Want>,
    /// Since when nothing has wanted the keyboard, while `shown`.
    unwanted_since: Option<Instant>,
    /// The keyboard lies over the window (up for a game's TextBox): no
    /// room is made for it — no inset, no `shrink` — and the view slides
    /// instead (`cover`). Decided while something wants the keyboard and
    /// kept until it is down, so the panels don't jump for the frames
    /// between a TextBox's focus going and the keyboard's slide out.
    over: bool,
}

/// What wants the soft keyboard.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Want {
    /// A focused egui text field.
    Field(egui::Id),
    /// A Roblox TextBox with the focus: the game's in Play, a plugin
    /// widget's (src/gui_input.rs `keyboard` types into it).
    TextBox,
}

/// What wants the keyboard this frame, if anything. `textbox`: a Roblox
/// TextBox has the focus (the caller knows which GUIs are live: the
/// game's in Play, `Editor::gui.focus`; a plugin's,
/// `PluginUi::has_text_focus`).
pub fn wanted(ctx: &egui::Context, textbox: bool) -> Option<Want> {
    if let Some(id) = focused_text(ctx) {
        return Some(Want::Field(id));
    }
    textbox.then_some(Want::TextBox)
}

/// Releases a focused TextBox as a click elsewhere would: the scripts fire
/// FocusLost (`focus_events`), the GUI stops typing into it (`focus_req`).
fn release_textbox() {
    for ch in 0..3u8 {
        let _c = rustudio_engine::gui::share_channel(ch);
        let mut sh = rustudio_engine::gui::share();
        if let Some(f) = sh.focus.take() {
            sh.focus_events.push((f, false, false, None));
        }
        sh.focus_req.push(None);
    }
    TEXTBOX_RELEASED.store(true, Ordering::Release);
}

/// Asks the activity for the keyboard (what winit's `set_ime_allowed` does).
fn soft_input(show: bool) {
    match super::app() {
        Some(app) if show => {
            if !rustudio_engine::touch_input::has_hardware_keyboard() {
                if !super::ime_bridge::set_ime_open(true) {
                    app.show_soft_input(true);
                }
            }
        }
        Some(app) => {
            if !super::ime_bridge::set_ime_open(false) {
                app.hide_soft_input(true);
            }
            // (the navigation bar came up with the keyboard; API 26–29's
            // sticky flags don't always take it down again)
            super::system_bars::keyboard_closed();
        }
        None => log::warn!("soft keyboard: no activity to ask"),
    }
}

/// The focused widget when it is a text field (egui keeps a
/// `TextEditState` for every text field it has drawn).
pub fn focused_text(ctx: &egui::Context) -> Option<egui::Id> {
    ctx.memory(|m| m.focused()).filter(|id| egui::TextEdit::load_state(ctx, *id).is_some())
}

/// True during the frame after the room for the keyboard changed: the
/// focused text field scrolls itself into view then.
pub fn reveal() -> bool {
    CHANGED.load(Ordering::Relaxed)
}

/// Scrolls a text field's caret into view when [`reveal`] says to (the
/// field's `ScrollArea` takes the request; egui's `TextEdit` does the
/// same of its own accord at a keystroke).
pub fn reveal_cursor(ui: &egui::Ui, out: &egui::text_edit::TextEditOutput) {
    if !reveal() {
        return;
    }
    let field = out.response.response.rect;
    let rect = match out.cursor_range {
        Some(range) => {
            let mut r = out.galley.pos_from_cursor(range.primary);
            r.max.y = r.max.y.max(r.min.y + out.galley.rows.first().map_or(16.0, |row| row.rect().height()));
            r.translate(out.galley_pos.to_vec2() - egui::vec2(out.galley.rect.left(), 0.0)).expand2(egui::vec2(0.0, 8.0))
        }
        None => field,
    };
    ui.scroll_to_rect(rect, Some(egui::Align::Center));
}

impl Keyboard {
    /// In `App::raw_input_hook`: reads the keyboard's height when it may
    /// have changed and hands it to egui as the bottom safe-area inset —
    /// unless the keyboard lies over the window (`game_box`: a game's
    /// TextBox has the focus; `textbox` covers it and a plugin GUI's).
    /// With the inset, egui's bottom panels end above the keyboard: the
    /// status bar rose with it and sat over the very box being typed
    /// into, the view slid up by the keyboard's height behind it.
    /// True briefly after a significant keyboard height transition so trailing
    /// pointer events from layout shifts do not drop text focus.
    pub fn is_resizing(&self) -> bool {
        self.last_resize_at.is_some_and(|t| t.elapsed() < RESIZE_GRACE)
    }

    pub fn before_frame(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput, textbox: bool, game_box: bool) {
        CHANGED.store(false, Ordering::Relaxed);
        let now = Instant::now();
        if raw.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(true))) {
            self.unfocused_since = None;
        }
        if raw.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false))) {
            let in_open_grace = self.opened_at.is_some_and(|t| now.duration_since(t) < OPEN_GRACE);
            if !in_open_grace {
                self.unfocused_since.get_or_insert(now);
                ctx.request_repaint_after(UNFOCUS_DEBOUNCE);
            }
        }
        if let Some(since) = self.unfocused_since {
            let in_open_grace = self.opened_at.is_some_and(|t| now.duration_since(t) < OPEN_GRACE);
            if in_open_grace {
                self.unfocused_since = None;
            } else if now.duration_since(since) >= UNFOCUS_DEBOUNCE {
                if self.seen_docked || !self.shown {
                    self.shown = false;
                    self.visible = false;
                    self.seen_docked = false;
                    self.last_want = None;
                    self.suppress_reopen = None;
                    self.unwanted_since = None;
                    self.up_for = None;
                    self.zero_since = None;
                    self.opened_at = None;
                }
                self.unfocused_since = None;
            }
        }
        if let Some(pushed) = super::ime_bridge::ime_visibility() {
            self.push_insets_seen = true;
            self.asked = None;
            if self.last_pushed_ime != Some(pushed) {
                self.last_pushed_ime = Some(pushed);
                let st = KeyboardState {
                    visible: pushed.0 || pushed.1 > 0,
                    height_px: pushed.1.max(0),
                };
                self.record_read(st);
            }
        }
        let want = wanted(ctx, textbox);
        if let Some(w) = want {
            // (a focused egui field comes first in `wanted`: the game's
            // box is typed into only while none is)
            self.over = w == Want::TextBox && game_box;
        }
        let watching = want.is_some()
            || self.visible
            || self.height_px > 0
            || self.last_read.is_some_and(|(s, _)| s.visible || s.height_px > 0);
        if watching {
            match want {
                Some(_) if self.focus_since.is_none() => self.focus_since = Some(now),
                None => self.focus_since = None,
                _ => {}
            }
            if !self.push_insets_seen {
                self.take_answer(now);
                if self.asked.is_none() && self.polled.is_none_or(|t| now.duration_since(t) >= POLL) {
                    self.polled = Some(now);
                    self.asked = Some((now, super::jni::keyboard_height_later()));
                }
            }
            // The keyboard slides in after the focus (and out after it):
            // keep looking while it matters, input or none.
            ctx.request_repaint_after(POLL);
            self.follow(ctx, want, now);
        } else {
            self.polled = None;
            self.asked = None;
            self.last_read = None;
            self.zero_since = None;
            self.up_for = None;
            self.focus_since = None;
        }
        let resizing = self.is_resizing();
        rustudio_engine::touch_input::set_ime_resizing(resizing);
        if resizing {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        // Every frame, down (zero) or up: egui keeps the last inset given.
        // Cutout padding is already rendered by `src/app.rs` (`cutout_pad_*` panels)
        // when `display_cutout_mode == "safe_pad"`, so zero out cutout edges here to
        // avoid double-padding and keep only the keyboard bottom inset.
        let kb_bottom = if self.over { 0.0 } else { self.room(ctx) };
        raw.safe_area_insets = Some(SafeAreaInsets(MarginF32 {
            left: 0.0,
            right: 0.0,
            top: 0.0,
            bottom: kb_bottom,
        }));
    }

    fn record_read(&mut self, state: KeyboardState) {
        self.last_read = Some(match self.last_read {
            Some((prev, n)) if prev == state => (prev, n.saturating_add(1)),
            _ => (state, 1),
        });
    }

    /// The last question's answer, once it has come.
    fn take_answer(&mut self, now: Instant) {
        let Some((when, slot)) = &self.asked else { return };
        let when = *when;
        let answer = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        match answer {
            Some(answer) => {
                self.asked = None;
                let state = match answer {
                    Ok(s) => KeyboardState {
                        visible: s.visible || s.height_px > 0,
                        height_px: s.height_px.max(0),
                    },
                    Err(e) => {
                        log::warn!("keyboard state: {e}");
                        return;
                    }
                };
                self.record_read(state);
            }
            None if now.duration_since(when) >= GIVE_UP => self.asked = None,
            None => {}
        }
    }

    /// Turns the readings into the room made (the module comment).
    fn follow(&mut self, ctx: &egui::Context, want: Option<Want>, now: Instant) {
        let Some((read, runs)) = self.last_read else { return };
        let since_focus = || self.focus_since.map_or(0, |t| now.duration_since(t).as_millis());
        if read.visible {
            self.zero_since = None;
            if want.is_some() {
                self.up_for = want;
            }
            if Self::height_is_docked_px(ctx, read.height_px) {
                self.seen_docked = true;
            }
            if !self.visible {
                log::info!("soft keyboard up: {} px (docked={}), {} ms after the focus", read.height_px, self.seen_docked, since_focus());
                self.visible = true;
                self.set_height(read.height_px);
            } else if read.height_px != self.height_px && runs >= STEADY_READS {
                log::info!("soft keyboard now {} px (was {}, docked={})", read.height_px, self.height_px, self.seen_docked);
                self.set_height(read.height_px);
            }
            return;
        }
        // Read as down.
        if !self.visible && self.height_px == 0 {
            return;
        }
        let Some(want) = want else {
            log::info!("soft keyboard down: nothing to type into");
            self.visible = false;
            self.seen_docked = false;
            self.up_for = None;
            self.zero_since = None;
            self.set_height(0);
            return;
        };
        // Floating keyboards (e.g. Gboard floating mode) never report a docked
        // bottom inset and routinely report `visible=false, height=0` once
        // detached into an overlay window. Never force-release focus for them.
        if !self.seen_docked {
            self.visible = false;
            self.zero_since = None;
            self.set_height(0);
            return;
        }
        if self.opened_at.is_some_and(|t| now.duration_since(t) < OPEN_GRACE) {
            self.zero_since = None;
            return;
        }
        let since = *self.zero_since.get_or_insert(now);
        if now.duration_since(since) < HIDDEN_FOR {
            // The hide and show of a focus move, or the slide out of a
            // keyboard the user is hiding: the room stays meanwhile.
            return;
        }
        log::info!(
            "soft keyboard hidden by the user ({} ms down{}): {}",
            now.duration_since(since).as_millis(),
            if self.up_for == Some(want) { "" } else { ", after the focus moved to another field" },
            match want {
                Want::Field(_) => "the text field's focus released",
                Want::TextBox => "the TextBox's focus released",
            }
        );
        match want {
            Want::Field(id) => ctx.memory_mut(|m| m.surrender_focus(id)),
            Want::TextBox => release_textbox(),
        }
        self.shown = false;
        self.visible = false;
        self.seen_docked = false;
        self.last_want = None;
        self.suppress_reopen = Some(want);
        self.up_for = None;
        self.zero_since = None;
        self.opened_at = None;
        self.set_height(0);
    }

    /// At the end of the frame: keeps egui's IME output from egui-winit
    /// and asks the activity for the keyboard when what wants it changes
    /// (the module comment).
    pub fn end_frame(&mut self, ctx: &egui::Context, textbox: bool, keep_open: bool) {
        ctx.output_mut(|o| o.ime = None);
        let want = wanted(ctx, textbox);
        if ctx.input(|i| i.pointer.any_pressed()) || want != self.suppress_reopen {
            self.suppress_reopen = None;
        }
        if want.is_some() && want == self.suppress_reopen {
            return;
        }
        let now = Instant::now();
        if keep_open && self.shown {
            self.unwanted_since = None;
            return;
        }
        match (want, self.shown) {
            (Some(w), false) => {
                self.shown = true;
                self.seen_docked = false;
                self.opened_at = Some(now);
                self.unfocused_since = None;
                self.last_want = Some(w);
                self.unwanted_since = None;
                log::info!("soft keyboard asked up for {}", match w {
                    Want::Field(_) => "a text field",
                    Want::TextBox => "a TextBox",
                });
                soft_input(true);
            }
            (Some(w), true) => {
                self.unwanted_since = None;
                if self.last_want != Some(w) {
                    self.last_want = Some(w);
                    super::ime_bridge::reset_composing();
                }
            }
            (None, true) => {
                let since = *self.unwanted_since.get_or_insert(now);
                let for_ms = now.duration_since(since);
                if for_ms >= HIDE_AFTER {
                    self.shown = false;
                    self.seen_docked = false;
                    self.opened_at = None;
                    self.last_want = None;
                    self.unwanted_since = None;
                    log::info!("soft keyboard asked down: nothing to type into for {} ms", for_ms.as_millis());
                    soft_input(false);
                } else {
                    ctx.request_repaint_after(HIDE_AFTER - for_ms);
                }
            }
            (None, false) => {}
        }
    }

    fn set_height(&mut self, px: i32) {
        if px != self.height_px {
            let significant = (px - self.height_px).abs() >= 24 || (px > 0) != (self.height_px > 0);
            if significant {
                self.last_resize_at = Some(Instant::now());
            }
            // Down by the keyboard's own Back as well as by `soft_input`:
            // the navigation bar it brought up goes with it.
            if px <= 0 && self.height_px > 0 {
                super::system_bars::keyboard_closed();
                self.over = false;
            }
            self.height_px = px;
            CHANGED.store(true, Ordering::Relaxed);
        }
    }

    fn height_is_docked_px(ctx: &egui::Context, height_px: i32) -> bool {
        if height_px <= 0 {
            return false;
        }
        let ppp = ctx.pixels_per_point().max(0.5);
        let h_pt = height_px as f32 / ppp;
        let screen_h_pt = ctx.viewport_rect().height().max(1.0);
        h_pt >= (screen_h_pt * 0.20).max(120.0)
    }

    /// True only when the IME is docked to the bottom edge (occupying >= 20% of
    /// viewport height and >= 120 logical pt), never for floating keyboards or
    /// nav-bar-only insets.
    pub fn is_docked(&self, ctx: &egui::Context) -> bool {
        Self::height_is_docked_px(ctx, self.height_px)
    }

    /// The keyboard's height in points (0 while no room is made).
    pub fn height(&self, ctx: &egui::Context) -> f32 {
        if self.height_px <= 0 {
            return 0.0;
        }
        self.height_px as f32 / ctx.pixels_per_point().max(0.1)
    }

    /// The keyboard's docked height in points: what the window's bottom gives up
    /// while a docked keyboard is up (0 for floating keyboards or while down).
    pub fn room(&self, ctx: &egui::Context) -> f32 {
        if self.is_docked(ctx) {
            self.height(ctx)
        } else {
            0.0
        }
    }

    /// What the keyboard and the bar cover of the window while the
    /// keyboard lies over it (a game's TextBox: `Editor::keyboard_cover`,
    /// the view slides by it); 0 while room is made for them instead.
    pub fn cover(&self, ctx: &egui::Context) -> f32 {
        if self.over { self.room(ctx) } else { 0.0 }
    }

    /// At the start of `App::ui`: the root `Ui` ends above the keyboard
    /// and the bar, so every panel laid out in it does too (not while the
    /// keyboard lies over the window: `cover`).
    pub fn shrink(&self, ui: &mut egui::Ui) {
        let room = self.room(ui.ctx());
        if room <= 0.0 || self.over {
            return;
        }
        let full = ui.max_rect().height();
        ui.set_max_height((full - room).max(MIN_HEIGHT.min(full)));
    }
}
