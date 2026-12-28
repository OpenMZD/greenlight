// SPDX-License-Identifier: GPL-3.0-or-later
//! Clock-sync constants, wire-level update structs, and source priority/range policy predicates.

use greenlight_carplay::TimeObservationSource;
use mzd_protocol::time_helper::{BestTimeSelection, ClockSample, ClockSourceId};

/// Default observation freshness TTL (`5 min`, matching `TimePolicyTracker::default()`).
pub const DEFAULT_TIME_MAX_AGE_MS: u64 = 300_000;

/// Minimum accepted UTC wall-clock timestamp (`2020-01-01T00:00:00Z`).
///
/// Rejects uninitialized / battery-disconnected SNVS RTC epochs (`1970-01-01`) so they never step
/// `CLOCK_REALTIME` backward or poison the UI clock.
pub const CLOCK_SYNC_MIN_VALID_UTC_MS: i64 = 1_577_836_800_000;

/// Maximum accepted UTC wall-clock timestamp (`9999-12-31T23:59:59.999Z`).
pub const CLOCK_SYNC_MAX_VALID_UTC_MS: i64 = 253_402_300_799_999;

/// Minimum drift between authoritative UTC and `CLOCK_REALTIME` required to step the system clock
/// when `CLOCK_REALTIME` is already valid (`>= 2020-01-01`).
pub const SYSTEM_CLOCK_STEP_THRESHOLD_MS: u64 = 2_000;

/// Minimum monotonic interval between steady `clock_settime()` calls or error retries.
pub const SYSTEM_CLOCK_MIN_INTERVAL_MS: u64 = 10_000;

/// Periodic `/dev/rtc0` write-back cadence (`10 min`) while an external authoritative source
/// (`Gnss` or `Phone`) remains locked.
pub const RTC_SYNC_CADENCE_MS: u64 = 600_000;

/// Drift threshold vs projected last `/dev/rtc0` write that triggers an early hardware RTC update.
pub const RTC_STEP_THRESHOLD_MS: u64 = 2_000;

/// Minimum monotonic interval between drift-triggered `/dev/rtc0` writes.
pub const RTC_STEP_MIN_INTERVAL_MS: u64 = 10_000;

/// Retry backoff after a failed `/dev/rtc0` write so missing/faulty RTC hardware does not spam logs.
pub const RTC_ERROR_BACKOFF_MS: u64 = 30_000;

/// Maximum tolerated forward skew on peer `CLOCK_MONOTONIC` timestamps before clamping to local
/// `now_mono_ms` (absorbs intra-frame scheduling jitter while preventing immortal future samples).
pub(super) const FUTURE_MONO_CLAMP_TOLERANCE_MS: u64 = 1_000;

/// Normalized phone-time observation forwarded from `cprxd` (`/run/cprxd/control.sock`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhoneTimeObservation {
    pub source: TimeObservationSource,
    pub valid: bool,
    pub observed_mono_ms: u64,
    pub utc_ms: Option<i64>,
    pub utc_offset_min: Option<i16>,
    pub dst_offset_min: Option<i16>,
    pub uncertainty_ms: Option<u32>,
}

/// Phone-time lifecycle update queued by `GuestSubsystems` for `ClockSyncController`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhoneTimeUpdate {
    Observation(PhoneTimeObservation),
    Disconnected,
}

/// Outcome of one [`super::ClockSyncController::sync_if_needed`] evaluation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClockSyncStepReport {
    pub selected: Option<BestTimeSelection>,
    pub system_clock_stepped: bool,
    pub rtc_written: bool,
    pub system_clock_err: bool,
    pub rtc_err: bool,
}

#[inline]
pub(super) const fn source_label(src: ClockSourceId) -> &'static str {
    match src {
        ClockSourceId::Gnss => "gnss",
        ClockSourceId::Phone => "phone",
        ClockSourceId::Rtc => "rtc",
        ClockSourceId::Sim => "sim",
        ClockSourceId::VehicleBus => "vehicle_bus",
        ClockSourceId::Manual => "manual",
        ClockSourceId::Unknown => "unknown",
        ClockSourceId::Custom(_) => "custom",
    }
}

#[inline]
pub(super) const fn phone_transport_label(src: TimeObservationSource) -> &'static str {
    match src {
        TimeObservationSource::Iap2DeviceTime => "iap2_device_time",
        TimeObservationSource::AirplayTimesync => "airplay_timesync",
    }
}

#[inline]
pub(super) const fn source_rank(src: ClockSourceId) -> u8 {
    match src {
        ClockSourceId::Gnss => 0,
        ClockSourceId::Phone => 1,
        ClockSourceId::Rtc => 2,
        ClockSourceId::Sim => 3,
        _ => u8::MAX,
    }
}

#[inline]
pub(super) const fn source_writes_hardware_rtc(src: ClockSourceId) -> bool {
    matches!(src, ClockSourceId::Gnss | ClockSourceId::Phone)
}

#[inline]
pub(super) const fn is_plausible_wall_utc_ms(utc_ms: i64) -> bool {
    utc_ms >= CLOCK_SYNC_MIN_VALID_UTC_MS && utc_ms <= CLOCK_SYNC_MAX_VALID_UTC_MS
}

#[inline]
pub(super) const fn invalid_sample(source: ClockSourceId, observed_mono_ms: u64) -> ClockSample {
    ClockSample {
        source,
        valid: false,
        observed_mono_ms,
        utc_ms: None,
        utc_offset_min: None,
        dst_offset_min: None,
        uncertainty_ms: None,
    }
}
