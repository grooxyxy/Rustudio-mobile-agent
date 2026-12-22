//! Editor camera: fly (WASD + right-drag look) and orbit (around a focus point).

use egui::{Pos2, Rect};
use glam::{Mat3, Mat4, Vec2, Vec3, Vec4};

use crate::math::Ray;
use crate::mech;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraMode {
    Fly,
    Orbit,
}

#[derive(Debug, Clone)]
pub struct Camera {
    pub pos: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub fov_deg: f32,
    /// The point orbit mode circles and zoom aims at.
    pub focus: Vec3,
    pub mode: CameraMode,
    /// A game's Camera.CFrame rotation (Play), roll included; used only
    /// while it still looks where yaw / pitch do, so anything that turns
    /// the camera by yaw / pitch drops it. Without it a view straight
    /// down came out turned 180° (pitch −π/2 has cos < 0 in f32).
    pub basis: Option<Mat3>,
    /// A game Camera's orthographic projection (ProjectionType Orthographic):
    /// OrthographicSize and OrthographicMode (0 Vertical, 1 Horizontal,
    /// 2 Diagonal, 3 MaxAxis), and ViewStretch (Studio with
    /// SupportOrthoCameraApi on: checks/parity/world.md).
    pub ortho: Option<(f32, u32)>,
    pub stretch: f32,
    pub view_transition: Option<(glam::Quat, glam::Quat, f32, f32)>,
    pub ndc_offset: Vec2,
    pub target_ndc_offset: Vec2,
    pub focus_transition: Option<(Vec3, Vec3, Vec3, Vec3, f32)>,
}

impl Default for Camera {
    fn default() -> Self {
        let pos = Vec3::from(mech::START_CAMERA_POS);
        let pitch = mech::START_CAMERA_PITCH_DEG.to_radians();
        let mut c = Camera {
            pos,
            yaw: 0.0,
            pitch,
            fov_deg: mech::FOV_DEG,
            focus: Vec3::ZERO,
            mode: CameraMode::Fly,
            basis: None,
            ortho: None,
            stretch: 1.0,
            view_transition: None,
            ndc_offset: Vec2::ZERO,
            target_ndc_offset: Vec2::ZERO,
            focus_transition: None,
        };
        c.focus = c.pos + c.forward() * pos.length();
        c
    }
}

impl Camera {
    /// Snap around the current focus without changing the orbit distance or lens.
    pub fn select_view(&mut self, direction: Vec3) {
        self.view_transition = None;
        let distance = self.pos.distance(self.focus).max(0.1);
        let back = direction.normalize();
        let up = if back.y.abs() > 0.99 { -Vec3::Z } else { Vec3::Y };
        let right = up.cross(back).normalize();
        self.pos = self.focus + back * distance;
        self.set_rotation(Mat3::from_cols(right, back.cross(right), back));
    }

    pub fn animate_view(&mut self, direction: Vec3) {
        let start = glam::Quat::from_mat3(&Mat3::from_cols(self.right(), self.up(), -self.forward()));
        let mut target = self.clone();
        target.select_view(direction);
        let end = glam::Quat::from_mat3(&target.basis.unwrap());
        self.view_transition = Some((start, end, 0.0, self.pos.distance(self.focus)));
    }

    pub fn animate_focus(&mut self, center: Vec3, radius: f32) {
        let dist = (radius.max(1.0) * mech::FOCUS_DISTANCE_FACTOR)
            / (self.fov_deg.to_radians() * 0.5).tan();
        let end_focus = center;
        let end_pos = center - self.forward() * dist;
        self.focus_transition = Some((self.pos, end_pos, self.focus, end_focus, 0.0));
    }

    pub fn tick(&mut self, dt: f32) -> bool {
        self.advance_view(dt)
    }

