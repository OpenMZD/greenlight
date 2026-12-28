//! Zero-allocation Vehicle Warnings catalog, state aggregation, and Critical modal deduplication.
//!
//! Aggregates read-only vehicle telltales strictly gated by source `valid_mask` across:
//! - `HalEvent::VehicleWarnings` (`0x0022`): all 29 verified `mzd_protocol::WARN_*` bits across
//!   the 5 disjoint source frames (`WARN_SRC_0157 | 0106 | 0143 | 0102 | 0158`), with HEV
//!   `WARN_TPMS` distinguishing low tire pressure (`tpms_state_raw == 0 | 1`) from TPMS system
//!   malfunction (`tpms_state_raw in 2..=5`).
//! - `HalEvent::SafetyAndAdas` (`0x001B`): all 7 `ADAS_FAULT_*` bits strictly gated by their
//!   owning source group (`SAFETY_VALID_SCBS`, `SAFETY_VALID_SMARTBRAKE`, `SAFETY_VALID_CCM`)
//!   plus non-HEV `0x0120` indirect TPMS (`SAFETY_VALID_TPMS`: `tpms_display`, `tpms_lamp`,
//!   `tpms_buzzer`).
//! - `HalEvent::BodyLightingWipers` (`0x001A`): 3 strictly non-overlapping fault indicators
//!   (`brake_fluid_level`, `washer_fluid_level`, `EXT_LAMP_HEADLIGHT_FAULT`) — zero duplication
//!   with `0x0022` oil pressure, TPMS, or MIL telltales.
//!
//! All copy is 100% original clean-room wording sized to render crisply on 800×480 automotive glass.

mod catalog;
mod evaluator;

pub use catalog::WARNING_CATALOG;
pub use evaluator::{
    active_critical_mask, build_active_warnings_snapshot, clamp_warnings_list_window,
    compute_active_warning_mask, first_unacked_critical,
};

/// Maximum capacity of the zero-allocation active warnings snapshot (`>= 40` catalog entries).
pub const MAX_ACTIVE_WARNINGS: usize = 40;

/// Total number of distinct warnings in [`WARNING_CATALOG`].
pub const WARNING_CATALOG_LEN: usize = 40;

/// Deterministic severity tier for a vehicle warning (`Critical < Caution < Info`).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WarningSeverity {
    /// Immediate safety or engine-damage threat (crimson `#F87171`; triggers Pass-3 modal on rising edge).
    Critical = 0,
    /// Service or system-fault caution (amber `#F59E0B`; quiet Maintenance badge only, zero modal/toast).
    Caution = 1,
    /// Informational notice (sky/ice `#7DD3FC`; quiet Maintenance badge only, zero modal/toast).
    Info = 2,
}

impl WarningSeverity {
    /// Short uppercase right-column severity label in the Warnings List.
    #[inline]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Critical => "CRITICAL",
            Self::Caution => "CAUTION",
            Self::Info => "INFO",
        }
    }
}

/// Procedural vector telltale icon category rendered without raster assets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WarningIconKind {
    Oil,
    GlowPlug,
    Coolant,
    Battery,
    Brake,
    Engine,
    Tpms,
    Fuel,
    Adas,
    Snowflake,
    Washer,
    WarningTriangle,
}

