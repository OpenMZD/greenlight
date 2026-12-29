//! Spring-driven 3D Vehicle camera rig, Mode B Horizon Ghost blend, live exterior lamp optical
//! ramps, and Maintenance diagnostic / reset scan-wave choreography (`Vehicle3dFrame`).

use core::f32::consts::{FRAC_PI_2, PI, TAU};

use super::springs::Spring;
use super::vehicle::{ExteriorLampTargets, ieloop_visual_wheel_omega};

/// Inactive sentinel for `Vehicle3dFrame::scan_z` (GLSL checks `u_scanZ > -50.0`).
pub const VEHICLE_3D_SCAN_INACTIVE_Z: f32 = -99.0;
/// Nose-to-tail diagnostic scan Z start coordinate in canonical meters (`+Z` = nose).
pub const VEHICLE_3D_SCAN_Z_START: f32 = 2.4;
/// Nose-to-tail diagnostic scan Z end coordinate in canonical meters (`-Z` = tail).
pub const VEHICLE_3D_SCAN_Z_END: f32 = -2.4;
/// Kodo ice-cyan RGB for continuous `Maintenance -> Scheduled` diagnostic scan.
pub const VEHICLE_3D_SCAN_CYAN_RGB: [f32; 3] = [0.34, 0.80, 1.0];
/// Emerald RGB for one-shot Maintenance reset confirmation light pulse.
pub const VEHICLE_3D_SCAN_EMERALD_RGB: [f32; 3] = [0.43, 0.91, 0.72];

/// Gentle showcase wheel spin rate (`rad/s`) on `Maintenance -> Tires`.
pub const VEHICLE_3D_TIRES_SPIN_RAD_S: f32 = 0.85;
/// Diagnostic scan sweep rate (`m/s`) across the `4.8 m` chassis length on `Maintenance -> Scheduled`.
const VEHICLE_3D_SCAN_SPEED_MPS: f32 = 1.40;

/// Exponential ramp time constant for headlights / fogs / taillights (`3 * tau ~ 180 ms` to 95%).
const LAMP_OPTICAL_TAU_S: f32 = 0.060;
/// Exponential ramp time constant for brake lamps / CHMSL (`3 * tau ~ 70 ms` to 95%).
const BRAKE_OPTICAL_TAU_S: f32 = 0.023;
/// Exponential ramp time constant for Mode B Ghost <-> Solid Vehicle cross-morph.
const GHOST_RAMP_TAU_S: f32 = 0.090;
/// Exponential ramp time constant for Maintenance / i-ELOOP highlight glows.
const GLOW_RAMP_TAU_S: f32 = 0.110;

/// Critically-damped camera spring constants (`zeta ~ 1.00`, zero overshoot).
const CAM_SPRING_K: f32 = 56.0;
const CAM_SPRING_D: f32 = 15.0;
/// Critically-damped visibility spring constants (`zeta ~ 1.01`, clean fade).
const ALPHA_SPRING_K: f32 = 80.0;
const ALPHA_SPRING_D: f32 = 18.0;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Vehicle3dPose {
    yaw: f32,
    pitch: f32,
    dist: f32,
    cx: f32,
    cy: f32,
    fov: f32,
}

/// Home Stop 3 Mode B Horizon Ghost pose.
const POSE_HOME: Vehicle3dPose = Vehicle3dPose {
    yaw: 0.72,
    pitch: 0.13,
    dist: 5.95,
    cx: 400.0,
    cy: 182.0,
    fov: 620.0,
};

/// `Vehicle -> i-ELOOP` strictly locked calm side-profile schematic pose.
const POSE_IELOOP: Vehicle3dPose = Vehicle3dPose {
    yaw: FRAC_PI_2,
    pitch: 0.025,
    dist: 5.45,
    cx: 400.0,
    cy: 244.0,
    fov: 680.0,
};

/// `Vehicle -> Maintenance` Row 0 (`Oil Change`) pose.
const POSE_MAINT_OIL: Vehicle3dPose = Vehicle3dPose {
    yaw: 2.74,
    pitch: 1.06,
    dist: 8.65,
    cx: 180.0,
    cy: 266.0,
    fov: 640.0,
};

/// `Vehicle -> Maintenance` Row 1 (`Tire Rotation`) pose.
const POSE_MAINT_TIRES: Vehicle3dPose = Vehicle3dPose {
    yaw: 2.40,
    pitch: 0.42,
    dist: 8.55,
    cx: 182.0,
    cy: 274.0,
    fov: 640.0,
};

