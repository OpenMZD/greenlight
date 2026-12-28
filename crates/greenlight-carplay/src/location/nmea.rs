// SPDX-License-Identifier: GPL-3.0-or-later
//! Strict NMEA 0183 checksum, formatting, verification, and sentence encoding (`$GPGGA`, `$GPRMC`,
//! `$GPVTG`, `$GPHDT`).

use super::{GnssFix, GnssFixQuality, NmeaSentenceMask};

/// Computes the standard NMEA 0183 XOR checksum over the sentence body (between `$` and `*`).
pub fn nmea_checksum(body: &str) -> u8 {
    body.bytes().fold(0u8, |acc, b| acc ^ b)
}

/// Wraps an NMEA body (without leading `$` or trailing `*`) into `"$<body>*<XX>\r\n"`.
pub fn format_nmea_sentence(body: &str) -> String {
    let ck = nmea_checksum(body);
    format!("${body}*{ck:02X}\r\n")
}

/// Verifies that an NMEA 0183 sentence begins with `$`, ends with `*HH` (plus optional `\r\n`),
/// contains no disallowed framing characters (`$`, `*`, `\r`, `\n`, `\0`) in its body,
/// and matches its exact XOR checksum.
pub fn verify_nmea_sentence(sentence: &str) -> bool {
    let trimmed = sentence.trim_end_matches(['\r', '\n']);
    let Some(rest) = trimmed.strip_prefix('$') else {
        return false;
    };
    let Some((body, hex)) = rest.rsplit_once('*') else {
        return false;
    };
    if body.is_empty()
        || body
            .bytes()
            .any(|b| matches!(b, b'$' | b'*' | b'\r' | b'\n' | 0))
    {
        return false;
    }
    if hex.len() != 2 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let Ok(expected) = u8::from_str_radix(hex, 16) else {
        return false;
    };
    nmea_checksum(body) == expected
}

fn sanitize_coords_and_quality(fix: &GnssFix) -> (f64, f64, GnssFixQuality) {
    if !fix.latitude_deg.is_finite()
        || !fix.longitude_deg.is_finite()
        || !(-90.0..=90.0).contains(&fix.latitude_deg)
        || !(-180.0..=180.0).contains(&fix.longitude_deg)
    {
        (0.0, 0.0, GnssFixQuality::Invalid)
    } else {
        (fix.latitude_deg, fix.longitude_deg, fix.fix_quality)
    }
}

fn sanitize_f32(v: f32, default: f32, min: f32, max: f32) -> f32 {
    if v.is_finite() {
        v.clamp(min, max)
    } else {
        default
    }
}

/// Formats heading in `[0.00, 359.99]` using integer-scaled modulo rounding so `-1e-7` and
/// `359.996` wrap cleanly to `"0.00"` (never `"360.00"`), and non-finite inputs become `"0.00"`.
fn format_heading_hundredths(heading_deg: f32) -> String {
    if !heading_deg.is_finite() {
        return "0.00".to_string();
    }
    let rem = f64::from(heading_deg).rem_euclid(360.0);
    let h100 = ((rem * 100.0).round() as u64) % 36_000;
    format!("{}.{:02}", h100 / 100, h100 % 100)
}

/// Formats heading in `[0.0, 359.9]` for `$GPHDT` using integer-scaled modulo rounding.
fn format_heading_tenths(heading_deg: f32) -> String {
    if !heading_deg.is_finite() {
        return "0.0".to_string();
    }
    let rem = f64::from(heading_deg).rem_euclid(360.0);
    let h10 = ((rem * 10.0).round() as u64) % 3_600;
    format!("{}.{}", h10 / 10, h10 % 10)
}

/// Formats decimal degrees into `(whole_deg, minutes_ten_thousandths)` with safe carry so
/// `59.99999` never produces `60.0000` minutes.
fn deg_to_dm_scaled(abs_deg: f64, max_deg: u32) -> (u32, u32) {
    if !abs_deg.is_finite() {
        return (0, 0);
    }
    let clamped = abs_deg.abs().clamp(0.0, max_deg as f64);
    let mut deg = clamped.floor() as u32;
    let frac = clamped - (deg as f64);
    let mut min_10k = (frac * 60.0 * 10_000.0).round() as u32;
    if min_10k >= 600_000 {
        min_10k = 0;
        deg = (deg + 1).min(max_deg);
    }
    (deg, min_10k)
}

fn format_lat(lat_deg: f64) -> (String, char) {
    let hemi = if lat_deg.is_finite() && lat_deg < 0.0 {
        'S'
    } else {
        'N'
    };
    let (deg, min_10k) = deg_to_dm_scaled(lat_deg, 90);
    let min_whole = min_10k / 10_000;
    let min_frac = min_10k % 10_000;
    (format!("{deg:02}{min_whole:02}.{min_frac:04}"), hemi)
}

fn format_lon(lon_deg: f64) -> (String, char) {
    let hemi = if lon_deg.is_finite() && lon_deg < 0.0 {
        'W'
    } else {
        'E'
    };
    let (deg, min_10k) = deg_to_dm_scaled(lon_deg, 180);
    let min_whole = min_10k / 10_000;
    let min_frac = min_10k % 10_000;
    (format!("{deg:03}{min_whole:02}.{min_frac:04}"), hemi)
}

