//! Zero-allocation live Vehicle telemetry snapshot & electrical/i-stop/oil/economy classifiers.

use mzd_protocol::{
    BodyLightingWipersEvent, EEM_VALID_IELOOP_BARS, EEM_VALID_IELOOP_FLOW, EEM_VALID_IELOOP_TOTALS,
    EEM_VALID_ISTOP_READINESS, EEM_VALID_ISTOP_STATE, EEM_VALID_PULSES, EEM_VALID_UNITS,
    EnergyEconomyEvent, ISTOP_FLAG_DENY_AC, ISTOP_FLAG_DENY_BATT, ISTOP_FLAG_DENY_DPF,
    ISTOP_FLAG_LAMP_AMBER, ISTOP_FLAG_LAMP_GREEN, ISTOP_FLAG_PT_READY, ISTOP_FLAG_READY,
    IgnitionState, MAINT_VALID_OLS_VARIANT, MaintenanceEvent, PowertrainTelemetry,
    VehicleDynamicsEvent, VehicleGear, VehicleSettingKey,
};

use super::super::data::KodoVehicleState;
use super::super::types::OilLevelTone;
use super::{
    Direct12vSub, DisplayStabilityFilter, EconomyDisplayMode, EconomySkylineRing, FuelEconomyUnit,
    IeloopElectricalState, KodoMaintenanceSchedules, RecentDrivesRing,
};

/// Zero-allocation live Vehicle telemetry snapshot (i-ELOOP `0x0153`, Economy Skyline,
/// Recent Drives, i-stop, Maintenance schedules, powertrain telemetry, and animation kinematics).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KodoVehicleTelemetry {
    pub eco: EnergyEconomyEvent,
    pub maint: MaintenanceEvent,
    pub powertrain: PowertrainTelemetry,
    /// Merged `EvtBodyLightingWipers` (`0x001A`) snapshot driving hardware-verified exterior lamps.
    pub body_lighting: BodyLightingWipersEvent,
    /// Latest `EvtVehicleDynamics` (`0x001D`, `10 Hz` `0x0116`) snapshot driving live brake lamps.
    pub dynamics: VehicleDynamicsEvent,
    /// Calibrated ATOD ADC 12 V rail in millivolts (`StateSnapshot::battery_mv_opt` / `HalEvent::Power`).
    pub battery_mv: Option<u16>,
    /// Optional 12 V battery state-of-charge in tenths of a percent (`0..=1000` -> `0.0..=100.0%`).
    ///
    /// Settable directly by preview harnesses and unit tests today while compiling `--locked`
    /// against `mzd-protocol 0.4.4`, and ready to read live `0x015E`/`0x0123` `EEM_VALID_BATT_SOC`
    /// once `mzd-protocol 0.4.5` merges.
    pub batt_soc_preview_pct_x10: Option<u16>,
    /// Live UTC epoch day (`unix_s / 86400`) when wall clock is valid (`>= 2020-01-01`).
    pub utc_day: Option<u32>,
    pub speed_kph_x10: u16,
    pub gear: VehicleGear,
    pub parking_brake: bool,
    pub ignition: IgnitionState,
    pub trip_start_odo_pulse: Option<u32>,
    pub trip_start_fuel_pulse: Option<u32>,
    pub regen_wh_accum: f32,
    pub wheel_angle_rad: f32,
    pub road_scroll_px: f32,
    pub regen_flow_px: f32,
    pub supply_flow_px: f32,
    pub stability: DisplayStabilityFilter,
    pub skyline: EconomySkylineRing,
    pub recent_drives: RecentDrivesRing,
    pub maint_schedules: KodoMaintenanceSchedules,
    /// Slosh-damped `0x011B` fuel gauge level (0.25 L/unit) preventing 1 Hz driving range bounce.
    pub fuel_level_smoothed: Option<f32>,
    fuel_refuel_streak: i8,
}