/// `Vehicle -> Maintenance` Row 2 (`Scheduled`) top-down diagnostic pose.
const POSE_MAINT_SCHEDULED: Vehicle3dPose = Vehicle3dPose {
    yaw: PI,
    pitch: 1.48,
    dist: 8.80,
    cx: 178.0,
    cy: 266.0,
    fov: 640.0,
};

/// `Vehicle -> Maintenance` Row 3 (`Warnings`) rear-three-quarter pose.
const POSE_MAINT_WARNINGS: Vehicle3dPose = Vehicle3dPose {
    yaw: 2.58,
    pitch: 0.34,
    dist: 8.35,
    cx: 180.0,
    cy: 274.0,
    fov: 640.0,
};

/// `Vehicle -> Economy` recede pose while `car_alpha -> 0.0`.
const POSE_ECONOMY: Vehicle3dPose = Vehicle3dPose {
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

fn sanitize_spring(s: &mut Spring, fallback: f32) {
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

fn step_linear_spring(s: &mut Spring, target: f32, dt: f32, fallback: f32) {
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

fn step_angle_spring(s: &mut Spring, target: f32, dt: f32, fallback: f32) {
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

/// Zero-allocation per-frame 3D vehicle camera, Mode B Horizon Ghost, exterior lamp,
/// and Maintenance diagnostic scan-wave snapshot exposed on [`super::KodoFrameState`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vehicle3dFrame {
    pub yaw: f32,
    pub pitch: f32,
    pub dist: f32,
    pub cx: f32,
    pub cy: f32,
    pub fov: f32,
    /// Vehicle visibility alpha (`0.0..=1.0`; unconditionally `0.0` at `0 ms` during Reverse).
    pub car_alpha: f32,
    /// Mode B Horizon Ghost blend (`1.0` = subtle Home Fresnel silhouette, `0.0` = solid Vehicle).
    pub ghost: f32,
    /// GPU wheel spin angle in radians (`0..TAU`).
    pub wheel_angle: f32,
    /// Smoothed exterior headlight intensity (`0.0` off, `1.0` low beam, `1.55` high beam).
    pub headlight: f32,
    /// Smoothed front fog lamp intensity (`0.0..=1.0`).
    pub fog: f32,
    /// Smoothed parking / taillight intensity (`0.0..=1.0`).
    pub taillight: f32,
    /// Smoothed brake / CHMSL intensity (`0.0..=1.0`).
    pub brake: f32,
    /// Maintenance Row 0 (`Oil`) hood thermal glow (`0.0..=1.0`).
    pub oil_glow: f32,
    /// Maintenance Row 1 (`Tires`) four-wheel cyan rim & floor rail glow (`0.0..=1.0`).
    pub tire_glow: f32,
    /// `i-ELOOP` front-axle regen rim glow (`0.0..=1.0`).
    pub front_glow: f32,
    /// Maintenance Row 3 (`Warnings`) crimson Fresnel rim pulse (`0.0..=1.0`).
    pub warn_pulse: f32,
    /// Diagnostic / reset scan plane Z in canonical meters (`+2.4 -> -2.4 m`, `< -50.0` inactive).
    pub scan_z: f32,
    /// Linear RGB color for the active diagnostic scan ribbon (ice-cyan or emerald reset).
    pub scan_rgb: [f32; 3],
    /// True when the active GL/EGL surface allocated a 16-bit+ hardware depth buffer.
    pub has_depth_buffer: bool,
}

impl Default for Vehicle3dFrame {
    fn default() -> Self {
        Self {
            yaw: POSE_HOME.yaw,
            pitch: POSE_HOME.pitch,
            dist: POSE_HOME.dist,
            cx: POSE_HOME.cx,
            cy: POSE_HOME.cy,
            fov: POSE_HOME.fov,
            car_alpha: 0.0,
            ghost: 1.0,
            wheel_angle: 0.0,
            headlight: 0.0,
            fog: 0.0,
            taillight: 0.0,
            brake: 0.0,
            oil_glow: 0.0,
            tire_glow: 0.0,
            front_glow: 0.0,
            warn_pulse: 0.0,
            scan_z: VEHICLE_3D_SCAN_INACTIVE_Z,
            scan_rgb: VEHICLE_3D_SCAN_CYAN_RGB,
            has_depth_buffer: true,
        }
    }
}

/// Exhaustive semantic target scene feeding [`Vehicle3dRigState::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Vehicle3dTargetScene {
    Reverse,
    Home { vehicle_bg_w: f32 },
    IEloop { regen_active: bool },
    MaintOil,
    MaintTires,
    MaintScheduled,
    MaintWarnings { active_warning_count: usize },
    Economy,
    Hidden,
}

/// Per-frame inputs into [`Vehicle3dRigState::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Vehicle3dStepInput {
    pub(crate) dt: f32,
    pub(crate) time_s: f32,
    pub(crate) scene: Vehicle3dTargetScene,
    pub(crate) speed_mps: f32,
    pub(crate) lamps: ExteriorLampTargets,
}

/// Cohesive, zero-allocation `Copy` 3D vehicle camera, ghost, lamp, and scan-wave controller
/// owned by [`super::KodoEngine`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Vehicle3dRigState {
    yaw: Spring,
    pitch: Spring,
    dist: Spring,
    cx: Spring,
    cy: Spring,
    fov: Spring,
    car_alpha: Spring,
    ghost: f32,
    wheel_angle: f32,
    headlight: f32,
    fog: f32,
    taillight: f32,
    brake: f32,
    oil_glow: f32,
    tire_glow: f32,
    front_glow: f32,
    warn_level: f32,
    warn_pulse: f32,
    sched_scan_phase: f32,
    was_on_scheduled: bool,
    has_depth_buffer: bool,
}

