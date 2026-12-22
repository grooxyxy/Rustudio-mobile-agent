use std::time::{Duration, Instant};

use egui::{
    Align2, Area, Color32, CornerRadius, FontId, Frame, Id, Margin, Order, Painter, Pos2, Rect,
    Sense, Shape, Stroke, StrokeKind, TouchId, TouchPhase, Vec2 as EguiVec2,
};
use glam::{Vec2, Vec3};
use rustudio_render::camera::Camera;
use serde::{Deserialize, Serialize};

pub const HOLD_HIDE_SHOW_DELAY: Duration = Duration::from_millis(600);
pub const HOLD_HIDE_DURATION: Duration = Duration::from_secs(10);
pub const HOLD_HIDE_SLOP_PT: f32 = 14.0;

pub const SIZE_RANGE: std::ops::RangeInclusive<f32> = 24.0..=96.0;
pub const OPACITY_RANGE: std::ops::RangeInclusive<f32> = 0.25..=1.0;
pub const DEAD_ZONE_RANGE: std::ops::RangeInclusive<f32> = 0.0..=0.45;
pub const MOVE_SENSITIVITY_RANGE: std::ops::RangeInclusive<f32> = 0.25..=3.0;
pub const MOVE_SPEED_RANGE: std::ops::RangeInclusive<f32> = 0.25..=4.0;
pub const LOOK_SENSITIVITY_RANGE: std::ops::RangeInclusive<f32> = 0.25..=3.0;

pub const DEFAULT_SIZE: f32 = 56.0;
pub const DEFAULT_OPACITY: f32 = 0.55;
pub const DEFAULT_DEAD_ZONE: f32 = 0.12;
pub const DEFAULT_MOVE_SENSITIVITY: f32 = 1.0;
pub const DEFAULT_MOVE_SPEED: f32 = 1.0;
pub const DEFAULT_LOOK_SENSITIVITY: f32 = 1.0;
pub const DEFAULT_ANCHOR_OFFSET: [f32; 2] = [28.0, 28.0];
pub const DEFAULT_CAMERA_JOYSTICK_OFFSET: [f32; 2] = [28.0, 28.0];
pub const DEFAULT_CAMERA_JOYSTICK_SIZE: f32 = 56.0;
pub const DEFAULT_CAMERA_JOYSTICK_OPACITY: f32 = 0.55;
pub const DEFAULT_CAMERA_JOYSTICK_SENSITIVITY: f32 = 1.0;

pub const ACCEL_RATE: f32 = 14.0;
pub const MOBILE_FLY_SPEED_SCALE: f32 = 0.28;
pub const CAMERA_JOYSTICK_BASE_RATE: f32 = 320.0;
pub const MAX_LOOK_JUMP_PT: f32 = 160.0;
pub const LOOK_DRAG_SLOP_PT: f32 = 3.0;
pub const DYNAMIC_TRAIL_DOTS: usize = 6;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(default)]
pub struct JoystickConfig {
    pub enabled: bool,
    pub size: f32,
    pub opacity: f32,
    pub dead_zone: f32,
    pub move_sensitivity: f32,
    pub move_speed: f32,
    pub look_sensitivity: f32,
    pub anchor_offset: [f32; 2],
    pub dynamic_mode: bool,
    pub camera_joystick_enabled: bool,
    pub camera_joystick_offset: [f32; 2],
    pub camera_joystick_size: f32,
    pub camera_joystick_opacity: f32,
    pub camera_joystick_sensitivity: f32,
}

impl Default for JoystickConfig {
    fn default() -> Self {
        Self {
            enabled: cfg!(target_os = "android"),
            size: DEFAULT_SIZE,
            opacity: DEFAULT_OPACITY,
            dead_zone: DEFAULT_DEAD_ZONE,
            move_sensitivity: DEFAULT_MOVE_SENSITIVITY,
            move_speed: DEFAULT_MOVE_SPEED,
            look_sensitivity: DEFAULT_LOOK_SENSITIVITY,
            anchor_offset: DEFAULT_ANCHOR_OFFSET,
            dynamic_mode: true,
            camera_joystick_enabled: false,
            camera_joystick_offset: DEFAULT_CAMERA_JOYSTICK_OFFSET,
            camera_joystick_size: DEFAULT_CAMERA_JOYSTICK_SIZE,
            camera_joystick_opacity: DEFAULT_CAMERA_JOYSTICK_OPACITY,
            camera_joystick_sensitivity: DEFAULT_CAMERA_JOYSTICK_SENSITIVITY,
        }
    }
}

fn sanitize_clamped(value: f32, default: f32, range: std::ops::RangeInclusive<f32>) -> f32 {
    let v = if value.is_finite() { value } else { default };
    v.clamp(*range.start(), *range.end())
}

fn sanitize_offset(offset: [f32; 2], default: [f32; 2]) -> [f32; 2] {
    let x = if offset[0].is_finite() {
        offset[0].max(0.0)
    } else {
        default[0]
    };
    let y = if offset[1].is_finite() {
        offset[1].max(0.0)
    } else {
        default[1]
    };
    [x, y]
}

impl JoystickConfig {
    pub fn clamped(&self) -> Self {
        Self {
            enabled: self.enabled,
            size: sanitize_clamped(self.size, DEFAULT_SIZE, SIZE_RANGE),
            opacity: sanitize_clamped(self.opacity, DEFAULT_OPACITY, OPACITY_RANGE),
            dead_zone: sanitize_clamped(self.dead_zone, DEFAULT_DEAD_ZONE, DEAD_ZONE_RANGE),
            move_sensitivity: sanitize_clamped(
                self.move_sensitivity,
                DEFAULT_MOVE_SENSITIVITY,
                MOVE_SENSITIVITY_RANGE,
            ),
            move_speed: sanitize_clamped(
                self.move_speed,
                DEFAULT_MOVE_SPEED,
                MOVE_SPEED_RANGE,
            ),
            look_sensitivity: sanitize_clamped(
                self.look_sensitivity,
                DEFAULT_LOOK_SENSITIVITY,
                LOOK_SENSITIVITY_RANGE,
            ),
            anchor_offset: sanitize_offset(self.anchor_offset, DEFAULT_ANCHOR_OFFSET),
            dynamic_mode: self.dynamic_mode,
            camera_joystick_enabled: self.camera_joystick_enabled,
            camera_joystick_offset: sanitize_offset(
                self.camera_joystick_offset,
                DEFAULT_CAMERA_JOYSTICK_OFFSET,
            ),
            camera_joystick_size: sanitize_clamped(
                self.camera_joystick_size,
                DEFAULT_CAMERA_JOYSTICK_SIZE,
                SIZE_RANGE,
            ),
            camera_joystick_opacity: sanitize_clamped(
                self.camera_joystick_opacity,
                DEFAULT_CAMERA_JOYSTICK_OPACITY,
                OPACITY_RANGE,
            ),
            camera_joystick_sensitivity: sanitize_clamped(
                self.camera_joystick_sensitivity,
                DEFAULT_CAMERA_JOYSTICK_SENSITIVITY,
                LOOK_SENSITIVITY_RANGE,
            ),
        }
    }
}

pub fn joystick_rect(viewport_rect: Rect, config: &JoystickConfig) -> Rect {
    EditorJoystick::base_rect(viewport_rect, config)
}

