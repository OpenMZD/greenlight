//! Zero-allocation live Vehicle telemetry snapshot & electrical/i-stop/oil/economy classifiers.

use mzd_protocol::{
    BodyLightingWipersEvent, EEM_VALID_PULSES, EEM_VALID_UNITS, EnergyEconomyEvent, IgnitionState,
    MAINT_VALID_OLS_VARIANT, MaintenanceEvent, PowertrainTelemetry, VehicleDynamicsEvent,
    VehicleGear, VehicleSettingKey,
};

use super::super::data::KodoVehicleState;
use super::{
    DisplayStabilityFilter, EconomyDisplayMode, EconomySkylineRing, EconomySmoothInput,
    EconomyVisualSmoother, FuelEconomyUnit, KodoMaintenanceSchedules, RecentDrivesRing,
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
    pub eco_smooth: EconomyVisualSmoother,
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
            eco_smooth: EconomyVisualSmoother::default(),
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

    /// Step all 60 fps Economy tab visual and numeric smoothers toward live telemetry in `unit`.
    pub fn step_economy_smoothing(&mut self, dt: f32, unit: FuelEconomyUnit) {
        let avg_opt = self
            .cluster_avg_in_unit(unit)
            .or_else(|| self.trip_avg_in_unit(unit));
        let this_drive_opt = self.trip_avg_in_unit(unit);
        let inp = EconomySmoothInput {
            unit,
            avg_opt,
            this_drive_opt,
            skyline: &self.skyline,
            recent_drives: &self.recent_drives,
        };
        self.eco_smooth.step(dt, &inp);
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
