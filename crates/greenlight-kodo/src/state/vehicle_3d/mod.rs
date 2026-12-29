//! Spring-driven 3D Vehicle camera rig, Mode B Horizon Ghost blend, live exterior lamp optical
//! ramps, Maintenance touch-orbit offsets, and diagnostic / reset scan-wave choreography.

mod math;

use core::f32::consts::TAU;

use super::springs::Spring;
use super::vehicle::{ExteriorLampTargets, ieloop_visual_wheel_omega};

use math::{
    ALPHA_SPRING_D, ALPHA_SPRING_K, BRAKE_OPTICAL_TAU_S, CAM_SPRING_D, CAM_SPRING_K,
    GHOST_RAMP_TAU_S, GLOW_RAMP_TAU_S, LAMP_OPTICAL_TAU_S, ORBIT_PITCH_MAX, ORBIT_PITCH_MIN,
    ORBIT_PITCH_RAD_PER_PX, ORBIT_YAW_RAD_PER_PX, POSE_ECONOMY, POSE_HOME, POSE_IELOOP,
    POSE_MAINT_OIL, POSE_MAINT_SCHEDULED, POSE_MAINT_TIRES, POSE_MAINT_WARNINGS,
    VEHICLE_3D_SCAN_SPEED_MPS, Vehicle3dPose, step_angle_spring, step_linear_spring,
};

pub use math::{
    VEHICLE_3D_SCAN_CYAN_RGB, VEHICLE_3D_SCAN_EMERALD_RGB, VEHICLE_3D_SCAN_INACTIVE_Z,
    VEHICLE_3D_SCAN_Z_END, VEHICLE_3D_SCAN_Z_START, VEHICLE_3D_TIRES_SPIN_RAD_S, exp_ramp,
    wrap_angle_delta,
};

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
    /// Active Maintenance orbit context `(row_idx, editing)` while on a 3D Maintenance view;
    /// `None` on all other screens/tabs (automatically springing orbit offsets back to `0.0`).
    pub(crate) maint_orbit_ctx: Option<(u8, bool)>,
    pub(crate) speed_mps: f32,
    pub(crate) lamps: ExteriorLampTargets,
}

/// Interactive touch-orbit offsets applied strictly on `Vehicle -> Maintenance` left 3D stage.
#[derive(Debug, Clone, Copy)]
struct MaintOrbitState {
    yaw: Spring,
    pitch: Spring,
    context: Option<(u8, bool)>,
}

impl MaintOrbitState {
    const fn new() -> Self {
        Self {
            yaw: Spring::new(0.0, CAM_SPRING_K, CAM_SPRING_D),
            pitch: Spring::new(0.0, CAM_SPRING_K, CAM_SPRING_D),
            context: None,
        }
    }

    #[inline]
    fn snap_zero(&mut self) {
        self.yaw.snap(0.0);
        self.pitch.snap(0.0);
        self.context = None;
    }

    fn apply_delta(&mut self, dx_px: f32, dy_px: f32, base_pitch: f32, row_idx: u8, editing: bool) {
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
        let next_yaw = cur_yaw + safe_dx * ORBIT_YAW_RAD_PER_PX;
        let cur_eff_pitch = (safe_base_pitch + cur_pitch).clamp(ORBIT_PITCH_MIN, ORBIT_PITCH_MAX);
        let eff_pitch = (cur_eff_pitch + safe_dy * ORBIT_PITCH_RAD_PER_PX)
            .clamp(ORBIT_PITCH_MIN, ORBIT_PITCH_MAX);
        let next_pitch = eff_pitch - safe_base_pitch;
        self.context = Some((row_idx, editing));
        self.yaw.snap(next_yaw);
        self.pitch.snap(next_pitch);
    }

