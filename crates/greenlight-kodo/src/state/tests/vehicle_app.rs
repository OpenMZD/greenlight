use super::*;

fn assert_vehicle_telemetry_math(eng: &mut KodoEngine) -> f64 {
    use mzd_protocol::{
        EEM_VALID_CLUSTER_AVG, EEM_VALID_FUEL_EQUIP, EEM_VALID_IELOOP_FLOW,
        EEM_VALID_IELOOP_TOTALS, EEM_VALID_IELOOP_WARN, EEM_VALID_ISTOP_READINESS,
        EEM_VALID_ISTOP_STATE, EEM_VALID_PULSES, EEM_VALID_REGEN_EQUIP, EEM_VALID_UNITS,
        EnergyEconomyEvent, ISTOP_FLAG_DENY_AC, ISTOP_FLAG_PT_READY, IgnitionState,
        MAINT_VALID_MAINT_WRENCH, MAINT_VALID_OIL_DTR_ACTIVE, MAINT_VALID_OIL_DTR_PCT,
        MAINT_VALID_OIL_DTR_WARN, MAINT_VALID_OIL_LEVEL_MONITOR, MAINT_VALID_OIL_LEVEL_SENS_WARN,
        MaintenanceEvent, VehicleGear,
    };

    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        1.0,
    );

    let eco_sna = EnergyEconomyEvent {
        valid_mask: EEM_VALID_CLUSTER_AVG | EEM_VALID_PULSES | EEM_VALID_UNITS,
        cluster_avg_fuel_raw: 0xFFFF,
        odo_pulse_total: 1_000,
        fuel_pulse_total: 100,
        dist_unit_cfg: 2,
        ..EnergyEconomyEvent::default()
    };
    eng.handle_input(KodoInput::EnergyEconomyUpdated(eco_sna), 1.0);
    assert_eq!(eng.vehicle_telemetry().cluster_avg_display(true), None);
    assert_eq!(eng.vehicle_telemetry().trip_avg_display(true), None);

    let eco_short = EnergyEconomyEvent {
        valid_mask: EEM_VALID_CLUSTER_AVG
            | EEM_VALID_PULSES
            | EEM_VALID_UNITS
            | EEM_VALID_REGEN_EQUIP
            | EEM_VALID_FUEL_EQUIP
            | EEM_VALID_IELOOP_FLOW
            | EEM_VALID_IELOOP_TOTALS
            | EEM_VALID_IELOOP_WARN
            | EEM_VALID_ISTOP_STATE
            | EEM_VALID_ISTOP_READINESS,
        cluster_avg_fuel_raw: 749,
        odo_pulse_total: 1_500,
        fuel_pulse_total: 150,
        dist_unit_cfg: 2,
        regen_type: 2,
        fuel_type: 10,
        cap_soc_pct_warn: 80,
        cap_soc_level: 5,
        energy_flow_state: 1,
        regen_power_iel_raw: 1800,
        istop_flags: ISTOP_FLAG_PT_READY | ISTOP_FLAG_DENY_AC,
        ..EnergyEconomyEvent::default()
    };
    eng.handle_input(KodoInput::EnergyEconomyUpdated(eco_short), 1.1);
    let mpg = eng.vehicle_telemetry().cluster_avg_display(true).unwrap();
    assert!((mpg - 31.403).abs() < 0.05, "got {mpg}");
    let l100 = eng.vehicle_telemetry().cluster_avg_display(false).unwrap();
    assert!((l100 - 7.49).abs() < 0.01, "got {l100}");
    assert_eq!(eng.vehicle_telemetry().trip_avg_display(true), None);
    assert_eq!(eng.vehicle_telemetry().istop_engine_ready(), Some(true));
    assert_eq!(eng.vehicle_telemetry().istop_battery_ready(), Some(true));
    assert_eq!(eng.vehicle_telemetry().istop_ac_ready(), Some(false));

    let t = step_frames(eng, 120, 1.0 / 60.0, 1.2);
    assert!(
        (eng.vehicle_telemetry().regen_wh_accum - 1.0).abs() < 0.05,
        "expected ~1.0 Wh regen, got {}",
        eng.vehicle_telemetry().regen_wh_accum
    );

    let eco_trip = EnergyEconomyEvent {
        odo_pulse_total: 11_000,
        fuel_pulse_total: 800,
        regen_power_iel_raw: 0,
        energy_flow_state: 2,
        cap_to_elec_active: 1,
        ..eco_short
    };
    eng.handle_input(KodoInput::EnergyEconomyUpdated(eco_trip), t);
    let trip_l100 = eng.vehicle_telemetry().trip_avg_display(false).unwrap();
    assert!((trip_l100 - 7.0).abs() < 0.05, "got {trip_l100}");

    let eco_wrap = EnergyEconomyEvent {
        odo_pulse_total: 50,
        fuel_pulse_total: 5,
        ..eco_trip
    };
    eng.handle_input(KodoInput::EnergyEconomyUpdated(eco_wrap), t);
    assert_eq!(eng.vehicle_telemetry().trip_distance_km(), Some(0.0));
    assert_eq!(eng.vehicle_telemetry().trip_avg_display(true), None);

    let maint = MaintenanceEvent {
        valid_mask: MAINT_VALID_OIL_DTR_PCT
            | MAINT_VALID_OIL_DTR_ACTIVE
            | MAINT_VALID_OIL_DTR_WARN
            | MAINT_VALID_OIL_LEVEL_MONITOR
            | MAINT_VALID_OIL_LEVEL_SENS_WARN
            | MAINT_VALID_MAINT_WRENCH,
        oil_deterioration_pct: 15,
        oil_deterioration_active: 1,
        oil_deterioration_warn: 1,
        oil_level_monitor: 4,
        oil_level_sens_warn: 0,
        maint_wrench_active: 1,
        ..MaintenanceEvent::default()
    };
    eng.handle_input(KodoInput::MaintenanceUpdated(maint), t);
    assert_eq!(eng.vehicle_telemetry().oil_life_pct(), Some(15));
    assert!(eng.vehicle_telemetry().is_oil_life_warn());
    assert_eq!(
        eng.vehicle_telemetry().oil_level_status(),
        ("Level OK", OilLevelTone::Good)
    );
    assert_eq!(
        eng.vehicle_telemetry().maint_wrench_status(),
        ("Service Due", OilLevelTone::Warn)
    );
    eng.handle_input(
        KodoInput::MaintenanceUpdated(MaintenanceEvent {
            oil_level_sens_warn: 1,
            ..maint
        }),
        t,
    );
    assert_eq!(
        eng.vehicle_telemetry().oil_level_status(),
        ("Sensor Fault", OilLevelTone::Fault)
    );
    t
}

fn assert_vehicle_maint_resets(eng: &mut KodoEngine, t: f64) -> f32 {
    use crate::layout::{
        HIT_VEHICLE_ECO_RESET, VEHICLE_TAB_XS_3, VEHICLE_TAB_Y, vehicle_maint_edit_row_y,
        vehicle_maint_row_y,
    };
    use mzd_protocol::{
        MAINT_ACTION_RESET_AVG_FUEL, MAINT_ACTION_RESET_OIL_CHANGE,
        MAINT_ACTION_RESET_OIL_DETERIORATION, MAINT_ACTION_RESET_SCHEDULED_MAINT,
        MAINT_ACTION_RESET_TIRE_ROTATION,
    };

    // Tap Economy tab -> tap Reset Average Fuel -> Cancel emits 0 actions -> Confirm emits MAINT_ACTION_RESET_AVG_FUEL!
    tap_at(eng, VEHICLE_TAB_XS_3[2], VEHICLE_TAB_Y, t, t + 0.02);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Economy);
    let (rx, ry) = HIT_VEHICLE_ECO_RESET.center();
    tap_at(eng, rx, ry, t + 0.05, t + 0.07);
    assert!(matches!(
        eng.frame().confirm.active,
        Some(ConfirmKind::MaintenanceReset { .. })
    ));
    let _ = eng.drain_actions();
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.10);
    assert!(eng.frame().confirm.active.is_none());
    assert!(eng.drain_actions().next().is_none());

    tap_at(eng, rx, ry, t + 0.15, t + 0.17);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.18);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.20);
    let acts: Vec<_> = eng.drain_actions().collect();
    assert!(acts.iter().any(|a| match a {
        KodoAction::MaintenanceAction(m) => {
            m.action == MAINT_ACTION_RESET_AVG_FUEL && m.value_u8 == 1 && m.validate().is_ok()
        }
        _ => false,
    }));
    assert_eq!(eng.vehicle_telemetry().regen_wh_accum, 0.0);

    // Tap Maintenance tab & verify confirm-gated resets emit valid wire payloads (`value_u8 == 0`!)
    tap_at(eng, VEHICLE_TAB_XS_3[1], VEHICLE_TAB_Y, t + 0.25, t + 0.27);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Maintenance);
    let expected = [
        (0usize, MAINT_ACTION_RESET_OIL_DETERIORATION, 0u8),
        (1usize, MAINT_ACTION_RESET_TIRE_ROTATION, 0u8),
        (2usize, MAINT_ACTION_RESET_SCHEDULED_MAINT, 0u8),
    ];
    for (row_idx, exp_code, exp_val) in expected {
        let ts = t + 0.30 + row_idx as f64 * 0.2;
        tap_at(eng, 560.0, vehicle_maint_row_y(row_idx), ts, ts + 0.02);
        assert!(eng.frame().vehicle.maint_editing);
        let svc = MaintenanceServiceId::from_index(row_idx);
        let (rows, row_count) = eng.vehicle_telemetry().maint_schedules.edit_rows(svc);
        let reset_er = rows[..row_count]
            .iter()
            .position(|&k| k == MaintenanceEditRowKind::ResetAction)
            .unwrap();
        tap_at(
            eng,
            560.0,
            vehicle_maint_edit_row_y(reset_er, row_count),
            ts + 0.04,
            ts + 0.06,
        );
        assert!(matches!(
            eng.frame().confirm.active,
            Some(ConfirmKind::MaintenanceReset { .. })
        ));
        eng.handle_input(KodoInput::CommanderRotate(1), ts + 0.08);
        eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), ts + 0.10);
        let acts: Vec<_> = eng.drain_actions().collect();
        assert!(
            acts.iter().any(|a| match a {
                KodoAction::MaintenanceAction(m) => {
                    m.action == exp_code && m.value_u8 == exp_val && m.validate().is_ok()
                }
                _ => false,
            }),
            "row {row_idx} expected action {exp_code} val {exp_val}, got {acts:?}"
        );
        eng.handle_input(KodoInput::KeyPress(HardKey::Back), ts + 0.14);
        assert!(!eng.frame().vehicle.maint_editing);
    }

    // Oil Fixed mode also emits MAINT_ACTION_RESET_OIL_CHANGE with `value_u8 == 0`!
    eng.vehicle_telemetry_mut().maint_schedules.oil_flexible = false;
    tap_at(eng, 560.0, vehicle_maint_row_y(0), t + 0.90, t + 0.92);
    let (oil_rows, oil_rc) = eng
        .vehicle_telemetry()
        .maint_schedules
        .edit_rows(MaintenanceServiceId::Oil);
    let oil_reset_er = oil_rows[..oil_rc]
        .iter()
        .position(|&k| k == MaintenanceEditRowKind::ResetAction)
        .unwrap();
    let reset_y = vehicle_maint_edit_row_y(oil_reset_er, oil_rc);
    tap_at(eng, 560.0, reset_y, t + 0.92, t + 0.94);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.94);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.96);
    assert!(eng.drain_actions().any(|a| matches!(
        a,
        KodoAction::MaintenanceAction(m)
            if m.action == MAINT_ACTION_RESET_OIL_CHANGE && m.value_u8 == 0 && m.validate().is_ok()
    )));
    reset_y
}

fn assert_vehicle_motion_and_ig_interlocks(eng: &mut KodoEngine, reset_y: f32, t: f64) {
    use crate::layout::HIT_TOP_BACK;
    use mzd_protocol::{IgnitionState, VehicleGear};

    tap_at(eng, 560.0, reset_y, t + 1.0, t + 1.02);
    assert!(matches!(
        eng.frame().confirm.active,
        Some(ConfirmKind::MaintenanceReset { .. })
    ));
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 50,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        t + 1.05,
    );
    assert!(
        eng.frame().confirm.active.is_none(),
        "motion must dismiss confirm at 0 ms"
    );
    assert_eq!(
        eng.maintenance_action_disabled_badge(),
        Some("Park Required")
    );
    tap_at(eng, 560.0, reset_y, t + 1.10, t + 1.12);
    assert!(eng.frame().confirm.active.is_none(), "blocked while moving");

    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        t + 1.15,
    );
    tap_at(eng, 560.0, reset_y, t + 1.20, t + 1.22);
    assert!(matches!(
        eng.frame().confirm.active,
        Some(ConfirmKind::MaintenanceReset { .. })
    ));
    eng.handle_input(
        KodoInput::IgnitionStateChanged(IgnitionState::Off),
        t + 1.25,
    );
    assert!(
        eng.frame().confirm.active.is_none(),
        "Ignition Off must dismiss confirm at 0 ms"
    );
    assert_eq!(
        eng.maintenance_action_disabled_badge(),
        Some("Ignition Required")
    );

    let (back_x, back_y) = HIT_TOP_BACK.center();
    tap_at(eng, back_x, back_y, t + 1.30, t + 1.32);
    assert_eq!(eng.frame().screen, Screen::Vehicle);
    assert!(!eng.frame().vehicle.maint_editing);
    assert_eq!(eng.nav_route(), NavRoute::Vehicle(VehicleTab::Maintenance));
    tap_at(eng, back_x, back_y, t + 1.36, t + 1.38);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.nav_route(), NavRoute::Home);
}

