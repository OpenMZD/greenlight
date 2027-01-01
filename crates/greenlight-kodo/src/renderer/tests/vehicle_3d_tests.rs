// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit and mock-GL tests for the generic GLES2 3D vehicle renderer, lazy VBO/IBO upload gate,
//! Mode B Horizon Ghost Z-prepass, 2D fallback, Maintenance seam scrim, and i-ELOOP Concept B.

use core::f32::consts::FRAC_PI_2;
use std::path::Path;
use std::sync::atomic::Ordering;

use super::{Gc2000TestHarness, assert_gc2000_frame_budget, mock_gl};
use crate::glcar::bundled_default_glcar;
use crate::msdf::{FontWeight, MsdfAtlas, TextBatcher};
use crate::renderer::geometry::StackStr;
use crate::renderer::gl::{
    GL_CLAMP_TO_EDGE, GL_COLOR_BUFFER_BIT, GL_DEPTH_BUFFER_BIT, GL_DEPTH_COMPONENT16, GL_LEQUAL,
    GL_LESS, GL_LINEAR, GL_ONE, GL_ONE_MINUS_SRC_ALPHA, GL_RGBA, GL_UNSIGNED_BYTE, GLuint,
};
use crate::renderer::vehicle::ieloop::IeloopVisual;
use crate::renderer::vehicle::ieloop_battery::{
    BATT_IY1, BATT_X0, BATT_X1, BATT_Y65, IELOOP_RESISTOR_PTS, format_ieloop_batt_soc,
    ieloop_batt_accent_rgb, ieloop_batt_fill_top_y, ieloop_bypass_arch_active,
    ieloop_show_65pct_ticks,
};
use crate::renderer::vehicle::ieloop_nodes::{
    IELOOP_ALT_CX, IELOOP_ALT_R, IELOOP_BYPASS_ARC_CTRL, IELOOP_BYPASS_ARC_END,
    IELOOP_BYPASS_ARC_START, IELOOP_CAP_CX, IELOOP_CAP_PCT_100_FONT_PX, IELOOP_CAP_PCT_FONT_PX,
    IELOOP_CAP_R, IELOOP_CAP_RING_THICK, IELOOP_LOAD_CX, IELOOP_LOAD_R, IELOOP_SPINE_Y,
    ieloop_cap_pct_font_px,
};
use crate::renderer::vehicle::{
    RGB_AMBER_RIB, RGB_AMBER_WARM, RGB_EMERALD, RGB_MINT_SOFT, RGB_SILVER_COOL, RGB_SKY_CYAN,
    eval_quad,
};
use crate::renderer::vehicle_3d::shaders::{
    CAR_FRAG, CAR_GHOST_FRAG, CAR_SSAA_BLIT_FRAG, CAR_SSAA_BLIT_VERT,
};
use crate::renderer::vehicle_3d::{
    Aabb3, SSAA_COMPACT_FBO_H, SSAA_COMPACT_FBO_W, SSAA_SCALE_DEN, SSAA_SCALE_NUM, SSAA_WIDE_FBO_H,
    SSAA_WIDE_FBO_W, Vehicle3dCameraParams, build_camera_mvp, build_camera_mvp_for_subrect,
    build_conservative_mesh_aabbs, compute_ssaa_logical_rect, project_world_to_screen,
    select_ssaa_bucket_dims,
};
use crate::state::{
    Direct12vSub, HOME_STOP_VEHICLE, HardKey, IeloopElectricalState, IgnitionState, KodoInput,
    KodoMaintenanceSchedules, PairedDeviceUi, PowertrainTelemetry, RecentDriveEntry, Screen,
    VehicleGear, VehicleTab, VehicleZone,
};
use mzd_protocol::{
    DCDC_FLAG_CTL_START, DCDC_FLAG_DIR_CNNCT_RLY, EEM_VALID_CLUSTER_AVG, EEM_VALID_DCDC,
    EEM_VALID_IELOOP_BARS, EEM_VALID_IELOOP_TOTALS, EEM_VALID_REGEN_EQUIP, EEM_VALID_UNITS,
    EnergyEconomyEvent,
};

fn seed_ieloop_3d_engine(h: &mut Gc2000TestHarness, batt_soc_x10: Option<u16>) {
    h.engine.set_has_depth_buffer(true);
    h.engine
        .handle_input(KodoInput::WakeSleep { awake: true }, h.now);
    h.engine
        .handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), h.now);
    h.engine.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            coolant_temp_c: Some(88),
            engine_rpm: Some(1_850),
            odometer_km: Some(98_420),
            ..PowertrainTelemetry::default()
        }),
        h.now,
    );
    h.engine.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_REGEN_EQUIP
                | EEM_VALID_DCDC
                | EEM_VALID_IELOOP_BARS
                | EEM_VALID_IELOOP_TOTALS,
            regen_type: 2,
            cap_soc_pct_warn: 78,
            cap_charge_bar_lvl: 5,
            regen_bar_lvl: 4,
            regen_power_iel_raw: 1_500,
            elec_load_iel_raw: 340,
            dcdc_flags: DCDC_FLAG_CTL_START,
            regen_ctl_stat: 2,
            ..EnergyEconomyEvent::default()
        }),
        h.now,
    );
    h.engine.vehicle_telemetry_mut().batt_soc_preview_pct_x10 = batt_soc_x10;
    h.engine
        .vehicle_telemetry_mut()
        .stability
        .snap_batt_soc(batt_soc_x10.map(|v| f32::from(v) * 0.1));
}

#[test]
fn vehicle_3d_camera_projection_centers_target_honors_scale_fit_and_guards_behind_camera() {
    let cam = build_camera_mvp(Vehicle3dCameraParams {
        yaw: FRAC_PI_2,
        pitch: 0.025,
        dist: 5.45,
        cx: 400.0,
        cy: 244.0,
        fov_px: 680.0,
        scale_fit: 1.0,
    });
    let center = project_world_to_screen([0.0, 0.62, 0.0], &cam.mvp).expect("target in front");
    assert!((center[0] - 400.0).abs() < 0.5, "cx={}", center[0]);
    assert!((center[1] - 244.0).abs() < 0.5, "cy={}", center[1]);

    // Under yaw = +PI/2, +Z (nose) projects left of center and -Z (tail) projects right of center.
    let nose = project_world_to_screen([0.0, 0.62, 2.0], &cam.mvp).expect("nose");
    let tail = project_world_to_screen([0.0, 0.62, -2.0], &cam.mvp).expect("tail");
    assert!(nose[0] < 300.0 && tail[0] > 500.0);

    // scale_fit < 1.0 shrinks projected span symmetrically around (cx, cy).
    let cam_small = build_camera_mvp(Vehicle3dCameraParams {
        yaw: FRAC_PI_2,
        pitch: 0.025,
        dist: 5.45,
        cx: 400.0,
        cy: 244.0,
        fov_px: 680.0,
        scale_fit: 0.80,
    });
    let nose_small = project_world_to_screen([0.0, 0.62, 2.0], &cam_small.mvp).expect("nose small");
    assert!((400.0 - nose_small[0]) < (400.0 - nose[0]));

    // Behind-camera point and non-finite inputs fail closed cleanly to None.
    assert!(project_world_to_screen([12.0, 0.62, 0.0], &cam.mvp).is_none());
    assert!(project_world_to_screen([f32::NAN, 0.0, 0.0], &cam.mvp).is_none());
}

#[test]
fn vehicle_3d_lazy_upload_never_runs_on_boot_veil_reverse_or_economy_and_restores_gl_state() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    mock_gl::reset_counters();
    let mut h = Gc2000TestHarness::new();
    h.engine.set_has_depth_buffer(true);

    // 1. Cold Boot Veil renders with ZERO 3D car shader compile, VBO/IBO upload, or depth clear.
    h.engine
        .set_paired_devices(&[PairedDeviceUi::new("Driver iPhone", false, true)]);
    assert!(h.engine.try_arm_boot_veil());
    h.renderer.warm_boot_veil_fast_path();
    h.step_render(5);
    assert!(!h.renderer.is_vehicle_3d_program_ready());
    assert!(!h.renderer.is_vehicle_3d_mesh_uploaded());
    assert_eq!(mock_gl::DRAW_ELEMENTS_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::DEPTH_CLEAR_CALLS.load(Ordering::SeqCst), 0);

    // 2. FMVSS 111 Reverse renders with ZERO 3D draws or depth clears.
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: true }, h.now);
    h.engine.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        h.now,
    );
    h.step_render(16);
    assert!(!h.renderer.is_vehicle_3d_mesh_uploaded());
    assert_eq!(mock_gl::DRAW_ELEMENTS_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::DEPTH_CLEAR_CALLS.load(Ordering::SeqCst), 0);

    // 3. Vehicle -> Economy settled (car_alpha == 0) renders with ZERO 3D upload or depth clear.
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: false }, h.now);
    h.step_only(25);
    seed_ieloop_3d_engine(&mut h, Some(780));
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.engine.select_vehicle_tab(VehicleTab::Economy);
    h.step_only(90);
    assert!(h.engine.frame().vehicle_3d.car_alpha <= 0.005);
    mock_gl::reset_counters();
    h.renderer.render_frame(&h.engine, 0);
    assert!(!h.renderer.is_vehicle_3d_mesh_uploaded());
    assert_eq!(mock_gl::DRAW_ELEMENTS_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::DEPTH_CLEAR_CALLS.load(Ordering::SeqCst), 0);

    // 4. Home Stop 3 Mode B Horizon Ghost compiles ghost+blit shaders, allocates the shape-matched
    //    SSAA pool, uploads VBO/IBO ONCE, and runs a single 1-pass opaque draw inside SSAA Wide FBO!
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    while h.engine.frame().home_idx < HOME_STOP_VEHICLE {
        h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    }
    h.step_only(90);
    mock_gl::reset_counters();
    h.renderer.render_frame(&h.engine, 0);
    assert!(
        !h.renderer.is_vehicle_3d_depth_program_ready()
            && !h.renderer.is_vehicle_3d_program_ready()
            && h.renderer.is_vehicle_3d_ghost_program_ready()
            && h.renderer.is_vehicle_3d_ssaa_fbo_ready()
            && h.renderer.is_vehicle_3d_mesh_uploaded()
    );
    assert_eq!(
        mock_gl::ELEMENT_BUFFER_DATA_CALLS.load(Ordering::SeqCst),
        1,
        "static IBO must upload once"
    );
    assert_eq!(
        mock_gl::DRAW_ELEMENTS_CALLS.load(Ordering::SeqCst),
        1,
        "Mode B Horizon Ghost inside clean SSAA FBO must execute 1 single opaque pass"
    );
    assert_eq!(mock_gl::DEPTH_CLEAR_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(mock_gl::DEPTH_TEST_ENABLED.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::CULL_FACE_ENABLED.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::BOUND_ELEMENT_VBO.load(Ordering::SeqCst), 0);
    assert_gc2000_frame_budget("home:mode_b_horizon_ghost", h.renderer.last_stats());

    // 5. Steady i-ELOOP compiles main CAR_FRAG program and runs strictly 1 single opaque draw_elements call (0 re-uploads).
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.engine.select_vehicle_tab(VehicleTab::IEloop);
    h.step_only(90);
    mock_gl::reset_counters();
    h.renderer.render_frame(&h.engine, 0);
    assert!(h.renderer.is_vehicle_3d_program_ready());
    assert_eq!(mock_gl::ELEMENT_BUFFER_DATA_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(
        mock_gl::DRAW_ELEMENTS_CALLS.load(Ordering::SeqCst),
        1,
        "steady opaque i-ELOOP must execute 1 single draw_elements pass"
    );
    assert_eq!(mock_gl::DEPTH_CLEAR_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(mock_gl::DEPTH_TEST_ENABLED.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::CULL_FACE_ENABLED.load(Ordering::SeqCst), 0);
    assert_gc2000_frame_budget("vehicle:ieloop_3d", h.renderer.last_stats());
}

#[test]
fn vehicle_3d_falls_back_cleanly_to_2d_without_depth_buffer_and_protects_maint_seam() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    seed_ieloop_3d_engine(&mut h, Some(780));
    h.engine.set_has_depth_buffer(false);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.step_only(90);

    // 2D fallback on i-ELOOP when has_depth_buffer == false: 0 draw_elements, 0 depth clears, non-empty 2D art.
    mock_gl::reset_counters();
    h.renderer.render_frame(&h.engine, 0);
    assert!(!h.renderer.is_vehicle_3d_mesh_uploaded());
    assert_eq!(mock_gl::DRAW_ELEMENTS_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::DEPTH_CLEAR_CALLS.load(Ordering::SeqCst), 0);
    assert!(h.renderer.last_stats().ribbon_verts > 0);
    assert!(h.renderer.last_stats().text_verts > 0);

    // Switch depth16 ON -> Maintenance Oil, Tires, Scheduled, Warnings render 1-pass 3D + seam scrim!
    h.engine.set_has_depth_buffer(true);
    h.engine.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        h.now,
    );
    h.engine.select_vehicle_tab(VehicleTab::Maintenance);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    for (row_idx, label) in [
        (0, "maint:3d_oil"),
        (1, "maint:3d_tires"),
        (2, "maint:3d_scheduled"),
        (3, "maint:3d_warnings"),
    ] {
        if row_idx > 0 {
            h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
        }
        h.step_only(85);
        mock_gl::reset_counters();
        h.renderer.render_frame(&h.engine, 0);
        assert_eq!(
            mock_gl::DRAW_ELEMENTS_CALLS.load(Ordering::SeqCst),
            1,
            "{label} must run 1 opaque 3D pass"
        );
        assert_eq!(mock_gl::DEPTH_TEST_ENABLED.load(Ordering::SeqCst), 0);
        assert_eq!(mock_gl::CULL_FACE_ENABLED.load(Ordering::SeqCst), 0);
        assert!(h.renderer.last_stats().ribbon_verts > 0);
        assert!(h.renderer.last_stats().text_verts > 0);
        assert_gc2000_frame_budget(label, h.renderer.last_stats());
    }

    // Invalid custom .glcar path fails fast on load_car_pack_from_file, while set_custom_car_pack falls back.
    assert!(
        h.renderer
            .load_car_pack_from_file(Path::new("/nonexistent/missing.glcar"))
            .is_err()
    );
    h.renderer
        .set_custom_car_pack(Some(Path::new("/nonexistent/missing.glcar").to_path_buf()));
    assert!(!h.renderer.is_vehicle_3d_mesh_uploaded());
    h.renderer.render_frame(&h.engine, 0);
    assert!(
        h.renderer.is_vehicle_3d_mesh_uploaded(),
        "set_custom_car_pack must fall back cleanly to bundled default when path is missing"
    );
}