    pub fn advance_view(&mut self, dt: f32) -> bool {
        let mut moved = false;
        if let Some((start, end, time, distance)) = self.view_transition {
            let time = (time + dt / 0.2).min(1.0);
            let t = time * time * (3.0 - 2.0 * time);
            let rot = Mat3::from_quat(start.slerp(end, t));
            self.set_rotation(rot);
            self.pos = self.focus + rot.z_axis * distance;
            self.view_transition = (time < 1.0).then_some((start, end, time, distance));
            moved = true;
        }
        if let Some((start_pos, end_pos, start_focus, end_focus, time)) = self.focus_transition {
            let time = (time + dt / 0.24).min(1.0);
            let t = time * time * (3.0 - 2.0 * time);
            self.pos = start_pos.lerp(end_pos, t);
            self.focus = start_focus.lerp(end_focus, t);
            self.focus_transition = (time < 1.0).then_some((start_pos, end_pos, start_focus, end_focus, time));
            moved = true;
        }
        let diff = self.target_ndc_offset - self.ndc_offset;
        if diff.length_squared() > 1e-6 {
            let alpha = (1.0 - (-dt.max(0.0) * 14.0).exp()).clamp(0.0, 1.0);
            self.ndc_offset = self.ndc_offset.lerp(self.target_ndc_offset, alpha);
            if (self.target_ndc_offset - self.ndc_offset).length_squared() <= 1e-6 {
                self.ndc_offset = self.target_ndc_offset;
            }
            moved = true;
        }
        moved
    }

    fn forward_yp(&self) -> Vec3 {
        Vec3::new(
            -self.yaw.sin() * self.pitch.cos(),
            self.pitch.sin(),
            -self.yaw.cos() * self.pitch.cos(),
        )
    }

    /// The game camera's rotation while it still agrees with yaw / pitch.
    fn game_basis(&self) -> Option<Mat3> {
        self.basis
            .filter(|b| (-b.z_axis - self.forward_yp()).length() < 1e-3)
    }

    /// Sets the view from a rotation (Camera.CFrame in Play), keeping yaw /
    /// pitch in step for everything that reads them.
    pub fn set_rotation(&mut self, rot: Mat3) {
        let look = -rot.z_axis;
        self.pitch = look.y.clamp(-1.0, 1.0).asin();
        self.yaw = (-look.x).atan2(-look.z);
        self.basis = Some(rot);
    }

    pub fn forward(&self) -> Vec3 {
        match self.game_basis() {
            Some(b) => -b.z_axis,
            None => self.forward_yp(),
        }
    }

    pub fn right(&self) -> Vec3 {
        match self.game_basis() {
            Some(b) => b.x_axis,
            None => self.forward().cross(Vec3::Y).normalize_or(Vec3::X),
        }
    }

    pub fn up(&self) -> Vec3 {
        self.right().cross(self.forward())
    }

    pub fn view(&self) -> Mat4 {
        self.view_at(self.pos)
    }

    fn view_at(&self, pos: Vec3) -> Mat4 {
        match self.game_basis() {
            Some(b) => Mat4::look_to_rh(pos, -b.z_axis, b.y_axis),
            None => Mat4::look_to_rh(pos, self.forward(), Vec3::Y),
        }
    }

    /// The inverse of `view_proj` with the camera at the origin, inverted in
    /// f64: what the shader rebuilds view directions from (the sky, ray_dir).
    /// The camera's translation inside an f32 inverse costs the sky its
    /// direction far from the origin: 0.3° of wobble at 1000 studs, 6° at
    /// 20000, so the skybox jittered as the camera moved.
    pub fn inv_view_proj_rel(&self, rect: Rect) -> Mat4 {
        let proj = self.proj(rect.width() / rect.height().max(1.0));
        (proj.as_dmat4() * self.view_at(Vec3::ZERO).as_dmat4())
            .inverse()
            .as_mat4()
    }

    /// Half the orthographic view's width and height (studs): Studio sizes
    /// the height (Vertical), width (Horizontal), diagonal or larger side
    /// (MaxAxis) by OrthographicSize; ViewStretch widens it.
    fn ortho_half(&self, aspect: f32) -> Option<(f32, f32)> {
        let (size, mode) = self.ortho?;
        let a = aspect.max(0.01);
        let s = size * 0.5;
        let h = match mode {
            1 => s / a,
            2 => s / (1.0 + a * a).sqrt(),
            3 if a >= 1.0 => s / a,
            _ => s,
        };
        Some((h * a * self.stretch.max(1e-3), h))
    }

    pub fn proj(&self, aspect: f32) -> Mat4 {
        let base = if let Some((w, h)) = self.ortho_half(aspect) {
            Mat4::orthographic_rh(-w, w, -h, h, 0.0, mech::FAR)
        } else {
            Mat4::perspective_rh(
                self.fov_deg.to_radians(),
                aspect.max(0.01),
                mech::NEAR,
                mech::FAR,
            )
        };
        if self.ndc_offset != Vec2::ZERO {
            Mat4::from_translation(Vec3::new(self.ndc_offset.x, self.ndc_offset.y, 0.0)) * base
        } else {
            base
        }
    }