#[test]
fn wave29_vehicle_app_3_tab_navigation_touch_confirm_resets_and_telemetry_math() {
    let mut eng = wake_engine();
    let mut t = assert_vehicle_telemetry_math(&mut eng);

    // 2. Home Stop 3 (Vehicle) -> Screen::Vehicle -> Commander & Touch 3-tab navigation!
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t);
    while eng.frame().home_idx < HOME_STOP_VEHICLE {
        eng.handle_input(KodoInput::CommanderRotate(1), t);
    }
    assert_eq!(eng.frame().home_idx, HOME_STOP_VEHICLE);
    assert_eq!(HOME_STOP_VEHICLE, 3);
    assert_eq!(HOME_STOP_SETTINGS, 4);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(eng.frame().screen, Screen::Vehicle);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::IEloop);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Tabs);

    eng.handle_input(KodoInput::CommanderRotate(1), t);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Maintenance);
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Economy);
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Economy);
    eng.handle_input(KodoInput::CommanderRotate(-1), t);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Maintenance);

    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Actions);
    assert_eq!(eng.frame().vehicle.action_idx, 0);
    eng.handle_input(KodoInput::KeyPress(HardKey::Up), t);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Tabs);
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t);
    assert_eq!(eng.frame().screen, Screen::Home);

    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), t);
    t = step_frames(&mut eng, 20, 1.0 / 60.0, t);
    let reset_y = assert_vehicle_maint_resets(&mut eng, t);
    assert_vehicle_motion_and_ig_interlocks(&mut eng, reset_y, t);
}

fn assert_stability_cap_endpoint_latches(f: &mut DisplayStabilityFilter) {
    // Endpoint latch at 100% resists 99.0% (<2% drop) and unlatches cleanly on 97.5% (>=2% drop),
    // while `display_cap_frac()` still glides smoothly for the graphical ring.
    for _ in 0..90 {
        f.step(
            0.02,
            Some(500),
            Some(100.0),
            Some(14.4),
            Some(25.0),
            Some(0),
        );
    }
    assert_eq!(f.display_cap_pct(), Some(100));
    assert_eq!(f.display_regen_w(), Some(0)); // immediate snap to 0 W!

    for _ in 0..60 {
        f.step(
            0.02,
            Some(500),
            Some(99.0),
            Some(14.4),
            Some(24.87),
            Some(0),
        );
    }
    assert_eq!(
        f.display_cap_pct(),
        Some(100),
        "100% endpoint latch must hold 99.0%"
    );

    for _ in 0..90 {
        f.step(
            0.02,
            Some(500),
            Some(97.5),
            Some(14.4),
            Some(24.67),
            Some(0),
        );
    }
    assert_eq!(
        f.display_cap_pct(),
        Some(98),
        "endpoint must unlatch cleanly at >=2% drop"
    );

    // 0% endpoint latch resists 1.0% jitter
    for _ in 0..90 {
        f.step(0.02, Some(500), Some(0.0), Some(14.4), Some(12.0), Some(0));
    }
    assert_eq!(f.display_cap_pct(), Some(0));
    for _ in 0..60 {
        f.step(0.02, Some(500), Some(1.0), Some(14.4), Some(12.13), Some(0));
    }
    assert_eq!(
        f.display_cap_pct(),
        Some(0),
        "0% endpoint latch must hold 1.0%"
    );
}

#[test]
fn wave30_stability_filter_schmitt_deadband_zero_rounding_and_endpoint_latch() {
    let mut f = DisplayStabilityFilter::default();

    // Seed initial values immediately with calm automotive quantization (`10 W`, `0.1 V`, `50 W`/`0.1 kW`)
    f.step(
        0.016,
        Some(342),
        Some(50.0),
        Some(13.92),
        Some(18.50),
        Some(1240),
    );
    assert_eq!(f.display_load_w(), Some(340));
    assert_eq!(f.display_cap_pct(), Some(50));
    assert!((f.display_bus_v().unwrap() - 13.9).abs() < 0.01);
    assert_eq!(f.display_regen_w(), Some(1200));

    // ±15 W load chatter & ±0.10 V bus ripple stay rock-steady inside ±20 W / ±0.15 V deadbands
    for i in 0..90 {
        let w = if i % 2 == 0 { 355 } else { 328 };
        let v = if i % 2 == 0 { 14.02 } else { 13.84 };
        f.step(
            1.0 / 60.0,
            Some(w),
            Some(50.8),
            Some(v),
            Some(18.54),
            Some(1230),
        );
        assert_eq!(f.display_load_w(), Some(340));
        assert_eq!(f.display_cap_pct(), Some(50));
        assert!((f.display_bus_v().unwrap() - 13.9).abs() < 0.01);
        assert_eq!(f.display_regen_w(), Some(1200));
    }

    // Large step (`340 -> 500 W`, `13.9 -> 14.4 V`): ZERO 60 fps intermediate digit-spinning!
    let mut prev_load = f.display_load_w().unwrap();
    let mut load_changes = 0u32;
    let mut frames_since_change = 100u32;
    for _ in 0..180 {
        f.step(
            1.0 / 60.0,
            Some(500),
            Some(50.0),
            Some(14.4),
            Some(18.50),
            Some(480),
        );
        let cur_load = f.display_load_w().unwrap();
        assert_eq!(cur_load % 10, 0, "load must stay in 10 W steps: {cur_load}");
        let cur_regen = f.display_regen_w().unwrap();
        assert_eq!(
            cur_regen % 50,
            0,
            "regen must stay in 50 W / 0.1 kW steps: {cur_regen}"
        );
        if cur_load != prev_load {
            assert!(
                frames_since_change >= 45,
                "60 fps digit spinning detected: changed after only {frames_since_change} frames ({prev_load} -> {cur_load})"
            );
            prev_load = cur_load;
            load_changes += 1;
            frames_since_change = 0;
        } else {
            frames_since_change += 1;
        }
    }
    assert!(
        (1..=4).contains(&load_changes),
        "expected 1..=4 calm updates over 3 s, got {load_changes}"
    );
    assert!(
        prev_load >= 480,
        "expected converged load >= 480 W, got {prev_load}"
    );
    assert!(f.display_bus_v().unwrap() >= 14.25);

    assert_stability_cap_endpoint_latches(&mut f);
}

fn assert_ieloop_regen_and_bus_volts(
    eng: &mut KodoEngine,
    eco_shadow: mzd_protocol::EnergyEconomyEvent,
) {
    use mzd_protocol::{DCDC_FLAG_CTL_START, EEM_VALID_IELOOP_FLOW, EnergyEconomyEvent};

    // 5. DC-DC standby (!ctl_start) fails closed even with non-zero 0x0149/0x0147,
    //    Stage 2 open-bypass Regenerating (ctl_start=1, dir_rly=0, regen_power_iel_raw > 0),
    //    stale 0x0147 bar guard, & EngineOff (rpm == 0)
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            regen_power_iel_raw: 1800,
            regen_bar_lvl: 6,
            regen_ctl_stat: 2,
            ..eco_shadow
        }),
        1.48,
    );
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::Direct12V(Direct12vSub::DcDcStandby),
        "DC-DC standby (!ctl_start) must never report Regenerating"
    );

    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            dcdc_flags: DCDC_FLAG_CTL_START,
            regen_power_iel_raw: 1800,
            regen_bar_lvl: 6,
            regen_ctl_stat: 2,
            ..eco_shadow
        }),
        1.5,
    );
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::Regenerating
    );

    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            dcdc_flags: DCDC_FLAG_CTL_START,
            regen_power_iel_raw: 0,
            regen_bar_lvl: 6,
            regen_ctl_stat: 1,
            cap_soc_pct_warn: 85,
            ..eco_shadow
        }),
        1.52,
    );
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::CapacitorSupply,
        "live 0x0149 == 0 W must override stale latched 0x0147 regen_bar_lvl == 6"
    );
    assert!(!eng.vehicle_telemetry().is_regen_active());

    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            dcdc_flags: DCDC_FLAG_CTL_START,
            regen_power_iel_raw: 0xFFFF,
            regen_bar_lvl: 6,
            ..eco_shadow
        }),
        1.55,
    );
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::Regenerating
    );

    eng.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            engine_rpm: Some(0),
            ..PowertrainTelemetry::default()
        }),
        1.6,
    );
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::EngineOff
    );

    // 6. bus_volts() 3-tier precedence: 0x0153 dcdc_out_u_rq < can_battery_mv < calibrated battery_mv
    let mut eng_v = wake_engine();
    eng_v.handle_input(KodoInput::EnergyEconomyUpdated(eco_shadow), 1.0);
    assert!((eng_v.vehicle_telemetry().bus_volts().unwrap() - 14.1084).abs() < 0.02);
    eng_v.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            can_battery_mv: Some(13_750),
            ..PowertrainTelemetry::default()
        }),
        1.1,
    );
    assert!((eng_v.vehicle_telemetry().bus_volts().unwrap() - 13.75).abs() < 0.01);
    eng_v.handle_input(KodoInput::BatteryVoltageUpdated(Some(14_050)), 1.2);
    assert!((eng_v.vehicle_telemetry().bus_volts().unwrap() - 14.05).abs() < 0.01);

    // 7. 0x0179 cap_soc_level == 0 (NOTAPPLY) / 8 (KEEP_PRIOR) MUST return None when 0x0147 is absent
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_IELOOP_FLOW,
            cap_soc_level: 0,
            ..EnergyEconomyEvent::default()
        }),
        2.0,
    );
    assert_eq!(eng.vehicle_telemetry().cap_charge_bars(), None);
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_IELOOP_FLOW,
            cap_soc_level: 8,
            ..EnergyEconomyEvent::default()
        }),
        2.1,
    );
    assert_eq!(eng.vehicle_telemetry().cap_charge_bars(), None);
}

#[test]
fn wave30_ieloop_0x0153_4state_boot_shadow_immunity_voltage_and_bars() {
    use mzd_protocol::{
        DCDC_FLAG_CTL_START, DCDC_FLAG_DIR_CNNCT_RLY, DCDC_FLAG_FORCED_TERM, EEM_VALID_DCDC,
        EEM_VALID_IELOOP_BARS, EEM_VALID_IELOOP_FLOW, EEM_VALID_IELOOP_TOTALS,
        EEM_VALID_IELOOP_WARN, EEM_VALID_REGEN_EQUIP, EnergyEconomyEvent, IgnitionState,
    };

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    eng.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            engine_rpm: Some(1_600),
            coolant_temp_c: Some(4),
            can_battery_mv: Some(13_750),
            ..PowertrainTelemetry::default()
        }),
        1.0,
    );

    // 1. Boot-time `0x0179 = [01, 00, 00]` shadow MUST NOT fake active Regen when `0x0153` says DcDcStandby!
    let eco_shadow = EnergyEconomyEvent {
        valid_mask: EEM_VALID_REGEN_EQUIP
            | EEM_VALID_DCDC
            | EEM_VALID_IELOOP_FLOW
            | EEM_VALID_IELOOP_BARS
            | EEM_VALID_IELOOP_TOTALS
            | EEM_VALID_IELOOP_WARN,
        regen_type: 2,
        energy_flow_state: 1,
        cap_soc_level: 0,
        cap_charge_bar_lvl: 4,
        cap_soc_pct_warn: 36,
        regen_bar_lvl: 0,
        regen_power_iel_raw: 0,
        dcdc_flags: 0,
        dcdc_out_u_rq: 163,
        ..EnergyEconomyEvent::default()
    };
    eng.handle_input(KodoInput::EnergyEconomyUpdated(eco_shadow), 1.1);
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::Direct12V(Direct12vSub::DcDcStandby)
    );
    assert!(eng.vehicle_telemetry().is_cold_soak_snowflake());
    assert_eq!(eng.vehicle_telemetry().cap_charge_bars(), Some(4));
    assert_eq!(eng.vehicle_telemetry().cap_soc_pct(), Some(0));
    assert!((eng.vehicle_telemetry().cap_volts().unwrap() - 12.0).abs() < 0.05);

    // 2. Warm coolant (>= 12 C) hides snowflake even in DcDcStandby; ForcedTermination also maps to Standby
    eng.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            engine_rpm: Some(1_600),
            coolant_temp_c: Some(88),
            can_battery_mv: Some(13_750),
            ..PowertrainTelemetry::default()
        }),
        1.2,
    );
    assert!(!eng.vehicle_telemetry().is_cold_soak_snowflake());
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_FORCED_TERM,
            ..eco_shadow
        }),
        1.25,
    );
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::Direct12V(Direct12vSub::DcDcStandby)
    );

    // 3. Direct12V Normal & Charging12V (DcdcSocChrgOver_U_Rq == 17)
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
            dcdc_soc_chrg_over_u_rq: 31,
            ..eco_shadow
        }),
        1.3,
    );
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::Direct12V(Direct12vSub::Normal)
    );
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
            dcdc_soc_chrg_over_u_rq: 17,
            ..eco_shadow
        }),
        1.35,
    );
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
    );

    // 4. CapacitorSupply (CTL_START=1, DIR_CNNCT_RLY=0) & [36..=94] -> [0..=100%] / [12..=25 V]
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            dcdc_flags: DCDC_FLAG_CTL_START,
            cap_soc_pct_warn: 94,
            ..eco_shadow
        }),
        1.4,
    );
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::CapacitorSupply
    );
    assert_eq!(eng.vehicle_telemetry().cap_soc_pct(), Some(100));
    assert!((eng.vehicle_telemetry().cap_volts().unwrap() - 25.0).abs() < 0.05);

    assert_ieloop_regen_and_bus_volts(&mut eng, eco_shadow);
}

