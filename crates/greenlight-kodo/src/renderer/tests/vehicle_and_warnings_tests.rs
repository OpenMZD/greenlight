//! Vehicle app (i-ELOOP, Economy, Maintenance), grouped Vehicle Settings, and Warnings UI tests.

use super::{Gc2000TestHarness, mock_gl};
use crate::renderer::*;
use crate::state::KodoEngine;

fn check_vehicle_frames(
    h: &mut Gc2000TestHarness,
    tag: &str,
    count: usize,
    require_non_empty_final: bool,
) {
    for i in 0..count {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_eq!(st.vbo_grow_count, 0, "{tag} frame {i} grew VBO: {st:?}");
        assert!(
            st.draw_calls <= 10,
            "{tag} frame {i} draw_calls={} > 10",
            st.draw_calls
        );
        if require_non_empty_final && i + 1 == count {
            assert!(
                st.ribbon_verts > 0 && st.text_verts > 0,
                "{tag} final settled frame rendered empty: {st:?}"
            );
        }
    }
}

fn seed_all_vehicle_settings_fixture(eng: &mut KodoEngine, now: f64) {
    use crate::state::{
        CapabilitySupport, HalHello, KodoInput, KodoVehicleState, VEHICLE_BCM_UI_ORDER,
        VehicleSettingValue, vehicle_setting_default_i32,
    };
    use mzd_protocol::{
        GuestStorageBacking, GuestStorageInfo, IgnitionState, VehicleGear, VehicleRegion,
    };

    eng.handle_input(KodoInput::WakeSleep { awake: true }, now);
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), now);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 676,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        now,
    );

    let hello = HalHello {
        board_id: "mazda-gen1-imx6q".into(),
        display: [800, 480],
        has_backup_camera: true,
        has_carplay: true,
        has_tuner: true,
        has_hud: true,
        hud_support: CapabilitySupport::Verified,
        hud_live_tx_enabled: true,
        bose_amp: true,
        max_volume: 63,
        region: VehicleRegion::NorthAmerica,
        boot1_bytes: 0,
        verified_eq_mask: 0,
        verified_bcm_mask: VEHICLE_BCM_UI_ORDER
            .iter()
            .fold(0u32, |acc, &k| acc | k.mask_bit()),
        audio_eq: Vec::new(),
        vehicle_settings: VEHICLE_BCM_UI_ORDER
            .iter()
            .map(|&k| k.verified_descriptor(true))
            .collect(),
        guest_storage: GuestStorageInfo {
            path: "/var/lib/mzd/guest/greenlight".into(),
            backing: GuestStorageBacking::Memory,
            quota_bytes: 0,
        },
    };
    let veh_st = KodoVehicleState::from_hal_hello(
        &hello,
        65,
        |_| 0,
        |k| {
            if k.is_bool() {
                VehicleSettingValue::Bool(vehicle_setting_default_i32(k) != 0)
            } else {
                VehicleSettingValue::Int(vehicle_setting_default_i32(k))
            }
        },
    );
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(veh_st), now);
}

