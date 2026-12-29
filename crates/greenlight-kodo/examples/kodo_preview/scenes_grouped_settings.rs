//! Maintenance single-back (`--wave32`) and OEM grouped Vehicle settings (`--wave32b`) suites.

use greenlight_kodo::state::{
    HardKey, KodoEngine, KodoInput, KodoMaintenanceSchedules, MaintenanceScheduleSlot,
    MaintenanceServiceId, NavRoute, PairedDeviceUi, PowertrainTelemetry, Screen, SettingCategoryId,
    StackStr, VEHICLE_BCM_UI_ORDER, VehicleSettingsGroup,
};
use mzd_protocol::{
    EEM_VALID_CLUSTER_AVG, EEM_VALID_FUEL_EQUIP, EEM_VALID_IELOOP_BARS, EEM_VALID_IELOOP_FLOW,
    EEM_VALID_IELOOP_TOTALS, EEM_VALID_IELOOP_WARN, EEM_VALID_PULSES, EEM_VALID_REGEN_EQUIP,
    EEM_VALID_UNITS, EnergyEconomyEvent, IgnitionState, MAINT_VALID_MAINT_WRENCH,
    MAINT_VALID_OIL_DTR_ACTIVE, MAINT_VALID_OIL_DTR_PCT, MAINT_VALID_OIL_LEVEL_MONITOR,
    MAINT_VALID_OLS_VARIANT, MaintenanceEvent, VehicleGear,
};

use super::host::{PreviewHarness, step_settled};
use super::scenes_vehicle_and_settings::build_vehicle_state_for_keys;

pub fn run_maint_single_back_suite(h: &mut PreviewHarness) -> Result<(), String> {
    let mut wt = 1.0f64;
    let mut e = KodoEngine::new_live();
    e.handle_input(KodoInput::WakeSleep { awake: true }, wt);
    e.handle_input(KodoInput::CarPlayConnected(true), wt);
    e.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("Alexander's iPhone")),
        wt,
    );
    e.handle_input(
        KodoInput::ClockSync {
            hour_24: 10,
            minute: 42,
            date_label: StackStr::from_str_trunc("MON · DEC 21"),
            clock_valid: true,
            outside_temp_f: Some(68),
        },
        wt,
    );
    e.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), wt);
    e.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        wt,
    );
    e.handle_input(KodoInput::UtcDayUpdated(Some(20_808)), wt);
    e.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            coolant_temp_c: Some(88),
            engine_rpm: Some(720),
            odometer_km: Some(98_420),
            fuel_level_raw: Some(124),
            ..PowertrainTelemetry::default()
        }),
        wt,
    );
    e.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_CLUSTER_AVG
                | EEM_VALID_PULSES
                | EEM_VALID_UNITS
                | EEM_VALID_REGEN_EQUIP
                | EEM_VALID_FUEL_EQUIP
                | EEM_VALID_IELOOP_FLOW
                | EEM_VALID_IELOOP_TOTALS
                | EEM_VALID_IELOOP_WARN
                | EEM_VALID_IELOOP_BARS,
            cluster_avg_fuel_raw: 749,
            dist_unit_cfg: 2,
            regen_type: 2,
            fuel_type: 10,
            ..EnergyEconomyEvent::default()
        }),
        wt,
    );
    e.handle_input(
        KodoInput::MaintenanceUpdated(MaintenanceEvent {
            valid_mask: MAINT_VALID_OIL_DTR_PCT
                | MAINT_VALID_OIL_DTR_ACTIVE
                | MAINT_VALID_OIL_LEVEL_MONITOR
                | MAINT_VALID_MAINT_WRENCH
                | MAINT_VALID_OLS_VARIANT,
            oil_deterioration_pct: 70,
            oil_deterioration_active: 1,
            oil_level_monitor: 4,
            maint_wrench_active: 0,
            ols_variant: 2,
            ..MaintenanceEvent::default()
        }),
        wt,
    );
    e.handle_input(
        KodoInput::MaintenanceSchedulesLoaded(KodoMaintenanceSchedules {
            oil_flexible: false,
            oil_user_disabled: false,
            oil: MaintenanceScheduleSlot {
                enabled: true,
                interval_km: 12_070,
                interval_months: 6,
                last_reset_odo_km: Some(98_420 - 3_620),
                last_reset_utc_day: Some(20_740),
            },
            tires: MaintenanceScheduleSlot {
                enabled: true,
                interval_km: 12_070,
                interval_months: 0,
                last_reset_odo_km: Some(98_420 - (12_070 - 5_504)),
                last_reset_utc_day: Some(20_650),
            },
            scheduled: MaintenanceScheduleSlot {
                enabled: false,
                interval_km: 24_140,
                interval_months: 12,
                last_reset_odo_km: Some(90_000),
                last_reset_utc_day: Some(20_600),
            },
        }),
        wt,
    );
    e.handle_input(KodoInput::GoScreen(Screen::Vehicle), wt);
    step_settled(&mut e, 15, &mut wt);
    e.handle_input(KodoInput::CommanderRotate(2), wt);
    e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    e.handle_input(KodoInput::CommanderRotate(2), wt);
    step_settled(&mut e, 65, &mut wt);
    assert!(e.frame().vehicle.maint_editing);
    assert_eq!(
        e.nav_route(),
        NavRoute::VehicleMaintDetail(MaintenanceServiceId::Oil)
    );
    h.shot("01-maint-detail-single-back", &e)
}