#[test]
fn wave30_equipment_honest_trim_gating_and_dynamic_2tab_redirect() {
    use crate::layout::{VEHICLE_TAB_XS_2, VEHICLE_TAB_Y};
    use mzd_protocol::{
        EEM_VALID_FUEL_EQUIP, EEM_VALID_REGEN_EQUIP, EnergyEconomyEvent, MAINT_VALID_OLS_VARIANT,
        MaintenanceEvent,
    };

    let mut eng = wake_engine();
    // Base US trim without i-ELOOP / i-stop / OLS
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_REGEN_EQUIP | EEM_VALID_FUEL_EQUIP,
            regen_type: 1, // NOT i-ELOOP (2)
            fuel_type: 2,  // NOT i-stop (10/11)
            ..EnergyEconomyEvent::default()
        }),
        1.0,
    );
    eng.handle_input(
        KodoInput::MaintenanceUpdated(MaintenanceEvent {
            valid_mask: MAINT_VALID_OLS_VARIANT,
            ols_variant: 0,
            ..MaintenanceEvent::default()
        }),
        1.0,
    );
    assert!(!eng.vehicle_has_ieloop());
    assert!(!eng.vehicle_telemetry().istop_equipped());
    assert!(!eng.vehicle_telemetry().oil_level_sensor_equipped());

    // Entering Screen::Vehicle lands directly on Maintenance (NEVER hidden IEloop!)
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), 1.1);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Maintenance);
    eng.handle_input(KodoInput::CommanderRotate(-1), 1.2);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Maintenance);
    eng.handle_input(KodoInput::CommanderRotate(1), 1.3);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Economy);
    eng.handle_input(KodoInput::CommanderRotate(1), 1.4);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Economy);

    // Touch tap on 2-tab Maintenance X returns cleanly to Maintenance
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: VEHICLE_TAB_XS_2[0],
            y: VEHICLE_TAB_Y,
        },
        1.5,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: VEHICLE_TAB_XS_2[0],
            y: VEHICLE_TAB_Y,
        },
        1.52,
    );
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Maintenance);

    // Live equipment switch: if car reports i-ELOOP, user enters IEloop, then equipment drops -> auto-redirects to Maintenance!
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_REGEN_EQUIP,
            regen_type: 2,
            ..EnergyEconomyEvent::default()
        }),
        1.6,
    );
    assert!(eng.vehicle_has_ieloop());
    eng.handle_input(KodoInput::CommanderRotate(-1), 1.7);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::IEloop);
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_REGEN_EQUIP,
            regen_type: 0,
            ..EnergyEconomyEvent::default()
        }),
        1.8,
    );
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Maintenance);
}

#[test]
fn wave30_economy_skyline_dfco_and_recent_drives() {
    use crate::layout::HIT_VEHICLE_ECO_CHART_TOGGLE;
    use mzd_protocol::{EEM_VALID_PULSES, EnergyEconomyEvent, IgnitionState, VehicleGear};

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 700,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        1.0,
    );
    eng.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            engine_rpm: Some(2_000),
            accel_pedal_raw: Some(0),
            ..PowertrainTelemetry::default()
        }),
        1.0,
    );
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_PULSES,
            odo_pulse_total: 10_000,
            fuel_pulse_total: 1_000,
            ..EnergyEconomyEvent::default()
        }),
        1.0,
    );
    // 1. SvdFuelRate_D_Actl == 0 MUST NOT false-trigger DFCO when real 0x0107 fuel pulses are firing!
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_PULSES | mzd_protocol::EEM_VALID_IELOOP_TOTALS,
            odo_pulse_total: 10_100,
            fuel_pulse_total: 1_010, // nonzero real fuel injection!
            svd_fuel_rate_raw: 0,
            ..EnergyEconomyEvent::default()
        }),
        1.1,
    );
    let mut t = step_frames(&mut eng, 50, 1.0 / 60.0, 1.1);
    assert!(
        !eng.vehicle_telemetry().skyline.instant_is_dfco,
        "svd_fuel_rate_raw == 0 must NOT trigger DFCO while 0x0107 fuel pulses are firing"
    );

    // 2. Real 0x0107 zero-fuel coast pulses (+100 odo = 20 m <= 250 guard, +0 fuel) DO trigger DFCO cleanly!
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_PULSES | mzd_protocol::EEM_VALID_IELOOP_TOTALS,
            odo_pulse_total: 10_200,
            fuel_pulse_total: 1_010,
            svd_fuel_rate_raw: 32_500, // constant real-car Mazda3 SvdFuelRate value!
            ..EnergyEconomyEvent::default()
        }),
        t,
    );
    t = step_frames(&mut eng, 40, 1.0 / 60.0, t);
    assert!(eng.vehicle_telemetry().skyline.instant_is_dfco);

    // Load 6 recent drives & verify 7th push evicts oldest cleanly (cap == RECENT_DRIVES_MAX)
    eng.handle_input(
        KodoInput::RecentDrivesLoaded {
            entries: [
                RecentDriveEntry {
                    l_per_100km: 8.0,
                    dist_km: 10.0,
                    utc_day: 20_001,
                },
                RecentDriveEntry {
                    l_per_100km: 7.5,
                    dist_km: 12.0,
                    utc_day: 20_002,
                },
                RecentDriveEntry {
                    l_per_100km: 7.0,
                    dist_km: 15.0,
                    utc_day: 20_003,
                },
                RecentDriveEntry {
                    l_per_100km: 6.5,
                    dist_km: 20.0,
                    utc_day: 20_004,
                },
                RecentDriveEntry {
                    l_per_100km: 6.0,
                    dist_km: 25.0,
                    utc_day: 20_005,
                },
                RecentDriveEntry {
                    l_per_100km: 5.5,
                    dist_km: 30.0,
                    utc_day: 20_006,
                },
            ],
            len: 6,
        },
        t,
    );
    assert_eq!(eng.vehicle_telemetry().recent_drives.len, 6);
    eng.vehicle_telemetry_mut()
        .recent_drives
        .push(RecentDriveEntry {
            l_per_100km: 6.8,
            dist_km: 18.0,
            utc_day: 20_007,
        });
    assert_eq!(eng.vehicle_telemetry().recent_drives.len, 6);
    assert_eq!(
        eng.vehicle_telemetry().recent_drives.entries[0].utc_day,
        20_002
    );
    assert_eq!(
        eng.vehicle_telemetry().recent_drives.entries[5].utc_day,
        20_007
    );

    // Touch toggle switches Skyline15Min <-> RecentDrives cleanly
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), t);
    eng.handle_input(KodoInput::CommanderRotate(1), t); // Maintenance -> Economy (no i-ELOOP)
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Economy);
    t = step_frames(&mut eng, 5, 1.0 / 60.0, t);
    assert_eq!(
        eng.frame().vehicle.eco_chart_view,
        EconomyChartView::Skyline15Min
    );
    let (tx, ty) = HIT_VEHICLE_ECO_CHART_TOGGLE.center();
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: tx,
            y: ty,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: tx,
            y: ty,
        },
        t + 0.02,
    );
    assert_eq!(
        eng.frame().vehicle.eco_chart_view,
        EconomyChartView::RecentDrives
    );
}

fn assert_maint_period_and_sync_plan() {
    use mzd_protocol::MAINT_SCHED_DIST_MAX;

    // 1. Exact Mazda `0xD9 31` period encoder (NEVER emits 31!)
    assert_eq!(encode_mazda_maint_period_days(None), 67);
    assert_eq!(encode_mazda_maint_period_days(Some(-5)), 0);
    assert_eq!(encode_mazda_maint_period_days(Some(0)), 0);
    assert_eq!(encode_mazda_maint_period_days(Some(1)), 1);
    assert_eq!(encode_mazda_maint_period_days(Some(30)), 30);
    assert_eq!(encode_mazda_maint_period_days(Some(31)), 32); // NEVER 31!
    assert_eq!(encode_mazda_maint_period_days(Some(60)), 32);
    assert_eq!(encode_mazda_maint_period_days(Some(61)), 33);
    assert_eq!(encode_mazda_maint_period_days(Some(1080)), 66);
    assert_eq!(encode_mazda_maint_period_days(Some(1081)), 67);

    // 2. Opt-in defaults: fresh install starts all disabled, zero auto-seeded baselines, and
    //    cluster sync plan computes exact min remaining km/days when explicitly enabled.
    let mut sched = KodoMaintenanceSchedules::default();
    assert!(!sched.oil.enabled);
    assert!(!sched.tires.enabled);
    assert!(!sched.scheduled.enabled);
    assert!(!sched.has_any_fixed_schedule_enabled());
    assert!(!sched.auto_seed_baselines(Some(50_000), Some(20_500)));

    sched.tires.enabled = true;
    assert!(sched.has_any_fixed_schedule_enabled());
    assert!(sched.auto_seed_baselines(Some(50_000), Some(20_500)));
    let maint_empty = mzd_protocol::MaintenanceEvent::default();
    let plan = sched.compute_cluster_sync_plan(Some(55_000), Some(20_590), &maint_empty);
    assert_eq!(plan.sched_dist_km, 3_047); // 8047 - 5000
    assert_eq!(plan.sched_due, 0);
    assert_eq!(plan.tire_due, 0);
    assert_eq!(plan.oil_due, 0);
    for act in plan.to_actions() {
        assert!(act.validate().is_ok(), "invalid wire action: {act:?}");
    }
    let off_sched = KodoMaintenanceSchedules {
        oil_flexible: false,
        oil_user_disabled: false,
        oil: MaintenanceScheduleSlot {
            enabled: false,
            ..sched.oil
        },
        tires: MaintenanceScheduleSlot {
            enabled: false,
            ..sched.tires
        },
        scheduled: MaintenanceScheduleSlot {
            enabled: false,
            ..sched.scheduled
        },
    };
    let off_plan = off_sched.compute_cluster_sync_plan(Some(55_000), Some(20_590), &maint_empty);
    assert_eq!(off_plan.sched_dist_km, MAINT_SCHED_DIST_MAX);
    assert_eq!(off_plan.sched_period_u8, 67);
}

#[test]
fn wave30_maintenance_concept_c_drilldown_sliders_cluster_sync_and_interlock() {
    use mzd_protocol::{IgnitionState, MAINT_ACTION_RESET_TIRE_ROTATION, VehicleGear};

    assert_maint_period_and_sync_plan();

    // 3. Strict IgnitionState::Acc vs Run interlock parity + Concept C reset wave on ACK
    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Acc), 1.0);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        1.0,
    );
    assert_eq!(
        eng.maintenance_action_disabled_badge(),
        Some("Ignition Required"),
        "ACC must match Layer-1 mzdd-core Run-only write interlock"
    );

    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.1);
    assert_eq!(eng.maintenance_action_disabled_badge(), None);
    eng.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            odometer_km: Some(60_000),
            ..PowertrainTelemetry::default()
        }),
        1.1,
    );
    eng.handle_input(KodoInput::UtcDayUpdated(Some(20_800)), 1.1);
    let _ = eng.drain_actions();

    // Open Tire Rotation Concept C drill-down -> confirm reset -> emits MaintenanceAction(0) + MaintenanceSchedulesUpdated!
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), 1.15);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Maintenance);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.17); // Actions (row 0 = Oil)
    eng.handle_input(KodoInput::CommanderRotate(1), 1.18); // Focus Tire Rotation
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.19); // Enter drill-down
    eng.handle_input(KodoInput::CommanderRotate(5), 1.20); // Focus Reset Rotation
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.21); // Open confirm
    eng.handle_input(KodoInput::CommanderRotate(1), 1.22); // Focus Reset button
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.23); // Confirm reset!
    let acts: Vec<_> = eng.drain_actions().collect();
    assert!(acts.iter().any(|a| matches!(
        a,
        KodoAction::MaintenanceAction(m)
            if m.action == MAINT_ACTION_RESET_TIRE_ROTATION && m.value_u8 == 0
    )));
    assert!(
        acts.iter()
            .any(|a| matches!(a, KodoAction::MaintenanceSchedulesUpdated(_)))
    );
    assert_eq!(
        eng.vehicle_telemetry()
            .maint_schedules
            .tires
            .last_reset_odo_km,
        Some(60_000)
    );

    // Layer-1 OK ACK triggers celebratory emerald reset wave!
    eng.handle_input(KodoInput::MaintenanceResetConfirmed, 1.25);
    let _ = step_frames(&mut eng, 1, 1.0 / 60.0, 1.25);
    assert!(eng.frame().vehicle.maint_reset_wave > 0.8);

    // OilMonitorModeReverted rolls back `oil_flexible` and clamps `vehicle_maint_edit_row` cleanly!
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), 1.30); // Exit Tire drill-down
    eng.handle_input(KodoInput::CommanderRotate(-1), 1.31); // Focus Oil Change
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.32); // Enter Oil drill-down
    eng.vehicle_telemetry_mut().maint_schedules.oil.enabled = true;
    eng.vehicle_telemetry_mut().maint_schedules.oil_flexible = false;
    eng.handle_input(KodoInput::CommanderRotate(4), 1.33); // row 4 (5-row Fixed mode)
    assert_eq!(eng.frame().vehicle.maint_edit_row, 4);
    eng.handle_input(KodoInput::OilMonitorModeReverted(true), 1.34); // Roll back to 3-row Flexible
    assert!(eng.vehicle_telemetry().maint_schedules.oil_flexible);
    assert!(eng.frame().vehicle.maint_edit_row <= 2);
}

