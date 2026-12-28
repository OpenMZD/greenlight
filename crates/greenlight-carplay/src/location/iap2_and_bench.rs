// SPDX-License-Identifier: GPL-3.0-or-later
//! Apple iAP2 Control Session Location message framing (`0xFFFA`/`0xFFFB`/`0xFFFC`) and
//! deterministic indoor bench mock GNSS generator.

use super::{
    GnssFix, GnssFixQuality, IAP2_MSG_LOCATION_INFORMATION, IAP2_MSG_START_BYTES,
    IAP2_MSG_START_LOCATION_INFORMATION, IAP2_MSG_STOP_LOCATION_INFORMATION,
    IAP2_PARAM_NMEA_SENTENCE, IAP2_START_PARAM_GPGGA, IAP2_START_PARAM_GPHDT,
    IAP2_START_PARAM_GPRMC, LocationError, NmeaSentenceMask, StartLocationRequest,
};
use serde::{Deserialize, Serialize};

// ── Apple iAP2 Control Session Location Message Framing ───────────────────────

fn write_iap2_header(buf: &mut Vec<u8>, total_len: u16, msg_id: u16) {
    buf.extend_from_slice(&IAP2_MSG_START_BYTES);
    buf.extend_from_slice(&total_len.to_be_bytes());
    buf.extend_from_slice(&msg_id.to_be_bytes());
}

fn write_iap2_param(buf: &mut Vec<u8>, param_id: u16, data: &[u8]) -> Result<(), LocationError> {
    let param_len = 4usize
        .checked_add(data.len())
        .ok_or(LocationError::FrameOverflow(usize::MAX))?;
    let param_len_u16 =
        u16::try_from(param_len).map_err(|_| LocationError::FrameOverflow(param_len))?;
    buf.extend_from_slice(&param_len_u16.to_be_bytes());
    buf.extend_from_slice(&param_id.to_be_bytes());
    buf.extend_from_slice(data);
    Ok(())
}

fn write_iap2_nul_string_param(
    buf: &mut Vec<u8>,
    param_id: u16,
    text: &str,
) -> Result<(), LocationError> {
    // Per Apple iAP2 Control Session specification, UTF-8 string parameters are NUL-terminated.
    let bytes = text.as_bytes();
    let content = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    if content.contains(&0) {
        return Err(LocationError::EmbeddedNulByte);
    }
    let data_len = content.len() + 1;
    let param_len = 4usize
        .checked_add(data_len)
        .ok_or(LocationError::FrameOverflow(usize::MAX))?;
    let param_len_u16 =
        u16::try_from(param_len).map_err(|_| LocationError::FrameOverflow(param_len))?;
    buf.extend_from_slice(&param_len_u16.to_be_bytes());
    buf.extend_from_slice(&param_id.to_be_bytes());
    buf.extend_from_slice(content);
    buf.push(0);
    Ok(())
}

