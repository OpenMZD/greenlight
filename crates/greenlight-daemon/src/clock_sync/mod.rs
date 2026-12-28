// SPDX-License-Identifier: GPL-3.0-or-later
//! Stock-parity standard Linux clock synchronization (`CLOCK_REALTIME` + `/dev/rtc0`).
//!
//! Combines Layer-1 hardware time observations (`HalEvent::TimeObservation`: GNSS, hardware RTC,
//! simulator) with Layer-2 CarPlay phone time (`ContinuityEvent::TimeObservation`: iAP2
//! `DeviceTimeUpdate` and AirPlay timing sync) using `mzd_protocol::time_helper::TimePolicyTracker`.
//!
//! Design invariants:
//! - Strictly monotonic (`CLOCK_MONOTONIC` ms) for all age, forward projection, and rate-limit
//!   math — completely immune to `CLOCK_REALTIME` steps.
//! - Normalizes `mzdd` / `mzd-vm` process-relative `observed_mono_ms` against `state.shm.mono_ms`
//!   into `greenlightd`'s `CLOCK_MONOTONIC` epoch before inserting into `TimePolicyTracker`.
//! - Priority order: `Gnss > Phone (Iap2DeviceTime > AirplayTimesync) > Rtc > Sim`.
//!   `TimeSource::VehicleBus` and `TimeSource::Unknown` are explicitly excluded.
//! - Hardware mutations (`clock_settime(2)` + `/dev/rtc0` `RTC_SET_TIME`) are enabled **only** on
//!   real Linux CMU hardware (`target_os = "linux"`, `!test`, `geteuid() == 0`, default
//!   `/run/mzd` runtime dir, no `MZD_SIM_DISPLAY_SHM`, non-virtual DRM device). Desktop sim,
//!   `mzd-vm`, CI runners, and tests never mutate host `CLOCK_REALTIME` or `/dev/rtc0`.
//! - Hardware `/dev/rtc0` write-back runs strictly for external authoritative sources (`Gnss` or
//!   `Phone`), never looping `Rtc -> Rtc` or `Sim -> Rtc`.

mod policy;
mod rtc;

pub use policy::{
    CLOCK_SYNC_MAX_VALID_UTC_MS, CLOCK_SYNC_MIN_VALID_UTC_MS, ClockSyncStepReport,
    DEFAULT_TIME_MAX_AGE_MS, PhoneTimeObservation, PhoneTimeUpdate, RTC_ERROR_BACKOFF_MS,
    RTC_STEP_MIN_INTERVAL_MS, RTC_STEP_THRESHOLD_MS, RTC_SYNC_CADENCE_MS,
    SYSTEM_CLOCK_MIN_INTERVAL_MS, SYSTEM_CLOCK_STEP_THRESHOLD_MS,
};
pub use rtc::{
    LinuxSystemClockSink, NoopSystemClockSink, RTC_MAX_VALID_UTC_MS, RTC_MIN_VALID_UTC_MS,
    RTC0_DEV_PATH, RtcTime, RuntimeClockSink, SystemClockSink, current_system_time_utc_ms,
    is_real_cmu_clock_sync_env, is_real_cmu_clock_sync_env_with, utc_ms_to_rtc_time,
};

use greenlight_carplay::TimeObservationSource;
use mzd_protocol::time_helper::{BestTimeSelection, ClockSample, ClockSourceId, TimePolicyTracker};
use mzd_protocol::{TimeObservation, TimeSource};
use policy::{
    FUTURE_MONO_CLAMP_TOLERANCE_MS, invalid_sample, is_plausible_wall_utc_ms,
    phone_transport_label, source_label, source_rank, source_writes_hardware_rtc,
};
use std::path::Path;