#[test]
fn wave30_audit_p1_fuel_unit_stock_svcjcieem_and_p2_fuel_level_slosh_damping() {
    use mzd_protocol::{
        EEM_VALID_CLUSTER_AVG, EEM_VALID_UNITS, EnergyEconomyEvent, VehicleGear, VehicleSettingKey,
    };

    let mut tel = KodoVehicleTelemetry::default();
    let mut veh = KodoVehicleState::default();

    // P1-1: Stock `svcjcieem.so :: EEM_GET_FuelEconomyUnit` + `EEM_GET_FuelEconomyUnit_KM` matrix:
    // 1. Imperial (dist_unit_cfg=2 Miles) ALWAYS returns MpgUs regardless of fuel_unit_cfg (`0/1/2`)!
    for fuel_cfg in [0u8, 1, 2] {
        tel.eco = EnergyEconomyEvent {
            valid_mask: EEM_VALID_UNITS,
            dist_unit_cfg: 2,
            fuel_unit_cfg: fuel_cfg,
            ..EnergyEconomyEvent::default()
        };
        assert_eq!(
            tel.fuel_unit(&veh),
            FuelEconomyUnit::MpgUs,
            "dist=2 (Miles) with fuel_unit_cfg={fuel_cfg} must return MpgUs"
        );
    }

    // 2. Metric (dist_unit_cfg=1 km): `0 | 1 => LPer100Km`, `2 => KmPerL`
    for (fuel_cfg, exp) in [
        (0u8, FuelEconomyUnit::LPer100Km),
        (1, FuelEconomyUnit::LPer100Km),
        (2, FuelEconomyUnit::KmPerL),
    ] {
        tel.eco = EnergyEconomyEvent {
            valid_mask: EEM_VALID_UNITS,
            dist_unit_cfg: 1,
            fuel_unit_cfg: fuel_cfg,
            ..EnergyEconomyEvent::default()
        };
        assert_eq!(
            tel.fuel_unit(&veh),
            exp,
            "dist=1 (km) with fuel_unit_cfg={fuel_cfg} expected {exp:?}"
        );
    }

    // 3. Verified BCM `DistanceUnitMiles` overrides `dist_unit_cfg` cleanly in both directions!
    let slot = vehicle_setting_key_slot(VehicleSettingKey::DistanceUnitMiles).unwrap();
    veh.bcm_verified[slot] = true;
    veh.bcm_values[slot] = 1; // Miles
    tel.eco.dist_unit_cfg = 1;
    tel.eco.fuel_unit_cfg = 2; // km/L in metric, MUST still be MpgUs when BCM says Miles!
    assert_eq!(tel.fuel_unit(&veh), FuelEconomyUnit::MpgUs);
    veh.bcm_values[slot] = 0; // Metric km
    assert_eq!(tel.fuel_unit(&veh), FuelEconomyUnit::KmPerL);
    tel.eco.fuel_unit_cfg = 1;
    assert_eq!(tel.fuel_unit(&veh), FuelEconomyUnit::LPer100Km);

    // P2-1: Real Drive 9a 1 Hz driving slosh (`17..74`) keeps `estimated_range_km()` rock-smooth,
    // while sustained parked refuel (`59 -> 180` for 4 samples) snaps cleanly!
    let mut eng = wake_engine();
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_CLUSTER_AVG,
            cluster_avg_fuel_raw: 710, // 7.10 L/100km
            ..EnergyEconomyEvent::default()
        }),
        1.0,
    );
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        1.0,
    );
    // Parked steady seed at 59 units (`14.75 L -> 207.7 km`)
    eng.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            fuel_level_raw: Some(59),
            ..PowertrainTelemetry::default()
        }),
        1.1,
    );
    let initial_range = eng.vehicle_telemetry().estimated_range_km().unwrap();
    assert!((initial_range - 207.7).abs() < 1.0);

    // Driving with real Drive 9a 1 Hz slosh (`17..74` would bounce 60..260 km raw!)
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 650,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        2.0,
    );
    let slosh = [
        26u8, 17, 18, 32, 43, 32, 22, 35, 48, 53, 39, 32, 60, 74, 41, 25, 58, 66,
    ];
    let mut min_r = f32::INFINITY;
    let mut max_r = f32::NEG_INFINITY;
    for (i, &raw) in slosh.iter().enumerate() {
        eng.handle_input(
            KodoInput::PowertrainUpdated(PowertrainTelemetry {
                fuel_level_raw: Some(raw),
                ..PowertrainTelemetry::default()
            }),
            2.0 + (i as f64),
        );
        let r = eng.vehicle_telemetry().estimated_range_km().unwrap();
        min_r = min_r.min(r);
        max_r = max_r.max(r);
    }
    assert!(
        max_r - min_r < 8.0,
        "driving slosh range spread must stay < 8 km, got {min_r:.1}..{max_r:.1} km"
    );

    // Parked refuel (`~59 -> 180` = 45 L -> ~633.8 km): 1 glitch ignored, 4 sustained snaps!
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        30.0,
    );
    for i in 0..3 {
        eng.handle_input(
            KodoInput::PowertrainUpdated(PowertrainTelemetry {
                fuel_level_raw: Some(180),
                ..PowertrainTelemetry::default()
            }),
            31.0 + i as f64,
        );
    }
    assert!(eng.vehicle_telemetry().estimated_range_km().unwrap() < 250.0);
    eng.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            fuel_level_raw: Some(180),
            ..PowertrainTelemetry::default()
        }),
        34.0,
    );
    let refueled = eng.vehicle_telemetry().estimated_range_km().unwrap();
    assert!(
        (refueled - 633.8).abs() < 2.0,
        "sustained parked refuel must snap cleanly, got {refueled:.1} km"
    );
}

#[test]
fn wave29_ieloop_sna_0xffff_and_regen_bar_lvl_1_to_10_guards() {
    use mzd_protocol::{EEM_VALID_IELOOP_BARS, EEM_VALID_IELOOP_TOTALS, EnergyEconomyEvent};

    let mut eng = wake_engine();

    // 1. 0x0149 SNA (`0xFFFF`) for regen_power_iel_raw & elec_load_iel_raw MUST return None,
    //    never latch `is_regen_active()`, and never integrate bogus +18.2 Wh/s into regen_wh_accum!
    let eco_sna = EnergyEconomyEvent {
        valid_mask: EEM_VALID_IELOOP_TOTALS | EEM_VALID_IELOOP_BARS,
        regen_power_iel_raw: 0xFFFF,
        elec_load_iel_raw: 0xFFFF,
        regen_bar_lvl: 0x0F, // reserved/SNA (`11..=15`) MUST NOT latch regen!
        ..EnergyEconomyEvent::default()
    };
    eng.handle_input(KodoInput::EnergyEconomyUpdated(eco_sna), 1.0);
    assert_eq!(eng.vehicle_telemetry().regen_watts(), None);
    assert_eq!(eng.vehicle_telemetry().elec_load_watts(), None);
    assert!(!eng.vehicle_telemetry().is_regen_active());

    let t = step_frames(&mut eng, 60, 1.0 / 60.0, 1.0);
    assert_eq!(
        eng.vehicle_telemetry().regen_wh_accum,
        0.0,
        "0xFFFF SNA regen_power_iel_raw must never integrate into regen_wh_accum"
    );

    // 2. 0x0147 `regen_bar_lvl` valid Mazda UI range is `1..=10`; `0` and `11..=15` are inactive/SNA.
    for lvl in 0..=15u8 {
        let eco_bar = EnergyEconomyEvent {
            valid_mask: EEM_VALID_IELOOP_BARS,
            regen_bar_lvl: lvl,
            ..EnergyEconomyEvent::default()
        };
        eng.handle_input(KodoInput::EnergyEconomyUpdated(eco_bar), t);
        let expected_active = (1..=10).contains(&lvl);
        assert_eq!(
            eng.vehicle_telemetry().is_regen_active(),
            expected_active,
            "regen_bar_lvl={lvl} active mismatch"
        );
    }

    // 3. Initial/SHM VehicleSpeedChanged syncs both lifecycle & vehicle_tel speed cleanly.
    eng.handle_input(KodoInput::VehicleSpeedChanged(450), t + 0.1);
    assert_eq!(eng.vehicle_telemetry().speed_kph_x10, 450);
    assert_eq!(
        eng.maintenance_action_disabled_badge(),
        Some("Park Required")
    );
}

#[test]
fn ieloop_charging_12v_bypass_blocks_regen_flapping_and_holds_400ms() {
    use mzd_protocol::{
        DCDC_FLAG_CTL_START, DCDC_FLAG_DIR_CNNCT_RLY, EEM_VALID_DCDC, EEM_VALID_IELOOP_BARS,
        EEM_VALID_IELOOP_TOTALS, EEM_VALID_REGEN_EQUIP, EnergyEconomyEvent, IgnitionState,
    };

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    eng.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            engine_rpm: Some(2_100),
            coolant_temp_c: Some(88),
            ..PowertrainTelemetry::default()
        }),
        1.0,
    );

    // Closed bypass relay + 12V battery recovery (`o17`) with brief +480 W alternator surge
    // MUST stay steadily in `Direct12V(Charging12V)` — NEVER flip to cyan `Regenerating` or
    // integrate bogus regen Wh!
    let chg12v = EnergyEconomyEvent {
        valid_mask: EEM_VALID_REGEN_EQUIP
            | EEM_VALID_DCDC
            | EEM_VALID_IELOOP_BARS
            | EEM_VALID_IELOOP_TOTALS,
        regen_type: 2,
        dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
        dcdc_soc_chrg_over_u_rq: 17,
        regen_bar_lvl: 3,
        regen_power_iel_raw: 480,
        elec_load_iel_raw: 340,
        ..EnergyEconomyEvent::default()
    };
    eng.handle_input(KodoInput::EnergyEconomyUpdated(chg12v), 1.0);
    let mut t = step_frames(&mut eng, 60, 1.0 / 60.0, 1.0);
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
    );
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
    );
    assert_eq!(eng.vehicle_telemetry().regen_wh_accum, 0.0);

    // Transition to CapacitorSupply sustained >= 400 ms commits cleanly
    let cap_sup = EnergyEconomyEvent {
        dcdc_flags: DCDC_FLAG_CTL_START,
        dcdc_soc_chrg_over_u_rq: 31,
        regen_bar_lvl: 0,
        regen_power_iel_raw: 0,
        ..chg12v
    };
    eng.handle_input(KodoInput::EnergyEconomyUpdated(cap_sup), t);
    t = step_frames(&mut eng, 12, 1.0 / 60.0, t); // 200 ms < 400 ms -> still held!
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
    );
    t = step_frames(&mut eng, 18, 1.0 / 60.0, t); // 500 ms >= 400 ms -> committed!
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::CapacitorSupply
    );

    // Brief 50 ms Regenerating glitch (< 100 ms entry dwell) followed by CapacitorSupply MUST NOT flap `col1`!
    let regen_ev = EnergyEconomyEvent {
        regen_bar_lvl: 4,
        regen_power_iel_raw: 1_200,
        ..cap_sup
    };
    eng.handle_input(KodoInput::EnergyEconomyUpdated(regen_ev), t);
    t = step_frames(&mut eng, 3, 1.0 / 60.0, t);
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::CapacitorSupply
    );
    eng.handle_input(KodoInput::EnergyEconomyUpdated(cap_sup), t);
    t = step_frames(&mut eng, 30, 1.0 / 60.0, t);
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::CapacitorSupply
    );

    // Sustained >= 100 ms real decel regen commits promptly; exit holds calm 400 ms!
    eng.handle_input(KodoInput::EnergyEconomyUpdated(regen_ev), t);
    t = step_frames(&mut eng, 7, 1.0 / 60.0, t);
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::Regenerating
    );
    eng.handle_input(KodoInput::EnergyEconomyUpdated(cap_sup), t);
    t = step_frames(&mut eng, 12, 1.0 / 60.0, t); // 200 ms < 400 ms -> still held!
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::Regenerating
    );
    let _ = step_frames(&mut eng, 18, 1.0 / 60.0, t); // 500 ms >= 400 ms -> committed!
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::CapacitorSupply
    );
}

fn send_eco_pulses(eng: &mut KodoEngine, odo: u32, fuel: u32, t: f64) {
    use mzd_protocol::{EEM_VALID_PULSES, EnergyEconomyEvent};
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_PULSES,
            odo_pulse_total: odo,
            fuel_pulse_total: fuel,
            ..EnergyEconomyEvent::default()
        }),
        t,
    );
}

#[test]
fn economy_packet_ring_1089ms_steady_cruise_light_throttle_dfco_cap_and_idle() {
    use mzd_protocol::{IgnitionState, VehicleGear};

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 966, // 60 mph
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        1.0,
    );
    eng.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            engine_rpm: Some(2_100),
            accel_pedal_raw: Some(18),
            ..PowertrainTelemetry::default()
        }),
        1.0,
    );

    let (mut odo, mut fuel, mut t) = (50_000u32, 4_000u32, 1.0f64);
    send_eco_pulses(&mut eng, odo, fuel, t);

    // 1. 12 real-car `1.089 s` steady-cruise packets (true 35.0 MPG) interleaved with non-pulse traffic
    for i in 0..12usize {
        odo += 146;
        fuel += if i % 2 == 0 { 10 } else { 9 };
        send_eco_pulses(&mut eng, odo, fuel, t);
        for f in 0..65 {
            if f % 6 == 3 {
                send_eco_pulses(&mut eng, odo, fuel, t);
            }
            t = step_frames(&mut eng, 1, 1.0 / 60.0, t);
        }
        if i >= 3 {
            let mpg = eng
                .vehicle_telemetry()
                .skyline
                .instant_in_unit(FuelEconomyUnit::MpgUs)
                .expect("instant MPG must stay valid during 1.089 s cruise");
            assert!((33.5..=37.5).contains(&mpg), "packet {i} got {mpg:.1} MPG");
            assert!(!eng.vehicle_telemetry().skyline.instant_is_dfco);
        }
    }

    // 2. Light-throttle single sparse zero-fuel packet MUST NOT flash DFCO infinity!
    odo += 146;
    send_eco_pulses(&mut eng, odo, fuel, t);
    t = step_frames(&mut eng, 65, 1.0 / 60.0, t);
    assert!(!eng.vehicle_telemetry().skyline.instant_is_dfco);
    assert!(
        eng.vehicle_telemetry()
            .skyline
            .instant_in_unit(FuelEconomyUnit::MpgUs)
            .is_some()
    );

    // 3. Second consecutive zero-fuel moving packet DOES engage DFCO even without zero pedal!
    odo += 146;
    send_eco_pulses(&mut eng, odo, fuel, t);
    t = step_frames(&mut eng, 10, 1.0 / 60.0, t);
    assert!(eng.vehicle_telemetry().skyline.instant_is_dfco);
    assert_eq!(
        eng.vehicle_telemetry()
            .skyline
            .instant_in_unit(FuelEconomyUnit::MpgUs),
        None
    );

    // 4. Resuming fuel after DFCO flushes coast packets & recovers immediately
    odo += 146;
    fuel += 10;
    send_eco_pulses(&mut eng, odo, fuel, t);
    t = step_frames(&mut eng, 4, 1.0 / 60.0, t);
    assert!(!eng.vehicle_telemetry().skyline.instant_is_dfco);
    let post_dfco_mpg = eng
        .vehicle_telemetry()
        .skyline
        .instant_in_unit(FuelEconomyUnit::MpgUs)
        .unwrap();
    assert!(
        (30.0..=38.0).contains(&post_dfco_mpg),
        "got {post_dfco_mpg:.1}"
    );

    // 5. Ultra-efficient fueled cruise caps cleanly at Mazda's 99.9 MPG ceiling
    for _ in 0..5 {
        odo += 200;
        fuel += 2;
        send_eco_pulses(&mut eng, odo, fuel, t);
        t = step_frames(&mut eng, 30, 1.0 / 60.0, t);
    }
    let capped = eng
        .vehicle_telemetry()
        .skyline
        .instant_in_unit(FuelEconomyUnit::MpgUs)
        .unwrap();
    assert!(
        (capped - 99.9).abs() < 0.05,
        "expected 99.9 cap, got {capped}"
    );

    // 6. Below 8 km/h (5 mph) returns None (`---`)
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 75,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        t,
    );
    let _ = step_frames(&mut eng, 2, 1.0 / 60.0, t);
    assert_eq!(
        eng.vehicle_telemetry()
            .skyline
            .instant_in_unit(FuelEconomyUnit::MpgUs),
        None
    );
    assert!(!eng.vehicle_telemetry().skyline.instant_is_dfco);
}

