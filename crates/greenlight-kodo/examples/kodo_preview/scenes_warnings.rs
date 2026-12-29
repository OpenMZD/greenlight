//! Kodo Obsidian Warnings UI preview suite (`--warnings`: 6 real-GPU verification renders).

use greenlight_kodo::state::{
    ConfirmKind, HardKey, KodoEngine, KodoInput, KodoMaintenanceSchedules, MaintenanceScheduleSlot,
    NavRoute, Screen, StackStr, WarningId,
};
use mzd_protocol::{
    BODY_VALID_LIGHTS_WIPERS, BodyLightingWipersEvent, EEM_VALID_CLUSTER_AVG, EEM_VALID_FUEL_EQUIP,
    EEM_VALID_IELOOP_BARS, EEM_VALID_IELOOP_FLOW, EEM_VALID_IELOOP_TOTALS, EEM_VALID_IELOOP_WARN,
    EEM_VALID_PULSES, EEM_VALID_REGEN_EQUIP, EEM_VALID_UNITS, EnergyEconomyEvent, IgnitionState,
    MAINT_VALID_MAINT_WRENCH, MAINT_VALID_OIL_DTR_ACTIVE, MAINT_VALID_OIL_DTR_PCT,
    MAINT_VALID_OIL_LEVEL_MONITOR, MAINT_VALID_OLS_VARIANT, MaintenanceEvent, PowertrainTelemetry,
    VehicleGear, VehicleWarningsEvent, WARN_OIL_PRESSURE, WARN_SRC_0143, WARN_SRC_0157, WARN_TPMS,
};

use super::host::{PreviewHarness, make_dark_carplay_maps_rgba, step_settled};

fn make_base_vehicle(wt: &mut f64) -> KodoEngine {
    let mut e = KodoEngine::new_live();
    e.handle_input(
        KodoInput::ClockSync {
            hour_24: 10,
            minute: 42,
            date_label: StackStr::from_str_trunc("WED · DEC 23"),
            clock_valid: true,
            outside_temp_f: Some(68),
        },
        *wt,
    );
    e.handle_input(KodoInput::CarPlayConnected(true), *wt);
    e.handle_input(KodoInput::CarPlayVideoReady(true), *wt);
    e.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Run), *wt);
    e.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        *wt,
    );
    e.handle_input(KodoInput::UtcDayUpdated(Some(20_800)), *wt);
    e.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            odometer_km: Some(98_420),
            fuel_level_raw: Some(124),
            ..PowertrainTelemetry::default()
        }),
        *wt,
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
            cluster_avg_fuel_raw: 715,
            dist_unit_cfg: 2,
            regen_type: 2,
            fuel_type: 10,
            ..EnergyEconomyEvent::default()
        }),
        *wt,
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
            ols_variant: 0,
            ..MaintenanceEvent::default()
        }),
        *wt,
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
                enabled: true,
                interval_km: 24_140,
                interval_months: 12,
                last_reset_odo_km: Some(98_420 - (24_140 - 15_932)),
                last_reset_utc_day: Some(20_620),
            },
        }),
        *wt,
    );
    e.handle_input(KodoInput::GoScreen(Screen::Vehicle), *wt);
    step_settled(&mut e, 10, wt);
    e.handle_input(KodoInput::CommanderRotate(2), *wt); // Tabs -> Maintenance
    step_settled(&mut e, 30, wt);
    e
}

fn inject_3_warnings(e: &mut KodoEngine, wt: f64) {
    e.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
            warning_bits_lo: WARN_OIL_PRESSURE | WARN_TPMS,
            ..Default::default()
        }),
        wt,
    );
    e.handle_input(
        KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
            valid_mask: BODY_VALID_LIGHTS_WIPERS,
            washer_fluid_level: 1,
            ..Default::default()
        }),
        wt + 0.01,
    );
}

pub fn run_warnings_suite(h: &mut PreviewHarness) -> Result<(), String> {
    let mut wt = 10.0f64;

    // 1. Maintenance 4-row Concept C with 3 active warnings & row 3 focused
    let mut e1 = make_base_vehicle(&mut wt);
    inject_3_warnings(&mut e1, wt);
    e1.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt); // dismiss Critical modal via OK
    assert_eq!(e1.frame().confirm.active, None);
    e1.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt); // Tabs -> Actions
    e1.handle_input(KodoInput::CommanderRotate(3), wt); // Row 3 = Warnings
    step_settled(&mut e1, 60, &mut wt);
    h.shot("01_maint_3_active", &e1)?;

    // 2. Maintenance 4-row Concept C clear (0 warnings, row 3 calm slate)
    let mut e2 = make_base_vehicle(&mut wt);
    e2.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    e2.handle_input(KodoInput::CommanderRotate(3), wt);
    step_settled(&mut e2, 60, &mut wt);
    h.shot("02_maint_clear", &e2)?;

    // 3. Full-width Warnings List (3 active warnings)
    let mut e3 = e1.clone();
    e3.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    assert_eq!(e3.nav_route(), NavRoute::VehicleWarningsList);
    step_settled(&mut e3, 45, &mut wt);
    h.shot("03_list_3_active", &e3)?;

    // 4. Warnings List serene emerald empty state
    let mut e4 = e2.clone();
    e4.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    assert_eq!(e4.nav_route(), NavRoute::VehicleWarningsList);
    step_settled(&mut e4, 45, &mut wt);
    h.shot("04_list_empty", &e4)?;

    // 5. Warning Detail (`1 / 3`, Oil Pressure)
    let mut e5 = e3.clone();
    e5.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), wt);
    assert_eq!(
        e5.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::OilPressure)
    );
    step_settled(&mut e5, 45, &mut wt);
    h.shot("05_detail_oil_pressure", &e5)?;

    // 6. Native Pass-3 Kawase-blurred Critical Modal over live CarPlay Maps
    let dark_cp_rgba = make_dark_carplay_maps_rgba();
    h.renderer.upload_carplay_rgba(&dark_cp_rgba);
    let mut e6 = make_base_vehicle(&mut wt);
    e6.handle_input(KodoInput::GoScreen(Screen::CarPlay), wt);
    for _ in 0..35 {
        wt += 1.0 / 60.0;
        e6.step(1.0 / 60.0, wt);
        h.render(&e6);
    }
    inject_3_warnings(&mut e6, wt);
    assert_eq!(
        e6.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    for _ in 0..45 {
        wt += 1.0 / 60.0;
        e6.step(1.0 / 60.0, wt);
        h.render(&e6);
    }
    h.shot("06_critical_modal", &e6)
}