#[test]
fn wave29_vehicle_app_all_tabs_zero_gl_errors_zero_vbo_grow_and_settings_badges() {
    use crate::state::{
        HOME_STOP_VEHICLE, HardKey, KodoInput, Screen, SettingCategoryId, VehicleTab,
    };
    use mzd_protocol::{
        EEM_VALID_CLUSTER_AVG, EEM_VALID_IELOOP_BARS, EEM_VALID_IELOOP_FLOW,
        EEM_VALID_IELOOP_TOTALS, EEM_VALID_IELOOP_WARN, EEM_VALID_ISTOP_READINESS,
        EEM_VALID_ISTOP_STATE, EEM_VALID_PULSES, EEM_VALID_UNITS, EnergyEconomyEvent,
        ISTOP_FLAG_DENY_AC, ISTOP_FLAG_PT_READY, IgnitionState, MAINT_VALID_MAINT_WRENCH,
        MAINT_VALID_OIL_DTR_ACTIVE, MAINT_VALID_OIL_DTR_PCT, MAINT_VALID_OIL_DTR_WARN,
        MAINT_VALID_OIL_LEVEL_MONITOR, MAINT_VALID_OIL_LEVEL_SENS_WARN, MaintenanceEvent,
        VehicleGear,
    };

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    h.now = 1.0;
    seed_all_vehicle_settings_fixture(&mut h.engine, h.now);

    let eco_regen = EnergyEconomyEvent {
        valid_mask: EEM_VALID_CLUSTER_AVG
            | EEM_VALID_PULSES
            | EEM_VALID_UNITS
            | mzd_protocol::EEM_VALID_REGEN_EQUIP
            | mzd_protocol::EEM_VALID_FUEL_EQUIP
            | EEM_VALID_IELOOP_FLOW
            | EEM_VALID_IELOOP_BARS
            | EEM_VALID_IELOOP_TOTALS
            | EEM_VALID_IELOOP_WARN
            | EEM_VALID_ISTOP_STATE
            | EEM_VALID_ISTOP_READINESS,
        odo_pulse_total: 20_000,
        fuel_pulse_total: 1_500,
        cluster_avg_fuel_raw: 749,
        dist_unit_cfg: 2,
        regen_type: 2,
        fuel_type: 10,
        cap_soc_level: 4,
        cap_charge_bar_lvl: 4,
        cap_soc_pct_warn: 72,
        energy_flow_state: 1,
        regen_bar_lvl: 4,
        regen_power_iel_raw: 1800,
        elec_load_iel_raw: 360,
        istop_flags: ISTOP_FLAG_PT_READY | ISTOP_FLAG_DENY_AC,
        ..EnergyEconomyEvent::default()
    };
    let maint = MaintenanceEvent {
        valid_mask: MAINT_VALID_OIL_DTR_PCT
            | MAINT_VALID_OIL_DTR_ACTIVE
            | MAINT_VALID_OIL_DTR_WARN
            | MAINT_VALID_OIL_LEVEL_MONITOR
            | MAINT_VALID_OIL_LEVEL_SENS_WARN
            | MAINT_VALID_MAINT_WRENCH,
        oil_deterioration_pct: 74,
        oil_deterioration_active: 1,
        oil_level_monitor: 4,
        ..MaintenanceEvent::default()
    };

    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    h.step_render(60);
    assert!(h.renderer.is_deferred_warm_allowed());
    h.warm_all();
    assert!(h.renderer.is_all_warmed());
    mock_gl::reset_counters();

    // 1. i-ELOOP regen, discharge, unobserved
    h.engine
        .handle_input(KodoInput::EnergyEconomyUpdated(eco_regen), h.now);
    h.engine
        .handle_input(KodoInput::MaintenanceUpdated(maint), h.now);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    check_vehicle_frames(&mut h, "Home->Vehicle/i-ELOOP regen", 24, true);
    h.engine.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            energy_flow_state: 2,
            cap_to_elec_active: 1,
            regen_power_iel_raw: 0,
            regen_bar_lvl: 0,
            ..eco_regen
        }),
        h.now,
    );
    check_vehicle_frames(&mut h, "Vehicle/i-ELOOP discharge", 12, true);
    h.engine.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: mzd_protocol::EEM_VALID_REGEN_EQUIP,
            regen_type: 2,
            ..EnergyEconomyEvent::default()
        }),
        h.now,
    );
    check_vehicle_frames(&mut h, "Vehicle/i-ELOOP unobserved", 8, true);

    // 2. Maintenance tab + inline drill-down + ConfirmKind::MaintenanceReset
    h.engine
        .handle_input(KodoInput::EnergyEconomyUpdated(eco_regen), h.now);
    h.engine.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        h.now,
    );
    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    assert_eq!(h.engine.frame().vehicle.tab, VehicleTab::Maintenance);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    check_vehicle_frames(&mut h, "Vehicle/Maintenance", 12, true);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert!(h.engine.frame().vehicle.maint_editing);
    check_vehicle_frames(&mut h, "Vehicle/Maintenance DrillDown", 8, true);
    h.engine.handle_input(KodoInput::CommanderRotate(5), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert!(h.engine.frame().confirm.active.is_some());
    check_vehicle_frames(&mut h, "Vehicle/Maintenance Confirm", 12, true);
    for key in [HardKey::Back, HardKey::Back, HardKey::Up] {
        h.engine.handle_input(KodoInput::KeyPress(key), h.now);
    }

    // 3. Economy tab
    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    assert_eq!(h.engine.frame().vehicle.tab, VehicleTab::Economy);
    check_vehicle_frames(&mut h, "Vehicle/Economy", 15, true);

    // 4. Home Stop 3 + Settings -> Vehicle badges
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    while h.engine.frame().home_idx < HOME_STOP_VEHICLE {
        h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    }
    check_vehicle_frames(&mut h, "Home/Stop 3 Vehicle", 15, true);

    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Settings), h.now);
    h.engine.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Vehicle),
        h.now,
    );
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    h.engine.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 300,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        h.now,
    );
    for _ in 0..8 {
        h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    }
    check_vehicle_frames(&mut h, "Settings/Vehicle Park Required", 12, true);
    h.engine
        .handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Acc), h.now);
    check_vehicle_frames(&mut h, "Settings/Vehicle Ignition Required", 10, true);
}