/// Converts Unix epoch milliseconds into UTC `(year, month, day, hour, minute, second, centisec)`
/// using Howard Hinnant's exact civil-from-days algorithm (zero external dependencies).
fn utc_parts_from_ms(epoch_ms: u64) -> (i32, u8, u8, u8, u8, u8, u8) {
    let total_secs = epoch_ms / 1_000;
    let centis = ((epoch_ms % 1_000) / 10) as u8;
    let secs_of_day = (total_secs % 86_400) as u32;
    let hour = (secs_of_day / 3_600) as u8;
    let minute = ((secs_of_day % 3_600) / 60) as u8;
    let second = (secs_of_day % 60) as u8;

    let z = (total_secs / 86_400) as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8; // [1, 12]
    let year = (y + if month <= 2 { 1 } else { 0 }) as i32;

    (year, month, day, hour, minute, second, centis)
}

/// Encodes an NMEA 0183 `$GPGGA` Global Positioning System Fix Data sentence.
///
/// Non-finite or out-of-range coordinates automatically downgrade `fix_quality` to `Invalid` (`0`),
/// and non-finite scalar fields (`hdop`, `altitude_m`, `geoid_separation_m`) are sanitized so
/// verbatim `NaN` or `inf` is never emitted on the wire.
pub fn encode_gpgga(fix: &GnssFix) -> String {
    let (_year, _month, _day, hh, mm, ss, cs) = utc_parts_from_ms(fix.timestamp_utc_ms);
    let (lat, lon, quality) = sanitize_coords_and_quality(fix);
    let (lat_s, ns) = format_lat(lat);
    let (lon_s, ew) = format_lon(lon);
    let q = quality.nmea_digit();
    let sats = if quality == GnssFixQuality::Invalid {
        0
    } else {
        fix.satellites.min(99)
    };
    let hdop = sanitize_f32(fix.hdop, 99.9, 0.0, 99.9);
    let alt_m = sanitize_f32(fix.altitude_m, 0.0, -1_000.0, 50_000.0);
    let geoid_m = sanitize_f32(fix.geoid_separation_m, 0.0, -500.0, 500.0);
    let body = format!(
        "GPGGA,{hh:02}{mm:02}{ss:02}.{cs:02},{lat_s},{ns},{lon_s},{ew},{q},{sats:02},{hdop:.1},{alt_m:.1},M,{geoid_m:.1},M,,"
    );
    format_nmea_sentence(&body)
}

/// Encodes an NMEA 0183 `$GPRMC` Recommended Minimum Navigation Information sentence.
pub fn encode_gprmc(fix: &GnssFix) -> String {
    let (year, month, day, hh, mm, ss, cs) = utc_parts_from_ms(fix.timestamp_utc_ms);
    let yy = year.rem_euclid(100);
    let (lat, lon, quality) = sanitize_coords_and_quality(fix);
    let (lat_s, ns) = format_lat(lat);
    let (lon_s, ew) = format_lon(lon);
    let status = quality.rmc_status();
    let speed_kts = fix.speed_knots();
    let course = format_heading_hundredths(fix.heading_deg);
    let mode = quality.mode_indicator();
    let body = format!(
        "GPRMC,{hh:02}{mm:02}{ss:02}.{cs:02},{status},{lat_s},{ns},{lon_s},{ew},{speed_kts:.2},{course},{day:02}{month:02}{yy:02},,,{mode}"
    );
    format_nmea_sentence(&body)
}

/// Encodes an NMEA 0183 `$GPVTG` Track Made Good and Ground Speed sentence.
pub fn encode_gpvtg(fix: &GnssFix) -> String {
    let (_lat, _lon, quality) = sanitize_coords_and_quality(fix);
    let course = format_heading_hundredths(fix.heading_deg);
    let speed_kts = fix.speed_knots();
    let speed_kph = sanitize_f32(fix.speed_kph, 0.0, 0.0, 999.99);
    let mode = quality.mode_indicator();
    let body = format!("GPVTG,{course},T,,M,{speed_kts:.2},N,{speed_kph:.2},K,{mode}");
    format_nmea_sentence(&body)
}

/// Encodes an NMEA 0183 `$GPHDT` True Heading sentence (iAP2 `StartLocationInformation` Param 7).
pub fn encode_gphdt(fix: &GnssFix) -> String {
    let course = format_heading_tenths(fix.heading_deg);
    let body = format!("GPHDT,{course},T");
    format_nmea_sentence(&body)
}

/// Generates the masked NMEA 0183 sentence bundle (`$GPGGA`, `$GPRMC`, `$GPVTG`, `$GPHDT`).
pub fn encode_nmea_bundle(fix: &GnssFix, mask: NmeaSentenceMask) -> Vec<String> {
    let mut out = Vec::with_capacity(4);
    if mask.gpgga {
        out.push(encode_gpgga(fix));
    }
    if mask.gprmc {
        out.push(encode_gprmc(fix));
    }
    if mask.gpvtg {
        out.push(encode_gpvtg(fix));
    }
    if mask.gphdt {
        out.push(encode_gphdt(fix));
    }
    out
}