pub fn camera_joystick_rect(viewport_rect: Rect, config: &JoystickConfig) -> Rect {
    EditorJoystick::camera_base_rect(viewport_rect, config)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CustomizerTarget {
    Move,
    Camera,
}

#[derive(Clone, Debug, Default)]
pub struct EditorJoystick {
    active_touch: Option<TouchId>,
    pointer_active: bool,
    dynamic_origin: Option<Pos2>,
    dynamic_thumb_pos: Option<Pos2>,
    raw_deflection: Vec2,
    velocity: Vec2,
    cam_active_touch: Option<TouchId>,
    cam_pointer_active: bool,
    cam_dynamic_origin: Option<Pos2>,
    cam_dynamic_thumb_pos: Option<Pos2>,
    cam_raw_deflection: Vec2,
    cam_velocity: Vec2,
    hidden_fade: f32,
    hold_origin: Option<Pos2>,
    hold_since: Option<Instant>,
    pub show_customizer: bool,
    customizer_selected: Option<CustomizerTarget>,
    customizer_drag: Option<CustomizerTarget>,
    customizer_drag_offset: EguiVec2,
}

impl EditorJoystick {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel_hold(&mut self) {
        self.hold_origin = None;
        self.hold_since = None;
    }

    pub fn reset_move(&mut self) {
        self.active_touch = None;
        self.pointer_active = false;
        self.dynamic_origin = None;
        self.dynamic_thumb_pos = None;
        self.raw_deflection = Vec2::ZERO;
        self.velocity = Vec2::ZERO;
        self.cancel_hold();
    }

    pub fn reset_camera(&mut self) {
        self.cam_active_touch = None;
        self.cam_pointer_active = false;
        self.cam_dynamic_origin = None;
        self.cam_dynamic_thumb_pos = None;
        self.cam_raw_deflection = Vec2::ZERO;
        self.cam_velocity = Vec2::ZERO;
    }

    pub fn reset(&mut self) {
        self.reset_move();
        self.reset_camera();
    }

    pub fn hold_hide_progress(&self) -> Option<(f32, u32)> {
        let since = self.hold_since?;
        let elapsed = since.elapsed();
        if elapsed < HOLD_HIDE_SHOW_DELAY {
            return None;
        }
        let total = HOLD_HIDE_DURATION.as_secs_f32();
        let frac = (elapsed.as_secs_f32() / total).clamp(0.0, 1.0);
        let rem = (total - elapsed.as_secs_f32()).max(0.0).ceil() as u32;
        Some((frac, rem.max(1)))
    }

    pub fn tick_hold_to_hide(&mut self, ctx: &egui::Context, window_unfocused: bool) -> bool {
        if window_unfocused || !self.is_move_active() || self.show_customizer {
            self.cancel_hold();
            return false;
        }
        let Some(since) = self.hold_since else {
            return false;
        };
        let elapsed = since.elapsed();
        if elapsed >= HOLD_HIDE_DURATION {
            self.reset();
            return true;
        }
        if elapsed >= HOLD_HIDE_SHOW_DELAY {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else {
            ctx.request_repaint_after(
                HOLD_HIDE_SHOW_DELAY
                    .saturating_sub(elapsed)
                    .min(Duration::from_millis(50)),
            );
        }
        false
    }

    pub fn is_active_in_editor(&mut self, playing: bool, config: &JoystickConfig) -> bool {
        if playing || !config.enabled {
            self.reset();
            self.show_customizer = false;
            return false;
        }
        true
    }

    pub fn is_move_active(&self) -> bool {
        self.active_touch.is_some() || self.pointer_active
    }

    pub fn is_camera_active(&self) -> bool {
        self.cam_active_touch.is_some() || self.cam_pointer_active
    }

    pub fn is_active(&self) -> bool {
        self.is_move_active() || self.is_camera_active()
    }

    pub fn active_touch(&self) -> Option<TouchId> {
        self.active_touch
    }

    pub fn camera_active_touch(&self) -> Option<TouchId> {
        self.cam_active_touch
    }

    pub fn owns_touch(&self, id: TouchId) -> bool {
        self.active_touch == Some(id) || self.cam_active_touch == Some(id)
    }

    pub fn raw_deflection(&self) -> Vec2 {
        self.raw_deflection
    }

    pub fn camera_raw_deflection(&self) -> Vec2 {
        self.cam_raw_deflection
    }

    pub fn velocity(&self) -> Vec2 {
        self.velocity
    }

    pub fn camera_velocity(&self) -> Vec2 {
        self.cam_velocity
    }

    fn anchored_rect(
        viewport_rect: Rect,
        radius_pt: f32,
        offset: [f32; 2],
        from_right: bool,
    ) -> Rect {
        if !viewport_rect.is_positive() {
            return Rect::NOTHING;
        }
        let w = viewport_rect.width();
        let h = viewport_rect.height();
        let margin = 8.0_f32.min(w * 0.1).min(h * 0.1);
        let avail_w = (w - 2.0 * margin).max(0.0);
        let avail_h = (h - 2.0 * margin).max(0.0);
        let max_diameter = avail_w.min(avail_h);
        if max_diameter <= 0.0 {
            return Rect::NOTHING;
        }
        let diameter = (radius_pt * 2.0).min(max_diameter);

        let min_x_lo = viewport_rect.min.x + margin;
        let min_x_hi = (viewport_rect.max.x - margin - diameter).max(min_x_lo);
        let min_y_lo = viewport_rect.min.y + margin;
        let min_y_hi = (viewport_rect.max.y - margin - diameter).max(min_y_lo);

        let raw_min_x = if from_right {
            viewport_rect.max.x - offset[0] - diameter
        } else {
            viewport_rect.min.x + offset[0]
        };
        let min_x = raw_min_x.clamp(min_x_lo, min_x_hi);
        let min_y = (viewport_rect.max.y - offset[1] - diameter).clamp(min_y_lo, min_y_hi);

        Rect::from_min_size(Pos2::new(min_x, min_y), EguiVec2::splat(diameter))
    }

    pub fn base_rect(viewport_rect: Rect, config: &JoystickConfig) -> Rect {
        let cfg = config.clamped();
        Self::anchored_rect(viewport_rect, cfg.size, cfg.anchor_offset, false)
    }

    pub fn dynamic_zone(viewport_rect: Rect) -> Rect {
        if !viewport_rect.is_positive() {
            return Rect::NOTHING;
        }
        Rect::from_min_max(
            Pos2::new(
                viewport_rect.min.x,
                viewport_rect.min.y + viewport_rect.height() * 0.42,
            ),
            Pos2::new(
                viewport_rect.min.x + viewport_rect.width() * 0.42,
                viewport_rect.max.y,
            ),
        )
    }

    pub fn camera_base_rect(viewport_rect: Rect, config: &JoystickConfig) -> Rect {
        if !config.camera_joystick_enabled {
            return Rect::NOTHING;
        }
        let cfg = config.clamped();
        Self::anchored_rect(
            viewport_rect,
            cfg.camera_joystick_size,
            cfg.camera_joystick_offset,
            true,
        )
    }

    fn stick_origin(base: Rect, dynamic_mode: bool, dynamic_origin: Option<Pos2>) -> Pos2 {
        if dynamic_mode {
            dynamic_origin.unwrap_or_else(|| base.center())
        } else {
            base.center()
        }
    }

    fn clamped_dynamic_thumb(origin: Pos2, thumb: Pos2, radius: f32) -> Pos2 {
        let max_visual_travel = (radius * 2.4).max(128.0);
        let delta = thumb - origin;
        let len = delta.length();
        if len > max_visual_travel && len > 1e-4 {
            origin + delta * (max_visual_travel / len)
        } else {
            thumb
        }
    }

    pub fn knob_center(&self, viewport_rect: Rect, config: &JoystickConfig) -> Pos2 {
        let base = Self::base_rect(viewport_rect, config);
        let center = Self::stick_origin(base, config.dynamic_mode, self.dynamic_origin);
        let radius = base.width() * 0.5;
        if config.dynamic_mode {
            if let Some(thumb) = self.dynamic_thumb_pos {
                return Self::clamped_dynamic_thumb(center, thumb, radius);
            }
        }
        let max_travel = if config.dynamic_mode {
            (radius * 2.2).max(116.0)
        } else {
            radius * 0.72
        };
        Pos2::new(
            center.x + self.raw_deflection.x * max_travel,
            center.y - self.raw_deflection.y * max_travel,
        )
    }

    pub fn camera_knob_center(&self, viewport_rect: Rect, config: &JoystickConfig) -> Pos2 {
        let base = Self::camera_base_rect(viewport_rect, config);
        if !base.is_positive() {
            return Pos2::ZERO;
        }
        let center = Self::stick_origin(base, config.dynamic_mode, self.cam_dynamic_origin);
        let radius = base.width() * 0.5;
        if config.dynamic_mode {
            if let Some(thumb) = self.cam_dynamic_thumb_pos {
                return Self::clamped_dynamic_thumb(center, thumb, radius);
            }
        }
        let max_travel = if config.dynamic_mode {
            (radius * 2.2).max(116.0)
        } else {
            radius * 0.72
        };
        Pos2::new(
            center.x + self.cam_raw_deflection.x * max_travel,
            center.y - self.cam_raw_deflection.y * max_travel,
        )
    }

    pub fn target_velocity(raw_deflection: Vec2, config: &JoystickConfig) -> Vec2 {
        if !raw_deflection.is_finite() {
            return Vec2::ZERO;
        }
        let cfg = config.clamped();
        let len = raw_deflection.length();
        if len <= cfg.dead_zone || len <= 1e-6 {
            return Vec2::ZERO;
        }
        let clamped_len = len.min(1.0);
        let rescaled = ((clamped_len - cfg.dead_zone) / (1.0 - cfg.dead_zone)).clamp(0.0, 1.0);
        let curved = rescaled.powf(1.0 / cfg.move_sensitivity).clamp(0.0, 1.0);
        let dir = raw_deflection / len;
        dir * curved
    }

    fn compute_deflection(pos: Pos2, origin: Pos2, radius: f32) -> Vec2 {
        let r = radius.max(1.0);
        let dx = (pos.x - origin.x) / r;
        let dy = -(pos.y - origin.y) / r;
        let v = Vec2::new(dx, dy);
        if !v.is_finite() {
            return Vec2::ZERO;
        }
        let len = v.length();
        if len > 1.0 { v / len } else { v }
    }

    fn update_deflection_from_pos(&mut self, pos: Pos2, base: Rect, dynamic_mode: bool) {
        let origin = Self::stick_origin(base, dynamic_mode, self.dynamic_origin);
        self.dynamic_thumb_pos = if dynamic_mode { Some(pos) } else { None };
        self.raw_deflection = Self::compute_deflection(pos, origin, base.width() * 0.5);
    }

    fn update_cam_deflection_from_pos(&mut self, pos: Pos2, base: Rect, dynamic_mode: bool) {
        let origin = Self::stick_origin(base, dynamic_mode, self.cam_dynamic_origin);
        self.cam_dynamic_thumb_pos = if dynamic_mode { Some(pos) } else { None };
        self.cam_raw_deflection = Self::compute_deflection(pos, origin, base.width() * 0.5);
    }

    pub fn handle_touch(
        &mut self,
        id: TouchId,
        phase: TouchPhase,
        pos: Pos2,
        viewport_rect: Rect,
        playing: bool,
        config: &JoystickConfig,
    ) -> bool {
        if !self.is_active_in_editor(playing, config) {
            return false;
        }
        if self.show_customizer {
            self.reset();
            return false;
        }
        let base = Self::base_rect(viewport_rect, config);
        let cam_base = Self::camera_base_rect(viewport_rect, config);
        if !base.is_positive() {
            self.reset();
            return false;
        }
        match phase {
            TouchPhase::Start => {
                let in_move_zone = if config.dynamic_mode {
                    base.contains(pos) || Self::dynamic_zone(viewport_rect).contains(pos)
                } else {
                    base.contains(pos)
                };
                if self.active_touch.is_none() && in_move_zone {
                    self.active_touch = Some(id);
                    self.pointer_active = false;
                    self.dynamic_origin = if config.dynamic_mode { Some(pos) } else { None };
                    self.hold_origin = Some(pos);
                    self.hold_since = Some(Instant::now());
                    self.update_deflection_from_pos(pos, base, config.dynamic_mode);
                    return true;
                }
                if config.camera_joystick_enabled
                    && self.cam_active_touch.is_none()
                    && cam_base.is_positive()
                    && cam_base.contains(pos)
                {
                    self.cam_active_touch = Some(id);
                    self.cam_pointer_active = false;
                    self.cam_dynamic_origin = if config.dynamic_mode { Some(pos) } else { None };
                    self.update_cam_deflection_from_pos(pos, cam_base, config.dynamic_mode);
                    return true;
                }
                false
            }
            TouchPhase::Move => {
                if self.active_touch == Some(id) {
                    if self.hold_origin.is_some_and(|o| pos.distance(o) > HOLD_HIDE_SLOP_PT) {
                        self.cancel_hold();
                    }
                    self.update_deflection_from_pos(pos, base, config.dynamic_mode);
                    return true;
                }
                if self.cam_active_touch == Some(id) {
                    if config.camera_joystick_enabled && cam_base.is_positive() {
                        self.update_cam_deflection_from_pos(pos, cam_base, config.dynamic_mode);
                    } else {
                        self.reset_camera();
                    }
                    return true;
                }
                false
            }
            TouchPhase::End | TouchPhase::Cancel => {
                if self.active_touch == Some(id) {
                    self.reset_move();
                    return true;
                }
                if self.cam_active_touch == Some(id) {
                    self.reset_camera();
                    return true;
                }
                false
            }
        }
    }

    pub fn handle_pointer_drag(
        &mut self,
        pos: Option<Pos2>,
        primary_down: bool,
        primary_pressed: bool,
        press_origin: Option<Pos2>,
        viewport_rect: Rect,
        playing: bool,
        config: &JoystickConfig,
    ) -> bool {
        if !self.is_active_in_editor(playing, config) || self.show_customizer {
            return false;
        }
        if self.active_touch.is_some() {
            return false;
        }
        if !primary_down {
            if self.pointer_active {
                self.reset_move();
            }
            return false;
        }
        let base = Self::base_rect(viewport_rect, config);
        if !base.is_positive() {
            self.reset_move();
            return false;
        }
        let Some(p) = pos else {
            if self.pointer_active {
                self.reset_move();
            }
            return false;
        };
        if self.pointer_active {
            if self.hold_origin.is_some_and(|o| p.distance(o) > HOLD_HIDE_SLOP_PT) {
                self.cancel_hold();
            }
            self.update_deflection_from_pos(p, base, config.dynamic_mode);
            return true;
        }
        let started_here = (primary_pressed && base.contains(p))
            || press_origin.is_some_and(|o| base.contains(o));
        if started_here && base.contains(p) {
            self.pointer_active = true;
            let origin = press_origin.unwrap_or(p);
            self.dynamic_origin = if config.dynamic_mode { Some(origin) } else { None };
            self.hold_origin = Some(origin);
            self.hold_since = Some(Instant::now());
            self.update_deflection_from_pos(p, base, config.dynamic_mode);
            return true;
        }
        false
    }

    pub fn update_and_move(&mut self, dt: f32, config: &JoystickConfig) -> Vec3 {
        if !config.enabled || self.show_customizer {
            self.reset_move();
            return Vec3::ZERO;
        }
        if !self.is_move_active() {
            self.velocity = Vec2::ZERO;
            return Vec3::ZERO;
        }
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        let target = Self::target_velocity(self.raw_deflection, config);
        if dt > 0.0 {
            let alpha = 1.0 - (-ACCEL_RATE * dt).exp();
            self.velocity = self.velocity.lerp(target, alpha);
            if target == Vec2::ZERO && self.velocity.length_squared() < 1e-6 {
                self.velocity = Vec2::ZERO;
            }
        }
        Vec3::new(self.velocity.x, 0.0, self.velocity.y)
    }

    pub fn update_and_look(&mut self, dt: f32, config: &JoystickConfig) -> Vec2 {
        if !config.enabled || !config.camera_joystick_enabled || self.show_customizer {
            self.reset_camera();
            return Vec2::ZERO;
        }
        if !self.is_camera_active() {
            self.cam_velocity = Vec2::ZERO;
            return Vec2::ZERO;
        }
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        let target = Self::target_velocity(self.cam_raw_deflection, config);
        if dt > 0.0 {
            let alpha = 1.0 - (-ACCEL_RATE * dt).exp();
            self.cam_velocity = self.cam_velocity.lerp(target, alpha);
            if target == Vec2::ZERO && self.cam_velocity.length_squared() < 1e-6 {
                self.cam_velocity = Vec2::ZERO;
            }
        }
        self.cam_velocity
    }

    pub fn apply_to_camera(
        &mut self,
        cam: &mut Camera,
        dt: f32,
        base_fly_speed: f32,
        playing: bool,
        config: &JoystickConfig,
    ) -> bool {
        if !self.is_active_in_editor(playing, config) {
            return false;
        }
        let mv = self.update_and_move(dt, config);
        if mv == Vec3::ZERO {
            return false;
        }
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        let cfg = config.clamped();
        let mag = mv.length().clamp(0.0, 1.0);
        let curved = if mag > 1e-4 { mv * mag.powf(0.5) } else { Vec3::ZERO };
        let speed = base_fly_speed.max(0.0) * MOBILE_FLY_SPEED_SCALE * cfg.move_speed;
        let delta = (cam.right() * curved.x + cam.forward() * curved.z) * speed * dt;
        cam.pos += delta;
        cam.focus += delta;
        true
    }

    pub fn apply_camera_joystick(
        &mut self,
        cam: &mut Camera,
        dt: f32,
        playing: bool,
        config: &JoystickConfig,
    ) -> bool {
        if !self.is_active_in_editor(playing, config) || !config.camera_joystick_enabled {
            self.reset_camera();
            return false;
        }
        let vel = self.update_and_look(dt, config);
        if vel == Vec2::ZERO || !vel.is_finite() {
            return false;
        }
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        if dt <= 0.0 {
            return false;
        }
        let cfg = config.clamped();
        let rate = CAMERA_JOYSTICK_BASE_RATE * cfg.camera_joystick_sensitivity * dt;
        let dx = vel.x * rate;
        let dy = -vel.y * rate;
        cam.rotate(dx, dy, &crate::studio_settings::camera_prefs());
        true
    }

    pub fn update_fade(&mut self, visible: bool, dt: f32) -> bool {
        let target = if visible { 0.0 } else { 1.0 };
        let diff = target - self.hidden_fade;
        if diff.abs() < 0.01 {
            self.hidden_fade = target;
            return false;
        }
        let step = (dt.clamp(0.0, 0.1) * 5.0).min(1.0);
        self.hidden_fade = (self.hidden_fade + diff * step).clamp(0.0, 1.0);
        true
    }

    fn draw_thumbstick(
        painter: &Painter,
        base: Rect,
        origin: Pos2,
        knob_pos: Pos2,
        active: bool,
        dynamic_mode: bool,
        opacity: f32,
        dead_zone: f32,
        vis: f32,
        is_camera: bool,
        customizing: bool,
        selected_for_edit: bool,
    ) {
        if !base.is_positive() {
            return;
        }
        let alpha = (if active || customizing {
            (opacity + 0.22).min(1.0)
        } else {
            opacity
        }) * vis;
        let pal = crate::studio_ui::theme::current();
        let with_alpha = |c: Color32, factor: f32| -> Color32 {
            let a = (alpha * factor * (c.a() as f32 / 255.0) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
            Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
        };
        let white = |factor: f32| -> Color32 {
            let a = (alpha * factor * 255.0).round().clamp(0.0, 255.0) as u8;
            Color32::from_rgba_unmultiplied(255, 255, 255, a)
        };
        let dark = |factor: f32| -> Color32 {
            let a = (alpha * factor * 255.0).round().clamp(0.0, 255.0) as u8;
            Color32::from_rgba_unmultiplied(22, 24, 30, a)
        };

        let center = base.center();
        let radius = base.width() * 0.5;

        if dynamic_mode {
            if active {
                // Match Roblox Player's DynamicThumbstick: compact dark slate disc under the thumb
                // with up to 6 crisp, evenly spaced fading dots back toward the touch origin.
                let end_r = (radius * 0.36).clamp(18.0, 26.0);
                let dot_r = (end_r * 0.165).clamp(3.0, 4.2);
                let delta = knob_pos - origin;
                let dist = delta.length();
                let start_pad = end_r + dot_r * 2.8;
                let min_step = dot_r * 3.8;
                if dist > start_pad {
                    let dir = -delta / dist;
                    let trail_len = dist - start_pad;
                    let dot_count = ((trail_len / min_step).floor() as usize + 1)
                        .clamp(1, DYNAMIC_TRAIL_DOTS);
                    for i in 0..dot_count {
                        let frac = if dot_count > 1 {
                            i as f32 / (dot_count as f32 - 1.0)
                        } else {
                            0.0
                        };
                        let p = knob_pos + dir * (start_pad + trail_len * frac);
                        let dot_alpha = (0.78 - 0.56 * frac).clamp(0.20, 0.80);
                        painter.circle_filled(
                            p,
                            dot_r,
                            Color32::from_rgba_unmultiplied(
                                216,
                                220,
                                226,
                                (255.0 * dot_alpha * alpha).round().clamp(0.0, 255.0) as u8,
                            ),
                        );
                    }
                }

                painter.circle(
                    knob_pos,
                    end_r,
                    Color32::from_rgba_unmultiplied(
                        42,
                        45,
                        50,
                        (190.0 * alpha).round().clamp(0.0, 255.0) as u8,
                    ),
                    Stroke::new(
                        1.5,
                        Color32::from_rgba_unmultiplied(
                            22,
                            24,
                            28,
                            (225.0 * alpha).round().clamp(0.0, 255.0) as u8,
                        ),
                    ),
                );
                painter.circle_stroke(
                    knob_pos,
                    (end_r - 1.5).max(2.0),
                    Stroke::new(
                        1.0,
                        Color32::from_rgba_unmultiplied(
                            170,
                            175,
                            185,
                            (76.0 * alpha).round().clamp(0.0, 255.0) as u8,
                        ),
                    ),
                );
            } else if customizing {
                let idle_outer_r = (radius * 0.62).max(12.0);
                let idle_inner_r = (radius * 0.28).max(6.0);
                painter.circle(
                    center,
                    idle_outer_r,
                    dark(0.30),
                    Stroke::new(1.5, white(0.50)),
                );
                painter.circle(
                    center,
                    idle_inner_r,
                    white(0.56),
                    Stroke::new(1.25, white(0.82)),
                );
            }
        } else {
            let base_fill = dark(if pal.is_light { 0.44 } else { 0.40 });
            let ring_color = white(0.72);
            painter.circle(center, radius, base_fill, Stroke::new(1.75, ring_color));

            let dead_radius = (radius * dead_zone).max(2.0);
            if dead_zone > 0.01 {
                painter.circle_stroke(
                    center,
                    dead_radius,
                    Stroke::new(1.0, white(0.26)),
                );
            }

            let tick_outer = radius - 4.0;
            let tick_inner = (radius - 10.0).max(dead_radius + 2.0);
            let tick_stroke = Stroke::new(1.5, white(0.55));
            for dir in [
                EguiVec2::new(0.0, -1.0),
                EguiVec2::new(0.0, 1.0),
                EguiVec2::new(1.0, 0.0),
                EguiVec2::new(-1.0, 0.0),
            ] {
                painter.line_segment(
                    [center + dir * tick_inner, center + dir * tick_outer],
                    tick_stroke,
                );
            }

            let knob_radius = radius * 0.38;
            let glow_color = if active {
                with_alpha(pal.joystick_accent, 0.34)
            } else {
                white(0.16)
            };
            painter.circle_filled(knob_pos, knob_radius * 1.32, glow_color);

            let knob_fill = if active {
                white(0.82)
            } else {
                white(0.64)
            };
            let knob_stroke = Stroke::new(1.6, white(0.95));
            painter.circle(knob_pos, knob_radius, knob_fill, knob_stroke);
        }

        if is_camera && !active {
            let r_icon = (radius * 0.14).clamp(4.0, 9.0);
            painter.circle_stroke(center, r_icon, Stroke::new(1.3, dark(0.85)));
            painter.circle_filled(center, (r_icon * 0.35).max(1.5), dark(0.85));
        }

        if customizing {
            let accent = if selected_for_edit {
                pal.joystick_accent
            } else {
                Color32::from_rgba_unmultiplied(255, 255, 255, 210)
            };
            painter.circle_stroke(center, radius + 3.0, Stroke::new(2.0, accent));
            let tag = if is_camera { "Cam" } else { "Move" };
            let galley = painter.layout_no_wrap(tag.to_string(), FontId::proportional(11.0), Color32::WHITE);
            let pad = EguiVec2::new(6.0, 2.0);
            let sz = galley.size() + pad * 2.0;
            let pill = Rect::from_center_size(
                Pos2::new(center.x, base.min.y - sz.y * 0.5 - 6.0),
                sz,
            );
            painter.rect_filled(pill, 4.0, Color32::from_rgba_unmultiplied(20, 22, 28, 215));
            painter.rect_stroke(pill, 4.0, Stroke::new(1.0, accent), StrokeKind::Inside);
            painter.galley(pill.min + pad, galley, Color32::WHITE);
        }
    }

    pub fn draw(
        &self,
        painter: &Painter,
        viewport_rect: Rect,
        playing: bool,
        config: &JoystickConfig,
    ) {
        let vis = 1.0 - self.hidden_fade;
        if playing || !config.enabled || vis <= 0.01 {
            return;
        }
        let cfg = config.clamped();
        let base = Self::base_rect(viewport_rect, &cfg);
        if !base.is_positive() {
            return;
        }
        let move_origin = Self::stick_origin(base, cfg.dynamic_mode, self.dynamic_origin);
        let move_knob = self.knob_center(viewport_rect, &cfg);
        Self::draw_thumbstick(
            painter,
            base,
            move_origin,
            move_knob,
            self.is_move_active(),
            cfg.dynamic_mode,
            cfg.opacity,
            cfg.dead_zone,
            vis,
            false,
            self.show_customizer,
            self.customizer_selected != Some(CustomizerTarget::Camera),
        );

        if let Some((progress, rem_secs)) = self.hold_hide_progress() {
            paint_hold_to_hide_overlay(
                painter,
                base.center(),
                base.width() * 0.5 + 5.0,
                base,
                progress,
                rem_secs,
            );
        }

        if cfg.camera_joystick_enabled {
            let cam_base = Self::camera_base_rect(viewport_rect, &cfg);
            if cam_base.is_positive() {
                let cam_origin =
                    Self::stick_origin(cam_base, cfg.dynamic_mode, self.cam_dynamic_origin);
                let cam_knob = self.camera_knob_center(viewport_rect, &cfg);
                Self::draw_thumbstick(
                    painter,
                    cam_base,
                    cam_origin,
                    cam_knob,
                    self.is_camera_active(),
                    cfg.dynamic_mode,
                    cfg.camera_joystick_opacity,
                    cfg.dead_zone,
                    vis,
                    true,
                    self.show_customizer,
                    self.customizer_selected == Some(CustomizerTarget::Camera),
                );
            }
        }
    }

    pub fn draw_customizer(
        &mut self,
        ctx: &egui::Context,
        viewport_rect: Rect,
        config: &mut JoystickConfig,
    ) -> Vec<Rect> {
        let mut rects = Vec::new();
        if !config.enabled || !viewport_rect.is_positive() {
            self.show_customizer = false;
            self.customizer_drag = None;
            return rects;
        }
        let pal = crate::studio_ui::theme::current();

        if !self.show_customizer {
            return rects;
        }

        let move_base = Self::base_rect(viewport_rect, config);
        let cam_base = Self::camera_base_rect(viewport_rect, config);

        let drag_move_resp = Area::new(Id::new("editor_joystick_drag_move"))
            .order(Order::Foreground)
            .fixed_pos(move_base.min)
            .interactable(true)
            .show(ctx, |ui| {
                let (_, r) = ui.allocate_exact_size(move_base.size(), Sense::click_and_drag());
                if r.clicked() || r.drag_started() {
                    self.customizer_selected = Some(CustomizerTarget::Move);
                }
                if r.drag_started() {
                    self.customizer_drag = Some(CustomizerTarget::Move);
                    if let Some(p) = r.interact_pointer_pos() {
                        self.customizer_drag_offset = p - move_base.min;
                    }
                }
                if r.dragged() && self.customizer_drag == Some(CustomizerTarget::Move) {
                    if let Some(p) = r.interact_pointer_pos() {
                        let new_min = p - self.customizer_drag_offset;
                        let diameter = move_base.width();
                        config.anchor_offset[0] = (new_min.x - viewport_rect.min.x)
                            .clamp(0.0, (viewport_rect.width() - diameter).max(0.0));
                        config.anchor_offset[1] = (viewport_rect.max.y - new_min.y - diameter)
                            .clamp(0.0, (viewport_rect.height() - diameter).max(0.0));
                    }
                }
                if r.drag_stopped() && self.customizer_drag == Some(CustomizerTarget::Move) {
                    self.customizer_drag = None;
                }
            });
        rects.push(drag_move_resp.response.rect);

        if config.camera_joystick_enabled && cam_base.is_positive() {
            let drag_cam_resp = Area::new(Id::new("editor_joystick_drag_camera"))
                .order(Order::Foreground)
                .fixed_pos(cam_base.min)
                .interactable(true)
                .show(ctx, |ui| {
                    let (_, r) = ui.allocate_exact_size(cam_base.size(), Sense::click_and_drag());
                    if r.clicked() || r.drag_started() {
                        self.customizer_selected = Some(CustomizerTarget::Camera);
                    }
                    if r.drag_started() {
                        self.customizer_drag = Some(CustomizerTarget::Camera);
                        if let Some(p) = r.interact_pointer_pos() {
                            self.customizer_drag_offset = p - cam_base.min;
                        }
                    }
                    if r.dragged() && self.customizer_drag == Some(CustomizerTarget::Camera) {
                        if let Some(p) = r.interact_pointer_pos() {
                            let new_min = p - self.customizer_drag_offset;
                            let diameter = cam_base.width();
                            config.camera_joystick_offset[0] =
                                (viewport_rect.max.x - new_min.x - diameter)
                                    .clamp(0.0, (viewport_rect.width() - diameter).max(0.0));
                            config.camera_joystick_offset[1] =
                                (viewport_rect.max.y - new_min.y - diameter)
                                    .clamp(0.0, (viewport_rect.height() - diameter).max(0.0));
                        }
                    }
                    if r.drag_stopped() && self.customizer_drag == Some(CustomizerTarget::Camera) {
                        self.customizer_drag = None;
                    }
                });
            rects.push(drag_cam_resp.response.rect);
        }

        let pill_center_x = viewport_rect.center().x;
        let pill_top_y = (viewport_rect.min.y + 12.0).min(viewport_rect.max.y - 48.0);
        let pill_resp = Area::new(Id::new("editor_joystick_customizer_pill"))
            .order(Order::Foreground)
            .pivot(Align2::CENTER_TOP)
            .fixed_pos(Pos2::new(pill_center_x, pill_top_y))
            .interactable(true)
            .show(ctx, |ui| {
                Frame::NONE
                    .fill(Color32::from_rgba_unmultiplied(
                        pal.popup_bg.r(),
                        pal.popup_bg.g(),
                        pal.popup_bg.b(),
                        238,
                    ))
                    .stroke(Stroke::new(1.0, pal.joystick_accent))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.spacing_mut().slider_width = 76.0;
                        ui.horizontal_wrapped(|ui| {
                            if config.camera_joystick_enabled {
                                let sel_cam =
                                    self.customizer_selected == Some(CustomizerTarget::Camera);
                                if ui.selectable_label(!sel_cam, "Move").clicked() {
                                    self.customizer_selected = Some(CustomizerTarget::Move);
                                }
                                if ui.selectable_label(sel_cam, "Cam").clicked() {
                                    self.customizer_selected = Some(CustomizerTarget::Camera);
                                }
                            }
                            let edit_cam = config.camera_joystick_enabled
                                && self.customizer_selected == Some(CustomizerTarget::Camera);
                            if edit_cam {
                                ui.label("Size");
                                ui.add(
                                    egui::Slider::new(&mut config.camera_joystick_size, SIZE_RANGE)
                                        .show_value(false),
                                );
                                ui.label("Alpha");
                                ui.add(
                                    egui::Slider::new(
                                        &mut config.camera_joystick_opacity,
                                        OPACITY_RANGE,
                                    )
                                    .show_value(false),
                                );
                                ui.label("Sens");
                                ui.add(
                                    egui::Slider::new(
                                        &mut config.camera_joystick_sensitivity,
                                        LOOK_SENSITIVITY_RANGE,
                                    )
                                    .show_value(false),
                                );
                            } else {
                                ui.label("Size");
                                ui.add(
                                    egui::Slider::new(&mut config.size, SIZE_RANGE)
                                        .show_value(false),
                                );
                                ui.label("Alpha");
                                ui.add(
                                    egui::Slider::new(&mut config.opacity, OPACITY_RANGE)
                                        .show_value(false),
                                );
                            }
                            let mode_label = if config.dynamic_mode {
                                "Dynamic"
                            } else {
                                "Classic"
                            };
                            if ui.button(mode_label).clicked() {
                                config.dynamic_mode = !config.dynamic_mode;
                            }
                            let cam_label = if config.camera_joystick_enabled {
                                "Cam Stick: On"
                            } else {
                                "Cam Stick: Off"
                            };
                            if ui.button(cam_label).clicked() {
                                config.camera_joystick_enabled = !config.camera_joystick_enabled;
                                if !config.camera_joystick_enabled {
                                    self.customizer_selected = Some(CustomizerTarget::Move);
                                    self.reset_camera();
                                }
                            }
                            if ui.button("Reset").clicked() {
                                let was_enabled = config.enabled;
                                *config = JoystickConfig {
                                    enabled: was_enabled,
                                    ..JoystickConfig::default()
                                };
                                self.customizer_selected = Some(CustomizerTarget::Move);
                            }
                            if ui.button("Done").clicked() {
                                self.show_customizer = false;
                                self.customizer_drag = None;
                            }
                        });
                    });
            });
        *config = config.clamped();
        rects.push(pill_resp.response.rect);
        rects
    }
}

pub fn paint_hold_to_hide_overlay(
    painter: &Painter,
    center: Pos2,
    arc_radius: f32,
    anchor_rect: Rect,
    progress: f32,
    remaining_secs: u32,
) {
    let pal = crate::studio_ui::theme::current();
    let with_a = |c: Color32, a: u8| Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a);
    let progress = progress.clamp(0.0, 1.0);
    painter.circle_stroke(
        center,
        arc_radius,
        Stroke::new(3.0, with_a(pal.joystick_bg, 165)),
    );
    let segments = ((progress * 48.0).ceil() as usize).max(2);
    let mut pts = Vec::with_capacity(segments + 1);
    let start_angle = -std::f32::consts::FRAC_PI_2;
    let sweep = std::f32::consts::TAU * progress;
    for i in 0..=segments {
        let a = start_angle + sweep * (i as f32 / segments as f32);
        pts.push(Pos2::new(
            center.x + arc_radius * a.cos(),
            center.y + arc_radius * a.sin(),
        ));
    }
    painter.add(Shape::line(
        pts,
        Stroke::new(3.0, with_a(pal.joystick_accent, 235)),
    ));

    let label = format!("Hold to hide ({remaining_secs}s)");
    let font = FontId::proportional(11.5);
    let galley = painter.layout_no_wrap(label, font, pal.text);
    let pad = EguiVec2::new(8.0, 4.0);
    let pill_sz = galley.size() + pad * 2.0;
    let clip = painter.clip_rect();
    let mut pill_pos = Pos2::new(
        (anchor_rect.center().x - pill_sz.x * 0.5).clamp(
            clip.min.x + 6.0,
            (clip.max.x - pill_sz.x - 6.0).max(clip.min.x + 6.0),
        ),
        anchor_rect.min.y - pill_sz.y - 8.0,
    );
    if pill_pos.y < clip.min.y + 6.0 {
        pill_pos.y = (anchor_rect.max.y + 8.0).min(clip.max.y - pill_sz.y - 6.0);
    }
    let pill_rect = Rect::from_min_size(pill_pos, pill_sz);
    painter.rect_filled(pill_rect, 6.0, with_a(pal.popup_bg, 230));
    painter.rect_stroke(
        pill_rect,
        6.0,
        Stroke::new(1.0, with_a(pal.joystick_accent, 180)),
        StrokeKind::Inside,
    );
    painter.galley(pill_rect.min + pad, galley, pal.text);
}

