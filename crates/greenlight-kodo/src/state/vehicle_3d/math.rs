//! 3D vehicle camera presets, modular angle wrapping, exponential optical ramps, and spring helpers.

use core::f32::consts::{FRAC_PI_2, PI, TAU};

use super::super::springs::Spring;

/// Inactive sentinel for `Vehicle3dFrame::scan_z` (GLSL checks `u_scanZ > -50.0`).
pub const VEHICLE_3D_SCAN_INACTIVE_Z: f32 = -99.0;
/// Nose-to-tail diagnostic scan Z start coordinate in canonical meters (`+Z` = nose, well beyond
/// the `+2.23 m` front bumper so the Gaussian pulse rolls in invisibly).
pub const VEHICLE_3D_SCAN_Z_START: f32 = 3.8;
/// Nose-to-tail diagnostic scan Z end coordinate in canonical meters (`-Z` = tail, well past
/// the `-2.23 m` rear bumper so the pulse fades completely off before wrapping).
pub const VEHICLE_3D_SCAN_Z_END: f32 = -3.8;
/// Kodo ice-cyan RGB for continuous `Maintenance -> Scheduled` diagnostic scan.
pub const VEHICLE_3D_SCAN_CYAN_RGB: [f32; 3] = [0.34, 0.80, 1.0];
/// Emerald RGB for one-shot Maintenance reset confirmation light pulse.
pub const VEHICLE_3D_SCAN_EMERALD_RGB: [f32; 3] = [0.43, 0.91, 0.72];

/// Gentle showcase wheel spin rate (`rad/s`) on `Maintenance -> Tires`.
pub const VEHICLE_3D_TIRES_SPIN_RAD_S: f32 = 0.85;
/// Diagnostic scan sweep rate (`m/s`) across the `7.6 m` scan span (~3.6 s cycle) on
/// `Maintenance -> Scheduled`.
pub(super) const VEHICLE_3D_SCAN_SPEED_MPS: f32 = 2.10;

/// Maintenance 3D touch-orbit horizontal yaw sensitivity (`rad/px`, unrestricted 360 deg).
pub(super) const ORBIT_YAW_RAD_PER_PX: f32 = 0.011;
/// Maintenance 3D touch-orbit vertical pitch sensitivity (`rad/px`).
pub(super) const ORBIT_PITCH_RAD_PER_PX: f32 = 0.008;
/// Effective Maintenance 3D pitch floor during touch orbit (`rad`).
pub(super) const ORBIT_PITCH_MIN: f32 = 0.08;
/// Effective Maintenance 3D pitch ceiling during touch orbit (`rad`).
pub(super) const ORBIT_PITCH_MAX: f32 = 1.48;
/// Maximum horizontal turntable fling velocity (`rad/s`).
pub(super) const ORBIT_FLING_MAX_YAW_RAD_S: f32 = 14.0;
/// Maximum vertical pitch fling velocity (`rad/s`).
pub(super) const ORBIT_FLING_MAX_PITCH_RAD_S: f32 = 5.0;
/// Minimum release velocity (`rad/s`) required to launch a turntable fling.
pub(super) const ORBIT_FLING_LAUNCH_DEADBAND_RAD_S: f32 = 0.08;
/// Velocity floor (`rad/s`) below which exponential fling coast snaps to rest.
pub(super) const ORBIT_FLING_STOP_RAD_S: f32 = 0.02;
/// Exponential horizontal turntable fling friction (`s^-1`).
pub(super) const ORBIT_FLING_YAW_DECAY: f32 = 3.2;
/// Exponential vertical pitch fling friction (`s^-1`).
pub(super) const ORBIT_FLING_PITCH_DECAY: f32 = 5.5;

/// Exponential ramp time constant for headlights / fogs / taillights (`3 * tau ~ 180 ms` to 95%).
pub(super) const LAMP_OPTICAL_TAU_S: f32 = 0.060;
/// Exponential ramp time constant for brake lamps / CHMSL (`3 * tau ~ 70 ms` to 95%).
pub(super) const BRAKE_OPTICAL_TAU_S: f32 = 0.023;
/// Exponential ramp time constant for Mode B Ghost <-> Solid Vehicle cross-morph.
pub(super) const GHOST_RAMP_TAU_S: f32 = 0.090;
/// Exponential ramp time constant for Maintenance / i-ELOOP highlight glows.
pub(super) const GLOW_RAMP_TAU_S: f32 = 0.110;

/// Critically-damped camera spring constants (`zeta ~ 1.00`, zero overshoot).
pub(super) const CAM_SPRING_K: f32 = 56.0;
pub(super) const CAM_SPRING_D: f32 = 15.0;
/// Critically-damped visibility spring constants (`zeta ~ 1.01`, clean fade).
pub(super) const ALPHA_SPRING_K: f32 = 80.0;
pub(super) const ALPHA_SPRING_D: f32 = 18.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Vehicle3dPose {
    pub(super) yaw: f32,
    pub(super) pitch: f32,
    pub(super) dist: f32,
    pub(super) cx: f32,
    pub(super) cy: f32,
    pub(super) fov: f32,
}

/// Home Stop 3 Mode B Horizon Ghost pose.
pub(super) const POSE_HOME: Vehicle3dPose = Vehicle3dPose {
    yaw: 0.72,
    pitch: 0.13,
    dist: 5.95,
    cx: 400.0,
    cy: 182.0,
    fov: 620.0,
};

