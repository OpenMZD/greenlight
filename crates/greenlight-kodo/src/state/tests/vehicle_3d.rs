//! Comprehensive unit tests for adjacent 3D Vehicle tab order (`i-ELOOP · Maintenance · Economy`),
//! Mode B Horizon Ghost, 3D camera rig & shortest-angle yaw springs, Maintenance row presets +
//! emerald reset scan pulse, FMVSS-111 Reverse 0 ms suppression, and hardware-verified `0x0101` +
//! `10 Hz` `0x0116` exterior lamp mirroring (strictly excluding turn signals).

use core::f32::consts::{FRAC_PI_2, PI, TAU};

use mzd_protocol::{
    BODY_VALID_LIGHTS_WIPERS, BODY_VALID_STOP_HAZARD, BodyLightingWipersEvent, DCDC_FLAG_CTL_START,
    DYNAMICS_VALID_BRAKE_PRESSURE, DYNAMICS_VALID_LAT_ACCEL, EEM_VALID_DCDC,
    EEM_VALID_IELOOP_TOTALS, EEM_VALID_REGEN_EQUIP, EXT_LAMP_FRONT_FOG, EXT_LAMP_HIGH_BEAM,
    EXT_LAMP_PARK, EXT_LAMP_STOP, EnergyEconomyEvent, IgnitionState, TURN_HAZARD_ESS,
    TURN_HAZARD_HAZARD, TURN_HAZARD_LEFT, TURN_HAZARD_RIGHT, VehicleDynamicsEvent, VehicleGear,
    VehicleWarningsEvent, WARN_OIL_PRESSURE, WARN_SRC_0157,
};

use super::*;

fn assert_approx(actual: f32, expected: f32, eps: f32, label: &str) {
    assert!(
        (actual - expected).abs() <= eps,
        "{label}: expected {expected} +/- {eps}, got {actual}"
    );
}

fn enable_ieloop(eng: &mut KodoEngine, regen_watts: u16, t: f64) {
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), t);
    eng.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            engine_rpm: Some(1_900),
            ..PowertrainTelemetry::default()
        }),
        t,
    );
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_REGEN_EQUIP | EEM_VALID_DCDC | EEM_VALID_IELOOP_TOTALS,
            regen_type: 2,
            dcdc_flags: DCDC_FLAG_CTL_START,
            regen_power_iel_raw: regen_watts,
            ..EnergyEconomyEvent::default()
        }),
        t,
    );
}

fn setup_parked_maint_engine() -> (KodoEngine, f64) {
    let mut eng = wake_engine();
    let mut t = 2.0;
    enable_ieloop(&mut eng, 0, t);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        t,
    );
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), t);
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Maintenance);
    (eng, t)
}

fn assert_all_3d_fields_finite(f: &Vehicle3dFrame) {
    for (name, v) in [
        ("yaw", f.yaw),
        ("pitch", f.pitch),
        ("dist", f.dist),
        ("cx", f.cx),
        ("cy", f.cy),
        ("fov", f.fov),
        ("car_alpha", f.car_alpha),
        ("ghost", f.ghost),
        ("wheel_angle", f.wheel_angle),
        ("headlight", f.headlight),
        ("fog", f.fog),
        ("taillight", f.taillight),
        ("brake", f.brake),
        ("oil_glow", f.oil_glow),
        ("tire_glow", f.tire_glow),
        ("front_glow", f.front_glow),
        ("warn_pulse", f.warn_pulse),
        ("scan_z", f.scan_z),
        ("scan_rgb[0]", f.scan_rgb[0]),
        ("scan_rgb[1]", f.scan_rgb[1]),
        ("scan_rgb[2]", f.scan_rgb[2]),
    ] {
        assert!(v.is_finite(), "Vehicle3dFrame.{name} must be finite: {v}");
    }
}

