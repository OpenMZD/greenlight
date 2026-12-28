//! Bitmask evaluation, priority-sorted snapshot building, and scroll-window helpers for Vehicle Warnings.

use mzd_protocol::{
    ADAS_FAULT_ACC_FAIL, ADAS_FAULT_CAM_OVERTEMP, ADAS_FAULT_DRSS_FAIL, ADAS_FAULT_PCS_FAIL,
    ADAS_FAULT_RADAR_BLOCKED, ADAS_FAULT_SCBS_BLOCKED, ADAS_FAULT_SCBS_UNAVAIL, BODY_VALID_FBCM,
    BODY_VALID_LIGHTS_WIPERS, BodyLightingWipersEvent, EXT_LAMP_HEADLIGHT_FAULT, SAFETY_VALID_CCM,
    SAFETY_VALID_SCBS, SAFETY_VALID_SMARTBRAKE, SAFETY_VALID_TPMS, SafetyAdasEvent,
    VehicleWarningsEvent, WARN_ACTIVE_BONNET, WARN_AFTER_RUN_COOL, WARN_AWD_4X4,
    WARN_BATTERY_CHARGING, WARN_BMS, WARN_BRAKE_SW_FAIL, WARN_COOLANT_TEMP_HIGH, WARN_DPF,
    WARN_EPB_MALFUNCTION, WARN_EPB_RED, WARN_ETC, WARN_EVP_MALFUNCTION, WARN_FREEZE_ICE,
    WARN_FUEL_CAP_OFF, WARN_FUEL_FILTER, WARN_GLOBAL_CONFIG, WARN_GLOWPLUG, WARN_LOW_FUEL,
    WARN_MIL, WARN_OIL_DETERIORATE, WARN_OIL_LEVEL, WARN_OIL_LEVEL_PT, WARN_OIL_PRESSURE,
    WARN_OIL_PSOL, WARN_OVER_REV, WARN_REGEN_BRK_FAIL, WARN_RUNFLAT, WARN_SEDIMENT, WARN_TPMS,
};

use super::{
    ActiveWarningsSnapshot, MAX_ACTIVE_WARNINGS, WARNING_CATALOG, WarningId, WarningSeverity,
};