/// Deterministic Layer-2 clock synchronization controller built directly on
/// [`mzd_protocol::time_helper::TimePolicyTracker`].
pub struct ClockSyncController<S: SystemClockSink> {
    tracker: TimePolicyTracker,
    max_age_ms: u64,
    phone_iap2: Option<ClockSample>,
    phone_airplay: Option<ClockSample>,
    active_phone_transport: Option<TimeObservationSource>,
    sink: S,
    last_selected_source: Option<ClockSourceId>,
    last_selected_phone_transport: Option<TimeObservationSource>,
    last_sys_attempt_mono_ms: Option<u64>,
    last_sys_attempt_failed: bool,
    last_sys_sync_source: Option<ClockSourceId>,
    last_rtc_attempt_mono_ms: Option<u64>,
    last_rtc_attempt_failed: bool,
    last_rtc_ok: Option<(u64, i64)>,
    sys_sync_count: u64,
    sys_sync_errors: u64,
    rtc_sync_count: u64,
    rtc_sync_errors: u64,
}

impl ClockSyncController<RuntimeClockSink> {
    /// Construct a runtime controller for `run_dir` — arms live Linux `CLOCK_REALTIME` /
    /// `/dev/rtc0` writes strictly on real CMU hardware, and uses [`NoopSystemClockSink`]
    /// everywhere else.
    pub fn for_runtime(run_dir: &Path) -> Self {
        let sink = if is_real_cmu_clock_sync_env(run_dir) {
            RuntimeClockSink::Linux(LinuxSystemClockSink)
        } else {
            RuntimeClockSink::Noop(NoopSystemClockSink)
        };
        Self::with_sink(sink, DEFAULT_TIME_MAX_AGE_MS)
    }
}

impl<S: SystemClockSink> ClockSyncController<S> {
    /// Construct a controller with an explicit [`SystemClockSink`] and observation TTL.
    pub fn with_sink(sink: S, max_age_ms: u64) -> Self {
        let priority = vec![
            ClockSourceId::Gnss,
            ClockSourceId::Phone,
            ClockSourceId::Rtc,
            ClockSourceId::Sim,
        ];
        Self {
            tracker: TimePolicyTracker::new(priority, max_age_ms),
            max_age_ms,
            phone_iap2: None,
            phone_airplay: None,
            active_phone_transport: None,
            sink,
            last_selected_source: None,
            last_selected_phone_transport: None,
            last_sys_attempt_mono_ms: None,
            last_sys_attempt_failed: false,
            last_sys_sync_source: None,
            last_rtc_attempt_mono_ms: None,
            last_rtc_attempt_failed: false,
            last_rtc_ok: None,
            sys_sync_count: 0,
            sys_sync_errors: 0,
            rtc_sync_count: 0,
            rtc_sync_errors: 0,
        }
    }

    #[inline]
    pub fn is_hardware_live(&self) -> bool {
        self.sink.is_hardware_live()
    }

    #[inline]
    pub fn sink(&self) -> &S {
        &self.sink
    }

    #[inline]
    pub const fn sys_sync_count(&self) -> u64 {
        self.sys_sync_count
    }

    #[inline]
    pub const fn sys_sync_errors(&self) -> u64 {
        self.sys_sync_errors
    }

    #[inline]
    pub const fn rtc_sync_count(&self) -> u64 {
        self.rtc_sync_count
    }

    #[inline]
    pub const fn rtc_sync_errors(&self) -> u64 {
        self.rtc_sync_errors
    }

    #[inline]
    pub const fn active_phone_transport(&self) -> Option<TimeObservationSource> {
        self.active_phone_transport
    }

    #[inline]
    fn is_sample_fresh(&self, sample: &ClockSample, now_mono_ms: u64) -> bool {
        sample.valid
            && sample.utc_ms.is_some()
            && (self.max_age_ms == 0 || sample.age_ms(now_mono_ms) <= self.max_age_ms)
    }