#[test]
fn ieloop_concept_b_battery_fill_65pct_ticks_fallback_and_resistor_geometry() {
    // 1. Bottom-up SOC fill math & empty/NaN rejection
    assert_eq!(ieloop_batt_fill_top_y(0.0), None);
    assert_eq!(ieloop_batt_fill_top_y(0.02), None);
    assert_eq!(ieloop_batt_fill_top_y(f32::NAN), None);
    let y50 = ieloop_batt_fill_top_y(0.50).expect("50% fill");
    assert!((y50 - (BATT_IY1 - 24.0)).abs() < 0.01);
    let y65 = ieloop_batt_fill_top_y(0.65).expect("65% fill");
    assert!((y65 - BATT_Y65).abs() < 0.01);

    // 2. 65% unlock side ticks fire STRICTLY on Charging12V && soc <= 650
    let chg = IeloopElectricalState::Direct12V(Direct12vSub::Charging12V);
    assert!(ieloop_show_65pct_ticks(chg, Some(620)));
    assert!(ieloop_show_65pct_ticks(chg, Some(650)));
    assert!(!ieloop_show_65pct_ticks(chg, Some(651)));
    assert!(!ieloop_show_65pct_ticks(chg, None));
    assert!(!ieloop_show_65pct_ticks(
        IeloopElectricalState::Direct12V(Direct12vSub::HighLoad),
        Some(620)
    ));
    assert!(!ieloop_show_65pct_ticks(
        IeloopElectricalState::Regenerating,
        Some(620)
    ));

    // 3. Bypass arch active strictly for Direct12V modes; Stage 2 Regenerating and CapacitorSupply
    //    keep bypass arch OFF and 12 V battery cell mint-soft.
    assert!(ieloop_bypass_arch_active(chg));
    assert!(ieloop_bypass_arch_active(IeloopElectricalState::Direct12V(
        Direct12vSub::Normal
    )));
    assert!(ieloop_bypass_arch_active(IeloopElectricalState::Direct12V(
        Direct12vSub::DcDcStandby
    )));
    assert!(!ieloop_bypass_arch_active(
        IeloopElectricalState::Regenerating
    ));
    assert!(!ieloop_bypass_arch_active(
        IeloopElectricalState::CapacitorSupply
    ));
    assert!(!ieloop_bypass_arch_active(IeloopElectricalState::EngineOff));
    assert_eq!(
        ieloop_batt_accent_rgb(IeloopElectricalState::Regenerating),
        RGB_MINT_SOFT
    );
    assert_eq!(
        ieloop_batt_accent_rgb(IeloopElectricalState::CapacitorSupply),
        RGB_MINT_SOFT
    );
    assert_eq!(ieloop_batt_accent_rgb(chg), RGB_AMBER_WARM);
    assert_ne!(
        ieloop_batt_accent_rgb(chg),
        ieloop_batt_accent_rgb(IeloopElectricalState::Direct12V(Direct12vSub::HighLoad))
    );

    let mut buf = StackStr::<128>::new();
    format_ieloop_batt_soc(&mut buf, Some(62));
    assert_eq!(buf.as_str(), "62%");
    format_ieloop_batt_soc(&mut buf, None);
    assert_eq!(buf.as_str(), "--");
    assert!(!buf.as_str().contains('\u{2014}'));

    // 4. L0 IEEE/ANSI 10-point zig-zag resistor fits squarely inside load_r = 25.0 with >= 9 px margin
    assert_eq!(IELOOP_RESISTOR_PTS.len(), 10);
    for &(dx, dy) in &IELOOP_RESISTOR_PTS {
        let r = (dx * dx + dy * dy).sqrt();
        assert!(
            r <= 15.0,
            "resistor vertex ({dx}, {dy}) radius {r} too close to load_r=25"
        );
    }

    // 5. Render both Charging12V (62%) and None fallback live through KodoRenderer
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    seed_ieloop_3d_engine(&mut h, Some(620));
    h.engine.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_REGEN_EQUIP | EEM_VALID_DCDC | EEM_VALID_IELOOP_TOTALS,
            regen_type: 2,
            dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
            dcdc_soc_chrg_over_u_rq: 17,
            elec_load_iel_raw: 350,
            ..EnergyEconomyEvent::default()
        }),
        h.now,
    );
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.step_only(90);
    h.renderer.render_frame(&h.engine, 0);
    let st_chg = h.renderer.last_stats();
    assert!(st_chg.draw_calls <= 8 && st_chg.ribbon_verts > 0 && st_chg.text_verts > 0);

    h.engine.vehicle_telemetry_mut().batt_soc_preview_pct_x10 = None;
    h.engine
        .vehicle_telemetry_mut()
        .stability
        .snap_batt_soc(None);
    h.step_render(4);
    let st_none = h.renderer.last_stats();
    assert!(st_none.draw_calls <= 8 && st_none.ribbon_verts > 0 && st_none.text_verts > 0);
}

#[test]
fn vehicle_3d_suppresses_2d_fallback_flash_on_reverse_exit_small_dt_and_home_scroll() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Measure reference 2D fallback ribbon counts on i-ELOOP and Maintenance (`has_depth_buffer = false`).
    let mut h_2d = Gc2000TestHarness::new();
    seed_ieloop_3d_engine(&mut h_2d, Some(780));
    h_2d.engine.set_has_depth_buffer(false);
    h_2d.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h_2d.now);
    h_2d.step_only(90);
    h_2d.renderer.render_frame(&h_2d.engine, 0);
    let ieloop_2d_verts = h_2d.renderer.last_stats().ribbon_verts;

    h_2d.engine.select_vehicle_tab(VehicleTab::Maintenance);
    h_2d.step_only(40);
    h_2d.renderer.render_frame(&h_2d.engine, 0);
    let maint_2d_verts = h_2d.renderer.last_stats().ribbon_verts;

    // 1. Reverse -> Vehicle (i-ELOOP & Maintenance) frames 0..5 with has_depth_buffer=true:
    //    must never flash 100%-opacity 2D fallback wireframe car or 2D top-down chassis!
    let mut h = Gc2000TestHarness::new();
    seed_ieloop_3d_engine(&mut h, Some(780));
    for (tab, fallback_verts, label) in [
        (VehicleTab::IEloop, ieloop_2d_verts, "Reverse->i-ELOOP"),
        (VehicleTab::Maintenance, maint_2d_verts, "Reverse->Maint"),
    ] {
        h.engine
            .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
        h.engine.select_vehicle_tab(tab);
        h.step_only(60);
        h.engine
            .handle_input(KodoInput::ReverseChanged { engaged: true }, h.now);
        h.step_only(12);
        h.engine
            .handle_input(KodoInput::ReverseChanged { engaged: false }, h.now);
        for frame_idx in 0..6 {
            h.now += 0.004;
            h.engine.step(0.004, h.now);
            h.renderer.render_frame(&h.engine, 0);
            let verts = h.renderer.last_stats().ribbon_verts;
            assert!(
                verts + 600 < fallback_verts,
                "{label} frame {frame_idx} flashed 2D fallback art (verts={verts}, 2d={fallback_verts})"
            );
        }
    }

    // 2. Economy -> i-ELOOP & Economy -> Maintenance on a fast 4 ms input-woken frame:
    //    car_alpha <= 0.005, yet 2D fallback wireframe/chassis must stay suppressed!
    for (tab, fallback_verts, label) in [
        (VehicleTab::IEloop, ieloop_2d_verts, "Economy->i-ELOOP"),
        (VehicleTab::Maintenance, maint_2d_verts, "Economy->Maint"),
    ] {
        h.engine.select_vehicle_tab(VehicleTab::Economy);
        h.step_only(90);
        assert!(h.engine.frame().vehicle_3d.car_alpha <= 0.005);
        h.engine.select_vehicle_tab(tab);
        h.now += 0.004;
        h.engine.step(0.004, h.now);
        assert!(h.engine.frame().vehicle_3d.car_alpha <= 0.005);
        h.renderer.render_frame(&h.engine, 0);
        let verts = h.renderer.last_stats().ribbon_verts;
        assert!(
            verts + 600 < fallback_verts,
            "{label} at dt=4ms flashed 2D fallback art (verts={verts}, 2d={fallback_verts})"
        );
    }

    // 3. Home Stop 2 -> Stop 3 initial scroll frames: 2D kinetic pulse stays off when 3D is active.
    let mut h_home_2d = Gc2000TestHarness::new();
    h_home_2d.engine.set_has_depth_buffer(false);
    let mut h_home_3d = Gc2000TestHarness::new();
    h_home_3d.engine.set_has_depth_buffer(true);
    for hx in [&mut h_home_2d, &mut h_home_3d] {
        hx.engine
            .handle_input(KodoInput::GoScreen(Screen::Home), hx.now);
        hx.step_only(45);
        while hx.engine.frame().home_idx < HOME_STOP_VEHICLE - 1 {
            hx.engine
                .handle_input(KodoInput::CommanderRotate(1), hx.now);
        }
        hx.step_only(45);
        hx.engine
            .handle_input(KodoInput::CommanderRotate(1), hx.now);
    }
    let mut saw_mid_bg3 = false;
    for _ in 0..48 {
        h_home_2d.now += 0.004;
        h_home_2d.engine.step(0.004, h_home_2d.now);
        h_home_3d.now += 0.004;
        h_home_3d.engine.step(0.004, h_home_3d.now);
        let bg3 = h_home_3d.engine.frame().bg_weights[HOME_STOP_VEHICLE];
        if bg3 > 0.03 {
            saw_mid_bg3 = true;
            assert!(
                (h_home_3d.engine.frame().vehicle_3d.car_alpha - bg3).abs() <= 1e-4,
                "Home Stop 2->3 scroll must track bg_w3 1:1 without double-spring lag (alpha={}, bg3={bg3})",
                h_home_3d.engine.frame().vehicle_3d.car_alpha
            );
            h_home_2d.renderer.render_frame(&h_home_2d.engine, 0);
            h_home_3d.renderer.render_frame(&h_home_3d.engine, 0);
            assert!(
                h_home_3d.renderer.last_stats().ribbon_verts
                    < h_home_2d.renderer.last_stats().ribbon_verts,
                "Home Stop 2->3 scroll frame must omit 2D fallback kinetic pulse when 3D is enabled"
            );
        }
    }
    assert!(
        saw_mid_bg3,
        "expected at least one scroll frame with bg_w3 > 0.03"
    );
}

#[test]
fn vehicle_3d_to_live_external_carplay_honors_gc2000_nv12_ribbon_budget() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    seed_ieloop_3d_engine(&mut h, Some(780));
    h.engine
        .handle_input(KodoInput::CarPlayConnected(true), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    h.renderer.set_external_carplay_texture(Some((91, true)));

    for (label, setup_tab) in [
        ("Vehicle(i-ELOOP,3D)->CarPlay", Some(VehicleTab::IEloop)),
        (
            "Vehicle(Maintenance,3D)->CarPlay",
            Some(VehicleTab::Maintenance),
        ),
        ("Home(Stop3,3D)->CarPlay", None),
    ] {
        if let Some(tab) = setup_tab {
            h.engine
                .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
            h.engine.select_vehicle_tab(tab);
        } else {
            h.engine
                .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
            while h.engine.frame().home_idx < HOME_STOP_VEHICLE {
                h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
            }
        }
        h.step_only(60);
        h.renderer.render_frame(&h.engine, 0);
        assert_gc2000_frame_budget(label, h.renderer.last_stats());

        h.engine
            .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
        let mut saw_ext_dissolve = false;
        for step_idx in 0..35 {
            h.step_only(1);
            mock_gl::reset_counters();
            h.renderer.render_frame(&h.engine, 0);
            let st = h.renderer.last_stats();
            assert_gc2000_frame_budget(label, st);
            if st.sampled_ext_carplay_composite() {
                saw_ext_dissolve = true;
                assert_eq!(
                    mock_gl::DRAW_ELEMENTS_CALLS.load(Ordering::SeqCst),
                    0,
                    "{label} step {step_idx} must skip 3D draw_elements over live NV12 CarPlay"
                );
                assert_eq!(
                    mock_gl::DEPTH_CLEAR_CALLS.load(Ordering::SeqCst),
                    0,
                    "{label} step {step_idx} must skip depth clear over live NV12 CarPlay"
                );
            }
        }
        assert!(
            saw_ext_dissolve,
            "{label} must exercise live external-OES CarPlay dissolve frames"
        );
    }
}

#[test]
fn gl_clear_depth_dispatch_prefers_core_symbol_for_desktop_vs_gles2_contexts() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Desktop OpenGL 2.1 (`!is_gles`) must pick `glClearDepth` even when `glClearDepthf` is non-null.
    let gl_desktop = mock_gl::make_gl(mock_gl::MODE_DESKTOP_GL21);
    assert!(!gl_desktop.is_gles);
    mock_gl::reset_counters();
    unsafe {
        gl_desktop.clear_depth(1.0);
    }
    assert_eq!(mock_gl::CLEAR_DEPTH_D_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(mock_gl::CLEAR_DEPTHF_CALLS.load(Ordering::SeqCst), 0);

    // OpenGL ES 2.0 (`is_gles`) must pick `glClearDepthf` even when `glClearDepth` is non-null.
    let gl_es = mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000);
    assert!(gl_es.is_gles);
    mock_gl::reset_counters();
    unsafe {
        gl_es.clear_depth(1.0);
    }
    assert_eq!(mock_gl::CLEAR_DEPTHF_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(mock_gl::CLEAR_DEPTH_D_CALLS.load(Ordering::SeqCst), 0);
}

