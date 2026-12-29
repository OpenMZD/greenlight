// SPDX-License-Identifier: GPL-3.0-or-later
//! 15-scene real-GPU 3D vehicle AA, Mode B Horizon Ghost, unified Maintenance stage & editor,
//! i-ELOOP Concept B, and serene Economy empty-state visual proof suite (`--vehicle3d`).

use greenlight_kodo::state::{
    HOME_STOP_VEHICLE, HardKey, KodoEngine, KodoInput, PowertrainTelemetry, Screen, VehicleTab,
    VehicleZone,
};
use mzd_protocol::{
    BODY_VALID_LIGHTS_WIPERS, BodyLightingWipersEvent, DCDC_FLAG_CTL_START,
    DCDC_FLAG_DIR_CNNCT_RLY, DYNAMICS_VALID_BRAKE_PRESSURE, EEM_VALID_REGEN_EQUIP, EEM_VALID_UNITS,
    EXT_LAMP_FRONT_FOG, EXT_LAMP_HIGH_BEAM, EXT_LAMP_PARK, EnergyEconomyEvent, IgnitionState,
    VehicleDynamicsEvent, VehicleGear, VehicleWarningsEvent, WARN_LOW_FUEL, WARN_OIL_PRESSURE,
    WARN_SRC_0143, WARN_SRC_0157, WARN_TPMS,
};

use super::host::{PreviewHarness, step_settled};
use super::scenes_vehicle_v3::{make_v3_engine, v3_base_eco, v3_base_pt, v3_maint_schedules};

fn make_3d_engine(h: &PreviewHarness, wt: &mut f64, batt_soc_x10: Option<u16>) -> KodoEngine {
    let mut e = make_v3_engine(wt);
    e.set_has_depth_buffer(h.has_depth_buffer);
    e.vehicle_telemetry_mut().batt_soc_preview_pct_x10 = batt_soc_x10;
    e.vehicle_telemetry_mut()
        .stability
        .snap_batt_soc(batt_soc_x10.map(|v| f32::from(v) * 0.1));
    // Default low-beam + parking taillights active so exterior LEDs read cleanly on 3D views.
    e.handle_input(
        KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
            valid_mask: BODY_VALID_LIGHTS_WIPERS,
            headlight_mode: 2,
            exterior_lamp_mask: EXT_LAMP_PARK,
            ..BodyLightingWipersEvent::default()
        }),
        *wt,
    );
    e
}

fn finish_ieloop_3d_shot(
    h: &mut PreviewHarness,
    name: &str,
    e: &mut KodoEngine,
    speed_kph_x10: u16,
    regen_wh: f32,
    wt: &mut f64,
) -> Result<(), String> {
    let parked = speed_kph_x10 == 0;
    e.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10,
            gear: if parked {
                VehicleGear::Park
            } else {
                VehicleGear::Drive
            },
            parking_brake: parked,
        },
        *wt,
    );
    e.vehicle_telemetry_mut().regen_wh_accum = regen_wh;
    e.handle_input(KodoInput::GoScreen(Screen::Vehicle), *wt);
    step_settled(e, 90, wt);
    h.shot(name, e)
}

fn enter_parked_maint_row(h: &PreviewHarness, row_idx: usize, wt: &mut f64) -> KodoEngine {
    let mut e = make_3d_engine(h, wt, Some(780));
    e.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        *wt,
    );
    e.handle_input(
        KodoInput::MaintenanceSchedulesLoaded(v3_maint_schedules()),
        *wt,
    );
    e.handle_input(KodoInput::GoScreen(Screen::Vehicle), *wt);
    step_settled(&mut e, 25, wt);
    e.handle_input(KodoInput::CommanderRotate(1), *wt);
    assert_eq!(e.frame().vehicle.tab, VehicleTab::Maintenance);
    e.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), *wt);
    if row_idx > 0 {
        e.handle_input(KodoInput::CommanderRotate(row_idx as i8), *wt);
    }
    step_settled(&mut e, 85, wt);
    e
}