    fn refresh_phone_slot(&mut self, now_mono_ms: u64) {
        if let Some(sample) = self.phone_iap2
            && self.is_sample_fresh(&sample, now_mono_ms)
        {
            self.active_phone_transport = Some(TimeObservationSource::Iap2DeviceTime);
            self.tracker.update(sample);
            return;
        }
        if let Some(sample) = self.phone_airplay
            && self.is_sample_fresh(&sample, now_mono_ms)
        {
            self.active_phone_transport = Some(TimeObservationSource::AirplayTimesync);
            self.tracker.update(sample);
            return;
        }
        self.active_phone_transport = None;
        self.tracker
            .update(invalid_sample(ClockSourceId::Phone, now_mono_ms));
    }

    /// Ingest a Layer-1 `HalEvent::TimeObservation` from `mzdd` / `mzd-vm`.
    ///
    /// - Explicitly ignores `TimeSource::VehicleBus` and `TimeSource::Unknown`.
    /// - When `hal_mono_ms` (`state.shm.mono_ms`) is provided, translates `mzdd`'s process-uptime
    ///   `observed_mono_ms` into `greenlightd`'s `CLOCK_MONOTONIC` domain (`now_mono_ms`) so
    ///   projection and freshness TTL stay exact across daemons and simulators.
    /// - Returns `true` if the observation affected tracked clock state.
    pub fn on_hal_time_observation(
        &mut self,
        obs: TimeObservation,
        now_mono_ms: u64,
        hal_mono_ms: Option<u64>,
    ) -> bool {
        let source = match obs.source {
            TimeSource::Gnss => ClockSourceId::Gnss,
            TimeSource::Rtc => ClockSourceId::Rtc,
            TimeSource::Sim => ClockSourceId::Sim,
            TimeSource::VehicleBus | TimeSource::Unknown => return false,
        };

        let Some(utc_ms) = obs.utc_ms.filter(|_| obs.valid) else {
            self.tracker.update(invalid_sample(source, now_mono_ms));
            return true;
        };

        if !is_plausible_wall_utc_ms(utc_ms) {
            gl_warn!(
                "GREENLIGHT_CLOCK_SYNC_REJECT: source={} utc_ms={utc_ms} reason=out_of_range",
                source_label(source)
            );
            self.tracker.update(invalid_sample(source, now_mono_ms));
            return true;
        }

        let Some((normalized_mono_ms, adjusted_utc_ms)) =
            self.normalize_hal_sample_time(obs.observed_mono_ms, utc_ms, now_mono_ms, hal_mono_ms)
        else {
            self.tracker.update(invalid_sample(source, now_mono_ms));
            return true;
        };

        self.tracker.update(ClockSample {
            source,
            valid: true,
            observed_mono_ms: normalized_mono_ms,
            utc_ms: Some(adjusted_utc_ms),
            utc_offset_min: obs.utc_offset_min,
            dst_offset_min: obs.dst_offset_min,
            uncertainty_ms: obs.uncertainty_ms,
        });
        true
    }

    fn normalize_hal_sample_time(
        &self,
        observed_mono_ms: u64,
        utc_ms: i64,
        now_mono_ms: u64,
        hal_mono_ms: Option<u64>,
    ) -> Option<(u64, i64)> {
        match hal_mono_ms {
            Some(hal_now) => {
                let obs_age_ms = hal_now.saturating_sub(observed_mono_ms);
                if self.max_age_ms > 0 && obs_age_ms > self.max_age_ms {
                    return None;
                }
                if obs_age_ms <= now_mono_ms {
                    Some((now_mono_ms - obs_age_ms, utc_ms))
                } else {
                    let carry_ms = obs_age_ms - now_mono_ms;
                    let carried = i64::try_from(carry_ms)
                        .ok()
                        .and_then(|dt| utc_ms.checked_add(dt))
                        .filter(|v| is_plausible_wall_utc_ms(*v))?;
                    Some((0, carried))
                }
            }
            None => {
                let clamped_mono = if observed_mono_ms
                    > now_mono_ms.saturating_add(FUTURE_MONO_CLAMP_TOLERANCE_MS)
                {
                    now_mono_ms
                } else {
                    observed_mono_ms
                };
                let obs_age_ms = now_mono_ms.saturating_sub(clamped_mono);
                if self.max_age_ms > 0 && obs_age_ms > self.max_age_ms {
                    return None;
                }
                Some((clamped_mono, utc_ms))
            }
        }
    }