fn seed_vehicle_v3_fixture(h: &mut Gc2000TestHarness) -> mzd_protocol::EnergyEconomyEvent {
    use crate::state::{KodoInput, PowertrainTelemetry, Screen};
    use mzd_protocol::{
        DCDC_FLAG_CTL_START, EEM_VALID_CLUSTER_AVG, EEM_VALID_DCDC, EEM_VALID_FUEL_EQUIP,
        EEM_VALID_IELOOP_BARS, EEM_VALID_IELOOP_FLOW, EEM_VALID_IELOOP_TOTALS,
        EEM_VALID_IELOOP_WARN, EEM_VALID_PULSES, EEM_VALID_REGEN_EQUIP, EEM_VALID_UNITS,
        EnergyEconomyEvent, IgnitionState, VehicleGear,
    };

    h.engine
        .handle_input(KodoInput::WakeSleep { awake: true }, h.now);
    h.engine
        .handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), h.now);
    h.engine.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 676,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        h.now,
    );
    h.engine
        .handle_input(KodoInput::UtcDayUpdated(Some(20_808)), h.now);
    h.engine
        .handle_input(KodoInput::BatteryVoltageUpdated(Some(13_920)), h.now);
    h.engine.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            coolant_temp_c: Some(88),
            engine_rpm: Some(1_850),
            odometer_km: Some(98_420),
            fuel_level_raw: Some(124),
            accel_pedal_raw: Some(0),
            ..PowertrainTelemetry::default()
        }),
        h.now,
    );

    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    h.step_render(60);
    h.warm_all();
    mock_gl::reset_counters();

    let base_eco = EnergyEconomyEvent {
        valid_mask: EEM_VALID_CLUSTER_AVG
            | EEM_VALID_PULSES
            | EEM_VALID_UNITS
            | EEM_VALID_REGEN_EQUIP
            | EEM_VALID_FUEL_EQUIP
            | EEM_VALID_IELOOP_FLOW
            | EEM_VALID_IELOOP_BARS
            | EEM_VALID_IELOOP_TOTALS
            | EEM_VALID_IELOOP_WARN
            | EEM_VALID_DCDC,
        odo_pulse_total: 100_000,
        fuel_pulse_total: 10_000,
        cluster_avg_fuel_raw: 676,
        dist_unit_cfg: 2,
        fuel_unit_cfg: 1,
        regen_type: 2,
        fuel_type: 2,
        cap_charge_bar_lvl: 5,
        cap_soc_pct_warn: 78,
        regen_bar_lvl: 5,
        regen_power_iel_raw: 1800,
        elec_load_iel_raw: 360,
        dcdc_flags: DCDC_FLAG_CTL_START,
        dcdc_out_u_rq: 158,
        regen_ctl_stat: 2,
        ..EnergyEconomyEvent::default()
    };
    h.engine
        .handle_input(KodoInput::EnergyEconomyUpdated(base_eco), h.now);
    seed_vehicle_v3_schedules_and_history(&mut h.engine, h.now);
    base_eco
}