fn assert_two_pass_car_draw(
    log: &[mock_gl::DrawElementsCall],
    expected_fbo: GLuint,
    depth_prog_id: u32,
    pass_b_prog_id: u32,
    label: &str,
) {
    assert_eq!(log.len(), 2, "{label}: must execute exactly 2 passes");
    assert_eq!(log[0].fbo, expected_fbo);
    assert_eq!(log[0].prog, depth_prog_id);
    assert_eq!(
        log[0].vaa_mask, 0b0011,
        "{label}: Pass A must enable ONLY a_pos + a_wheel (zero a_norm/a_mat fetch)"
    );
    assert!(!log[0].color_mask_r, "{label}: Pass A must mask color");
    assert!(log[0].depth_mask, "{label}: Pass A must write depth");
    assert!(log[0].count > 1000);

    assert_eq!(log[1].fbo, expected_fbo);
    assert_eq!(log[1].prog, pass_b_prog_id);
    assert_eq!(log[1].vaa_mask, 0b1111);
    assert!(log[1].color_mask_r, "{label}: Pass B must enable color");
    assert!(
        !log[1].depth_mask,
        "{label}: Pass B must lock depth writes (GL_LEQUAL)"
    );
    assert_eq!(log[1].count, log[0].count);
}

fn assert_single_pass_ssaa_draw(
    log: &[mock_gl::DrawElementsCall],
    expected_fbo: GLuint,
    expected_prog: GLuint,
    label: &str,
) {
    assert_eq!(log.len(), 1, "{label}: SSAA must execute 1 single pass");
    assert_eq!(log[0].fbo, expected_fbo, "{label}: wrong SSAA FBO bucket");
    assert_eq!(log[0].prog, expected_prog, "{label}: wrong 3D shader prog");
    assert_eq!(log[0].vaa_mask, 0b1111, "{label}: expected full VAA mask");
    assert!(
        log[0].color_mask_r && log[0].depth_mask && !log[0].blend(),
        "{label}: SSAA pass must write color+depth with GL_BLEND disabled"
    );
}

#[test]
fn vehicle_3d_depth_prepass_uses_minimal_depth_and_ghost_programs_and_drop_frees_all_three() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    mock_gl::reset_counters();
    let (main_prog_id, ghost_prog_id, blit_prog_id);
    let (wide_fbo, wide_tex, wide_rbo, compact_fbo, compact_tex, compact_rbo);
    {
        let mut h = Gc2000TestHarness::new();
        seed_ieloop_3d_engine(&mut h, Some(780));
        h.engine
            .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
        while h.engine.frame().home_idx < HOME_STOP_VEHICLE {
            h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
        }
        h.step_only(90);

        // 1. Steady Mode B Ghost (ghost >= 0.995) inside clean transparent SSAA Wide FBO uses
        //    single-pass OpaqueGhost (1 glDrawElements, GL_BLEND OFF, depthMask=TRUE) + 1 blit.
        mock_gl::reset_counters();
        h.renderer.render_frame(&h.engine, 0);
        assert!(h.renderer.is_vehicle_3d_ghost_program_ready());
        assert!(h.renderer.is_vehicle_3d_ssaa_fbo_ready());
        assert!(h.renderer.is_vehicle_3d_ssaa_blit_program_ready());
        let (mp, dp, gp) = h.renderer.vehicle_3d_program_ids();
        assert!(mp.is_none() && dp.is_none());
        ghost_prog_id = gp.expect("dedicated ghost 3D program ready");
        blit_prog_id = h
            .renderer
            .vehicle_3d_ssaa_blit_program_id()
            .expect("SSAA blit program ready");
        let ((wf, wt, wr, ww, wh), (cf, ct, cr, cw, ch)) = h
            .renderer
            .vehicle_3d_ssaa_pool_ids()
            .expect("SSAA pool ready");
        assert_eq!((ww, wh), (SSAA_WIDE_FBO_W, SSAA_WIDE_FBO_H));
        assert_eq!((cw, ch), (SSAA_COMPACT_FBO_W, SSAA_COMPACT_FBO_H));
        wide_fbo = wf;
        wide_tex = wt;
        wide_rbo = wr;
        compact_fbo = cf;
        compact_tex = ct;
        compact_rbo = cr;
        assert_single_pass_ssaa_draw(
            &mock_gl::take_draw_elements_log(),
            wide_fbo,
            ghost_prog_id,
            "ssaa_mode_b_ghost",
        );

        // 2. Mid-glide Home -> Vehicle (0.01 < ghost < 0.995) inside SSAA uses 1-pass CAR_FRAG.
        h.engine
            .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
        h.engine.select_vehicle_tab(VehicleTab::IEloop);
        h.step_only(8);
        let mid_ghost = h.engine.frame().vehicle_3d.ghost;
        assert!(mid_ghost > 0.01 && mid_ghost < 0.995);
        mock_gl::reset_counters();
        h.renderer.render_frame(&h.engine, 0);
        let (mp, _, _) = h.renderer.vehicle_3d_program_ids();
        main_prog_id = mp.expect("main 3D program ready on cross-morph glide");
        assert_ne!(main_prog_id, ghost_prog_id);
        assert_single_pass_ssaa_draw(
            &mock_gl::take_draw_elements_log(),
            wide_fbo,
            main_prog_id,
            "ssaa_home_to_vehicle_glide",
        );

        // 3. Steady i-ELOOP renders into Wide FBO; Maintenance renders into Compact FBO!
        h.step_only(90);
        mock_gl::reset_counters();
        h.renderer.render_frame(&h.engine, 0);
        assert_single_pass_ssaa_draw(
            &mock_gl::take_draw_elements_log(),
            wide_fbo,
            main_prog_id,
            "ssaa_ieloop",
        );

        h.engine.select_vehicle_tab(VehicleTab::Maintenance);
        h.step_only(90);
        mock_gl::reset_counters();
        h.renderer.render_frame(&h.engine, 0);
        assert_single_pass_ssaa_draw(
            &mock_gl::take_draw_elements_log(),
            compact_fbo,
            main_prog_id,
            "ssaa_maintenance",
        );

        mock_gl::reset_counters();
    }

    // 4. Dropping KodoRenderer must delete ALL compiled programs AND BOTH Wide + Compact FBOs.
    let deleted = mock_gl::take_deleted_programs();
    assert!(
        [main_prog_id, ghost_prog_id, blit_prog_id]
            .iter()
            .all(|id| deleted.contains(id))
    );
    let del_fbos = mock_gl::take_deleted_framebuffers();
    let del_texs = mock_gl::take_deleted_textures();
    let del_rbos = mock_gl::take_deleted_renderbuffers();
    assert!(del_fbos.contains(&wide_fbo) && del_fbos.contains(&compact_fbo));
    assert!(del_texs.contains(&wide_tex) && del_texs.contains(&compact_tex));
    assert!(del_rbos.contains(&wide_rbo) && del_rbos.contains(&compact_rbo));
}

#[test]
fn vehicle_3d_direct_fbo_fallback_preserves_two_pass_ghost_and_glide() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    mock_gl::reset_counters();
    let depth_prog_id;
    {
        let mut h2 = Gc2000TestHarness::new();
        seed_ieloop_3d_engine(&mut h2, Some(780));
        h2.engine
            .handle_input(KodoInput::GoScreen(Screen::Home), h2.now);
        while h2.engine.frame().home_idx < HOME_STOP_VEHICLE {
            h2.engine
                .handle_input(KodoInput::CommanderRotate(1), h2.now);
        }
        h2.step_only(90);
        mock_gl::reset_counters();
        mock_gl::FORCE_MAX_SURFACE_DIM.store(512, Ordering::SeqCst);
        h2.renderer.render_frame(&h2.engine, 0);
        assert!(!h2.renderer.is_vehicle_3d_ssaa_fbo_ready());
        let (_, dp, gp) = h2.renderer.vehicle_3d_program_ids();
        depth_prog_id = dp.expect("depth program compiled on direct fallback");
        assert_two_pass_car_draw(
            &mock_gl::take_draw_elements_log(),
            0,
            depth_prog_id,
            gp.expect("ghost program ready"),
            "direct_fallback_mode_b_ghost",
        );
        h2.engine
            .handle_input(KodoInput::GoScreen(Screen::Vehicle), h2.now);
        h2.engine.select_vehicle_tab(VehicleTab::IEloop);
        h2.step_only(8);
        mock_gl::reset_counters();
        h2.renderer.render_frame(&h2.engine, 0);
        let (mp, _, _) = h2.renderer.vehicle_3d_program_ids();
        assert_two_pass_car_draw(
            &mock_gl::take_draw_elements_log(),
            0,
            depth_prog_id,
            mp.expect("main program ready"),
            "direct_fallback_glide",
        );
        mock_gl::reset_counters();
    }
    assert!(mock_gl::take_deleted_programs().contains(&depth_prog_id));
    mock_gl::reset_counters();
}

#[test]
fn vehicle_3d_post_reveal_prewarm_respects_boot_veil_reverse_and_depth_buffer_gates() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    mock_gl::reset_counters();
    let mut h = Gc2000TestHarness::new();
    h.engine.set_has_depth_buffer(true);

    // 1. Cold Boot Veil strictly blocks 3D prewarm even while core shaders warm post-revealFade.
    h.engine
        .set_paired_devices(&[PairedDeviceUi::new("Driver iPhone", false, true)]);
    assert!(h.engine.try_arm_boot_veil());
    h.renderer.warm_boot_veil_fast_path();
    h.step_render(25);
    h.warm_all();
    assert!(h.renderer.is_all_warmed());
    assert!(!h.renderer.is_vehicle_3d_warm_allowed());
    assert!(!h.renderer.warm_next_vehicle_3d_deferred());
    assert!(!h.renderer.is_vehicle_3d_program_ready());
    assert!(!h.renderer.is_vehicle_3d_depth_program_ready());
    assert!(!h.renderer.is_vehicle_3d_mesh_uploaded());

    // 2. FMVSS 111 Reverse strictly blocks 3D prewarm.
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: true }, h.now);
    h.engine.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        h.now,
    );
    h.step_render(40);
    assert!(!h.renderer.is_vehicle_3d_warm_allowed());
    assert!(!h.renderer.warm_next_vehicle_3d_deferred());
    assert!(!h.renderer.is_vehicle_3d_program_ready());

    // 3. Exit Reverse and dismiss Boot Veil into settled Home Stop 0 with depth16 OFF -> 3D prewarm stays blocked.
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: false }, h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    h.engine.set_has_depth_buffer(false);
    h.step_render(90);
    assert!(
        !h.engine.frame().boot_veil_visible(),
        "Boot Veil must have exited into settled Home"
    );
    assert!(!h.renderer.is_vehicle_3d_warm_allowed());
    assert!(!h.renderer.warm_next_vehicle_3d_deferred());
    assert!(!h.renderer.is_vehicle_3d_program_ready());

    // 4. Enable depth16 on settled Home Stop 0 -> incremental 11-step post-reveal 3D + SSAA warmup runs!
    h.engine.set_has_depth_buffer(true);
    h.step_render(15);
    assert!(h.renderer.is_vehicle_3d_warm_allowed());
    mock_gl::reset_counters();
    let mut steps = 0usize;
    while h.renderer.warm_next_vehicle_3d_deferred() {
        steps += 1;
        assert!(steps <= 16, "3D deferred prewarm must terminate cleanly");
    }
    assert_eq!(
        steps, 11,
        "expected 11 incremental steps (main/depth/ghost/ssaa_blit progs, mesh, ssaa_fbo, 4 mesh ISA variants, 1 blit ISA variant)"
    );
    assert!(h.renderer.is_vehicle_3d_warmed());
    assert!(h.renderer.is_vehicle_3d_program_ready());
    assert!(h.renderer.is_vehicle_3d_depth_program_ready());
    assert!(h.renderer.is_vehicle_3d_ghost_program_ready());
    assert!(h.renderer.is_vehicle_3d_ssaa_blit_program_ready());
    assert!(h.renderer.is_vehicle_3d_ssaa_fbo_ready());
    assert!(h.renderer.is_vehicle_3d_mesh_uploaded());
    assert_prewarm_depth_fbo_and_variants(&h);

    // 5. Scrolling to Home Stop 3 now incurs ZERO shader compile, ZERO IBO upload, and 1 SSAA pass!
    while h.engine.frame().home_idx < HOME_STOP_VEHICLE {
        h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    }
    h.step_only(90);
    mock_gl::reset_counters();
    h.renderer.render_frame(&h.engine, 0);
    assert_eq!(mock_gl::ELEMENT_BUFFER_DATA_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::DRAW_ELEMENTS_CALLS.load(Ordering::SeqCst), 1);
}