impl Default for KodoVehicleTelemetry {
    fn default() -> Self {
        let maint = MaintenanceEvent {
            oil_deterioration_pct: 0xFF,
            ..MaintenanceEvent::default()
        };
        Self {
            eco: EnergyEconomyEvent::default(),
            maint,
            powertrain: PowertrainTelemetry::default(),
            body_lighting: BodyLightingWipersEvent::default(),
            dynamics: VehicleDynamicsEvent::default(),
            battery_mv: None,
            batt_soc_preview_pct_x10: None,
            utc_day: None,
            speed_kph_x10: 0,
            gear: VehicleGear::Unknown,
            parking_brake: false,
            ignition: IgnitionState::Run,
            trip_start_odo_pulse: None,
            trip_start_fuel_pulse: None,
            regen_wh_accum: 0.0,
            wheel_angle_rad: 0.0,
            road_scroll_px: 0.0,
            regen_flow_px: 0.0,
            supply_flow_px: 0.0,
            stability: DisplayStabilityFilter::default(),
            skyline: EconomySkylineRing::default(),
            recent_drives: RecentDrivesRing::default(),
            maint_schedules: KodoMaintenanceSchedules::default(),
            fuel_level_smoothed: None,
            fuel_refuel_streak: 0,
        }
    }
}

impl KodoVehicleTelemetry {
    /// True strictly when `0x0148` (`EEM_VALID_REGEN_EQUIP`) proves `REGEN_Types == 2` (i-ELOOP).
    #[inline]
    pub const fn ieloop_equipped(&self) -> bool {
        matches!(self.eco.ieloop_equipped(), Some(true))
    }

    /// True strictly when `0x0109`/`0x0148` (`EEM_VALID_FUEL_EQUIP`) proves `FuelType ∈ {10, 11}`.
    #[inline]
    pub const fn istop_equipped(&self) -> bool {
        matches!(self.eco.istop_equipped(), Some(true))
    }

    /// True strictly when `0x0121` (`MAINT_VALID_OLS_VARIANT`) proves an electronic oil-level
    /// sensor is fitted (`ols_variant > 0`; dipstick-only US Skyactiv-G stays hidden).
    #[inline]
    pub const fn oil_level_sensor_equipped(&self) -> bool {
        (self.maint.valid_mask & MAINT_VALID_OLS_VARIANT) != 0 && self.maint.ols_variant > 0
    }

    /// True when the Vehicle app should display imperial distance units (`mi`, `mph`),
    /// honoring live BCM `DistanceUnitMiles` first, then `0x0134` `dist_unit_cfg`, defaulting US imperial.
    pub fn is_imperial_units(&self, vehicle_state: &KodoVehicleState) -> bool {
        if let Some(slot) =
            super::super::data::vehicle_setting_key_slot(VehicleSettingKey::DistanceUnitMiles)
            && vehicle_state.bcm_verified[slot]
        {
            return vehicle_state.bcm_values[slot] != 0;
        }
        if (self.eco.valid_mask & EEM_VALID_UNITS) != 0 && self.eco.dist_unit_cfg != 0 {
            return self.eco.dist_unit_cfg == 2;
        }
        true
    }

    /// Canonical fuel economy unit via `mzd_protocol::EnergyEconomyEvent::fuel_unit`.
    pub fn fuel_unit(&self, vehicle_state: &KodoVehicleState) -> FuelEconomyUnit {
        match self
            .eco
            .fuel_unit(Some(self.is_imperial_units(vehicle_state)))
        {
            mzd_protocol::FuelEconomyUnit::MpgUs => FuelEconomyUnit::MpgUs,
            mzd_protocol::FuelEconomyUnit::LPer100Km => FuelEconomyUnit::LPer100Km,
            mzd_protocol::FuelEconomyUnit::KmPerL => FuelEconomyUnit::KmPerL,
        }
    }