fn seed_vehicle_v3_schedules_and_history(eng: &mut KodoEngine, now: f64) {
    use crate::state::{
        KodoInput, KodoMaintenanceSchedules, MaintenanceScheduleSlot, RecentDriveEntry,
    };
    use mzd_protocol::{
        MAINT_VALID_MAINT_WRENCH, MAINT_VALID_OIL_DTR_ACTIVE, MAINT_VALID_OIL_DTR_PCT,
        MAINT_VALID_OLS_VARIANT, MaintenanceEvent,
    };

    eng.handle_input(
        KodoInput::MaintenanceUpdated(MaintenanceEvent {
            valid_mask: MAINT_VALID_OIL_DTR_PCT
                | MAINT_VALID_OIL_DTR_ACTIVE
                | MAINT_VALID_OLS_VARIANT
                | MAINT_VALID_MAINT_WRENCH,
            oil_deterioration_pct: 70,
            oil_deterioration_active: 1,
            ols_variant: 0,
            ..MaintenanceEvent::default()
        }),
        now,
    );
    eng.handle_input(
        KodoInput::MaintenanceSchedulesLoaded(KodoMaintenanceSchedules {
            oil_flexible: false,
            oil_user_disabled: false,
            oil: MaintenanceScheduleSlot {
                enabled: true,
                interval_km: 12_070,
                interval_months: 6,
                last_reset_odo_km: Some(94_800),
                last_reset_utc_day: Some(20_740),
            },
            tires: MaintenanceScheduleSlot {
                enabled: true,
                interval_km: 12_070,
                interval_months: 0,
                last_reset_odo_km: Some(92_000),
                last_reset_utc_day: Some(20_700),
            },
            scheduled: MaintenanceScheduleSlot {
                enabled: false,
                interval_km: 24_140,
                interval_months: 12,
                last_reset_odo_km: None,
                last_reset_utc_day: None,
            },
        }),
        now,
    );
    eng.handle_input(
        KodoInput::RecentDrivesLoaded {
            entries: [
                RecentDriveEntry {
                    l_per_100km: 7.9,
                    dist_km: 14.0,
                    utc_day: 20_803,
                },
                RecentDriveEntry {
                    l_per_100km: 6.6,
                    dist_km: 29.0,
                    utc_day: 20_804,
                },
                RecentDriveEntry {
                    l_per_100km: 7.1,
                    dist_km: 18.0,
                    utc_day: 20_805,
                },
                RecentDriveEntry {
                    l_per_100km: 6.0,
                    dist_km: 41.0,
                    utc_day: 20_806,
                },
                RecentDriveEntry {
                    l_per_100km: 7.5,
                    dist_km: 12.0,
                    utc_day: 20_807,
                },
                RecentDriveEntry::default(),
            ],
            len: 5,
        },
        now,
    );
    eng.vehicle_telemetry_mut().skyline.seed_mpg_samples(
        &[
            26.0, 30.0, 35.0, 42.0, 31.0, 28.0, 36.0, 44.0, 39.0, 33.0, 30.0, 38.0, 41.0, 36.0,
            38.0,
        ],
        &[
            false, false, true, true, false, false, true, true, false, false, false, true, true,
            false, true,
        ],
    );
}

