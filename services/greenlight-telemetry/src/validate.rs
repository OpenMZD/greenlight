// SPDX-License-Identifier: GPL-3.0-or-later
//! Strict input validators, UTC calendar date math, and bounded streaming gunzip/tar inspection.

use std::io::Read;

use flate2::bufread::GzDecoder;

/// Maximum decompressed bytes streamed through the bounded gunzip verifier (prevents zip-bomb DoS).
const MAX_DECOMPRESSED_SCAN_BYTES: u64 = 128 * 1024 * 1024;
/// Maximum byte length of an optional top-level `summary.json` scanned inside a tar.gz bundle.
const MAX_SUMMARY_JSON_BYTES: usize = 8 * 1024;
/// Maximum sanitized length of `X-Greenlight-Version`.
const MAX_VERSION_LEN: usize = 32;

/// Strict lowercase RFC 4122 UUIDv4 validator (`xxxxxxxx-xxxx-4xxx-[89ab]xxx-xxxxxxxxxxxx`).
pub fn is_valid_uuid_v4(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, &ch) in b.iter().enumerate() {
        match i {
            8 | 13 | 18 | 23 => {
                if ch != b'-' {
                    return false;
                }
            }
            14 => {
                if ch != b'4' {
                    return false;
                }
            }
            19 => {
                if !matches!(ch, b'8' | b'9' | b'a' | b'b') {
                    return false;
                }
            }
            _ => {
                if !matches!(ch, b'0'..=b'9' | b'a'..=b'f') {
                    return false;
                }
            }
        }
    }
    true
}

/// Sanitize optional `X-Greenlight-Version` header to safe printable ASCII (`<= 32` chars).
pub fn sanitize_version(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_VERSION_LEN {
        return None;
    }
    if trimmed
        .bytes()
        .all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' | b'.' | b'-' | b'_' | b'+'))
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

/// Strict calendar `YYYY-MM-DD` validator (rejects path separators, dots, and impossible dates).
pub fn is_valid_day(s: &str) -> bool {
    day_to_epoch_days(s).is_some()
}

/// Strict bundle filename validator: `^[0-9]{1,20}-[0-9a-f]{12}\.(tar\.gz|meta\.json)$`.
pub fn is_valid_bundle_file(s: &str) -> bool {
    let stem = if let Some(st) = s.strip_suffix(".tar.gz") {
        st
    } else if let Some(st) = s.strip_suffix(".meta.json") {
        st
    } else {
        return false;
    };
    let Some((ts, hash)) = stem.split_once('-') else {
        return false;
    };
    !ts.is_empty()
        && ts.len() <= 20
        && ts.bytes().all(|b| b.is_ascii_digit())
        && hash.len() == 12
        && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Safe single-segment upload filename validator for `PUT /v1/upload/{filename}` and
/// `PUT /v1/upload/{device_id}/{filename}` (printable ASCII, `<= 128` chars, zero path traversal).
pub fn is_valid_upload_filename(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('.')
        && !s.contains("..")
        && s.bytes().all(
            |b| matches!(b, b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' | b'.' | b'-' | b'_' | b'+'),
        )
}

/// Convert UNIX timestamp in seconds to UTC `(year, month, day)` and `"YYYY-MM-DD"`.
pub fn unix_secs_to_day_string(unix_s: u64) -> String {
    let z = (unix_s / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}")
}

/// Parse strict `"YYYY-MM-DD"` into days since 1970-01-01, verifying real calendar bounds.
pub fn day_to_epoch_days(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i64 = s[0..4].parse().ok()?;
    let m: u32 = s[5..7].parse().ok()?;
    let d: u32 = s[8..10].parse().ok()?;
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || d == 0 {
        return None;
    }
    let is_leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
    let max_d = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap => 29,
        2 => 28,
        _ => return None,
    };
    if d > max_d {
        return None;
    }
    let y_adj = y - i64::from(m <= 2);
    let era = y_adj.div_euclid(400);
    let yoe = (y_adj - era * 400) as u64;
    let m_u64 = u64::from(m);
    let d_u64 = u64::from(d);
    let doy = (153 * (if m_u64 > 2 { m_u64 - 3 } else { m_u64 + 9 }) + 2) / 5 + d_u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe as i64 - 719_468)
}

/// Failure category returned by bounded gzip validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GzipCheckError {
    /// Body does not begin with `[0x1f, 0x8b]` gzip magic (`415 Unsupported Media Type`).
    NotGzip,
    /// Corrupt, truncated, or zip-bomb gzip stream (`400 Bad Request`).
    CorruptGzip(&'static str),
}

fn parse_tar_octal(field: &[u8]) -> Option<u64> {
    let trimmed = field
        .iter()
        .copied()
        .take_while(|&b| b != 0)
        .collect::<Vec<u8>>();
    let s = std::str::from_utf8(&trimmed).ok()?.trim();
    if s.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(s, 8).ok()
}

fn tar_header_checksum_ok(hdr: &[u8; 512]) -> bool {
    let Some(expected) = parse_tar_octal(&hdr[148..156]) else {
        return false;
    };
    let mut sum: u64 = 0;
    for (i, &b) in hdr.iter().enumerate() {
        sum += if (148..156).contains(&i) {
            u64::from(b' ')
        } else {
            u64::from(b)
        };
    }
    sum == expected
}

fn tar_entry_name(hdr: &[u8; 512]) -> &str {
    let end = hdr[0..100].iter().position(|&b| b == 0).unwrap_or(100);
    std::str::from_utf8(&hdr[0..end]).unwrap_or("")
}

fn read_exact_bounded<R: Read>(
    dec: &mut R,
    buf: &mut [u8],
    total: &mut u64,
) -> Result<usize, GzipCheckError> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match dec.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => {
                filled += n;
                *total = total.saturating_add(n as u64);
                if *total > MAX_DECOMPRESSED_SCAN_BYTES {
                    return Err(GzipCheckError::CorruptGzip("decompressed size exceeds cap"));
                }
            }
            Err(_) => return Err(GzipCheckError::CorruptGzip("corrupt gzip stream")),
        }
    }
    Ok(filled)
}