fn assert_prewarm_depth_fbo_and_variants(h: &Gc2000TestHarness) {
    let ((wf_fbo, wf_tex, _wf_rbo, wf_w, wf_h), (cf_fbo, cf_tex, cf_rbo, cf_w, cf_h)) = h
        .renderer
        .vehicle_3d_ssaa_pool_ids()
        .expect("offscreen shape-matched SSAA FBO pool must be prewarmed");
    assert_ne!(wf_fbo, 0);
    assert_ne!(cf_fbo, 0);
    assert_ne!(wf_fbo, cf_fbo);
    assert_eq!((wf_w, wf_h), (SSAA_WIDE_FBO_W, SSAA_WIDE_FBO_H));
    assert_eq!((cf_w, cf_h), (SSAA_COMPACT_FBO_W, SSAA_COMPACT_FBO_H));
    // Normal SSAA path predraws across BOTH Wide (Steps 7-8) and Compact (Steps 9-10) and the
    // downsample blit onto window-system FBO 0 (Step 11), so no extra 1x1 scratch FBO is allocated.
    assert!(h.renderer.vehicle_3d_prewarm_fbo_ids().is_none());
    assert_eq!(
        mock_gl::LAST_RBO_INTERNAL_FMT.load(Ordering::SeqCst),
        GL_DEPTH_COMPONENT16 as usize
    );
    assert_eq!(
        mock_gl::LAST_RBO_W.load(Ordering::SeqCst),
        SSAA_COMPACT_FBO_W as usize
    );
    assert_eq!(
        mock_gl::LAST_RBO_H.load(Ordering::SeqCst),
        SSAA_COMPACT_FBO_H as usize
    );
    assert_eq!(
        mock_gl::LAST_DEPTH_ATTACH_RBO.load(Ordering::SeqCst),
        cf_rbo
    );
    assert_eq!(
        mock_gl::LAST_TEX_FMT.load(Ordering::SeqCst),
        GL_RGBA as usize,
        "SSAA FBO pool must allocate GL_RGBA + DEPTH16 matching live offscreen 3D rendering"
    );
    assert_eq!(mock_gl::DEPTH_CLEAR_FBO0_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::DEPTH_CLEAR_CALLS.load(Ordering::SeqCst), 4);
    assert_eq!(mock_gl::FLUSH_CALLS.load(Ordering::SeqCst), 5);

    let (main_prog, depth_prog, ghost_prog) = h.renderer.vehicle_3d_program_ids();
    let blit_prog = h
        .renderer
        .vehicle_3d_ssaa_blit_program_id()
        .expect("SSAA blit program ready");
    let predraw_log = mock_gl::take_draw_elements_log();
    assert_eq!(predraw_log.len(), 4);
    assert_prewarm_4_pipeline_variants(
        &predraw_log,
        wf_fbo,
        cf_fbo,
        depth_prog.unwrap(),
        ghost_prog.unwrap(),
        main_prog.unwrap(),
        true,
    );

    // Step 11 must clear the 2x2 corner of BOTH Wide and Compact SSAA FBOs to (0,0,0,0) before
    // scissored 1x1 FBO 0 blits so etnaviv faults both TILED RS-resolve shadow BOs during idle prewarm.
    let clears = mock_gl::take_clear_log();
    for bucket_fbo in [wf_fbo, cf_fbo] {
        assert!(
            clears.iter().any(|c| {
                c.fbo == bucket_fbo
                    && c.mask == GL_COLOR_BUFFER_BIT
                    && c.rgba_bits == [0, 0, 0, 0]
                    && c.scissor_test
            }),
            "Step 11 must clear 2x2 corner of SSAA bucket {bucket_fbo} to transparent (0,0,0,0)"
        );
    }
    assert!(
        clears.iter().all(|c| c.fbo != 0),
        "prewarm must never call glClear on FBO 0"
    );

    let arrays_log = mock_gl::take_draw_arrays_log();
    assert_eq!(arrays_log.len(), 2);
    for (idx, expected_tex) in [(0usize, wf_tex), (1usize, cf_tex)] {
        let d = arrays_log[idx];
        assert_eq!(
            d.fbo, 0,
            "SSAA blit ISA prewarm must target window-system FBO 0 for exact etnaviv XRGB8888 key match"
        );
        assert_eq!(d.prog, blit_prog);
        assert_eq!(d.tex0, expected_tex);
        assert_eq!((d.vp_w, d.vp_h), (800, 480));
        assert!(d.blend() && d.scissor_test());
        assert!(!d.depth_test() && !d.cull_face());
        assert_eq!((d.blend_src, d.blend_dst), (GL_ONE, GL_ONE_MINUS_SRC_ALPHA));
    }
    assert_eq!(mock_gl::LAST_SCISSOR_X.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::LAST_SCISSOR_W.load(Ordering::SeqCst), 1);
    assert_post_prewarm_gl_state_restored();
}

fn assert_prewarm_4_pipeline_variants(
    log: &[mock_gl::DrawElementsCall],
    wide_fbo: GLuint,
    compact_fbo: GLuint,
    depth_prog: GLuint,
    ghost_prog: GLuint,
    main_prog: GLuint,
    ssaa_opaque_ghost: bool,
) {
    // 0: Pass A depth prepass (color_mask=FALSE, depth_mask=TRUE, LESS, blend=OFF, VAA 0..=1)
    assert_eq!(log[0].fbo, wide_fbo);
    assert_eq!(log[0].prog, depth_prog);
    assert_eq!(log[0].vaa_mask, 0b0011);
    assert!(!log[0].color_mask_r && log[0].depth_mask && log[0].depth_test() && log[0].cull_face());
    assert!(!log[0].blend() && log[0].depth_func == GL_LESS && log[0].count == 3);

    // 1: Mode B ghost (opaque 1-pass inside SSAA; blended Pass B on direct FBO fallback)
    assert_eq!(log[1].fbo, wide_fbo);
    assert_eq!(log[1].prog, ghost_prog);
    assert_eq!(log[1].vaa_mask, 0b1111);
    assert!(log[1].color_mask_r && log[1].depth_test() && log[1].cull_face());
    assert_eq!(log[1].depth_mask, ssaa_opaque_ghost);
    assert_eq!(log[1].blend(), !ssaa_opaque_ghost);
    assert_eq!(log[1].depth_func, GL_LEQUAL);
    assert_eq!(log[1].count, 3);

    // 2: Blended main cross-morph (color_mask=TRUE, depth_mask=FALSE, LEQUAL, blend=ON)
    assert_eq!(log[2].fbo, compact_fbo);
    assert_eq!(log[2].prog, main_prog);
    assert_eq!(log[2].vaa_mask, 0b1111);
    assert!(log[2].color_mask_r && !log[2].depth_mask && log[2].depth_test() && log[2].cull_face());
    assert!(log[2].blend() && log[2].depth_func == GL_LEQUAL && log[2].count == 3);
    assert_eq!(
        (log[2].blend_src, log[2].blend_dst),
        (GL_ONE, GL_ONE_MINUS_SRC_ALPHA)
    );

    // 3: Steady opaque main (color_mask=TRUE, depth_mask=TRUE, LEQUAL matching draw.rs, blend=OFF)
    assert_eq!(log[3].fbo, compact_fbo);
    assert_eq!(log[3].prog, main_prog);
    assert_eq!(log[3].vaa_mask, 0b1111);
    assert!(log[3].color_mask_r && log[3].depth_mask && log[3].depth_test() && log[3].cull_face());
    assert!(!log[3].blend() && log[3].depth_func == GL_LEQUAL && log[3].count == 3);
}

fn assert_post_prewarm_gl_state_restored() {
    assert_eq!(mock_gl::current_bound_fbo(), 0);
    assert_eq!(mock_gl::LAST_VIEWPORT_W.load(Ordering::SeqCst), 800);
    assert_eq!(mock_gl::LAST_VIEWPORT_H.load(Ordering::SeqCst), 480);
    assert_eq!(mock_gl::DEPTH_TEST_ENABLED.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::CULL_FACE_ENABLED.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::SCISSOR_TEST_ENABLED.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::BLEND_ENABLED.load(Ordering::SeqCst), 1);
    assert_eq!(
        mock_gl::current_blend_func(),
        (GL_ONE, GL_ONE_MINUS_SRC_ALPHA)
    );
    assert!(mock_gl::current_color_mask_r());
    assert!(mock_gl::current_depth_mask());
    assert_eq!(mock_gl::current_depth_func(), GL_LESS);
    assert_eq!(mock_gl::current_vaa_mask(), 0);
    assert_eq!(mock_gl::current_prog(), 0);
    assert_eq!(mock_gl::current_array_vbo(), 0);
    assert_eq!(mock_gl::BOUND_ELEMENT_VBO.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::current_active_tex_unit(), 0);
    assert_eq!(mock_gl::bound_tex_2d(0), 0);
}

#[test]
fn car_frag_and_ghost_shaders_stay_strictly_within_gc2000_isa_budget() {
    // 74c06ef CAR_FRAG was 6,739 bytes with 11 smoothstep(), 3 exp(), 1 sqrt() near GC2000's ISA ceiling.
    assert!(
        CAR_FRAG.len() < 6_500,
        "CAR_FRAG ({} B) must remain strictly leaner than 74c06ef (6,739 B)",
        CAR_FRAG.len()
    );
    assert!(
        CAR_FRAG.matches("smoothstep(").count() <= 2,
        "CAR_FRAG must share one bell-curve rimAA (<= 2 smoothstep calls)"
    );
    assert!(
        CAR_FRAG.matches("exp(").count() <= 2,
        "CAR_FRAG must stay <= 2 exp() calls"
    );
    assert_eq!(CAR_FRAG.matches("sqrt(").count(), 0);
    for src in [CAR_FRAG, CAR_GHOST_FRAG] {
        assert_eq!(src.matches("pow(").count(), 0);
        assert_eq!(src.matches("discard").count(), 0);
        assert!(src.contains("smoothstep(0.0, 0.22, ndotv)"));
        assert!(src.contains("v_wheel * 2.0"));
    }
}

#[test]
fn maint_single_focus_tabs_vs_actions_and_unified_editor_silk_slider() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    seed_ieloop_3d_engine(&mut h, Some(780));
    h.engine.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        h.now,
    );
    let mut scheds = KodoMaintenanceSchedules {
        oil_flexible: false,
        ..KodoMaintenanceSchedules::default()
    };
    scheds.oil.enabled = true;
    scheds.oil.interval_km = 8_047;
    h.engine
        .handle_input(KodoInput::MaintenanceSchedulesLoaded(scheds), h.now);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.step_only(30);
    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    assert_eq!(h.engine.frame().vehicle.tab, VehicleTab::Maintenance);
    assert_eq!(h.engine.frame().vehicle.zone, VehicleZone::Tabs);
    h.step_only(60);
    h.warm_all();

    // 1. Focus on top-bar Tabs: zero Maintenance row focus beams (strictly 1 focus highlight on screen).
    h.renderer.render_frame(&h.engine, 0);
    let tabs_stats = h.renderer.last_stats();
    assert_gc2000_frame_budget("maint:tabs_focused", tabs_stats);

    // 2. Drop into Maintenance Actions: focused row gains single delicate tapered focus beam.
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert_eq!(h.engine.frame().vehicle.zone, VehicleZone::Actions);
    h.step_only(15);
    h.renderer.render_frame(&h.engine, 0);
    let actions_stats = h.renderer.last_stats();
    assert_gc2000_frame_budget("maint:actions_focused", actions_stats);
    assert!(
        actions_stats.ribbon_verts > tabs_stats.ribbon_verts,
        "Actions focus beam should emit strictly more ribbon verts than unfocused Tabs ({} vs {})",
        actions_stats.ribbon_verts,
        tabs_stats.ribbon_verts
    );

    // 3. Open unified inline editor & enter Distance slider adjust (3-strand living silk slider).
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert!(h.engine.frame().vehicle.maint_editing);
    h.engine.handle_input(KodoInput::CommanderRotate(2), h.now);
    h.step_only(10);
    h.renderer.render_frame(&h.engine, 0);
    let editor_idle = h.renderer.last_stats();
    assert_gc2000_frame_budget("maint:editor_idle", editor_idle);

    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    h.step_only(10);
    assert!(h.engine.frame().vehicle.maint_adjusting);
    h.renderer.render_frame(&h.engine, 0);
    let editor_adj = h.renderer.last_stats();
    assert_gc2000_frame_budget("maint:editor_silk_adjust", editor_adj);
    assert!(
        editor_adj.ribbon_verts > editor_idle.ribbon_verts,
        "active living silk slider should emit more ribbon verts than rest slider ({} vs {})",
        editor_adj.ribbon_verts,
        editor_idle.ribbon_verts
    );
}

#[test]
fn economy_serene_empty_saved_history_and_early_drive_render_within_budget() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    h.engine
        .handle_input(KodoInput::WakeSleep { awake: true }, h.now);
    h.engine
        .handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Acc), h.now);
    h.engine.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        h.now,
    );
    h.engine.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_REGEN_EQUIP | EEM_VALID_UNITS,
            regen_type: 2,
            dist_unit_cfg: 2,
            fuel_unit_cfg: 2,
            ..EnergyEconomyEvent::default()
        }),
        h.now,
    );
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.step_only(30);
    h.engine.handle_input(KodoInput::CommanderRotate(2), h.now);
    assert_eq!(h.engine.frame().vehicle.tab, VehicleTab::Economy);
    h.step_only(60);
    h.warm_all();

    // 1. Engine off, zero live data, zero saved drives -> serene centered empty state.
    h.renderer.render_frame(&h.engine, 0);
    let empty_stats = h.renderer.last_stats();
    assert_gc2000_frame_budget("economy:serene_empty", empty_stats);
    assert!(empty_stats.text_verts > 0 && empty_stats.ribbon_verts > 0);

    // 2. Engine off WITH saved recent drives -> calm summary + Recent Drives pillars directly.
    for l100 in [7.8f32, 7.1, 7.4] {
        h.engine
            .vehicle_telemetry_mut()
            .recent_drives
            .push(RecentDriveEntry {
                l_per_100km: l100,
                dist_km: 18.2,
                utc_day: 20_500,
            });
    }
    h.step_only(5);
    h.renderer.render_frame(&h.engine, 0);
    let saved_stats = h.renderer.last_stats();
    assert_gc2000_frame_budget("economy:saved_only", saved_stats);
    assert!(saved_stats.ribbon_verts > 0 && saved_stats.text_verts > 0);
    assert!(saved_stats.ribbon_verts != empty_stats.ribbon_verts);

    // 3. Engine running (< 2 min, parked, avg present, inst None, n_pts < 2) -> calm early-drive view.
    h.engine.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_REGEN_EQUIP | EEM_VALID_UNITS | EEM_VALID_CLUSTER_AVG,
            regen_type: 2,
            dist_unit_cfg: 2,
            fuel_unit_cfg: 2,
            cluster_avg_fuel_raw: 740,
            ..EnergyEconomyEvent::default()
        }),
        h.now,
    );
    h.step_only(5);
    h.renderer.render_frame(&h.engine, 0);
    let early_stats = h.renderer.last_stats();
    assert_gc2000_frame_budget("economy:early_drive_parked", early_stats);
    assert!(early_stats.text_verts > 0 && early_stats.ribbon_verts > 0);
}