/// Frames one or more NMEA 0183 sentences into an Apple iAP2 `LocationInformation` (`0xFFFB`)
/// Control Session binary message (one NUL-terminated UTF-8 TLV parameter ID `0x0000` per sentence).
pub fn encode_iap2_location_information(sentences: &[String]) -> Result<Vec<u8>, LocationError> {
    let mut payload = Vec::new();
    for s in sentences {
        write_iap2_nul_string_param(&mut payload, IAP2_PARAM_NMEA_SENTENCE, s)?;
    }
    let total_len = 6usize
        .checked_add(payload.len())
        .ok_or(LocationError::FrameOverflow(usize::MAX))?;
    let total_len_u16 =
        u16::try_from(total_len).map_err(|_| LocationError::FrameOverflow(total_len))?;
    let mut frame = Vec::with_capacity(total_len);
    write_iap2_header(&mut frame, total_len_u16, IAP2_MSG_LOCATION_INFORMATION);
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Decodes an iAP2 `LocationInformation` (`0xFFFB`) frame back into its UTF-8 NMEA sentences
/// (stripping the iAP2 NUL terminator byte cleanly).
pub fn decode_iap2_location_information(frame: &[u8]) -> Result<Vec<String>, LocationError> {
    let params = parse_iap2_message(frame, IAP2_MSG_LOCATION_INFORMATION)?;
    let mut sentences = Vec::new();
    for (param_id, data) in params {
        if param_id == IAP2_PARAM_NMEA_SENTENCE {
            let trimmed = data.strip_suffix(&[0]).unwrap_or(data);
            let s = std::str::from_utf8(trimmed)
                .map_err(|_| LocationError::InvalidUtf8)?
                .to_string();
            sentences.push(s);
        }
    }
    Ok(sentences)
}

/// Encodes an iAP2 `StartLocationInformation` (`0xFFFA`) frame requesting the sentences in `mask`.
pub fn encode_iap2_start_location(mask: NmeaSentenceMask) -> Vec<u8> {
    let mut payload = Vec::new();
    if mask.gpgga {
        let _ = write_iap2_param(&mut payload, IAP2_START_PARAM_GPGGA, &[]);
    }
    if mask.gprmc {
        let _ = write_iap2_param(&mut payload, IAP2_START_PARAM_GPRMC, &[]);
    }
    if mask.gphdt {
        let _ = write_iap2_param(&mut payload, IAP2_START_PARAM_GPHDT, &[]);
    }
    let total_len = (6 + payload.len()) as u16;
    let mut frame = Vec::with_capacity(total_len as usize);
    write_iap2_header(&mut frame, total_len, IAP2_MSG_START_LOCATION_INFORMATION);
    frame.extend_from_slice(&payload);
    frame
}

/// Decodes an iAP2 `StartLocationInformation` (`0xFFFA`) frame into the requested [`NmeaSentenceMask`].
/// If iOS sends an empty parameter list, defaults to [`NmeaSentenceMask::iap2_standard()`].
pub fn decode_iap2_start_location(frame: &[u8]) -> Result<NmeaSentenceMask, LocationError> {
    Ok(decode_iap2_start_location_request(frame)?.mask)
}

/// Decodes an iAP2 `StartLocationInformation` (`0xFFFA`) frame including optional min-interval hints.
pub fn decode_iap2_start_location_request(
    frame: &[u8],
) -> Result<StartLocationRequest, LocationError> {
    let params = parse_iap2_message(frame, IAP2_MSG_START_LOCATION_INFORMATION)?;
    if params.is_empty() {
        return Ok(StartLocationRequest {
            mask: NmeaSentenceMask::iap2_standard(),
            min_interval_ms: None,
        });
    }
    let mut mask = NmeaSentenceMask::empty();
    let mut min_interval_ms: Option<u32> = None;
    for (param_id, data) in params {
        match param_id {
            IAP2_START_PARAM_GPGGA => mask.gpgga = true,
            IAP2_START_PARAM_GPRMC => mask.gprmc = true,
            IAP2_START_PARAM_GPHDT => mask.gphdt = true,
            32768..=32775 if data.len() == 4 => {
                let ms = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                min_interval_ms = Some(min_interval_ms.map_or(ms, |cur| cur.min(ms)));
            }
            _ => {}
        }
    }
    Ok(StartLocationRequest {
        mask,
        min_interval_ms,
    })
}

/// Encodes an iAP2 `StopLocationInformation` (`0xFFFC`) control message.
pub fn encode_iap2_stop_location() -> Vec<u8> {
    let mut frame = Vec::with_capacity(6);
    write_iap2_header(&mut frame, 6, IAP2_MSG_STOP_LOCATION_INFORMATION);
    frame
}

/// Returns `true` if `frame` is a valid iAP2 `StopLocationInformation` (`0xFFFC`) message.
pub fn is_iap2_stop_location(frame: &[u8]) -> bool {
    parse_iap2_message(frame, IAP2_MSG_STOP_LOCATION_INFORMATION).is_ok()
}

fn parse_iap2_message(
    frame: &[u8],
    expected_msg_id: u16,
) -> Result<Vec<(u16, &[u8])>, LocationError> {
    if frame.len() < 6 {
        return Err(LocationError::FrameTooShort(frame.len()));
    }
    if frame[0..2] != IAP2_MSG_START_BYTES {
        return Err(LocationError::InvalidStartSentinel([frame[0], frame[1]]));
    }
    let declared = u16::from_be_bytes([frame[2], frame[3]]) as usize;
    if declared != frame.len() {
        return Err(LocationError::LengthMismatch {
            declared,
            actual: frame.len(),
        });
    }
    let msg_id = u16::from_be_bytes([frame[4], frame[5]]);
    if msg_id != expected_msg_id {
        return Err(LocationError::UnexpectedMessageId {
            expected: expected_msg_id,
            actual: msg_id,
        });
    }

    let mut params = Vec::new();
    let mut off = 6usize;
    while off < frame.len() {
        if off + 4 > frame.len() {
            return Err(LocationError::InvalidParamLength {
                offset: off,
                len: frame.len() - off,
            });
        }
        let plen = u16::from_be_bytes([frame[off], frame[off + 1]]) as usize;
        if plen < 4 || off + plen > frame.len() {
            return Err(LocationError::InvalidParamLength {
                offset: off,
                len: plen,
            });
        }
        let pid = u16::from_be_bytes([frame[off + 2], frame[off + 3]]);
        params.push((pid, &frame[off + 4..off + plen]));
        off += plen;
    }
    Ok(params)
}

// ── Deterministic Bench Mock GNSS Feed ────────────────────────────────────────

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

/// Deterministic 1 Hz bench GNSS generator designed to feed iAP2 `LocationInformation` indoors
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
