// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic indoor bench mock GNSS generator (strictly opt-in via `GREENLIGHT_BENCH_GPS=1`).

use super::{GnssFix, GnssFixQuality};
use serde::{Deserialize, Serialize};

/// Environment variable that explicitly opts into indoor bench mock GNSS fixes
/// (`BenchLocationFeed::madison_bench`).
///
/// **Safety / In-Car Guard (Issue #11 / #26):** Strictly fail-closed — ONLY the exact
/// value `"1"` enables mock bench coordinates. In-car production boots MUST NEVER set
/// this variable so real driving Navigation never teleports to Madison, WI.
pub const BENCH_GPS_ENV_VAR: &str = "GREENLIGHT_BENCH_GPS";

/// Pure, testable helper evaluating whether an env value explicitly opts into bench mock GNSS.
///
/// Fails closed: only `Some("1")` returns `true`.
pub fn bench_gps_enabled_from(env_val: Option<&str>) -> bool {
    env_val == Some("1")
}

/// Returns `true` ONLY when `GREENLIGHT_BENCH_GPS=1` is explicitly set in the process environment.
pub fn bench_gps_enabled() -> bool {
    let val = std::env::var(BENCH_GPS_ENV_VAR).ok();
    bench_gps_enabled_from(val.as_deref())
}

/// Movement profile for [`BenchLocationFeed`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum BenchLocationProfile {
    /// Parked at a fixed indoor bench coordinate (default: Madison, WI).
    Stationary {
        latitude_deg: f64,
        longitude_deg: f64,
        altitude_m: f32,
    },
    /// Deterministic circular drive loop around `(center_lat, center_lon)` for TBT/HUD bench testing.
    DriveLoop {
        center_lat: f64,
        center_lon: f64,
        radius_deg: f64,
        speed_kph: f32,
    },
}

impl Default for BenchLocationProfile {
    fn default() -> Self {
        Self::Stationary {
            latitude_deg: 43.0731,
            longitude_deg: -89.4012,
            altitude_m: 266.0,
        }
    }
}

/// Deterministic 1 Hz bench GNSS generator used indoors when `GREENLIGHT_BENCH_GPS=1` is set
/// so iOS `locationd` receives a valid lock and skips periodic 6-second Wi-Fi scans.
#[derive(Debug, Clone)]
pub struct BenchLocationFeed {
    profile: BenchLocationProfile,
    interval_ms: u64,
    utc_epoch_ms: u64,
    last_emit_mono_ms: Option<u64>,
    step_count: u64,
}

impl BenchLocationFeed {
    /// Creates a deterministic bench feed starting at `start_utc_ms` (e.g. `1_764_966_000_000`).
    pub fn new(profile: BenchLocationProfile, start_utc_ms: u64, interval_ms: u64) -> Self {
        Self {
            profile,
            interval_ms: interval_ms.max(100),
            utc_epoch_ms: start_utc_ms,
            last_emit_mono_ms: None,
            step_count: 0,
        }
    }

    /// Creates a stationary Madison, WI bench feed emitting at 1 Hz (`1000 ms`).
    ///
    /// Prefer [`Self::madison_bench_if_enabled`] in production daemons so indoor mock
    /// coordinates are strictly gated behind `GREENLIGHT_BENCH_GPS=1`.
    pub fn madison_bench(start_utc_ms: u64) -> Self {
        Self::new(BenchLocationProfile::default(), start_utc_ms, 1_000)
    }

    /// Creates a Madison, WI bench feed ONLY when `env_val == Some("1")` (fail-closed).
    pub fn madison_bench_from_env(start_utc_ms: u64, env_val: Option<&str>) -> Option<Self> {
        bench_gps_enabled_from(env_val).then(|| Self::madison_bench(start_utc_ms))
    }

    /// Creates a Madison, WI bench feed ONLY when `GREENLIGHT_BENCH_GPS=1` is set in the
    /// process environment; returns `None` in all production / in-car boots.
    pub fn madison_bench_if_enabled(start_utc_ms: u64) -> Option<Self> {
        bench_gps_enabled().then(|| Self::madison_bench(start_utc_ms))
    }

    /// Emits a new deterministic [`GnssFix`] whenever `interval_ms` has elapsed on `now_mono_ms`.
    pub fn tick(&mut self, now_mono_ms: u64) -> Option<GnssFix> {
        if let Some(prev) = self.last_emit_mono_ms {
            let elapsed = now_mono_ms.saturating_sub(prev);
            if elapsed < self.interval_ms {
                return None;
            }
            self.utc_epoch_ms = self.utc_epoch_ms.saturating_add(elapsed);
        }
        self.last_emit_mono_ms = Some(now_mono_ms);
        Some(self.build_current_fix())
    }

    /// Advances unconditionally by `dt_ms` and returns the next deterministic [`GnssFix`].
    pub fn next_fix(&mut self, dt_ms: u64) -> GnssFix {
        if self.step_count > 0 {
            self.utc_epoch_ms = self.utc_epoch_ms.saturating_add(dt_ms);
        }
        self.build_current_fix()
    }

    fn build_current_fix(&mut self) -> GnssFix {
        let step = self.step_count;
        self.step_count = self.step_count.wrapping_add(1);

        match self.profile {
            BenchLocationProfile::Stationary {
                latitude_deg,
                longitude_deg,
                altitude_m,
            } => GnssFix {
                timestamp_utc_ms: self.utc_epoch_ms,
                latitude_deg,
                longitude_deg,
                altitude_m,
                geoid_separation_m: -34.2,
                speed_kph: 0.0,
                heading_deg: 0.0,
                satellites: 9,
                hdop: 0.8,
                fix_quality: GnssFixQuality::GpsFix,
            },
            BenchLocationProfile::DriveLoop {
                center_lat,
                center_lon,
                radius_deg,
                speed_kph,
            } => {
                // 3 degrees per step around the loop (120 steps per full circle)
                let angle_rad = ((step as f64) * 3.0).to_radians();
                let lat = center_lat + radius_deg * angle_rad.cos();
                let lon = center_lon + radius_deg * angle_rad.sin();
                // Tangent heading in clockwise degrees from North
                let heading = (((step as f32) * 3.0) + 90.0).rem_euclid(360.0);
                GnssFix {
                    timestamp_utc_ms: self.utc_epoch_ms,
                    latitude_deg: lat,
                    longitude_deg: lon,
                    altitude_m: 266.0,
                    geoid_separation_m: -34.2,
                    speed_kph,
                    heading_deg: heading,
                    satellites: 10,
                    hdop: 0.7,
                    fix_quality: GnssFixQuality::GpsFix,
                }
            }
        }
    }
}