#[test]
fn adjacent_vehicle_tab_order_and_shortest_angle_yaw_math() {
    // 1. Canonical tab order: i-ELOOP (0) -> Maintenance (1) -> Economy (2)
    assert_eq!(
        VehicleTab::ALL,
        [
            VehicleTab::IEloop,
            VehicleTab::Maintenance,
            VehicleTab::Economy
        ]
    );
    assert_eq!(VehicleTab::IEloop.index(), 0);
    assert_eq!(VehicleTab::Maintenance.index(), 1);
    assert_eq!(VehicleTab::Economy.index(), 2);
    assert_eq!(VehicleTab::from_index(0), VehicleTab::IEloop);
    assert_eq!(VehicleTab::from_index(1), VehicleTab::Maintenance);
    assert_eq!(VehicleTab::from_index(2), VehicleTab::Economy);

    // 2. Non-i-ELOOP default entry lands on Maintenance (tab 0 of 2-tab layout)
    let mut non_ieloop = wake_engine();
    non_ieloop.handle_input(KodoInput::GoScreen(Screen::Vehicle), 2.0);
    assert_eq!(non_ieloop.frame().vehicle.tab, VehicleTab::Maintenance);
    non_ieloop.handle_input(KodoInput::CommanderRotate(1), 2.1);
    assert_eq!(non_ieloop.frame().vehicle.tab, VehicleTab::Economy);
    non_ieloop.handle_input(KodoInput::CommanderRotate(-1), 2.2);
    assert_eq!(non_ieloop.frame().vehicle.tab, VehicleTab::Maintenance);

    // 3. Shortest-angle modular yaw wrapping (`wrap_angle_delta`)
    assert_approx(wrap_angle_delta(0.0), 0.0, 1e-5, "zero delta");
    assert_approx(
        wrap_angle_delta(FRAC_PI_2 - 0.72),
        FRAC_PI_2 - 0.72,
        1e-5,
        "home->ieloop",
    );
    assert_approx(
        wrap_angle_delta(0.20 - 6.10),
        0.20 - 6.10 + TAU,
        1e-5,
        "cross-zero fwd",
    );
    assert_approx(
        wrap_angle_delta(6.10 - 0.20),
        6.10 - 0.20 - TAU,
        1e-5,
        "cross-zero rev",
    );
    assert_approx(wrap_angle_delta(-PI), PI, 1e-5, "-PI canonicalizes to +PI");
    assert_eq!(wrap_angle_delta(f32::NAN), 0.0);
    assert_eq!(wrap_angle_delta(f32::INFINITY), 0.0);
}