    /// Ingest a Layer-2 `ContinuityEvent::TimeObservation` from `cprxd`.
    ///
    /// Both `Iap2DeviceTime` and `AirplayTimesync` share `ClockSourceId::Phone` with
    /// `Iap2DeviceTime` preferred whenever both are fresh. Invalidating one transport cleanly falls
    /// back to the other if still fresh.
    pub fn on_phone_time_observation(&mut self, obs: PhoneTimeObservation, now_mono_ms: u64) {
        let slot = match obs.source {
            TimeObservationSource::Iap2DeviceTime => &mut self.phone_iap2,
            TimeObservationSource::AirplayTimesync => &mut self.phone_airplay,
        };

        let Some(utc_ms) = obs.utc_ms.filter(|_| obs.valid) else {
            *slot = None;
            self.refresh_phone_slot(now_mono_ms);
            return;
        };

        if !is_plausible_wall_utc_ms(utc_ms) {
            gl_warn!(
                "GREENLIGHT_CLOCK_SYNC_REJECT: source=phone transport={} utc_ms={utc_ms} reason=out_of_range",
                phone_transport_label(obs.source)
            );
            *slot = None;
            self.refresh_phone_slot(now_mono_ms);
            return;
        }

        let clamped_mono =
            if obs.observed_mono_ms > now_mono_ms.saturating_add(FUTURE_MONO_CLAMP_TOLERANCE_MS) {
                now_mono_ms
            } else {
                obs.observed_mono_ms
            };
        let obs_age_ms = now_mono_ms.saturating_sub(clamped_mono);
        if self.max_age_ms > 0 && obs_age_ms > self.max_age_ms {
            *slot = None;
            self.refresh_phone_slot(now_mono_ms);
            return;
        }

        *slot = Some(ClockSample {
            source: ClockSourceId::Phone,
            valid: true,
            observed_mono_ms: clamped_mono,
            utc_ms: Some(utc_ms),
            utc_offset_min: obs.utc_offset_min,
            dst_offset_min: obs.dst_offset_min,
            uncertainty_ms: obs.uncertainty_ms,
        });
        self.refresh_phone_slot(now_mono_ms);
    }

    /// Clear all cached phone-time transports on CarPlay session disconnect or `cprxd` socket EOF.
    pub fn on_phone_disconnected(&mut self, now_mono_ms: u64) {
        self.phone_iap2 = None;
        self.phone_airplay = None;
        self.refresh_phone_slot(now_mono_ms);
    }

    /// Select the highest-priority valid fresh time source projected to `now_mono_ms`.
    pub fn select_best(&mut self, now_mono_ms: u64) -> Option<BestTimeSelection> {
        self.refresh_phone_slot(now_mono_ms);
        let sel = self.tracker.select_best(now_mono_ms)?;
        is_plausible_wall_utc_ms(sel.projected_utc_ms).then_some(sel)
    }

    /// Return projected Unix UTC seconds for the 1 Hz UI clock display if an authoritative fresh
    /// observation is active (falls back to `SystemTime::now()` in the caller when `None`).
    pub fn display_unix_secs(&mut self, now_mono_ms: u64) -> Option<i64> {
        self.select_best(now_mono_ms)
            .map(|sel| sel.projected_utc_ms.div_euclid(1_000))
    }