impl Default for Vehicle3dRigState {
    fn default() -> Self {
        Self::new(true)
    }
}

impl Vehicle3dRigState {
    pub(crate) const fn new(has_depth_buffer: bool) -> Self {
        Self {
            yaw: Spring::new(POSE_HOME.yaw, CAM_SPRING_K, CAM_SPRING_D),
            pitch: Spring::new(POSE_HOME.pitch, CAM_SPRING_K, CAM_SPRING_D),
            dist: Spring::new(POSE_HOME.dist, CAM_SPRING_K, CAM_SPRING_D),
            cx: Spring::new(POSE_HOME.cx, CAM_SPRING_K, CAM_SPRING_D),
            cy: Spring::new(POSE_HOME.cy, CAM_SPRING_K, CAM_SPRING_D),
            fov: Spring::new(POSE_HOME.fov, CAM_SPRING_K, CAM_SPRING_D),
            car_alpha: Spring::new(0.0, ALPHA_SPRING_K, ALPHA_SPRING_D),
            ghost: 1.0,
            wheel_angle: 0.0,
            headlight: 0.0,
            fog: 0.0,
            taillight: 0.0,
            brake: 0.0,
            oil_glow: 0.0,
            tire_glow: 0.0,
            front_glow: 0.0,
            warn_level: 0.0,
            warn_pulse: 0.0,
            sched_scan_phase: 0.0,
            was_on_scheduled: false,
            has_depth_buffer,
        }
    }

    #[inline]
    pub(crate) fn set_has_depth_buffer(&mut self, available: bool) {
        self.has_depth_buffer = available;
    }

    fn snap_pose(&mut self, pose: Vehicle3dPose) {
        self.yaw.snap(pose.yaw);
        self.pitch.snap(pose.pitch);
        self.dist.snap(pose.dist);
        self.cx.snap(pose.cx);
        self.cy.snap(pose.cy);
        self.fov.snap(pose.fov);
    }

