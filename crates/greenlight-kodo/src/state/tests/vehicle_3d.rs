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
    assert_approx(f_oil.cx, 162.4, 0.5, "oil cx");
    assert_approx(f_oil.cy, 266.0, 0.5, "oil cy");
    assert!(f_oil.oil_glow > 0.95 && f_oil.tire_glow < 0.02);

    // Enter inline Oil drill-down: camera MUST stay locked on Row 0 Oil preset!
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert!(eng.frame().vehicle.maint_editing);
    t = step_frames(&mut eng, 30, 1.0 / 60.0, t);
    assert_approx(eng.frame().vehicle_3d.yaw, 2.74, 0.02, "oil drilldown yaw");
    assert!(eng.frame().vehicle_3d.oil_glow > 0.95);

    // Maintenance Reset Confirmation triggers single emerald nose-to-tail scan (+3.8 -> -3.8)
    // rolling in invisibly from beyond the +2.23 m front bumper and fading off past -2.23 m tail.
    eng.handle_input(KodoInput::MaintenanceResetConfirmed, t);
    assert_eq!(eng.frame().vehicle_3d.scan_rgb, VEHICLE_3D_SCAN_EMERALD_RGB);
    assert_approx(
        eng.frame().vehicle_3d.scan_z,
        VEHICLE_3D_SCAN_Z_START,
        0.05,
        "reset scan start",
    );
    let reset_nose_h0 = (-((2.23f32 - eng.frame().vehicle_3d.scan_z).powi(2)) * 2.4).exp();
    assert!(
        reset_nose_h0 < 0.01,
        "emerald reset scan must roll in invisibly past front bumper (h={reset_nose_h0})"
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
    let reset_tail_h_end = (-((-2.23f32 - prev_scan).powi(2)) * 2.4).exp();
    assert!(
        reset_tail_h_end < 0.01,
        "emerald reset scan must fade invisibly past rear bumper before ending (z={prev_scan}, h={reset_tail_h_end})"
    );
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
    assert_approx(f_tires.cx, 154.9, 0.5, "tires cx");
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

    // Row 2 (Scheduled): top-down pose + continuous ice-cyan diagnostic scan (+3.8 -> -3.8)
    // Frame 1 MUST start virtually dark at the +2.23 m front bumper (no instant brightness pop),
    // sweep through peak brightness at z = 0.0, and fade below 0.01 past the -2.23 m tail before wrap.
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    assert_eq!(eng.frame().vehicle.maint_focus_row, 2);
    t += 1.0 / 60.0;
    eng.step(1.0 / 60.0, t);
    let z_frame1 = eng.frame().vehicle_3d.scan_z;
    assert_approx(
        z_frame1,
        VEHICLE_3D_SCAN_Z_START,
        0.01,
        "scheduled frame 1 scan start",
    );
    let nose_h1 = (-((2.23f32 - z_frame1).powi(2)) * 2.4).exp();
    assert!(
        nose_h1 < 0.01,
        "scheduled frame 1 must start virtually dark at car nose z=+2.23 (z={z_frame1}, h={nose_h1})"
    );

    let mut max_mid_h = 0.0f32;
    let mut min_tail_h_before_wrap = 1.0f32;
    let mut prev_z = z_frame1;
    let mut saw_wrap = false;
    for _ in 0..240 {
        t += 1.0 / 60.0;
        eng.step(1.0 / 60.0, t);
        let z = eng.frame().vehicle_3d.scan_z;
        if z > prev_z + 1.0 {
            let tail_h_pre_wrap = (-((-2.23f32 - prev_z).powi(2)) * 2.4).exp();
            min_tail_h_before_wrap = min_tail_h_before_wrap.min(tail_h_pre_wrap);
            let nose_h_post_wrap = (-((2.23f32 - z).powi(2)) * 2.4).exp();
            assert!(
                nose_h_post_wrap < 0.01,
                "scheduled wrap must restart dark at car nose (z={z}, h={nose_h_post_wrap})"
            );
            saw_wrap = true;
            break;
        }
        let mid_h = (-(z.powi(2)) * 2.4).exp();
        max_mid_h = max_mid_h.max(mid_h);
        prev_z = z;
    }
    assert!(
        saw_wrap,
        "scheduled scan must complete a full cycle within 4.0 s"
    );
    assert!(
        max_mid_h > 0.95,
        "scheduled scan must sweep smoothly through peak at z=0.0 (max_mid_h={max_mid_h})"
    );
    assert!(
        min_tail_h_before_wrap < 0.01,
        "scheduled scan must fade below 0.01 past tail z=-2.23 before wrapping (h={min_tail_h_before_wrap})"
    );

    let f_sched = eng.frame().vehicle_3d;
    assert_approx(f_sched.yaw, PI, 0.02, "scheduled yaw");
    assert_approx(f_sched.pitch, 1.48, 0.02, "scheduled pitch");
    assert_approx(f_sched.dist, 8.80, 0.05, "scheduled dist");
    assert_approx(f_sched.cx, 172.0, 0.5, "scheduled cx");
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
    assert_approx(f_warn_quiet.cx, 152.6, 0.5, "warnings cx");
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

    // 1. From invisible solid-receded `Vehicle -> Economy` (`car_alpha == 0.0`, `ghost == 0.0`),
    //    returning to `Screen::Home` Stop 3 MUST snap `ghost = 1.0` and `POSE_HOME` on frame 1
    //    and fade in smoothly (zero 1-frame pop, zero solid flash, zero fly-in from POSE_ECONOMY).
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), t);
    eng.select_vehicle_tab(VehicleTab::Maintenance);
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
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
    assert!(
        f1.car_alpha < 0.25,
        "Economy->Home must fade in smoothly rather than popping on frame 1 (got {})",
        f1.car_alpha
    );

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
    eng.select_vehicle_tab(VehicleTab::Maintenance);
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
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