fn skip_bounded<R: Read>(
    dec: &mut R,
    mut remaining: u64,
    total: &mut u64,
) -> Result<bool, GzipCheckError> {
    let mut scratch = [0u8; 8192];
    while remaining > 0 {
        let want = (remaining as usize).min(scratch.len());
        let got = read_exact_bounded(dec, &mut scratch[..want], total)?;
        if got == 0 {
            return Ok(false);
        }
        remaining -= got as u64;
    }
    Ok(true)
}

/// Verify gzip magic + complete CRC32/stream integrity with a hard decompressed-byte ceiling,
/// scanning in-memory for an optional top-level `summary.json` (`<= 8 KiB`) without ever writing
/// extracted archive entries to disk.
pub fn validate_gzip_and_scan_summary(
    bytes: &[u8],
) -> Result<Option<serde_json::Value>, GzipCheckError> {
    if bytes.len() < 2 || bytes[0] != 0x1f || bytes[1] != 0x8b {
        return Err(GzipCheckError::NotGzip);
    }

    let mut dec = GzDecoder::new(bytes);
    if dec.header().is_none() {
        return Err(GzipCheckError::CorruptGzip("invalid gzip header"));
    }

    let mut total = 0u64;
    let mut summary: Option<serde_json::Value> = None;
    let mut hdr = [0u8; 512];
    let mut tar_mode = true;

    loop {
        if !tar_mode {
            let mut scratch = [0u8; 8192];
            let got = read_exact_bounded(&mut dec, &mut scratch, &mut total)?;
            if got == 0 {
                break;
            }
            continue;
        }

        let n = read_exact_bounded(&mut dec, &mut hdr, &mut total)?;
        if n == 0 {
            break;
        }
        if n < 512 || hdr.iter().all(|&b| b == 0) || !tar_header_checksum_ok(&hdr) {
            // Valid non-tar gzip payload or tar EOF zero-block; drain remainder to verify CRC32.
            tar_mode = false;
            continue;
        }

        let Some(size) = parse_tar_octal(&hdr[124..136]) else {
            tar_mode = false;
            continue;
        };
        let typeflag = hdr[156];
        let has_ustar_prefix = hdr[345] != 0;
        let name = tar_entry_name(&hdr);
        let is_summary = summary.is_none()
            && !has_ustar_prefix
            && matches!(typeflag, 0 | b'0')
            && matches!(name, "summary.json" | "./summary.json")
            && size <= MAX_SUMMARY_JSON_BYTES as u64;
        let pad = (512 - (size % 512)) % 512;

        if is_summary {
            let mut body = vec![0u8; size as usize];
            let got = read_exact_bounded(&mut dec, &mut body, &mut total)?;
            if got == body.len()
                && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body)
            {
                summary = Some(val);
            }
            if !skip_bounded(&mut dec, pad, &mut total)? {
                break;
            }
        } else if !skip_bounded(&mut dec, size.saturating_add(pad), &mut total)? {
            break;
        }
    }

    if !dec.into_inner().is_empty() {
        return Err(GzipCheckError::CorruptGzip(
            "trailing bytes after gzip stream",
        ));
    }

    Ok(summary)
}