#[test]
fn mode_b_horizon_ghost_to_ieloop_glide_locked_pose_and_anti_alias_wheels() {
    let mut eng = wake_engine();
    let mut t = 2.0;
    enable_ieloop(&mut eng, 1_800, t);

    // On Home Stop 0 (CarPlay), Vehicle bg weight is 0 -> car_alpha is 0 while ghost stays 1.0
    t = step_frames(&mut eng, 40, 1.0 / 60.0, t);
    assert_approx(
        eng.frame().vehicle_3d.car_alpha,
        0.0,
        0.02,
        "home stop0 alpha",
    );
    assert_approx(eng.frame().vehicle_3d.ghost, 1.0, 0.02, "home stop0 ghost");

    // Scroll to Home Stop 3 (Vehicle): Mode B Horizon Ghost rises cleanly with bg_weights[3]
    for _ in 0..HOME_STOP_VEHICLE {
        eng.handle_input(KodoInput::CommanderRotate(1), t);
    }
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    let f_home = eng.frame().vehicle_3d;
    assert_approx(f_home.ghost, 1.0, 0.02, "home ghost");
    assert_approx(
        f_home.car_alpha,
        eng.frame().bg_weights[HOME_STOP_VEHICLE],
        0.02,
        "home stop3 car_alpha matches bg_weights[3]",
    );
    assert_approx(f_home.yaw, 0.72, 0.02, "home yaw");
    assert_approx(f_home.pitch, 0.13, 0.02, "home pitch");
    assert_approx(f_home.dist, 5.95, 0.05, "home dist");
    assert_approx(f_home.cx, 400.0, 0.5, "home cx");
    assert_approx(f_home.cy, 182.0, 0.5, "home cy");
    assert_approx(f_home.fov, 620.0, 1.0, "home fov");
    assert_approx(f_home.oil_glow, 0.0, 1e-4, "home oil_glow");
    assert_approx(f_home.tire_glow, 0.0, 1e-4, "home tire_glow");
    assert_approx(f_home.front_glow, 0.0, 1e-4, "home front_glow");
    assert_approx(f_home.warn_pulse, 0.0, 1e-4, "home warn_pulse");
    assert!(f_home.scan_z < -50.0);

    // Enter Vehicle -> i-ELOOP: seamless glide (ghost 1->0, yaw 0.72->PI/2, car_alpha stays ~1.0)
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 720, // 20.0 m/s
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        t,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(eng.frame().screen, Screen::Vehicle);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::IEloop);

    let mut prev_yaw = eng.frame().vehicle_3d.yaw;
    let mut min_alpha = 1.0f32;
    for _ in 0..90 {
        t += 1.0 / 60.0;
        eng.step(1.0 / 60.0, t);
        let cur = eng.frame().vehicle_3d;
        min_alpha = min_alpha.min(cur.car_alpha);
        assert!(
            cur.yaw >= prev_yaw - 0.01 && cur.yaw <= FRAC_PI_2 + 0.03,
            "Home -> i-ELOOP yaw must glide smoothly shortest-arc (prev={prev_yaw}, cur={})",
            cur.yaw
        );
        prev_yaw = cur.yaw;
    }
    assert!(
        min_alpha > 0.90,
        "Home Stop 3 -> i-ELOOP car_alpha must stay continuous (min={min_alpha})"
    );

    let f_ie = eng.frame().vehicle_3d;
    assert_approx(f_ie.ghost, 0.0, 0.02, "ieloop ghost");
    assert_approx(f_ie.car_alpha, 1.0, 0.02, "ieloop car_alpha");
    assert_approx(f_ie.yaw, FRAC_PI_2, 0.02, "ieloop yaw");
    assert_approx(f_ie.pitch, 0.025, 0.01, "ieloop pitch");
    assert_approx(f_ie.dist, 5.45, 0.05, "ieloop dist");
    assert_approx(f_ie.cx, 400.0, 0.5, "ieloop cx");
    assert_approx(f_ie.cy, 244.0, 0.5, "ieloop cy");
    assert_approx(f_ie.fov, 680.0, 1.0, "ieloop fov");
    assert!(
        f_ie.front_glow > 0.95,
        "regen must drive front_glow (got {})",
        f_ie.front_glow
    );

    // Touch drag on i-ELOOP must NEVER orbit camera away from locked side profile!
    swipe_at(
        &mut eng,
        (200.0, 260.0),
        (620.0, 220.0),
        t,
        t + 0.05,
        t + 0.10,
    );
    t = step_frames(&mut eng, 10, 1.0 / 60.0, t + 0.10);
    assert_approx(
        eng.frame().vehicle_3d.yaw,
        FRAC_PI_2,
        0.02,
        "ieloop locked yaw after drag",
    );
    assert_approx(
        eng.frame().vehicle_3d.pitch,
        0.025,
        0.01,
        "ieloop locked pitch after drag",
    );

    // Wheel angle advances strictly at anti-aliased `ieloop_visual_wheel_omega(20.0)`
    let w0 = eng.frame().vehicle_3d.wheel_angle;
    let dt = 1.0 / 60.0;
    eng.step(dt, t + f64::from(dt));
    let w1 = eng.frame().vehicle_3d.wheel_angle;
    let d_wheel = (w1 - w0).rem_euclid(TAU);
    let expected_step = ieloop_visual_wheel_omega(20.0) * dt;
    assert_approx(d_wheel, expected_step, 1e-4, "ieloop anti-alias wheel step");
}

