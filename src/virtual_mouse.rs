//! Draggable on-screen Virtual Mouse touchpad overlay (`Priority 7`).
//!
//! Injects relative pointer deltas, LMB/RMB/MMB clicks & drags, and 2-finger
//! scroll directly into the unified Android KBM `ImeOp::MouseCapture` pipeline
//! without triggering physical-mouse capture (`set_captured_hardware_mouse`),
//! so normal direct touch outside the pad continues to work seamlessly.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use egui::{Align2, Color32, CornerRadius, Event, FontId, Id, Order, Pos2, Rect, Stroke, StrokeKind, TouchId, TouchPhase, Vec2};
use rustudio_engine::touch_input::Zones;

const PAD_WIDTH: f32 = 224.0;
const PAD_HEIGHT: f32 = 176.0;
const MIN_PAD_SIZE: Vec2 = Vec2::new(168.0, 132.0);
const MAX_PAD_SIZE: Vec2 = Vec2::new(420.0, 340.0);
const RESIZE_HIT_SIZE: f32 = 22.0;
const PAD_MARGIN: f32 = 8.0;
const GRIP_HEIGHT: f32 = 26.0;
const BTN_ROW_HEIGHT: f32 = 36.0;
const INNER_PAD: f32 = 6.0;
const PILL_SIZE: Vec2 = Vec2::new(34.0, 34.0);

const TAP_MAX_DURATION: Duration = Duration::from_millis(260);
const TAP_MAX_TRAVEL_PT: f32 = 10.0;
const DOUBLE_TAP_MAX_GAP: Duration = Duration::from_millis(320);
const DOUBLE_TAP_MAX_DIST_PT: f32 = 26.0;
const TWO_FINGER_TAP_MAX_DURATION: Duration = Duration::from_millis(280);
const TWO_FINGER_TAP_MAX_TRAVEL_PT: f32 = 12.0;
const SCROLL_DEADZONE_PT: f32 = 4.0;
const SCROLL_POINTS_PER_LINE: f32 = 22.0;

// Android MotionEvent constants matching `src/android/ime_bridge.rs`.
const ACTION_MOVE: i32 = 2;
const ACTION_SCROLL: i32 = 8;
const ACTION_BUTTON_PRESS: i32 = 11;
const ACTION_BUTTON_RELEASE: i32 = 12;
const BUTTON_PRIMARY: i32 = 1;
const BUTTON_SECONDARY: i32 = 2;
const BUTTON_TERTIARY: i32 = 4;