/// Evaluate all active warnings across `0x0022`, `0x001B`, and `0x001A` into a deterministic,
/// priority-sorted `u64` bitmask (strictly gated on each source's `valid_mask`).
pub fn compute_active_warning_mask(
    veh: &VehicleWarningsEvent,
    safety: &SafetyAdasEvent,
    body: &BodyLightingWipersEvent,
) -> u64 {
    let mut mask = 0u64;

    // 1. All 29 verified `EvtVehicleWarnings` (`0x0022`) telltales (already `valid_mask`-gated).
    let wbits = veh.active_warning_bits();
    if wbits != 0 {
        const WARN_MAP: [(u64, WarningId); 28] = [
            (WARN_OIL_PRESSURE, WarningId::OilPressure),
            (WARN_COOLANT_TEMP_HIGH, WarningId::CoolantTempHigh),
            (WARN_BATTERY_CHARGING, WarningId::BatteryCharging),
            (WARN_EPB_RED, WarningId::EpbRed),
            (WARN_BRAKE_SW_FAIL, WarningId::BrakeSwitchFail),
            (WARN_REGEN_BRK_FAIL, WarningId::RegenBrakeFail),
            (WARN_ACTIVE_BONNET, WarningId::ActiveBonnet),
            (WARN_OVER_REV, WarningId::EngineOverRev),
            (WARN_MIL, WarningId::CheckEngine),
            (WARN_LOW_FUEL, WarningId::LowFuel),
            (WARN_OIL_LEVEL, WarningId::OilLevel),
            (WARN_OIL_LEVEL_PT, WarningId::OilLevelPowertrain),
            (WARN_OIL_DETERIORATE, WarningId::OilDeteriorate),
            (WARN_OIL_PSOL, WarningId::OilPressureSolenoid),
            (WARN_ETC, WarningId::ElectronicThrottle),
            (WARN_DPF, WarningId::ParticulateFilter),
            (WARN_FUEL_FILTER, WarningId::FuelFilter),
            (WARN_SEDIMENT, WarningId::FuelSediment),
            (WARN_BMS, WarningId::BatteryManagement),
            (WARN_AWD_4X4, WarningId::AwdSystem),
            (WARN_EPB_MALFUNCTION, WarningId::EpbMalfunction),
            (WARN_EVP_MALFUNCTION, WarningId::BrakeBoosterVacuum),
            (WARN_RUNFLAT, WarningId::RunFlatTire),
            (WARN_FUEL_CAP_OFF, WarningId::FuelCapOff),
            (WARN_GLOBAL_CONFIG, WarningId::GlobalConfig),
            (WARN_GLOWPLUG, WarningId::GlowPlug),
            (WARN_AFTER_RUN_COOL, WarningId::AfterRunCooling),
            (WARN_FREEZE_ICE, WarningId::FreezeIce),
        ];
        for &(proto_bit, id) in &WARN_MAP {
            if (wbits & proto_bit) != 0 {
                mask |= id.bit();
            }
        }
        // HEV `0x0143` TPMS (`WARN_TPMS`): `tpms_state_raw in 2..=5` indicates TPMS system
        // malfunction; `1` (or `0` when injected without a raw sub-state) indicates low pressure.
        if (wbits & WARN_TPMS) != 0 {
            if matches!(veh.tpms_state_raw, 2..=5) {
                mask |= WarningId::TpmsMalfunction.bit();
            } else {
                mask |= WarningId::Tpms.bit();
            }
        }
    }

    // 2. `EvtSafetyAndAdas` (`0x001B`): non-HEV `0x0120` indirect TPMS + all 7 `ADAS_FAULT_*`
    //    bits (strictly per-group `valid_mask` gated; fail-closed on `0` and `3+` SNA).
    if (safety.valid_mask & SAFETY_VALID_TPMS) != 0 {
        match safety.tpms_display {
            1 => mask |= WarningId::Tpms.bit(),
            2 => mask |= WarningId::TpmsMalfunction.bit(),
            0 => match safety.tpms_lamp {
                2 => mask |= WarningId::TpmsMalfunction.bit(),
                1 => mask |= WarningId::Tpms.bit(),
                0 if safety.tpms_buzzer == 1 => mask |= WarningId::Tpms.bit(),
                _ => {}
            },
            _ => {}
        }
    }
    if (safety.valid_mask & SAFETY_VALID_SCBS) != 0 {
        if (safety.adas_fault_flags & ADAS_FAULT_SCBS_UNAVAIL) != 0 {
            mask |= WarningId::AdasScbsUnavailable.bit();
        }
        if (safety.adas_fault_flags & ADAS_FAULT_SCBS_BLOCKED) != 0 {
            mask |= WarningId::AdasScbsBlocked.bit();
        }
        if (safety.adas_fault_flags & ADAS_FAULT_CAM_OVERTEMP) != 0 {
            mask |= WarningId::AdasCameraOvertemp.bit();
        }
    }
    if (safety.valid_mask & SAFETY_VALID_SMARTBRAKE) != 0 {
        if (safety.adas_fault_flags & ADAS_FAULT_ACC_FAIL) != 0 {
            mask |= WarningId::AdasCruiseFault.bit();
        }
        if (safety.adas_fault_flags & ADAS_FAULT_PCS_FAIL) != 0 {
            mask |= WarningId::AdasPreCollisionFault.bit();
        }
    }
    if (safety.valid_mask & SAFETY_VALID_CCM) != 0 {
        if (safety.adas_fault_flags & ADAS_FAULT_RADAR_BLOCKED) != 0 {
            mask |= WarningId::AdasRadarBlocked.bit();
        }
        if (safety.adas_fault_flags & ADAS_FAULT_DRSS_FAIL) != 0 {
            mask |= WarningId::AdasDistanceFault.bit();
        }
    }

    // 3. Strictly non-overlapping `EvtBodyLightingWipers` (`0x001A`) fault indicators
    //    (strictly `== 1` active/low; fail-closed on `0` normal, `2` unused/unequipped, and `3+` SNA;
    //    never duplicates `0x0022` oil pressure).
    if (body.valid_mask & BODY_VALID_LIGHTS_WIPERS) != 0 {
        if body.brake_fluid_level == 1 {
            mask |= WarningId::BrakeFluidLow.bit();
        }
        if body.washer_fluid_level == 1 {
            mask |= WarningId::WasherFluidLow.bit();
        }
    }
    if (body.valid_mask & BODY_VALID_FBCM) != 0
        && (body.exterior_lamp_mask & EXT_LAMP_HEADLIGHT_FAULT) != 0
    {
        mask |= WarningId::HeadlightFault.bit();
    }

    mask
}