#[test]
fn home_mode_b_ghost_tracks_bg_weights_1_to_1_without_double_spring_lag() {
    let mut eng = wake_engine();
    let mut t = 2.0;
    t = step_frames(&mut eng, 40, 1.0 / 60.0, t);

    // Move to Stop 2 (Maps), settle, then rotate Stop 2 -> Stop 3 (Vehicle) -> Stop 4 (Settings).
    for _ in 0..(HOME_STOP_VEHICLE - 1) {
        eng.handle_input(KodoInput::CommanderRotate(1), t);
    }
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert_eq!(eng.frame().bg_weights[HOME_STOP_VEHICLE], 0.0);
    assert_eq!(eng.frame().vehicle_3d.car_alpha, 0.0);

    eng.handle_input(KodoInput::CommanderRotate(1), t);
    let mut saw_mid_rise = false;
    for _ in 0..50 {
        t += 1.0 / 60.0;
        eng.step(1.0 / 60.0, t);
        let f = eng.frame();
        let bg3 = f.bg_weights[HOME_STOP_VEHICLE];
        assert_approx(f.vehicle_3d.car_alpha, bg3, 1e-5, "rise 1:1 bg_w3");
        assert_approx(f.vehicle_3d.ghost, 1.0, 1e-5, "rise pure ghost");
        if bg3 > 0.15 && bg3 < 0.85 {
            saw_mid_rise = true;
        }
    }
    assert!(saw_mid_rise, "expected intermediate rising bg_w3 frames");

    eng.handle_input(KodoInput::CommanderRotate(1), t);
    let mut saw_mid_fall = false;
    for _ in 0..50 {
        t += 1.0 / 60.0;
        eng.step(1.0 / 60.0, t);
        let f = eng.frame();
        let bg3 = f.bg_weights[HOME_STOP_VEHICLE];
        assert_approx(f.vehicle_3d.car_alpha, bg3, 1e-5, "fall 1:1 bg_w3");
        assert_approx(f.vehicle_3d.ghost, 1.0, 1e-5, "fall pure ghost");
        if bg3 > 0.15 && bg3 < 0.85 {
            saw_mid_fall = true;
        }
    }
    assert!(saw_mid_fall, "expected intermediate falling bg_w3 frames");
}

#[test]
fn home_to_economy_and_hidden_exhales_in_place_as_pure_ghost_without_camera_swing() {
    let mut eng = wake_engine();
    let mut t = 2.0;
    for _ in 0..HOME_STOP_VEHICLE {
        eng.handle_input(KodoInput::CommanderRotate(1), t);
    }
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    assert_approx(eng.frame().vehicle_3d.car_alpha, 1.0, 0.01, "home settled");
    assert_approx(eng.frame().vehicle_3d.ghost, 1.0, 0.001, "home ghost");

    // Pre-select Economy tab and enter Vehicle from Home Stop 3 Mode B Ghost.
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), t);
    eng.select_vehicle_tab(VehicleTab::Economy);

    let mut saw_mid_exhale = false;
    for frame_i in 0..90 {
        t += 1.0 / 60.0;
        eng.step(1.0 / 60.0, t);
        let v3 = eng.frame().vehicle_3d;
        assert_approx(v3.ghost, 1.0, 0.001, "Home->Economy must stay pure ghost");
        assert_approx(v3.yaw, 0.72, 0.005, "Home->Economy yaw pinned POSE_HOME");
        assert_approx(v3.pitch, 0.13, 0.005, "Home->Economy pitch pinned");
        assert_approx(v3.dist, 5.95, 0.01, "Home->Economy dist pinned");
        assert_approx(v3.cx, 400.0, 0.5, "Home->Economy cx pinned");
        assert_approx(v3.cy, 182.0, 0.5, "Home->Economy cy pinned");
        if frame_i < 20 && v3.car_alpha > 0.10 && v3.car_alpha < 0.90 {
            saw_mid_exhale = true;
        }
    }
    assert!(saw_mid_exhale, "expected smooth Home->Economy exhale");
    assert!(eng.frame().vehicle_3d.car_alpha <= 0.01);

    // Reverse trip Economy -> Home Stop 3 stays pure ghost at POSE_HOME and fades cleanly back in.
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t);
    for _ in 0..90 {
        t += 1.0 / 60.0;
        eng.step(1.0 / 60.0, t);
        let v3 = eng.frame().vehicle_3d;
        assert_approx(v3.ghost, 1.0, 0.001, "Economy->Home pure ghost");
        assert_approx(v3.yaw, 0.72, 0.005, "Economy->Home yaw POSE_HOME");
    }
    assert_approx(eng.frame().vehicle_3d.car_alpha, 1.0, 0.01, "home restored");

    // Home Stop 3 -> Settings (Hidden) also exhales in place as pure ghost without camera swing.
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    for _ in 0..60 {
        t += 1.0 / 60.0;
        eng.step(1.0 / 60.0, t);
        let v3 = eng.frame().vehicle_3d;
        assert_approx(v3.ghost, 1.0, 0.001, "Home->Settings pure ghost");
        assert_approx(v3.yaw, 0.72, 0.005, "Home->Settings yaw POSE_HOME");
    }
    assert!(eng.frame().vehicle_3d.car_alpha <= 0.01);
}