#[test]
fn wave30_vehicle_v3_all_4_ieloop_states_skyline_recent_drives_and_drilldown_zero_vbo_grow() {
    use crate::state::{HardKey, KodoInput, PowertrainTelemetry, Screen, VehicleTab};
    use mzd_protocol::{
        DCDC_FLAG_CTL_START, DCDC_FLAG_DIR_CNNCT_RLY, EnergyEconomyEvent, VehicleGear,
    };

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    mock_gl::reset_counters();
    let mut h = Gc2000TestHarness::new();
    h.now = 1.0;
    let base_eco = seed_vehicle_v3_fixture(&mut h);

    // All 4 i-ELOOP states
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    check_vehicle_frames(&mut h, "W30/i-ELOOP Regen", 16, false);
    h.engine.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            regen_bar_lvl: 0,
            regen_power_iel_raw: 0,
            regen_ctl_stat: 1,
            cap_soc_pct_warn: 85,
            dcdc_flags: DCDC_FLAG_CTL_START,
            ..base_eco
        }),
        h.now,
    );
    check_vehicle_frames(&mut h, "W30/i-ELOOP CapacitorSupply", 12, false);
    h.engine.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            regen_bar_lvl: 0,
            regen_power_iel_raw: 0,
            regen_ctl_stat: 1,
            cap_soc_pct_warn: 36,
            dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
            ..base_eco
        }),
        h.now,
    );
    check_vehicle_frames(&mut h, "W30/i-ELOOP Direct12V Normal", 12, false);
    h.engine.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            coolant_temp_c: Some(4),
            engine_rpm: Some(1_250),
            ..PowertrainTelemetry::default()
        }),
        h.now,
    );
    h.engine.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            regen_bar_lvl: 0,
            regen_power_iel_raw: 0,
            regen_ctl_stat: 0,
            cap_soc_pct_warn: 36,
            dcdc_flags: 0,
            ..base_eco
        }),
        h.now,
    );
    check_vehicle_frames(&mut h, "W30/i-ELOOP Cold DcDcStandby", 12, false);

    // Economy Skyline + Metric L/100km DFCO + Recent Drives toggle (while driving!)
    h.engine.handle_input(KodoInput::CommanderRotate(2), h.now);
    assert_eq!(h.engine.frame().vehicle.tab, VehicleTab::Economy);
    check_vehicle_frames(&mut h, "W30/Economy Skyline", 12, false);
    h.engine.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            dist_unit_cfg: 1,
            fuel_unit_cfg: 1,
            odo_pulse_total: base_eco.odo_pulse_total + 100,
            fuel_pulse_total: base_eco.fuel_pulse_total,
            ..base_eco
        }),
        h.now,
    );
    check_vehicle_frames(&mut h, "W30/Economy Metric L100 DFCO", 35, false);
    assert!(h.engine.vehicle_telemetry().skyline.instant_is_dfco);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    check_vehicle_frames(&mut h, "W30/Economy RecentDrives", 12, false);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Up), h.now);

    // Maintenance summary + Fixed Oil & Tire Rotation drill-downs (parked)
    h.engine.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        h.now,
    );
    h.engine.handle_input(KodoInput::CommanderRotate(-1), h.now);
    assert_eq!(h.engine.frame().vehicle.tab, VehicleTab::Maintenance);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    check_vehicle_frames(&mut h, "W30/Maint Summary Oil", 8, false);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    check_vehicle_frames(&mut h, "W30/Maint DrillDown Oil Fixed", 10, false);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Back), h.now);
    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    check_vehicle_frames(&mut h, "W30/Maint Summary Tires", 8, false);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    check_vehicle_frames(&mut h, "W30/Maint DrillDown Tires", 10, false);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Back), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Back), h.now);

    // 2-tab non-i-ELOOP trim redirect
    h.engine.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            regen_type: 0,
            ..base_eco
        }),
        h.now,
    );
    check_vehicle_frames(&mut h, "W30/2Tab Non-iELOOP", 10, false);
}