/// Populate a deterministic priority-sorted [`ActiveWarningsSnapshot`] from `active_mask`.
pub fn build_active_warnings_snapshot(
    active_mask: u64,
    list_idx: usize,
    list_scroll_top: usize,
    detail_id: Option<WarningId>,
) -> ActiveWarningsSnapshot {
    let mut ids = [WarningId::OilPressure; MAX_ACTIVE_WARNINGS];
    let mut len = 0usize;
    let mut highest: Option<WarningSeverity> = None;

    for spec in &WARNING_CATALOG {
        if (active_mask & spec.id.bit()) != 0 && len < MAX_ACTIVE_WARNINGS {
            ids[len] = spec.id;
            if highest.is_none() {
                highest = Some(spec.severity);
            }
            len += 1;
        }
    }

    let clamped_idx = if len == 0 { 0 } else { list_idx.min(len - 1) };
    let clamped_scroll = if len <= 4 {
        0
    } else {
        list_scroll_top.min(len - 4)
    };
    let active_detail = detail_id.filter(|id| (active_mask & id.bit()) != 0);

    ActiveWarningsSnapshot {
        ids,
        len: len as u8,
        active_mask,
        highest_severity: highest,
        list_idx: clamped_idx,
        list_scroll_top: clamped_scroll,
        detail_id: active_detail,
    }
}

/// Return the bitmask of all active `Critical`-severity warnings in `active_mask`.
#[inline]
pub fn active_critical_mask(active_mask: u64) -> u64 {
    if active_mask == 0 {
        return 0;
    }
    let mut crit = 0u64;
    for spec in &WARNING_CATALOG {
        if spec.severity != WarningSeverity::Critical {
            break;
        }
        let bit = spec.id.bit();
        if (active_mask & bit) != 0 {
            crit |= bit;
        }
    }
    crit
}

/// Return the highest-priority active `Critical` warning not yet acknowledged in `acked_mask`.
#[inline]
pub fn first_unacked_critical(active_mask: u64, acked_mask: u64) -> Option<WarningId> {
    let unacked = active_mask & !acked_mask;
    if unacked == 0 {
        return None;
    }
    for spec in &WARNING_CATALOG {
        if spec.severity != WarningSeverity::Critical {
            break;
        }
        if (unacked & spec.id.bit()) != 0 {
            return Some(spec.id);
        }
    }
    None
}

/// Compute a safe, scroll-windowed `(list_idx, list_scroll_top)` pair for `Warnings List`.
#[inline]
pub fn clamp_warnings_list_window(
    idx: usize,
    scroll_top: usize,
    total_len: usize,
    visible_rows: usize,
) -> (usize, usize) {
    if total_len == 0 {
        return (0, 0);
    }
    let clamped_idx = idx.min(total_len - 1);
    let vis = visible_rows.max(1);
    if total_len <= vis {
        return (clamped_idx, 0);
    }
    let max_top = total_len - vis;
    let mut top = scroll_top.min(max_top);
    if clamped_idx < top {
        top = clamped_idx;
    } else if clamped_idx >= top + vis {
        top = clamped_idx + 1 - vis;
    }
    (clamped_idx, top.min(max_top))
}
