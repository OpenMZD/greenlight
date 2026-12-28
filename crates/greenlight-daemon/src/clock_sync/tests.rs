// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for clock synchronization.

use super::rtc::days_from_civil;
use super::*;
use std::io;

/// Deterministic in-memory sink that never touches host `CLOCK_REALTIME` or `/dev/rtc0`.
#[derive(Debug, Default)]
struct MockClockSink {
    live: bool,
    sys_utc_ms: Option<i64>,
    sys_writes: Vec<i64>,
    rtc_writes: Vec<RtcTime>,
    fail_sys: bool,
    fail_rtc: bool,
}

impl MockClockSink {
    fn live_at(sys_utc_ms: i64) -> Self {
        Self {
            live: true,
            sys_utc_ms: Some(sys_utc_ms),
            sys_writes: Vec::new(),
            rtc_writes: Vec::new(),
            fail_sys: false,
            fail_rtc: false,
        }
    }
}

impl SystemClockSink for MockClockSink {
    fn is_hardware_live(&self) -> bool {
        self.live
    }

    fn current_system_utc_ms(&self) -> Option<i64> {
        self.sys_utc_ms
    }

    fn set_system_clock_utc_ms(&mut self, utc_ms: i64) -> io::Result<()> {
        if self.fail_sys {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "mock EPERM",
            ));
        }
        self.sys_utc_ms = Some(utc_ms);
        self.sys_writes.push(utc_ms);
        Ok(())
    }

    fn write_rtc_utc(&mut self, rtc: RtcTime) -> io::Result<()> {
        if self.fail_rtc {
            return Err(io::Error::new(io::ErrorKind::NotFound, "mock ENOENT"));
        }
        self.rtc_writes.push(rtc);
        Ok(())
    }
}

fn obs_hal(source: TimeSource, mono_ms: u64, utc_ms: i64) -> TimeObservation {
    TimeObservation {
        source,
        valid: true,
        observed_mono_ms: mono_ms,
        utc_ms: Some(utc_ms),
        utc_offset_min: None,
        dst_offset_min: None,
        uncertainty_ms: Some(50),
    }
}

fn obs_phone(
    source: TimeObservationSource,
    mono_ms: u64,
    utc_ms: i64,
    offset_min: Option<i16>,
) -> PhoneTimeObservation {
    PhoneTimeObservation {
        source,
        valid: true,
        observed_mono_ms: mono_ms,
        utc_ms: Some(utc_ms),
        utc_offset_min: offset_min,
        dst_offset_min: offset_min.map(|_| 0),
        uncertainty_ms: Some(100),
    }
}