#[test]
fn home_device_horizon_open_mid_scroll_exhales_smoothly_and_relatches_on_close() {
    let mut eng = wake_engine();
    let mut t = 2.0;
    eng.set_paired_devices(&[
        crate::state::PairedDeviceUi::new("Driver iPhone", false, true),
        crate::state::PairedDeviceUi::new("Passenger iPhone", false, false),
    ]);
    for _ in 0..HOME_STOP_VEHICLE {
        eng.handle_input(KodoInput::CommanderRotate(1), t);
    }
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    assert_approx(eng.frame().vehicle_3d.car_alpha, 1.0, 0.01, "stop3 settled");

    // Rapidly rotate Stop 3 -> Stop 0 so bg_w3 is still > 0.50, then open Device Horizon mid-scroll.
    for _ in 0..HOME_STOP_VEHICLE {
        eng.handle_input(KodoInput::CommanderRotate(-1), t);
    }
    t += 1.0 / 60.0;
    eng.step(1.0 / 60.0, t);
    assert!(
        eng.frame().bg_weights[HOME_STOP_VEHICLE] > 0.50,
        "expected bg_w3 > 0.50 mid-scroll"
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t);
    assert!(eng.frame().pairing.horizon.is_device_horizon_open());

    // Frame 1 MUST smoothly exhale in place (never 1-frame snap to 0.0) as pure Mode B Ghost.
    t += 1.0 / 60.0;
    eng.step(1.0 / 60.0, t);
    let f1 = eng.frame().vehicle_3d;
    assert!(
        f1.car_alpha > 0.25,
        "Device Horizon mid-scroll open must exhale smoothly, not 1-frame snap (got {})",
        f1.car_alpha
    );
    assert_approx(f1.ghost, 1.0, 0.001, "horizon open stays pure ghost");
    assert_approx(f1.yaw, 0.72, 0.005, "horizon open stays POSE_HOME");

    // Settle on Stop 0 with Horizon open -> close Horizon -> scrolling back to Stop 3 re-latches 1:1.
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert!(eng.frame().vehicle_3d.car_alpha <= 0.01);
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t);
    t += 1.0 / 60.0;
    eng.step(1.0 / 60.0, t);
    for _ in 0..HOME_STOP_VEHICLE {
        eng.handle_input(KodoInput::CommanderRotate(1), t);
    }
    for _ in 0..45 {
        t += 1.0 / 60.0;
        eng.step(1.0 / 60.0, t);
        let f = eng.frame();
        assert_approx(
            f.vehicle_3d.car_alpha,
            f.bg_weights[HOME_STOP_VEHICLE],
            1e-5,
            "post-horizon-close scroll re-latches 1:1 bg_w3",
        );
    }
}

fn drag_touch(eng: &mut KodoEngine, x0: f32, y0: f32, x1: f32, y1: f32, t: f64) -> f64 {
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: x0,
            y: y0,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: x1,
            y: y1,
        },
        t + 0.02,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: x1,
            y: y1,
        },
        t + 0.12,
    );
    t + 0.12
}

fn flick_touch(eng: &mut KodoEngine, x0: f32, y0: f32, x1: f32, y1: f32, t: f64) -> f64 {
    let mid_x = (x0 + x1) * 0.5;
    let mid_y = (y0 + y1) * 0.5;
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: x0,
            y: y0,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: mid_x,
            y: mid_y,
        },
        t + 0.016,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: x1,
            y: y1,
        },
        t + 0.032,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: x1,
            y: y1,
        },
        t + 0.044,
    );
    t + 0.044
}