#[test]
fn maintenance_opt_in_zero_boot_seed_and_oil_flexible_persist() {
    use mzd_protocol::{
        IgnitionState, MAINT_VALID_OIL_DTR_ACTIVE, MAINT_VALID_OIL_DTR_PCT, MaintenanceEvent,
        VehicleGear,
    };

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        1.0,
    );
    let _ = eng.drain_actions();

    // 1. Receiving odometer + UTC day on fresh install MUST NOT auto-seed fake baselines or emit saves!
    eng.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            odometer_km: Some(98_420),
            ..PowertrainTelemetry::default()
        }),
        1.1,
    );
    eng.handle_input(KodoInput::UtcDayUpdated(Some(20_808)), 1.1);
    let acts: Vec<_> = eng.drain_actions().collect();
    assert!(
        acts.is_empty(),
        "fresh boot odo/clock must emit 0 maintenance persist actions, got {acts:?}"
    );
    assert_eq!(
        eng.vehicle_telemetry()
            .maint_schedules
            .oil
            .last_reset_odo_km,
        None
    );
    assert_eq!(
        eng.vehicle_telemetry()
            .maint_schedules
            .tires
            .last_reset_odo_km,
        None
    );
    assert!(
        !eng.vehicle_telemetry()
            .maint_schedules
            .has_any_fixed_schedule_enabled()
    );

    // 2. Flexible Oil with SNA oil_life_pct (0xFF) stays disabled; valid pct auto-enables read-only Flexible
    eng.handle_input(
        KodoInput::MaintenanceUpdated(MaintenanceEvent {
            valid_mask: MAINT_VALID_OIL_DTR_ACTIVE | MAINT_VALID_OIL_DTR_PCT,
            oil_deterioration_active: 1,
            oil_deterioration_pct: 0xFF,
            ..MaintenanceEvent::default()
        }),
        1.2,
    );
    assert!(!eng.vehicle_telemetry().maint_schedules.oil.enabled);

    eng.handle_input(
        KodoInput::MaintenanceUpdated(MaintenanceEvent {
            valid_mask: MAINT_VALID_OIL_DTR_ACTIVE | MAINT_VALID_OIL_DTR_PCT,
            oil_deterioration_active: 1,
            oil_deterioration_pct: 70,
            ..MaintenanceEvent::default()
        }),
        1.3,
    );
    assert!(eng.vehicle_telemetry().maint_schedules.oil.enabled);
    assert!(eng.vehicle_telemetry().maint_schedules.oil_flexible);
    assert!(
        !eng.vehicle_telemetry()
            .maint_schedules
            .has_any_fixed_schedule_enabled()
    );
    assert_eq!(
        eng.vehicle_telemetry()
            .maint_schedules
            .oil
            .last_reset_odo_km,
        None
    );

    // 3. `0x0157` reporting Fixed mode persists `oil_flexible = false` cleanly & keeps unconfigured Oil off
    eng.handle_input(
        KodoInput::MaintenanceUpdated(MaintenanceEvent {
            valid_mask: MAINT_VALID_OIL_DTR_ACTIVE,
            oil_deterioration_active: 0,
            ..MaintenanceEvent::default()
        }),
        1.4,
    );
    let persist_acts: Vec<_> = eng.drain_actions().collect();
    assert!(persist_acts.iter().any(|a| matches!(
        a,
        KodoAction::MaintenanceSchedulesUpdated(s) if !s.oil_flexible && !s.oil.enabled
    )));

    // 4. Enable Fixed Oil explicitly -> seeds baselines ONLY after user opt-in, and explicit
    //    disable latches `oil_flex_auto_synced` so ECU 0x0157 never flips it back on
    eng.open_vehicle_maint_detail(MaintenanceServiceId::Oil);
    eng.activate_maint_edit_row(MaintenanceServiceId::Oil, 0); // ToggleEnabled -> ON (seeds odo/day)
    let _ = eng.drain_actions();
    let (rows, rc) = eng
        .vehicle_telemetry()
        .maint_schedules
        .edit_rows(MaintenanceServiceId::Oil);
    assert_eq!(rc, 5);
    assert_eq!(rows[2], MaintenanceEditRowKind::DistanceSlider);
    assert_eq!(rows[3], MaintenanceEditRowKind::TimeSlider);
    assert_eq!(
        eng.vehicle_telemetry()
            .maint_schedules
            .oil
            .last_reset_odo_km,
        Some(98_420)
    );
    assert_eq!(
        eng.vehicle_telemetry()
            .maint_schedules
            .oil
            .last_reset_utc_day,
        Some(20_808)
    );

    // Disable Oil explicitly -> sets persisted `oil_user_disabled = true`, and even after a full
    // reboot (loading persisted schedules into a fresh engine) ECU 0x0157 MUST NOT re-enable it!
    eng.activate_maint_edit_row(MaintenanceServiceId::Oil, 0);
    let persisted = eng.vehicle_telemetry().maint_schedules;
    assert!(!persisted.oil.enabled);
    assert!(persisted.oil_user_disabled);
    let mut rebooted = wake_engine();
    rebooted.handle_input(KodoInput::MaintenanceSchedulesLoaded(persisted), 2.0);
    rebooted.handle_input(
        KodoInput::MaintenanceUpdated(MaintenanceEvent {
            valid_mask: MAINT_VALID_OIL_DTR_ACTIVE | MAINT_VALID_OIL_DTR_PCT,
            oil_deterioration_active: 1,
            oil_deterioration_pct: 70,
            ..MaintenanceEvent::default()
        }),
        2.1,
    );
    assert!(!rebooted.vehicle_telemetry().maint_schedules.oil.enabled);
    assert!(
        rebooted
            .vehicle_telemetry()
            .maint_schedules
            .oil_user_disabled
    );
}

#[test]
fn economy_dfco_exit_flushes_stale_zero_fuel_packets_and_rejects_nan_dt() {
    use mzd_protocol::{EEM_VALID_PULSES, EnergyEconomyEvent, PowertrainTelemetry};

    let mut ring = EconomySkylineRing::default();
    let mut odo = 10_000u32;
    let mut fuel = 1_000u32;
    let mut feed = |r: &mut EconomySkylineRing, d_odo: u32, d_fuel: u32| {
        odo += d_odo;
        fuel += d_fuel;
        r.ingest_pulses(&EnergyEconomyEvent {
            valid_mask: EEM_VALID_PULSES,
            odo_pulse_total: odo,
            fuel_pulse_total: fuel,
            ..EnergyEconomyEvent::default()
        });
    };
    let eco_valid = EnergyEconomyEvent {
        valid_mask: EEM_VALID_PULSES,
        ..EnergyEconomyEvent::default()
    };
    let pt_cruise = PowertrainTelemetry {
        engine_rpm: Some(1_800),
        accel_pedal_raw: Some(15),
        ..PowertrainTelemetry::default()
    };
    let pt_coast = PowertrainTelemetry {
        engine_rpm: Some(1_600),
        accel_pedal_raw: Some(0),
        ..PowertrainTelemetry::default()
    };

    // Seed baseline + 3 fueled cruise packets (~35.3 MPG -> 150 odo / 10 fuel => 6.67 L/100km)
    feed(&mut ring, 0, 0);
    for _ in 0..3 {
        feed(&mut ring, 150, 10);
        ring.step(0.05, 800, None, &pt_cruise, &eco_valid);
    }

    // Scenario A: brief single-packet zero-pedal DFCO coast -> press gas before next 0x0107!
    feed(&mut ring, 150, 0);
    for _ in 0..10 {
        ring.step(0.05, 800, None, &pt_coast, &eco_valid);
    }
    assert!(ring.instant_is_dfco);
    ring.step(0.05, 800, None, &pt_cruise, &eco_valid);
    assert!(!ring.instant_is_dfco);
    let mpg_after_throttle = ring.instant_in_unit(FuelEconomyUnit::MpgUs).unwrap();
    assert!(
        (33.0..=38.0).contains(&mpg_after_throttle),
        "trailing zero-fuel packet must be stripped on DFCO exit (no +33% spike), got {mpg_after_throttle:.1}"
    );
    // Next fueled heavy-accel packet (~17.6 MPG: 150 odo / 20 fuel) flushes ring cleanly!
    feed(&mut ring, 150, 20);
    assert_eq!(ring.inst_packets_len, 1);

    // Scenario B: sustained 4 zero-fuel coast packets -> slow 12 -> 9 km/h -> accelerate!
    for _ in 0..4 {
        feed(&mut ring, 40, 0);
        ring.step(0.05, 120, None, &pt_coast, &eco_valid);
    }
    assert!(ring.instant_is_dfco);
    // Decelerate below 10 km/h (9 km/h: moving_ok=true, moving_fast=false) -> exits DFCO cleanly
    ring.step(0.05, 90, None, &pt_coast, &eco_valid);
    assert!(!ring.instant_is_dfco);
    assert_eq!(ring.inst_packets_len, 0);
    assert_eq!(ring.instant_in_unit(FuelEconomyUnit::MpgUs), None);
    // Accelerate from 9 km/h with first fueled packet (~19.6 MPG: 100 odo / 12 fuel)
    feed(&mut ring, 100, 12);
    ring.step(0.05, 140, None, &pt_cruise, &eco_valid);
    assert_eq!(ring.inst_packets_len, 1);
    let accel_mpg = ring.instant_in_unit(FuelEconomyUnit::MpgUs).unwrap();
    assert!(
        (18.0..=22.0).contains(&accel_mpg),
        "post-DFCO acceleration must not inherit stale zero-fuel coast packets, got {accel_mpg:.1}"
    );

    // NaN / Inf / negative dt must never poison EconomySkylineRing state
    for bad_dt in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -2.0] {
        ring.step(bad_dt, 600, Some(500), &pt_cruise, &eco_valid);
        assert!(ring.bucket_elapsed_s.is_finite());
        assert!(ring.since_last_pulse_s.is_finite());
        assert!(ring.dfco_hold_s.is_finite());
        assert!(ring.bucket_regen_wh.is_finite());
        assert!(ring.instant_l_per_100km.is_some_and(f32::is_finite));
    }
}

fn make_parked_economy_engine() -> (KodoEngine, f64) {
    use mzd_protocol::{IgnitionState, VehicleGear};

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        1.0,
    );
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), 1.0);
    eng.select_vehicle_tab(VehicleTab::Economy);
    let t = step_frames(&mut eng, 4, 1.0 / 60.0, 1.0);
    (eng, t)
}

fn sample_saved_recent_drives() -> [RecentDriveEntry; RECENT_DRIVES_MAX] {
    let mut entries = [RecentDriveEntry::default(); RECENT_DRIVES_MAX];
    entries[0] = RecentDriveEntry {
        l_per_100km: 7.4,
        dist_km: 18.0,
        utc_day: 20_010,
    };
    entries[1] = RecentDriveEntry {
        l_per_100km: 6.8,
        dist_km: 24.0,
        utc_day: 20_011,
    };
    entries
}

#[test]
fn economy_serene_empty_blocks_focus_and_ghost_taps() {
    use crate::layout::{HIT_VEHICLE_ECO_CHART_TOGGLE, HIT_VEHICLE_ECO_RESET};

    let (mut eng, t) = make_parked_economy_engine();
    // Invalid / zero / NaN saved entries remain SereneEmpty (matching renderer)
    let mut bad = [RecentDriveEntry::default(); RECENT_DRIVES_MAX];
    bad[0] = RecentDriveEntry {
        l_per_100km: 0.0,
        dist_km: 5.0,
        utc_day: 20_000,
    };
    bad[1] = RecentDriveEntry {
        l_per_100km: f32::NAN,
        dist_km: 5.0,
        utc_day: 20_001,
    };
    eng.handle_input(
        KodoInput::RecentDrivesLoaded {
            entries: bad,
            len: 2,
        },
        t,
    );
    assert_eq!(eng.economy_display_mode(), EconomyDisplayMode::SereneEmpty);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Tabs);

    // Commander Down and Push stay strictly in Tabs (single focus on Economy tab)
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t + 0.02);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Tabs);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.04);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Tabs);
    assert!(eng.frame().confirm.active.is_none());

    // Taps on hidden Reset (over centered prose at 520,278) & Chart Toggle are ignored
    let (rx, ry) = HIT_VEHICLE_ECO_RESET.center();
    let (tx, ty) = HIT_VEHICLE_ECO_CHART_TOGGLE.center();
    tap_at(&mut eng, 520.0, 278.0, t + 0.06, t + 0.08);
    tap_at(&mut eng, rx, ry, t + 0.10, t + 0.12);
    tap_at(&mut eng, tx, ty, t + 0.14, t + 0.16);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Tabs);
    assert!(eng.frame().confirm.active.is_none());
    assert!(eng.frame().status_notice.is_empty());
    assert_eq!(
        eng.frame().vehicle.eco_chart_view,
        EconomyChartView::Skyline15Min
    );

    // Bumping Right from Maintenance (Actions) into SereneEmpty Economy lands in Tabs
    eng.select_vehicle_tab(VehicleTab::Maintenance);
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t + 0.18);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Actions);
    eng.handle_input(KodoInput::KeyPress(HardKey::Right), t + 0.20);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Economy);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Tabs);
}