#[test]
fn vehicle_3d_boot_veil_to_direct_overlay_carplay_warms_via_sync_warmup_gate() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    mock_gl::reset_counters();
    let mut h = Gc2000TestHarness::new();
    h.engine.set_has_depth_buffer(true);

    // 1. Cold Boot Veil with paired phone -> core shaders warm, 3D stays strictly blocked.
    h.engine
        .set_paired_devices(&[PairedDeviceUi::new("Driver iPhone", false, true)]);
    assert!(h.engine.try_arm_boot_veil());
    h.renderer.warm_boot_veil_fast_path();
    h.step_render(30);
    h.warm_all();
    assert!(h.renderer.is_all_warmed());
    assert!(!h.renderer.is_vehicle_3d_warm_allowed());

    // 2. Paired iPhone auto-connects CarPlay + first IDR arrives -> ExitingToCarPlay renders
    //    via GLES until settled fullscreen CarPlay, leaving `vehicle_3d_warm_allowed == false`.
    h.engine
        .handle_input(KodoInput::CarPlayConnected(true), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    for _ in 0..90 {
        h.step_only(1);
        if h.engine.frame().screen == Screen::CarPlay
            && h.engine.frame().boot_veil.phase == crate::state::BootVeilPhase::Inactive
            && h.engine.frame().carplay.w >= 0.999
            && h.engine.frame().carplay.unblur >= 0.999
            && h.engine.frame().carplay.enter_from.is_none()
        {
            break;
        }
        h.renderer.render_frame(&h.engine, 0);
        // Must remain blocked through BOTH Stage A (veil fade) and Stage B (CarPlay lift).
        assert!(!h.renderer.is_vehicle_3d_warm_allowed());
    }
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);
    assert_eq!(
        h.engine.frame().boot_veil.phase,
        crate::state::BootVeilPhase::Inactive
    );
    assert!(
        !h.renderer.is_vehicle_3d_warm_allowed(),
        "DirectOverlay takes over on frame 1 of settled CarPlay while scroll settle hold is still non-zero"
    );

    // 3. DirectOverlay CarPlay bypasses `render_frame_with_map()`; calling `sync_warmup_gate()`
    //    on flips / idle wakeups settles the hold window and warms all 11 3D+SSAA steps with ZERO GLES swaps.
    mock_gl::reset_counters();
    let mut steps = 0usize;
    for _ in 0..35 {
        h.step_only(1);
        h.renderer.sync_warmup_gate(&h.engine);
        if h.renderer.warm_next_vehicle_3d_deferred() {
            steps += 1;
        }
    }
    assert_eq!(steps, 11);
    assert!(h.renderer.is_vehicle_3d_warm_allowed());
    assert!(h.renderer.is_vehicle_3d_warmed());
    assert_eq!(mock_gl::DEPTH_CLEAR_FBO0_CALLS.load(Ordering::SeqCst), 0);
    assert_post_prewarm_gl_state_restored();

    // 4. Reverse engagement immediately flips `vehicle_3d_warm_allowed` back to false via `sync_warmup_gate`.
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: true }, h.now);
    h.renderer.sync_warmup_gate(&h.engine);
    assert!(!h.renderer.is_vehicle_3d_warm_allowed());
}

#[test]
fn vehicle_3d_prewarm_fbo_bgra_fallback_incomplete_fallback_and_drop_cleanup() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Case A: SSAA exceeds GL_MAX_TEXTURE_SIZE (falls back to direct FBO 0 + 1x1 prewarm scratch FBO)
    // AND driver rejects GL_BGRA_EXT FBO -> cleans up rejected handles, falls back to GL_RGBA + DEPTH16.
    mock_gl::reset_counters();
    mock_gl::FORCE_MAX_SURFACE_DIM.store(1024, Ordering::SeqCst);
    mock_gl::FORCE_INCOMPLETE_DEPTH_FBO.store(1, Ordering::SeqCst);
    let mut h = Gc2000TestHarness::new();
    h.engine.set_has_depth_buffer(true);
    h.warm_all();
    h.step_render(90);
    assert!(h.renderer.is_vehicle_3d_warm_allowed());
    mock_gl::reset_counters();
    mock_gl::FORCE_MAX_SURFACE_DIM.store(512, Ordering::SeqCst);
    mock_gl::FORCE_INCOMPLETE_DEPTH_FBO.store(1, Ordering::SeqCst);
    let mut steps = 0usize;
    while h.renderer.warm_next_vehicle_3d_deferred() {
        steps += 1;
    }
    assert_eq!(steps, 11);
    assert!(h.renderer.is_vehicle_3d_warmed());
    assert!(h.renderer.vehicle_3d_ssaa_pool_ids().is_none());
    let (pf_fbo, pf_tex, pf_rbo) = h
        .renderer
        .vehicle_3d_prewarm_fbo_ids()
        .expect("GL_RGBA + DEPTH16 fallback FBO must succeed when GL_BGRA_EXT FBO is incomplete");
    assert_eq!(
        mock_gl::LAST_TEX_FMT.load(Ordering::SeqCst),
        GL_RGBA as usize
    );
    // Rejected BGRA attempt must have deleted its FBO, color tex, and depth RBO (zero leaks).
    assert_eq!(mock_gl::take_deleted_framebuffers().len(), 1);
    assert_eq!(mock_gl::take_deleted_textures().len(), 1);
    assert_eq!(mock_gl::take_deleted_renderbuffers().len(), 1);
    assert_post_prewarm_gl_state_restored();

    // Dropping KodoRenderer must cleanly destroy the dedicated scratch FBO.
    drop(h);
    let del_fbos = mock_gl::take_deleted_framebuffers();
    let del_texs = mock_gl::take_deleted_textures();
    let del_rbos = mock_gl::take_deleted_renderbuffers();
    assert!(del_fbos.contains(&pf_fbo));
    assert!(del_texs.contains(&pf_tex));
    assert!(del_rbos.contains(&pf_rbo));

    // Case B: Driver rejects ALL depth-attached FBOs -> cleans up SSAA + scratch FBOs, falls back to fbo_c cleanly.
    mock_gl::reset_counters();
    mock_gl::FORCE_INCOMPLETE_DEPTH_FBO.store(2, Ordering::SeqCst);
    let mut h2 = Gc2000TestHarness::new();
    h2.engine.set_has_depth_buffer(true);
    h2.warm_all();
    h2.step_render(90);
    mock_gl::reset_counters();
    mock_gl::FORCE_INCOMPLETE_DEPTH_FBO.store(2, Ordering::SeqCst);
    let mut steps_b = 0usize;
    while h2.renderer.warm_next_vehicle_3d_deferred() {
        steps_b += 1;
        assert!(steps_b <= 16);
    }
    assert_eq!(steps_b, 11);
    assert!(h2.renderer.is_vehicle_3d_warmed());
    assert!(h2.renderer.vehicle_3d_ssaa_pool_ids().is_none());
    assert!(h2.renderer.vehicle_3d_prewarm_fbo_ids().is_none());
    assert_eq!(mock_gl::DEPTH_CLEAR_CALLS.load(Ordering::SeqCst), 0);
    let log_b = mock_gl::take_draw_elements_log();
    assert_eq!(log_b.len(), 4);
    assert!(
        log_b
            .iter()
            .all(|e| e.fbo != 0 && !e.depth_test() && e.count == 3)
    );
    assert_post_prewarm_gl_state_restored();
    // All three failed depth-FBO attempts (SSAA RGBA + scratch BGRA + scratch RGBA) must free handles.
    assert_eq!(mock_gl::take_deleted_framebuffers().len(), 3);
    assert_eq!(mock_gl::take_deleted_renderbuffers().len(), 3);
    mock_gl::FORCE_INCOMPLETE_DEPTH_FBO.store(0, Ordering::SeqCst);
}

#[test]
fn vehicle_3d_ssaa_subrect_projection_parity_and_preset_orbit_containment() {
    use core::f32::consts::{PI, TAU};

    let mesh = bundled_default_glcar().expect("bundled mazda3 glcar");
    let aabbs = build_conservative_mesh_aabbs(&mesh);
    assert!(aabbs.len() >= 10 && aabbs.len() <= 36);

    // 1. Every mesh vertex (static AND rotated wheel vertices across 16 angles) lies inside an Aabb3.
    let eps = 1e-4f32;
    for v in &mesh.vertices {
        if (1..=4).contains(&v.wheel_id) {
            let wc = mesh.header.wheel_centers[usize::from(v.wheel_id - 1)];
            let dy = v.pos[1] - wc[1];
            let dz = v.pos[2] - wc[2];
            for step in 0..16 {
                let ang = (step as f32) * TAU / 16.0;
                let (s, c) = ang.sin_cos();
                let rp = [v.pos[0], wc[1] + dy * c - dz * s, wc[2] + dy * s + dz * c];
                assert!(
                    aabbs.iter().any(|b| {
                        rp[0] >= b.min[0] - eps
                            && rp[0] <= b.max[0] + eps
                            && rp[1] >= b.min[1] - eps
                            && rp[1] <= b.max[1] + eps
                            && rp[2] >= b.min[2] - eps
                            && rp[2] <= b.max[2] + eps
                    }),
                    "rotated wheel vertex {rp:?} escaped conservative SSAA AABBs"
                );
            }
        } else {
            let p = v.pos;
            assert!(
                aabbs.iter().any(|b| {
                    p[0] >= b.min[0] - eps
                        && p[0] <= b.max[0] + eps
                        && p[1] >= b.min[1] - eps
                        && p[1] <= b.max[1] + eps
                        && p[2] >= b.min[2] - eps
                        && p[2] <= b.max[2] + eps
                }),
                "body vertex {p:?} escaped conservative SSAA AABBs"
            );
        }
    }

    // 2. All canonical presets fit cleanly inside their shape-matched bucket with 0.000 px
    //    subrect shift (HOME/IELOOP/ECONOMY -> smaller-area Wide 768x256; Maintenance -> Compact 512x512).
    let presets = [
        (
            "HOME", 0.72f32, 0.13, 5.95, 400.0, 182.0, 620.0, true, 1.19f32,
        ),
        (
            "IELOOP", FRAC_PI_2, 0.025, 5.45, 400.0, 244.0, 680.0, true, 1.20,
        ),
        (
            "MAINT_OIL",
            2.74,
            1.06,
            8.65,
            162.4,
            266.0,
            640.0,
            false,
            1.49,
        ),
        (
            "MAINT_TIRES",
            2.40,
            0.42,
            8.55,
            154.9,
            274.0,
            640.0,
            false,
            1.49,
        ),
        (
            "MAINT_SCHED",
            PI,
            1.48,
            8.80,
            172.0,
            266.0,
            640.0,
            false,
            1.45,
        ),
        (
            "MAINT_WARN",
            2.58,
            0.34,
            8.35,
            152.6,
            274.0,
            640.0,
            false,
            1.49,
        ),
        ("ECONOMY", PI, 0.28, 10.6, 400.0, 260.0, 620.0, true, 1.49),
    ];
    let max_scale = (SSAA_SCALE_NUM as f32) / (SSAA_SCALE_DEN as f32);
    for (name, yaw, pitch, dist, cx, cy, fov_px, expect_wide, min_scale) in presets {
        let params = Vehicle3dCameraParams {
            yaw,
            pitch,
            dist,
            cx,
            cy,
            fov_px,
            scale_fit: mesh.header.scale_fit,
        };
        let full = build_camera_mvp(params);
        let rect = compute_ssaa_logical_rect(&aabbs, &full.mvp, SSAA_SCALE_DEN, 800, 480)
            .unwrap_or_else(|| panic!("{name} must produce valid logical rect"));
        let (fw, fh, vpw, vph) = select_ssaa_bucket_dims(rect)
            .unwrap_or_else(|| panic!("{name} must fit inside shape-matched SSAA pool"));
        let expected_bucket = if expect_wide {
            (SSAA_WIDE_FBO_W, SSAA_WIDE_FBO_H)
        } else {
            (SSAA_COMPACT_FBO_W, SSAA_COMPACT_FBO_H)
        };
        assert_eq!((fw, fh), expected_bucket, "{name} bucket mismatch");
        assert!(vpw >= rect.w && vpw <= fw && vph >= rect.h && vph <= fh);
        let eff_scale = ((vpw as f32) / (rect.w as f32)).min((vph as f32) / (rect.h as f32));
        assert!(
            eff_scale >= min_scale && eff_scale <= max_scale + 1e-4,
            "{name} expected [{min_scale:.2}x..={max_scale:.2}x] SSAA, got {eff_scale:.3}x ({vpw}x{vph} for {rect:?})"
        );
        let sub = build_camera_mvp_for_subrect(params, rect);
        for pt in [
            [0.0, 0.62, 0.0],
            mesh.header.engine_bay_anchor,
            mesh.header.wheel_centers[0],
            mesh.header.wheel_centers[3],
            mesh.header.bbox_min,
            mesh.header.bbox_max,
        ] {
            let [fx, fy, _] = project_world_to_screen(pt, &full.mvp).expect("full proj");
            let clip_x = sub.mvp[0] * pt[0] + sub.mvp[4] * pt[1] + sub.mvp[8] * pt[2] + sub.mvp[12];
            let clip_y = sub.mvp[1] * pt[0] + sub.mvp[5] * pt[1] + sub.mvp[9] * pt[2] + sub.mvp[13];
            let clip_w =
                sub.mvp[3] * pt[0] + sub.mvp[7] * pt[1] + sub.mvp[11] * pt[2] + sub.mvp[15];
            let sx = (rect.x as f32) + ((clip_x / clip_w) * 0.5 + 0.5) * (rect.w as f32);
            let sy = (rect.y as f32) + (0.5 - (clip_y / clip_w) * 0.5) * (rect.h as f32);
            assert!(
                (sx - fx).abs() < 1e-3 && (sy - fy).abs() < 1e-3,
                "{name} subrect mismatch: full=({fx},{fy}) sub=({sx},{sy})"
            );
        }
    }
}