#[test]
fn maintenance_left_stage_touch_orbit_clamps_pitch_and_isolates_right_column() {
    let (mut eng, mut t) = setup_parked_maint_engine();
    t = step_frames(&mut eng, 150, 1.0 / 60.0, t);
    let base = eng.frame().vehicle_3d;

    // 1. Touch drag inside left 3D stage (`x < 344, y >= 64`): natural direct-manipulation sign
    //    (rightward +dx decreases yaw so the near car side tracks right with the finger),
    //    unrestricted 360 deg rotation, clamped pitch `[0.08, 1.48]`, and zero right-column leak.
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 160.0,
            y: 260.0,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 260.0,
            y: 310.0,
        },
        t + 0.02,
    );
    let after_move = eng.frame().vehicle_3d;
    assert_approx(
        wrap_angle_delta(after_move.yaw - base.yaw),
        -100.0 * 0.011,
        0.02,
        "left-stage dx=+100px rotates yaw -1.10 rad immediately (near surface tracks right)",
    );
    assert_approx(
        after_move.pitch,
        (base.pitch + 50.0 * 0.008).clamp(0.08, 1.48),
        0.02,
        "left-stage dy=+50px updates pitch immediately",
    );

    // Extreme vertical drags clamp strictly inside [0.08, 1.48]; crossing over divider and
    // releasing over right column (`x=520`) MUST NOT open inline editor or change focused row!
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 520.0,
            y: 470.0,
        },
        t + 0.04,
    );
    assert!(eng.frame().vehicle_3d.pitch <= 1.48 + 1e-4);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 520.0,
            y: 20.0,
        },
        t + 0.06,
    );
    assert!(eng.frame().vehicle_3d.pitch >= 0.08 - 1e-4);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 520.0,
            y: 136.0,
        },
        t + 0.16,
    );
    assert!(!eng.frame().vehicle.maint_editing);
    assert_eq!(eng.frame().vehicle.maint_focus_row, 0);

    // 2. Full >360 deg multi-step orbit succeeds cleanly and holds angle on paused release.
    let before_spin = eng.frame().vehicle_3d.yaw;
    t = drag_touch(&mut eng, 50.0, 260.0, 750.0, 260.0, t + 0.20);
    assert_approx(
        wrap_angle_delta(eng.frame().vehicle_3d.yaw - before_spin),
        wrap_angle_delta(-700.0 * 0.011),
        0.03,
        "unrestricted >360 deg orbit",
    );
    let held_yaw = eng.frame().vehicle_3d.yaw;
    let _ = step_frames(&mut eng, 30, 1.0 / 60.0, t);
    assert_approx(
        eng.frame().vehicle_3d.yaw,
        held_yaw,
        0.001,
        "orbit holds steady after >65ms pre-lift pause",
    );
}

#[test]
fn maintenance_orbit_drag_direction_moves_near_car_surface_with_finger() {
    use crate::renderer::vehicle_3d::{
        Vehicle3dCameraParams, build_camera_mvp, project_world_to_screen,
    };

    let (mut eng, mut t) = setup_parked_maint_engine();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);

    for (row_idx, label, check_down_pitch) in [
        (0usize, "Oil", true),
        (1, "Tires", true),
        (2, "Scheduled", false), // Scheduled sits at pitch ceiling 1.48 rad
        (3, "Warnings", true),
    ] {
        if row_idx > 0 {
            eng.handle_input(KodoInput::CommanderRotate(1), t);
        }
        t = step_frames(&mut eng, 120, 1.0 / 60.0, t);
        let base = eng.frame().vehicle_3d;
        let cam0 = build_camera_mvp(Vehicle3dCameraParams {
            yaw: base.yaw,
            pitch: base.pitch,
            dist: base.dist,
            cx: base.cx,
            cy: base.cy,
            fov_px: base.fov,
            scale_fit: 1.0,
        });
        // Pick a representative point on the camera-facing near surface of the car body.
        let near_pt = [
            cam0.cam_dir[0] * 0.9,
            0.62 + cam0.cam_dir[1] * 0.5,
            cam0.cam_dir[2] * 0.9,
        ];
        let [sx0, sy0, _] = project_world_to_screen(near_pt, &cam0.mvp).expect("near pt projects");

        // Drag RIGHT (+25 px): near surface MUST move RIGHT (+screen_x).
        t = drag_touch(&mut eng, 140.0, 260.0, 165.0, 260.0, t);
        let right = eng.frame().vehicle_3d;
        let cam_r = build_camera_mvp(Vehicle3dCameraParams {
            yaw: right.yaw,
            pitch: right.pitch,
            dist: right.dist,
            cx: right.cx,
            cy: right.cy,
            fov_px: right.fov,
            scale_fit: 1.0,
        });
        let [sx_r, _, _] = project_world_to_screen(near_pt, &cam_r.mvp).expect("right projects");
        assert!(
            sx_r > sx0 + 1.0,
            "{label}: rightward drag (+dx) must move near car surface RIGHT (sx0={sx0:.2} -> sx_r={sx_r:.2})"
        );

        // Drag LEFT (-50 px from right): near surface MUST move LEFT (-screen_x).
        t = drag_touch(&mut eng, 165.0, 260.0, 115.0, 260.0, t);
        let left = eng.frame().vehicle_3d;
        let cam_l = build_camera_mvp(Vehicle3dCameraParams {
            yaw: left.yaw,
            pitch: left.pitch,
            dist: left.dist,
            cx: left.cx,
            cy: left.cy,
            fov_px: left.fov,
            scale_fit: 1.0,
        });
        let [sx_l, _, _] = project_world_to_screen(near_pt, &cam_l.mvp).expect("left projects");
        assert!(
            sx_l < sx0 - 1.0,
            "{label}: leftward drag (-dx) must move near car surface LEFT (sx0={sx0:.2} -> sx_l={sx_l:.2})"
        );

        // Return horizontally and test downward (+dy) pitch direction.
        t = drag_touch(&mut eng, 115.0, 260.0, 140.0, 260.0, t);
        if check_down_pitch {
            t = drag_touch(&mut eng, 140.0, 240.0, 140.0, 270.0, t);
            let down = eng.frame().vehicle_3d;
            let cam_d = build_camera_mvp(Vehicle3dCameraParams {
                yaw: down.yaw,
                pitch: down.pitch,
                dist: down.dist,
                cx: down.cx,
                cy: down.cy,
                fov_px: down.fov,
                scale_fit: 1.0,
            });
            let [_, sy_d, _] = project_world_to_screen(near_pt, &cam_d.mvp).expect("down projects");
            assert!(
                sy_d > sy0 + 0.5,
                "{label}: downward drag (+dy) must move near car surface DOWN (sy0={sy0:.2} -> sy_d={sy_d:.2})"
            );
        }
    }
}