    /// Ingest a live `0x011B (mask=0x04)` fuel tank gauge byte (`1..=254`, 0.25 L/step) with heavy
    /// driving slosh rejection while still snapping cleanly on sustained stationary refuels.
    pub fn ingest_fuel_level_raw(&mut self, raw: u8) {
        if raw == 0 || raw == 0xFF {
            return;
        }
        let raw_f = f32::from(raw);
        let Some(cur) = self.fuel_level_smoothed else {
            self.fuel_level_smoothed = Some(raw_f);
            self.fuel_refuel_streak = 0;
            return;
        };
        let parked =
            self.speed_kph_x10 < 20 && self.powertrain.pcm_speed_kph_x100.is_none_or(|s| s < 200);
        if parked {
            let delta = raw_f - cur;
            if delta >= 8.0 {
                self.fuel_refuel_streak = if self.fuel_refuel_streak > 0 {
                    self.fuel_refuel_streak.saturating_add(1)
                } else {
                    1
                };
                if self.fuel_refuel_streak >= 4 {
                    self.fuel_level_smoothed = Some(raw_f);
                    self.fuel_refuel_streak = 0;
                }
            } else if delta <= -8.0 {
                self.fuel_refuel_streak = if self.fuel_refuel_streak < 0 {
                    self.fuel_refuel_streak.saturating_sub(1)
                } else {
                    -1
                };
                if self.fuel_refuel_streak <= -4 {
                    self.fuel_level_smoothed = Some(raw_f);
                    self.fuel_refuel_streak = 0;
                }
            } else {
                self.fuel_refuel_streak = 0;
                self.fuel_level_smoothed = Some(cur + delta * 0.12);
            }
        } else {
            self.fuel_refuel_streak = 0;
            // Slew-clamped slosh damper: <= 0.10 units/sample (~0.025 L/s) eliminates ±60 mi bounce.
            let clamped_delta = (raw_f - cur).clamp(-2.0, 2.0);
            self.fuel_level_smoothed = Some(cur + clamped_delta * 0.05);
        }
    }

    /// Cluster average fuel consumption in canonical `L/100km`, or `None` when unobserved / SNA.
    pub fn cluster_avg_l_per_100km(&self) -> Option<f32> {
        let raw = self.eco.cluster_avg_fuel_l_per_100km_x100()?;
        let l100 = f32::from(raw) * 0.01;
        (l100 > 0.01).then_some(l100)
    }

    /// Cluster average fuel economy (`MPG` when `imperial`, else `L/100km`), or `None` when
    /// unobserved or SNA (`0`, `0xFFFD..=0xFFFF`).
    pub fn cluster_avg_display(&self, imperial: bool) -> Option<f32> {
        let unit = if imperial {
            FuelEconomyUnit::MpgUs
        } else {
            FuelEconomyUnit::LPer100Km
        };
        self.cluster_avg_in_unit(unit)
    }

    /// Cluster average fuel economy formatted into `unit` using canonical `mzd_protocol` integer
    /// formulas for `US MPG` and `km/L`.
    pub fn cluster_avg_in_unit(&self, unit: FuelEconomyUnit) -> Option<f32> {
        let l100 = self.cluster_avg_l_per_100km()?;
        match unit {
            FuelEconomyUnit::MpgUs => self
                .eco
                .cluster_avg_fuel_us_mpg_x10()
                .map(|x10| f32::from(x10) * 0.1),
            FuelEconomyUnit::KmPerL => self
                .eco
                .cluster_avg_fuel_km_per_l_x10()
                .map(|x10| f32::from(x10) * 0.1),
            FuelEconomyUnit::LPer100Km => Some(l100),
            FuelEconomyUnit::MpgUk => unit.from_l_per_100km(l100),
        }
    }

    /// Current-drive accumulated distance in kilometers (`0.20 m` per unwrapped `0x0107` pulse).
    pub fn trip_distance_km(&self) -> Option<f32> {
        if (self.eco.valid_mask & EEM_VALID_PULSES) == 0 {
            return None;
        }
        let start = self.trip_start_odo_pulse?;
        let delta = self.eco.odo_pulse_total.saturating_sub(start);
        Some(delta as f32 * 0.0002)
    }