#[test]
fn maintenance_oil_tires_scheduled_presets_drilldown_lock_and_emerald_reset_scan() {
    let (mut eng, mut t) = setup_parked_maint_engine();

    // Row 0 (Oil): preset + oil_glow
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    let f_oil = eng.frame().vehicle_3d;
    assert_approx(f_oil.car_alpha, 1.0, 0.02, "oil alpha");
    assert_approx(f_oil.ghost, 0.0, 0.02, "oil ghost");
    assert_approx(f_oil.yaw, 2.74, 0.02, "oil yaw");
    assert_approx(f_oil.pitch, 1.06, 0.02, "oil pitch");
    assert_approx(f_oil.dist, 8.65, 0.05, "oil dist");
    assert_approx(f_oil.cx, 180.0, 0.5, "oil cx");
    assert_approx(f_oil.cy, 266.0, 0.5, "oil cy");
    assert!(f_oil.oil_glow > 0.95 && f_oil.tire_glow < 0.02);

    // Enter inline Oil drill-down: camera MUST stay locked on Row 0 Oil preset!
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert!(eng.frame().vehicle.maint_editing);
    t = step_frames(&mut eng, 30, 1.0 / 60.0, t);
    assert_approx(eng.frame().vehicle_3d.yaw, 2.74, 0.02, "oil drilldown yaw");
    assert!(eng.frame().vehicle_3d.oil_glow > 0.95);

    // Maintenance Reset Confirmation triggers single emerald nose-to-tail scan (+2.4 -> -2.4)
    eng.handle_input(KodoInput::MaintenanceResetConfirmed, t);
    assert_eq!(eng.frame().vehicle_3d.scan_rgb, VEHICLE_3D_SCAN_EMERALD_RGB);
    assert_approx(
        eng.frame().vehicle_3d.scan_z,
        VEHICLE_3D_SCAN_Z_START,
        0.05,
        "reset scan start",
    );
    let mut prev_scan = eng.frame().vehicle_3d.scan_z;
    let mut saw_mid = false;
    for _ in 0..70 {
        t += 1.0 / 60.0;
        eng.step(1.0 / 60.0, t);
        let z = eng.frame().vehicle_3d.scan_z;
        if z > -50.0 {
            assert_eq!(eng.frame().vehicle_3d.scan_rgb, VEHICLE_3D_SCAN_EMERALD_RGB);
            assert!(z <= prev_scan + 1e-4, "reset scan must sweep nose -> tail");
            if (-1.0..=1.0).contains(&z) {
                saw_mid = true;
            }
            prev_scan = z;
        }
    }
    assert!(
        saw_mid,
        "emerald reset pulse must sweep through chassis midpoint"
    );
    assert!(eng.frame().vehicle_3d.scan_z < -50.0);

    // Row 1 (Tires): preset + tire_glow + slow parked wheel rotation (~0.85 rad/s)
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t);
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    assert_eq!(eng.frame().vehicle.maint_focus_row, 1);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    let f_tires = eng.frame().vehicle_3d;
    assert_approx(f_tires.yaw, 2.40, 0.02, "tires yaw");
    assert_approx(f_tires.pitch, 0.42, 0.02, "tires pitch");
    assert_approx(f_tires.dist, 8.55, 0.05, "tires dist");
    assert_approx(f_tires.cx, 182.0, 0.5, "tires cx");
    assert_approx(f_tires.cy, 274.0, 0.5, "tires cy");
    assert!(f_tires.tire_glow > 0.95);
    let w_before = f_tires.wheel_angle;
    t = step_frames(&mut eng, 30, 1.0 / 60.0, t);
    let w_delta = (eng.frame().vehicle_3d.wheel_angle - w_before).rem_euclid(TAU);
    assert_approx(
        w_delta,
        VEHICLE_3D_TIRES_SPIN_RAD_S * 0.5,
        0.02,
        "tires parked wheel spin",
    );

    // Row 2 (Scheduled): top-down pose + continuous ice-cyan diagnostic scan (+2.4 -> -2.4)
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    assert_eq!(eng.frame().vehicle.maint_focus_row, 2);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    let f_sched = eng.frame().vehicle_3d;
    assert_approx(f_sched.yaw, PI, 0.02, "scheduled yaw");
    assert_approx(f_sched.pitch, 1.48, 0.02, "scheduled pitch");
    assert_approx(f_sched.dist, 8.80, 0.05, "scheduled dist");
    assert_approx(f_sched.cx, 178.0, 0.5, "scheduled cx");
    assert_approx(f_sched.cy, 266.0, 0.5, "scheduled cy");
    assert_eq!(f_sched.scan_rgb, VEHICLE_3D_SCAN_CYAN_RGB);
    assert!((VEHICLE_3D_SCAN_Z_END..=VEHICLE_3D_SCAN_Z_START).contains(&f_sched.scan_z));
    let z0 = f_sched.scan_z;
    let _ = step_frames(&mut eng, 10, 1.0 / 60.0, t);
    assert_ne!(eng.frame().vehicle_3d.scan_z, z0);
}