#[test]
fn maintenance_orbit_turntable_fling_decays_pauses_catches_and_clamps_rails() {
    let (mut eng, mut t) = setup_parked_maint_engine();
    t = step_frames(&mut eng, 150, 1.0 / 60.0, t);

    // 1. Fast rightward flick launches negative-yaw coast (same direction as drag) with
    //    exponential decay and comes cleanly to rest.
    t = flick_touch(&mut eng, 80.0, 260.0, 200.0, 260.0, t);
    let y0 = eng.frame().vehicle_3d.yaw;
    t += 1.0 / 60.0;
    eng.step(1.0 / 60.0, t);
    let y1 = eng.frame().vehicle_3d.yaw;
    let d1 = wrap_angle_delta(y1 - y0);
    assert!(
        d1 < -0.05,
        "fast rightward flick must keep coasting in negative-yaw direction (d1={d1})"
    );
    t += 1.0 / 60.0;
    eng.step(1.0 / 60.0, t);
    let y2 = eng.frame().vehicle_3d.yaw;
    let d2 = wrap_angle_delta(y2 - y1);
    assert!(
        d2 < 0.0 && d2.abs() < d1.abs(),
        "turntable fling must decay monotonically (d1={d1}, d2={d2})"
    );
    t = step_frames(&mut eng, 180, 1.0 / 60.0, t);
    let settled = eng.frame().vehicle_3d.yaw;
    t = step_frames(&mut eng, 20, 1.0 / 60.0, t);
    assert_approx(
        eng.frame().vehicle_3d.yaw,
        settled,
        1e-4,
        "fling settles to complete rest",
    );

    // 2. TouchDown mid-spin catches the car dead under the finger with zero angle jump, and
    //    lifting without dragging does not switch the Maintenance focus row!
    t = flick_touch(&mut eng, 80.0, 260.0, 220.0, 260.0, t);
    t += 1.0 / 60.0;
    eng.step(1.0 / 60.0, t);
    let caught_yaw = eng.frame().vehicle_3d.yaw;
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 180.0,
            y: 340.0,
        },
        t + 0.01,
    );
    assert_approx(
        eng.frame().vehicle_3d.yaw,
        caught_yaw,
        1e-4,
        "TouchDown mid-spin freezes without angle jump",
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 180.0,
            y: 340.0,
        },
        t + 0.03,
    );
    t = step_frames(&mut eng, 20, 1.0 / 60.0, t + 0.03);
    assert_approx(
        eng.frame().vehicle_3d.yaw,
        caught_yaw,
        1e-4,
        "car remains stopped after tap-catch release",
    );
    assert_eq!(
        eng.frame().vehicle.maint_focus_row,
        0,
        "tap-to-catch must not switch Maintenance focus row underneath finger"
    );

    // 3. Fast vertical fling clamps cleanly to [0.08, 1.48] and zeroes pitch velocity on rail hit.
    t = flick_touch(&mut eng, 160.0, 140.0, 160.0, 380.0, t);
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert_approx(eng.frame().vehicle_3d.pitch, 1.48, 0.002, "pitch top rail");
    t = flick_touch(&mut eng, 160.0, 420.0, 160.0, 80.0, t);
    let _ = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    assert!(
        eng.frame().vehicle_3d.pitch >= 0.08 - 1e-4 && eng.frame().vehicle_3d.pitch <= 1.48 + 1e-4,
        "vertical fling must stay strictly inside [0.08, 1.48] (got {})",
        eng.frame().vehicle_3d.pitch
    );
}