    pub fn view_proj(&self, rect: Rect) -> Mat4 {
        self.proj(rect.width() / rect.height().max(1.0)) * self.view()
    }

    /// What the GPU draws with: reverse-Z (near = 1, infinitely far = 0),
    /// which keeps depth precise far away and stops distant flicker.
    pub fn view_proj_reverse_z(&self, rect: Rect) -> Mat4 {
        let aspect = (rect.width() / rect.height().max(1.0)).max(0.01);
        let base = if let Some((w, h)) = self.ortho_half(aspect) {
            Mat4::orthographic_rh(-w, w, -h, h, mech::FAR, 0.0)
        } else {
            Mat4::perspective_infinite_reverse_rh(self.fov_deg.to_radians(), aspect, mech::NEAR)
        };
        let proj = if self.ndc_offset != Vec2::ZERO {
            Mat4::from_translation(Vec3::new(self.ndc_offset.x, self.ndc_offset.y, 0.0)) * base
        } else {
            base
        };
        proj * self.view()
    }

    pub fn focus_distance(&self) -> f32 {
        (self.focus - self.pos).length().max(1.0)
    }

    /// Mouse look (fly) or orbit around the focus point. Dragging right turns
    /// the view right; dragging down tilts it down.
    pub fn rotate(&mut self, dx: f32, dy: f32) {
        self.focus_transition = None;
        let d = mech::LOOK_DEG_PER_PX.to_radians();
        let dist = self.focus_distance();
        // forward = (-sin yaw, _, -cos yaw): turning right (toward +right) needs yaw to decrease.
        self.yaw -= dx * d;
        self.pitch = (self.pitch - dy * d).clamp(-1.55, 1.55);
        match self.mode {
            CameraMode::Fly => self.focus = self.pos + self.forward() * dist,
            CameraMode::Orbit => self.pos = self.focus - self.forward() * dist,
        }
    }

    pub fn orbit(&mut self, dx: f32, dy: f32) {
        let mode = self.mode;
        self.mode = CameraMode::Orbit;
        self.rotate(dx, dy);
        self.mode = mode;
    }

    pub fn pan(&mut self, dx: f32, dy: f32) {
        self.focus_transition = None;
        // Studio Settings > Camera > Pan Speed scales it (default 1).
        let k = self.focus_distance() * mech::PAN_FRACTION_PER_PX * crate::studio_settings::camera_pan_speed();
        let delta = -self.right() * dx * k + self.up() * dy * k;
        self.pos += delta;
        self.focus += delta;
    }

    /// Wheel zoom, Studio's rule:
    /// each notch moves the camera and its focus point together by
    /// "Camera Mouse Wheel Speed" (15) studs, or "Camera Shift Speed" (0.2)
    /// with Shift held, along the cursor ray when "Zoom to Mouse Position"
    /// is on, else straight ahead. No slow-down near what's under the cursor:
    /// the camera can pass through it. The view direction stays.
    pub fn zoom_toward(&mut self, dir: Vec3, notches: f32, shift: bool) {
        self.focus_transition = None;
        // Studio Settings > Camera: Scroll Speed, Shift Speed, Scroll
        // Towards Cursor Position (src/studio_settings.rs).
        let speed = if shift {
            crate::studio_settings::camera_shift_speed()
        } else {
            crate::studio_settings::camera_scroll_speed()
        };
        let dir = if crate::studio_settings::camera_zoom_to_mouse() {
            dir
        } else {
            self.forward()
        };
        let delta = dir * speed * notches;
        self.pos += delta;
        self.focus += delta;
    }

    /// WASD/QE movement in camera space; `dir` is (right, up, forward);
    /// `boost` is the acceleration multiplier from holding the keys.
    pub fn fly(&mut self, dir: Vec3, dt: f32, slow: bool, boost: f32) {
        if dir == Vec3::ZERO {
            return;
        }
        self.focus_transition = None;
        // Studio Settings > Camera > Camera Speed / Shift Speed.
        let speed = crate::studio_settings::fly_speed()
            * boost
            * if slow { crate::studio_settings::camera_shift_speed() } else { 1.0 };
        // Studio (Studio, then Studio): the key vector (A/D x, Q/E
        // y, W/S z) is normalised, then multiplied by all three columns of
        // the camera's rotation (, the look column
        // negated by the sign mask): Q / E go along the
        // camera's own up axis, not the world's.
        let key = dir.normalize_or_zero();
        let delta = (self.right() * key.x + self.up() * key.y + self.forward() * key.z)
            * speed
            * dt;
        self.pos += delta;
        self.focus += delta;
    }