#[test]
fn maintenance_warnings_preset_economy_fade_and_reverse_0ms_suppression() {
    let (mut eng, mut t) = setup_parked_maint_engine();

    // Navigate to Row 3 (Warnings)
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    eng.handle_input(KodoInput::CommanderRotate(3), t);
    assert_eq!(eng.frame().vehicle.maint_focus_row, 3);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    let f_warn_quiet = eng.frame().vehicle_3d;
    assert_approx(f_warn_quiet.yaw, 2.58, 0.02, "warnings yaw");
    assert_approx(f_warn_quiet.pitch, 0.34, 0.02, "warnings pitch");
    assert_approx(f_warn_quiet.dist, 8.35, 0.05, "warnings dist");
    assert_approx(f_warn_quiet.cx, 180.0, 0.5, "warnings cx");
    assert_approx(f_warn_quiet.cy, 274.0, 0.5, "warnings cy");
    assert!(f_warn_quiet.warn_pulse > 0.15 && f_warn_quiet.warn_pulse <= 0.36);

    // Active warnings strengthen crimson Fresnel warn_pulse
    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157,
            warning_bits_lo: WARN_OIL_PRESSURE,
            ..VehicleWarningsEvent::default()
        }),
        t,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    assert!(
        eng.frame().vehicle_3d.warn_pulse > 0.50,
        "active warnings must strengthen warn_pulse (got {})",
        eng.frame().vehicle_3d.warn_pulse
    );

    // FMVSS-111 Reverse: 0 ms instant car_alpha suppression BEFORE ANY step()!
    assert!(eng.frame().vehicle_3d.car_alpha > 0.95);
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    assert_eq!(
        eng.frame().vehicle_3d.car_alpha,
        0.0,
        "FMVSS-111 Reverse must zero vehicle_3d.car_alpha at 0 ms"
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    assert!(eng.frame().vehicle_3d.car_alpha > 0.95);

    // Full-width Warnings List sub-page fades 3D vehicle cleanly away (`car_alpha -> 0.0`)
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(eng.nav_route(), NavRoute::VehicleWarningsList);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    assert_approx(
        eng.frame().vehicle_3d.car_alpha,
        0.0,
        0.02,
        "warnings list fade",
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t);

    // Switch to Economy tab: car_alpha fades cleanly to 0.0
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t);
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Economy);
    let _ = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    assert_approx(eng.frame().vehicle_3d.car_alpha, 0.0, 0.02, "economy fade");
}