#[test]
fn maintenance_orbit_fling_stops_on_cancel_row_change_and_reverse_0ms() {
    let (mut eng, mut t) = setup_parked_maint_engine();
    t = step_frames(&mut eng, 150, 1.0 / 60.0, t);

    // 1. TouchEventKind::Cancel stops with strictly zero fling.
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 80.0,
            y: 260.0,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 220.0,
            y: 260.0,
        },
        t + 0.02,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Cancel,
            x: 220.0,
            y: 260.0,
        },
        t + 0.03,
    );
    let cancel_yaw = eng.frame().vehicle_3d.yaw;
    t = step_frames(&mut eng, 20, 1.0 / 60.0, t + 0.03);
    assert_approx(
        eng.frame().vehicle_3d.yaw,
        cancel_yaw,
        1e-4,
        "Cancel must not launch fling",
    );

    // 2. Row change mid-fling kills fling and smoothly unwinds to Row 1 preset.
    t = flick_touch(&mut eng, 80.0, 260.0, 220.0, 260.0, t);
    t += 1.0 / 60.0;
    eng.step(1.0 / 60.0, t);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.01);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.02);
    assert_eq!(eng.frame().vehicle.maint_focus_row, 1);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t + 0.02);
    assert_approx(
        eng.frame().vehicle_3d.yaw,
        2.40,
        0.02,
        "row change mid-fling unwinds cleanly to Tires yaw",
    );
    assert_approx(
        eng.frame().vehicle_3d.pitch,
        0.42,
        0.02,
        "row change mid-fling unwinds cleanly to Tires pitch",
    );

    // 3. Reverse mid-fling snaps fling + orbit + car_alpha to 0 at 0 ms and stays stopped on exit.
    t = flick_touch(&mut eng, 80.0, 260.0, 220.0, 260.0, t);
    t += 1.0 / 60.0;
    eng.step(1.0 / 60.0, t);
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.01);
    assert_eq!(eng.frame().vehicle_3d.car_alpha, 0.0);
    assert_approx(
        eng.frame().vehicle_3d.yaw,
        2.40,
        0.02,
        "reverse 0ms clears fling + orbit",
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.02);
    let _ = step_frames(&mut eng, 40, 1.0 / 60.0, t + 0.02);
    assert_approx(
        eng.frame().vehicle_3d.yaw,
        2.40,
        0.02,
        "post-reverse exit does not resume prior fling",
    );
}

#[test]
fn maintenance_orbit_resets_on_row_edit_exit_reverse_and_ignores_ieloop() {
    let (mut eng, mut t) = setup_parked_maint_engine();
    enable_ieloop(&mut eng, 0, t);
    eng.select_vehicle_tab(VehicleTab::Maintenance);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);

    // 1. Orbit Row 0 -> switching to Row 1 smoothly springs orbit back to 0.0 onto Row 1 preset.
    t = drag_touch(&mut eng, 140.0, 260.0, 260.0, 310.0, t);
    assert!(wrap_angle_delta(eng.frame().vehicle_3d.yaw - 2.74).abs() > 1.0);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.02);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.04);
    assert_eq!(eng.frame().vehicle.maint_focus_row, 1);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t + 0.04);
    assert_approx(
        eng.frame().vehicle_3d.yaw,
        2.40,
        0.02,
        "row change reset yaw",
    );
    assert_approx(
        eng.frame().vehicle_3d.pitch,
        0.42,
        0.02,
        "row change reset pitch",
    );

    // 2. Orbit Row 1 -> enter inline edit resets orbit; orbit inside edit -> exit edit resets.
    t = drag_touch(&mut eng, 140.0, 260.0, 240.0, 220.0, t);
    assert!(wrap_angle_delta(eng.frame().vehicle_3d.yaw - 2.40).abs() > 0.8);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.02);
    assert!(eng.frame().vehicle.maint_editing);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t + 0.02);
    assert_approx(eng.frame().vehicle_3d.yaw, 2.40, 0.02, "edit enter reset");

    t = drag_touch(&mut eng, 140.0, 260.0, 240.0, 220.0, t);
    assert!(wrap_angle_delta(eng.frame().vehicle_3d.yaw - 2.40).abs() > 0.8);
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.02);
    assert!(!eng.frame().vehicle.maint_editing);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t + 0.02);
    assert_approx(eng.frame().vehicle_3d.yaw, 2.40, 0.02, "edit exit reset");

    // 3. Orbit Row 1 -> Reverse snaps orbit offset & car_alpha to 0 at 0 ms before any step().
    t = drag_touch(&mut eng, 150.0, 260.0, 250.0, 260.0, t);
    assert!(wrap_angle_delta(eng.frame().vehicle_3d.yaw - 2.40).abs() > 0.8);
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.02);
    assert_eq!(eng.frame().vehicle_3d.car_alpha, 0.0);
    assert_approx(
        eng.frame().vehicle_3d.yaw,
        2.40,
        0.02,
        "reverse 0ms orbit clear",
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.04);
    t = step_frames(&mut eng, 40, 1.0 / 60.0, t + 0.04);

    // 4. Orbit Row 1 -> leaving Maintenance (to i-ELOOP) resets orbit smoothly; i-ELOOP strictly
    //    ignores left-stage touch drags (locked calm side profile!).
    t = drag_touch(&mut eng, 150.0, 260.0, 250.0, 260.0, t);
    eng.select_vehicle_tab(VehicleTab::IEloop);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    let iel_base = eng.frame().vehicle_3d;
    assert_approx(
        iel_base.yaw,
        core::f32::consts::FRAC_PI_2,
        0.02,
        "ieloop yaw",
    );
    assert_approx(iel_base.pitch, 0.025, 0.01, "ieloop pitch");
    let _ = drag_touch(&mut eng, 160.0, 240.0, 280.0, 320.0, t);
    assert_approx(
        eng.frame().vehicle_3d.yaw,
        iel_base.yaw,
        1e-4,
        "ieloop locked yaw",
    );
    assert_approx(
        eng.frame().vehicle_3d.pitch,
        iel_base.pitch,
        1e-4,
        "ieloop locked pitch",
    );
}