    /// Current-drive accumulated fuel consumed in liters (`0.0002 L` per unwrapped `0x0107` pulse).
    pub fn trip_fuel_l(&self) -> Option<f32> {
        if (self.eco.valid_mask & EEM_VALID_PULSES) == 0 {
            return None;
        }
        let start = self.trip_start_fuel_pulse?;
        let delta = self.eco.fuel_pulse_total.saturating_sub(start);
        Some(delta as f32 * 0.0002)
    }

    /// Current-drive average fuel consumption in canonical `L/100km` (requires `>= 0.2 km` and `> 0.001 L`).
    pub fn trip_avg_l_per_100km(&self) -> Option<f32> {
        let km = self.trip_distance_km()?;
        let fuel_l = self.trip_fuel_l()?;
        if km < 0.2 || fuel_l <= 0.001 {
            return None;
        }
        let l_per_100km = (fuel_l / km) * 100.0;
        (l_per_100km > 0.01).then_some(l_per_100km)
    }

    /// Honest current-drive fuel economy (`MPG` or `L/100km`); returns `None` until `>= 0.2 km`
    /// driven and `> 0.001 L` consumed so short drives never explode to infinity.
    pub fn trip_avg_display(&self, imperial: bool) -> Option<f32> {
        let unit = if imperial {
            FuelEconomyUnit::MpgUs
        } else {
            FuelEconomyUnit::LPer100Km
        };
        self.trip_avg_l_per_100km()
            .and_then(|l100| unit.from_l_per_100km(l100))
    }

    /// Honest current-drive fuel economy formatted into `unit`.
    pub fn trip_avg_in_unit(&self, unit: FuelEconomyUnit) -> Option<f32> {
        self.trip_avg_l_per_100km()
            .and_then(|l100| unit.from_l_per_100km(l100))
    }

    /// Estimated remaining driving range in km from slosh-damped `0x011B` fuel gauge
    /// (~50 L Skyactiv-G BM Mazda3 tank) and live fuel economy, or `None` when unobserved.
    pub fn estimated_range_km(&self) -> Option<f32> {
        let fuel_units = self.fuel_level_smoothed.or_else(|| {
            self.powertrain
                .fuel_level_raw
                .filter(|&r| r > 0 && r != 0xFF)
                .map(f32::from)
        })?;
        if fuel_units <= 0.0 {
            return None;
        }
        let l100 = self
            .cluster_avg_l_per_100km()
            .or_else(|| self.trip_avg_l_per_100km())?;
        // Mazda BM tank level byte: 0..=200 (0.25 L/step up to ~50 L; clamp to 50 L max).
        let liters = (fuel_units * 0.25).clamp(0.0, 50.0);
        Some(((liters / l100) * 100.0).clamp(0.0, 1_500.0))
    }

    /// Validated 12 V battery state-of-charge in tenths of a percent (`0..=1000` -> `0.0..=100.0%`).
    #[inline]
    pub const fn batt_soc_pct_x10(&self) -> Option<u16> {
        match self.batt_soc_preview_pct_x10 {
            Some(v) if v <= 1_000 => Some(v),
            _ => None,
        }
    }

    /// Raw validated `0x0112` `cap_soc_pct_warn` (`0..=100`, where Mazda3 real-car span is `[36..=94]`).
    #[inline]
    pub const fn cap_soc_raw_valid(&self) -> Option<u8> {
        self.eco.cap_soc_pct()
    }

    /// Capacitor charge bar count (`0..=6`), delegating to `EnergyEconomyEvent::cap_charge_bars`.
    #[inline]
    pub const fn cap_charge_bars(&self) -> Option<u8> {
        self.eco.cap_charge_bars()
    }