#[test]
fn exterior_lamps_ramps_and_strict_turn_signal_exclusion() {
    let mut eng = wake_engine();
    let mut t = 2.0;

    // 1. Unobserved telemetry fails closed to all lamps off.
    assert_eq!(
        eng.vehicle_telemetry().exterior_lamp_targets(),
        ExteriorLampTargets::default()
    );

    // 2. Turn signals, hazards, and ESS MUST NEVER drive any exterior lamp target or uniform!
    eng.handle_input(
        KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
            valid_mask: BODY_VALID_LIGHTS_WIPERS | BODY_VALID_STOP_HAZARD,
            turn_hazard_mask: TURN_HAZARD_LEFT
                | TURN_HAZARD_RIGHT
                | TURN_HAZARD_HAZARD
                | TURN_HAZARD_ESS,
            exterior_lamp_mask: 0,
            headlight_mode: 0,
            rls_headlight_req: 0,
            ..BodyLightingWipersEvent::default()
        }),
        t,
    );
    t = step_frames(&mut eng, 30, 1.0 / 60.0, t);
    assert_eq!(
        eng.vehicle_telemetry().exterior_lamp_targets(),
        ExteriorLampTargets::default()
    );
    assert_eq!(eng.frame().vehicle_3d.headlight, 0.0);
    assert_eq!(eng.frame().vehicle_3d.fog, 0.0);
    assert_eq!(eng.frame().vehicle_3d.taillight, 0.0);
    assert_eq!(eng.frame().vehicle_3d.brake, 0.0);

    // 3. Park lamps only (`EXT_LAMP_PARK`) -> taillights on, headlights off.
    eng.handle_input(
        KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
            valid_mask: BODY_VALID_LIGHTS_WIPERS,
            exterior_lamp_mask: EXT_LAMP_PARK,
            ..BodyLightingWipersEvent::default()
        }),
        t,
    );
    assert_eq!(eng.vehicle_telemetry().headlight_target(), 0.0);
    assert_eq!(eng.vehicle_telemetry().taillight_target(), 1.0);
    assert_eq!(eng.vehicle_telemetry().fog_target(), 0.0);

    // 4. Low beam + front fogs + 10 Hz `0x0116` brake: ~70 ms brake beats ~180 ms headlight ramp.
    eng.handle_input(
        KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
            valid_mask: BODY_VALID_LIGHTS_WIPERS,
            exterior_lamp_mask: EXT_LAMP_PARK | EXT_LAMP_FRONT_FOG,
            headlight_mode: 2,
            ..BodyLightingWipersEvent::default()
        }),
        t,
    );
    eng.handle_input(
        KodoInput::VehicleDynamicsUpdated(VehicleDynamicsEvent {
            valid_mask: DYNAMICS_VALID_BRAKE_PRESSURE,
            brake_pressure_raw: 220,
            brake_pressure_qf: 3,
            brake_pressure_kpa: 2_209,
            ..VehicleDynamicsEvent::default()
        }),
        t,
    );
    t = step_frames(&mut eng, 3, 1.0 / 60.0, t); // 50 ms
    let f_50ms = eng.frame().vehicle_3d;
    assert!(f_50ms.headlight > 0.40 && f_50ms.headlight < 0.75);
    assert!(f_50ms.brake > f_50ms.headlight + 0.20);

    t = step_frames(&mut eng, 12, 1.0 / 60.0, t); // 250 ms total
    assert!(eng.frame().vehicle_3d.headlight > 0.96);
    assert!(eng.frame().vehicle_3d.fog > 0.96);
    assert!(eng.frame().vehicle_3d.taillight > 0.96);
    assert!(eng.frame().vehicle_3d.brake > 0.99);

    // 5. High beam (`EXT_LAMP_HIGH_BEAM`) ramps cleanly to 1.55
    eng.handle_input(
        KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
            valid_mask: BODY_VALID_LIGHTS_WIPERS,
            exterior_lamp_mask: EXT_LAMP_PARK | EXT_LAMP_HIGH_BEAM,
            headlight_mode: 3,
            ..BodyLightingWipersEvent::default()
        }),
        t,
    );
    assert_eq!(eng.vehicle_telemetry().headlight_target(), 1.55);
    let _ = step_frames(&mut eng, 25, 1.0 / 60.0, t);
    assert_approx(eng.frame().vehicle_3d.headlight, 1.55, 0.02, "high beam");
}

