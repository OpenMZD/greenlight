//! Interactive direct-manipulation Maintenance 3D touch-orbit offsets and weighted turntable fling.

use super::super::springs::Spring;
use super::math::{
    CAM_SPRING_D, CAM_SPRING_K, ORBIT_FLING_LAUNCH_DEADBAND_RAD_S, ORBIT_FLING_MAX_PITCH_RAD_S,
    ORBIT_FLING_MAX_YAW_RAD_S, ORBIT_FLING_PITCH_DECAY, ORBIT_FLING_STOP_RAD_S,
    ORBIT_FLING_YAW_DECAY, ORBIT_PITCH_MAX, ORBIT_PITCH_MIN, ORBIT_PITCH_RAD_PER_PX,
    ORBIT_YAW_RAD_PER_PX, POSE_MAINT_OIL, step_linear_spring, wrap_angle_delta,
};

/// Interactive touch-orbit offsets and turntable fling inertia applied strictly on the
/// `Vehicle -> Maintenance` left 3D stage.
#[derive(Debug, Clone, Copy)]
pub(super) struct MaintOrbitState {
    pub(super) yaw: Spring,
    pub(super) pitch: Spring,
    fling_vyaw: f32,
    fling_vpitch: f32,
    context: Option<(u8, bool)>,
}

impl MaintOrbitState {
    pub(super) const fn new() -> Self {
        Self {
            yaw: Spring::new(0.0, CAM_SPRING_K, CAM_SPRING_D),
            pitch: Spring::new(0.0, CAM_SPRING_K, CAM_SPRING_D),
            fling_vyaw: 0.0,
            fling_vpitch: 0.0,
            context: None,
        }
    }

    #[inline]
    pub(super) fn snap_zero(&mut self) {
        self.yaw.snap(0.0);
        self.pitch.snap(0.0);
        self.fling_vyaw = 0.0;
        self.fling_vpitch = 0.0;
        self.context = None;
    }

    #[inline]
    pub(super) fn stop_fling(&mut self) -> bool {
        let was_active = (self.fling_vyaw.is_finite()
            && self.fling_vyaw.abs() >= ORBIT_FLING_STOP_RAD_S)
            || (self.fling_vpitch.is_finite() && self.fling_vpitch.abs() >= ORBIT_FLING_STOP_RAD_S);
        self.fling_vyaw = 0.0;
        self.fling_vpitch = 0.0;
        was_active
    }

    pub(super) fn apply_delta(
        &mut self,
        dx_px: f32,
        dy_px: f32,
        base_pitch: f32,
        row_idx: u8,
        editing: bool,
    ) {
        self.fling_vyaw = 0.0;
        self.fling_vpitch = 0.0;
        let safe_dx = if dx_px.is_finite() { dx_px } else { 0.0 };
        let safe_dy = if dy_px.is_finite() { dy_px } else { 0.0 };
        let cur_yaw = if self.yaw.v.is_finite() {
            self.yaw.v
        } else {
            0.0
        };
        let cur_pitch = if self.pitch.v.is_finite() {
            self.pitch.v
        } else {
            0.0
        };
        let safe_base_pitch = if base_pitch.is_finite() {
            base_pitch.clamp(0.01, 1.54)
        } else {
            POSE_MAINT_OIL.pitch
        };
        // Direct-manipulation turntable sign: dragging right (+dx) decreases yaw so the near
        // surface of the car moves right with the finger; dragging down (+dy) increases pitch so
        // the near surface and roof move downward with the finger.
        let next_yaw = cur_yaw - safe_dx * ORBIT_YAW_RAD_PER_PX;
        let cur_eff_pitch = (safe_base_pitch + cur_pitch).clamp(ORBIT_PITCH_MIN, ORBIT_PITCH_MAX);
        let eff_pitch = (cur_eff_pitch + safe_dy * ORBIT_PITCH_RAD_PER_PX)
            .clamp(ORBIT_PITCH_MIN, ORBIT_PITCH_MAX);
        let next_pitch = eff_pitch - safe_base_pitch;
        self.context = Some((row_idx, editing));
        self.yaw.snap(next_yaw);
        self.pitch.snap(next_pitch);
    }