    /// Normalized usable EDLC capacitor charge fraction (`0.0..=1.0`), rescaling Mazda3 `0x0112`
    /// `[36..=94]` (`12.0 V..=25.0 V`) to `[0.0..=1.0]`, falling back to `0x0147` 6-bar count.
    pub fn usable_cap_frac(&self) -> Option<f32> {
        if let Some(raw) = self.cap_soc_raw_valid() {
            Some(((f32::from(raw) - 36.0) / 58.0).clamp(0.0, 1.0))
        } else {
            self.cap_charge_bars()
                .map(|bars| (f32::from(bars) / 6.0).clamp(0.0, 1.0))
        }
    }

    /// Usable capacitor charge percentage (`0..=100`), rescaled from `[36..=94]` or 6-bar fallback.
    pub fn cap_soc_pct(&self) -> Option<u8> {
        self.usable_cap_frac()
            .map(|f| (f * 100.0).round().clamp(0.0, 100.0) as u8)
    }

    /// Normalized capacitor charge fraction (`0.0..=1.0`), alias of [`Self::usable_cap_frac`].
    #[inline]
    pub fn cap_charge_frac(&self) -> Option<f32> {
        self.usable_cap_frac()
    }

    /// Linear EDLC capacitor voltage (`12.0..=25.0 V`) mapped from usable charge fraction.
    /// Rendered cleanly as `{v:.1} V` (never prefixed with `~`).
    #[inline]
    pub fn cap_volts(&self) -> Option<f32> {
        self.usable_cap_frac().map(|u| 12.0 + u * 13.0)
    }

    /// Live 12 V cabin bus voltage in Volts:
    /// 1. Calibrated ATOD ADC rail (`battery_mv` from `state.shm` / `HalEvent::Power`)
    /// 2. Coarse CAN GCC rail (`powertrain.can_battery_mv`, `250 mV` steps)
    /// 3. `0x0153` DC-DC output target (`0.0368 * dcdc_out_u_rq + 8.11`, when not `0xFF` SNA)
    pub fn bus_volts(&self) -> Option<f32> {
        if let Some(mv) = self.battery_mv
            && mv > 0
        {
            return Some(f32::from(mv) / 1000.0);
        }
        if let Some(mv) = self.powertrain.can_battery_mv
            && mv > 0
        {
            return Some(f32::from(mv) / 1000.0);
        }
        if self.eco.dcdc_valid() && self.eco.dcdc_out_u_rq != 0xFF && self.eco.dcdc_out_u_rq > 0 {
            return Some(0.0368 * f32::from(self.eco.dcdc_out_u_rq) + 8.11);
        }
        None
    }