#[test]
fn wave32b_grouped_vehicle_settings_subpages_and_system_units_zero_vbo_grow() {
    use crate::state::{
        CapabilitySupport, HalHello, HardKey, IgnitionState, KodoInput, KodoVehicleState, NavRoute,
        Screen, SettingCategoryId, VEHICLE_BCM_UI_ORDER, VehicleGear, VehicleSettingValue,
        VehicleSettingsGroup, vehicle_setting_default_i32,
    };
    use mzd_protocol::{GuestStorageBacking, GuestStorageInfo, VehicleRegion};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    mock_gl::reset_counters();
    let mut ren = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("GLES2 GC2000 renderer");
    let mut eng = KodoEngine::new_live();
    let mut now = 1.0f64;
    eng.handle_input(KodoInput::WakeSleep { awake: true }, now);
    eng.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), now);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        now,
    );
    eng.handle_input(KodoInput::GoScreen(Screen::Home), now);
    for _ in 0..60 {
        now += 1.0 / 60.0;
        eng.step(1.0 / 60.0, now);
        ren.render_frame(&eng, 0);
    }
    assert!(ren.is_deferred_warm_allowed());
    while ren.warm_next_deferred() {}
    assert!(ren.is_all_warmed());
    mock_gl::reset_counters();
    let hello = HalHello {
        board_id: "mazda-gen1-imx6q".into(),
        display: [800, 480],
        has_backup_camera: true,
        has_carplay: true,
        has_tuner: true,
        has_hud: true,
        hud_support: CapabilitySupport::Verified,
        hud_live_tx_enabled: true,
        bose_amp: true,
        max_volume: 63,
        region: VehicleRegion::NorthAmerica,
        boot1_bytes: 0,
        verified_eq_mask: 0,
        verified_bcm_mask: VEHICLE_BCM_UI_ORDER
            .iter()
            .fold(0u32, |acc, &k| acc | k.mask_bit()),
        audio_eq: Vec::new(),
        vehicle_settings: VEHICLE_BCM_UI_ORDER
            .iter()
            .map(|&k| k.verified_descriptor(true))
            .collect(),
        guest_storage: GuestStorageInfo {
            path: "/var/lib/mzd/guest/greenlight".into(),
            backing: GuestStorageBacking::Memory,
            quota_bytes: 0,
        },
    };
    let veh_st = KodoVehicleState::from_hal_hello(
        &hello,
        75,
        |_| 0,
        |k| {
            if k.is_bool() {
                VehicleSettingValue::Bool(vehicle_setting_default_i32(k) != 0)
            } else {
                VehicleSettingValue::Int(vehicle_setting_default_i32(k))
            }
        },
    );
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(veh_st), now);
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), now);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Vehicle),
        now,
    );
    for _ in 0..20 {
        now += 1.0 / 60.0;
        eng.step(1.0 / 60.0, now);
    }

    let mut check = |eng: &mut KodoEngine, now: &mut f64, tag: &str| {
        for _ in 0..8 {
            *now += 1.0 / 60.0;
            eng.step(1.0 / 60.0, *now);
            ren.render_frame(eng, 0);
            let st = ren.last_stats();
            assert_eq!(st.vbo_grow_count, 0, "[{tag}] unexpected VBO grow");
            assert!(st.draw_calls > 0, "[{tag}] expected active draw calls");
        }
    };

    // 1. Grouped Vehicle root (5 groups)
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    check(&mut eng, &mut now, "W32B/VehicleGroupsRoot");

    // 2. Drill into Door Locks & Lighting sub-pages (single flush-left `< <Group Name>` header)
    eng.handle_input(
        KodoInput::CommanderRotate(VehicleSettingsGroup::DoorLocks.index() as i8),
        now,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    assert_eq!(
        eng.nav_route(),
        NavRoute::SettingsGroup(VehicleSettingsGroup::DoorLocks.as_u8())
    );
    check(&mut eng, &mut now, "W32B/GroupDoorLocks");

    eng.handle_input(KodoInput::KeyPress(HardKey::Back), now);
    eng.handle_input(KodoInput::CommanderRotate(1), now); // Lighting
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    assert_eq!(
        eng.nav_route(),
        NavRoute::SettingsGroup(VehicleSettingsGroup::Lighting.as_u8())
    );
    check(&mut eng, &mut now, "W32B/GroupLighting");

    // 3. System tab with 3 regional units at top
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), now);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        now,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    check(&mut eng, &mut now, "W32B/SystemUnits");
}