fn run_home_and_ieloop_3d_scenes(h: &mut PreviewHarness, wt: &mut f64) -> Result<(), String> {
    let base_eco = v3_base_eco();
    let base_pt = v3_base_pt();

    // 01. Home Mode B Horizon Ghost (Stop 3 with 44 px morphing glyph + Fresnel ghost silhouette)
    let mut e_home = make_3d_engine(h, wt, Some(780));
    e_home.handle_input(KodoInput::GoScreen(Screen::Home), *wt);
    step_settled(&mut e_home, 45, wt);
    while e_home.frame().home_idx < HOME_STOP_VEHICLE {
        e_home.handle_input(KodoInput::CommanderRotate(1), *wt);
    }
    step_settled(&mut e_home, 90, wt);
    h.shot("01-home-mode-b-ghost", &e_home)?;

    // 02. i-ELOOP Regen (3D side profile + Concept B cyan regen + 78% 12V + IEEE Resistor)
    let mut e2 = make_3d_engine(h, wt, Some(780));
    finish_ieloop_3d_shot(h, "02-ieloop-regen", &mut e2, 676, 24.8, wt)?;

    // 03. i-ELOOP Capacitor Supply (3D side profile + emerald supply + 76% 12V)
    let mut e3 = make_3d_engine(h, wt, Some(760));
    e3.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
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
        }),
        *wt,
    );
    finish_ieloop_3d_shot(h, "03-ieloop-supply", &mut e3, 563, 19.4, wt)?;

    // 04. i-ELOOP Charging 12V at 62% SOC (overhead amber bypass arch + 65% unlock ticks)
    let mut e4 = make_3d_engine(h, wt, Some(620));
    e4.handle_input(KodoInput::BatteryVoltageUpdated(Some(14_400)), *wt);
    e4.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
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
        }),
        *wt,
    );
    finish_ieloop_3d_shot(h, "04-ieloop-charging-12v-62pct", &mut e4, 724, 11.6, wt)?;

    // 05. i-ELOOP Cold Standby (coolant 4 C -> snowflake in CAP + DC-DC Standby + frost cell)
    let mut e5 = make_3d_engine(h, wt, Some(680));
    e5.handle_input(KodoInput::BatteryVoltageUpdated(Some(14_120)), *wt);
    e5.handle_input(
        KodoInput::PowertrainUpdated(PowertrainTelemetry {
            coolant_temp_c: Some(4),
            engine_rpm: Some(1_250),
            odometer_km: Some(98_420),
            ..base_pt
        }),
        *wt,
    );
    e5.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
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
        }),
        *wt,
    );
    finish_ieloop_3d_shot(h, "05-ieloop-cold-standby", &mut e5, 0, 0.0, wt)?;

    // 06. i-ELOOP No-SOC Graceful Fallback (12V cell stays in place showing "--", zero liquid fill)
    let mut e6 = make_3d_engine(h, wt, None);
    e6.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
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
        }),
        *wt,
    );
    finish_ieloop_3d_shot(h, "06-ieloop-no-soc-fallback", &mut e6, 563, 19.4, wt)
}