    fn step(&mut self, dt: f32, ctx: Option<(u8, bool)>, is_rev: bool) {
        if is_rev {
            self.snap_zero();
            return;
        }
        if ctx != self.context {
            // Preserve the exact visual angle modulo 2*PI while unwinding via the shortest arc.
            self.yaw.v = wrap_angle_delta(self.yaw.v);
            self.yaw.target = 0.0;
            self.pitch.target = 0.0;
            self.context = ctx;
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
}

/// Cohesive, zero-allocation `Copy` 3D vehicle camera, ghost, orbit, lamp, and scan-wave controller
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
    orbit: MaintOrbitState,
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
    home_direct_alpha: bool,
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
            orbit: MaintOrbitState::new(),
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
            home_direct_alpha: true,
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
            self.orbit.snap_zero();
        }
        if self.ghost >= 0.99 {
            self.home_direct_alpha = true;
        }
        self.car_alpha.snap(clamped);
    }

    #[inline]
    pub(crate) fn snap_for_reverse(&mut self) {
        self.car_alpha.snap(0.0);
        self.orbit.snap_zero();
        self.home_direct_alpha = false;
    }

    #[inline]
    pub(crate) fn apply_maint_orbit_delta(
        &mut self,
        dx_px: f32,
        dy_px: f32,
        row_idx: u8,
        editing: bool,
    ) {
        self.orbit
            .apply_delta(dx_px, dy_px, self.pitch.v, row_idx, editing);
    }

    pub(crate) fn step(&mut self, inp: Vehicle3dStepInput) {
        let dt = if inp.dt.is_finite() {
            inp.dt.clamp(0.0, 0.05)
        } else {
            0.0
        };
        let is_rev = matches!(inp.scene, Vehicle3dTargetScene::Reverse);
        if !matches!(inp.scene, Vehicle3dTargetScene::Home { .. }) {
            self.home_direct_alpha = false;
        }

        let mut pose_opt = None;
        let mut alpha_t = 0.0f32;
        let mut ghost_t = self.ghost;
        let mut glows = [0.0f32; 4]; // [oil, tire, front, warn]
        let mut on_tires = false;
        let mut on_scheduled = false;
        let mut snap_home_alpha = false;

        match inp.scene {
            Vehicle3dTargetScene::Reverse => {
                self.car_alpha.snap(0.0);
            }
            Vehicle3dTargetScene::Home { vehicle_bg_w } => {
                let bg_w = if vehicle_bg_w.is_finite() {
                    vehicle_bg_w.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if self.car_alpha.v <= 0.01 {
                    self.ghost = 1.0;
                    self.snap_pose(POSE_HOME);
                    self.orbit.snap_zero();
                }
                pose_opt = Some(POSE_HOME);
                alpha_t = bg_w;
                ghost_t = 1.0;
                snap_home_alpha = self.home_direct_alpha && self.ghost >= 0.99;
            }
            Vehicle3dTargetScene::IEloop { regen_active } => {
                pose_opt = Some(POSE_IELOOP);
                alpha_t = 1.0;
                ghost_t = 0.0;
                glows[2] = if regen_active { 1.0 } else { 0.0 };
            }
            Vehicle3dTargetScene::MaintOil => {
                pose_opt = Some(POSE_MAINT_OIL);
                alpha_t = 1.0;
                ghost_t = 0.0;
                glows[0] = 1.0;
            }
            Vehicle3dTargetScene::MaintTires => {
                pose_opt = Some(POSE_MAINT_TIRES);
                alpha_t = 1.0;
                ghost_t = 0.0;
                glows[1] = 1.0;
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
                glows[3] = if active_warning_count > 0 { 1.0 } else { 0.35 };
            }
            Vehicle3dTargetScene::Economy => {
                alpha_t = 0.0;
                if self.ghost >= 0.95 {
                    // Home Mode B Ghost -> Economy: exhale cleanly in place without solidifying
                    // or swinging the camera onto a page with no 3D vehicle.
                    self.ghost = 1.0;
                    ghost_t = 1.0;
                    pose_opt = Some(POSE_HOME);
                } else {
                    pose_opt = Some(POSE_ECONOMY);
                    ghost_t = 0.0;
                }
            }
            Vehicle3dTargetScene::Hidden => {
                alpha_t = 0.0;
                if self.ghost >= 0.95 {
                    self.ghost = 1.0;
                    ghost_t = 1.0;
                    pose_opt = Some(POSE_HOME);
                }
            }
        }

        self.step_camera_springs(dt, pose_opt);
        self.orbit.step(dt, inp.maint_orbit_ctx, is_rev);

        if !is_rev {
            if snap_home_alpha {
                self.car_alpha.snap(alpha_t);
            } else {
                step_linear_spring(&mut self.car_alpha, alpha_t, dt, 0.0);
                self.car_alpha.v = self.car_alpha.v.clamp(0.0, 1.0);
                if matches!(inp.scene, Vehicle3dTargetScene::Home { .. })
                    && self.ghost >= 0.99
                    && (self.car_alpha.v - alpha_t).abs() <= 0.02
                {
                    self.home_direct_alpha = true;
                    self.car_alpha.snap(alpha_t);
                }
            }
        }

        self.ghost = exp_ramp(self.ghost, ghost_t, GHOST_RAMP_TAU_S, dt).clamp(0.0, 1.0);
        self.step_lamps_and_effects(dt, &inp, glows, on_tires, on_scheduled);
    }

    fn step_camera_springs(&mut self, dt: f32, pose_opt: Option<Vehicle3dPose>) {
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
    }

    fn step_lamps_and_effects(
        &mut self,
        dt: f32,
        inp: &Vehicle3dStepInput,
        glows: [f32; 4],
        on_tires: bool,
        on_scheduled: bool,
    ) {
        self.headlight =
            exp_ramp(self.headlight, inp.lamps.headlight, LAMP_OPTICAL_TAU_S, dt).clamp(0.0, 1.55);
        self.fog = exp_ramp(self.fog, inp.lamps.fog, LAMP_OPTICAL_TAU_S, dt).clamp(0.0, 1.0);
        self.taillight =
            exp_ramp(self.taillight, inp.lamps.taillight, LAMP_OPTICAL_TAU_S, dt).clamp(0.0, 1.0);
        self.brake = exp_ramp(self.brake, inp.lamps.brake, BRAKE_OPTICAL_TAU_S, dt).clamp(0.0, 1.0);

        self.oil_glow = exp_ramp(self.oil_glow, glows[0], GLOW_RAMP_TAU_S, dt).clamp(0.0, 1.0);
        self.tire_glow = exp_ramp(self.tire_glow, glows[1], GLOW_RAMP_TAU_S, dt).clamp(0.0, 1.0);
        self.front_glow = exp_ramp(self.front_glow, glows[2], GLOW_RAMP_TAU_S, dt).clamp(0.0, 1.0);
        self.warn_level = exp_ramp(self.warn_level, glows[3], GLOW_RAMP_TAU_S, dt).clamp(0.0, 1.0);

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
        on_maint_scene: bool,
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

        let yaw = if is_rev {
            self.yaw.v
        } else {
            (self.yaw.v + self.orbit.yaw.v).rem_euclid(TAU)
        };
        let pitch = if is_rev {
            self.pitch.v.clamp(0.01, 1.54)
        } else if on_maint_scene && self.orbit.pitch.v.abs() > 1e-4 {
            (self.pitch.v + self.orbit.pitch.v).clamp(ORBIT_PITCH_MIN, ORBIT_PITCH_MAX)
        } else {
            (self.pitch.v + self.orbit.pitch.v).clamp(0.01, 1.54)
        };

        Vehicle3dFrame {
            yaw,
            pitch,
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