fn apply_opacity(c: Color32, opacity: f32) -> Color32 {
    let a = ((c.a() as f32) * opacity).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

fn with_opacity(c: Color32, base_alpha: u8, opacity: f32) -> Color32 {
    let a = ((base_alpha as f32) * (c.a() as f32 / 255.0) * opacity)
        .round()
        .clamp(0.0, 255.0) as u8;
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PadButton {
    Lmb,
    Lock,
    Rmb,
    Mmb,
}

#[derive(Clone, Copy, Debug)]
enum PadTouchRole {
    Grip { grab_offset: Vec2 },
    Resize { start_pos: Pos2, start_size: Vec2 },
    HideBtn,
    Trackpad {
        last: Pos2,
        since: Instant,
        travel: f32,
        multi: bool,
    },
    Button(PadButton),
}

#[derive(Clone, Copy, Debug)]
struct MultiTapState {
    started: Instant,
    max_fingers: usize,
    max_travel: f32,
    scrolled: bool,
}

/// On-screen draggable touchpad that drives the unified virtual cursor.
pub struct VirtualMousePad {
    /// Persisted top-left position of the expanded pad (clamped to safe area).
    pub pos: Option<Pos2>,
    /// Persisted size of the expanded pad (clamped to `[MIN_PAD_SIZE, MAX_PAD_SIZE]` and safe area).
    pub size: Option<Vec2>,
    /// When collapsed, renders as a tiny edge-docked restore pill and hides the cursor.
    pub collapsed: bool,
    /// Latched LMB drag-lock state.
    drag_lock: bool,
    /// Currently held soft button mask (`BUTTON_PRIMARY | BUTTON_SECONDARY | BUTTON_TERTIARY`).
    held_buttons: i32,
    lmb_touches: BTreeSet<TouchId>,
    rmb_touches: BTreeSet<TouchId>,
    mmb_touches: BTreeSet<TouchId>,
    pad_touches: BTreeMap<TouchId, PadTouchRole>,
    /// Active touch currently pressing the collapsed edge-docked "Mouse" pill.
    pill_touch: Option<TouchId>,
    /// Touch-tolerant pointer press memory for the collapsed "Mouse" pill Area.
    pill_pressed: bool,
    /// Frames remaining after `pad_touches` / `pill_touch` empties to keep stripping
    /// delayed synthetic pointer events from `egui-winit` when no non-pad touch is active.
    pad_touch_cooldown: u8,
    /// Last completed single-finger tap `(time, pos)` for double-tap-and-hold drag.
    last_tap: Option<(Instant, Pos2)>,
    /// Active double-tap-and-hold touch keeping `BUTTON_PRIMARY` held while moving.
    tap_drag_touch: Option<TouchId>,
    /// Active multi-finger trackpad gesture state for two-finger tap = RMB.
    multi_tap: Option<MultiTapState>,
    /// Whether `ime_bridge::set_soft_virtual_mouse(true)` is currently active.
    soft_cursor_on: bool,
    /// Cached rects from the last rendered frame (logical points).
    pad_rect: Option<Rect>,
    grip_rect: Rect,
    hide_rect: Rect,
    resize_rect: Rect,
    trackpad_rect: Rect,
    lmb_rect: Rect,
    lock_rect: Rect,
    rmb_rect: Rect,
    mmb_rect: Rect,
    pill_rect: Option<Rect>,
}

impl Default for VirtualMousePad {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualMousePad {
    pub fn new() -> Self {
        Self {
            pos: None,
            size: None,
            collapsed: false,
            drag_lock: false,
            held_buttons: 0,
            lmb_touches: BTreeSet::new(),
            rmb_touches: BTreeSet::new(),
            mmb_touches: BTreeSet::new(),
            pad_touches: BTreeMap::new(),
            pill_touch: None,
            pill_pressed: false,
            pad_touch_cooldown: 0,
            last_tap: None,
            tap_drag_touch: None,
            multi_tap: None,
            soft_cursor_on: false,
            pad_rect: None,
            grip_rect: Rect::NOTHING,
            hide_rect: Rect::NOTHING,
            resize_rect: Rect::NOTHING,
            trackpad_rect: Rect::NOTHING,
            lmb_rect: Rect::NOTHING,
            lock_rect: Rect::NOTHING,
            rmb_rect: Rect::NOTHING,
            mmb_rect: Rect::NOTHING,
            pill_rect: None,
        }
    }

    /// Returns true if the virtual mouse feature should currently be visible
    /// (enabled in settings and not auto-hidden by soft keyboard or physical mouse).
    pub fn has_active_touch(&self) -> bool {
        !self.pad_touches.is_empty() || self.pill_touch.is_some()
    }

    pub fn is_visible(&self, kb_open: bool) -> bool {
        if !rustudio_core::rustudio_settings::virtual_mouse_enabled() {
            return false;
        }
        if kb_open {
            return false;
        }
        if rustudio_core::rustudio_settings::virtual_mouse_auto_hide() && is_physical_mouse_active() {
            return false;
        }
        true
    }

    /// Last rendered rect of the expanded virtual mouse touchpad, if visible.
    pub fn pad_rect(&self) -> Option<Rect> {
        self.pad_rect
    }

    /// Last rendered rect of the collapsed edge-docked "Mouse" restore pill, if visible.
    pub fn pill_rect(&self) -> Option<Rect> {
        self.pill_rect
    }

    /// Active on-screen rect of the virtual mouse overlay (expanded pad or collapsed pill).
    pub fn active_rect(&self) -> Option<Rect> {
        self.pad_rect.or(self.pill_rect)
    }

    fn effective_buttons(&self) -> i32 {
        let mut mask = 0;
        if self.drag_lock || !self.lmb_touches.is_empty() || self.tap_drag_touch.is_some() {
            mask |= BUTTON_PRIMARY;
        }
        if !self.rmb_touches.is_empty() {
            mask |= BUTTON_SECONDARY;
        }
        if !self.mmb_touches.is_empty() {
            mask |= BUTTON_TERTIARY;
        }
        mask
    }

    fn sync_buttons(&mut self) {
        let next = self.effective_buttons();
        if next == self.held_buttons {
            return;
        }
        let prev = self.held_buttons;
        self.held_buttons = next;
        for bit in [BUTTON_PRIMARY, BUTTON_SECONDARY, BUTTON_TERTIARY] {
            let was = (prev & bit) != 0;
            let now = (next & bit) != 0;
            if was != now {
                let action = if now { ACTION_BUTTON_PRESS } else { ACTION_BUTTON_RELEASE };
                emit_soft_mouse(action, 0.0, 0.0, next, bit, 0.0, 0.0);
            }
        }
    }

    fn release_all(&mut self) {
        self.pad_touches.clear();
        self.pill_touch = None;
        self.pill_pressed = false;
        self.pad_touch_cooldown = 0;
        self.lmb_touches.clear();
        self.rmb_touches.clear();
        self.mmb_touches.clear();
        self.tap_drag_touch = None;
        self.last_tap = None;
        self.multi_tap = None;
        self.drag_lock = false;
        self.sync_buttons();
    }

    fn sync_soft_cursor(&mut self, active: bool) -> bool {
        if self.soft_cursor_on != active {
            self.soft_cursor_on = active;
            set_soft_virtual_mouse(active);
            true
        } else {
            false
        }
    }

    fn classify_touch(&self, pos: Pos2, pad_rect: Rect) -> PadTouchRole {
        if self.hide_rect.expand(4.0).contains(pos) {
            PadTouchRole::HideBtn
        } else if self.resize_rect.contains(pos) {
            PadTouchRole::Resize {
                start_pos: pos,
                start_size: pad_rect.size(),
            }
        } else if self.grip_rect.contains(pos) {
            PadTouchRole::Grip { grab_offset: pos - pad_rect.min }
        } else if self.lmb_rect.contains(pos) {
            PadTouchRole::Button(PadButton::Lmb)
        } else if self.lock_rect.contains(pos) {
            PadTouchRole::Button(PadButton::Lock)
        } else if self.rmb_rect.contains(pos) {
            PadTouchRole::Button(PadButton::Rmb)
        } else if self.mmb_rect.contains(pos) {
            PadTouchRole::Button(PadButton::Mmb)
        } else {
            PadTouchRole::Trackpad {
                last: pos,
                since: Instant::now(),
                travel: 0.0,
                multi: false,
            }
        }
    }

    fn active_trackpad_count(&self) -> usize {
        self.pad_touches
            .values()
            .filter(|r| matches!(r, PadTouchRole::Trackpad { .. }))
            .count()
    }

    /// Intercepts `Event::Touch` sequences starting inside `zones.virtual_mouse_pad`
    /// BEFORE `Touch::filter()` runs, stripping those touches and paired synthetic
    /// pointer events so the 3D viewport and touch filter never see them, and
    /// emitting `ImeOp::MouseCapture` ops drained on the same frame.
    pub fn process_touches(
        &mut self,
        ctx: &egui::Context,
        raw: &mut egui::RawInput,
        zones: &Zones,
        kb_open: bool,
    ) {
        if !self.is_visible(kb_open) {
            if !self.pad_touches.is_empty()
                || self.pill_touch.is_some()
                || self.held_buttons != 0
                || self.drag_lock
                || self.tap_drag_touch.is_some()
            {
                self.release_all();
            }
            self.sync_soft_cursor(false);
            return;
        }
        if self.collapsed {
            if !self.pad_touches.is_empty()
                || self.held_buttons != 0
                || self.drag_lock
                || self.tap_drag_touch.is_some()
            {
                let cooldown = self.pad_touch_cooldown;
                self.release_all();
                self.pad_touch_cooldown = cooldown;
            }
            let pill_rect = zones.virtual_mouse_pill.or(self.pill_rect);
            let mut had_pill_touch = false;
            let mut had_other_touch = false;
            let mut expand_requested = false;
            let mut focus_lost = false;

            let mut kept: Vec<Event> = Vec::with_capacity(raw.events.len());
            for ev in raw.events.drain(..) {
                match ev {
                    Event::WindowFocused(false) => {
                        focus_lost = true;
                        kept.push(ev);
                    }
                    Event::Touch { id, phase, pos, .. } => {
                        let belongs = match phase {
                            TouchPhase::Start => pill_rect.is_some_and(|r| r.expand(4.0).contains(pos)),
                            _ => self.pill_touch == Some(id),
                        };
                        if belongs {
                            had_pill_touch = true;
                            match phase {
                                TouchPhase::Start => {
                                    self.pill_touch = Some(id);
                                }
                                TouchPhase::Move => {}
                                TouchPhase::End => {
                                    self.pill_touch = None;
                                    if pill_rect.is_some_and(|r| r.expand(12.0).contains(pos)) {
                                        expand_requested = true;
                                    }
                                }
                                TouchPhase::Cancel => {
                                    self.pill_touch = None;
                                }
                            }
                        } else {
                            had_other_touch = true;
                            kept.push(ev);
                        }
                    }
                    other => kept.push(other),
                }
            }

            let active_pill_touch = had_pill_touch || self.pill_touch.is_some();
            let strip_synthetic = if had_other_touch {
                self.pad_touch_cooldown = 0;
                false
            } else if active_pill_touch {
                self.pad_touch_cooldown = 2;
                true
            } else if self.pad_touch_cooldown > 0 {
                self.pad_touch_cooldown -= 1;
                true
            } else {
                false
            };
            if strip_synthetic {
                kept.retain(|e| {
                    !matches!(
                        e,
                        Event::PointerMoved(_) | Event::PointerButton { .. } | Event::PointerGone
                    )
                });
            }
            raw.events = kept;

            if focus_lost {
                self.pill_touch = None;
                self.pill_pressed = false;
                self.sync_soft_cursor(false);
                return;
            }
            if expand_requested {
                self.collapsed = false;
                self.pill_pressed = false;
                self.sync_soft_cursor(true);
                ctx.request_repaint();
            } else {
                self.sync_soft_cursor(false);
            }
            return;
        }
        self.pill_touch = None;
        self.pill_pressed = false;
        self.sync_soft_cursor(true);
        let Some(pad_rect) = zones.virtual_mouse_pad.or(self.pad_rect) else {
            return;
        };

        let mut had_pad_touch = false;
        let mut had_other_touch = false;
        let mut intercepted: Vec<(TouchId, TouchPhase, Pos2)> = Vec::new();
        let mut focus_lost = false;

        // Pass 1: identify which touches belong to the pad vs outside.
        let mut kept: Vec<Event> = Vec::with_capacity(raw.events.len());
        for ev in raw.events.drain(..) {
            match ev {
                Event::WindowFocused(false) => {
                    focus_lost = true;
                    kept.push(ev);
                }
                Event::Touch { id, phase, pos, .. } => {
                    let belongs = match phase {
                        TouchPhase::Start => pad_rect.contains(pos),
                        _ => self.pad_touches.contains_key(&id),
                    };
                    if belongs {
                        had_pad_touch = true;
                        intercepted.push((id, phase, pos));
                        if phase == TouchPhase::Start {
                            if self.pad_touches.remove(&id).is_some() {
                                self.lmb_touches.remove(&id);
                                self.rmb_touches.remove(&id);
                                self.mmb_touches.remove(&id);
                                if self.tap_drag_touch == Some(id) {
                                    self.tap_drag_touch = None;
                                }
                                self.sync_buttons();
                            }
                            let role = self.classify_touch(pos, pad_rect);
                            self.pad_touches.insert(id, role);
                        }
                    } else {
                        had_other_touch = true;
                        kept.push(ev);
                    }
                }
                other => kept.push(other),
            }
        }

        // Strip egui-winit's synthetic pointer events paired with pad touches when
        // no non-pad touch is present in this batch, including a 2-frame cooldown
        // after `pad_touches` empties to catch delayed synthetic finger-up events.
        let active_pad_touch = had_pad_touch || !self.pad_touches.is_empty();
        let strip_synthetic = if had_other_touch {
            self.pad_touch_cooldown = 0;
            false
        } else if active_pad_touch {
            self.pad_touch_cooldown = 2;
            true
        } else if self.pad_touch_cooldown > 0 {
            self.pad_touch_cooldown -= 1;
            true
        } else {
            false
        };
        if strip_synthetic {
            kept.retain(|e| {
                !matches!(
                    e,
                    Event::PointerMoved(_) | Event::PointerButton { .. } | Event::PointerGone
                )
            });
        } else if active_pad_touch {
            if let Some(pad) = self.pad_rect {
                // Even when another finger is touching outside the pad, strip synthetic
                // pointer events whose coordinates fall inside the virtual touchpad so
                // RMB/LMB pad taps never leak as press_origin on the overlay.
                kept.retain(|e| match e {
                    Event::PointerMoved(p) => !pad.contains(*p),
                    Event::PointerButton { pos, .. } => !pad.contains(*pos),
                    _ => true,
                });
            }
        }
        raw.events = kept;

        if focus_lost {
            self.release_all();
            return;
        }
        if intercepted.is_empty() {
            return;
        }

        self.sync_soft_cursor(true);
        let ppp = ctx.pixels_per_point().max(0.5);
        let sens = rustudio_core::rustudio_settings::virtual_mouse_sensitivity();
        let tap_click_on = rustudio_core::rustudio_settings::virtual_mouse_tap_click();
        let double_tap_drag_on = rustudio_core::rustudio_settings::virtual_mouse_double_tap_drag();
        let two_finger_rmb_on = rustudio_core::rustudio_settings::virtual_mouse_two_finger_rmb();
        let natural_scroll = rustudio_core::rustudio_settings::virtual_mouse_natural_scroll();
        let scroll_speed = rustudio_core::rustudio_settings::virtual_mouse_scroll_speed();

        let mut move_dx = 0.0f32;
        let mut move_dy = 0.0f32;
        let mut scroll_dx = 0.0f32;
        let mut scroll_dy = 0.0f32;
        let mut tap_click = false;
        let mut two_finger_rmb = false;
        let mut collapse_requested = false;

        for (id, phase, pos) in intercepted {
            match phase {
                TouchPhase::Start => {
                    if let Some(role) = self.pad_touches.get(&id).copied() {
                        match role {
                            PadTouchRole::Button(PadButton::Lmb) => {
                                self.lmb_touches.insert(id);
                                self.sync_buttons();
                            }
                            PadTouchRole::Button(PadButton::Rmb) => {
                                self.rmb_touches.insert(id);
                                self.sync_buttons();
                            }
                            PadTouchRole::Button(PadButton::Mmb) => {
                                self.mmb_touches.insert(id);
                                self.sync_buttons();
                            }
                            PadTouchRole::Button(PadButton::Lock) => {
                                self.drag_lock = !self.drag_lock;
                                self.sync_buttons();
                            }
                            PadTouchRole::Trackpad { .. } => {
                                let tp_count = self.active_trackpad_count();
                                if tp_count >= 2 {
                                    if self.tap_drag_touch.take().is_some() {
                                        self.sync_buttons();
                                    }
                                    self.last_tap = None;
                                    for r in self.pad_touches.values_mut() {
                                        if let PadTouchRole::Trackpad { multi, .. } = r {
                                            *multi = true;
                                        }
                                    }
                                    match &mut self.multi_tap {
                                        Some(mt) => mt.max_fingers = mt.max_fingers.max(tp_count),
                                        None => {
                                            self.multi_tap = Some(MultiTapState {
                                                started: Instant::now(),
                                                max_fingers: tp_count,
                                                max_travel: 0.0,
                                                scrolled: false,
                                            });
                                        }
                                    }
                                } else if double_tap_drag_on {
                                    if let Some((tap_time, tap_pos)) = self.last_tap {
                                        if tap_time.elapsed() <= DOUBLE_TAP_MAX_GAP
                                            && (pos - tap_pos).length() <= DOUBLE_TAP_MAX_DIST_PT
                                        {
                                            self.tap_drag_touch = Some(id);
                                            self.last_tap = None;
                                            self.sync_buttons();
                                        }
                                    }
                                }
                            }
                            PadTouchRole::Grip { .. }
                            | PadTouchRole::Resize { .. }
                            | PadTouchRole::HideBtn => {}
                        }
                    }
                }
                TouchPhase::Move => {
                    let tp_count = self.active_trackpad_count();
                    let mut updated_multi_travel: Option<f32> = None;
                    let mut allow_scroll = false;
                    if let Some(role) = self.pad_touches.get_mut(&id) {
                        match role {
                            PadTouchRole::Grip { grab_offset } => {
                                self.pos = Some(pos - *grab_offset);
                            }
                            PadTouchRole::Resize { start_pos, start_size } => {
                                let next = *start_size + (pos - *start_pos);
                                self.size = Some(Vec2::new(
                                    next.x.clamp(MIN_PAD_SIZE.x, MAX_PAD_SIZE.x),
                                    next.y.clamp(MIN_PAD_SIZE.y, MAX_PAD_SIZE.y),
                                ));
                            }
                            PadTouchRole::Trackpad { last, travel, multi, .. } => {
                                let delta = pos - *last;
                                *last = pos;
                                *travel += delta.length();
                                if tp_count >= 2 {
                                    *multi = true;
                                    updated_multi_travel = Some(*travel);
                                    let already_scrolled = self.multi_tap.is_some_and(|mt| mt.scrolled);
                                    if already_scrolled || *travel > SCROLL_DEADZONE_PT {
                                        allow_scroll = true;
                                        let scale = 1.0 / (tp_count as f32);
                                        scroll_dx += delta.x * scale;
                                        scroll_dy += delta.y * scale;
                                    }
                                } else if !*multi {
                                    move_dx += delta.x;
                                    move_dy += delta.y;
                                }
                            }
                            PadTouchRole::HideBtn | PadTouchRole::Button(_) => {}
                        }
                    }
                    if let Some(t) = updated_multi_travel {
                        if let Some(mt) = self.multi_tap.as_mut() {
                            mt.max_travel = mt.max_travel.max(t);
                            if allow_scroll {
                                mt.scrolled = true;
                            }
                        }
                    }
                }
                TouchPhase::End | TouchPhase::Cancel => {
                    if let Some(role) = self.pad_touches.remove(&id) {
                        match role {
                            PadTouchRole::HideBtn => {
                                if phase == TouchPhase::End && self.hide_rect.expand(8.0).contains(pos) {
                                    collapse_requested = true;
                                }
                            }
                            PadTouchRole::Button(PadButton::Lmb) => {
                                self.lmb_touches.remove(&id);
                                self.sync_buttons();
                            }
                            PadTouchRole::Button(PadButton::Rmb) => {
                                self.rmb_touches.remove(&id);
                                self.sync_buttons();
                            }
                            PadTouchRole::Button(PadButton::Mmb) => {
                                self.mmb_touches.remove(&id);
                                self.sync_buttons();
                            }
                            PadTouchRole::Trackpad { since, travel, multi, .. } => {
                                if self.tap_drag_touch == Some(id) {
                                    self.tap_drag_touch = None;
                                    self.sync_buttons();
                                } else if !multi
                                    && phase == TouchPhase::End
                                    && travel <= TAP_MAX_TRAVEL_PT
                                    && since.elapsed() <= TAP_MAX_DURATION
                                {
                                    self.last_tap = Some((Instant::now(), pos));
                                    if tap_click_on {
                                        tap_click = true;
                                    }
                                }
                                if self.active_trackpad_count() == 0 {
                                    if let Some(mt) = self.multi_tap.take() {
                                        if phase == TouchPhase::End
                                            && two_finger_rmb_on
                                            && mt.max_fingers == 2
                                            && !mt.scrolled
                                            && mt.max_travel <= TWO_FINGER_TAP_MAX_TRAVEL_PT
                                            && mt.started.elapsed() <= TWO_FINGER_TAP_MAX_DURATION
                                        {
                                            two_finger_rmb = true;
                                        }
                                    }
                                }
                            }
                            PadTouchRole::Grip { .. }
                            | PadTouchRole::Resize { .. }
                            | PadTouchRole::Button(PadButton::Lock) => {}
                        }
                    }
                }
            }
        }

        if collapse_requested {
            self.collapsed = true;
            self.release_all();
            // Keep stripping delayed synthetic finger-up events from the hide tap.
            self.pad_touch_cooldown = 2;
            self.sync_soft_cursor(false);
            ctx.request_repaint();
            return;
        }

        let btns = self.held_buttons;
        if move_dx != 0.0 || move_dy != 0.0 {
            emit_soft_mouse(
                ACTION_MOVE,
                move_dx * sens * ppp,
                move_dy * sens * ppp,
                btns,
                0,
                0.0,
                0.0,
            );
        }
        if scroll_dx != 0.0 || scroll_dy != 0.0 {
            let sign = if natural_scroll { -1.0 } else { 1.0 };
            let factor = scroll_speed * sign / SCROLL_POINTS_PER_LINE;
            emit_soft_mouse(
                ACTION_SCROLL,
                0.0,
                0.0,
                btns,
                0,
                scroll_dx * factor,
                scroll_dy * factor,
            );
        }
        if tap_click && (btns & BUTTON_PRIMARY) == 0 {
            emit_soft_mouse(ACTION_BUTTON_PRESS, 0.0, 0.0, btns | BUTTON_PRIMARY, BUTTON_PRIMARY, 0.0, 0.0);
            emit_soft_mouse(ACTION_BUTTON_RELEASE, 0.0, 0.0, btns, BUTTON_PRIMARY, 0.0, 0.0);
        }
        if two_finger_rmb && (btns & BUTTON_SECONDARY) == 0 {
            emit_soft_mouse(ACTION_BUTTON_PRESS, 0.0, 0.0, btns | BUTTON_SECONDARY, BUTTON_SECONDARY, 0.0, 0.0);
            emit_soft_mouse(ACTION_BUTTON_RELEASE, 0.0, 0.0, btns, BUTTON_SECONDARY, 0.0, 0.0);
        }
        ctx.request_repaint();
    }

    /// Renders the draggable touchpad (or collapsed edge-docked restore pill) on
    /// `egui::Order::Foreground` (below the `Order::Tooltip` virtual cursor) and
    /// publishes hit rects to `zones`.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        safe_rect: Rect,
        kb_open: bool,
        zones: &mut Zones,
    ) {
        if rustudio_core::rustudio_settings::take_virtual_mouse_reset() {
            self.pos = None;
            self.size = None;
            self.collapsed = false;
        }

        if !safe_rect.is_positive() || !self.is_visible(kb_open) {
            if !self.pad_touches.is_empty() || self.held_buttons != 0 || self.drag_lock || self.tap_drag_touch.is_some() {
                self.release_all();
            }
            self.sync_soft_cursor(false);
            self.pad_rect = None;
            self.pill_rect = None;
            zones.virtual_mouse_pad = None;
            zones.virtual_mouse_pill = None;
            return;
        }

        // Inset inside Android display cutouts / notches so neither the pad nor
        // the edge-docked "Mouse" restore pill sits inside a cutout or back-swipe edge.
        let [raw_l, raw_t, raw_r, raw_b] = rustudio_engine::runtime::domains::gui_input::device_safe_insets();
        let win = ctx.viewport_rect();
        let inset_l = (win.min.x + raw_l - safe_rect.min.x).max(0.0);
        let inset_t = (win.min.y + raw_t - safe_rect.min.y).max(0.0);
        let inset_r = (safe_rect.max.x - (win.max.x - raw_r)).max(0.0);
        let inset_b = (safe_rect.max.y - (win.max.y - raw_b)).max(0.0);
        let inset_rect = Rect::from_min_max(
            Pos2::new(safe_rect.min.x + inset_l, safe_rect.min.y + inset_t),
            Pos2::new(
                (safe_rect.max.x - inset_r).max(safe_rect.min.x + inset_l + 1.0),
                (safe_rect.max.y - inset_b).max(safe_rect.min.y + inset_t + 1.0),
            ),
        );

        let opacity = rustudio_core::rustudio_settings::virtual_mouse_opacity();
        let avail_w = (inset_rect.width() - PAD_MARGIN * 2.0).max(120.0);
        let avail_h = (inset_rect.height() - PAD_MARGIN * 2.0).max(100.0);
        let max_w = avail_w.min(MAX_PAD_SIZE.x);
        let max_h = avail_h.min(MAX_PAD_SIZE.y);
        let min_w = MIN_PAD_SIZE.x.min(max_w);
        let min_h = MIN_PAD_SIZE.y.min(max_h);
        let desired = self.size.unwrap_or(Vec2::new(PAD_WIDTH, PAD_HEIGHT));
        let pad_size = Vec2::new(desired.x.clamp(min_w, max_w), desired.y.clamp(min_h, max_h));
        if self.size.is_some() {
            self.size = Some(pad_size);
        }

        let default_pos = Pos2::new(
            inset_rect.max.x - pad_size.x - PAD_MARGIN,
            inset_rect.max.y - pad_size.y - PAD_MARGIN,
        );
        let raw_pos = self.pos.unwrap_or(default_pos);
        let min_x = inset_rect.min.x + PAD_MARGIN;
        let max_x = (inset_rect.max.x - pad_size.x - PAD_MARGIN).max(min_x);
        let min_y = inset_rect.min.y + PAD_MARGIN;
        let max_y = (inset_rect.max.y - pad_size.y - PAD_MARGIN).max(min_y);
        let clamped_pos = Pos2::new(
            raw_pos.x.clamp(min_x, max_x),
            raw_pos.y.clamp(min_y, max_y),
        );
        self.pos = Some(clamped_pos);

        if self.collapsed {
            self.sync_soft_cursor(false);
            self.pad_rect = None;
            zones.virtual_mouse_pad = None;

            let center_x = clamped_pos.x + pad_size.x * 0.5;
            let dock_right = center_x >= inset_rect.center().x;
            let edge_margin = 8.0;
            let pill_x = if dock_right {
                (inset_rect.max.x - PILL_SIZE.x - edge_margin).max(inset_rect.min.x + edge_margin)
            } else {
                inset_rect.min.x + edge_margin
            };
            // Keep below the top-right Exit Plugin Mode pill band when docked right.
            let pill_min_y = if dock_right {
                (inset_rect.min.y + 44.0).min((inset_rect.max.y - PILL_SIZE.y - PAD_MARGIN).max(inset_rect.min.y + PAD_MARGIN))
            } else {
                inset_rect.min.y + PAD_MARGIN
            };
            let pill_max_y = (inset_rect.max.y - PILL_SIZE.y - PAD_MARGIN).max(pill_min_y);
            let pill_y = clamped_pos.y.clamp(pill_min_y, pill_max_y);
            let pill_rect = Rect::from_min_size(Pos2::new(pill_x, pill_y), PILL_SIZE);
            self.pill_rect = Some(pill_rect);
            zones.virtual_mouse_pill = Some(pill_rect);
            if !zones.ui.contains(&pill_rect) {
                zones.ui.push(pill_rect);
            }

            egui::Area::new(Id::new("virtual_mouse_restore_pill"))
                .order(Order::Foreground)
                .fixed_pos(pill_rect.min)
                .interactable(true)
                .show(ctx, |ui| {
                    let pal = crate::studio_ui::theme::current();
                    let (rect, resp) = ui.allocate_exact_size(PILL_SIZE, egui::Sense::click());
                    let down_on = resp.is_pointer_button_down_on() || self.pill_touch.is_some();
                    let bg = if down_on {
                        with_opacity(pal.selection, 242, opacity)
                    } else if resp.hovered() {
                        with_opacity(pal.pill_hover, 238, opacity)
                    } else {
                        with_opacity(pal.pill_bg, 232, opacity)
                    };
                    let stroke_col = if down_on { pal.accent } else { pal.border_strong };
                    let text_col = if down_on { pal.selection_text } else { pal.text };
                    ui.painter().rect(
                        rect,
                        CornerRadius::same(14),
                        bg,
                        Stroke::new(1.0, apply_opacity(stroke_col, opacity)),
                        StrokeKind::Inside,
                    );
                    let icon_r = Rect::from_center_size(rect.center(), Vec2::splat(18.0));
                    rustudio_engine::ti::paint(
                        ui.painter(),
                        icon_r,
                        "mouse",
                        apply_opacity(text_col, opacity),
                    );
                    let (released, at) = ui.input(|i| (i.pointer.any_released(), i.pointer.interact_pos()));
                    let let_go = released && self.pill_pressed && at.is_some_and(|pt| rect.expand(8.0).contains(pt));
                    self.pill_pressed = resp.is_pointer_button_down_on()
                        || (self.pill_pressed && !released && ui.input(|i| i.pointer.any_down()));
                    if resp.clicked() || let_go {
                        self.collapsed = false;
                        self.pill_pressed = false;
                        self.sync_soft_cursor(true);
                        ctx.request_repaint();
                    }
                });
            return;
        }

        if self.sync_soft_cursor(true) {
            ctx.request_repaint();
        }
        self.pill_rect = None;
        zones.virtual_mouse_pill = None;

        let pad_rect = Rect::from_min_size(clamped_pos, pad_size);
        let grip_rect = Rect::from_min_max(
            pad_rect.min,
            Pos2::new(pad_rect.max.x, pad_rect.min.y + GRIP_HEIGHT),
        );
        let hide_rect = Rect::from_min_size(
            Pos2::new(grip_rect.max.x - 30.0, grip_rect.min.y + 3.0),
            Vec2::new(26.0, GRIP_HEIGHT - 6.0),
        );
        let resize_rect = Rect::from_min_max(
            Pos2::new(pad_rect.max.x - RESIZE_HIT_SIZE, pad_rect.max.y - RESIZE_HIT_SIZE),
            pad_rect.max,
        );
        let btn_row_rect = Rect::from_min_max(
            Pos2::new(pad_rect.min.x + INNER_PAD, pad_rect.max.y - INNER_PAD - BTN_ROW_HEIGHT),
            Pos2::new(pad_rect.max.x - INNER_PAD - 14.0, pad_rect.max.y - INNER_PAD),
        );
        let trackpad_rect = Rect::from_min_max(
            Pos2::new(pad_rect.min.x + INNER_PAD, grip_rect.max.y + INNER_PAD * 0.5),
            Pos2::new(pad_rect.max.x - INNER_PAD, btn_row_rect.min.y - INNER_PAD),
        );

        let gap = 4.0;
        let avail_btn_w = (btn_row_rect.width() - gap * 3.0).max(80.0);
        let lmb_w = avail_btn_w * 0.32;
        let lock_w = avail_btn_w * 0.18;
        let rmb_w = avail_btn_w * 0.28;
        let mmb_w = (avail_btn_w - lmb_w - lock_w - rmb_w).max(20.0);

        let mut bx = btn_row_rect.min.x;
        let lmb_rect = Rect::from_min_size(Pos2::new(bx, btn_row_rect.min.y), Vec2::new(lmb_w, BTN_ROW_HEIGHT));
        bx += lmb_w + gap;
        let lock_rect = Rect::from_min_size(Pos2::new(bx, btn_row_rect.min.y), Vec2::new(lock_w, BTN_ROW_HEIGHT));
        bx += lock_w + gap;
        let rmb_rect = Rect::from_min_size(Pos2::new(bx, btn_row_rect.min.y), Vec2::new(rmb_w, BTN_ROW_HEIGHT));
        bx += rmb_w + gap;
        let mmb_rect = Rect::from_min_size(Pos2::new(bx, btn_row_rect.min.y), Vec2::new(mmb_w, BTN_ROW_HEIGHT));

        self.pad_rect = Some(pad_rect);
        self.grip_rect = grip_rect;
        self.hide_rect = hide_rect;
        self.resize_rect = resize_rect;
        self.trackpad_rect = trackpad_rect;
        self.lmb_rect = lmb_rect;
        self.lock_rect = lock_rect;
        self.rmb_rect = rmb_rect;
        self.mmb_rect = mmb_rect;
        zones.virtual_mouse_pad = Some(pad_rect);
        if !zones.ui.contains(&pad_rect) {
            zones.ui.push(pad_rect);
        }

        // Render as an interactable foreground Area on Order::Foreground so
        // ctx.layer_id_at() registers it above CoreGui (Background) and plugin
        // dock widgets (Middle), while staying below the Order::Tooltip cursor.
        let tap_dragging = self.tap_drag_touch.is_some();
        let active_tp: Vec<Pos2> = self
            .pad_touches
            .values()
            .filter_map(|r| match r {
                PadTouchRole::Trackpad { last, .. } => Some(*last),
                _ => None,
            })
            .collect();
        let lmb_active = (self.held_buttons & BUTTON_PRIMARY) != 0;
        let rmb_active = (self.held_buttons & BUTTON_SECONDARY) != 0;
        let mmb_active = (self.held_buttons & BUTTON_TERTIARY) != 0;
        let drag_lock = self.drag_lock;
        let resizing = self
            .pad_touches
            .values()
            .any(|r| matches!(r, PadTouchRole::Resize { .. }));

        egui::Area::new(Id::new("virtual_mouse_pad"))
            .order(Order::Foreground)
            .fixed_pos(pad_rect.min)
            .interactable(true)
            .show(ctx, |ui| {
                let pal = crate::studio_ui::theme::current();
                let _ = ui.allocate_exact_size(pad_size, egui::Sense::click_and_drag());
                let painter = ui.painter();
        painter.rect(
            pad_rect,
            CornerRadius::same(10),
            with_opacity(pal.panel, 236, opacity),
            Stroke::new(1.0, apply_opacity(pal.border_strong, opacity)),
            StrokeKind::Inside,
        );

        // Grip header strip
        painter.rect(
            grip_rect,
            CornerRadius { nw: 10, ne: 10, sw: 0, se: 0 },
            with_opacity(pal.chrome, 242, opacity),
            Stroke::NONE,
            StrokeKind::Inside,
        );
        // Grip dots
        let dot_color = apply_opacity(pal.text_dim, opacity);
        for row in 0..2 {
            for col in 0..3 {
                let c = Pos2::new(
                    grip_rect.min.x + 10.0 + (col as f32) * 4.5,
                    grip_rect.center().y - 2.5 + (row as f32) * 5.0,
                );
                painter.circle_filled(c, 1.2, dot_color);
            }
        }
        painter.text(
            Pos2::new(grip_rect.min.x + 28.0, grip_rect.center().y),
            Align2::LEFT_CENTER,
            "Virtual Mouse",
            FontId::proportional(11.0),
            apply_opacity(pal.text, opacity),
        );

        // Hide button ("—")
        painter.rect(
            hide_rect,
            CornerRadius::same(5),
            with_opacity(pal.pill_bg, 232, opacity),
            Stroke::new(1.0, apply_opacity(pal.border, opacity)),
            StrokeKind::Inside,
        );
        rustudio_engine::ti::paint(
            painter,
            Rect::from_center_size(hide_rect.center(), Vec2::splat(14.0)),
            "minus",
            apply_opacity(pal.text, opacity),
        );

        // Recessed trackpad surface (with active accent border highlight during double-tap drag)
        let tp_border = if tap_dragging {
            Stroke::new(1.8, apply_opacity(pal.accent, opacity))
        } else {
            Stroke::new(1.0, apply_opacity(pal.border, opacity))
        };
        painter.rect(
            trackpad_rect,
            CornerRadius::same(7),
            with_opacity(pal.input_bg, 232, opacity),
            tp_border,
            StrokeKind::Inside,
        );
        if active_tp.is_empty() {
            painter.text(
                trackpad_rect.center(),
                Align2::CENTER_CENTER,
                "Slide • Tap • 2-Finger Scroll",
                FontId::proportional(10.0),
                apply_opacity(pal.text_muted, opacity),
            );
        } else {
            for tp in active_tp {
                if !trackpad_rect.contains(tp) {
                    continue;
                }
                let p = trackpad_rect.shrink(9.0).clamp(tp);
                painter.circle_filled(p, 9.0, with_opacity(pal.accent, 70, opacity));
                painter.circle_stroke(p, 9.0, Stroke::new(1.2, apply_opacity(pal.accent_hover, opacity)));
            }
        }

        // Bottom padded button row: LMB, Lock, RMB, MMB
        let paint_btn = |rect: Rect, label: &str, active: bool| {
            let fill = if active {
                apply_opacity(pal.accent, opacity)
            } else {
                with_opacity(pal.pill_bg, 236, opacity)
            };
            let border = if active {
                apply_opacity(pal.accent_hover, opacity)
            } else {
                apply_opacity(pal.border, opacity)
            };
            let text_col = if active {
                apply_opacity(pal.text_on_accent, opacity)
            } else {
                apply_opacity(pal.text, opacity)
            };
            painter.rect(rect, CornerRadius::same(6), fill, Stroke::new(1.0, border), StrokeKind::Inside);
            painter.text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(11.0), text_col);
        };

        paint_btn(lmb_rect, "LMB", lmb_active);
        {
            let fill = if drag_lock {
                apply_opacity(pal.accent, opacity)
            } else {
                with_opacity(pal.pill_bg, 236, opacity)
            };
            let border = if drag_lock {
                apply_opacity(pal.accent_hover, opacity)
            } else {
                apply_opacity(pal.border, opacity)
            };
            let icon_col = if drag_lock {
                apply_opacity(pal.text_on_accent, opacity)
            } else {
                apply_opacity(pal.text, opacity)
            };
            painter.rect(lock_rect, CornerRadius::same(6), fill, Stroke::new(1.0, border), StrokeKind::Inside);
            rustudio_engine::ti::paint(
                painter,
                Rect::from_center_size(lock_rect.center(), Vec2::splat(15.0)),
                if drag_lock { "lock" } else { "lock-open" },
                icon_col,
            );
        }
        paint_btn(rmb_rect, "RMB", rmb_active);
        paint_btn(mmb_rect, "MMB", mmb_active);

        // Crisp diagonal resize grip ticks in the bottom-right corner.
        let grip_col = apply_opacity(
            if resizing {
                pal.accent
            } else {
                pal.text_dim
            },
            opacity,
        );
        let br = pad_rect.max - Vec2::splat(3.5);
        for d in [4.0f32, 8.0, 12.0] {
            painter.line_segment(
                [Pos2::new(br.x - d, br.y), Pos2::new(br.x, br.y - d)],
                Stroke::new(1.3, grip_col),
            );
        }
            });
    }
}

#[cfg(target_os = "android")]
fn set_soft_virtual_mouse(active: bool) {
    crate::android::ime_bridge::set_soft_virtual_mouse(active);
}

#[cfg(all(not(target_os = "android"), not(test)))]
fn set_soft_virtual_mouse(_active: bool) {}

#[cfg(all(not(target_os = "android"), test))]
fn set_soft_virtual_mouse(active: bool) {
    test_capture::record_cursor(active);
}

#[cfg(target_os = "android")]
fn emit_soft_mouse(
    action: i32,
    dx: f32,
    dy: f32,
    button_state: i32,
    action_button: i32,
    scroll_x: f32,
    scroll_y: f32,
) {
    crate::android::ime_bridge::on_soft_mouse_capture(
        action,
        dx,
        dy,
        button_state,
        action_button,
        scroll_x,
        scroll_y,
    );
}

#[cfg(all(not(target_os = "android"), not(test)))]
fn emit_soft_mouse(
    _action: i32,
    _dx: f32,
    _dy: f32,
    _button_state: i32,
    _action_button: i32,
    _scroll_x: f32,
    _scroll_y: f32,
) {}

#[cfg(all(not(target_os = "android"), test))]
fn emit_soft_mouse(
    action: i32,
    dx: f32,
    dy: f32,
    button_state: i32,
    action_button: i32,
    scroll_x: f32,
    scroll_y: f32,
) {
    test_capture::record_event(test_capture::SoftMouseEvent {
        action,
        dx,
        dy,
        button_state,
        action_button,
        scroll_x,
        scroll_y,
    });
}

#[cfg(target_os = "android")]
fn is_physical_mouse_active() -> bool {
    crate::android::ime_bridge::is_physical_mouse_active()
        || rustudio_engine::touch_input::captured_hardware_mouse()
}

#[cfg(not(target_os = "android"))]
fn is_physical_mouse_active() -> bool {
    rustudio_engine::touch_input::captured_hardware_mouse()
}

#[cfg(test)]
mod test_capture {
    use std::cell::RefCell;

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct SoftMouseEvent {
        pub action: i32,
        pub dx: f32,
        pub dy: f32,
        pub button_state: i32,
        pub action_button: i32,
        pub scroll_x: f32,
        pub scroll_y: f32,
    }

    thread_local! {
        static EVENTS: RefCell<Vec<SoftMouseEvent>> = const { RefCell::new(Vec::new()) };
        static CURSOR_ACTIVE: RefCell<bool> = const { RefCell::new(false) };
    }

    pub fn record_event(ev: SoftMouseEvent) {
        EVENTS.with(|e| e.borrow_mut().push(ev));
    }

    pub fn record_cursor(active: bool) {
        CURSOR_ACTIVE.with(|c| *c.borrow_mut() = active);
    }

    pub fn take_events() -> Vec<SoftMouseEvent> {
        EVENTS.with(|e| std::mem::take(&mut *e.borrow_mut()))
    }

    pub fn cursor_active() -> bool {
        CURSOR_ACTIVE.with(|c| *c.borrow())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Modifiers, PointerButton, RawInput, TouchDeviceId};
    use rustudio_engine::touch_input::Touch;

    fn touch_ev(id: u64, phase: TouchPhase, pos: Pos2) -> Event {
        Event::Touch {
            device_id: TouchDeviceId(0),
            id: TouchId(id),
            phase,
            pos,
            force: None,
        }
    }

    fn run_show(ctx: &egui::Context, vm: &mut VirtualMousePad, screen: Rect, zones: &mut Zones) {
        let raw = RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            vm.show(ui.ctx(), screen, false, zones);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn pill_and_pad_rects_are_exported_protected_and_foreground() {
        rustudio_core::rustudio_settings::set_virtual_mouse_enabled(true);
        let ctx = egui::Context::default();
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut vm = VirtualMousePad::new();
        let mut zones = Zones { viewport: screen, frame: 1, ..Default::default() };

        // Expanded state exports pad_rect, populates zones.virtual_mouse_pad + zones.ui,
        // and registers an Order::Foreground Area above CoreGui & plugin dock widgets.
        run_show(&ctx, &mut vm, screen, &mut zones);
        run_show(&ctx, &mut vm, screen, &mut zones);
        let pad_rect = vm.pad_rect().expect("pad_rect exported when expanded");
        assert_eq!(vm.active_rect(), Some(pad_rect));
        assert_eq!(vm.pill_rect(), None);
        assert_eq!(zones.virtual_mouse_pad, Some(pad_rect));
        assert_eq!(zones.virtual_mouse_pill, None);
        assert!(zones.ui.contains(&pad_rect), "pad_rect must be protected in zones.ui");
        assert_eq!(
            ctx.layer_id_at(pad_rect.center()).map(|l| l.order),
            Some(Order::Foreground),
            "expanded pad must sit on Order::Foreground"
        );

        // Collapsed state exports pill_rect, populates zones.virtual_mouse_pill + zones.ui,
        // and registers an Order::Foreground Area.
        vm.collapsed = true;
        zones.ui.clear();
        run_show(&ctx, &mut vm, screen, &mut zones);
        run_show(&ctx, &mut vm, screen, &mut zones);
        let pill_rect = vm.pill_rect().expect("pill_rect exported when collapsed");
        assert_eq!(vm.active_rect(), Some(pill_rect));
        assert_eq!(vm.pad_rect(), None);
        assert_eq!(zones.virtual_mouse_pill, Some(pill_rect));
        assert_eq!(zones.virtual_mouse_pad, None);
        assert!(zones.ui.contains(&pill_rect), "pill_rect must be protected in zones.ui");
        assert_eq!(
            ctx.layer_id_at(pill_rect.center()).map(|l| l.order),
            Some(Order::Foreground),
            "Mouse pill must sit on Order::Foreground"
        );
    }

    #[test]
    fn tapping_mouse_pill_and_hide_btn_toggles_cleanly_under_plugin_exclusive_mouse() {
        rustudio_core::rustudio_settings::set_virtual_mouse_enabled(true);
        let _ = test_capture::take_events();
        let ctx = egui::Context::default();
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut vm = VirtualMousePad::new();
        vm.collapsed = true;
        let mut touch = Touch::default();
        touch.zones = Zones {
            viewport: screen,
            plugin_exclusive_mouse: true,
            frame: 1,
            ..Default::default()
        };

        run_show(&ctx, &mut vm, screen, &mut touch.zones);
        let pill_center = vm.pill_rect().expect("pill rect").center();

        // Tap the "Mouse" pill with paired synthetic pointer events (as Android egui-winit emits).
        let mut raw_down = RawInput {
            events: vec![
                touch_ev(1, TouchPhase::Start, pill_center),
                Event::PointerMoved(pill_center),
                Event::PointerButton {
                    pos: pill_center,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        vm.process_touches(&ctx, &mut raw_down, &touch.zones, false);
        touch.filter(&ctx, &mut raw_down, 1);
        assert!(raw_down.events.is_empty(), "pill touch must not leak to Touch::filter: {:?}", raw_down.events);
        assert!(vm.collapsed, "should expand on finger release");

        let mut raw_up = RawInput {
            events: vec![
                touch_ev(1, TouchPhase::End, pill_center),
                Event::PointerButton {
                    pos: pill_center,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        vm.process_touches(&ctx, &mut raw_up, &touch.zones, false);
        touch.filter(&ctx, &mut raw_up, 1);
        assert!(raw_up.events.is_empty(), "pill release must not leak to viewport/plugin: {:?}", raw_up.events);
        assert!(!vm.collapsed, "tapping Mouse pill must open the trackpad");
        assert!(test_capture::cursor_active(), "soft virtual cursor must activate when expanded");

        // Render expanded pad, then tap the Hide button ("—") to collapse back to the pill.
        run_show(&ctx, &mut vm, screen, &mut touch.zones);
        let hide_center = vm.hide_rect.center();
        let mut raw_hide = RawInput {
            events: vec![
                touch_ev(2, TouchPhase::Start, hide_center),
                touch_ev(2, TouchPhase::End, hide_center),
                Event::PointerMoved(hide_center),
                Event::PointerButton {
                    pos: hide_center,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        vm.process_touches(&ctx, &mut raw_hide, &touch.zones, false);
        touch.filter(&ctx, &mut raw_hide, 1);
        assert!(raw_hide.events.is_empty(), "hide tap must not leak: {:?}", raw_hide.events);
        assert!(vm.collapsed, "tapping hide button must collapse back to Mouse pill");
        assert!(!test_capture::cursor_active(), "soft virtual cursor must deactivate when collapsed");

        // Delayed synthetic pointer-up on the next frame must still be stripped by cooldown.
        let mut raw_delayed = RawInput {
            events: vec![Event::PointerButton {
                pos: hide_center,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }],
            ..Default::default()
        };
        vm.process_touches(&ctx, &mut raw_delayed, &touch.zones, false);
        assert!(raw_delayed.events.is_empty(), "cooldown must strip delayed synthetic pointer-up");
    }

    #[test]
    fn dragging_lmb_and_rmb_synthesizes_clean_pointer_events_with_plugin_exclusive_mouse() {
        rustudio_core::rustudio_settings::set_virtual_mouse_enabled(true);
        let _ = test_capture::take_events();
        let ctx = egui::Context::default();
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut vm = VirtualMousePad::new();
        let mut touch = Touch::default();
        touch.zones = Zones {
            viewport: screen,
            plugin_exclusive_mouse: true,
            frame: 1,
            ..Default::default()
        };
        run_show(&ctx, &mut vm, screen, &mut touch.zones);

        let lmb = vm.lmb_rect.center();
        let rmb = vm.rmb_rect.center();
        let tp_start = vm.trackpad_rect.center();
        let tp_drag = tp_start + Vec2::new(24.0, -12.0);

        // 1) Hold LMB + drag on trackpad, then release both.
        let mut raw_lmb = RawInput {
            events: vec![
                touch_ev(10, TouchPhase::Start, lmb),
                touch_ev(11, TouchPhase::Start, tp_start),
                touch_ev(11, TouchPhase::Move, tp_drag),
                Event::PointerMoved(tp_drag),
                Event::PointerButton {
                    pos: lmb,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        vm.process_touches(&ctx, &mut raw_lmb, &touch.zones, false);
        touch.filter(&ctx, &mut raw_lmb, 1);
        assert!(raw_lmb.events.is_empty(), "LMB drag pad touches must not leak to Touch::filter");

        let mut raw_lmb_up = RawInput {
            events: vec![
                touch_ev(11, TouchPhase::End, tp_drag),
                touch_ev(10, TouchPhase::End, lmb),
            ],
            ..Default::default()
        };
        vm.process_touches(&ctx, &mut raw_lmb_up, &touch.zones, false);
        touch.filter(&ctx, &mut raw_lmb_up, 1);
        assert!(raw_lmb_up.events.is_empty());

        let lmb_evs = test_capture::take_events();
        assert!(
            lmb_evs.iter().any(|e| e.action == ACTION_BUTTON_PRESS && e.action_button == BUTTON_PRIMARY),
            "expected LMB press in {lmb_evs:?}"
        );
        assert!(
            lmb_evs.iter().any(|e| e.action == ACTION_MOVE && (e.button_state & BUTTON_PRIMARY) != 0 && e.dx > 0.0 && e.dy < 0.0),
            "expected LMB drag move in {lmb_evs:?}"
        );
        assert!(
            lmb_evs.iter().any(|e| e.action == ACTION_BUTTON_RELEASE && e.action_button == BUTTON_PRIMARY),
            "expected LMB release in {lmb_evs:?}"
        );

        // 2) Hold RMB + drag on trackpad, then release both.
        let mut raw_rmb = RawInput {
            events: vec![
                touch_ev(20, TouchPhase::Start, rmb),
                touch_ev(21, TouchPhase::Start, tp_start),
                touch_ev(21, TouchPhase::Move, tp_drag),
                Event::PointerMoved(tp_drag),
            ],
            ..Default::default()
        };
        vm.process_touches(&ctx, &mut raw_rmb, &touch.zones, false);
        touch.filter(&ctx, &mut raw_rmb, 1);
        assert!(raw_rmb.events.is_empty(), "RMB drag pad touches must not leak to Touch::filter");

        let mut raw_rmb_up = RawInput {
            events: vec![
                touch_ev(21, TouchPhase::End, tp_drag),
                touch_ev(20, TouchPhase::End, rmb),
            ],
            ..Default::default()
        };
        vm.process_touches(&ctx, &mut raw_rmb_up, &touch.zones, false);
        touch.filter(&ctx, &mut raw_rmb_up, 1);
        assert!(raw_rmb_up.events.is_empty());

        let rmb_evs = test_capture::take_events();
        assert!(
            rmb_evs.iter().any(|e| e.action == ACTION_BUTTON_PRESS && e.action_button == BUTTON_SECONDARY),
            "expected RMB press in {rmb_evs:?}"
        );
        assert!(
            rmb_evs.iter().any(|e| e.action == ACTION_MOVE && (e.button_state & BUTTON_SECONDARY) != 0 && e.dx > 0.0 && e.dy < 0.0),
            "expected RMB drag move in {rmb_evs:?}"
        );
        assert!(
            rmb_evs.iter().any(|e| e.action == ACTION_BUTTON_RELEASE && e.action_button == BUTTON_SECONDARY),
            "expected RMB release in {rmb_evs:?}"
        );
    }
}