#[derive(Clone, Debug, Default)]
pub struct TouchLookController {
    active_touch: Option<TouchId>,
    start_pos: Pos2,
    last_pos: Pos2,
    rotating: bool,
    consumed_tap: bool,
}

impl TouchLookController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.active_touch = None;
        self.start_pos = Pos2::ZERO;
        self.last_pos = Pos2::ZERO;
        self.rotating = false;
        self.consumed_tap = false;
    }

    pub fn is_rotating(&self) -> bool {
        self.rotating
    }

    pub fn is_tracking(&self) -> bool {
        self.active_touch.is_some()
    }

    pub fn active_touch(&self) -> Option<TouchId> {
        self.active_touch
    }

    pub fn consumed_tap(&self) -> bool {
        self.consumed_tap
    }

    pub fn take_consumed_tap(&mut self) -> bool {
        std::mem::take(&mut self.consumed_tap)
    }

    pub fn on_multi_touch(&mut self, num_touches: usize) {
        if num_touches >= 2 {
            self.reset();
        }
    }

    pub fn handle_touch(
        &mut self,
        id: TouchId,
        phase: TouchPhase,
        pos: Pos2,
        viewport_rect: Rect,
        playing: bool,
        active_touch_count: usize,
        config: &JoystickConfig,
    ) -> Vec2 {
        if playing || active_touch_count >= 2 {
            self.reset();
            return Vec2::ZERO;
        }
        let joy_rect = if config.enabled {
            joystick_rect(viewport_rect, config)
        } else {
            Rect::NOTHING
        };
        let cam_joy_rect = if config.enabled && config.camera_joystick_enabled {
            camera_joystick_rect(viewport_rect, config)
        } else {
            Rect::NOTHING
        };

        match phase {
            TouchPhase::Start => {
                if self.active_touch.is_some() && self.active_touch != Some(id) {
                    self.reset();
                    return Vec2::ZERO;
                }
                if !viewport_rect.contains(pos)
                    || joy_rect.contains(pos)
                    || cam_joy_rect.contains(pos)
                {
                    return Vec2::ZERO;
                }
                self.active_touch = Some(id);
                self.start_pos = pos;
                self.last_pos = pos;
                self.rotating = false;
                self.consumed_tap = false;
                Vec2::ZERO
            }
            TouchPhase::Move => {
                if self.active_touch != Some(id) {
                    return Vec2::ZERO;
                }
                let raw = Vec2::new(pos.x - self.last_pos.x, pos.y - self.last_pos.y);
                self.last_pos = pos;
                if !raw.is_finite() || raw.length() > MAX_LOOK_JUMP_PT {
                    return Vec2::ZERO;
                }
                if !self.rotating {
                    if pos.distance(self.start_pos) < LOOK_DRAG_SLOP_PT {
                        return Vec2::ZERO;
                    }
                    self.rotating = true;
                    self.consumed_tap = true;
                }
                let sens = config.clamped().look_sensitivity;
                raw * sens
            }
            TouchPhase::End => {
                if self.active_touch == Some(id) {
                    let was_rotating = self.rotating;
                    self.active_touch = None;
                    self.rotating = false;
                    self.consumed_tap = was_rotating;
                }
                Vec2::ZERO
            }
            TouchPhase::Cancel => {
                if self.active_touch == Some(id) {
                    self.reset();
                }
                Vec2::ZERO
            }
        }
    }

    pub fn apply_to_camera(&self, cam: &mut Camera, delta: Vec2) -> bool {
        if delta == Vec2::ZERO || !delta.is_finite() {
            return false;
        }
        cam.rotate(delta.x, delta.y, &crate::studio_settings::camera_prefs());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled_config() -> JoystickConfig {
        JoystickConfig {
            enabled: true,
            ..JoystickConfig::default()
        }
    }

    fn landscape_viewport() -> Rect {
        Rect::from_min_size(Pos2::new(0.0, 0.0), EguiVec2::new(960.0, 540.0))
    }

    fn portrait_viewport() -> Rect {
        Rect::from_min_size(Pos2::new(0.0, 48.0), EguiVec2::new(390.0, 760.0))
    }

    #[test]
    fn config_defaults_and_clamping() {
        let def = JoystickConfig::default();
        assert_eq!(def.enabled, cfg!(target_os = "android"));
        assert_eq!(def.size, DEFAULT_SIZE);
        assert_eq!(def.opacity, DEFAULT_OPACITY);
        assert_eq!(def.dead_zone, DEFAULT_DEAD_ZONE);
        assert_eq!(def.move_sensitivity, DEFAULT_MOVE_SENSITIVITY);
        assert_eq!(def.move_speed, DEFAULT_MOVE_SPEED);
        assert_eq!(def.look_sensitivity, DEFAULT_LOOK_SENSITIVITY);
        assert_eq!(def.anchor_offset, DEFAULT_ANCHOR_OFFSET);
        assert!(def.dynamic_mode);
        assert!(!def.camera_joystick_enabled);
        assert_eq!(def.camera_joystick_offset, DEFAULT_CAMERA_JOYSTICK_OFFSET);
        assert_eq!(def.camera_joystick_size, DEFAULT_CAMERA_JOYSTICK_SIZE);
        assert_eq!(def.camera_joystick_opacity, DEFAULT_CAMERA_JOYSTICK_OPACITY);
        assert_eq!(
            def.camera_joystick_sensitivity,
            DEFAULT_CAMERA_JOYSTICK_SENSITIVITY
        );

        let extreme = JoystickConfig {
            enabled: true,
            size: 500.0,
            opacity: -1.0,
            dead_zone: 0.99,
            move_sensitivity: f32::NAN,
            move_speed: 99.0,
            look_sensitivity: 0.01,
            anchor_offset: [-10.0, f32::INFINITY],
            dynamic_mode: false,
            camera_joystick_enabled: true,
            camera_joystick_offset: [-5.0, f32::NAN],
            camera_joystick_size: 4.0,
            camera_joystick_opacity: 5.0,
            camera_joystick_sensitivity: 10.0,
        }
        .clamped();
        assert_eq!(extreme.size, *SIZE_RANGE.end());
        assert_eq!(extreme.opacity, *OPACITY_RANGE.start());
        assert_eq!(extreme.dead_zone, *DEAD_ZONE_RANGE.end());
        assert_eq!(extreme.move_sensitivity, DEFAULT_MOVE_SENSITIVITY);
        assert_eq!(extreme.move_speed, *MOVE_SPEED_RANGE.end());
        assert_eq!(extreme.look_sensitivity, *LOOK_SENSITIVITY_RANGE.start());
        assert_eq!(extreme.anchor_offset, [0.0, DEFAULT_ANCHOR_OFFSET[1]]);
        assert_eq!(
            extreme.camera_joystick_offset,
            [0.0, DEFAULT_CAMERA_JOYSTICK_OFFSET[1]]
        );
        assert_eq!(extreme.camera_joystick_size, *SIZE_RANGE.start());
        assert_eq!(extreme.camera_joystick_opacity, *OPACITY_RANGE.end());
        assert_eq!(
            extreme.camera_joystick_sensitivity,
            *LOOK_SENSITIVITY_RANGE.end()
        );
    }

    #[test]
    fn config_serde_roundtrip() {
        let cfg = JoystickConfig {
            enabled: true,
            size: 68.0,
            opacity: 0.72,
            dead_zone: 0.18,
            move_sensitivity: 1.5,
            move_speed: 2.25,
            look_sensitivity: 1.35,
            anchor_offset: [40.0, 32.0],
            dynamic_mode: false,
            camera_joystick_enabled: true,
            camera_joystick_offset: [48.0, 36.0],
            camera_joystick_size: 60.0,
            camera_joystick_opacity: 0.8,
            camera_joystick_sensitivity: 1.4,
        };
        let json = serde_json::to_string(&cfg).expect("serialize JoystickConfig");
        let back: JoystickConfig = serde_json::from_str(&json).expect("deserialize JoystickConfig");
        assert_eq!(cfg, back);
    }

    #[test]
    fn dead_zone_suppresses_small_deflections_and_rescales_smoothly() {
        let cfg = JoystickConfig {
            enabled: true,
            dead_zone: 0.2,
            move_sensitivity: 1.0,
            ..JoystickConfig::default()
        };

        assert_eq!(
            EditorJoystick::target_velocity(Vec2::new(0.0, 0.0), &cfg),
            Vec2::ZERO
        );
        assert_eq!(
            EditorJoystick::target_velocity(Vec2::new(0.1, 0.1), &cfg),
            Vec2::ZERO
        );
        assert_eq!(
            EditorJoystick::target_velocity(Vec2::new(0.2, 0.0), &cfg),
            Vec2::ZERO
        );

        let just_past = EditorJoystick::target_velocity(Vec2::new(0.208, 0.0), &cfg);
        assert!(just_past.x > 0.0 && just_past.x < 0.02);

        let mid = EditorJoystick::target_velocity(Vec2::new(0.6, 0.0), &cfg);
        assert!((mid.x - 0.5).abs() < 1e-5);
        assert!(mid.y.abs() < 1e-6);

        let full = EditorJoystick::target_velocity(Vec2::new(0.0, 1.0), &cfg);
        assert!((full.y - 1.0).abs() < 1e-5);
    }

    #[test]
    fn cardinal_and_diagonal_vectors_are_normalized_and_smooth() {
        let cfg = enabled_config();
        let vp = landscape_viewport();
        let base = EditorJoystick::base_rect(vp, &cfg);
        let center = base.center();
        let r = base.width() * 0.5;

        let cases = [
            (EguiVec2::new(0.0, -r), Vec3::new(0.0, 0.0, 1.0)),
            (EguiVec2::new(0.0, r), Vec3::new(0.0, 0.0, -1.0)),
            (EguiVec2::new(-r, 0.0), Vec3::new(-1.0, 0.0, 0.0)),
            (EguiVec2::new(r, 0.0), Vec3::new(1.0, 0.0, 0.0)),
            (
                EguiVec2::new(r, -r),
                Vec3::new(
                    std::f32::consts::FRAC_1_SQRT_2,
                    0.0,
                    std::f32::consts::FRAC_1_SQRT_2,
                ),
            ),
            (
                EguiVec2::new(-r * 0.8, r * 0.6),
                Vec3::new(-0.8, 0.0, -0.6),
            ),
        ];

        for (i, (offset, expected)) in cases.iter().enumerate() {
            let mut stick = EditorJoystick::new();
            let id = TouchId(10 + i as u64);
            assert!(stick.handle_touch(id, TouchPhase::Start, center, vp, false, &cfg));
            assert!(stick.handle_touch(id, TouchPhase::Move, center + *offset, vp, false, &cfg));

            let mut mv = Vec3::ZERO;
            for _ in 0..80 {
                mv = stick.update_and_move(1.0 / 60.0, &cfg);
            }
            assert_eq!(mv.y, 0.0);
            assert!((mv - *expected).length() < 1e-3);
            assert!(mv.length() <= 1.0 + 1e-5);
        }
    }

    #[test]
    fn smooth_acceleration_and_immediate_stop_on_release_and_cancel() {
        let cfg = enabled_config();
        let vp = landscape_viewport();
        let base = EditorJoystick::base_rect(vp, &cfg);
        let center = base.center();
        let r = base.width() * 0.5;

        let mut stick = EditorJoystick::new();
        let id = TouchId(1);
        assert!(stick.handle_touch(id, TouchPhase::Start, center, vp, false, &cfg));
        assert!(stick.handle_touch(
            id,
            TouchPhase::Move,
            center + EguiVec2::new(0.0, -r),
            vp,
            false,
            &cfg
        ));

        let v1 = stick.update_and_move(1.0 / 60.0, &cfg);
        let v2 = stick.update_and_move(1.0 / 60.0, &cfg);
        let v3 = stick.update_and_move(1.0 / 60.0, &cfg);
        assert!(v1.z > 0.0 && v1.z < 0.5);
        assert!(v2.z > v1.z && v3.z > v2.z);

        assert!(stick.handle_touch(
            id,
            TouchPhase::End,
            center + EguiVec2::new(0.0, -r),
            vp,
            false,
            &cfg
        ));
        assert!(!stick.is_active());
        assert_eq!(stick.velocity(), Vec2::ZERO);
        assert_eq!(stick.update_and_move(1.0 / 60.0, &cfg), Vec3::ZERO);

        let id2 = TouchId(2);
        assert!(stick.handle_touch(id2, TouchPhase::Start, center, vp, false, &cfg));
        assert!(stick.handle_touch(
            id2,
            TouchPhase::Move,
            center + EguiVec2::new(r, 0.0),
            vp,
            false,
            &cfg
        ));
        let moving = stick.update_and_move(0.05, &cfg);
        assert!(moving.x > 0.2);

        assert!(stick.handle_touch(
            id2,
            TouchPhase::Cancel,
            center + EguiVec2::new(r, 0.0),
            vp,
            false,
            &cfg
        ));
        assert!(!stick.is_active());
        assert_eq!(stick.velocity(), Vec2::ZERO);
        assert_eq!(stick.raw_deflection(), Vec2::ZERO);
        assert_eq!(stick.update_and_move(1.0 / 60.0, &cfg), Vec3::ZERO);
    }

    #[test]
    fn camera_joystick_rotates_camera_and_excludes_touch_look() {
        let cfg = JoystickConfig {
            enabled: true,
            camera_joystick_enabled: true,
            camera_joystick_sensitivity: 1.5,
            ..JoystickConfig::default()
        };
        let vp = landscape_viewport();
        let cam_rect = camera_joystick_rect(vp, &cfg);
        assert!(cam_rect.is_positive());
        assert!(cam_rect.center().x > vp.center().x);

        let mut look = TouchLookController::new();
        assert_eq!(
            look.handle_touch(
                TouchId(50),
                TouchPhase::Start,
                cam_rect.center(),
                vp,
                false,
                1,
                &cfg
            ),
            Vec2::ZERO
        );
        assert!(!look.is_tracking());

        let mut stick = EditorJoystick::new();
        let mut cam = Camera::default();
        let start_yaw = cam.yaw;
        let r = cam_rect.width() * 0.5;
        assert!(stick.handle_touch(
            TouchId(51),
            TouchPhase::Start,
            cam_rect.center(),
            vp,
            false,
            &cfg
        ));
        assert!(stick.handle_touch(
            TouchId(51),
            TouchPhase::Move,
            cam_rect.center() + EguiVec2::new(r, 0.0),
            vp,
            false,
            &cfg
        ));
        assert!(stick.is_camera_active());
        assert!(stick.apply_camera_joystick(&mut cam, 0.05, false, &cfg));
        assert!(cam.yaw < start_yaw);
    }

    #[test]
    fn play_mode_immediately_resets_joystick_and_look() {
        let cfg = enabled_config();
        let vp = landscape_viewport();
        let base = EditorJoystick::base_rect(vp, &cfg);
        let center = base.center();
        let r = base.width() * 0.5;

        let mut stick = EditorJoystick::new();
        let mut look = TouchLookController::new();

        assert!(stick.handle_touch(TouchId(1), TouchPhase::Start, center, vp, false, &cfg));
        assert!(stick.handle_touch(
            TouchId(1),
            TouchPhase::Move,
            center + EguiVec2::new(0.0, -r),
            vp,
            false,
            &cfg
        ));
        assert!(stick.update_and_move(0.05, &cfg).z > 0.2);

        let right_start = Pos2::new(700.0, 260.0);
        assert_eq!(
            look.handle_touch(TouchId(2), TouchPhase::Start, right_start, vp, false, 1, &cfg),
            Vec2::ZERO
        );
        let d = look.handle_touch(
            TouchId(2),
            TouchPhase::Move,
            right_start + EguiVec2::new(24.0, -8.0),
            vp,
            false,
            1,
            &cfg,
        );
        assert!(d.length() > 0.0);
        assert!(look.is_rotating());

        assert!(!stick.is_active_in_editor(true, &cfg));
        assert!(!stick.is_active());
        assert_eq!(stick.velocity(), Vec2::ZERO);
        assert!(!stick.handle_touch(TouchId(3), TouchPhase::Start, center, vp, true, &cfg));

        let play_delta = look.handle_touch(
            TouchId(2),
            TouchPhase::Move,
            right_start + EguiVec2::new(40.0, -8.0),
            vp,
            true,
            1,
            &cfg,
        );
        assert_eq!(play_delta, Vec2::ZERO);
        assert!(!look.is_rotating());
        assert!(!look.is_tracking());
        assert!(!look.consumed_tap());
    }

    #[test]
    fn base_rect_adapts_to_portrait_landscape_and_small_viewports() {
        let cfg = enabled_config();
        let viewports = [
            landscape_viewport(),
            portrait_viewport(),
            Rect::from_min_size(Pos2::new(12.0, 20.0), EguiVec2::new(90.0, 80.0)),
            Rect::from_min_size(Pos2::new(0.0, 0.0), EguiVec2::new(48.0, 48.0)),
        ];

        for vp in viewports {
            let rect = EditorJoystick::base_rect(vp, &cfg);
            assert!(rect.is_positive());
            assert!(rect.min.x >= vp.min.x - 1e-4);
            assert!(rect.min.y >= vp.min.y - 1e-4);
            assert!(rect.max.x <= vp.max.x + 1e-4);
            assert!(rect.max.y <= vp.max.y + 1e-4);
            assert!((rect.width() - rect.height()).abs() < 1e-4);
        }

        let far_cfg = JoystickConfig {
            enabled: true,
            anchor_offset: [5000.0, 5000.0],
            ..JoystickConfig::default()
        };
        let vp = portrait_viewport();
        let clamped_rect = joystick_rect(vp, &far_cfg);
        assert!(clamped_rect.min.x >= vp.min.x && clamped_rect.max.x <= vp.max.x);
        assert!(clamped_rect.min.y >= vp.min.y && clamped_rect.max.y <= vp.max.y);
    }

    #[test]
    fn apply_to_camera_moves_and_rotates_camera() {
        let cfg = enabled_config();
        let vp = landscape_viewport();
        let base = EditorJoystick::base_rect(vp, &cfg);
        let center = base.center();
        let r = base.width() * 0.5;

        let mut cam = Camera::default();
        let start_pos = cam.pos;
        let start_yaw = cam.yaw;

        let mut stick = EditorJoystick::new();
        assert!(stick.handle_touch(TouchId(1), TouchPhase::Start, center, vp, false, &cfg));
        assert!(stick.handle_touch(
            TouchId(1),
            TouchPhase::Move,
            center + EguiVec2::new(0.0, -r),
            vp,
            false,
            &cfg
        ));
        assert!(stick.apply_to_camera(&mut cam, 0.05, 40.0, false, &cfg));
        let moved = cam.pos - start_pos;
        assert!(moved.dot(cam.forward()) > 0.0);

        let look = TouchLookController::new();
        assert!(look.apply_to_camera(&mut cam, Vec2::new(25.0, 0.0)));
        assert!(cam.yaw < start_yaw);
    }

    #[test]
    fn pointer_drag_rejects_sweep_originating_in_viewport() {
        let cfg = enabled_config();
        let vp = landscape_viewport();
        let base = EditorJoystick::base_rect(vp, &cfg);
        let center = base.center();
        let outside = Pos2::new(vp.center().x, vp.center().y);
        assert!(!base.contains(outside));

        let mut stick = EditorJoystick::new();
        assert!(!stick.handle_pointer_drag(
            Some(center),
            true,
            false,
            Some(outside),
            vp,
            false,
            &cfg
        ));
        assert!(!stick.is_active());

        assert!(stick.handle_pointer_drag(
            Some(center),
            true,
            true,
            Some(center),
            vp,
            false,
            &cfg
        ));
        assert!(stick.is_active());
    }
}