#[test]
fn maintenance_3d_presets_center_bundled_car_silhouette_at_172px_without_clipping() {
    use crate::glcar::{BUNDLED_DEFAULT_GLCAR_BYTES, load_glcar_from_bytes};
    use crate::renderer::vehicle_3d::{
        Vehicle3dCameraParams, build_camera_mvp, project_world_to_screen,
    };

    let mesh = load_glcar_from_bytes(BUNDLED_DEFAULT_GLCAR_BYTES).expect("bundled glcar loads");
    let (mut eng, mut t) = setup_parked_maint_engine();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);

    for (row_idx, label) in [
        (0usize, "Oil"),
        (1, "Tires"),
        (2, "Scheduled"),
        (3, "Warnings"),
    ] {
        if row_idx > 0 {
            eng.handle_input(KodoInput::CommanderRotate(1), t);
        }
        assert_eq!(eng.frame().vehicle.maint_focus_row, row_idx);
        t = step_frames(&mut eng, 120, 1.0 / 60.0, t);
        let v3 = eng.frame().vehicle_3d;
        let cam = build_camera_mvp(Vehicle3dCameraParams {
            yaw: v3.yaw,
            pitch: v3.pitch,
            dist: v3.dist,
            cx: v3.cx,
            cy: v3.cy,
            fov_px: v3.fov,
            scale_fit: mesh.header.scale_fit,
        });
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        for v in &mesh.vertices {
            let [sx, _sy, _cw] = project_world_to_screen(v.pos, &cam.mvp)
                .expect("every car vertex projects in front of camera");
            min_x = min_x.min(sx);
            max_x = max_x.max(sx);
        }
        let mid_x = (min_x + max_x) * 0.5;
        assert!(
            min_x >= 4.0 && max_x <= 340.0,
            "{label} silhouette clips left stage [0, 344]: x=[{min_x:.2}, {max_x:.2}]"
        );
        assert!(
            (mid_x - 172.0).abs() <= 1.5,
            "{label} silhouette midpoint {mid_x:.2} not centered at 172.0 +/- 1.5 px (x=[{min_x:.2}, {max_x:.2}])"
        );
    }
}

#[test]
fn vehicle_3d_holds_steady_during_carplay_idr_wait_for_ieloop_maint_and_home_stop3() {
    // 1. Vehicle -> i-ELOOP -> CarPlay (video_ready=false): 3D car must stay at 1.0 opacity
    //    for a full 1.0 s IDR wait instead of fading out in ~400 ms, then hide once dissolved.
    let mut eng = wake_engine();
    let mut t = 2.0;
    enable_ieloop(&mut eng, 0, t);
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    eng.handle_input(KodoInput::CarPlayVideoReady(false), t);
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), t);
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert_eq!(eng.frame().screen, Screen::Vehicle);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::IEloop);
    assert!(eng.frame().vehicle_3d.car_alpha > 0.99);

    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(
        eng.frame().vehicle_3d.car_alpha > 0.99,
        "i-ELOOP 3D car prematurely faded during 1s CarPlay IDR wait: car_alpha={:.3}",
        eng.frame().vehicle_3d.car_alpha
    );
    assert!(eng.frame().vehicle_w > 0.99);

    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    let _ = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert!(
        eng.frame().vehicle_3d.car_alpha < 0.02,
        "i-ELOOP 3D car must hide after CarPlay IDR dissolve completes: car_alpha={:.3}",
        eng.frame().vehicle_3d.car_alpha
    );

    // 2. Vehicle -> Maintenance -> CarPlay (video_ready=false): same hold guarantee.
    let (mut eng, mut t) = setup_parked_maint_engine();
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    eng.handle_input(KodoInput::CarPlayVideoReady(false), t);
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert!(eng.frame().vehicle_3d.car_alpha > 0.99);

    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(
        eng.frame().vehicle_3d.car_alpha > 0.99,
        "Maintenance 3D car prematurely faded during 1s CarPlay IDR wait: car_alpha={:.3}",
        eng.frame().vehicle_3d.car_alpha
    );

    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    let _ = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert!(
        eng.frame().vehicle_3d.car_alpha < 0.02,
        "Maintenance 3D car must hide after CarPlay IDR dissolve completes: car_alpha={:.3}",
        eng.frame().vehicle_3d.car_alpha
    );

    // 3. Home Stop 3 (Vehicle ghost) -> CarPlay (video_ready=false): ghost must stay steady.
    let mut eng = wake_engine();
    let mut t = 2.0;
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    eng.handle_input(KodoInput::CarPlayVideoReady(false), t);
    for _ in 0..3 {
        eng.handle_input(KodoInput::CommanderRotate(1), t);
        t += 0.05;
    }
    t = step_frames(&mut eng, 120, 1.0 / 60.0, t);
    assert_eq!(eng.frame().screen, Screen::Home);
    let baseline_alpha = eng.frame().vehicle_3d.car_alpha;
    assert!(
        baseline_alpha > 0.15,
        "expected visible Home Stop 3 3D ghost before CarPlay entry, got {baseline_alpha:.3}"
    );

    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(
        (eng.frame().vehicle_3d.car_alpha - baseline_alpha).abs() < 0.02,
        "Home Stop 3 3D ghost faded during 1s CarPlay IDR wait: before={baseline_alpha:.3} after={:.3}",
        eng.frame().vehicle_3d.car_alpha
    );

    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    let _ = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert!(
        eng.frame().vehicle_3d.car_alpha < 0.02,
        "Home Stop 3 3D ghost must hide after CarPlay IDR dissolve completes: car_alpha={:.3}",
        eng.frame().vehicle_3d.car_alpha
    );
}

