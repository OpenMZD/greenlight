//! Vehicle parity preview suite (`--wave29` / default 102..108) and shared BCM capability helper.

use greenlight_kodo::state::{
    AUDIO_EQ_UI_ORDER, AudioEqDescriptor, CapabilitySupport, HOME_STOP_VEHICLE, HalHello, HardKey,
    KodoEngine, KodoInput, KodoVehicleState, PairedDeviceUi, Screen, SettingCategoryId, StackStr,
    VehicleSettingDescriptor, VehicleSettingKey, VehicleSettingValue, VehicleTab, audio_eq_bounds,
    vehicle_setting_default_i32,
};
use mzd_protocol::{
    EEM_VALID_CLUSTER_AVG, EEM_VALID_FUEL_EQUIP, EEM_VALID_IELOOP_BARS, EEM_VALID_IELOOP_FLOW,
    EEM_VALID_IELOOP_TOTALS, EEM_VALID_IELOOP_WARN, EEM_VALID_ISTOP_READINESS,
    EEM_VALID_ISTOP_STATE, EEM_VALID_PULSES, EEM_VALID_REGEN_EQUIP, EEM_VALID_UNITS,
    EnergyEconomyEvent, GuestStorageBacking, GuestStorageInfo, ISTOP_FLAG_DENY_AC,
    ISTOP_FLAG_PT_READY, IgnitionState, MAINT_VALID_MAINT_WRENCH, MAINT_VALID_OIL_DTR_ACTIVE,
    MAINT_VALID_OIL_DTR_PCT, MAINT_VALID_OIL_DTR_WARN, MAINT_VALID_OIL_LEVEL_MONITOR,
    MAINT_VALID_OIL_LEVEL_SENS_WARN, MaintenanceEvent, VehicleGear, VehicleRegion,
};

use super::host::{PreviewHarness, step_settled};

fn sample_bcm_value(k: VehicleSettingKey) -> VehicleSettingValue {
    match k {
        VehicleSettingKey::HudActive
        | VehicleSettingKey::HudAutoBrightness
        | VehicleSettingKey::BsmEnabled
        | VehicleSettingKey::WalkAwayLock
        | VehicleSettingKey::HighBeamControl
        | VehicleSettingKey::AfsEnabled
        | VehicleSettingKey::DrlEnabled
        | VehicleSettingKey::LeavingHomeLight
        | VehicleSettingKey::ThreeBlinkTurnSignal
        | VehicleSettingKey::RainSensingWipers
        | VehicleSettingKey::DistanceUnitMiles
        | VehicleSettingKey::TempUnitFahrenheit
        | VehicleSettingKey::FuelTripASync => VehicleSettingValue::Bool(true),
        VehicleSettingKey::HudHeight => VehicleSettingValue::Int(4),
        VehicleSettingKey::HudBrightness => VehicleSettingValue::Int(6),
        VehicleSettingKey::HudCalibration | VehicleSettingKey::HudTilt => {
            VehicleSettingValue::Int(0)
        }
        VehicleSettingKey::DoorLockMode
        | VehicleSettingKey::KeylessBeepVolume
        | VehicleSettingKey::BsmVolume
        | VehicleSettingKey::LdwsVolume => VehicleSettingValue::Int(2),
        VehicleSettingKey::AutoRelockTimeSec => VehicleSettingValue::Int(60),
        VehicleSettingKey::KeylessUnlockMode
        | VehicleSettingKey::LdwsAlertSound
        | VehicleSettingKey::HeadlightOnWarningVol
        | VehicleSettingKey::TurnSignalVolume => VehicleSettingValue::Int(1),
        VehicleSettingKey::AutoHeadlightSensitivity => VehicleSettingValue::Int(3),
        VehicleSettingKey::HeadlightOffTimerSec | VehicleSettingKey::ComingHomeLightSec => {
            VehicleSettingValue::Int(30)
        }
        VehicleSettingKey::InteriorLightTimeoutSec => VehicleSettingValue::Int(15),
        VehicleSettingKey::InteriorLightDoorOpenMin => VehicleSettingValue::Int(10),
        _ if k.is_bool() => VehicleSettingValue::Bool(vehicle_setting_default_i32(k) != 0),
        _ => VehicleSettingValue::Int(vehicle_setting_default_i32(k)),
    }
}