    /// Authoritative 4-state i-ELOOP electrical topology (`Regenerating`, `CapacitorSupply`,
    /// `Direct12V(Normal | DcDcStandby | DpfRegen | Charging12V | HighLoad)`, or `EngineOff`).
    pub fn electrical_state(&self) -> IeloopElectricalState {
        if matches!(self.ignition, IgnitionState::Off | IgnitionState::Acc) {
            return IeloopElectricalState::EngineOff;
        }
        if self.powertrain.engine_rpm == Some(0) {
            return IeloopElectricalState::EngineOff;
        }
        if self.eco.valid_mask == 0 && self.powertrain.engine_rpm.is_none() {
            return IeloopElectricalState::EngineOff;
        }

        // 1. Active deceleration regeneration via canonical `EnergyEconomyEvent::is_regen_active()`
        //    (strictly prioritizes live `0x0149` Watts over stale `0x0147` bars), gated so cyan
        //    capacitor harvest NEVER overrides closed-bypass 12 V battery recovery (`Charging12V`,
        //    `dir_rly == 1 && DcdcSocChrgOver_U_Rq == 17`). Legacy `0x0179` fallback applies only
        //    when `0x0153`, `0x0147`, and `0x0149` are ALL absent so boot-time `0x0179 = [01, 00, 00]`
        //    never fakes active regen!
        let dir_rly = self.eco.dcdc_direct_connect_relay().unwrap_or(false);
        let charging_12v_bypass =
            self.eco.dcdc_valid() && dir_rly && self.eco.dcdc_charging_12v_recovery();
        if !charging_12v_bypass {
            let totals_live = self.eco.regen_watts().is_some();
            let is_regen_live = if totals_live {
                self.eco.is_regen_active()
            } else {
                let legacy_flow_only = !self.eco.dcdc_valid()
                    && (self.eco.valid_mask & (EEM_VALID_IELOOP_BARS | EEM_VALID_IELOOP_TOTALS))
                        == 0;
                let has_legacy_regen = legacy_flow_only
                    && (self.eco.valid_mask & EEM_VALID_IELOOP_FLOW) != 0
                    && (self.eco.energy_flow_state == 1 || self.eco.energy_flow_state == 3);
                self.eco.is_regen_active() || has_legacy_regen
            };
            if is_regen_live {
                return IeloopElectricalState::Regenerating;
            }
        }

        // 2. Authoritative `0x0153` (`CAN 0x20A`) DC-DC & Direct-Connect Bypass Relay truth:
        if self.eco.dcdc_valid() {
            let ctl_start = self.eco.dcdc_ctl_start().unwrap_or(false);
            let forced_term = self.eco.dcdc_forced_termination().unwrap_or(false);
            if !ctl_start || forced_term {
                return IeloopElectricalState::Direct12V(Direct12vSub::DcDcStandby);
            }
            if dir_rly {
                return IeloopElectricalState::Direct12V(self.classify_direct_12v_bypass());
            }
            return IeloopElectricalState::CapacitorSupply;
        }

        // 3. Fallback when `0x0153` has not arrived yet:
        if ((self.eco.valid_mask & EEM_VALID_IELOOP_BARS) != 0 && self.eco.cap_to_elec_active != 0)
            || ((self.eco.valid_mask & EEM_VALID_IELOOP_BARS) == 0
                && (self.eco.valid_mask & EEM_VALID_IELOOP_FLOW) != 0
                && (self.eco.energy_flow_state == 2 || self.eco.energy_flow_state == 3))
        {
            return IeloopElectricalState::CapacitorSupply;
        }

        IeloopElectricalState::Direct12V(Direct12vSub::Normal)
    }

    /// Classify Mazda's 4 documented Direct-12 V bypass triggers (`DirCnnctRlyCtl == 1` with
    /// DC-DC active and not force-terminated):
    /// 1. Diesel DPF regeneration (`ISTOP_FLAG_DENY_DPF`)
    /// 2. 12 V battery recovery charging (`DcdcSocChrgOver_U_Rq == 17`)
    /// 3. High cabin electrical load (`>= 50 A`, or `>= 650 W` fallback if bus voltage unknown)
    /// 4. Normal direct-12 V bypass
    fn classify_direct_12v_bypass(&self) -> Direct12vSub {
        let has_istop =
            (self.eco.valid_mask & (EEM_VALID_ISTOP_STATE | EEM_VALID_ISTOP_READINESS)) != 0;
        if has_istop && (self.eco.istop_flags & ISTOP_FLAG_DENY_DPF) != 0 {
            return Direct12vSub::DpfRegen;
        }
        if self.eco.dcdc_charging_12v_recovery() {
            return Direct12vSub::Charging12V;
        }
        let high_load = self
            .elec_load_watts()
            .is_some_and(|w| match self.bus_volts() {
                Some(v) if v >= 8.0 => (f32::from(w) / v) >= 50.0,
                _ => w >= 650,
            });
        if high_load {
            return Direct12vSub::HighLoad;
        }
        Direct12vSub::Normal
    }

    /// Calm display electrical state with ~400 ms dwell hysteresis on transient mode transitions.
    #[inline]
    pub fn display_electrical_state(&self) -> IeloopElectricalState {
        self.stability
            .elec_mode
            .held()
            .unwrap_or_else(|| self.electrical_state())
    }

