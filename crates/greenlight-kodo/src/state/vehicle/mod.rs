//! Vehicle App v3.0 zero-allocation telemetry models, `0x0153` electrical state classifier,
//! zero-rounding Schmitt-deadband stability filter, 15-minute Economy Skyline ring, Recent Drives
//! history ring, and Mazda3 Maintenance schedules + cluster sync planner.

mod eco_smooth;
mod economy;
mod ieloop;
mod lamps;
mod maint_cluster_sync;
mod maintenance;
mod stability;
mod telemetry;

pub use eco_smooth::{EconomySmoothInput, EconomyVisualSmoother};
pub use economy::{EconomySkylineRing, RecentDriveEntry, RecentDrivesRing, SkylineBucket};
pub use lamps::{BRAKE_PRESSURE_ACTIVE_KPA, ExteriorLampTargets};
pub use maint_cluster_sync::{MaintenanceClusterSyncPlan, encode_mazda_maint_period_days};
pub use maintenance::{
    KodoMaintenanceSchedules, MAINT_EDIT_ROWS_MAX, MaintenanceEditRowKind, MaintenanceHealth,
    MaintenanceScheduleSlot, MaintenanceServiceEval, MaintenanceServiceId,
};
pub use stability::{
    DisplayStabilityFilter, ElectricalModeHold, IELOOP_WHEEL_OMEGA_MAX_RAD_S, IELOOP_WHEEL_SPOKES,
    StabilizedChannel, StabilizerConfig, ieloop_visual_wheel_omega,
};
pub use telemetry::KodoVehicleTelemetry;

/// Conversion factor: `1 statute mile = 1.609344 km`.
pub const KM_PER_MILE: f32 = 1.609_344;
/// Exact conversion constant between US MPG and L/100km (`235.214583`).
pub const US_MPG_L100_FACTOR: f32 = 235.214_58;
/// Exact conversion constant between UK (Imperial) MPG and L/100km (`282.480936`).
pub const UK_MPG_L100_FACTOR: f32 = 282.480_93;

/// Sliding packet window length for `0x0107` instantaneous fuel economy (~3.3–4.4 s).
pub const INST_PULSE_WINDOW: usize = 4;
/// Fixed-capacity 15-minute Economy Skyline ring length.
pub const SKYLINE_BUCKET_COUNT: usize = 15;
/// Fixed-capacity Recent Drives history ring length.
pub const RECENT_DRIVES_MAX: usize = 6;
/// Number of Mazda3 Maintenance services tracked (`Oil`, `Tires`, `Scheduled`).
pub const MAINT_SERVICE_COUNT: usize = 3;
/// 12 V battery SOC threshold (`65.0%` = `650` tenths of a percent) below which i-ELOOP
/// `Charging12V` bypass displays the subtle 65% unlock threshold side ticks.
pub const BATT_SOC_CHARGING_12V_MAX_X10: u16 = 650;

/// Sub-state when the Mazda i-ELOOP Direct-Connect Bypass Relay (`0x0153`) routes alternator
/// power directly to the 12 V cabin bus around the EDLC capacitor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Direct12vSub {
    /// Normal warm direct-12 V operation (capacitor empty/resting, bypass relay closed).
    #[default]
    Normal,
    /// DC-DC converter offline / cold-soak standby (`DcdcCtlStrt == 0` or forced termination).
    DcDcStandby,
    /// Diesel DPF regeneration holding direct-12 V bypass active (`ISTOP_FLAG_DENY_DPF`).
    DpfRegen,
    /// Alternator/DC-DC holding 12 V battery recovery voltage cap (`DcdcSocChrgOver_U_Rq == 17`).
    Charging12V,
    /// High cabin electrical load (`>= 50 A`, or `>= 650 W` fallback) exceeding DC-DC capacity.
    HighLoad,
}