#[test]
fn exterior_brake_0x0116_strict_rls_and_headlight_mode_fail_closed_and_disconnect_clear() {
    let mut eng = wake_engine();
    let t = 2.0;

    // 1. Constant `0x0120` EXT_LAMP_STOP MUST NEVER turn brake lights on when `0x0116` brake
    //    pressure is resting (-19 kPa) OR when `DYNAMICS_VALID_BRAKE_PRESSURE` is absent!
    eng.handle_input(
        KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
            valid_mask: BODY_VALID_STOP_HAZARD,
            exterior_lamp_mask: EXT_LAMP_STOP,
            ..BodyLightingWipersEvent::default()
        }),
        t,
    );
    assert_eq!(eng.vehicle_telemetry().brake_target(), 0.0);

    eng.handle_input(
        KodoInput::VehicleDynamicsUpdated(VehicleDynamicsEvent {
            valid_mask: DYNAMICS_VALID_BRAKE_PRESSURE,
            brake_pressure_raw: 152,
            brake_pressure_qf: 3,
            brake_pressure_kpa: -19,
            ..VehicleDynamicsEvent::default()
        }),
        t,
    );
    assert_eq!(eng.vehicle_telemetry().brake_target(), 0.0);

    // 2. Dropping `DYNAMICS_VALID_BRAKE_PRESSURE` fails closed to 0.0 (never falls back to 0x0120).
    eng.handle_input(
        KodoInput::VehicleDynamicsUpdated(VehicleDynamicsEvent {
            valid_mask: DYNAMICS_VALID_BRAKE_PRESSURE,
            brake_pressure_raw: 200,
            brake_pressure_qf: 3,
            brake_pressure_kpa: 1_554,
            ..VehicleDynamicsEvent::default()
        }),
        t,
    );
    assert_eq!(eng.vehicle_telemetry().brake_target(), 1.0);
    eng.handle_input(
        KodoInput::VehicleDynamicsUpdated(VehicleDynamicsEvent {
            valid_mask: DYNAMICS_VALID_LAT_ACCEL,
            lat_accel_raw: 4000,
            lat_accel_qf: 3,
            lat_accel_cm_s2: 0,
            ..VehicleDynamicsEvent::default()
        }),
        t,
    );
    assert_eq!(eng.vehicle_telemetry().brake_target(), 0.0);

    // 3. Ambient RLS darkness (`rls_headlight_req = 3`) with `headlight_mode = 0` and
    //    `EXT_LAMP_PARK = 0` MUST keep headlights and taillights OFF; fault/SNA modes (4, 0xFF)
    //    also fail closed to 0.0, while active FBCM modes (1..=3) light low beam + taillights.
    for (mode, rls, expected) in [
        (0u8, 3u8, 0.0f32),
        (4u8, 3u8, 0.0f32),
        (0xFFu8, 3u8, 0.0f32),
        (1u8, 0u8, 1.0f32),
        (2u8, 0u8, 1.0f32),
        (3u8, 0u8, 1.0f32),
    ] {
        eng.handle_input(
            KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
                valid_mask: BODY_VALID_LIGHTS_WIPERS,
                exterior_lamp_mask: 0,
                headlight_mode: mode,
                rls_headlight_req: rls,
                ..BodyLightingWipersEvent::default()
            }),
            t,
        );
        assert_eq!(
            eng.vehicle_telemetry().headlight_target(),
            expected,
            "headlight_mode={mode} rls={rls}"
        );
        assert_eq!(
            eng.vehicle_telemetry().taillight_target(),
            expected,
            "taillight for headlight_mode={mode} rls={rls}"
        );
    }

    // 4. HAL disconnect (`ClearVehicleWarnings`) resets all lamp targets cleanly to 0.0.
    eng.handle_input(KodoInput::ClearVehicleWarnings, t);
    assert_eq!(
        eng.vehicle_telemetry().exterior_lamp_targets(),
        ExteriorLampTargets::default()
    );
}