fn run_maint_and_lamp_3d_scenes(h: &mut PreviewHarness, wt: &mut f64) -> Result<(), String> {
    let base_eco = v3_base_eco();

    // 07. Maintenance: Oil Change (3D Oil 3/4 + hood glow + 3D-tracked inline-4 bars + 4 rows)
    let e7 = enter_parked_maint_row(h, 0, wt);
    h.shot("07-maint-oil", &e7)?;

    // 08. Maintenance: Tire Rotation (3D Tires 3/4 + cyan rim glow + ground-plane floor rails)
    let e8 = enter_parked_maint_row(h, 1, wt);
    h.shot("08-maint-tires", &e8)?;

    // 09. Maintenance: Scheduled (3D Top-down + ice-cyan GLSL diagnostic scan wave across cabin)
    let mut e9 = enter_parked_maint_row(h, 2, wt);
    step_settled(&mut e9, 15, wt);
    h.shot("09-maint-scheduled-scan", &e9)?;

    // 10. Maintenance: Warnings (3D Rear 3/4 + crimson Fresnel pulse + taillights + 3 Active rows)
    let mut e10 = enter_parked_maint_row(h, 3, wt);
    e10.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157 | WARN_SRC_0143,
            warning_bits_lo: WARN_OIL_PRESSURE | WARN_TPMS | WARN_LOW_FUEL,
            ..VehicleWarningsEvent::default()
        }),
        *wt,
    );
    // Dismiss the CriticalWarning modal cleanly so Maintenance Row 3 shows "3 Active" behind 3D car.
    if e10.frame().confirm.active.is_some() {
        e10.handle_input(KodoInput::KeyPress(HardKey::Back), *wt);
    }
    step_settled(&mut e10, 60, wt);
    h.shot("10-maint-warnings", &e10)?;

    // 11. Maintenance Reset Emerald Pulse (emerald nose-to-tail light scan across mid-chassis)
    let mut e11 = enter_parked_maint_row(h, 0, wt);
    e11.handle_input(KodoInput::MaintenanceResetConfirmed, *wt);
    step_settled(&mut e11, 25, wt);
    assert!(
        e11.frame().vehicle_3d.scan_z > -1.0 && e11.frame().vehicle_3d.scan_z < 1.0,
        "11-maint-reset-emerald expected emerald scan wave near mid-chassis, got scan_z={}",
        e11.frame().vehicle_3d.scan_z
    );
    h.shot("11-maint-reset-emerald", &e11)?;

    // 12. Live Exterior Lamps: High Beam + Front Fogs + Taillights + 10 Hz Brake / CHMSL Active
    let mut e12 = make_3d_engine(h, wt, Some(780));
    e12.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            cap_soc_pct_warn: 80,
            cap_charge_bar_lvl: 5,
            energy_flow_state: 1,
            regen_bar_lvl: 4,
            regen_power_iel_raw: 1_450,
            elec_load_iel_raw: 420,
            dcdc_flags: DCDC_FLAG_CTL_START,
            regen_ctl_stat: 2,
            ..base_eco
        }),
        *wt,
    );
    e12.handle_input(
        KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
            valid_mask: BODY_VALID_LIGHTS_WIPERS,
            headlight_mode: 2,
            exterior_lamp_mask: EXT_LAMP_PARK | EXT_LAMP_HIGH_BEAM | EXT_LAMP_FRONT_FOG,
            ..BodyLightingWipersEvent::default()
        }),
        *wt,
    );
    e12.handle_input(
        KodoInput::VehicleDynamicsUpdated(VehicleDynamicsEvent {
            valid_mask: DYNAMICS_VALID_BRAKE_PRESSURE,
            brake_pressure_raw: 200,
            brake_pressure_qf: 3,
            brake_pressure_kpa: 1_554,
            ..VehicleDynamicsEvent::default()
        }),
        *wt,
    );
    finish_ieloop_3d_shot(h, "12-lamps-highbeam-fog-brake", &mut e12, 482, 16.4, wt)?;

    // 13. Economy: Serene Engine-Off / No-Data Empty State (zero dash soup, zero loading ellipsis)
    let mut e13 = KodoEngine::new_live();
    e13.set_has_depth_buffer(h.has_depth_buffer);
    e13.handle_input(KodoInput::WakeSleep { awake: true }, *wt);
    e13.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Acc), *wt);
    e13.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        *wt,
    );
    e13.handle_input(
        KodoInput::EnergyEconomyUpdated(EnergyEconomyEvent {
            valid_mask: EEM_VALID_REGEN_EQUIP | EEM_VALID_UNITS,
            regen_type: 2,
            dist_unit_cfg: 2,
            fuel_unit_cfg: 2,
            ..EnergyEconomyEvent::default()
        }),
        *wt,
    );
    e13.handle_input(KodoInput::GoScreen(Screen::Vehicle), *wt);
    step_settled(&mut e13, 25, wt);
    e13.handle_input(KodoInput::CommanderRotate(2), *wt);
    assert_eq!(e13.frame().vehicle.tab, VehicleTab::Economy);
    step_settled(&mut e13, 60, wt);
    h.shot("13-economy-engine-off", &e13)?;

    // 14. Maintenance: Tabs Focused (strictly ONE focus highlight on top bar; zero row highlights)
    let mut e14 = make_3d_engine(h, wt, Some(780));
    e14.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear: VehicleGear::Park,
            parking_brake: true,
        },
        *wt,
    );
    e14.handle_input(
        KodoInput::MaintenanceSchedulesLoaded(v3_maint_schedules()),
        *wt,
    );
    e14.handle_input(KodoInput::GoScreen(Screen::Vehicle), *wt);
    step_settled(&mut e14, 25, wt);
    e14.handle_input(KodoInput::CommanderRotate(1), *wt);
    assert_eq!(e14.frame().vehicle.tab, VehicleTab::Maintenance);
    assert_eq!(e14.frame().vehicle.zone, VehicleZone::Tabs);
    step_settled(&mut e14, 85, wt);
    h.shot("14-maint-tabs-focused", &e14)?;

    // 15. Maintenance: Unified Inline Editor (zero-box Settings toggle + active living silk slider)
    let mut e15 = enter_parked_maint_row(h, 0, wt);
    let mut fixed_scheds = v3_maint_schedules();
    fixed_scheds.oil_flexible = false;
    e15.handle_input(KodoInput::MaintenanceSchedulesLoaded(fixed_scheds), *wt);
    // Open Oil Change editor, move focus to Distance slider row (row 2 in Fixed mode), enter adjust.
    e15.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), *wt);
    step_settled(&mut e15, 2, wt);
    assert!(e15.frame().vehicle.maint_editing);
    e15.handle_input(KodoInput::CommanderRotate(2), *wt);
    e15.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), *wt);
    step_settled(&mut e15, 45, wt);
    assert!(e15.frame().vehicle.maint_adjusting);
    h.shot("15-maint-editor-unified", &e15)
}

pub fn run_vehicle3d_suite(h: &mut PreviewHarness) -> Result<(), String> {
    let mut wt = 20.0f64;
    run_home_and_ieloop_3d_scenes(h, &mut wt)?;
    run_maint_and_lamp_3d_scenes(h, &mut wt)
}