pub fn build_vehicle_state_for_keys(keys: &[VehicleSettingKey]) -> KodoVehicleState {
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
        verified_eq_mask: 0x7f,
        verified_bcm_mask: keys.iter().fold(0u32, |acc, &k| acc | k.mask_bit()),
        audio_eq: AUDIO_EQ_UI_ORDER
            .iter()
            .map(|&p| {
                let (min, max) = audio_eq_bounds(p);
                AudioEqDescriptor {
                    param: p,
                    support: CapabilitySupport::Verified,
                    min,
                    max,
                    default: 0,
                    live_tx: true,
                }
            })
            .collect(),
        vehicle_settings: keys
            .iter()
            .map(|&k| VehicleSettingDescriptor {
                key_id: k,
                key: k.as_str().to_string(),
                support: CapabilitySupport::Verified,
                value_kind: u8::from(!k.is_bool()),
                live_tx: true,
            })
            .collect(),
        guest_storage: GuestStorageInfo {
            path: "/var/lib/mzd/guest/greenlight".into(),
            backing: GuestStorageBacking::Memory,
            quota_bytes: 0,
        },
    };
    KodoVehicleState::from_hal_hello(&hello, 75, |_| 0, sample_bcm_value)
}

fn parity_base_eco() -> EnergyEconomyEvent {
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
            | EEM_VALID_ISTOP_STATE
            | EEM_VALID_ISTOP_READINESS,
        odo_pulse_total: 100_000,
        fuel_pulse_total: 10_000,
        cluster_avg_fuel_raw: 749, // 7.49 L/100km = 31.4 MPG
        dist_unit_cfg: 2,          // miles / MPG
        fuel_unit_cfg: 1,
        regen_type: 2, // i-ELOOP equipped
        fuel_type: 10, // i-stop equipped
        cap_soc_level: 5,
        energy_flow_state: 2,
        cap_to_elec_active: 1,
        regen_bar_lvl: 0,
        cap_charge_bar_lvl: 5,
        regen_power_iel_raw: 0,
        elec_load_iel_raw: 380,
        cap_soc_pct_warn: 83,
        istop_flags: ISTOP_FLAG_PT_READY | ISTOP_FLAG_DENY_AC,
        siss_status: 1,
        ..EnergyEconomyEvent::default()
    }
}

fn parity_base_maint() -> MaintenanceEvent {
    MaintenanceEvent {
        valid_mask: MAINT_VALID_OIL_DTR_PCT
            | MAINT_VALID_OIL_DTR_ACTIVE
            | MAINT_VALID_OIL_DTR_WARN
            | MAINT_VALID_OIL_LEVEL_MONITOR
            | MAINT_VALID_OIL_LEVEL_SENS_WARN
            | MAINT_VALID_MAINT_WRENCH,
        oil_deterioration_pct: 74,
        oil_deterioration_active: 1,
        oil_deterioration_warn: 0,
        oil_level_monitor: 4,
        oil_level_sens_warn: 0,
        maint_wrench_active: 0,
        ..MaintenanceEvent::default()
    }
}

fn make_parity_engine(wt_ref: &mut f64) -> KodoEngine {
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
    e.handle_input(KodoInput::EnergyEconomyUpdated(parity_base_eco()), *wt_ref);
    e.handle_input(KodoInput::MaintenanceUpdated(parity_base_maint()), *wt_ref);
    e
}

