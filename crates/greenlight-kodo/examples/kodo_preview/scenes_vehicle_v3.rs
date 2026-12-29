//! Native Vehicle App preview suite (`--wave30`: i-ELOOP incl. Charging 12V, calm 2-column
//! Economy History / Recent Drives, and Maintenance chassis list + inline schedule editor).

use greenlight_kodo::state::{
    HardKey, KodoEngine, KodoInput, KodoMaintenanceSchedules, MaintenanceScheduleSlot,
    PairedDeviceUi, PowertrainTelemetry, RecentDriveEntry, Screen, StackStr, VehicleTab,
};
use mzd_protocol::{
    DCDC_FLAG_CTL_START, DCDC_FLAG_DIR_CNNCT_RLY, EEM_VALID_CLUSTER_AVG, EEM_VALID_DCDC,
    EEM_VALID_FUEL_EQUIP, EEM_VALID_IELOOP_BARS, EEM_VALID_IELOOP_FLOW, EEM_VALID_IELOOP_TOTALS,
    EEM_VALID_IELOOP_WARN, EEM_VALID_PULSES, EEM_VALID_REGEN_EQUIP, EEM_VALID_UNITS,
    EnergyEconomyEvent, IgnitionState, MAINT_VALID_MAINT_WRENCH, MAINT_VALID_OIL_DTR_ACTIVE,
    MAINT_VALID_OIL_DTR_PCT, MAINT_VALID_OIL_DTR_WARN, MAINT_VALID_OIL_LEVEL_MONITOR,
    MAINT_VALID_OIL_LEVEL_SENS_WARN, MAINT_VALID_OLS_VARIANT, MaintenanceEvent, VehicleGear,
};

use super::host::{PreviewHarness, step_settled};

pub(super) fn v3_base_eco() -> EnergyEconomyEvent {
    EnergyEconomyEvent {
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
        cluster_avg_fuel_raw: 676, // 34.8 MPG
        dist_unit_cfg: 2,          // miles
        fuel_unit_cfg: 1,
        regen_type: 2, // i-ELOOP equipped
        fuel_type: 2,  // US Skyactiv-G (no i-stop)
        cap_soc_level: 5,
        cap_charge_bar_lvl: 5,
        cap_soc_pct_warn: 78,
        energy_flow_state: 1,
        cap_to_elec_active: 0,
        regen_bar_lvl: 5,
        regen_power_iel_raw: 1800,
        elec_load_iel_raw: 360,
        dcdc_flags: DCDC_FLAG_CTL_START,
        dcdc_out_u_rq: 158,
        dcdc_soc_chrg_over_u_rq: 31,
        regen_ctl_stat: 2,
        ..EnergyEconomyEvent::default()
    }
}

fn v3_base_maint() -> MaintenanceEvent {
    MaintenanceEvent {
        valid_mask: MAINT_VALID_OIL_DTR_PCT
            | MAINT_VALID_OIL_DTR_ACTIVE
            | MAINT_VALID_OIL_DTR_WARN
            | MAINT_VALID_OIL_LEVEL_MONITOR
            | MAINT_VALID_OIL_LEVEL_SENS_WARN
            | MAINT_VALID_OLS_VARIANT
            | MAINT_VALID_MAINT_WRENCH,
        oil_deterioration_pct: 70,
        oil_deterioration_active: 1,
        oil_deterioration_warn: 0,
        oil_level_monitor: 4,
        oil_level_sens_warn: 0,
        ols_variant: 0,
        maint_wrench_active: 0,
        ..MaintenanceEvent::default()
    }
}

pub(super) fn v3_base_pt() -> PowertrainTelemetry {
    PowertrainTelemetry {
        coolant_temp_c: Some(88),
        engine_rpm: Some(1_850),
        odometer_km: Some(98_420),
        fuel_level_raw: Some(124),
        accel_pedal_raw: Some(14),
        can_battery_mv: Some(13_900),
        ..PowertrainTelemetry::default()
    }
}