    /// Frames a bounding sphere.
    pub fn frame(&mut self, center: Vec3, radius: f32) {
        self.focus_transition = None;
        let dist = (radius.max(1.0) * mech::FOCUS_DISTANCE_FACTOR)
            / (self.fov_deg.to_radians() * 0.5).tan();
        self.focus = center;
        self.pos = center - self.forward() * dist;
    }

    pub fn ray(&self, rect: Rect, p: Pos2) -> Ray {
        let ndc_x = (p.x - rect.min.x) / rect.width() * 2.0 - 1.0;
        let ndc_y = 1.0 - (p.y - rect.min.y) / rect.height() * 2.0;
        let inv = self.view_proj(rect).inverse();
        let near = inv * Vec4::new(ndc_x, ndc_y, 0.0, 1.0);
        let far = inv * Vec4::new(ndc_x, ndc_y, 1.0, 1.0);
        let near = near.truncate() / near.w;
        let far = far.truncate() / far.w;
        if self.ortho.is_some() {
            // Parallel rays from the camera plane.
            return Ray { origin: near, dir: self.forward() };
        }
        Ray {
            origin: self.pos,
            dir: (far - near).normalize_or(self.forward()),
        }
    }

    pub fn project(&self, rect: Rect, world: Vec3) -> Option<Pos2> {
        let clip = self.view_proj(rect) * world.extend(1.0);
        if clip.w <= 1e-4 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        Some(Pos2::new(
            rect.min.x + (ndc.x + 1.0) * 0.5 * rect.width(),
            rect.min.y + (1.0 - ndc.y) * 0.5 * rect.height(),
        ))
    }

    /// World units per screen pixel at a point (to keep gizmos a fixed size).
    pub fn world_per_px(&self, rect: Rect, at: Vec3) -> f32 {
        if let Some((_, h)) = self.ortho_half(rect.width() / rect.height().max(1.0)) {
            return 2.0 * h / rect.height().max(1.0);
        }
        let dist = (at - self.pos).dot(self.forward()).max(0.1);
        2.0 * dist * (self.fov_deg.to_radians() * 0.5).tan() / rect.height().max(1.0)
    }
}

#[cfg(test)]
mod view_selector_tests {
    use super::*;
    #[test]
    fn all_six_views_preserve_focus_distance_and_have_finite_projection() {
        let mut cam = Camera::default();
        cam.focus = Vec3::new(12.0, 8.0, -4.0);
        let focus = cam.focus;
        let distance = cam.pos.distance(focus);
        for direction in [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y, Vec3::Z, -Vec3::Z] {
            cam.select_view(direction);
            assert!((cam.forward() + direction).length() < 1e-5);
            assert!((cam.pos.distance(focus) - distance).abs() < 1e-4);
            assert_eq!(cam.focus, focus);
            assert!(cam.view().is_finite());
            assert!(cam.view().transform_point3(focus).truncate().length() < 1e-4);
        }
    }

    #[test]
    fn ndc_offset_shifts_projection_and_smooth_transitions_converge() {
        let mut cam = Camera::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::Vec2::new(1000.0, 600.0));
        cam.frame(Vec3::ZERO, 4.0);
        let p0 = cam.project(rect, Vec3::ZERO).unwrap();
        cam.ndc_offset = Vec2::new(0.5, 0.0);
        let p1 = cam.project(rect, Vec3::ZERO).unwrap();
        assert!((p1.x - (p0.x + 250.0)).abs() < 1.0);
        let ray = cam.ray(rect, p1);
        let to_origin = (Vec3::ZERO - ray.origin).normalize();
        assert!(ray.dir.dot(to_origin) > 0.9999);
        cam.target_ndc_offset = Vec2::new(0.25, -0.1);
        cam.animate_focus(Vec3::new(10.0, 2.0, -3.0), 5.0);
        for _ in 0..60 {
            cam.tick(1.0 / 60.0);
        }
        assert!((cam.ndc_offset - cam.target_ndc_offset).length() < 1e-3);
        assert!((cam.focus - Vec3::new(10.0, 2.0, -3.0)).length() < 1e-3);
    }
}