    pub(super) fn apply_fling(&mut self, vx_px_s: f32, vy_px_s: f32, row_idx: u8, editing: bool) {
        let raw_vyaw = if vx_px_s.is_finite() {
            (-vx_px_s * ORBIT_YAW_RAD_PER_PX)
                .clamp(-ORBIT_FLING_MAX_YAW_RAD_S, ORBIT_FLING_MAX_YAW_RAD_S)
        } else {
            0.0
        };
        let raw_vpitch = if vy_px_s.is_finite() {
            (vy_px_s * ORBIT_PITCH_RAD_PER_PX)
                .clamp(-ORBIT_FLING_MAX_PITCH_RAD_S, ORBIT_FLING_MAX_PITCH_RAD_S)
        } else {
            0.0
        };
        self.fling_vyaw = if raw_vyaw.abs() >= ORBIT_FLING_LAUNCH_DEADBAND_RAD_S {
            raw_vyaw
        } else {
            0.0
        };
        self.fling_vpitch = if raw_vpitch.abs() >= ORBIT_FLING_LAUNCH_DEADBAND_RAD_S {
            raw_vpitch
        } else {
            0.0
        };
        if self.fling_vyaw != 0.0 || self.fling_vpitch != 0.0 {
            self.context = Some((row_idx, editing));
        }
    }

    pub(super) fn step(&mut self, dt: f32, ctx: Option<(u8, bool)>, base_pitch: f32, is_rev: bool) {
        if is_rev {
            self.snap_zero();
            return;
        }
        if !self.fling_vyaw.is_finite() {
            self.fling_vyaw = 0.0;
        }
        if !self.fling_vpitch.is_finite() {
            self.fling_vpitch = 0.0;
        }
        if ctx != self.context {
            self.fling_vyaw = 0.0;
            self.fling_vpitch = 0.0;
            // Preserve the exact visual angle modulo 2*PI while unwinding via the shortest arc.
            self.yaw.v = wrap_angle_delta(self.yaw.v);
            self.yaw.target = 0.0;
            self.pitch.target = 0.0;
            self.context = ctx;
        } else if self.fling_vyaw.abs() >= ORBIT_FLING_STOP_RAD_S
            || self.fling_vpitch.abs() >= ORBIT_FLING_STOP_RAD_S
        {
            self.step_fling_coast(dt, base_pitch);
            return;
        }

        let yaw_t = self.yaw.target;
        let pitch_t = self.pitch.target;
        step_linear_spring(&mut self.yaw, yaw_t, dt, 0.0);
        step_linear_spring(&mut self.pitch, pitch_t, dt, 0.0);
        if self.yaw.target == 0.0 && self.yaw.v.abs() < 1e-4 && self.yaw.vel.abs() < 1e-4 {
            self.yaw.snap(0.0);
        }
        if self.pitch.target == 0.0 && self.pitch.v.abs() < 1e-4 && self.pitch.vel.abs() < 1e-4 {
            self.pitch.snap(0.0);
        }
    }

    fn step_fling_coast(&mut self, dt: f32, base_pitch: f32) {
        if dt <= 0.0 {
            return;
        }
        let cur_yaw = if self.yaw.v.is_finite() {
            self.yaw.v
        } else {
            0.0
        };
        self.yaw.snap(cur_yaw + self.fling_vyaw * dt);

        let safe_base_pitch = if base_pitch.is_finite() {
            base_pitch.clamp(0.01, 1.54)
        } else {
            POSE_MAINT_OIL.pitch
        };
        let cur_pitch = if self.pitch.v.is_finite() {
            self.pitch.v
        } else {
            0.0
        };
        let cur_eff = (safe_base_pitch + cur_pitch).clamp(ORBIT_PITCH_MIN, ORBIT_PITCH_MAX);
        let raw_eff = cur_eff + self.fling_vpitch * dt;
        let clamped_eff = raw_eff.clamp(ORBIT_PITCH_MIN, ORBIT_PITCH_MAX);
        if (clamped_eff - raw_eff).abs() > 1e-6 {
            self.fling_vpitch = 0.0;
        }
        self.pitch.snap(clamped_eff - safe_base_pitch);

        self.fling_vyaw *= (-ORBIT_FLING_YAW_DECAY * dt).exp();
        self.fling_vpitch *= (-ORBIT_FLING_PITCH_DECAY * dt).exp();
        if self.fling_vyaw.abs() < ORBIT_FLING_STOP_RAD_S {
            self.fling_vyaw = 0.0;
        }
        if self.fling_vpitch.abs() < ORBIT_FLING_STOP_RAD_S {
            self.fling_vpitch = 0.0;
        }
    }
}