pub(super) fn make_v3_engine(wt_ref: &mut f64) -> KodoEngine {
    let mut e = KodoEngine::new_live();
    e.handle_input(
        KodoInput::ClockSync {
            hour_24: 10,
            minute: 14,
            date_label: StackStr::from_str_trunc("SAT · DEC 19"),
            clock_valid: true,
            outside_temp_f: Some(64),
        },
        *wt_ref,
    );
    e.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("Driver iPhone")),
        *wt_ref,
    );
    e.set_paired_devices(&[PairedDeviceUi::new("Driver iPhone", true, false)]);
    e.handle_input(KodoInput::CarPlayConnected(true), *wt_ref);
    e.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), *wt_ref);
    e.handle_input(KodoInput::UtcDayUpdated(Some(20_808)), *wt_ref);
    e.handle_input(KodoInput::BatteryVoltageUpdated(Some(13_920)), *wt_ref);
    e.handle_input(KodoInput::PowertrainUpdated(v3_base_pt()), *wt_ref);
    e.handle_input(KodoInput::EnergyEconomyUpdated(v3_base_eco()), *wt_ref);
    e.handle_input(KodoInput::MaintenanceUpdated(v3_base_maint()), *wt_ref);
    e
}

fn run_ieloop_v3_scenes(h: &mut PreviewHarness, wt: &mut f64) -> Result<(), String> {
    let base_eco = v3_base_eco();
    let base_pt = v3_base_pt();

    // 01. i-ELOOP — Regenerating
    let mut e1 = make_v3_engine(wt);
    e1.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 676,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        *wt,
    );
    e1.vehicle_telemetry_mut().regen_wh_accum = 24.8;
    e1.handle_input(KodoInput::GoScreen(Screen::Vehicle), *wt);
    step_settled(&mut e1, 90, wt);
    h.shot("01-ieloop-regen", &e1)?;

    // 02. i-ELOOP — Capacitor Supply
    let mut e2 = make_v3_engine(wt);
    let eco_cap = EnergyEconomyEvent {
        cap_soc_pct_warn: 85,
        cap_charge_bar_lvl: 5,
        energy_flow_state: 2,
        cap_to_elec_active: 1,
        regen_bar_lvl: 0,
        regen_power_iel_raw: 0,
        elec_load_iel_raw: 340,
        dcdc_flags: DCDC_FLAG_CTL_START,
        regen_ctl_stat: 1,
        ..base_eco
    };
    e2.handle_input(KodoInput::EnergyEconomyUpdated(eco_cap), *wt);
    e2.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 563,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        *wt,
    );
    e2.vehicle_telemetry_mut().regen_wh_accum = 19.4;
    e2.handle_input(KodoInput::GoScreen(Screen::Vehicle), *wt);
    step_settled(&mut e2, 90, wt);
    h.shot("02-ieloop-capacitor", &e2)?;

    // 03. i-ELOOP — Direct 12V Normal
    let mut e3 = make_v3_engine(wt);
    let eco_d12 = EnergyEconomyEvent {
        cap_soc_pct_warn: 36,
        cap_charge_bar_lvl: 0,
        energy_flow_state: 0,
        cap_to_elec_active: 0,
        regen_bar_lvl: 0,
        regen_power_iel_raw: 0,
        elec_load_iel_raw: 312,
        dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
        regen_ctl_stat: 1,
        ..base_eco
    };
    e3.handle_input(KodoInput::EnergyEconomyUpdated(eco_d12), *wt);
    e3.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 724,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        *wt,
    );
    e3.vehicle_telemetry_mut().regen_wh_accum = 8.2;
    e3.handle_input(KodoInput::GoScreen(Screen::Vehicle), *wt);
    step_settled(&mut e3, 90, wt);
    h.shot("03-ieloop-direct12v", &e3)?;

    // 04. i-ELOOP — Cold Standby
    let mut e4 = make_v3_engine(wt);
    let eco_cold = EnergyEconomyEvent {
        cap_soc_pct_warn: 36,
        cap_charge_bar_lvl: 0,
        energy_flow_state: 0,
        cap_to_elec_active: 0,
        regen_bar_lvl: 0,
        regen_power_iel_raw: 0,
        elec_load_iel_raw: 280,
        dcdc_flags: 0,
        dcdc_out_u_rq: 163,
        regen_ctl_stat: 0,
        ..base_eco
    };
    e4.handle_input(KodoInput::BatteryVoltageUpdated(Some(14_120)), *wt);
    e4.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            coolant_temp_c: Some(4),
            engine_rpm: Some(1_250),
            odometer_km: Some(98_420),
            ..base_pt
        }),
        *wt,
    );
    e4.handle_input(KodoInput::EnergyEconomyUpdated(eco_cold), *wt);
    e4.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        *wt,
    );
    e4.handle_input(KodoInput::GoScreen(Screen::Vehicle), *wt);
    step_settled(&mut e4, 90, wt);
    h.shot("04-ieloop-cold-standby", &e4)?;

    // 09. i-ELOOP — Honest Charging 12V (steady amber even with +480 W alternator surge!)
    let mut e_chg = make_v3_engine(wt);
    let eco_chg = EnergyEconomyEvent {
        cap_soc_pct_warn: 42,
        cap_charge_bar_lvl: 1,
        energy_flow_state: 0,
        cap_to_elec_active: 0,
        regen_bar_lvl: 3,
        regen_power_iel_raw: 480,
        elec_load_iel_raw: 350,
        dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
        dcdc_soc_chrg_over_u_rq: 17,
        regen_ctl_stat: 2,
        ..base_eco
    };
    e_chg.handle_input(KodoInput::BatteryVoltageUpdated(Some(14_400)), *wt);
    e_chg.handle_input(KodoInput::EnergyEconomyUpdated(eco_chg), *wt);
    e_chg.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 724,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        *wt,
    );
    e_chg.vehicle_telemetry_mut().regen_wh_accum = 11.6;
    e_chg.handle_input(KodoInput::GoScreen(Screen::Vehicle), *wt);
    step_settled(&mut e_chg, 90, wt);
    h.shot("09-ieloop-charging12v", &e_chg)
}