#[test]
fn vehicle_3d_ssaa_orbit_containment_and_near_plane_fail_closed() {
    use core::f32::consts::TAU;

    let mesh = bundled_default_glcar().expect("bundled mazda3 glcar");
    let aabbs = build_conservative_mesh_aabbs(&mesh);

    // 1. Full 360 deg Maintenance orbit sweep across all 4 Maintenance poses fits with zero clipping.
    for (dist, cx, cy) in [
        (8.65f32, 162.4f32, 266.0f32),
        (8.55, 154.9, 274.0),
        (8.80, 172.0, 266.0),
        (8.35, 152.6, 274.0),
    ] {
        for yi in 0..36 {
            let yaw = (yi as f32) * TAU / 36.0;
            for pi_idx in 0..10 {
                let pitch = 0.08 + (pi_idx as f32) * (1.48 - 0.08) / 9.0;
                let full = build_camera_mvp(Vehicle3dCameraParams {
                    yaw,
                    pitch,
                    dist,
                    cx,
                    cy,
                    fov_px: 640.0,
                    scale_fit: mesh.header.scale_fit,
                });
                let rect = compute_ssaa_logical_rect(&aabbs, &full.mvp, SSAA_SCALE_DEN, 800, 480)
                    .unwrap_or_else(|| {
                        panic!("orbit yaw={yaw:.2} pitch={pitch:.2} failed logical rect")
                    });
                let (fw, fh, vpw, vph) = select_ssaa_bucket_dims(rect).unwrap_or_else(|| {
                    panic!("orbit yaw={yaw:.2} pitch={pitch:.2} exceeded SSAA pool")
                });
                assert!(
                    (fw, fh) == (SSAA_COMPACT_FBO_W, SSAA_COMPACT_FBO_H)
                        || (fw, fh) == (SSAA_WIDE_FBO_W, SSAA_WIDE_FBO_H),
                    "orbit yaw={yaw:.2} pitch={pitch:.2} must pick Compact or Wide bucket"
                );
                assert!(vpw >= rect.w && vpw <= fw && vph >= rect.h && vph <= fh);
                let eff_scale =
                    ((vpw as f32) / (rect.w as f32)).min((vph as f32) / (rect.h as f32));
                assert!(
                    eff_scale >= 1.34,
                    "orbit yaw={yaw:.2} pitch={pitch:.2} dropped below 1.34x ({eff_scale:.3}x)"
                );
            }
        }
    }

    // 4. Fail-closed guards: empty, behind-camera, near-plane (0.001 < cw <= NEAR_M=0.25), and oversized boxes return None.
    let cam_ieloop = build_camera_mvp(Vehicle3dCameraParams {
        yaw: FRAC_PI_2,
        pitch: 0.025,
        dist: 5.45,
        cx: 400.0,
        cy: 244.0,
        fov_px: 680.0,
        scale_fit: 1.0,
    });
    assert!(compute_ssaa_logical_rect(&[], &cam_ieloop.mvp, SSAA_SCALE_DEN, 800, 480).is_none());
    let behind = [Aabb3 {
        min: [10.0, 0.0, -1.0],
        max: [12.0, 1.0, 1.0],
    }];
    assert!(
        compute_ssaa_logical_rect(&behind, &cam_ieloop.mvp, SSAA_SCALE_DEN, 800, 480).is_none()
    );
    // Corner at x = 5.30 (eye is at x ~ 5.448, so cw ~ 0.15 m: strictly in front of eye > 0.001
    // yet strictly inside near clip plane <= NEAR_M = 0.25 m) must fail closed to None.
    let near_pt = [5.30f32, 0.62, 0.0];
    let near_proj = project_world_to_screen(near_pt, &cam_ieloop.mvp).expect("in front of eye");
    assert!(
        near_proj[2] > 0.001 && near_proj[2] <= 0.25,
        "expected cw in (0.001, 0.25], got {}",
        near_proj[2]
    );
    let straddling_near = [Aabb3 {
        min: [4.50, 0.50, -0.10],
        max: [5.30, 0.70, 0.10],
    }];
    assert!(
        compute_ssaa_logical_rect(&straddling_near, &cam_ieloop.mvp, SSAA_SCALE_DEN, 800, 480)
            .is_none()
    );
    assert!(compute_ssaa_logical_rect(&aabbs, &cam_ieloop.mvp, SSAA_SCALE_DEN, 100, 100).is_none());
}

#[test]
fn vehicle_3d_ssaa_fbo_clear_blit_and_gl_state_restore() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Happy path onto non-zero target_fbo (matches kodo_preview FBO as well as FBO 0):
    // verifies GL_RGBA + GL_DEPTH_COMPONENT16 + GL_LINEAR + GL_CLAMP_TO_EDGE, unscissored
    // transparent (0,0,0,0) clear, offscreen 3D render, premultiplied blit onto target_fbo,
    // and strict GL state restoration.
    mock_gl::reset_counters();
    let mut h = Gc2000TestHarness::new();
    seed_ieloop_3d_engine(&mut h, Some(780));
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.engine.select_vehicle_tab(VehicleTab::IEloop);
    h.step_only(90);
    mock_gl::reset_counters();
    let custom_target_fbo: GLuint = 77;
    h.renderer.render_frame(&h.engine, custom_target_fbo);

    let ((wide_fbo, wide_tex, _wide_rbo, ww, wh), (_cf, _ct, _cr, cw, ch)) = h
        .renderer
        .vehicle_3d_ssaa_pool_ids()
        .expect("SSAA pool must initialize cleanly");
    let blit_prog = h
        .renderer
        .vehicle_3d_ssaa_blit_program_id()
        .expect("SSAA blit program must compile");
    assert_eq!((ww, wh), (SSAA_WIDE_FBO_W, SSAA_WIDE_FBO_H));
    assert_eq!((cw, ch), (SSAA_COMPACT_FBO_W, SSAA_COMPACT_FBO_H));
    let ssaa_fbo = wide_fbo;
    let ssaa_tex = wide_tex;
    assert_eq!(
        mock_gl::LAST_TEX_FMT.load(Ordering::SeqCst),
        GL_RGBA as usize
    );
    assert_eq!(
        mock_gl::LAST_TEX_TYPE.load(Ordering::SeqCst),
        GL_UNSIGNED_BYTE as usize
    );
    assert_eq!(
        mock_gl::LAST_TEX_MIN_FILTER.load(Ordering::SeqCst),
        GL_LINEAR as usize
    );
    assert_eq!(
        mock_gl::LAST_TEX_MAG_FILTER.load(Ordering::SeqCst),
        GL_LINEAR as usize
    );
    assert_eq!(
        mock_gl::LAST_TEX_WRAP_S.load(Ordering::SeqCst),
        GL_CLAMP_TO_EDGE as usize
    );
    assert_eq!(
        mock_gl::LAST_TEX_WRAP_T.load(Ordering::SeqCst),
        GL_CLAMP_TO_EDGE as usize
    );
    assert_eq!(
        mock_gl::LAST_RBO_INTERNAL_FMT.load(Ordering::SeqCst),
        GL_DEPTH_COMPONENT16 as usize
    );
    assert_eq!(mock_gl::DEPTH_CLEAR_FBO0_CALLS.load(Ordering::SeqCst), 0);

    let clears = mock_gl::take_clear_log();
    assert!(
        clears.iter().any(|c| {
            c.fbo == ssaa_fbo
                && c.mask == (GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT)
                && c.rgba_bits == [0, 0, 0, 0]
                && !c.scissor_test
        }),
        "SSAA FBO must run unscissored fast-clear to (0, 0, 0, 0) + depth"
    );

    let blit_draws: Vec<_> = mock_gl::take_draw_arrays_log()
        .into_iter()
        .filter(|d| d.prog == blit_prog)
        .collect();
    assert_eq!(blit_draws.len(), 1);
    let bd = blit_draws[0];
    assert_eq!(bd.fbo, custom_target_fbo);
    assert_eq!(bd.tex0, ssaa_tex);
    assert_eq!((bd.vp_w, bd.vp_h), (800, 480));
    assert_eq!(bd.count, 4);
    assert!(bd.blend() && !bd.depth_test() && !bd.cull_face() && !bd.scissor_test());
    assert_eq!(
        (bd.blend_src, bd.blend_dst),
        (GL_ONE, GL_ONE_MINUS_SRC_ALPHA)
    );
    assert_eq!(mock_gl::current_bound_fbo(), custom_target_fbo);
    assert_eq!(mock_gl::SCISSOR_TEST_ENABLED.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::DEPTH_TEST_ENABLED.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::CULL_FACE_ENABLED.load(Ordering::SeqCst), 0);
}

fn assert_ssaa_fallback_to_direct_fbo0(
    inject_fault: impl FnOnce(),
    expected_deleted_handles: usize,
) {
    mock_gl::reset_counters();
    let mut h = Gc2000TestHarness::new();
    seed_ieloop_3d_engine(&mut h, Some(780));
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.step_only(90);
    mock_gl::reset_counters();
    inject_fault();
    h.renderer.render_frame(&h.engine, 0);
    assert!(!h.renderer.is_vehicle_3d_ssaa_fbo_ready());
    assert_eq!(
        mock_gl::take_deleted_framebuffers().len(),
        expected_deleted_handles
    );
    assert_eq!(
        mock_gl::take_deleted_textures().len(),
        expected_deleted_handles
    );
    assert_eq!(
        mock_gl::take_deleted_renderbuffers().len(),
        expected_deleted_handles
    );
    let log = mock_gl::take_draw_elements_log();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].fbo, 0);
}

#[test]
fn vehicle_3d_ssaa_fbo_incomplete_max_dim_and_oom_fallbacks_are_leak_free() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // 1. GL_FRAMEBUFFER_INCOMPLETE on Wide -> frees FBO/tex/RBO cleanly, renders directly onto FBO 0.
    assert_ssaa_fallback_to_direct_fbo0(
        || mock_gl::FORCE_INCOMPLETE_DEPTH_FBO.store(2, Ordering::SeqCst),
        1,
    );
    // 1b. Partial-pool failure: Wide (768x256) succeeds, Compact (512x512) fails -> must free BOTH
    //     Wide AND Compact handles (2 FBOs, 2 textures, 2 renderbuffers -> zero GPU handle leaks).
    assert_ssaa_fallback_to_direct_fbo0(
        || mock_gl::FORCE_INCOMPLETE_DEPTH_FBO.store(3, Ordering::SeqCst),
        2,
    );
    // 2. GPU reports GL_MAX_TEXTURE_SIZE < Wide/Compact -> zero allocations, renders directly onto FBO 0.
    assert_ssaa_fallback_to_direct_fbo0(
        || mock_gl::FORCE_MAX_SURFACE_DIM.store(512, Ordering::SeqCst),
        0,
    );
    // 3. Multi-op GL_OUT_OF_MEMORY during FBO storage (2 consecutive queued errors) -> frees
    //    FBO/tex/RBO cleanly, drains ALL queued errors, and renders directly onto FBO 0.
    assert_ssaa_fallback_to_direct_fbo0(
        || {
            mock_gl::FORCE_GL_ERROR_ONCE.store(0x0505, Ordering::SeqCst);
            mock_gl::FORCE_GL_ERROR_COUNT.store(2, Ordering::SeqCst);
        },
        1,
    );
    assert_eq!(
        mock_gl::FORCE_GL_ERROR_ONCE.load(Ordering::SeqCst),
        0,
        "all queued GL errors must be drained on multi-op SSAA FBO failure"
    );
    assert_eq!(mock_gl::FORCE_GL_ERROR_COUNT.load(Ordering::SeqCst), 0);
    mock_gl::reset_counters();
}

#[test]
fn vehicle_3d_ssaa_blit_compile_failure_skips_fbo_alloc_in_both_draw_and_prewarm() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // 1. Live draw path: when CAR_SSAA_BLIT compile fails, zero 1344x832 SSAA FBO/tex/RBO is
    //    allocated and rendering falls back directly to FBO 0 cleanly.
    mock_gl::reset_counters();
    let mut h = Gc2000TestHarness::new();
    h.warm_all();
    seed_ieloop_3d_engine(&mut h, Some(780));
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.step_only(90);
    mock_gl::reset_counters();
    mock_gl::FORCE_SSAA_BLIT_COMPILE_FAIL.store(1, Ordering::SeqCst);
    h.renderer.render_frame(&h.engine, 0);
    assert!(!h.renderer.is_vehicle_3d_ssaa_blit_program_ready());
    assert!(!h.renderer.is_vehicle_3d_ssaa_fbo_ready());
    assert!(h.renderer.vehicle_3d_ssaa_pool_ids().is_none());
    assert_eq!(mock_gl::TEX_IMAGE_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::LAST_RBO_W.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::LAST_TEX_W.load(Ordering::SeqCst), 0);
    let log = mock_gl::take_draw_elements_log();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].fbo, 0);

    // 2. Post-reveal deferred prewarm path: blit compile failure skips allocating the 1344x832
    //    SSAA FBO and falls through cleanly to the 1x1 BGRA+depth16 scratch FBO matching FBO 0.
    mock_gl::reset_counters();
    let mut h2 = Gc2000TestHarness::new();
    h2.engine.set_has_depth_buffer(true);
    h2.warm_all();
    h2.step_render(90);
    assert!(h2.renderer.is_vehicle_3d_warm_allowed());
    mock_gl::reset_counters();
    mock_gl::FORCE_SSAA_BLIT_COMPILE_FAIL.store(1, Ordering::SeqCst);
    let mut steps = 0usize;
    while h2.renderer.warm_next_vehicle_3d_deferred() {
        steps += 1;
        assert!(steps <= 16);
    }
    assert_eq!(steps, 11);
    assert!(h2.renderer.is_vehicle_3d_warmed());
    assert!(!h2.renderer.is_vehicle_3d_ssaa_blit_program_ready());
    assert!(h2.renderer.vehicle_3d_ssaa_pool_ids().is_none());
    let (pf_fbo, _, _) = h2
        .renderer
        .vehicle_3d_prewarm_fbo_ids()
        .expect("prewarm must fall through to 1x1 BGRA scratch FBO when blit shader fails");
    assert_eq!(mock_gl::LAST_RBO_W.load(Ordering::SeqCst), 1);
    assert_eq!(mock_gl::LAST_RBO_H.load(Ordering::SeqCst), 1);
    let predraw = mock_gl::take_draw_elements_log();
    assert_eq!(predraw.len(), 4);
    assert!(predraw.iter().all(|e| e.fbo == pf_fbo));
    assert!(mock_gl::take_draw_arrays_log().is_empty());
    assert_post_prewarm_gl_state_restored();
    mock_gl::reset_counters();
}

#[test]
fn vehicle_3d_ssaa_blit_shader_strict_gles100_budget() {
    for src in [CAR_SSAA_BLIT_VERT, CAR_SSAA_BLIT_FRAG] {
        assert_eq!(src.matches("pow(").count(), 0);
        assert_eq!(src.matches("discard").count(), 0);
        assert!(!src.contains("#version "));
    }
    assert!(CAR_SSAA_BLIT_FRAG.contains("#ifdef GL_ES"));
    assert!(CAR_SSAA_BLIT_FRAG.contains("precision mediump float;"));
    assert!(CAR_SSAA_BLIT_FRAG.contains("texture2D(u_tex, v_uv)"));
}