/// Authoritative 4-state i-ELOOP electrical topology derived from `0x0153` (`CAN 0x20A`) +
/// `0x0147`/`0x0149`/`0x0112`/`0x015B`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum IeloopElectricalState {
    /// Active deceleration regeneration (`ALT -> Cap` charging at up to 25 V).
    Regenerating,
    /// EDLC capacitor actively powering cabin 12 V loads via DC-DC (`Cap -> Cabin`, bypass open).
    CapacitorSupply,
    /// Alternator powering cabin 12 V bus directly via closed bypass relay (`ALT -> Cabin` arc).
    Direct12V(Direct12vSub),
    /// Ignition OFF/ACC or engine stopped (`0 RPM` / unobserved telemetry).
    #[default]
    EngineOff,
}

/// Fuel economy display unit honoring BCM `DistanceUnitMiles` + `0x0124` `fuel_unit_cfg`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FuelEconomyUnit {
    #[default]
    MpgUs,
    LPer100Km,
    KmPerL,
    MpgUk,
}

impl FuelEconomyUnit {
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::MpgUs | Self::MpgUk => "MPG",
            Self::LPer100Km => "L/100km",
            Self::KmPerL => "km/L",
        }
    }

    #[inline]
    pub const fn ribbon_max(self) -> f32 {
        match self {
            Self::MpgUs | Self::MpgUk => 60.0,
            Self::LPer100Km => 20.0,
            Self::KmPerL => 25.0,
        }
    }

    #[inline]
    pub const fn ticks(self) -> [&'static str; 3] {
        match self {
            Self::MpgUs | Self::MpgUk => ["0", "30", "60+"],
            Self::LPer100Km => ["0", "10", "20+"],
            Self::KmPerL => ["0", "12", "25+"],
        }
    }

    /// True when larger numbers mean better efficiency (`MPG` / `km/L`), false for `L/100km`.
    #[inline]
    pub const fn higher_is_better(self) -> bool {
        !matches!(self, Self::LPer100Km)
    }

    /// Convert canonical `L/100km` to this display unit (returns `None` for invalid/zero rates).
    #[inline]
    pub fn from_l_per_100km(self, l_per_100km: f32) -> Option<f32> {
        if !l_per_100km.is_finite() || l_per_100km <= 0.01 {
            return None;
        }
        Some(match self {
            Self::MpgUs => US_MPG_L100_FACTOR / l_per_100km,
            Self::MpgUk => UK_MPG_L100_FACTOR / l_per_100km,
            Self::KmPerL => 100.0 / l_per_100km,
            Self::LPer100Km => l_per_100km,
        })
    }

    /// Convert canonical `L/100km` for live instantaneous readout, capping MPG / km/L at Mazda's
    /// `99.9` instrument-cluster ceiling (`2.35 L/100km` floor in US MPG mode).
    #[inline]
    pub fn instant_from_l_per_100km(self, l_per_100km: f32) -> Option<f32> {
        let raw = self.from_l_per_100km(l_per_100km)?;
        Some(match self {
            Self::MpgUs | Self::MpgUk | Self::KmPerL => raw.min(99.9),
            Self::LPer100Km => raw.clamp(0.5, 60.0),
        })
    }
}

/// Active lower-stage view inside the `Economy` tab (`15-Min Skyline` vs `Recent Drives`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EconomyChartView {
    #[default]
    Skyline15Min,
    RecentDrives,
}

/// Rendered and interactive Economy tab mode shared as a single source of truth between
/// `KodoRenderer` and `KodoEngine` Commander/Touch focus routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EconomyDisplayMode {
    /// No live fuel-economy telemetry and no valid saved `recent_drives` (0 interactive actions).
    SereneEmpty,
    /// No live fuel-economy telemetry, with valid saved `recent_drives` (1 action: Reset at `action_idx = 1`).
    SavedOnly,
    /// Live fuel-economy telemetry present (2 actions: chart toggle at `action_idx = 0`, Reset at `action_idx = 1`).
    Live,
}