#[test]
fn economy_saved_only_focuses_reset_and_ignores_chart_toggle() {
    use crate::layout::{HIT_VEHICLE_ECO_CHART_TOGGLE, HIT_VEHICLE_ECO_RESET};

    let (mut eng, t) = make_parked_economy_engine();
    eng.handle_input(
        KodoInput::RecentDrivesLoaded {
            entries: sample_saved_recent_drives(),
            len: 2,
        },
        t,
    );
    assert_eq!(eng.economy_display_mode(), EconomyDisplayMode::SavedOnly);

    // Down enters Actions directly on Reset (idx 1), Rotate clamps to 1, Up returns to Tabs
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t + 0.02);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Actions);
    assert_eq!(eng.frame().vehicle.action_idx, 1);
    eng.handle_input(KodoInput::CommanderRotate(-1), t + 0.04);
    assert_eq!(eng.frame().vehicle.action_idx, 1);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.06);
    assert_eq!(eng.frame().vehicle.action_idx, 1);
    eng.handle_input(KodoInput::KeyPress(HardKey::Up), t + 0.08);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Tabs);
    assert_eq!(eng.frame().vehicle.action_idx, 0);

    // Push from Tabs enters Actions directly at idx 1; second Push invokes Reset (never chart toggle)
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.10);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Actions);
    assert_eq!(eng.frame().vehicle.action_idx, 1);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.12);
    assert!(matches!(
        eng.frame().confirm.active,
        Some(ConfirmKind::MaintenanceReset { .. })
    ));
    assert_eq!(
        eng.frame().vehicle.eco_chart_view,
        EconomyChartView::Skyline15Min
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.14);

    // Bumping Right from Maintenance (Actions) into SavedOnly Economy lands on Reset (idx 1)
    eng.select_vehicle_tab(VehicleTab::Maintenance);
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t + 0.16);
    eng.handle_input(KodoInput::KeyPress(HardKey::Right), t + 0.18);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Economy);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Actions);
    assert_eq!(eng.frame().vehicle.action_idx, 1);
    eng.handle_input(KodoInput::KeyPress(HardKey::Up), t + 0.20);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Tabs);

    // Hidden Chart Toggle tap is ignored in SavedOnly; Reset tap works
    let (rx, ry) = HIT_VEHICLE_ECO_RESET.center();
    let (tx, ty) = HIT_VEHICLE_ECO_CHART_TOGGLE.center();
    tap_at(&mut eng, tx, ty, t + 0.22, t + 0.24);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Tabs);
    assert_eq!(
        eng.frame().vehicle.eco_chart_view,
        EconomyChartView::Skyline15Min
    );
    tap_at(&mut eng, rx, ry, t + 0.26, t + 0.28);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Actions);
    assert_eq!(eng.frame().vehicle.action_idx, 1);
    assert!(matches!(
        eng.frame().confirm.active,
        Some(ConfirmKind::MaintenanceReset { .. })
    ));
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.30);

    // Clearing recent drives while focused in SavedOnly reconciles straight to Tabs
    eng.handle_input(
        KodoInput::RecentDrivesLoaded {
            entries: [RecentDriveEntry::default(); RECENT_DRIVES_MAX],
            len: 0,
        },
        t + 0.32,
    );
    assert_eq!(eng.economy_display_mode(), EconomyDisplayMode::SereneEmpty);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Tabs);
    assert_eq!(eng.frame().vehicle.action_idx, 0);
}

#[test]
fn economy_live_and_telemetry_transitions_reconcile_focus() {
    use crate::layout::HIT_VEHICLE_ECO_CHART_TOGGLE;
    use mzd_protocol::{EEM_VALID_CLUSTER_AVG, EEM_VALID_PULSES, EnergyEconomyEvent, VehicleGear};

    let (mut eng, t) = make_parked_economy_engine();
    eng.handle_input(
        KodoInput::RecentDrivesLoaded {
            entries: sample_saved_recent_drives(),
            len: 2,
        },
        t,
    );
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_CLUSTER_AVG,
            cluster_avg_fuel_raw: 720,
            ..EnergyEconomyEvent::default()
        }),
        t + 0.02,
    );
    assert_eq!(eng.economy_display_mode(), EconomyDisplayMode::Live);

    // Live mode exposes both actions (0 = chart toggle, 1 = Reset) & Up steps 1 -> 0 -> Tabs
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t + 0.04);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Actions);
    assert_eq!(eng.frame().vehicle.action_idx, 0);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.06);
    assert_eq!(eng.frame().vehicle.action_idx, 1);
    eng.handle_input(KodoInput::KeyPress(HardKey::Up), t + 0.08);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Actions);
    assert_eq!(eng.frame().vehicle.action_idx, 0);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.10);
    assert_eq!(
        eng.frame().vehicle.eco_chart_view,
        EconomyChartView::RecentDrives
    );
    let (tx, ty) = HIT_VEHICLE_ECO_CHART_TOGGLE.center();
    tap_at(&mut eng, tx, ty, t + 0.12, t + 0.14);
    assert_eq!(
        eng.frame().vehicle.eco_chart_view,
        EconomyChartView::Skyline15Min
    );

    // Live (Actions, idx 0) -> SavedOnly reconciles focus immediately to Reset (idx 1)
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent::default()),
        t + 0.16,
    );
    assert_eq!(eng.economy_display_mode(), EconomyDisplayMode::SavedOnly);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Actions);
    assert_eq!(eng.frame().vehicle.action_idx, 1);

    // Live (Actions, idx 0) driven purely by DFCO -> skyline DFCO exit -> SereneEmpty Tabs
    eng.handle_input(
        KodoInput::RecentDrivesLoaded {
            entries: [RecentDriveEntry::default(); RECENT_DRIVES_MAX],
            len: 0,
        },
        t + 0.18,
    );
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 600,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        t + 0.20,
    );
    eng.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            engine_rpm: Some(1_800),
            accel_pedal_raw: Some(0),
            ..PowertrainTelemetry::default()
        }),
        t + 0.20,
    );
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_PULSES,
            odo_pulse_total: 100,
            fuel_pulse_total: 100,
            ..EnergyEconomyEvent::default()
        }),
        t + 0.20,
    );
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_PULSES,
            odo_pulse_total: 200,
            fuel_pulse_total: 100,
            ..EnergyEconomyEvent::default()
        }),
        t + 0.22,
    );
    let t = step_frames(&mut eng, 40, 1.0 / 60.0, t + 0.24);
    assert_eq!(eng.economy_display_mode(), EconomyDisplayMode::Live);
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Actions);
    assert_eq!(eng.frame().vehicle.action_idx, 0);

    // Slow to 5 km/h so skyline exits DFCO and clears instantaneous packets -> reconciles to Tabs
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 50,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        t + 0.02,
    );
    let _ = step_frames(&mut eng, 5, 1.0 / 60.0, t + 0.04);
    assert_eq!(eng.economy_display_mode(), EconomyDisplayMode::SereneEmpty);
    assert_eq!(eng.frame().vehicle.zone, VehicleZone::Tabs);
    assert_eq!(eng.frame().vehicle.action_idx, 0);
}

#[test]
fn ieloop_stage1_dir_rly_stays_direct12v_across_accel_cruise_and_decel() {
    use mzd_protocol::{
        DCDC_FLAG_CTL_START, DCDC_FLAG_DIR_CNNCT_RLY, DCDC_FLAG_FORCED_TERM, EEM_VALID_BATT_SOC,
        EEM_VALID_DCDC, EEM_VALID_IELOOP_BARS, EEM_VALID_IELOOP_TOTALS, EEM_VALID_ISTOP_READINESS,
        EEM_VALID_REGEN_EQUIP, EnergyEconomyEvent, ISTOP_FLAG_DENY_DPF, IgnitionState, VehicleGear,
    };

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    eng.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            engine_rpm: Some(1_750),
            coolant_temp_c: Some(86),
            ..PowertrainTelemetry::default()
        }),
        1.0,
    );
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 423,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        1.0,
    );
    let stage1_base = EnergyEconomyEvent {
        valid_mask: EEM_VALID_REGEN_EQUIP
            | EEM_VALID_DCDC
            | EEM_VALID_BATT_SOC
            | EEM_VALID_IELOOP_BARS
            | EEM_VALID_IELOOP_TOTALS,
        regen_type: 2,
        dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
        dcdc_soc_chrg_over_u_rq: 17,
        battery_soc_pct_x10: 590,
        cap_soc_pct_warn: 36,
        elec_load_iel_raw: 380,
        ..EnergyEconomyEvent::default()
    };

    // Stage 1 (dir_rly == 1) across accel, cruise, AND real-car moving DFCO decel (369..803 W +
    // bars) MUST stay strictly in Direct12V with 0.0 Wh integrated across every bypass sub-state.
    eng.handle_input(KodoInput::EnergyEconomyUpdated(stage1_base), 1.0);
    let mut t = step_frames(&mut eng, 5, 1.0 / 60.0, 1.0);
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
    );

    for &(watts, bars) in &[(369u16, 6u8), (687, 8), (803, 9)] {
        let decel_ev = EnergyEconomyEvent {
            regen_bar_lvl: bars,
            regen_power_iel_raw: watts,
            regen_ctl_stat: 2,
            ..stage1_base
        };
        eng.handle_input(KodoInput::EnergyEconomyUpdated(decel_ev), t);
        t = step_frames(&mut eng, 30, 1.0 / 60.0, t);
        assert_eq!(
            eng.vehicle_telemetry().electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::Charging12V),
            "Stage 1 dir_rly == 1 moving DFCO ({watts} W, {bars} bars) must stay Direct12V"
        );
        assert_eq!(
            eng.vehicle_telemetry().display_electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
        );
        assert_eq!(eng.vehicle_telemetry().stability.display_regen_w(), Some(0));
        assert_eq!(eng.vehicle_telemetry().regen_wh_accum, 0.0);
        assert_eq!(eng.vehicle_telemetry().skyline.bucket_regen_wh, 0.0);
    }

    let stage1_cases = [
        (
            EnergyEconomyEvent {
                dcdc_soc_chrg_over_u_rq: 31,
                battery_soc_pct_x10: 760,
                elec_load_iel_raw: 320,
                regen_bar_lvl: 6,
                regen_power_iel_raw: 520,
                ..stage1_base
            },
            Direct12vSub::Normal,
        ),
        (
            EnergyEconomyEvent {
                dcdc_soc_chrg_over_u_rq: 31,
                battery_soc_pct_x10: 760,
                elec_load_iel_raw: 740,
                regen_bar_lvl: 6,
                regen_power_iel_raw: 520,
                ..stage1_base
            },
            Direct12vSub::HighLoad,
        ),
        (
            EnergyEconomyEvent {
                valid_mask: stage1_base.valid_mask | EEM_VALID_ISTOP_READINESS,
                istop_flags: ISTOP_FLAG_DENY_DPF,
                regen_bar_lvl: 6,
                regen_power_iel_raw: 520,
                ..stage1_base
            },
            Direct12vSub::DpfRegen,
        ),
        (
            EnergyEconomyEvent {
                dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY | DCDC_FLAG_FORCED_TERM,
                regen_bar_lvl: 6,
                regen_power_iel_raw: 520,
                ..stage1_base
            },
            Direct12vSub::DcDcStandby,
        ),
        (
            EnergyEconomyEvent {
                dcdc_flags: 0,
                regen_bar_lvl: 6,
                regen_power_iel_raw: 520,
                ..stage1_base
            },
            Direct12vSub::DcDcStandby,
        ),
    ];
    for (ev, expected_sub) in stage1_cases {
        eng.handle_input(KodoInput::EnergyEconomyUpdated(ev), t);
        t = step_frames(&mut eng, 5, 1.0 / 60.0, t);
        assert_eq!(
            eng.vehicle_telemetry().electrical_state(),
            IeloopElectricalState::Direct12V(expected_sub)
        );
        assert_eq!(eng.vehicle_telemetry().regen_wh_accum, 0.0);
        assert_eq!(eng.vehicle_telemetry().skyline.bucket_regen_wh, 0.0);
    }
}

#[test]
fn ieloop_stage2_open_bypass_captures_regen_wh_and_holds_calm_exit() {
    use mzd_protocol::{
        DCDC_FLAG_CTL_START, EEM_VALID_BATT_SOC, EEM_VALID_DCDC, EEM_VALID_IELOOP_BARS,
        EEM_VALID_IELOOP_TOTALS, EEM_VALID_REGEN_EQUIP, EnergyEconomyEvent, IgnitionState,
        VehicleGear,
    };

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    eng.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            engine_rpm: Some(1_750),
            coolant_temp_c: Some(86),
            ..PowertrainTelemetry::default()
        }),
        1.0,
    );
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 423,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        1.0,
    );

    let stage2_supply = EnergyEconomyEvent {
        valid_mask: EEM_VALID_REGEN_EQUIP
            | EEM_VALID_DCDC
            | EEM_VALID_BATT_SOC
            | EEM_VALID_IELOOP_BARS
            | EEM_VALID_IELOOP_TOTALS,
        regen_type: 2,
        dcdc_flags: DCDC_FLAG_CTL_START,
        dcdc_soc_chrg_over_u_rq: 31,
        battery_soc_pct_x10: 740,
        cap_soc_pct_warn: 68,
        regen_bar_lvl: 0,
        regen_power_iel_raw: 0,
        elec_load_iel_raw: 380,
        ..EnergyEconomyEvent::default()
    };
    eng.handle_input(KodoInput::EnergyEconomyUpdated(stage2_supply), 1.0);
    let mut t = step_frames(&mut eng, 5, 1.0 / 60.0, 1.0);
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::CapacitorSupply
    );

    // Stage 2 open bypass (dir_rly == 0) rejects a 50 ms blip, commits within ~117 ms,
    // integrates Drive Regen Wh + skyline bucket Wh, and holds 400 ms on exit.
    let stage2_regen = EnergyEconomyEvent {
        regen_bar_lvl: 8,
        regen_power_iel_raw: 1_200,
        ..stage2_supply
    };
    eng.handle_input(KodoInput::EnergyEconomyUpdated(stage2_regen), t);
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::Regenerating
    );
    t = step_frames(&mut eng, 3, 1.0 / 60.0, t); // 50 ms < 100 ms -> still held
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::CapacitorSupply
    );
    t = step_frames(&mut eng, 4, 1.0 / 60.0, t); // ~117 ms >= 100 ms -> committed!
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::Regenerating
    );
    assert_eq!(
        eng.vehicle_telemetry().stability.display_regen_w(),
        Some(1_200)
    );
    assert!(eng.vehicle_telemetry().regen_wh_accum > 0.0);
    assert!(eng.vehicle_telemetry().skyline.bucket_regen_wh > 0.0);

    eng.handle_input(KodoInput::EnergyEconomyUpdated(stage2_supply), t);
    t = step_frames(&mut eng, 12, 1.0 / 60.0, t);
    assert_eq!(eng.vehicle_telemetry().stability.display_regen_w(), Some(0));
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::Regenerating
    );
    let _ = step_frames(&mut eng, 18, 1.0 / 60.0, t);
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::CapacitorSupply
    );
}