#[test]
fn vehicle_3d_ssaa_blit_prewarm_falls_back_cleanly_when_fbo0_undefined() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Case 1: Surfaceless / non-zero default_framebuffer() host (SimMacos CGL / SimLinux
    // EGL_NO_SURFACE) where FBO 0 returns GL_FRAMEBUFFER_UNDEFINED and fbo_c is warmed ->
    // Step 11 must fall back to fbo_c (never issuing glDrawArrays on FBO 0) and restore GL state.
    mock_gl::reset_counters();
    let mut h = Gc2000TestHarness::new();
    h.engine.set_has_depth_buffer(true);
    h.warm_all();
    h.step_render(90);
    assert!(h.renderer.is_vehicle_3d_warm_allowed());
    mock_gl::reset_counters();
    mock_gl::FORCE_INCOMPLETE_FBO0.store(1, Ordering::SeqCst);
    let mut steps = 0usize;
    while h.renderer.warm_next_vehicle_3d_deferred() {
        steps += 1;
        assert!(steps <= 16);
    }
    assert_eq!(steps, 11);
    assert!(h.renderer.is_vehicle_3d_warmed());
    let ((wf_fbo, wf_tex, _wr, _, _), (cf_fbo, cf_tex, _, _, _)) = h
        .renderer
        .vehicle_3d_ssaa_pool_ids()
        .expect("SSAA pool must still allocate when FBO 0 is undefined");
    let blit_prog = h
        .renderer
        .vehicle_3d_ssaa_blit_program_id()
        .expect("SSAA blit program ready");
    let arrays_log = mock_gl::take_draw_arrays_log();
    assert_eq!(arrays_log.len(), 2);
    for (idx, expected_tex) in [(0usize, wf_tex), (1usize, cf_tex)] {
        let d = arrays_log[idx];
        assert_ne!(
            d.fbo, 0,
            "surfaceless host must never draw SSAA blit prewarm onto undefined FBO 0"
        );
        assert_ne!(d.fbo, wf_fbo);
        assert_ne!(d.fbo, cf_fbo);
        assert_eq!(d.prog, blit_prog);
        assert_eq!(d.tex0, expected_tex);
        assert_eq!((d.vp_w, d.vp_h), (1, 1));
        assert!(d.blend() && d.scissor_test());
        assert!(!d.depth_test() && !d.cull_face());
        assert_eq!((d.blend_src, d.blend_dst), (GL_ONE, GL_ONE_MINUS_SRC_ALPHA));
    }
    assert_post_prewarm_gl_state_restored();

    // Case 2: FBO 0 undefined AND blur_abc not yet initialized -> Step 11 skips safely with
    // zero glDrawArrays calls (zero GL_INVALID_FRAMEBUFFER_OPERATION) and restores GL state.
    mock_gl::reset_counters();
    let mut h2 = Gc2000TestHarness::new();
    h2.engine.set_has_depth_buffer(true);
    h2.step_render(90);
    assert!(h2.renderer.is_vehicle_3d_warm_allowed());
    mock_gl::reset_counters();
    mock_gl::FORCE_INCOMPLETE_FBO0.store(1, Ordering::SeqCst);
    let mut steps2 = 0usize;
    while h2.renderer.warm_next_vehicle_3d_deferred() {
        steps2 += 1;
        assert!(steps2 <= 16);
    }
    assert_eq!(steps2, 11);
    assert!(h2.renderer.is_vehicle_3d_warmed());
    assert!(mock_gl::take_draw_arrays_log().is_empty());
    assert_post_prewarm_gl_state_restored();
    mock_gl::reset_counters();
}

#[test]
fn vehicle_3d_ssaa_blit_prewarm_skips_when_both_fbo0_and_fbo_c_incomplete() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    mock_gl::reset_counters();
    let mut h = Gc2000TestHarness::new();
    h.engine.set_has_depth_buffer(true);
    h.warm_all();
    h.step_render(90);
    assert!(h.renderer.is_vehicle_3d_warm_allowed());
    mock_gl::reset_counters();
    mock_gl::FORCE_INCOMPLETE_FBO0.store(1, Ordering::SeqCst);
    // Run Steps 1..10 so SSAA FBO allocates and all 4 3D pipelines prewarm cleanly.
    for _ in 0..10 {
        assert!(h.renderer.warm_next_vehicle_3d_deferred());
    }
    assert!(!h.renderer.is_vehicle_3d_warmed());
    let _ = mock_gl::take_draw_arrays_log();
    // Now make BOTH FBO 0 and fallback fbo_c fail completeness for Step 11.
    mock_gl::FORCE_INCOMPLETE_FBO0.store(2, Ordering::SeqCst);
    assert!(h.renderer.warm_next_vehicle_3d_deferred());
    assert!(!h.renderer.warm_next_vehicle_3d_deferred());
    assert!(h.renderer.is_vehicle_3d_warmed());
    assert!(
        mock_gl::take_draw_arrays_log().is_empty(),
        "Step 11 must skip glDrawArrays when both FBO 0 and fallback fbo_c are incomplete"
    );
    assert_post_prewarm_gl_state_restored();
    mock_gl::reset_counters();
}

#[test]
fn vehicle_3d_ssaa_shape_matched_transitions_never_fallback_and_oversized_fails_closed() {
    use core::f32::consts::{PI, TAU};

    let mesh = bundled_default_glcar().expect("bundled mazda3 glcar");
    let aabbs = build_conservative_mesh_aabbs(&mesh);
    let presets = [
        (0.72f32, 0.13, 5.95, 400.0, 182.0, 620.0),
        (FRAC_PI_2, 0.025, 5.45, 400.0, 244.0, 680.0),
        (2.74, 1.06, 8.65, 162.4, 266.0, 640.0),
        (2.40, 0.42, 8.55, 154.9, 274.0, 640.0),
        (PI, 1.48, 8.80, 172.0, 266.0, 640.0),
        (2.58, 0.34, 8.35, 152.6, 274.0, 640.0),
        (PI, 0.28, 10.6, 400.0, 260.0, 620.0),
    ];
    let wrap = |mut d: f32| {
        while d > PI {
            d -= TAU;
        }
        while d <= -PI {
            d += TAU;
        }
        d
    };
    for i in 0..presets.len() {
        for j in (i + 1)..presets.len() {
            let (y1, p1, d1, cx1, cy1, f1) = presets[i];
            let (y2, p2, d2, cx2, cy2, f2) = presets[j];
            let dy = wrap(y2 - y1);
            for step in 1..20 {
                let t = (step as f32) / 20.0;
                let full = build_camera_mvp(Vehicle3dCameraParams {
                    yaw: y1 + dy * t,
                    pitch: p1 + (p2 - p1) * t,
                    dist: d1 + (d2 - d1) * t,
                    cx: cx1 + (cx2 - cx1) * t,
                    cy: cy1 + (cy2 - cy1) * t,
                    fov_px: f1 + (f2 - f1) * t,
                    scale_fit: mesh.header.scale_fit,
                });
                let rect = compute_ssaa_logical_rect(&aabbs, &full.mvp, SSAA_SCALE_DEN, 800, 480)
                    .expect("transition must produce valid logical rect");
                let (fw, fh, vpw, vph) = select_ssaa_bucket_dims(rect)
                    .expect("every cross-view transition frame must stay inside SSAA pool");
                assert!(vpw >= rect.w && vpw <= fw);
                assert!(vph >= rect.h && vph <= fh);
                let eff_scale =
                    ((vpw as f32) / (rect.w as f32)).min((vph as f32) / (rect.h as f32));
                assert!(
                    eff_scale >= 1.0,
                    "expected >= 1.0x adaptive SSAA during transition, got {eff_scale:.2}x for {rect:?}"
                );
            }
        }
    }
    // Oversized logical rect wider than Compact and taller than Wide must fail closed to None.
    assert!(
        select_ssaa_bucket_dims(crate::renderer::vehicle_3d::SsaaLogicalRect {
            x: 0,
            y: 0,
            w: 790,
            h: 470,
        })
        .is_none()
    );
}

#[test]
fn vehicle_3d_freezes_periodic_mist_while_active_and_refreshes_on_day_or_cross_app_jump() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    mock_gl::reset_counters();
    let mut h = Gc2000TestHarness::new();
    seed_ieloop_3d_engine(&mut h, Some(780));
    h.warm_all();
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    while h.engine.frame().home_idx < HOME_STOP_VEHICLE {
        h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    }
    h.step_render(120);

    // 1. Settled Home Stop 3 keeps fbo_mist frozen (0 mist redraws across 30 frames).
    let mut stop3_mist = 0usize;
    for _ in 0..30 {
        h.step_render(1);
        stop3_mist += usize::from(h.renderer.last_stats().mist_ran);
    }
    assert_eq!(
        stop3_mist, 0,
        "settled Home Stop 3 must freeze periodic mist"
    );

    // 2. Home Stop 3 -> Vehicle glide + steady i-ELOOP + Maintenance keep mist frozen (0 redraws).
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.engine.select_vehicle_tab(VehicleTab::IEloop);
    let mut veh_mist = 0usize;
    for _ in 0..60 {
        h.step_render(1);
        veh_mist += usize::from(h.renderer.last_stats().mist_ran);
    }
    h.engine.select_vehicle_tab(VehicleTab::Maintenance);
    for _ in 0..60 {
        h.step_render(1);
        veh_mist += usize::from(h.renderer.last_stats().mist_ran);
    }
    assert_eq!(
        veh_mist, 0,
        "Home->Vehicle glide, i-ELOOP, and Maintenance must run with 0 periodic mist spikes"
    );

    // 3. Day/night palette transition while on Vehicle MUST refresh fbo_mist immediately!
    h.engine
        .handle_input(KodoInput::IlluminationChanged { day_mode: true }, h.now);
    let mut day_mist = 0usize;
    for _ in 0..20 {
        h.step_render(1);
        day_mist += usize::from(h.renderer.last_stats().mist_ran);
    }
    assert!(
        day_mist > 0,
        "day/night palette change on Vehicle must still refresh fbo_mist"
    );

    // 4. Switching to pure-2D Economy resumes periodic ambient mist once car_alpha fades out.
    h.engine.select_vehicle_tab(VehicleTab::Economy);
    h.step_render(90);
    let mut econ_mist = 0usize;
    for _ in 0..20 {
        h.step_render(1);
        econ_mist += usize::from(h.renderer.last_stats().mist_ran);
    }
    assert!(
        econ_mist > 0,
        "pure-2D Economy tab must resume periodic ambient mist"
    );

    // 5. Cross-app jump Settings -> Vehicle keeps refreshing fbo_mist while col_a/col_b/uSetW
    //    converge to Vehicle's teal palette (set_w -> 0.0), then freezes cleanly at 0 redraws.
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Settings), h.now);
    h.step_render(60);
    assert!(h.renderer.mist_state.last_set_w > 0.9);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.engine.select_vehicle_tab(VehicleTab::Maintenance);
    let mut conv_mist = 0usize;
    for _ in 0..120 {
        h.step_render(1);
        conv_mist += usize::from(h.renderer.last_stats().mist_ran);
    }
    let f_veh = h.engine.frame();
    assert!(
        conv_mist >= 2,
        "Settings -> Vehicle must refresh fbo_mist across spring convergence"
    );
    assert!(
        h.renderer.mist_state.last_set_w <= 0.005,
        "fbo_mist must converge uSetW to 0.0 before freezing (got {})",
        h.renderer.mist_state.last_set_w
    );
    for k in 0..3 {
        assert!((h.renderer.mist_state.last_col_a[k] - f_veh.col_a[k]).abs() <= 0.005);
        assert!((h.renderer.mist_state.last_col_b[k] - f_veh.col_b[k]).abs() <= 0.005);
    }
    let mut post_jump_mist = 0usize;
    for _ in 0..30 {
        h.step_render(1);
        post_jump_mist += usize::from(h.renderer.last_stats().mist_ran);
    }
    assert_eq!(
        post_jump_mist, 0,
        "post-convergence Maintenance frames after Settings -> Vehicle must stay frozen"
    );
}

#[test]
fn vehicle_3d_cold_fade_boot_veil_exit_and_non_stop3_home_jump_converge_mist_before_freezing() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Case A: Fresh KodoRenderer starting directly on Screen::Vehicle (mist_state.fade == 0.0)
    // must complete the entire 18-frame fade-in to eff_wake == 1.0 before freezing.
    mock_gl::reset_counters();
    let mut h = Gc2000TestHarness::new();
    seed_ieloop_3d_engine(&mut h, Some(780));
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.engine.select_vehicle_tab(VehicleTab::Maintenance);
    h.step_only(90);
    assert!(h.renderer.mist_state.fade < 0.01);
    let mut fade_runs = 0usize;
    for _ in 0..30 {
        h.step_render(1);
        fade_runs += usize::from(h.renderer.last_stats().mist_ran);
    }
    assert!(fade_runs >= 18, "cold fade-in on Vehicle must not stall");
    assert!(h.renderer.mist_state.fade >= 0.999);
    assert!(
        h.renderer.mist_state.last_eff_wake >= 0.995,
        "cold fade-in on Vehicle must reach full brightness (got {})",
        h.renderer.mist_state.last_eff_wake
    );
    let mut frozen_a = 0usize;
    for _ in 0..30 {
        h.step_render(1);
        frozen_a += usize::from(h.renderer.last_stats().mist_ran);
    }
    assert_eq!(frozen_a, 0);

    // Case B: Non-Stop-3 Home (Stop 1 FM amber) -> GoScreen(Screen::Vehicle) must converge
    // fbo_mist from FM amber to Vehicle's teal palette before freezing.
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Home), h.now);
    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    h.step_render(70);
    let fm_col_a = h.renderer.mist_state.last_col_a;
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.engine.select_vehicle_tab(VehicleTab::Maintenance);
    h.step_render(120);
    let veh_col_a = h.engine.frame().col_a;
    assert!((fm_col_a[0] - veh_col_a[0]).abs() > 0.05);
    for k in 0..3 {
        assert!((h.renderer.mist_state.last_col_a[k] - veh_col_a[k]).abs() <= 0.005);
    }
    let mut frozen_b = 0usize;
    for _ in 0..30 {
        h.step_render(1);
        frozen_b += usize::from(h.renderer.last_stats().mist_ran);
    }
    assert_eq!(frozen_b, 0);

    // Case C: Boot Veil ExitingToHome finishing onto settled Home Stop 3 reaches full eff_wake == 1.0.
    mock_gl::reset_counters();
    let mut h3 = Gc2000TestHarness::new();
    h3.engine.set_has_depth_buffer(true);
    h3.engine
        .set_paired_devices(&[PairedDeviceUi::new("Driver iPhone", false, true)]);
    assert!(h3.engine.try_arm_boot_veil());
    h3.warm_all();
    h3.step_render(25);
    h3.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h3.now);
    while h3.engine.frame().home_idx < HOME_STOP_VEHICLE {
        h3.engine
            .handle_input(KodoInput::CommanderRotate(1), h3.now);
    }
    h3.step_render(130);
    assert!(
        h3.renderer.mist_state.last_eff_wake >= 0.995,
        "Boot Veil exit onto Home Stop 3 must reach full brightness (got {})",
        h3.renderer.mist_state.last_eff_wake
    );
    let mut frozen_c = 0usize;
    for _ in 0..30 {
        h3.step_render(1);
        frozen_c += usize::from(h3.renderer.last_stats().mist_ran);
    }
    assert_eq!(frozen_c, 0);
}