fn run_vehicle_parity_settings_and_maint(
    h: &mut PreviewHarness,
    prefix_mode: bool,
    wt: &mut f64,
) -> Result<(), String> {
    let w29_name = |short: &'static str, full: &'static str| if prefix_mode { full } else { short };

    // 05. Screen::Vehicle -> Maintenance tab
    let mut v_maint = make_parity_engine(wt);
    v_maint.handle_input(KodoInput::GoScreen(Screen::Vehicle), *wt);
    step_settled(&mut v_maint, 25, wt);
    v_maint.handle_input(KodoInput::CommanderRotate(2), *wt);
    step_settled(&mut v_maint, 35, wt);
    v_maint.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), *wt);
    step_settled(&mut v_maint, 50, wt);
    assert_eq!(v_maint.frame().vehicle.tab, VehicleTab::Maintenance);
    h.shot(
        w29_name("05-vehicle-maintenance", "106-w29-vehicle-maintenance"),
        &v_maint,
    )?;

    // 06. Screen::Settings -> Vehicle tab (25 Mazda3 s GT settings parity)
    let mazda3_keys: [VehicleSettingKey; 25] = [
        VehicleSettingKey::HudActive,
        VehicleSettingKey::HudHeight,
        VehicleSettingKey::HudBrightness,
        VehicleSettingKey::HudAutoBrightness,
        VehicleSettingKey::HudCalibration,
        VehicleSettingKey::HudTilt,
        VehicleSettingKey::DoorLockMode,
        VehicleSettingKey::WalkAwayLock,
        VehicleSettingKey::AutoRelockTimeSec,
        VehicleSettingKey::KeylessUnlockMode,
        VehicleSettingKey::KeylessBeepVolume,
        VehicleSettingKey::AutoHeadlightSensitivity,
        VehicleSettingKey::HeadlightOffTimerSec,
        VehicleSettingKey::HeadlightOnWarningVol,
        VehicleSettingKey::HighBeamControl,
        VehicleSettingKey::DrlEnabled,
        VehicleSettingKey::InteriorLightTimeoutSec,
        VehicleSettingKey::InteriorLightDoorOpenMin,
        VehicleSettingKey::RainSensingWipers,
        VehicleSettingKey::ThreeBlinkTurnSignal,
        VehicleSettingKey::TurnSignalVolume,
        VehicleSettingKey::BsmEnabled,
        VehicleSettingKey::BsmVolume,
        VehicleSettingKey::FuelTripASync,
        VehicleSettingKey::DistanceUnitMiles,
    ];
    let st_w29 = build_vehicle_state_for_keys(&mazda3_keys);
    let mut s_veh = make_parity_engine(wt);
    s_veh.handle_input(KodoInput::VehicleCapabilitiesUpdated(st_w29), *wt);
    s_veh.handle_input(KodoInput::GoScreen(Screen::Settings), *wt);
    step_settled(&mut s_veh, 30, wt);
    s_veh.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Vehicle),
        *wt,
    );
    s_veh.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), *wt);
    for _ in 0..7 {
        s_veh.handle_input(KodoInput::CommanderRotate(1), *wt);
    }
    step_settled(&mut s_veh, 55, wt);
    h.shot(
        w29_name(
            "06-settings-vehicle-parity",
            "107-w29-settings-vehicle-parity",
        ),
        &s_veh,
    )?;

    // 07. Screen::Vehicle -> Maintenance tab (Ignition OFF / ACC-only inhibited state)
    let mut v_maint_off = make_parity_engine(wt);
    v_maint_off.handle_input(KodoInput::IgnitionStateChanged(IgnitionState::Off), *wt);
    v_maint_off.handle_input(KodoInput::GoScreen(Screen::Vehicle), *wt);
    step_settled(&mut v_maint_off, 25, wt);
    v_maint_off.handle_input(KodoInput::CommanderRotate(2), *wt);
    step_settled(&mut v_maint_off, 55, wt);
    assert_eq!(v_maint_off.frame().vehicle.tab, VehicleTab::Maintenance);
    h.shot(
        w29_name(
            "07-vehicle-maintenance-inhibited",
            "108-w29-vehicle-maintenance-inhibited",
        ),
        &v_maint_off,
    )
}