#[test]
fn vehicle_3d_carplay_idr_hold_preserves_hidden_subpages_and_scheduled_scan_wave() {
    // 1. Vehicle -> Maintenance -> WarningsList (car hidden) -> CarPlay IDR wait must NEVER
    //    materialize a spurious 3D car after nav_stack resets to NavRoute::CarPlay.
    let (mut eng, mut t) = setup_parked_maint_engine();
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    eng.handle_input(KodoInput::CarPlayVideoReady(false), t);
    // Enter Maintenance pane and scroll to Row 3 (Warnings), then open WarningsList.
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    for _ in 0..3 {
        eng.handle_input(KodoInput::CommanderRotate(1), t);
        t += 0.05;
    }
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(eng.nav_route(), NavRoute::VehicleWarningsList);
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    assert!(eng.frame().vehicle_3d.car_alpha < 0.02);

    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    assert!(
        eng.frame().vehicle_3d.car_alpha < 0.02,
        "WarningsList -> CarPlay Frame 0 must keep 3D car hidden"
    );
    let _ = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert!(
        eng.frame().vehicle_3d.car_alpha < 0.02,
        "WarningsList -> CarPlay IDR wait must not materialize 3D car: car_alpha={:.3}",
        eng.frame().vehicle_3d.car_alpha
    );

    // 2. Home with Device Horizon open mid-scroll (bg_w3 > 0, car exhaled to 0) -> CarPlay IDR wait
    //    must keep 3D car hidden even after prepare_screen_departure closes Horizon.
    let mut eng = wake_engine();
    let mut t = 2.0;
    eng.set_paired_devices(&[
        crate::state::PairedDeviceUi::new("Driver iPhone", false, true),
        crate::state::PairedDeviceUi::new("Passenger iPhone", false, false),
    ]);
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    eng.handle_input(KodoInput::CarPlayVideoReady(false), t);
    for _ in 0..HOME_STOP_VEHICLE {
        eng.handle_input(KodoInput::CommanderRotate(1), t);
    }
    t = step_frames(&mut eng, 90, 1.0 / 60.0, t);
    assert!(eng.frame().vehicle_3d.car_alpha > 0.95);
    for _ in 0..HOME_STOP_VEHICLE {
        eng.handle_input(KodoInput::CommanderRotate(-1), t);
    }
    t += 1.0 / 60.0;
    eng.step(1.0 / 60.0, t);
    assert!(eng.frame().bg_weights[HOME_STOP_VEHICLE] > 0.50);
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t);
    assert!(eng.frame().pairing.horizon.is_device_horizon_open());
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert!(eng.frame().vehicle_3d.car_alpha < 0.02);

    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    let _ = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert!(
        eng.frame().vehicle_3d.car_alpha < 0.02,
        "Home Horizon -> CarPlay IDR wait must not materialize 3D car: car_alpha={:.3}",
        eng.frame().vehicle_3d.car_alpha
    );

    // 3. Maintenance -> Row 2 (Scheduled) -> CarPlay IDR wait must keep scan_z active on Frame 0
    //    and throughout the wait (no hard snap to VEHICLE_3D_SCAN_INACTIVE_Z).
    let (mut eng, mut t) = setup_parked_maint_engine();
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    eng.handle_input(KodoInput::CarPlayVideoReady(false), t);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    for _ in 0..2 {
        eng.handle_input(KodoInput::CommanderRotate(1), t);
        t += 0.05;
    }
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert_eq!(eng.frame().vehicle.maint_focus_row, 2);
    assert!(
        eng.frame().vehicle_3d.scan_z > -50.0,
        "expected active Scheduled scan wave before CarPlay entry, got {}",
        eng.frame().vehicle_3d.scan_z
    );

    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    assert!(
        eng.frame().vehicle_3d.scan_z > -50.0,
        "Scheduled scan wave snapped off on Frame 0 of CarPlay IDR wait: scan_z={}",
        eng.frame().vehicle_3d.scan_z
    );
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert!(
        eng.frame().vehicle_3d.scan_z > -50.0,
        "Scheduled scan wave snapped off during 1s CarPlay IDR wait: scan_z={}",
        eng.frame().vehicle_3d.scan_z
    );

    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    let _ = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert!(eng.frame().vehicle_3d.scan_z < -50.0);
    assert!(eng.frame().vehicle_3d.car_alpha < 0.02);
}