    /// Evaluate current best time, log source transitions, and (when running on live Linux CMU
    /// hardware) step `CLOCK_REALTIME` and/or write `/dev/rtc0` according to Stock-parity policy.
    pub fn sync_if_needed(&mut self, now_mono_ms: u64) -> ClockSyncStepReport {
        let mut report = ClockSyncStepReport::default();
        let Some(sel) = self.select_best(now_mono_ms) else {
            if self.last_selected_source.take().is_some() {
                self.last_selected_phone_transport = None;
                gl_log!(
                    "GREENLIGHT_CLOCK_SYNC: state=cleared hw_sink={}",
                    self.sink.is_hardware_live()
                );
            }
            return report;
        };
        report.selected = Some(sel);
        self.log_selection_transition(sel);

        if !self.sink.is_hardware_live() {
            return report;
        }

        self.maybe_step_system_clock(sel, now_mono_ms, &mut report);
        self.maybe_write_hardware_rtc(sel, now_mono_ms, &mut report);
        report
    }

    fn log_selection_transition(&mut self, sel: BestTimeSelection) {
        let cur_phone_transport = (sel.source == ClockSourceId::Phone)
            .then_some(self.active_phone_transport)
            .flatten();
        if self.last_selected_source == Some(sel.source)
            && self.last_selected_phone_transport == cur_phone_transport
        {
            return;
        }
        self.last_selected_source = Some(sel.source);
        self.last_selected_phone_transport = cur_phone_transport;
        if let Some(tr) = cur_phone_transport {
            gl_log!(
                "GREENLIGHT_CLOCK_SYNC: state=selected source={} transport={} utc_ms={} age_ms={} hw_sink={}",
                source_label(sel.source),
                phone_transport_label(tr),
                sel.projected_utc_ms,
                sel.age_ms,
                self.sink.is_hardware_live()
            );
        } else {
            gl_log!(
                "GREENLIGHT_CLOCK_SYNC: state=selected source={} utc_ms={} age_ms={} hw_sink={}",
                source_label(sel.source),
                sel.projected_utc_ms,
                sel.age_ms,
                self.sink.is_hardware_live()
            );
        }
    }

    /// Synchronize Linux `CLOCK_REALTIME` via `clock_settime(2)` when invalid or drifted.
    fn maybe_step_system_clock(
        &mut self,
        sel: BestTimeSelection,
        now_mono_ms: u64,
        report: &mut ClockSyncStepReport,
    ) {
        let sys_utc_ms = self.sink.current_system_utc_ms();
        let sys_invalid = sys_utc_ms.is_none_or(|cur| cur < CLOCK_SYNC_MIN_VALID_UTC_MS);
        let drift_ms = sys_utc_ms
            .map(|cur| sel.projected_utc_ms.abs_diff(cur))
            .unwrap_or(u64::MAX);
        if !sys_invalid && drift_ms < SYSTEM_CLOCK_STEP_THRESHOLD_MS {
            return;
        }
        let source_upgraded = !self.last_sys_attempt_failed
            && self
                .last_sys_sync_source
                .is_some_and(|prev| source_rank(sel.source) < source_rank(prev));
        let sys_rate_ok = self.last_sys_attempt_mono_ms.is_none_or(|last| {
            source_upgraded || now_mono_ms.saturating_sub(last) >= SYSTEM_CLOCK_MIN_INTERVAL_MS
        });
        if !sys_rate_ok {
            return;
        }
        self.last_sys_attempt_mono_ms = Some(now_mono_ms);
        match self.sink.set_system_clock_utc_ms(sel.projected_utc_ms) {
            Ok(()) => {
                self.last_sys_attempt_failed = false;
                self.last_sys_sync_source = Some(sel.source);
                self.sys_sync_count = self.sys_sync_count.saturating_add(1);
                report.system_clock_stepped = true;
                gl_log!(
                    "GREENLIGHT_CLOCK_SYNC: action=set_system_clock source={} utc_ms={} drift_ms={} sys_invalid={}",
                    source_label(sel.source),
                    sel.projected_utc_ms,
                    drift_ms,
                    sys_invalid
                );
            }
            Err(e) => {
                self.last_sys_attempt_failed = true;
                self.sys_sync_errors = self.sys_sync_errors.saturating_add(1);
                report.system_clock_err = true;
                gl_warn!(
                    "GREENLIGHT_CLOCK_SYNC_ERR: action=set_system_clock source={} utc_ms={} err={e}",
                    source_label(sel.source),
                    sel.projected_utc_ms
                );
            }
        }
    }