#[test]
fn ieloop_enlarged_cap_geometry_bypass_clearance_and_msdf_fit() {
    // 1. Enlarged CAP circle & typography dimensions with zero horizontal overlap on 800x480.
    const {
        assert!(IELOOP_CAP_R >= 64.0);
        assert!(IELOOP_CAP_PCT_FONT_PX >= 34.0);
        assert!(IELOOP_CAP_PCT_100_FONT_PX >= 31.0);
    }
    let alt_right = IELOOP_ALT_CX + IELOOP_ALT_R;
    let cap_left = IELOOP_CAP_CX - IELOOP_CAP_R;
    let cap_right = IELOOP_CAP_CX + IELOOP_CAP_R;
    let load_left = IELOOP_LOAD_CX - IELOOP_LOAD_R;
    let load_right = IELOOP_LOAD_CX + IELOOP_LOAD_R;
    assert!(cap_left - alt_right >= 40.0, "ALT -> CAP gap too narrow");
    assert!(BATT_X0 - cap_right >= 40.0, "CAP -> 12V gap too narrow");
    assert!(load_left - BATT_X1 >= 40.0, "12V -> Load gap too narrow");
    assert!(IELOOP_ALT_CX - IELOOP_ALT_R > 0.0 && load_right < 800.0);

    // 2. Overhead bypass Bezier arch clears enlarged CAP rim (>= 20 px) and top bar (y >= 80 px).
    for i in 0..=64 {
        let t = (i as f32) / 64.0;
        let (px, py) = eval_quad(
            IELOOP_BYPASS_ARC_START.0,
            IELOOP_BYPASS_ARC_START.1,
            IELOOP_BYPASS_ARC_CTRL.0,
            IELOOP_BYPASS_ARC_CTRL.1,
            IELOOP_BYPASS_ARC_END.0,
            IELOOP_BYPASS_ARC_END.1,
            t,
        );
        let dx = px - IELOOP_CAP_CX;
        let dy = py - IELOOP_SPINE_Y;
        let dist_from_rim = (dx * dx + dy * dy).sqrt() - IELOOP_CAP_R;
        assert!(
            dist_from_rim >= 20.0,
            "bypass arch sample t={t:.2} ({px:.1},{py:.1}) intrudes within {dist_from_rim:.1} px of CAP rim"
        );
        assert!(
            py >= 80.0,
            "bypass arch sample t={t:.2} ({px:.1},{py:.1}) collides with Vehicle top bar"
        );
    }

    // 3. Real builtin MSDF atlas metrics: "100%", "99%", "88%", "0%", "--%" fit inside CAP inner ring.
    let text = TextBatcher::new(MsdfAtlas::builtin(), 64);
    let ring_r = IELOOP_CAP_R - (IELOOP_CAP_RING_THICK + 0.5);
    let inner_clear_diam = 2.0 * (ring_r - IELOOP_CAP_RING_THICK * 0.5);
    for (sample, pct_opt) in [
        ("100%", Some(100)),
        ("99%", Some(99)),
        ("88%", Some(88)),
        ("0%", Some(0)),
        ("--%", None),
    ] {
        let size_px = ieloop_cap_pct_font_px(pct_opt);
        let w = text.measure_width(sample, FontWeight::Semibold, size_px);
        assert!(
            w <= inner_clear_diam - 10.0,
            "CAP label '{sample}' at {size_px}px width {w:.1} px exceeds inner clear diameter {inner_clear_diam:.1} px - 10 px"
        );
    }
}

fn push_ieloop_two_stage_event(
    h: &mut Gc2000TestHarness,
    dcdc_flags: u8,
    o_rq: u8,
    batt_soc_x10: u16,
    cap_raw: u8,
    regen_bars: u8,
    regen_w: u16,
) {
    use mzd_protocol::{EEM_VALID_BATT_SOC, EEM_VALID_IELOOP_WARN};

    h.engine.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_REGEN_EQUIP
                | EEM_VALID_DCDC
                | EEM_VALID_BATT_SOC
                | EEM_VALID_IELOOP_WARN
                | EEM_VALID_IELOOP_BARS
                | EEM_VALID_IELOOP_TOTALS,
            regen_type: 2,
            dcdc_flags,
            dcdc_soc_chrg_over_u_rq: o_rq,
            battery_soc_pct_x10: batt_soc_x10,
            cap_soc_pct_warn: cap_raw,
            regen_bar_lvl: regen_bars,
            regen_power_iel_raw: regen_w,
            elec_load_iel_raw: 350,
            ..EnergyEconomyEvent::default()
        }),
        h.now,
    );
}

#[test]
fn ieloop_stage1_calm_amber_silver_and_stage2_cyan_green_routing() {
    // Two-stage i-ELOOP visual contract:
    // - Stage 1 (dir_rly == 1) stays rock-steady amber (Charging12V) or calm silver (Normal)
    //   across moving DFCO decel with regen_i == 0.0 and 0.0 Wh added.
    // - Stage 2 (dir_rly == 0) reserves cyan for ALT -> CAP Regenerating (integrating Wh) and
    //   green for CAP -> 12V -> Load CapacitorSupply, with 0 VBO growth and GC2000 budget OK.
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    seed_ieloop_3d_engine(&mut h, Some(590));
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.warm_all();
    h.engine.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 480,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        h.now,
    );

    let stage1 = DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY;
    let stage2 = DCDC_FLAG_CTL_START;

    // 1. Stage 1 Charging12V during moving DFCO decel (520 W, 6 bars, raw 0x0112 = 37).
    push_ieloop_two_stage_event(&mut h, stage1, 17, 590, 37, 6, 520);
    h.step_only(40);
    let wh_baseline = h.engine.vehicle_telemetry().regen_wh_accum;
    h.step_only(30);
    let v_chg = IeloopVisual::from_frame(h.engine.frame());
    assert_eq!(
        v_chg.elec_state,
        IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
    );
    assert_eq!(
        (v_chg.bypass_i, v_chg.regen_i, v_chg.supply_i),
        (1.0, 0.0, 0.0)
    );
    assert_eq!(
        (v_chg.bypass_rgb, v_chg.mood_rgb),
        (RGB_AMBER_WARM, RGB_AMBER_RIB)
    );
    assert_eq!(h.engine.vehicle_telemetry().regen_wh_accum, wh_baseline);
    assert_eq!(
        h.engine.vehicle_telemetry().stability.display_cap_pct(),
        Some(0)
    );

    h.renderer.render_frame(&h.engine, 0);
    assert_gc2000_frame_budget("i-ELOOP Stage 1 Charging12V calm", h.renderer.last_stats());
    let buf_data_after_stage1 = mock_gl::BUFFER_DATA_CALLS.load(Ordering::SeqCst);

    // 2. Stage 1 Normal during moving DFCO decel (480 W, 5 bars): calm silver bypass arch.
    push_ieloop_two_stage_event(&mut h, stage1, 31, 760, 36, 5, 480);
    h.step_only(35);
    let v_norm = IeloopVisual::from_frame(h.engine.frame());
    assert_eq!(
        v_norm.elec_state,
        IeloopElectricalState::Direct12V(Direct12vSub::Normal)
    );
    assert_eq!(
        (v_norm.bypass_i, v_norm.regen_i, v_norm.supply_i),
        (1.0, 0.0, 0.0)
    );
    assert_eq!(
        (v_norm.bypass_rgb, v_norm.mood_rgb),
        (RGB_SILVER_COOL, RGB_SILVER_COOL)
    );
    assert_eq!(h.engine.vehicle_telemetry().regen_wh_accum, wh_baseline);

    // 3. Stage 2 open-bypass capacitor regen (dir_rly == 0): cyan ALT -> CAP, arch OFF, Wh grows.
    push_ieloop_two_stage_event(&mut h, stage2, 31, 740, 78, 8, 1_100);
    h.step_only(20);
    let v_regen = IeloopVisual::from_frame(h.engine.frame());
    assert_eq!(v_regen.elec_state, IeloopElectricalState::Regenerating);
    assert_eq!((v_regen.bypass_i, v_regen.regen_i), (0.0, 1.0));
    assert_eq!(v_regen.mood_rgb, RGB_SKY_CYAN);
    assert!(h.engine.vehicle_telemetry().regen_wh_accum > wh_baseline);
    h.renderer.render_frame(&h.engine, 0);
    assert_gc2000_frame_budget("i-ELOOP Stage 2 cap regen", h.renderer.last_stats());

    // 4. Stage 2 CapacitorSupply (dir_rly == 0, 0 W): emerald CAP -> 12V -> Load, arch OFF.
    push_ieloop_two_stage_event(&mut h, stage2, 31, 740, 76, 0, 0);
    h.step_only(35);
    let v_sup = IeloopVisual::from_frame(h.engine.frame());
    assert_eq!(v_sup.elec_state, IeloopElectricalState::CapacitorSupply);
    assert_eq!((v_sup.bypass_i, v_sup.supply_i), (0.0, 1.0));
    assert_eq!(v_sup.mood_rgb, RGB_EMERALD);

    // 5. Return to Stage 1 Direct12V clears regen_i immediately with 0 VBO reallocations.
    push_ieloop_two_stage_event(&mut h, stage1, 31, 740, 36, 4, 420);
    h.step_only(35);
    let v_back = IeloopVisual::from_frame(h.engine.frame());
    assert_eq!(
        v_back.elec_state,
        IeloopElectricalState::Direct12V(Direct12vSub::Normal)
    );
    assert_eq!(
        (v_back.bypass_i, v_back.regen_i, v_back.supply_i),
        (1.0, 0.0, 0.0)
    );
    assert_eq!(v_back.bypass_rgb, RGB_SILVER_COOL);
    h.renderer.render_frame(&h.engine, 0);
    assert_gc2000_frame_budget("i-ELOOP Stage 1 return", h.renderer.last_stats());
    assert_eq!(
        mock_gl::BUFFER_DATA_CALLS.load(Ordering::SeqCst),
        buf_data_after_stage1,
        "steady-state i-ELOOP Stage 1 <-> Stage 2 transitions must cause 0 VBO reallocations"
    );
}

#[test]
fn vehicle_3d_renderer_keeps_effective_screen_and_draws_steadily_during_carplay_idr_wait() {
    use crate::renderer::vehicle_3d::effective_vehicle_3d_screen;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // 1. Home Stop 3 -> CarPlay (video_ready=false): effective_vehicle_3d_screen stays Screen::Home
    //    (no Frame-0 idle_breath yaw snap or alpha-gate drop) and 3D pass keeps drawing steadily.
    let mut h = Gc2000TestHarness::new();
    h.engine.set_has_depth_buffer(true);
    h.engine
        .handle_input(KodoInput::CarPlayConnected(true), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(false), h.now);
    for _ in 0..3 {
        h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
        h.step_only(3);
    }
    h.step_only(120);
    assert_eq!(effective_vehicle_3d_screen(h.engine.frame()), Screen::Home);
    mock_gl::reset_counters();
    h.renderer.render_frame(&h.engine, 0);
    assert!(mock_gl::DRAW_ELEMENTS_CALLS.load(Ordering::SeqCst) >= 1);

    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);
    assert_eq!(
        effective_vehicle_3d_screen(h.engine.frame()),
        Screen::Home,
        "Frame 0 of Home -> CarPlay IDR wait must preserve Screen::Home for idle_breath/alpha"
    );
    h.step_only(60);
    assert_eq!(effective_vehicle_3d_screen(h.engine.frame()), Screen::Home);
    mock_gl::reset_counters();
    h.renderer.render_frame(&h.engine, 0);
    assert!(
        mock_gl::DRAW_ELEMENTS_CALLS.load(Ordering::SeqCst) >= 1,
        "Home Stop 3 3D ghost must continue rendering across 1s CarPlay IDR wait"
    );
    assert_gc2000_frame_budget("home-stop3->carplay idr hold", h.renderer.last_stats());

    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    h.step_only(60);
    assert_eq!(
        effective_vehicle_3d_screen(h.engine.frame()),
        Screen::CarPlay
    );
    mock_gl::reset_counters();
    h.renderer.render_frame(&h.engine, 0);
    assert_eq!(
        mock_gl::DRAW_ELEMENTS_CALLS.load(Ordering::SeqCst),
        0,
        "3D car must stop drawing after CarPlay IDR dissolve completes"
    );

    // 2. Vehicle -> i-ELOOP -> CarPlay (video_ready=false): effective_vehicle_3d_screen stays
    //    Screen::Vehicle (no Frame-0 ieloop_overlay_fit jump) and 3D pass keeps drawing steadily.
    let mut h = Gc2000TestHarness::new();
    seed_ieloop_3d_engine(&mut h, Some(620));
    h.engine
        .handle_input(KodoInput::CarPlayConnected(true), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(false), h.now);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.step_only(90);
    assert_eq!(
        effective_vehicle_3d_screen(h.engine.frame()),
        Screen::Vehicle
    );

    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    assert_eq!(
        effective_vehicle_3d_screen(h.engine.frame()),
        Screen::Vehicle,
        "Frame 0 of i-ELOOP -> CarPlay IDR wait must preserve Screen::Vehicle for overlay fit"
    );
    h.step_only(60);
    assert_eq!(
        effective_vehicle_3d_screen(h.engine.frame()),
        Screen::Vehicle
    );
    mock_gl::reset_counters();
    h.renderer.render_frame(&h.engine, 0);
    assert_eq!(
        mock_gl::DRAW_ELEMENTS_CALLS.load(Ordering::SeqCst),
        1,
        "i-ELOOP 3D car must continue rendering steadily across 1s CarPlay IDR wait"
    );
    assert_gc2000_frame_budget("ieloop->carplay idr hold", h.renderer.last_stats());
}
