// SPDX-License-Identifier: GPL-3.0-or-later
//! Strict NMEA 0183 Generator (`$GPGGA`, `$GPRMC`, `$GPVTG`, `$GPHDT` with exact XOR checksums)
//! and deterministic indoor bench mock GNSS feed for `cprxd` CarPlay `SendLocation` pass-through.
//!
//! **Layer boundary:** Binary Apple iAP2 Control Session framing lives exclusively in `cprxd`.
//! Greenlight sends validated NMEA 0183 sentences over `/run/cprxd/control.sock` so continuous
//! 1 Hz vehicle location prevents iOS `locationd` from firing periodic ~6-second indoor Wi-Fi
//! scans over the CarPlay Wi-Fi radio.

mod bench;
mod nmea;

pub use bench::{
    BENCH_GPS_ENV_VAR, BenchLocationFeed, BenchLocationProfile, bench_gps_enabled,
    bench_gps_enabled_from,
};
pub use nmea::{
    encode_gpgga, encode_gphdt, encode_gprmc, encode_gpvtg, encode_nmea_bundle,
    format_nmea_sentence, nmea_checksum, verify_nmea_sentence,
};

use serde::{Deserialize, Serialize};

/// Kilometers per hour per international knot (`1.852 km/h = 1 kt`).
pub const KPH_PER_KNOT: f32 = 1.852;

/// NMEA 0183 GGA fix quality indicator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GnssFixQuality {
    Invalid = 0,
    GpsFix = 1,
    DgpsFix = 2,
    DeadReckoning = 6,
}

impl GnssFixQuality {
    pub const fn nmea_digit(self) -> u8 {
        self as u8
    }

    pub const fn rmc_status(self) -> char {
        match self {
            Self::Invalid => 'V',
            Self::GpsFix | Self::DgpsFix | Self::DeadReckoning => 'A',
        }
    }

    pub const fn mode_indicator(self) -> char {
        match self {
            Self::Invalid => 'N',
            Self::GpsFix => 'A',
            Self::DgpsFix => 'D',
            Self::DeadReckoning => 'E',
        }
    }
}

/// Bitmask of NMEA 0183 sentences to include in a `cprxd` `SendLocation` update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NmeaSentenceMask {
    pub gpgga: bool,
    pub gprmc: bool,
    pub gpvtg: bool,
    #[serde(default)]
    pub gphdt: bool,
}

impl Default for NmeaSentenceMask {
    fn default() -> Self {
        Self::iap2_standard()
    }
}

impl NmeaSentenceMask {
    pub const fn all() -> Self {
        Self {
            gpgga: true,
            gprmc: true,
            gpvtg: true,
            gphdt: false,
        }
    }

    /// Apple iAP2 Location spec bundle (`$GPGGA`, `$GPRMC`, `$GPHDT`).
    pub const fn iap2_standard() -> Self {
        Self {
            gpgga: true,
            gprmc: true,
            gpvtg: false,
            gphdt: true,
        }
    }

    pub const fn empty() -> Self {
        Self {
            gpgga: false,
            gprmc: false,
            gpvtg: false,
            gphdt: false,
        }
    }
}

/// Vehicle/GNSS position, velocity, and quality fix used to generate NMEA 0183 sentences.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GnssFix {
    /// Unix UTC epoch timestamp in milliseconds.
    pub timestamp_utc_ms: u64,
    /// WGS84 latitude in decimal degrees (`-90.0..=90.0`, positive = North).
    pub latitude_deg: f64,
    /// WGS84 longitude in decimal degrees (`-180.0..=180.0`, positive = East).
    pub longitude_deg: f64,
    /// Altitude above mean sea level in meters.
    pub altitude_m: f32,
    /// Geoid separation in meters.
    pub geoid_separation_m: f32,
    /// Ground speed in km/h (non-negative).
    pub speed_kph: f32,
    /// True course over ground in degrees (`0.0..360.0`).
    pub heading_deg: f32,
    /// Number of satellites used in solution (`0..=99`).
    pub satellites: u8,
    /// Horizontal dilution of precision (e.g. `0.8`).
    pub hdop: f32,
    /// Fix validity & type.
    pub fix_quality: GnssFixQuality,
}

impl GnssFix {
    /// Updates speed from `greenlight_hal::VehicleEvent::SpeedChanged { kph_x10 }`.
    pub fn with_vehicle_speed_kph_x10(mut self, kph_x10: u16, timestamp_utc_ms: u64) -> Self {
        self.speed_kph = (kph_x10 as f32) * 0.1;
        self.timestamp_utc_ms = timestamp_utc_ms;
        self
    }

    /// Ground speed in knots (`speed_kph / 1.852`), clamped to `0.0` for non-finite/negative speeds.
    pub fn speed_knots(&self) -> f32 {
        if self.speed_kph.is_finite() && self.speed_kph > 0.0 {
            (self.speed_kph / KPH_PER_KNOT).min(999.99)
        } else {
            0.0
        }
    }

    /// Returns `true` when coordinates and fix quality represent a valid, finite WGS84 fix.
    pub fn has_valid_finite_position(&self) -> bool {
        self.latitude_deg.is_finite()
            && self.longitude_deg.is_finite()
            && (-90.0..=90.0).contains(&self.latitude_deg)
            && (-180.0..=180.0).contains(&self.longitude_deg)
            && self.fix_quality != GnssFixQuality::Invalid
    }
}