/// `Vehicle -> i-ELOOP` strictly locked calm side-profile schematic pose.
pub(super) const POSE_IELOOP: Vehicle3dPose = Vehicle3dPose {
    yaw: FRAC_PI_2,
    pitch: 0.025,
    dist: 5.45,
    cx: 400.0,
    cy: 244.0,
    fov: 680.0,
};

/// `Vehicle -> Maintenance` Row 0 (`Oil Change`) pose, calibrated so the projected silhouette
/// midpoint centers on `x = 172.0` (exact midpoint of `0..344`).
pub(super) const POSE_MAINT_OIL: Vehicle3dPose = Vehicle3dPose {
    yaw: 2.74,
    pitch: 1.06,
    dist: 8.65,
    cx: 162.4,
    cy: 266.0,
    fov: 640.0,
};

/// `Vehicle -> Maintenance` Row 1 (`Tire Rotation`) pose, calibrated to center silhouette at `172.0`.
pub(super) const POSE_MAINT_TIRES: Vehicle3dPose = Vehicle3dPose {
    yaw: 2.40,
    pitch: 0.42,
    dist: 8.55,
    cx: 154.9,
    cy: 274.0,
    fov: 640.0,
};

/// `Vehicle -> Maintenance` Row 2 (`Scheduled`) top-down diagnostic pose, centered at `172.0`.
pub(super) const POSE_MAINT_SCHEDULED: Vehicle3dPose = Vehicle3dPose {
    yaw: PI,
    pitch: 1.48,
    dist: 8.80,
    cx: 172.0,
    cy: 266.0,
    fov: 640.0,
};

/// `Vehicle -> Maintenance` Row 3 (`Warnings`) rear-three-quarter pose, centered at `172.0`.
pub(super) const POSE_MAINT_WARNINGS: Vehicle3dPose = Vehicle3dPose {
    yaw: 2.58,
    pitch: 0.34,
    dist: 8.35,
    cx: 152.6,
    cy: 274.0,
    fov: 640.0,
};

/// `Vehicle -> Economy` recede pose while `car_alpha -> 0.0` from solid Vehicle tabs.
pub(super) const POSE_ECONOMY: Vehicle3dPose = Vehicle3dPose {
    yaw: PI,
    pitch: 0.28,
    dist: 10.6,
    cx: 400.0,
    cy: 260.0,
    fov: 620.0,
};

/// Wrap an angular difference `(target - current)` into `(-PI, PI]` so yaw transitions always
/// follow the shortest modular arc and never spin the long way around.
#[inline]
pub fn wrap_angle_delta(delta: f32) -> f32 {
    if !delta.is_finite() {
        return 0.0;
    }
    let mut d = (delta + PI).rem_euclid(TAU) - PI;
    if d <= -PI {
        d += TAU;
    }
    d
}

/// Time-step-invariant exponential ramp toward `target` with settling time constant `tau_s`,
/// safely ignoring non-finite inputs.
#[inline]
pub fn exp_ramp(cur: f32, target: f32, tau_s: f32, dt: f32) -> f32 {
    let safe_target = if target.is_finite() { target } else { 0.0 };
    if !cur.is_finite() {
        return safe_target;
    }
    if !dt.is_finite() || dt <= 0.0 {
        return cur;
    }
    if !tau_s.is_finite() || tau_s <= 1e-6 {
        return safe_target;
    }
    let alpha = 1.0 - (-dt / tau_s).exp();
    let next = cur + (safe_target - cur) * alpha;
    if !next.is_finite() || (safe_target - next).abs() < 1e-4 {
        safe_target
    } else {
        next
    }
}

pub(super) fn sanitize_spring(s: &mut Spring, fallback: f32) {
    if !s.v.is_finite() {
        s.v = fallback;
        s.vel = 0.0;
    }
    if !s.vel.is_finite() {
        s.vel = 0.0;
    }
    if !s.target.is_finite() {
        s.target = fallback;
    }
}

pub(super) fn step_linear_spring(s: &mut Spring, target: f32, dt: f32, fallback: f32) {
    sanitize_spring(s, fallback);
    if target.is_finite() {
        s.target = target;
    }
    if dt <= 0.0 {
        return;
    }
    let f = (s.target - s.v) * s.k;
    s.vel = (s.vel + f * dt) * (-s.d * dt).exp();
    s.v += s.vel * dt;
    if !s.v.is_finite() || !s.vel.is_finite() {
        s.snap(s.target);
    }
}

pub(super) fn step_angle_spring(s: &mut Spring, target: f32, dt: f32, fallback: f32) {
    sanitize_spring(s, fallback);
    let safe_target = if target.is_finite() {
        target.rem_euclid(TAU)
    } else {
        fallback.rem_euclid(TAU)
    };
    s.target = safe_target;
    if dt <= 0.0 {
        return;
    }
    let err = wrap_angle_delta(safe_target - s.v);
    let f = err * s.k;
    s.vel = (s.vel + f * dt) * (-s.d * dt).exp();
    s.v = (s.v + s.vel * dt).rem_euclid(TAU);
    if !s.v.is_finite() || !s.vel.is_finite() {
        s.snap(safe_target);
    }
}