pub fn run_vehicle_parity_suite(h: &mut PreviewHarness, prefix_mode: bool) -> Result<(), String> {
    let w29_name = |short: &'static str, full: &'static str| if prefix_mode { full } else { short };
    let base_eco = parity_base_eco();
    let mut wt = 10.0f64;

    // 01. Home Stop 3 ("Vehicle")
    let mut h_veh = make_parity_engine(&mut wt);
    h_veh.handle_input(KodoInput::GoScreen(Screen::Home), wt);
    while h_veh.frame().home_idx < HOME_STOP_VEHICLE {
        h_veh.handle_input(KodoInput::CommanderRotate(1), wt);
        step_settled(&mut h_veh, 12, &mut wt);
    }
    step_settled(&mut h_veh, 60, &mut wt);
    h.shot(
        w29_name("01-home-vehicle-stop", "102-w29-home-vehicle-stop"),
        &h_veh,
    )?;

    // 02. Screen::Vehicle -> i-ELOOP tab (Active Coasting Regeneration)
    let mut v_regen = make_parity_engine(&mut wt);
    let eco_regen = EnergyEconomyEvent {
        cap_soc_level: 4,
        cap_charge_bar_lvl: 4,
        cap_soc_pct_warn: 72,
        energy_flow_state: 1,
        cap_to_elec_active: 0,
        regen_bar_lvl: 4,
        regen_power_iel_raw: 1800,
        elec_load_iel_raw: 360,
        ..base_eco
    };
    v_regen.handle_input(KodoInput::EnergyEconomyUpdated(eco_regen), wt);
    v_regen.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 676,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        wt,
    );
    v_regen.handle_input(KodoInput::GoScreen(Screen::Vehicle), wt);
    step_settled(&mut v_regen, 120, &mut wt);
    h.shot(
        w29_name("02-vehicle-ieloop-regen", "103-w29-vehicle-ieloop-regen"),
        &v_regen,
    )?;

    // 03. Screen::Vehicle -> i-ELOOP tab (Capacitor Discharging to Cabin 12V)
    let mut v_dis = make_parity_engine(&mut wt);
    v_dis.handle_input(KodoInput::EnergyEconomyUpdated(eco_regen), wt);
    v_dis.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 966,
            gear: VehicleGear::Drive,
            parking_brake: false,
        },
        wt,
    );
    v_dis.handle_input(KodoInput::GoScreen(Screen::Vehicle), wt);
    step_settled(&mut v_dis, 120, &mut wt);
    let eco_dis = EnergyEconomyEvent {
        cap_soc_level: 5,
        cap_charge_bar_lvl: 5,
        cap_soc_pct_warn: 88,
        energy_flow_state: 2,
        cap_to_elec_active: 1,
        regen_bar_lvl: 0,
        regen_power_iel_raw: 0,
        elec_load_iel_raw: 380,
        ..base_eco
    };
    v_dis.handle_input(KodoInput::EnergyEconomyUpdated(eco_dis), wt);
    step_settled(&mut v_dis, 90, &mut wt);
    h.shot(
        w29_name(
            "03-vehicle-ieloop-discharge",
            "104-w29-vehicle-ieloop-discharge",
        ),
        &v_dis,
    )?;

    // 04. Screen::Vehicle -> Economy tab
    let mut v_eco = make_parity_engine(&mut wt);
    let eco_drive = EnergyEconomyEvent {
        odo_pulse_total: base_eco.odo_pulse_total + 99_779,
        fuel_pulse_total: base_eco.fuel_pulse_total + 6_748,
        ..base_eco
    };
    v_eco.handle_input(KodoInput::EnergyEconomyUpdated(eco_drive), wt);
    v_eco.handle_input(KodoInput::GoScreen(Screen::Vehicle), wt);
    step_settled(&mut v_eco, 30, &mut wt);
    v_eco.handle_input(KodoInput::CommanderRotate(1), wt);
    step_settled(&mut v_eco, 60, &mut wt);
    assert_eq!(v_eco.frame().vehicle.tab, VehicleTab::Economy);
    h.shot(
        w29_name("04-vehicle-economy", "105-w29-vehicle-economy"),
        &v_eco,
    )?;

    run_vehicle_parity_settings_and_maint(h, prefix_mode, &mut wt)
}