#[test]
fn utc_ms_to_rtc_time_exact_leap_years_century_and_pre_1970_reject() {
    // 1970-01-01T00:00:00Z (Thursday, yday=0, tm_year=70)
    let epoch = utc_ms_to_rtc_time(0).unwrap();
    assert_eq!(
        epoch,
        RtcTime {
            tm_sec: 0,
            tm_min: 0,
            tm_hour: 0,
            tm_mday: 1,
            tm_mon: 0,
            tm_year: 70,
            tm_wday: 4,
            tm_yday: 0,
            tm_isdst: 0,
        }
    );

    // 2024-02-29T23:59:59.999Z (leap day, Thursday, yday=59)
    let leap_2024 = utc_ms_to_rtc_time(1_709_251_199_999).unwrap();
    assert_eq!(
        leap_2024,
        RtcTime {
            tm_sec: 59,
            tm_min: 59,
            tm_hour: 23,
            tm_mday: 29,
            tm_mon: 1,
            tm_year: 124,
            tm_wday: 4,
            tm_yday: 59,
            tm_isdst: 0,
        }
    );

    // 2026-03-01T00:00:00Z (non-leap year, Sunday, yday=59)
    let non_leap_2026 = utc_ms_to_rtc_time(1_772_323_200_000).unwrap();
    assert_eq!(
        non_leap_2026,
        RtcTime {
            tm_sec: 0,
            tm_min: 0,
            tm_hour: 0,
            tm_mday: 1,
            tm_mon: 2,
            tm_year: 126,
            tm_wday: 0,
            tm_yday: 59,
            tm_isdst: 0,
        }
    );

    // 2028-02-29T12:34:56Z (leap day, Tuesday, yday=59)
    let leap_2028 = utc_ms_to_rtc_time(1_835_440_496_000).unwrap();
    assert_eq!(
        leap_2028,
        RtcTime {
            tm_sec: 56,
            tm_min: 34,
            tm_hour: 12,
            tm_mday: 29,
            tm_mon: 1,
            tm_year: 128,
            tm_wday: 2,
            tm_yday: 59,
            tm_isdst: 0,
        }
    );

    // 2100-02-28T23:59:59Z -> +1s = 2100-03-01T00:00:00Z (century non-leap year! NO Feb 29)
    let feb28_2100_ms = days_from_civil(2100, 2, 28) * 86_400_000 + 86_399_000;
    let feb28_2100 = utc_ms_to_rtc_time(feb28_2100_ms).unwrap();
    assert_eq!(
        (
            feb28_2100.tm_year + 1900,
            feb28_2100.tm_mon + 1,
            feb28_2100.tm_mday,
            feb28_2100.tm_yday,
            feb28_2100.tm_wday
        ),
        (2100, 2, 28, 58, 0)
    );
    let mar1_2100 = utc_ms_to_rtc_time(feb28_2100_ms + 1_000).unwrap();
    assert_eq!(
        (
            mar1_2100.tm_year + 1900,
            mar1_2100.tm_mon + 1,
            mar1_2100.tm_mday,
            mar1_2100.tm_yday,
            mar1_2100.tm_wday
        ),
        (2100, 3, 1, 59, 1)
    );

    // 2400-02-29T00:00:00Z (400-year leap year)
    let leap_2400 = utc_ms_to_rtc_time(days_from_civil(2400, 2, 29) * 86_400_000).unwrap();
    assert_eq!(
        (
            leap_2400.tm_year + 1900,
            leap_2400.tm_mon + 1,
            leap_2400.tm_mday,
            leap_2400.tm_yday
        ),
        (2400, 2, 29, 59)
    );

    // Pre-1970 rejected fail-closed (`tm_year < 70` forbidden)
    assert_eq!(
        utc_ms_to_rtc_time(-1).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    assert_eq!(
        utc_ms_to_rtc_time(-86_400_000).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    assert_eq!(
        utc_ms_to_rtc_time(RTC_MAX_VALID_UTC_MS + 1)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
}

#[test]
fn priority_gnss_over_phone_iap2_over_airplay_over_rtc_and_excludes_vehicle_bus() {
    let base_utc: i64 = 1_765_315_200_000; // 2025-12-09T21:20:00Z
    let mut ctrl = ClockSyncController::with_sink(NoopSystemClockSink, DEFAULT_TIME_MAX_AGE_MS);

    // VehicleBus and Unknown are explicitly excluded from clock sync.
    assert!(!ctrl.on_hal_time_observation(
        obs_hal(TimeSource::VehicleBus, 1_000, base_utc),
        1_000,
        None
    ));
    assert!(!ctrl.on_hal_time_observation(
        obs_hal(TimeSource::Unknown, 1_000, base_utc),
        1_000,
        None
    ));
    assert_eq!(ctrl.select_best(1_000), None);

    // Sim < Rtc < Phone (AirPlay < iAP2) < Gnss.
    assert!(ctrl.on_hal_time_observation(
        obs_hal(TimeSource::Sim, 1_000, base_utc + 100),
        1_000,
        None
    ));
    assert_eq!(ctrl.select_best(1_000).unwrap().source, ClockSourceId::Sim);

    assert!(ctrl.on_hal_time_observation(
        obs_hal(TimeSource::Rtc, 1_000, base_utc + 200),
        1_000,
        None
    ));
    assert_eq!(ctrl.select_best(1_000).unwrap().source, ClockSourceId::Rtc);

    ctrl.on_phone_time_observation(
        obs_phone(
            TimeObservationSource::AirplayTimesync,
            1_000,
            base_utc + 300,
            None,
        ),
        1_000,
    );
    let sel_ap = ctrl.select_best(1_000).unwrap();
    assert_eq!(sel_ap.source, ClockSourceId::Phone);
    assert_eq!(sel_ap.projected_utc_ms, base_utc + 300);
    assert_eq!(
        ctrl.active_phone_transport(),
        Some(TimeObservationSource::AirplayTimesync)
    );

    // Fresh iAP2 beats AirPlay within Phone and carries timezone offset.
    ctrl.on_phone_time_observation(
        obs_phone(
            TimeObservationSource::Iap2DeviceTime,
            1_100,
            base_utc + 400,
            Some(-360),
        ),
        1_100,
    );
    let sel_iap2 = ctrl.select_best(1_200).unwrap();
    assert_eq!(sel_iap2.source, ClockSourceId::Phone);
    assert_eq!(sel_iap2.projected_utc_ms, base_utc + 500);
    assert_eq!(sel_iap2.utc_offset_min, Some(-360));
    assert_eq!(
        ctrl.active_phone_transport(),
        Some(TimeObservationSource::Iap2DeviceTime)
    );

    // GNSS beats Phone (and borrows timezone metadata from Phone!).
    assert!(ctrl.on_hal_time_observation(
        obs_hal(TimeSource::Gnss, 1_200, base_utc + 550),
        1_200,
        None
    ));
    let sel_gnss = ctrl.select_best(2_200).unwrap();
    assert_eq!(sel_gnss.source, ClockSourceId::Gnss);
    assert_eq!(sel_gnss.projected_utc_ms, base_utc + 1_550);
    assert_eq!(sel_gnss.utc_offset_min, Some(-360));

    // Monotonic forward projection works smoothly with zero host clock mutation.
    assert_eq!(
        ctrl.display_unix_secs(12_200),
        Some((base_utc + 11_550).div_euclid(1_000))
    );

    // Invalidating GNSS falls back to Phone (iAP2); invalidating iAP2 falls back to AirPlay!
    ctrl.on_hal_time_observation(
        TimeObservation::invalid(TimeSource::Gnss, 2_500),
        2_500,
        None,
    );
    assert_eq!(
        ctrl.select_best(2_500).unwrap().source,
        ClockSourceId::Phone
    );
    assert_eq!(
        ctrl.active_phone_transport(),
        Some(TimeObservationSource::Iap2DeviceTime)
    );

    ctrl.on_phone_time_observation(
        PhoneTimeObservation {
            source: TimeObservationSource::Iap2DeviceTime,
            valid: false,
            observed_mono_ms: 2_600,
            utc_ms: None,
            utc_offset_min: None,
            dst_offset_min: None,
            uncertainty_ms: None,
        },
        2_600,
    );
    let sel_fallback_ap = ctrl.select_best(2_600).unwrap();
    assert_eq!(sel_fallback_ap.source, ClockSourceId::Phone);
    assert_eq!(
        ctrl.active_phone_transport(),
        Some(TimeObservationSource::AirplayTimesync)
    );
    assert_eq!(sel_fallback_ap.projected_utc_ms, base_utc + 300 + 1_600);

    // `cprxd` disconnect clears ALL phone transports and falls back cleanly to RTC.
    ctrl.on_phone_disconnected(2_700);
    assert_eq!(ctrl.active_phone_transport(), None);
    assert_eq!(ctrl.select_best(2_700).unwrap().source, ClockSourceId::Rtc);
}

#[test]
fn phone_iap2_expiry_falls_back_automatically_to_fresher_airplay_sample() {
    let base_utc: i64 = 1_765_315_200_000;
    let mut ctrl = ClockSyncController::with_sink(NoopSystemClockSink, DEFAULT_TIME_MAX_AGE_MS);

    ctrl.on_phone_time_observation(
        obs_phone(
            TimeObservationSource::Iap2DeviceTime,
            10_000,
            base_utc,
            Some(-300),
        ),
        10_000,
    );
    ctrl.on_phone_time_observation(
        obs_phone(
            TimeObservationSource::AirplayTimesync,
            200_000,
            base_utc + 190_000,
            None,
        ),
        200_000,
    );
    assert_eq!(
        ctrl.active_phone_transport(),
        Some(TimeObservationSource::Iap2DeviceTime)
    );

    // At t=350_000: iAP2 age = 340_000 (> 300_000 expired), AirPlay age = 150_000 (still fresh!).
    let sel = ctrl.select_best(350_000).expect("airplay still fresh");
    assert_eq!(sel.source, ClockSourceId::Phone);
    assert_eq!(
        ctrl.active_phone_transport(),
        Some(TimeObservationSource::AirplayTimesync)
    );
    assert_eq!(sel.projected_utc_ms, base_utc + 340_000);
}

#[test]
fn hal_process_relative_mono_normalizes_against_state_shm_and_rejects_expired_replays() {
    let base_utc: i64 = 1_765_315_200_000;
    let mut ctrl = ClockSyncController::with_sink(NoopSystemClockSink, DEFAULT_TIME_MAX_AGE_MS);

    // Simulate host/CMU up for 6 days (`now_mono_ms = 518_400_000`), while `mzdd` / `mzd-vm`
    // started 1.5 s ago (`hal_mono_ms = 1_500`) and probed `/dev/rtc0` at boot (`obs_mono = 0`).
    let host_now = 518_400_000u64;
    assert!(ctrl.on_hal_time_observation(
        obs_hal(TimeSource::Rtc, 0, base_utc),
        host_now,
        Some(1_500)
    ));
    let sel = ctrl
        .select_best(host_now)
        .expect("normalized boot RTC fresh");
    assert_eq!(sel.source, ClockSourceId::Rtc);
    assert_eq!(sel.age_ms, 1_500);
    assert_eq!(sel.projected_utc_ms, base_utc + 1_500);

    // Replayed observation already past `max_age_ms` in `mzdd`'s clock domain is rejected cleanly.
    assert!(ctrl.on_hal_time_observation(
        obs_hal(TimeSource::Rtc, 0, base_utc),
        2_000,
        Some(400_000)
    ));
    assert_eq!(ctrl.select_best(2_000), None);
}

#[test]
fn system_clock_drift_threshold_rtc_loop_prevention_and_10min_rtc_cadence() {
    let base_utc: i64 = 1_765_315_200_000; // 2025-12-09T21:20:00Z
    // Boot with uninitialized 1970 system clock (invalid < 2020-01-01).
    let mut ctrl =
        ClockSyncController::with_sink(MockClockSink::live_at(5_000), DEFAULT_TIME_MAX_AGE_MS);

    // 1. Uninitialized 1970 RTC sample MUST be rejected (never steps clock to 1970).
    ctrl.on_hal_time_observation(obs_hal(TimeSource::Rtc, 1_000, 12_000), 1_000, None);
    let r0 = ctrl.sync_if_needed(1_000);
    assert_eq!(r0.selected, None);
    assert!(!r0.system_clock_stepped);
    assert!(ctrl.sink().sys_writes.is_empty());

    // 2. Valid RTC steps invalid CLOCK_REALTIME immediately, but NEVER writes `/dev/rtc0`!
    ctrl.on_hal_time_observation(obs_hal(TimeSource::Rtc, 2_000, base_utc), 2_000, None);
    let r1 = ctrl.sync_if_needed(2_000);
    assert!(r1.system_clock_stepped);
    assert!(!r1.rtc_written);
    assert_eq!(ctrl.sink().sys_writes, vec![base_utc]);
    assert!(ctrl.sink().rtc_writes.is_empty());

    // 3. Sim source also NEVER writes `/dev/rtc0`.
    ctrl.on_hal_time_observation(
        TimeObservation::invalid(TimeSource::Rtc, 2_500),
        2_500,
        None,
    );
    ctrl.on_hal_time_observation(obs_hal(TimeSource::Sim, 2_500, base_utc + 500), 2_500, None);
    let r_sim = ctrl.sync_if_needed(2_500);
    assert!(!r_sim.rtc_written);
    assert!(ctrl.sink().rtc_writes.is_empty());

    // 4. Drift < 2,000 ms (1,999 ms) does NOT step valid CLOCK_REALTIME, but initial external
    //    authoritative Phone lock DOES write `/dev/rtc0` once!
    ctrl.sink.sys_utc_ms = Some(base_utc + 1_000);
    ctrl.on_phone_time_observation(
        obs_phone(
            TimeObservationSource::Iap2DeviceTime,
            3_000,
            base_utc + 2_999, // drift = 1_999 ms < 2_000 ms
            Some(-360),
        ),
        3_000,
    );
    let r2 = ctrl.sync_if_needed(3_000);
    assert!(!r2.system_clock_stepped);
    assert!(r2.rtc_written);
    assert_eq!(ctrl.sink().sys_writes.len(), 1);
    assert_eq!(ctrl.sink().rtc_writes.len(), 1);

    // 5. GNSS upgrade with exact >= 2,000 ms drift steps CLOCK_REALTIME immediately (upgrade!),
    //    while `/dev/rtc0` respects step cooldown until >= 10 s after initial write.
    ctrl.on_hal_time_observation(
        obs_hal(TimeSource::Gnss, 4_000, base_utc + 5_000), // drift vs sys (base+1000) = 4_000 ms
        4_000,
        None,
    );
    let r3 = ctrl.sync_if_needed(4_000);
    assert!(r3.system_clock_stepped);
    assert!(!r3.rtc_written);
    assert_eq!(ctrl.sink().sys_writes.len(), 2);
    assert_eq!(ctrl.sink().rtc_writes.len(), 1);

    // 6. Steady GNSS with < 2 s drift does NOT spam `/dev/rtc0` before 10 minutes (600,000 ms).
    let t_9m = 3_000 + RTC_SYNC_CADENCE_MS - 1_000;
    ctrl.sink.sys_utc_ms = Some(base_utc + 2_999 + (t_9m - 3_000) as i64);
    ctrl.on_hal_time_observation(
        obs_hal(
            TimeSource::Gnss,
            t_9m,
            base_utc + 2_999 + (t_9m - 3_000) as i64,
        ),
        t_9m,
        None,
    );
    let r4 = ctrl.sync_if_needed(t_9m);
    assert!(!r4.system_clock_stepped);
    assert!(!r4.rtc_written);
    assert_eq!(ctrl.sink().rtc_writes.len(), 1);

    // 7. At exact 10-minute cadence, `/dev/rtc0` writes cleanly!
    let t_10m = 3_000 + RTC_SYNC_CADENCE_MS;
    ctrl.sink.sys_utc_ms = Some(base_utc + 2_999 + (t_10m - 3_000) as i64);
    ctrl.on_hal_time_observation(
        obs_hal(
            TimeSource::Gnss,
            t_10m,
            base_utc + 2_999 + (t_10m - 3_000) as i64,
        ),
        t_10m,
        None,
    );
    let r5 = ctrl.sync_if_needed(t_10m);
    assert!(!r5.system_clock_stepped);
    assert!(r5.rtc_written);
    assert_eq!(ctrl.sink().rtc_writes.len(), 2);
    assert_eq!(ctrl.rtc_sync_count(), 2);
    assert_eq!(ctrl.sys_sync_count(), 2);
}

#[test]
fn fail_loud_sink_errors_increment_counters_and_respect_backoff() {
    let base_utc: i64 = 1_765_315_200_000;
    let mut sink = MockClockSink::live_at(0);
    sink.fail_sys = true;
    sink.fail_rtc = true;
    let mut ctrl = ClockSyncController::with_sink(sink, DEFAULT_TIME_MAX_AGE_MS);

    ctrl.on_hal_time_observation(obs_hal(TimeSource::Gnss, 1_000, base_utc), 1_000, None);
    let r1 = ctrl.sync_if_needed(1_000);
    assert!(r1.system_clock_err);
    assert!(r1.rtc_err);
    assert_eq!(ctrl.sys_sync_errors(), 1);
    assert_eq!(ctrl.rtc_sync_errors(), 1);

    // Within backoff windows -> zero spam retries.
    let r2 = ctrl.sync_if_needed(5_000);
    assert!(!r2.system_clock_err);
    assert!(!r2.rtc_err);
    assert_eq!(ctrl.sys_sync_errors(), 1);
    assert_eq!(ctrl.rtc_sync_errors(), 1);

    // After 10 s sys backoff, sys retries (and succeeds once cleared); RTC still in 30 s backoff.
    ctrl.sink.fail_sys = false;
    let r3 = ctrl.sync_if_needed(11_000);
    assert!(r3.system_clock_stepped);
    assert!(!r3.rtc_written);
    assert!(!r3.rtc_err);
    assert_eq!(ctrl.sys_sync_count(), 1);

    // After 30 s RTC backoff, RTC retries and succeeds cleanly.
    ctrl.sink.fail_rtc = false;
    let r4 = ctrl.sync_if_needed(31_000);
    assert!(r4.rtc_written);
    assert!(!r4.rtc_err);
    assert_eq!(ctrl.rtc_sync_count(), 1);
}

#[test]
fn real_cmu_hardware_gate_blocks_macos_non_root_tests_and_simulators() {
    let prod = Path::new("/run/mzd");
    let tmp = Path::new("/tmp/mzd-vm-run");
    assert!(is_real_cmu_clock_sync_env_with(
        true, true, prod, None, None
    ));
    assert!(is_real_cmu_clock_sync_env_with(
        true,
        true,
        prod,
        Some(""),
        Some("/dev/dri/card1")
    ));
    assert!(!is_real_cmu_clock_sync_env_with(
        false, true, prod, None, None
    ));
    assert!(!is_real_cmu_clock_sync_env_with(
        true, false, prod, None, None
    ));
    assert!(!is_real_cmu_clock_sync_env_with(
        true, true, tmp, None, None
    ));
    assert!(!is_real_cmu_clock_sync_env_with(
        true,
        true,
        prod,
        Some("/tmp/sim.shm"),
        None
    ));
    assert!(!is_real_cmu_clock_sync_env_with(
        true,
        true,
        prod,
        None,
        Some("virtual:800x480")
    ));
    // Inside `#[cfg(test)]`, `for_runtime` MUST ALWAYS select non-mutating Noop sink.
    assert!(!ClockSyncController::for_runtime(prod).is_hardware_live());
}