#[test]
fn home_return_from_hidden_scenes_enters_as_pure_ghost_while_visible_vehicle_cross_morphs() {
    let mut eng = wake_engine();
    let mut t = 2.0;

    // 1. From invisible `Vehicle -> Economy` (`car_alpha == 0.0`, `ghost == 0.0`), returning to
    //    `Screen::Home` Stop 3 MUST snap `ghost = 1.0` and `POSE_HOME` on frame 1 so the car
    //    never flashes semi-solid or flies in from `POSE_ECONOMY`.
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), t);
    eng.select_vehicle_tab(VehicleTab::Economy);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    assert!(eng.frame().vehicle_3d.car_alpha <= 0.01);
    assert!(eng.frame().vehicle_3d.ghost <= 0.01);

    eng.handle_input(KodoInput::GoScreen(Screen::Home), t);
    eng.step(1.0 / 60.0, t);
    t += 1.0 / 60.0;
    let f1 = eng.frame().vehicle_3d;
    assert_approx(f1.ghost, 1.0, 0.001, "hidden->home frame 1 pure ghost");
    assert_approx(f1.yaw, 0.72, 0.005, "hidden->home frame 1 yaw snapped");
    assert_approx(f1.dist, 5.95, 0.01, "hidden->home frame 1 dist snapped");
    assert_approx(f1.cy, 182.0, 0.5, "hidden->home frame 1 cy snapped");

    // 2. From visible `Vehicle -> Maintenance` (`car_alpha == 1.0`, `ghost == 0.0`), returning to
    //    `Screen::Home` Stop 3 MUST preserve the smooth solid->ghost cross-morph and camera glide.
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), t);
    eng.select_vehicle_tab(VehicleTab::Maintenance);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    assert_approx(eng.frame().vehicle_3d.car_alpha, 1.0, 0.01, "maint alpha");
    assert_approx(eng.frame().vehicle_3d.ghost, 0.0, 0.01, "maint solid");

    eng.handle_input(KodoInput::GoScreen(Screen::Home), t);
    eng.step(1.0 / 60.0, t);
    t += 1.0 / 60.0;
    let f_mid = eng.frame().vehicle_3d;
    assert!(
        f_mid.ghost > 0.05 && f_mid.ghost < 0.40,
        "visible->home must smoothly ramp ghost on frame 1 (got {})",
        f_mid.ghost
    );
    assert!(
        (f_mid.yaw - 0.72).abs() > 0.25,
        "visible->home must glide camera smoothly instead of teleporting (yaw={})",
        f_mid.yaw
    );
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    assert_approx(eng.frame().vehicle_3d.ghost, 1.0, 0.01, "settled ghost");
    assert_approx(eng.frame().vehicle_3d.yaw, 0.72, 0.02, "settled home yaw");

    // 3. Immediate horizontal Home drag right after returning from invisible `Economy` (0 step
    //    ticks elapsed) MUST ALSO snap `ghost = 1.0` + `POSE_HOME` via `snap_home_car_alpha()`.
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), t);
    eng.select_vehicle_tab(VehicleTab::Economy);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    assert!(eng.frame().vehicle_3d.car_alpha <= 0.01);
    assert!(eng.frame().vehicle_3d.ghost <= 0.01);
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 240.0,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 360.0,
            y: 240.0,
        },
        t,
    );
    let f_drag = eng.frame().vehicle_3d;
    assert_approx(f_drag.ghost, 1.0, 0.001, "0ms drag from hidden pure ghost");
    assert_approx(f_drag.yaw, 0.72, 0.005, "0ms drag from hidden yaw");
    assert!(f_drag.car_alpha > 0.5 && f_drag.car_alpha < 1.0);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 360.0,
            y: 240.0,
        },
        t,
    );
}

#[test]
fn vehicle_3d_nan_dt_defensive_clamping_and_live_depth_buffer_fail_closed() {
    let mut live = KodoEngine::new_live();
    assert!(
        !live.frame().vehicle_3d.has_depth_buffer,
        "new_live() must fail closed to has_depth_buffer=false until GL host confirms depth16"
    );
    live.set_has_depth_buffer(true);
    assert!(live.frame().vehicle_3d.has_depth_buffer);
    live.set_has_depth_buffer(false);
    assert!(!live.frame().vehicle_3d.has_depth_buffer);

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), 1.0);
    for (dt, now) in [
        (f32::NAN, 1.0),
        (f32::INFINITY, f64::NAN),
        (-10.0, 2.0),
        (100.0, 3.0),
        (0.0, 4.0),
        (1.0 / 60.0, 4.02),
    ] {
        eng.step(dt, now);
        assert_all_3d_fields_finite(&eng.frame().vehicle_3d);
    }
}