    /// True when `DcDcStandby` should show the subtle frosted Kodo snowflake (`❄`) inside the
    /// capacitor ring (coolant `< 12 °C` or coolant unobserved during cold-soak DC-DC standby).
    #[inline]
    pub fn is_cold_soak_snowflake(&self) -> bool {
        self.electrical_state() == IeloopElectricalState::Direct12V(Direct12vSub::DcDcStandby)
            && self.powertrain.coolant_temp_c.is_none_or(|c| c < 12)
    }

    /// Display-held cold-soak snowflake indicator matching [`Self::display_electrical_state`].
    #[inline]
    pub fn display_is_cold_soak_snowflake(&self) -> bool {
        self.display_electrical_state()
            == IeloopElectricalState::Direct12V(Direct12vSub::DcDcStandby)
            && self.powertrain.coolant_temp_c.is_none_or(|c| c < 12)
    }

    /// True while i-ELOOP regenerative charging is actively flowing from wheels/alternator.
    #[inline]
    pub fn is_regen_active(&self) -> bool {
        self.electrical_state() == IeloopElectricalState::Regenerating
    }

    /// True while the EDLC capacitor is actively powering cabin 12 V loads via the DC-DC converter.
    #[inline]
    pub fn is_supply_active(&self) -> bool {
        self.electrical_state() == IeloopElectricalState::CapacitorSupply
    }

    #[inline]
    pub const fn regen_watts(&self) -> Option<u16> {
        self.eco.regen_watts()
    }

    #[inline]
    pub const fn elec_load_watts(&self) -> Option<u16> {
        self.eco.elec_load_watts()
    }

    /// i-stop Engine readiness (`Some(true)` = ready, `Some(false)` = not ready, `None` = unobserved).
    pub const fn istop_engine_ready(&self) -> Option<bool> {
        if (self.eco.valid_mask & EEM_VALID_ISTOP_READINESS) != 0 {
            Some((self.eco.istop_flags & ISTOP_FLAG_PT_READY) != 0)
        } else {
            None
        }
    }

    /// i-stop Battery readiness (`Some(true)` when not denied by battery).
    pub const fn istop_battery_ready(&self) -> Option<bool> {
        if (self.eco.valid_mask & EEM_VALID_ISTOP_READINESS) != 0 {
            Some((self.eco.istop_flags & ISTOP_FLAG_DENY_BATT) == 0)
        } else {
            None
        }
    }

    /// i-stop A/C readiness (`Some(true)` when not denied by climate control).
    pub const fn istop_ac_ready(&self) -> Option<bool> {
        if (self.eco.valid_mask & EEM_VALID_ISTOP_READINESS) != 0 {
            Some((self.eco.istop_flags & ISTOP_FLAG_DENY_AC) == 0)
        } else {
            None
        }
    }

    /// Master i-stop status label and semantic tone.
    pub const fn istop_master_status(&self) -> (&'static str, OilLevelTone) {
        let has_state = (self.eco.valid_mask & EEM_VALID_ISTOP_STATE) != 0;
        let has_ready = (self.eco.valid_mask & EEM_VALID_ISTOP_READINESS) != 0;
        if !has_state && !has_ready {
            return ("i-stop  --", OilLevelTone::Muted);
        }
        if has_state && (self.eco.istop_flags & ISTOP_FLAG_LAMP_AMBER) != 0 {
            return ("i-stop  OFF", OilLevelTone::Warn);
        }
        if has_state
            && (self.eco.siss_status == 2 || (self.eco.istop_flags & ISTOP_FLAG_LAMP_GREEN) != 0)
        {
            return ("i-stop  ACTIVE", OilLevelTone::Good);
        }
        if has_ready && (self.eco.istop_flags & ISTOP_FLAG_READY) != 0 {
            return ("i-stop  READY", OilLevelTone::Good);
        }
        ("i-stop  STANDBY", OilLevelTone::Muted)
    }