#[test]
fn economy_60fps_smoothing_glides_cleanly_without_zero_ramp_and_handles_dfco() {
    use crate::state::vehicle::{EconomySmoothInput, EconomyVisualSmoother};
    use mzd_protocol::{EEM_VALID_PULSES, EnergyEconomyEvent, PowertrainTelemetry};

    let mut ring = EconomySkylineRing::default();
    let recent = RecentDrivesRing::default();
    let eco = EnergyEconomyEvent {
        valid_mask: EEM_VALID_PULSES,
        ..EnergyEconomyEvent::default()
    };
    let pt_cruise = PowertrainTelemetry {
        engine_rpm: Some(1_800),
        accel_pedal_raw: Some(18),
        ..PowertrainTelemetry::default()
    };
    let pt_coast = PowertrainTelemetry {
        engine_rpm: Some(1_600),
        accel_pedal_raw: Some(0),
        ..PowertrainTelemetry::default()
    };

    // Seed initial fueled cruise (~15.7 MPG: 100 odo / 15 fuel => 15.0 L/100km)
    let mut odo = 1_000u32;
    let mut fuel = 100u32;
    let mut feed = |r: &mut EconomySkylineRing, d_o: u32, d_f: u32| {
        odo += d_o;
        fuel += d_f;
        r.ingest_pulses(&EnergyEconomyEvent {
            valid_mask: EEM_VALID_PULSES,
            odo_pulse_total: odo,
            fuel_pulse_total: fuel,
            ..EnergyEconomyEvent::default()
        });
    };
    feed(&mut ring, 0, 0);
    feed(&mut ring, 100, 15);
    ring.step(0.016, 600, None, &pt_cruise, &eco);
    let initial_raw = ring.instant_in_unit(FuelEconomyUnit::MpgUs).unwrap();

    let mut sm = EconomyVisualSmoother::default();
    let step_sm = |sm: &mut EconomyVisualSmoother,
                   dt: f32,
                   unit: FuelEconomyUnit,
                   avg: Option<f32>,
                   r: &EconomySkylineRing| {
        sm.step(
            dt,
            &EconomySmoothInput {
                unit,
                avg_opt: avg,
                this_drive_opt: avg,
                skyline: r,
                recent_drives: &recent,
            },
        );
    };

    // 1. First sample arrival snaps immediately (NEVER animates up from 0.0!)
    step_sm(
        &mut sm,
        1.0 / 60.0,
        FuelEconomyUnit::MpgUs,
        Some(28.0),
        &ring,
    );
    assert!((sm.inst_num_for(FuelEconomyUnit::MpgUs).unwrap() - initial_raw).abs() < 1e-4);
    assert!((sm.avg_for(FuelEconomyUnit::MpgUs).unwrap() - 28.0).abs() < 1e-4);
    assert!(sm.above_avg_blend_for(FuelEconomyUnit::MpgUs).unwrap() < 0.01);

    // 2. Large step upward (light throttle -> ~42 MPG): glides monotonically across 60 fps frames
    for _ in 0..4 {
        feed(&mut ring, 180, 10);
        ring.step(0.016, 600, None, &pt_cruise, &eco);
    }
    let high_raw = ring.instant_in_unit(FuelEconomyUnit::MpgUs).unwrap();
    assert!(high_raw > initial_raw + 15.0);

    step_sm(
        &mut sm,
        1.0 / 60.0,
        FuelEconomyUnit::MpgUs,
        Some(28.0),
        &ring,
    );
    let after_1f = sm.inst_num_for(FuelEconomyUnit::MpgUs).unwrap();
    assert!(
        after_1f > initial_raw + 0.3 && after_1f < high_raw - 5.0,
        "1-frame step must glide smoothly instead of teleporting ({initial_raw:.1} -> {after_1f:.1} -> {high_raw:.1})"
    );
    let mut prev = after_1f;
    for _ in 0..90 {
        step_sm(
            &mut sm,
            1.0 / 60.0,
            FuelEconomyUnit::MpgUs,
            Some(28.0),
            &ring,
        );
        let cur = sm.inst_num_for(FuelEconomyUnit::MpgUs).unwrap();
        assert!(cur >= prev - 1e-4);
        prev = cur;
    }
    assert!((prev - high_raw).abs() < 0.6);
    assert!(sm.above_avg_blend_for(FuelEconomyUnit::MpgUs).unwrap() > 0.95);

    // 3. DFCO entry glides bar smoothly to 1.0 & dfco_blend -> 1.0 while clearing finite inst_num
    let bar_pre_dfco = sm.inst_bar_norm_for(FuelEconomyUnit::MpgUs).unwrap();
    feed(&mut ring, 150, 0);
    for _ in 0..10 {
        ring.step(0.05, 700, None, &pt_coast, &eco);
    }
    assert!(ring.instant_is_dfco);
    step_sm(
        &mut sm,
        1.0 / 60.0,
        FuelEconomyUnit::MpgUs,
        Some(28.0),
        &ring,
    );
    assert_eq!(sm.inst_num_for(FuelEconomyUnit::MpgUs), None);
    let bar_dfco_1f = sm.inst_bar_norm_for(FuelEconomyUnit::MpgUs).unwrap();
    assert!(bar_dfco_1f > bar_pre_dfco && bar_dfco_1f < 0.99);
    for _ in 0..60 {
        step_sm(
            &mut sm,
            1.0 / 60.0,
            FuelEconomyUnit::MpgUs,
            Some(28.0),
            &ring,
        );
    }
    assert!((sm.inst_bar_norm_for(FuelEconomyUnit::MpgUs).unwrap() - 1.0).abs() < 0.02);
    assert!(sm.dfco_blend_for(FuelEconomyUnit::MpgUs).unwrap() > 0.95);

    // 4. DFCO exit snaps numeric readout to first real fueled reading while gliding bar down from 1.0
    feed(&mut ring, 120, 12);
    ring.step(0.05, 700, None, &pt_cruise, &eco);
    assert!(!ring.instant_is_dfco);
    let exit_raw = ring.instant_in_unit(FuelEconomyUnit::MpgUs).unwrap();
    step_sm(
        &mut sm,
        1.0 / 60.0,
        FuelEconomyUnit::MpgUs,
        Some(28.0),
        &ring,
    );
    assert!((sm.inst_num_for(FuelEconomyUnit::MpgUs).unwrap() - exit_raw).abs() < 1e-4);
    assert!(sm.inst_bar_norm_for(FuelEconomyUnit::MpgUs).unwrap() > (exit_raw / 60.0) + 0.25);
}

#[test]
fn economy_smoother_snaps_on_unit_change_reset_parked_skyline_rollover_and_nan_dt() {
    use crate::state::vehicle::{EconomySmoothInput, EconomyVisualSmoother, SkylineBucket};
    use mzd_protocol::{EEM_VALID_PULSES, EnergyEconomyEvent, PowertrainTelemetry};

    let mut ring = EconomySkylineRing::default();
    ring.seed_mpg_samples(&[22.0, 26.0, 30.0, 34.0], &[false, true, false, true]);
    ring.bucket_dist_km = 0.20;
    ring.bucket_fuel_l = 0.015; // 7.5 L/100km (~31.4 MPG)
    let recent = RecentDrivesRing::default();
    let mut sm = EconomyVisualSmoother::default();

    // Initial Skyline & live bucket snap immediately (zero animate from 0.0)
    sm.step(
        1.0 / 60.0,
        &EconomySmoothInput {
            unit: FuelEconomyUnit::MpgUs,
            avg_opt: Some(29.0),
            this_drive_opt: Some(30.5),
            skyline: &ring,
            recent_drives: &recent,
        },
    );
    assert!((sm.skyline_val_for(FuelEconomyUnit::MpgUs, 0).unwrap() - 22.0).abs() < 0.05);
    assert!((sm.skyline_val_for(FuelEconomyUnit::MpgUs, 3).unwrap() - 34.0).abs() < 0.05);
    assert!(sm.skyline_live_for(FuelEconomyUnit::MpgUs).unwrap() > 30.0);

    // Live bucket updates glide smoothly instead of jumping
    let live_before = sm.skyline_live_for(FuelEconomyUnit::MpgUs).unwrap();
    ring.bucket_fuel_l = 0.030; // ~15.7 MPG
    sm.step(
        1.0 / 60.0,
        &EconomySmoothInput {
            unit: FuelEconomyUnit::MpgUs,
            avg_opt: Some(29.0),
            this_drive_opt: Some(30.5),
            skyline: &ring,
            recent_drives: &recent,
        },
    );
    let live_after = sm.skyline_live_for(FuelEconomyUnit::MpgUs).unwrap();
    assert!(live_after < live_before && live_after > 18.0);

    // Newly completed bucket seeds from previous live height and glides smoothly
    ring.push_bucket(SkylineBucket {
        valid: true,
        l_per_100km: 15.0, // ~15.7 MPG
        had_ieloop_harvest: false,
    });
    sm.step(
        1.0 / 60.0,
        &EconomySmoothInput {
            unit: FuelEconomyUnit::MpgUs,
            avg_opt: Some(29.0),
            this_drive_opt: Some(30.5),
            skyline: &ring,
            recent_drives: &recent,
        },
    );
    let new_slot = sm.skyline_val_for(FuelEconomyUnit::MpgUs, 4).unwrap();
    assert!(new_slot < live_after && new_slot > 17.0);

    // Unit switch snaps immediately to L/100km and rejects stale MpgUs queries
    sm.step(
        1.0 / 60.0,
        &EconomySmoothInput {
            unit: FuelEconomyUnit::LPer100Km,
            avg_opt: Some(8.1),
            this_drive_opt: Some(7.7),
            skyline: &ring,
            recent_drives: &recent,
        },
    );
    assert_eq!(sm.avg_for(FuelEconomyUnit::MpgUs), None);
    assert!((sm.avg_for(FuelEconomyUnit::LPer100Km).unwrap() - 8.1).abs() < 1e-4);
    assert!(
        (sm.skyline_val_for(FuelEconomyUnit::LPer100Km, 0).unwrap() - (235.214_58 / 22.0)).abs()
            < 0.05
    );

    // NaN / Inf / negative dt never poison any smoothed channel
    let eco = EnergyEconomyEvent {
        valid_mask: EEM_VALID_PULSES,
        ..EnergyEconomyEvent::default()
    };
    let pt = PowertrainTelemetry::default();
    for bad_dt in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -3.0, 99.0] {
        ring.step(bad_dt, 0, None, &pt, &eco);
        sm.step(
            bad_dt,
            &EconomySmoothInput {
                unit: FuelEconomyUnit::LPer100Km,
                avg_opt: Some(8.1),
                this_drive_opt: Some(7.7),
                skyline: &ring,
                recent_drives: &recent,
            },
        );
        assert!(sm.avg_for(FuelEconomyUnit::LPer100Km).unwrap().is_finite());
        assert!(
            sm.skyline_val_for(FuelEconomyUnit::LPer100Km, 0)
                .unwrap()
                .is_finite()
        );
    }

    // Explicit Reset clears all smoothed channels cleanly
    sm.reset();
    assert_eq!(sm.avg_for(FuelEconomyUnit::LPer100Km), None);
    assert_eq!(sm.skyline_val_for(FuelEconomyUnit::LPer100Km, 0), None);
}