/// Stable identifier for every mapped vehicle warning across `0x0022`, `0x001B`, and `0x001A`.
///
/// Discriminants (`0..40`) match exact priority index in [`WARNING_CATALOG`] and bit position in
/// `u64` active/acknowledgment bitsets.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WarningId {
    // ── Critical (0..9) ─────────────────────────────────────────────────────
    OilPressure = 0,
    BrakeFluidLow = 1,
    EpbRed = 2,
    CoolantTempHigh = 3,
    BrakeSwitchFail = 4,
    RegenBrakeFail = 5,
    BatteryCharging = 6,
    ActiveBonnet = 7,
    EngineOverRev = 8,

    // ── Caution (9..36) ─────────────────────────────────────────────────────
    Tpms = 9,
    TpmsMalfunction = 10,
    CheckEngine = 11,
    ElectronicThrottle = 12,
    EpbMalfunction = 13,
    BrakeBoosterVacuum = 14,
    OilLevel = 15,
    OilLevelPowertrain = 16,
    OilPressureSolenoid = 17,
    OilDeteriorate = 18,
    LowFuel = 19,
    BatteryManagement = 20,
    AwdSystem = 21,
    RunFlatTire = 22,
    ParticulateFilter = 23,
    FuelFilter = 24,
    FuelSediment = 25,
    FuelCapOff = 26,
    AdasPreCollisionFault = 27,
    AdasScbsUnavailable = 28,
    AdasScbsBlocked = 29,
    AdasRadarBlocked = 30,
    AdasCameraOvertemp = 31,
    AdasCruiseFault = 32,
    AdasDistanceFault = 33,
    HeadlightFault = 34,
    GlobalConfig = 35,

    // ── Info (36..40) ───────────────────────────────────────────────────────
    FreezeIce = 36,
    WasherFluidLow = 37,
    GlowPlug = 38,
    AfterRunCooling = 39,
}

impl WarningId {
    /// Stable priority index (`0..40`) into [`WARNING_CATALOG`].
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Single-bit mask for `u64` active & acknowledgment bitsets.
    #[inline]
    pub const fn bit(self) -> u64 {
        1u64 << (self as u8)
    }

    /// Static clean-room catalog entry for this warning.
    #[inline]
    pub const fn spec(self) -> &'static WarningSpec {
        &WARNING_CATALOG[self.index()]
    }

    /// Severity tier of this warning.
    #[inline]
    pub const fn severity(self) -> WarningSeverity {
        self.spec().severity
    }

    /// True iff this warning is `WarningSeverity::Critical`.
    #[inline]
    pub const fn is_critical(self) -> bool {
        matches!(self.severity(), WarningSeverity::Critical)
    }
}

/// Static metadata and clean-room driver guidance for one [`WarningId`].
#[derive(Debug, Clone, Copy)]
pub struct WarningSpec {
    pub id: WarningId,
    pub severity: WarningSeverity,
    pub icon: WarningIconKind,
    pub title: &'static str,
    pub action: &'static str,
    pub guidance: &'static str,
    pub subsystem: &'static str,
    pub eyebrow: &'static str,
}

/// Fixed-capacity, zero-allocation frame snapshot of active vehicle warnings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveWarningsSnapshot {
    pub ids: [WarningId; MAX_ACTIVE_WARNINGS],
    pub len: u8,
    pub active_mask: u64,
    pub highest_severity: Option<WarningSeverity>,
    pub list_idx: usize,
    pub list_scroll_top: usize,
    pub detail_id: Option<WarningId>,
}

impl Default for ActiveWarningsSnapshot {
    fn default() -> Self {
        Self {
            ids: [WarningId::OilPressure; MAX_ACTIVE_WARNINGS],
            len: 0,
            active_mask: 0,
            highest_severity: None,
            list_idx: 0,
            list_scroll_top: 0,
            detail_id: None,
        }
    }
}

impl ActiveWarningsSnapshot {
    /// Active warning IDs sorted deterministically (`Critical` -> `Caution` -> `Info`).
    #[inline]
    pub fn as_slice(&self) -> &[WarningId] {
        &self.ids[..(self.len as usize).min(MAX_ACTIVE_WARNINGS)]
    }

    #[inline]
    pub const fn count(&self) -> usize {
        self.len as usize
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn contains(&self, id: WarningId) -> bool {
        (self.active_mask & id.bit()) != 0
    }

    #[inline]
    pub fn position(&self, id: WarningId) -> Option<usize> {
        self.as_slice().iter().position(|&w| w == id)
    }

    #[inline]
    pub fn top_warning(&self) -> Option<WarningId> {
        self.as_slice().first().copied()
    }
}
