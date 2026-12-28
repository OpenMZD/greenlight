// SPDX-License-Identifier: GPL-3.0-or-later
//! Apple iAP2 GPS / Location Pass-Through Encoder & Strict NMEA 0183 Generator.
//!
//! Encodes vehicle GNSS fixes (or a deterministic bench mock feed) into strict NMEA 0183
//! sentences (`$GPGGA`, `$GPRMC`, `$GPVTG`, `$GPHDT` with exact XOR checksums) and frames them
//! into Apple iAP2 **Control Session Message (CSM)** (`0x40 0x40`) binary packets
//! (`StartLocationInformation 0xFFFA`, `LocationInformation 0xFFFB`,
//! `StopLocationInformation 0xFFFC`).
//!
//! **Layer boundary:** This module intentionally implements the iAP2 Control Session Message
//! layer only; iAP2 Link Layer framing (`0xFF 0x5A` SYN/ACK/retransmission) and AirPlay
//! `iAPSendMessage` transport belong to the CarPlay receiver process (`greenlight-carplay-rx`).
//!
//! Providing continuous 1 Hz vehicle location over iAP2 prevents iOS `locationd` from
//! firing periodic ~6-second indoor Wi-Fi scans over the CarPlay Wi-Fi radio.

mod iap2_and_bench;
mod nmea;

pub use iap2_and_bench::{
    BENCH_GPS_ENV_VAR, BenchLocationFeed, BenchLocationProfile, bench_gps_enabled,
    bench_gps_enabled_from, decode_iap2_location_information, decode_iap2_start_location,
    decode_iap2_start_location_request, encode_iap2_location_information,
    encode_iap2_start_location, encode_iap2_stop_location, is_iap2_stop_location,
};
pub use nmea::{
    encode_gpgga, encode_gphdt, encode_gprmc, encode_gpvtg, encode_nmea_bundle,
    format_nmea_sentence, nmea_checksum, verify_nmea_sentence,
};

use serde::{Deserialize, Serialize};
use std::fmt;

// ── Apple iAP2 Control Session Location Component Constants ───────────────────

/// iAP2 Control Session Start-of-Message sentinel bytes (`0x40, 0x40`).
pub const IAP2_MSG_START_BYTES: [u8; 2] = [0x40, 0x40];

/// iAP2 Message ID: `StartLocationInformation` (iOS -> Accessory).
pub const IAP2_MSG_START_LOCATION_INFORMATION: u16 = 0xFFFA;
/// iAP2 Message ID: `LocationInformation` (Accessory -> iOS).
pub const IAP2_MSG_LOCATION_INFORMATION: u16 = 0xFFFB;
/// iAP2 Message ID: `StopLocationInformation` (iOS -> Accessory).
pub const IAP2_MSG_STOP_LOCATION_INFORMATION: u16 = 0xFFFC;

/// `LocationInformation` TLV Parameter ID `0`: UTF-8 NMEA sentence bytes.
pub const IAP2_PARAM_NMEA_SENTENCE: u16 = 0x0000;

/// `StartLocationInformation` TLV Parameter IDs requesting specific NMEA sentences.
pub const IAP2_START_PARAM_GPGGA: u16 = 0x0001;
pub const IAP2_START_PARAM_GPRMC: u16 = 0x0002;
pub const IAP2_START_PARAM_GPGSV: u16 = 0x0003;
pub const IAP2_START_PARAM_PASCD: u16 = 0x0004;
pub const IAP2_START_PARAM_PAGCD: u16 = 0x0005;
pub const IAP2_START_PARAM_PAACD: u16 = 0x0006;
/// iAP2 `StartLocationInformation` Param 7 (`VehicleHeadingData` -> `$GPHDT`).
pub const IAP2_START_PARAM_GPHDT: u16 = 0x0007;
/// Legacy alias kept for callers checking param 7.
pub const IAP2_START_PARAM_GPVTG: u16 = IAP2_START_PARAM_GPHDT;