    /// Write back hardware `/dev/rtc0` (`RTC_SET_TIME`) strictly for external authoritative
    /// sources (`Gnss` or `Phone`) — NEVER looping `Rtc -> Rtc` or `Sim -> Rtc`.
    fn maybe_write_hardware_rtc(
        &mut self,
        sel: BestTimeSelection,
        now_mono_ms: u64,
        report: &mut ClockSyncStepReport,
    ) {
        if !source_writes_hardware_rtc(sel.source) {
            return;
        }
        let rtc_backoff_ok = !self.last_rtc_attempt_failed
            || self
                .last_rtc_attempt_mono_ms
                .is_none_or(|last| now_mono_ms.saturating_sub(last) >= RTC_ERROR_BACKOFF_MS);
        if !rtc_backoff_ok {
            return;
        }
        let Some(reason) = self.rtc_write_reason(sel.projected_utc_ms, now_mono_ms) else {
            return;
        };
        self.last_rtc_attempt_mono_ms = Some(now_mono_ms);
        match utc_ms_to_rtc_time(sel.projected_utc_ms)
            .and_then(|rtc| self.sink.write_rtc_utc(rtc).map(|()| rtc))
        {
            Ok(rtc) => {
                self.last_rtc_attempt_failed = false;
                self.last_rtc_ok = Some((now_mono_ms, sel.projected_utc_ms));
                self.rtc_sync_count = self.rtc_sync_count.saturating_add(1);
                report.rtc_written = true;
                gl_log!(
                    "GREENLIGHT_CLOCK_SYNC: action=rtc_write reason={reason} source={} utc_ms={} rtc={:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
                    source_label(sel.source),
                    sel.projected_utc_ms,
                    rtc.tm_year + 1900,
                    rtc.tm_mon + 1,
                    rtc.tm_mday,
                    rtc.tm_hour,
                    rtc.tm_min,
                    rtc.tm_sec
                );
            }
            Err(e) => {
                self.last_rtc_attempt_failed = true;
                self.rtc_sync_errors = self.rtc_sync_errors.saturating_add(1);
                report.rtc_err = true;
                gl_warn!(
                    "GREENLIGHT_RTC_SYNC_ERR: reason={reason} source={} utc_ms={} err={e}",
                    source_label(sel.source),
                    sel.projected_utc_ms
                );
            }
        }
    }

    fn rtc_write_reason(&self, projected_utc_ms: i64, now_mono_ms: u64) -> Option<&'static str> {
        let Some((last_ok_mono, last_ok_utc)) = self.last_rtc_ok else {
            return Some("initial_lock");
        };
        let elapsed_ms = now_mono_ms.saturating_sub(last_ok_mono);
        let expected_rtc_utc = i64::try_from(elapsed_ms)
            .ok()
            .and_then(|dt| last_ok_utc.checked_add(dt));
        let rtc_drift_ms = expected_rtc_utc
            .map(|exp| projected_utc_ms.abs_diff(exp))
            .unwrap_or(u64::MAX);
        if elapsed_ms >= RTC_SYNC_CADENCE_MS {
            Some("periodic_10m")
        } else if rtc_drift_ms >= RTC_STEP_THRESHOLD_MS
            && self
                .last_rtc_attempt_mono_ms
                .is_none_or(|last| now_mono_ms.saturating_sub(last) >= RTC_STEP_MIN_INTERVAL_MS)
        {
            Some("step_2s")
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests;