    #[inline]
    pub(crate) fn snap_home_car_alpha(&mut self, alpha: f32) {
        let clamped = if alpha.is_finite() {
            alpha.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if self.car_alpha.v <= 0.01 {
            self.ghost = 1.0;
            self.snap_pose(POSE_HOME);
        }
        self.car_alpha.snap(clamped);
    }

    #[inline]
    pub(crate) fn snap_for_reverse(&mut self) {
        self.car_alpha.snap(0.0);
    }

    pub(crate) fn step(&mut self, inp: Vehicle3dStepInput) {
        let dt = if inp.dt.is_finite() {
            inp.dt.clamp(0.0, 0.05)
        } else {
            0.0
        };

        let mut pose_opt = None;
        let mut alpha_t = 0.0f32;
        let mut ghost_t = self.ghost;
        let mut oil_t = 0.0f32;
        let mut tire_t = 0.0f32;
        let mut front_t = 0.0f32;
        let mut warn_t = 0.0f32;
        let mut on_tires = false;
        let mut on_scheduled = false;

        match inp.scene {
            Vehicle3dTargetScene::Reverse => {
                self.car_alpha.snap(0.0);
            }
            Vehicle3dTargetScene::Home { vehicle_bg_w } => {
                if self.car_alpha.v <= 0.01 {
                    self.ghost = 1.0;
                    self.snap_pose(POSE_HOME);
                }
                pose_opt = Some(POSE_HOME);
                alpha_t = if vehicle_bg_w.is_finite() {
                    vehicle_bg_w.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ghost_t = 1.0;
            }
            Vehicle3dTargetScene::IEloop { regen_active } => {
                pose_opt = Some(POSE_IELOOP);
                alpha_t = 1.0;
                ghost_t = 0.0;
                front_t = if regen_active { 1.0 } else { 0.0 };
            }
            Vehicle3dTargetScene::MaintOil => {
                pose_opt = Some(POSE_MAINT_OIL);
                alpha_t = 1.0;
                ghost_t = 0.0;
                oil_t = 1.0;
            }
            Vehicle3dTargetScene::MaintTires => {
                pose_opt = Some(POSE_MAINT_TIRES);
                alpha_t = 1.0;
                ghost_t = 0.0;
                tire_t = 1.0;
                on_tires = true;
            }
            Vehicle3dTargetScene::MaintScheduled => {
                pose_opt = Some(POSE_MAINT_SCHEDULED);
                alpha_t = 1.0;
                ghost_t = 0.0;
                on_scheduled = true;
            }
            Vehicle3dTargetScene::MaintWarnings {
                active_warning_count,
            } => {
                pose_opt = Some(POSE_MAINT_WARNINGS);
                alpha_t = 1.0;
                ghost_t = 0.0;
                warn_t = if active_warning_count > 0 { 1.0 } else { 0.35 };
            }
            Vehicle3dTargetScene::Economy => {
                pose_opt = Some(POSE_ECONOMY);
                alpha_t = 0.0;
                ghost_t = 0.0;
            }
            Vehicle3dTargetScene::Hidden => {
                alpha_t = 0.0;
            }
        }

        let (yaw_t, pitch_t, dist_t, cx_t, cy_t, fov_t) = match pose_opt {
            Some(p) => (p.yaw, p.pitch, p.dist, p.cx, p.cy, p.fov),
            None => (
                self.yaw.target,
                self.pitch.target,
                self.dist.target,
                self.cx.target,
                self.cy.target,
                self.fov.target,
            ),
        };
        step_angle_spring(&mut self.yaw, yaw_t, dt, POSE_HOME.yaw);
        step_linear_spring(&mut self.pitch, pitch_t, dt, POSE_HOME.pitch);
        step_linear_spring(&mut self.dist, dist_t, dt, POSE_HOME.dist);
        step_linear_spring(&mut self.cx, cx_t, dt, POSE_HOME.cx);
        step_linear_spring(&mut self.cy, cy_t, dt, POSE_HOME.cy);
        step_linear_spring(&mut self.fov, fov_t, dt, POSE_HOME.fov);

        if !matches!(inp.scene, Vehicle3dTargetScene::Reverse) {
            step_linear_spring(&mut self.car_alpha, alpha_t, dt, 0.0);
            self.car_alpha.v = self.car_alpha.v.clamp(0.0, 1.0);
        }

        self.ghost = exp_ramp(self.ghost, ghost_t, GHOST_RAMP_TAU_S, dt).clamp(0.0, 1.0);
        self.headlight =
            exp_ramp(self.headlight, inp.lamps.headlight, LAMP_OPTICAL_TAU_S, dt).clamp(0.0, 1.55);
        self.fog = exp_ramp(self.fog, inp.lamps.fog, LAMP_OPTICAL_TAU_S, dt).clamp(0.0, 1.0);
        self.taillight =
            exp_ramp(self.taillight, inp.lamps.taillight, LAMP_OPTICAL_TAU_S, dt).clamp(0.0, 1.0);
        self.brake = exp_ramp(self.brake, inp.lamps.brake, BRAKE_OPTICAL_TAU_S, dt).clamp(0.0, 1.0);

        self.oil_glow = exp_ramp(self.oil_glow, oil_t, GLOW_RAMP_TAU_S, dt).clamp(0.0, 1.0);
        self.tire_glow = exp_ramp(self.tire_glow, tire_t, GLOW_RAMP_TAU_S, dt).clamp(0.0, 1.0);
        self.front_glow = exp_ramp(self.front_glow, front_t, GLOW_RAMP_TAU_S, dt).clamp(0.0, 1.0);
        self.warn_level = exp_ramp(self.warn_level, warn_t, GLOW_RAMP_TAU_S, dt).clamp(0.0, 1.0);

        let t_safe = if inp.time_s.is_finite() {
            inp.time_s
        } else {
            0.0
        };
        let pulse = 0.55 + 0.45 * (0.5 + 0.5 * (t_safe * 3.8).sin());
        self.warn_pulse = (self.warn_level * pulse).clamp(0.0, 1.0);

        let omega = if on_tires {
            VEHICLE_3D_TIRES_SPIN_RAD_S
        } else if inp.speed_mps.is_finite() && inp.speed_mps > 0.05 {
            ieloop_visual_wheel_omega(inp.speed_mps)
        } else {
            0.0
        };
        if !self.wheel_angle.is_finite() {
            self.wheel_angle = 0.0;
        }
        if omega > 0.0 && dt > 0.0 {
            self.wheel_angle = (self.wheel_angle + omega * dt).rem_euclid(TAU);
        }

        let scan_span = VEHICLE_3D_SCAN_Z_START - VEHICLE_3D_SCAN_Z_END;
        if on_scheduled {
            if !self.was_on_scheduled || !self.sched_scan_phase.is_finite() {
                self.sched_scan_phase = 0.0;
            } else if dt > 0.0 {
                self.sched_scan_phase =
                    (self.sched_scan_phase + dt * VEHICLE_3D_SCAN_SPEED_MPS).rem_euclid(scan_span);
            }
        } else {
            self.sched_scan_phase = 0.0;
        }
        self.was_on_scheduled = on_scheduled;
    }

    pub(crate) fn snapshot(
        &self,
        is_rev: bool,
        on_scheduled: bool,
        maint_reset_wave: f32,
    ) -> Vehicle3dFrame {
        let wave = if maint_reset_wave.is_finite() {
            maint_reset_wave.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let scan_span = VEHICLE_3D_SCAN_Z_START - VEHICLE_3D_SCAN_Z_END;
        let (scan_z, scan_rgb) = if is_rev {
            (VEHICLE_3D_SCAN_INACTIVE_Z, VEHICLE_3D_SCAN_CYAN_RGB)
        } else if wave > 0.005 {
            let progress = 1.0 - wave;
            (
                VEHICLE_3D_SCAN_Z_START - progress * scan_span,
                VEHICLE_3D_SCAN_EMERALD_RGB,
            )
        } else if on_scheduled {
            let phase = if self.sched_scan_phase.is_finite() {
                self.sched_scan_phase.clamp(0.0, scan_span)
            } else {
                0.0
            };
            (VEHICLE_3D_SCAN_Z_START - phase, VEHICLE_3D_SCAN_CYAN_RGB)
        } else {
            (VEHICLE_3D_SCAN_INACTIVE_Z, VEHICLE_3D_SCAN_CYAN_RGB)
        };

        Vehicle3dFrame {
            yaw: self.yaw.v,
            pitch: self.pitch.v.clamp(0.01, 1.54),
            dist: self.dist.v.clamp(2.0, 20.0),
            cx: self.cx.v,
            cy: self.cy.v,
            fov: self.fov.v.clamp(200.0, 1400.0),
            car_alpha: if is_rev {
                0.0
            } else {
                self.car_alpha.v.clamp(0.0, 1.0)
            },
            ghost: self.ghost.clamp(0.0, 1.0),
            wheel_angle: self.wheel_angle,
            headlight: self.headlight.clamp(0.0, 1.55),
            fog: self.fog.clamp(0.0, 1.0),
            taillight: self.taillight.clamp(0.0, 1.0),
            brake: self.brake.clamp(0.0, 1.0),
            oil_glow: self.oil_glow.clamp(0.0, 1.0),
            tire_glow: self.tire_glow.clamp(0.0, 1.0),
            front_glow: self.front_glow.clamp(0.0, 1.0),
            warn_pulse: self.warn_pulse.clamp(0.0, 1.0),
            scan_z,
            scan_rgb,
            has_depth_buffer: self.has_depth_buffer,
        }
    }
}