#[test]
fn warnings_ui_all_states_render_zero_vbo_grow_and_pass3_carplay_modal() {
    use crate::state::{
        ConfirmKind, HardKey, KodoEngine, KodoInput, NavRoute, Screen, VehicleTab, WarningId,
    };
    use mzd_protocol::{
        BODY_VALID_LIGHTS_WIPERS, BodyLightingWipersEvent, VehicleWarningsEvent, WARN_AWD_4X4,
        WARN_BMS, WARN_DPF, WARN_EPB_MALFUNCTION, WARN_ETC, WARN_EVP_MALFUNCTION,
        WARN_FUEL_CAP_OFF, WARN_FUEL_FILTER, WARN_GLOWPLUG, WARN_LOW_FUEL, WARN_MIL,
        WARN_OIL_DETERIORATE, WARN_OIL_LEVEL, WARN_OIL_PRESSURE, WARN_SRC_0102, WARN_SRC_0106,
        WARN_SRC_0143, WARN_SRC_0157, WARN_TPMS,
    };

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    mock_gl::reset_counters();
    let mut ren = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("GLES2 GC2000 renderer");
    let mut eng = KodoEngine::new_live();
    let mut now = 1.0f64;

    // Warm renderer once so VBOs and deferred shaders are pre-allocated cleanly.
    for _ in 0..60 {
        now += 1.0 / 60.0;
        eng.step(1.0 / 60.0, now);
        ren.render_frame(&eng, 0);
    }
    while ren.warm_next_deferred() {}
    mock_gl::reset_counters();

    let mut check = |eng: &mut KodoEngine, now: &mut f64, tag: &str| {
        for _ in 0..8 {
            *now += 1.0 / 60.0;
            eng.step(1.0 / 60.0, *now);
            ren.render_frame(eng, 0);
            let st = ren.last_stats();
            assert_eq!(st.vbo_grow_count, 0, "[{tag}] unexpected VBO grow");
            assert!(st.draw_calls > 0, "[{tag}] expected active draw calls");
        }
    };

    // 1. Maintenance clear (0 warnings, row 3 Warnings focused)
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), now);
    eng.select_vehicle_tab(VehicleTab::Maintenance);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now); // focus rows
    eng.handle_input(KodoInput::CommanderRotate(3), now); // row 3 = Warnings
    check(&mut eng, &mut now, "Warnings/MaintClear");

    // 2. Empty Warnings List
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    assert_eq!(eng.nav_route(), NavRoute::VehicleWarningsList);
    check(&mut eng, &mut now, "Warnings/ListEmpty");

    // 3. Inject 3 mixed-severity warnings (Critical + Caution + Info) -> Critical modal over Vehicle
    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
            warning_bits_lo: WARN_OIL_PRESSURE | WARN_TPMS,
            ..Default::default()
        }),
        now,
    );
    eng.handle_input(
        KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
            valid_mask: BODY_VALID_LIGHTS_WIPERS,
            washer_fluid_level: 1,
            ..Default::default()
        }),
        now,
    );
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    check(&mut eng, &mut now, "Warnings/CriticalModalOverVehicle");

    // 4. Hit OK -> Warnings List (3 active) -> Detail (OilPressure) -> Maintenance (3 active)
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    assert_eq!(eng.frame().confirm.active, None);
    check(&mut eng, &mut now, "Warnings/List3Active");

    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    assert_eq!(
        eng.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::OilPressure)
    );
    check(&mut eng, &mut now, "Warnings/DetailOilPressure");

    eng.handle_input(KodoInput::KeyPress(HardKey::Back), now); // -> List
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), now); // -> Maintenance row 3
    check(&mut eng, &mut now, "Warnings/Maint3Active");

    // 5. 15 active warnings scrolled list (> 4 rows + scroll filament)
    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0106 | WARN_SRC_0143 | WARN_SRC_0102,
            warning_bits_lo: WARN_OIL_PRESSURE
                | WARN_TPMS
                | WARN_MIL
                | WARN_ETC
                | WARN_EPB_MALFUNCTION
                | WARN_EVP_MALFUNCTION
                | WARN_OIL_LEVEL
                | WARN_OIL_DETERIORATE
                | WARN_LOW_FUEL
                | WARN_BMS
                | WARN_AWD_4X4
                | WARN_DPF
                | WARN_FUEL_FILTER
                | WARN_FUEL_CAP_OFF
                | WARN_GLOWPLUG,
            ..Default::default()
        }),
        now,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now); // open WarningsList
    eng.handle_input(KodoInput::CommanderRotate(6), now); // scroll mid-window
    check(&mut eng, &mut now, "Warnings/List14Scrolled");

    // 6. Critical Warning modal over live CarPlay backdrop (Pass-3 Kawase blur + single composite!)
    eng.handle_input(KodoInput::ClearVehicleWarnings, now);
    eng.handle_input(KodoInput::CarPlayConnected(true), now);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), now);
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), now);
    check(&mut eng, &mut now, "Warnings/LiveCarPlay");
    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157,
            warning_bits_lo: WARN_OIL_PRESSURE,
            ..Default::default()
        }),
        now,
    );
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    check(&mut eng, &mut now, "Warnings/CriticalModalOverCarPlay");
}