pub fn run_grouped_settings_suite(h: &mut PreviewHarness) -> Result<(), String> {
    let mut wt = 10.0f64;
    let st_grouped = build_vehicle_state_for_keys(&VEHICLE_BCM_UI_ORDER);

    let make_grouped_engine = |wt_ref: &mut f64| -> KodoEngine {
        let mut e = KodoEngine::new_live();
        e.handle_input(KodoInput::WakeSleep { awake: true }, *wt_ref);
        e.handle_input(
            KodoInput::ClockSync {
                hour_24: 10,
                minute: 42,
                date_label: StackStr::from_str_trunc("MON · DEC 21"),
                clock_valid: true,
                outside_temp_f: Some(68),
            },
            *wt_ref,
        );
        e.handle_input(
            KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("Alexander's iPhone")),
            *wt_ref,
        );
        e.set_paired_devices(&[PairedDeviceUi::new("Alexander's iPhone", true, false)]);
        e.handle_input(KodoInput::CarPlayConnected(true), *wt_ref);
        e.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), *wt_ref);
        e.handle_input(
            KodoInput::VehicleMotionUpdated {
                speed_kph_x10: 0,
                gear: VehicleGear::Park,
                parking_brake: true,
            },
            *wt_ref,
        );
        e.handle_input(KodoInput::VehicleCapabilitiesUpdated(st_grouped), *wt_ref);
        e.handle_input(KodoInput::GoScreen(Screen::Settings), *wt_ref);
        step_settled(&mut e, 25, wt_ref);
        e
    };

    // 01. Settings -> Vehicle root (all 5 OEM groups)
    let mut e1 = make_grouped_engine(&mut wt);
    e1.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Vehicle),
        wt,
    );
    e1.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    e1.handle_input(KodoInput::CommanderRotate(2), wt);
    step_settled(&mut e1, 55, &mut wt);
    assert_eq!(
        e1.nav_route(),
        NavRoute::Settings(SettingCategoryId::Vehicle)
    );
    assert_eq!(e1.active_settings_rows().len(), 5);
    h.shot("01-settings-vehicle-groups", &e1)?;

    // 02. Settings -> Vehicle -> Door Locks sub-page
    let mut e2 = make_grouped_engine(&mut wt);
    e2.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Vehicle),
        wt,
    );
    e2.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    e2.handle_input(
        KodoInput::CommanderRotate(VehicleSettingsGroup::DoorLocks.index() as i8),
        wt,
    );
    e2.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    e2.handle_input(KodoInput::CommanderRotate(1), wt);
    step_settled(&mut e2, 55, &mut wt);
    assert_eq!(
        e2.nav_route(),
        NavRoute::SettingsGroup(VehicleSettingsGroup::DoorLocks.as_u8())
    );
    assert_eq!(e2.active_settings_rows().len(), 5);
    h.shot("02-settings-group-locks", &e2)?;

    // 03. Settings -> Vehicle -> Lighting sub-page
    let mut e3 = make_grouped_engine(&mut wt);
    e3.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Vehicle),
        wt,
    );
    e3.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    e3.handle_input(
        KodoInput::CommanderRotate(VehicleSettingsGroup::Lighting.index() as i8),
        wt,
    );
    e3.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    e3.handle_input(KodoInput::CommanderRotate(2), wt);
    step_settled(&mut e3, 55, &mut wt);
    assert_eq!(
        e3.nav_route(),
        NavRoute::SettingsGroup(VehicleSettingsGroup::Lighting.as_u8())
    );
    assert_eq!(e3.active_settings_rows().len(), 10);
    h.shot("03-settings-group-lighting", &e3)?;

    // 04. Settings -> System tab (3 regional units at top)
    let mut e4 = make_grouped_engine(&mut wt);
    e4.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        wt,
    );
    e4.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    step_settled(&mut e4, 55, &mut wt);
    assert_eq!(
        e4.nav_route(),
        NavRoute::Settings(SettingCategoryId::System)
    );
    h.shot("04-settings-system-units", &e4)
}