fn run_economy_v3_scenes(h: &mut PreviewHarness, wt: &mut f64) -> Result<(), String> {
    let base_eco = v3_base_eco();

    // 05. Economy — Calm 2-Column + 15-Min History (steady cruise Current MPG)
    let mut e5 = make_v3_engine(wt);
    e5.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 966,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        *wt,
    );
    let eco_trip = EnergyEconomyEvent {
        odo_pulse_total: base_eco.odo_pulse_total + 99_779,
        fuel_pulse_total: base_eco.fuel_pulse_total + 6_748,
        ..base_eco
    };
    e5.handle_input(KodoInput::EnergyEconomyUpdated(eco_trip), *wt);
    e5.handle_input(KodoInput::GoScreen(Screen::Vehicle), *wt);
    e5.handle_input(KodoInput::CommanderRotate(2), *wt);
    // Feed 4 realistic cruise 0x0107 packets (~38.4 MPG current)
    let mut cur_odo = eco_trip.odo_pulse_total;
    let mut cur_fuel = eco_trip.fuel_pulse_total;
    for _ in 0..4 {
        cur_odo += 150;
        cur_fuel += 9;
        e5.handle_input(
            KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
                odo_pulse_total: cur_odo,
                fuel_pulse_total: cur_fuel,
                ..eco_trip
            }),
            *wt,
        );
        step_settled(&mut e5, 10, wt);
    }
    e5.vehicle_telemetry_mut().skyline.seed_mpg_samples(
        &[
            26.4, 29.8, 34.2, 38.6, 31.5, 28.0, 35.4, 44.2, 39.8, 33.2, 30.4, 37.6, 42.0, 36.2,
            38.4,
        ],
        &[
            false, false, true, true, false, false, true, true, false, false, false, true, true,
            false, true,
        ],
    );
    step_settled(&mut e5, 2, wt);
    assert_eq!(e5.frame().vehicle.tab, VehicleTab::Economy);
    h.shot("05-economy-skyline", &e5)?;

    // 06. Economy — Recent Drives (with live `This Drive` bar)
    let mut e6 = make_v3_engine(wt);
    e6.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 966,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        *wt,
    );
    e6.handle_input(
        KodoInput::RecentDrivesLoaded {
            entries: [
                RecentDriveEntry {
                    l_per_100km: 7.94,
                    dist_km: 14.8,
                    utc_day: 20_803,
                },
                RecentDriveEntry {
                    l_per_100km: 6.60,
                    dist_km: 29.4,
                    utc_day: 20_804,
                },
                RecentDriveEntry {
                    l_per_100km: 7.16,
                    dist_km: 18.5,
                    utc_day: 20_805,
                },
                RecentDriveEntry {
                    l_per_100km: 6.01,
                    dist_km: 41.2,
                    utc_day: 20_806,
                },
                RecentDriveEntry {
                    l_per_100km: 7.50,
                    dist_km: 12.2,
                    utc_day: 20_807,
                },
                RecentDriveEntry::default(),
            ],
            len: 5,
        },
        *wt,
    );
    let eco_trip6 = EnergyEconomyEvent {
        odo_pulse_total: base_eco.odo_pulse_total + 99_779,
        fuel_pulse_total: base_eco.fuel_pulse_total + 6_748,
        ..base_eco
    };
    e6.handle_input(KodoInput::EnergyEconomyUpdated(eco_trip6), *wt);
    e6.handle_input(KodoInput::GoScreen(Screen::Vehicle), *wt);
    step_settled(&mut e6, 15, wt);
    e6.handle_input(KodoInput::CommanderRotate(2), *wt);
    e6.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), *wt);
    e6.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), *wt);
    step_settled(&mut e6, 65, wt);
    h.shot("06-economy-recent-drives", &e6)
}