#[test]
fn battery_soc_pct_x10_ingestion_sna_gating_and_charging_12v_bypass() {
    use mzd_protocol::{
        DCDC_FLAG_CTL_START, DCDC_FLAG_DIR_CNNCT_RLY, EEM_VALID_BATT_SOC, EEM_VALID_DCDC,
        EEM_VALID_ISTOP_READINESS, EnergyEconomyEvent, ISTOP_FLAG_DENY_DPF, IgnitionState,
    };

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    assert_eq!(eng.vehicle_telemetry().batt_soc_pct_x10(), None);
    assert_eq!(eng.vehicle_telemetry().batt_soc_pct(), None);

    // 1. Flag clear with non-zero payload stays strictly None.
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_DCDC,
            dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
            dcdc_soc_chrg_over_u_rq: 31,
            battery_soc_pct_x10: 500,
            ..EnergyEconomyEvent::default()
        }),
        1.1,
    );
    assert_eq!(eng.vehicle_telemetry().batt_soc_pct_x10(), None);
    assert_eq!(eng.vehicle_telemetry().batt_soc_pct(), None);
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::Direct12V(Direct12vSub::Normal)
    );

    // 2. SNA (> 1000) with flag set stays strictly None and never triggers Charging12V.
    for sna in [1_001u16, 0xFFFF] {
        eng.handle_input(
            KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
                valid_mask: EEM_VALID_DCDC | EEM_VALID_BATT_SOC,
                dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
                dcdc_soc_chrg_over_u_rq: 31,
                battery_soc_pct_x10: sna,
                ..EnergyEconomyEvent::default()
            }),
            1.2,
        );
        assert_eq!(eng.vehicle_telemetry().batt_soc_pct_x10(), None);
        assert_eq!(eng.vehicle_telemetry().batt_soc_pct(), None);
        assert_eq!(
            eng.vehicle_telemetry().electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::Normal)
        );
    }

    // 3. Valid SOC values (0, 650, 651, 1000): <= 650 confirms Charging12V while bypass closed.
    for (raw, expected_sub) in [
        (0u16, Direct12vSub::Charging12V),
        (650u16, Direct12vSub::Charging12V),
        (651u16, Direct12vSub::Normal),
        (1_000u16, Direct12vSub::Normal),
    ] {
        eng.handle_input(
            KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
                valid_mask: EEM_VALID_DCDC | EEM_VALID_BATT_SOC,
                dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
                dcdc_soc_chrg_over_u_rq: 31,
                battery_soc_pct_x10: raw,
                ..EnergyEconomyEvent::default()
            }),
            1.3,
        );
        assert_eq!(eng.vehicle_telemetry().batt_soc_pct_x10(), Some(raw));
        let pct = eng.vehicle_telemetry().batt_soc_pct().unwrap();
        assert!((pct - f32::from(raw) * 0.1).abs() < 1e-4);
        assert_eq!(
            eng.vehicle_telemetry().electrical_state(),
            IeloopElectricalState::Direct12V(expected_sub)
        );
    }

    // 4. Legacy o17 == 17 recovery still classifies Charging12V when SOC is absent or > 650.
    for (mask, soc) in [
        (EEM_VALID_DCDC, 0u16),
        (EEM_VALID_DCDC | EEM_VALID_BATT_SOC, 720u16),
    ] {
        eng.handle_input(
            KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
                valid_mask: mask,
                dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
                dcdc_soc_chrg_over_u_rq: 17,
                battery_soc_pct_x10: soc,
                ..EnergyEconomyEvent::default()
            }),
            1.4,
        );
        assert_eq!(
            eng.vehicle_telemetry().electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
        );
    }

    // 5. DPF regen retains priority over low SOC, and open bypass stays CapacitorSupply.
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_DCDC | EEM_VALID_BATT_SOC | EEM_VALID_ISTOP_READINESS,
            dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
            dcdc_soc_chrg_over_u_rq: 31,
            istop_flags: ISTOP_FLAG_DENY_DPF,
            battery_soc_pct_x10: 600,
            ..EnergyEconomyEvent::default()
        }),
        1.5,
    );
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::Direct12V(Direct12vSub::DpfRegen)
    );
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_DCDC | EEM_VALID_BATT_SOC,
            dcdc_flags: DCDC_FLAG_CTL_START,
            dcdc_soc_chrg_over_u_rq: 31,
            battery_soc_pct_x10: 600,
            ..EnergyEconomyEvent::default()
        }),
        1.6,
    );
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::CapacitorSupply
    );

    // 6. Clearing EEM_VALID_BATT_SOC or writing SNA into tel.eco drops batt_soc_pct_x10()
    //    immediately to None (single source of truth in tel.eco, zero stale shadow).
    eng.vehicle_telemetry_mut().eco.valid_mask &= !EEM_VALID_BATT_SOC;
    assert_eq!(eng.vehicle_telemetry().batt_soc_pct_x10(), None);
    assert_eq!(eng.vehicle_telemetry().batt_soc_pct(), None);
}

#[test]
fn battery_soc_low_stays_charging12v_across_motion_and_feeds_stability() {
    use mzd_protocol::{
        DCDC_FLAG_CTL_START, DCDC_FLAG_DIR_CNNCT_RLY, EEM_VALID_BATT_SOC, EEM_VALID_DCDC,
        EEM_VALID_IELOOP_BARS, EEM_VALID_IELOOP_TOTALS, EnergyEconomyEvent, IgnitionState,
        VehicleGear,
    };

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    let low_soc_coast = EnergyEconomyEvent {
        valid_mask: EEM_VALID_DCDC
            | EEM_VALID_BATT_SOC
            | EEM_VALID_IELOOP_BARS
            | EEM_VALID_IELOOP_TOTALS,
        dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
        dcdc_soc_chrg_over_u_rq: 31,
        battery_soc_pct_x10: 585,
        regen_bar_lvl: 6,
        regen_power_iel_raw: 369,
        ..EnergyEconomyEvent::default()
    };

    // Low live 12 V SOC (58.5%, <= 650) with closed bypass + o31 feeds step_batt_soc() and
    // stays strictly in Direct12V(Charging12V) at both stationary and moving DFCO speeds,
    // integrating 0.0 Wh while dir_rly == 1.
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        1.1,
    );
    eng.handle_input(KodoInput::EnergyEconomyUpdated(low_soc_coast), 1.1);
    let mut t = step_frames(&mut eng, 5, 1.0 / 60.0, 1.1);
    assert_eq!(
        eng.vehicle_telemetry().stability.display_batt_soc_pct(),
        Some(59)
    );
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
    );

    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 420,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        t,
    );
    t = step_frames(&mut eng, 30, 1.0 / 60.0, t);
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
    );
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
    );
    assert_eq!(eng.vehicle_telemetry().regen_wh_accum, 0.0);

    // Clearing EEM_VALID_BATT_SOC clears DisplayStabilityFilter::display_batt_soc_pct().
    eng.vehicle_telemetry_mut().eco.valid_mask &= !EEM_VALID_BATT_SOC;
    let _ = step_frames(&mut eng, 2, 1.0 / 60.0, t);
    assert_eq!(
        eng.vehicle_telemetry().stability.display_batt_soc_pct(),
        None
    );
}

#[test]
fn ieloop_stage2_to_stage1_transition_freezes_wh_and_legacy_fallback_works() {
    use mzd_protocol::{
        DCDC_FLAG_CTL_START, DCDC_FLAG_DIR_CNNCT_RLY, EEM_VALID_BATT_SOC, EEM_VALID_DCDC,
        EEM_VALID_IELOOP_BARS, EEM_VALID_IELOOP_TOTALS, EnergyEconomyEvent, IgnitionState,
        VehicleGear,
    };

    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 450,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        1.0,
    );

    // 1. True Stage 2 open-bypass supercapacitor regen (dir_rly == 0) commits Regenerating
    //    and integrates real Drive Regen Wh.
    let stage2_regen = EnergyEconomyEvent {
        valid_mask: EEM_VALID_DCDC
            | EEM_VALID_BATT_SOC
            | EEM_VALID_IELOOP_BARS
            | EEM_VALID_IELOOP_TOTALS,
        dcdc_flags: DCDC_FLAG_CTL_START,
        dcdc_soc_chrg_over_u_rq: 31,
        battery_soc_pct_x10: 740,
        regen_bar_lvl: 8,
        regen_power_iel_raw: 1_100,
        elec_load_iel_raw: 320,
        ..EnergyEconomyEvent::default()
    };
    eng.handle_input(KodoInput::EnergyEconomyUpdated(stage2_regen), 1.0);
    let mut t = step_frames(&mut eng, 12, 1.0 / 60.0, 1.0);
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::Regenerating
    );
    let wh_after_stage2 = eng.vehicle_telemetry().regen_wh_accum;
    assert!(wh_after_stage2 > 0.0);

    // 2. When PCM closes the bypass relay (dir_rly == 1) even while 0x0149 still reports 480 W
    //    DFCO alternator load, electrical_state() immediately drops to Direct12V, regen_wh_accum
    //    freezes immediately (0 additional Wh), regen_w snaps to 0, and display settles cleanly.
    let stage1_dfco = EnergyEconomyEvent {
        dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
        dcdc_soc_chrg_over_u_rq: 17,
        battery_soc_pct_x10: 620,
        regen_bar_lvl: 6,
        regen_power_iel_raw: 480,
        ..stage2_regen
    };
    eng.handle_input(KodoInput::EnergyEconomyUpdated(stage1_dfco), t);
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
    );
    t = step_frames(&mut eng, 30, 1.0 / 60.0, t);
    assert_eq!(
        eng.vehicle_telemetry().regen_wh_accum,
        wh_after_stage2,
        "closing dir_rly == 1 must immediately stop integrating Drive Regen Wh"
    );
    assert_eq!(eng.vehicle_telemetry().stability.display_regen_w(), Some(0));
    assert_eq!(
        eng.vehicle_telemetry().display_electrical_state(),
        IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
    );

    // 3. Legacy fallback without EEM_VALID_DCDC ignores unvalidated dcdc_flags bits and classifies
    //    Regenerating from live 0x0149 Watts and CapacitorSupply from cap_to_elec_active.
    let legacy_regen = EnergyEconomyEvent {
        valid_mask: EEM_VALID_IELOOP_BARS | EEM_VALID_IELOOP_TOTALS,
        dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
        regen_bar_lvl: 5,
        regen_power_iel_raw: 600,
        ..EnergyEconomyEvent::default()
    };
    eng.handle_input(KodoInput::EnergyEconomyUpdated(legacy_regen), t);
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::Regenerating
    );

    let legacy_supply = EnergyEconomyEvent {
        valid_mask: EEM_VALID_IELOOP_BARS | EEM_VALID_IELOOP_TOTALS,
        cap_to_elec_active: 1,
        regen_bar_lvl: 0,
        regen_power_iel_raw: 0,
        ..EnergyEconomyEvent::default()
    };
    eng.handle_input(KodoInput::EnergyEconomyUpdated(legacy_supply), t + 0.1);
    assert_eq!(
        eng.vehicle_telemetry().electrical_state(),
        IeloopElectricalState::CapacitorSupply
    );
}

#[test]
fn ieloop_cap_soc_zero_to_two_pct_anti_flap_and_genuine_regen_rise() {
    use mzd_protocol::{EEM_VALID_IELOOP_WARN, EnergyEconomyEvent, IgnitionState};

    let raw_to_pct = |raw: u8| ((f32::from(raw) - 36.0) / 58.0).clamp(0.0, 1.0) * 100.0;

    // 1. Booting / initializing directly at raw 0x0112 = 37 (1.724%) latches cleanly at 0%, never 2%.
    let mut f = DisplayStabilityFilter::default();
    f.step(
        0.016,
        Some(300),
        Some(raw_to_pct(37)),
        Some(14.1),
        Some(12.2),
        Some(0),
    );
    assert_eq!(f.display_cap_pct(), Some(0));
    assert_eq!(f.display_cap_frac(), Some(0.0));

    // 2. Real-car parked & Stage 1 bypassed sequence (35 -> 37 -> 36 -> 37 -> 36 over 30 s)
    //    stays rock-steady at 0% and 0.0 ring fraction on every frame.
    let mut eng = wake_engine();
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), 1.0);
    let mut t = 1.0;
    for &(raw, secs) in &[(35u8, 4.0f32), (37, 8.0), (36, 6.0), (37, 6.0), (36, 6.0)] {
        eng.handle_input(
            KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
                valid_mask: EEM_VALID_IELOOP_WARN,
                cap_soc_pct_warn: raw,
                ..EnergyEconomyEvent::default()
            }),
            t,
        );
        let frames = (secs * 60.0) as usize;
        for _ in 0..frames {
            t = step_frames(&mut eng, 1, 1.0 / 60.0, t);
            assert_eq!(
                eng.vehicle_telemetry().stability.display_cap_pct(),
                Some(0),
                "raw 0x0112={raw} must not flap 0% <-> 2%"
            );
            assert_eq!(
                eng.vehicle_telemetry().stability.display_cap_frac(),
                Some(0.0)
            );
        }
    }

    // 3. Single-frame raw=38 (3.45%) spike back to 37 stays rock-steady at 0%.
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_IELOOP_WARN,
            cap_soc_pct_warn: 38,
            ..EnergyEconomyEvent::default()
        }),
        t,
    );
    t = step_frames(&mut eng, 1, 1.0 / 60.0, t);
    assert_eq!(eng.vehicle_telemetry().stability.display_cap_pct(), Some(0));
    eng.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_IELOOP_WARN,
            cap_soc_pct_warn: 37,
            ..EnergyEconomyEvent::default()
        }),
        t,
    );
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    assert_eq!(eng.vehicle_telemetry().stability.display_cap_pct(), Some(0));

    // 4. Genuine Stage 2 regen ramp (36 -> 42 -> 49 -> 73 -> 94) rises promptly without lag
    //    (within <= 2.0% Schmitt deadband of true raw value, snapping cleanly to 100% at raw=94).
    for &(raw, min_pct, max_pct) in &[
        (42u8, 10u8, 11u8),
        (49, 22, 23),
        (73, 62, 65),
        (94, 100, 100),
    ] {
        eng.handle_input(
            KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
                valid_mask: EEM_VALID_IELOOP_WARN,
                cap_soc_pct_warn: raw,
                ..EnergyEconomyEvent::default()
            }),
            t,
        );
        t = step_frames(&mut eng, 120, 1.0 / 60.0, t);
        let pct = eng
            .vehicle_telemetry()
            .stability
            .display_cap_pct()
            .expect("cap pct");
        assert!(
            (min_pct..=max_pct).contains(&pct),
            "raw 0x0112={raw} expected {min_pct}..={max_pct}%, got {pct}%"
        );
    }

    // 5. Mid-range 1-LSB chatter (raw 42 <-> 43 = 10.34% <-> 12.07%) stays rock-steady.
    let mut f_mid = DisplayStabilityFilter::default();
    f_mid.step(
        0.016,
        Some(300),
        Some(raw_to_pct(42)),
        Some(14.0),
        Some(13.3),
        Some(0),
    );
    assert_eq!(f_mid.display_cap_pct(), Some(10));
    for i in 0..180 {
        let raw = if (i / 30) % 2 == 0 { 43 } else { 42 };
        f_mid.step(
            1.0 / 60.0,
            Some(300),
            Some(raw_to_pct(raw)),
            Some(14.0),
            Some(13.4),
            Some(0),
        );
        assert_eq!(
            f_mid.display_cap_pct(),
            Some(10),
            "mid-range 1-LSB 42 <-> 43 chatter must stay steady"
        );
    }
}