    /// Most recent and mean valid `recent_drives` values in `unit` (`None` if no valid saved drive).
    pub fn saved_recent_drives_summary(&self, unit: FuelEconomyUnit) -> Option<(f32, f32)> {
        let mut last_v = None;
        let mut sum = 0.0f32;
        let mut count = 0u32;
        for e in self.recent_drives.as_slice() {
            if let Some(v) = unit.from_l_per_100km(e.l_per_100km) {
                last_v = Some(v);
                sum += v;
                count += 1;
            }
        }
        last_v.map(|last| (last, sum / (count.max(1) as f32)))
    }

    /// Authoritative Economy tab display and interaction mode shared by renderer and state input.
    pub fn economy_display_mode(&self, unit: FuelEconomyUnit) -> EconomyDisplayMode {
        let has_live = self.cluster_avg_in_unit(unit).is_some()
            || self.trip_avg_in_unit(unit).is_some()
            || self.skyline.instant_is_dfco
            || self.skyline.instant_in_unit(unit).is_some();
        if has_live {
            EconomyDisplayMode::Live
        } else if self.saved_recent_drives_summary(unit).is_some() {
            EconomyDisplayMode::SavedOnly
        } else {
            EconomyDisplayMode::SereneEmpty
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mzd_protocol::{
        DCDC_FLAG_CTL_START, DCDC_FLAG_DIR_CNNCT_RLY, DCDC_FLAG_FORCED_TERM, EEM_VALID_DCDC,
    };

    #[test]
    fn direct_12v_bypass_classifies_all_four_mazda_triggers() {
        let mut tel = KodoVehicleTelemetry::default();
        tel.powertrain.engine_rpm = Some(1_800);
        tel.eco = EnergyEconomyEvent {
            valid_mask: EEM_VALID_DCDC | EEM_VALID_IELOOP_TOTALS,
            dcdc_flags: DCDC_FLAG_CTL_START | DCDC_FLAG_DIR_CNNCT_RLY,
            dcdc_soc_chrg_over_u_rq: 31,
            elec_load_iel_raw: 320,
            ..EnergyEconomyEvent::default()
        };
        tel.battery_mv = Some(14_000);

        // 4. Normal Direct 12V (o31, low load)
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::Normal)
        );

        // 3. High Load (`>= 50 A` at 14.0 V = 700 W; 690 W < 50 A stays Normal;
        //    `>= 650 W` fallback when voltage unknown)
        tel.eco.elec_load_iel_raw = 690;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::Normal)
        );
        tel.eco.elec_load_iel_raw = 700;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::HighLoad)
        );
        tel.battery_mv = None;
        tel.eco.elec_load_iel_raw = 650;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::HighLoad)
        );
        tel.eco.elec_load_iel_raw = 640;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::Normal)
        );
        // Corrupt low-voltage glitch (`1.001 V < 8.0 V` sanity floor) falls back to 650 W threshold
        tel.battery_mv = Some(1_001);
        tel.eco.elec_load_iel_raw = 100;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::Normal)
        );
        tel.battery_mv = Some(14_000);

        // 2. Charging 12V (`o17`) takes precedence over High Load
        tel.eco.elec_load_iel_raw = 750;
        tel.eco.dcdc_soc_chrg_over_u_rq = 17;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
        );

        // 1. DPF Regen (`ISTOP_FLAG_DENY_DPF`) fails closed without i-stop valid mask,
        //    and takes top bypass priority when either i-stop validity bit is present
        tel.eco.istop_flags = ISTOP_FLAG_DENY_DPF;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::Charging12V)
        );
        tel.eco.valid_mask |= EEM_VALID_ISTOP_STATE;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::DpfRegen)
        );
        tel.eco.valid_mask =
            (tel.eco.valid_mask & !EEM_VALID_ISTOP_STATE) | EEM_VALID_ISTOP_READINESS;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::DpfRegen)
        );

        // Forced termination / standby still takes precedence over bypass sub-states
        tel.eco.dcdc_flags |= DCDC_FLAG_FORCED_TERM;
        assert_eq!(
            tel.electrical_state(),
            IeloopElectricalState::Direct12V(Direct12vSub::DcDcStandby)
        );
    }
}