/// Optional iAP2 `StartLocationInformation` min-interval parameter range (`u32` ms, `32769..=32775`).
pub const IAP2_START_PARAM_INTERVAL_GPGGA_MS: u16 = 32769;
pub const IAP2_START_PARAM_INTERVAL_GPRMC_MS: u16 = 32770;
pub const IAP2_START_PARAM_INTERVAL_GPHDT_MS: u16 = 32775;

/// iAP2 `IdentificationInformation` declaration metadata for the Location component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Iap2LocationComponentConfig {
    pub component_id: u16,
    pub name: String,
    pub gpgga: bool,
    pub gprmc: bool,
    pub gphdt: bool,
    pub pascd_vehicle_speed: bool,
}

impl Default for Iap2LocationComponentConfig {
    fn default() -> Self {
        Self {
            component_id: 4001,
            name: "LOC_USE".into(),
            gpgga: true,
            gprmc: true,
            gphdt: true,
            pascd_vehicle_speed: false,
        }
    }
}

impl Iap2LocationComponentConfig {
    /// iAP2 Message IDs sent by the accessory (`LocationInformation 0xFFFB`).
    pub const fn sent_message_ids() -> &'static [u16] {
        &[IAP2_MSG_LOCATION_INFORMATION]
    }

    /// iAP2 Message IDs received from iPhone (`StartLocationInformation 0xFFFA`, `StopLocationInformation 0xFFFC`).
    pub const fn received_message_ids() -> &'static [u16] {
        &[
            IAP2_MSG_START_LOCATION_INFORMATION,
            IAP2_MSG_STOP_LOCATION_INFORMATION,
        ]
    }
}

/// Kilometers per hour per international knot (`1.852 km/h = 1 kt`).
pub const KPH_PER_KNOT: f32 = 1.852;

/// Errors returned while encoding or decoding iAP2 Location binary frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocationError {
    FrameTooShort(usize),
    InvalidStartSentinel([u8; 2]),
    LengthMismatch { declared: usize, actual: usize },
    UnexpectedMessageId { expected: u16, actual: u16 },
    InvalidParamLength { offset: usize, len: usize },
    InvalidUtf8,
    EmbeddedNulByte,
    FrameOverflow(usize),
}

impl fmt::Display for LocationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameTooShort(n) => write!(f, "iAP2 location frame too short ({n} bytes)"),
            Self::InvalidStartSentinel(b) => {
                write!(
                    f,
                    "invalid iAP2 start sentinel: [{:#04x}, {:#04x}]",
                    b[0], b[1]
                )
            }
            Self::LengthMismatch { declared, actual } => {
                write!(
                    f,
                    "iAP2 length mismatch: header={declared}, actual={actual}"
                )
            }
            Self::UnexpectedMessageId { expected, actual } => {
                write!(
                    f,
                    "unexpected iAP2 message id: expected {expected:#06x}, got {actual:#06x}"
                )
            }
            Self::InvalidParamLength { offset, len } => {
                write!(f, "invalid iAP2 TLV param length {len} at offset {offset}")
            }
            Self::InvalidUtf8 => f.write_str("invalid UTF-8 inside iAP2 NMEA parameter"),
            Self::EmbeddedNulByte => f.write_str("embedded NUL byte inside iAP2 string parameter"),
            Self::FrameOverflow(n) => write!(f, "iAP2 frame exceeds u16 maximum ({n} bytes)"),
        }
    }
}

impl std::error::Error for LocationError {}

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

/// Bitmask of NMEA 0183 sentences to include in an iAP2 `LocationInformation` update.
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

/// Decoded Apple iAP2 `StartLocationInformation` (`0xFFFA`) request including optional cadence hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartLocationRequest {
    pub mask: NmeaSentenceMask,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_interval_ms: Option<u32>,
}

/// Vehicle/GNSS position, velocity, and quality fix used to generate NMEA 0183 + iAP2 frames.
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