#[test]
fn glow_plug_warning_uses_dedicated_icon_and_renders_with_oil_and_washer_zero_vbo_grow() {
    use crate::state::{
        HardKey, KodoInput, NavRoute, Screen, VehicleTab, WarningIconKind, WarningId,
    };
    use mzd_protocol::{
        BODY_VALID_LIGHTS_WIPERS, BodyLightingWipersEvent, VehicleWarningsEvent, WARN_GLOWPLUG,
        WARN_OIL_PRESSURE, WARN_SRC_0102, WARN_SRC_0157,
    };

    assert_eq!(WarningId::GlowPlug.spec().icon, WarningIconKind::GlowPlug);
    assert_eq!(WarningId::OilPressure.spec().icon, WarningIconKind::Oil);
    assert_eq!(
        WarningId::WasherFluidLow.spec().icon,
        WarningIconKind::Washer
    );

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    h.warm_all();
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Vehicle), h.now);
    h.engine.select_vehicle_tab(VehicleTab::Maintenance);
    // Row 0 = Oil Change (renders refreshed diagonal wrench + droplet oil service emblem).
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    check_vehicle_frames(&mut h, "maint:oil_service_emblem", 12, true);

    // Inject Oil + GlowPlug + WasherFluidLow warnings and inspect List + GlowPlug/Washer Detail.
    h.engine.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0102,
            warning_bits_lo: WARN_OIL_PRESSURE | WARN_GLOWPLUG,
            ..Default::default()
        }),
        h.now,
    );
    h.engine.handle_input(
        KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
            valid_mask: BODY_VALID_LIGHTS_WIPERS,
            washer_fluid_level: 1,
            ..Default::default()
        }),
        h.now,
    );
    // Dismiss Critical OilPressure modal, navigate to Warnings list -> GlowPlug & Washer details.
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    h.engine.handle_input(KodoInput::CommanderRotate(3), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert_eq!(h.engine.nav_route(), NavRoute::VehicleWarningsList);
    check_vehicle_frames(&mut h, "warnings:list_oil_glowplug_washer", 8, true);

    // Row 1 = WasherFluidLow (Info), Row 2 = GlowPlug (Info, higher catalog ordinal).
    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert_eq!(
        h.engine.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::WasherFluidLow)
    );
    check_vehicle_frames(&mut h, "warnings:detail_washer", 8, true);

    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Back), h.now);
    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert_eq!(
        h.engine.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::GlowPlug)
    );
    check_vehicle_frames(&mut h, "warnings:detail_glowplug", 8, true);
}

#[test]
fn ieloop_regen_power_kw_formatting_covers_coast_ramps_and_fallbacks() {
    use crate::renderer::geometry::StackStr;
    use crate::renderer::vehicle::ieloop::format_ieloop_regen_power;

    let mut buf = StackStr::<24>::new();
    for (watts, expected) in [
        (Some(1_300), "+1.3 kW"),
        (Some(800), "+0.8 kW"),
        (Some(400), "+0.4 kW"),
        (Some(200), "+0.2 kW"),
        (Some(100), "+0.1 kW"),
        (Some(50), "+50 W"),
        (Some(0), "0.0 kW"),
        (None, "--"),
    ] {
        format_ieloop_regen_power(&mut buf, watts);
        assert_eq!(buf.as_str(), expected, "regen_w={watts:?}");
    }
}
