// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit and mock-GL tests for the generic GLES2 3D vehicle renderer, lazy VBO/IBO upload gate,
//! Mode B Horizon Ghost Z-prepass, 2D fallback, Maintenance seam scrim, and i-ELOOP Concept B.

use core::f32::consts::FRAC_PI_2;
use std::path::Path;
use std::sync::atomic::Ordering;

use super::{Gc2000TestHarness, assert_gc2000_frame_budget, mock_gl};
use crate::renderer::geometry::StackStr;
use crate::renderer::vehicle::ieloop_battery::{
    BATT_IY1, BATT_Y65, IELOOP_RESISTOR_PTS, format_ieloop_batt_soc, ieloop_batt_accent_rgb,
    ieloop_batt_fill_top_y, ieloop_bypass_arch_active, ieloop_show_65pct_ticks,
};
use crate::renderer::vehicle_3d::{
    Vehicle3dCameraParams, build_camera_mvp, project_world_to_screen,
};
use crate::state::{
    Direct12vSub, HOME_STOP_VEHICLE, HardKey, IeloopElectricalState, IgnitionState, KodoInput,
    PairedDeviceUi, PowertrainTelemetry, Screen, VehicleGear, VehicleTab,
};
use mzd_protocol::{
    DCDC_FLAG_CTL_START, DCDC_FLAG_DIR_CNNCT_RLY, EEM_VALID_DCDC, EEM_VALID_IELOOP_BARS,
    EEM_VALID_IELOOP_TOTALS, EEM_VALID_REGEN_EQUIP, EnergyEconomyEvent,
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

    // 4. Home Stop 3 Mode B Horizon Ghost compiles shader + uploads VBO/IBO ONCE and runs 2-pass Z-prepass!
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    while h.engine.frame().home_idx < HOME_STOP_VEHICLE {
        h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    }
    h.step_only(90);
    mock_gl::reset_counters();
    h.renderer.render_frame(&h.engine, 0);
    assert!(h.renderer.is_vehicle_3d_program_ready());
    assert!(h.renderer.is_vehicle_3d_mesh_uploaded());
    assert_eq!(
        mock_gl::ELEMENT_BUFFER_DATA_CALLS.load(Ordering::SeqCst),
        1,
        "static IBO must upload once"
    );
    assert_eq!(
        mock_gl::DRAW_ELEMENTS_CALLS.load(Ordering::SeqCst),
        2,
        "Mode B Horizon Ghost must execute 2-pass Z-prepass + premultiplied front pass"
    );
    assert_eq!(mock_gl::DEPTH_CLEAR_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(mock_gl::DEPTH_TEST_ENABLED.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::CULL_FACE_ENABLED.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::BOUND_ELEMENT_VBO.load(Ordering::SeqCst), 0);
    assert_gc2000_frame_budget("home:mode_b_horizon_ghost", h.renderer.last_stats());

    // 5. Steady i-ELOOP runs strictly 1 single opaque draw_elements call (0 re-uploads).
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.engine.select_vehicle_tab(VehicleTab::IEloop);
    h.step_only(90);
    mock_gl::reset_counters();
    h.renderer.render_frame(&h.engine, 0);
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

    // 3. Bypass arch active strictly for Direct12V modes & SOC formatting avoids em-dashes
    assert!(ieloop_bypass_arch_active(chg));
    assert!(ieloop_bypass_arch_active(IeloopElectricalState::Direct12V(
        Direct12vSub::Normal
    )));
    assert!(!ieloop_bypass_arch_active(
        IeloopElectricalState::Regenerating
    ));
    assert!(!ieloop_bypass_arch_active(
        IeloopElectricalState::CapacitorSupply
    ));
    assert!(!ieloop_bypass_arch_active(IeloopElectricalState::EngineOff));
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
    assert!(st_chg.draw_calls <= 7 && st_chg.ribbon_verts > 0 && st_chg.text_verts > 0);

    h.engine.vehicle_telemetry_mut().batt_soc_preview_pct_x10 = None;
    h.engine
        .vehicle_telemetry_mut()
        .stability
        .snap_batt_soc(None);
    h.step_render(4);
    let st_none = h.renderer.last_stats();
    assert!(st_none.draw_calls <= 7 && st_none.ribbon_verts > 0 && st_none.text_verts > 0);
}