pub(super) fn v3_maint_schedules() -> KodoMaintenanceSchedules {
    KodoMaintenanceSchedules {
        oil_flexible: true,
        oil_user_disabled: false,
        oil: MaintenanceScheduleSlot {
            enabled: true,
            interval_km: 8_047,
            interval_months: 6,
            last_reset_odo_km: Some(96_000),
            last_reset_utc_day: Some(20_740),
        },
        tires: MaintenanceScheduleSlot {
            enabled: true,
            interval_km: 8_047,
            interval_months: 0,
            last_reset_odo_km: Some(98_420 - (8_047 - 5_472)), // 3,400 mi remaining
            last_reset_utc_day: None,
        },
        scheduled: MaintenanceScheduleSlot {
            enabled: false,
            interval_km: 12_070,
            interval_months: 12,
            last_reset_odo_km: None,
            last_reset_utc_day: None,
        },
    }
}

fn run_maintenance_v3_scenes(h: &mut PreviewHarness, wt: &mut f64) -> Result<(), String> {
    let scheds = v3_maint_schedules();

    // 07. Maintenance — Calm Full-Width List (Flexible 70%, Tires 3,400 mi, Scheduled Not Set, Warnings Clear)
    let mut e7 = make_v3_engine(wt);
    e7.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        *wt,
    );
    e7.handle_input(KodoInput::MaintenanceSchedulesLoaded(scheds), *wt);
    e7.handle_input(KodoInput::GoScreen(Screen::Vehicle), *wt);
    step_settled(&mut e7, 15, wt);
    e7.handle_input(KodoInput::CommanderRotate(1), *wt);
    e7.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), *wt);
    step_settled(&mut e7, 65, wt);
    assert_eq!(e7.frame().vehicle.tab, VehicleTab::Maintenance);
    h.shot("07-maintenance-chassis", &e7)?;

    // 08. Maintenance — Clean Chassis + Inline Fixed Oil Drill-Down Editor
    let mut e8 = make_v3_engine(wt);
    let mut scheds_fixed = scheds;
    scheds_fixed.oil_flexible = false;
    scheds_fixed.oil.enabled = true;
    scheds_fixed.oil.interval_km = 8_047; // 5,000 mi
    scheds_fixed.oil.interval_months = 6;
    scheds_fixed.oil.last_reset_odo_km = Some(98_420 - (8_047 - 5_472)); // 3,400 mi left
    scheds_fixed.oil.last_reset_utc_day = Some(20_808 - 60); // 4 mo left
    e8.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        *wt,
    );
    e8.handle_input(KodoInput::MaintenanceSchedulesLoaded(scheds_fixed), *wt);
    e8.handle_input(KodoInput::GoScreen(Screen::Vehicle), *wt);
    step_settled(&mut e8, 15, wt);
    e8.handle_input(KodoInput::CommanderRotate(1), *wt);
    e8.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), *wt);
    e8.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), *wt);
    e8.handle_input(KodoInput::CommanderRotate(2), *wt); // Focus Distance Interval row
    step_settled(&mut e8, 65, wt);
    assert!(e8.frame().vehicle.maint_editing);
    h.shot("08-maintenance-drilldown", &e8)
}

pub fn run_vehicle_v3_suite(h: &mut PreviewHarness) -> Result<(), String> {
    let mut wt = 20.0f64;
    run_ieloop_v3_scenes(h, &mut wt)?;
    run_economy_v3_scenes(h, &mut wt)?;
    run_maintenance_v3_scenes(h, &mut wt)
}
