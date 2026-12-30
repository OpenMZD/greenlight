// SPDX-License-Identifier: GPL-3.0-or-later
//! On-car public-upload privacy scrubber for drive diagnostic logs.
//!
//! Always applies unconditional secret redaction ([`super::redact_log_bytes`]) first, and when
//! `enabled` is true (default for public HTTPS telemetry uploads) additionally scrubs:
//! - GPS NMEA-0183 sentences and numeric `lat`/`lon`/`latitude`/`longitude` coordinates
//! - Phone friendly names (`phone_name`, `device_name`, `bt_name`, `<Name>'s iPhone`)
//! - Home / saved Wi-Fi SSIDs (explicit known SSIDs + `ssid`/`wifi_ssid`/`sta_ssid` fields)
//! - Bluetooth / Wi-Fi MAC addresses (replaced by deterministic salted hash `bt#<8-hex>`)
//! - 17-character vehicle VIN fields (`vin=...` / `"vin": ...`)

use super::LogBundleError;
use super::redact::redact_log_bytes;
use crate::crypto::Sha256;
use serde::Serialize;

/// Strict upper bound on `summary.json` embedded in every RAM log bundle (2 KiB).
pub const MAX_SUMMARY_JSON_BYTES: usize = 2048;

const GPS_REDACTED: &str = "<gps-redacted>";
const NAME_REDACTED: &str = "<name-redacted>";
const SSID_REDACTED: &str = "<ssid-redacted>";
const VIN_REDACTED: &str = "<vin-redacted>";

const GPS_KEYS: &[&str] = &[
    "latitude",
    "longitude",
    "gps_lat",
    "gps_lon",
    "gnss_lat",
    "gnss_lon",
    "lat",
    "lon",
    "lng",
];

const NAME_KEYS: &[&str] = &[
    "phone_name",
    "device_name",
    "bt_name",
    "friendly_name",
    "peer_name",
    "client_name",
    "owner_name",
    "apple_device_name",
    "alias",
];

const SSID_KEYS: &[&str] = &["wifi_ssid", "home_ssid", "sta_ssid", "ap_ssid", "ssid"];

const VIN_KEYS: &[&str] = &["vin", "vehicle_vin"];

const NMEA_PREFIXES: &[&str] = &[
    "$GPGGA,", "$GNGGA,", "$GPRMC,", "$GNRMC,", "$GPVTG,", "$GNVTG,", "$GPGLL,", "$GNGLL,",
    "$GPGNS,", "$GNGNS,",
];

/// Configuration controlling on-car public-upload privacy scrubbing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivacyScrubConfig {
    /// Scrub GPS, phone names, Home SSIDs, VINs, and hash MACs (default `true` for public HTTPS).
    pub enabled: bool,
    /// Saved Wi-Fi SSIDs to scrub verbatim wherever they appear in diagnostic logs.
    pub known_ssids: Vec<String>,
    /// Anonymous per-device salt (typically `device_id`) for consistent MAC hashing across files.
    pub mac_hash_salt: String,
}

impl Default for PrivacyScrubConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            known_ssids: Vec::new(),
            mac_hash_salt: "greenlight-anon".to_string(),
        }
    }
}

/// Scrub secrets unconditionally and, when `cfg.enabled` is true, also scrub PII (GPS, phone
/// friendly names, Home Wi-Fi SSIDs, VINs, and raw BT/Wi-Fi MAC addresses).
pub fn scrub_public_log_bytes(input: &[u8], cfg: &PrivacyScrubConfig) -> Vec<u8> {
    let secret_scrubbed = redact_log_bytes(input);
    if !cfg.enabled {
        return secret_scrubbed;
    }

    let mut known_ssids: Vec<&str> = cfg
        .known_ssids
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty() && *s != "MZD-AP" && (s.len() >= 2 || !s.is_ascii()))
        .collect();
    known_ssids.sort_by_key(|a| std::cmp::Reverse(a.len()));
    known_ssids.dedup();

    let text = String::from_utf8_lossy(&secret_scrubbed);
    let mut out = String::with_capacity(text.len());
    for segment in text.split_inclusive('\n') {
        let (line, nl) = match segment.strip_suffix('\n') {
            Some(l) => (l, "\n"),
            None => (segment, ""),
        };
        let mut cur = scrub_nmea_sentences(line);
        for &ssid in &known_ssids {
            if cur.contains(ssid) {
                cur = cur.replace(ssid, SSID_REDACTED);
            }
        }
        cur = scrub_kv_group(&cur, GPS_KEYS, GPS_REDACTED, false);
        cur = scrub_kv_group(&cur, NAME_KEYS, NAME_REDACTED, false);
        cur = scrub_kv_group(&cur, SSID_KEYS, SSID_REDACTED, true);
        cur = scrub_kv_group(&cur, VIN_KEYS, VIN_REDACTED, false);
        cur = scrub_iphone_possessive_names(&cur);
        cur = hash_mac_addresses(&cur, &cfg.mac_hash_salt);
        out.push_str(&cur);
        out.push_str(nl);
    }
    out.into_bytes()
}

/// Deterministic privacy-preserving Bluetooth/Wi-Fi MAC hash (`bt#<8-hex>`).
pub fn hash_mac_address(mac_upper: &str, salt: &str) -> String {
    let mut input = String::with_capacity(salt.len() + 1 + mac_upper.len());
    input.push_str(salt);
    input.push(':');
    input.push_str(&mac_upper.to_ascii_uppercase());
    let hex = Sha256::hash_bytes(input.as_bytes()).to_hex();
    format!("bt#{}", &hex[..8])
}

fn scrub_nmea_sentences(line: &str) -> String {
    let mut cur = line.to_string();
    for &prefix in NMEA_PREFIXES {
        let mut search_from = 0usize;
        while let Some(rel) = cur[search_from..].find(prefix) {
            let pos = search_from + rel;
            let payload_start = pos + prefix.len();
            let rest = &cur[payload_start..];
            let end_rel = rest
                .find(['\r', '\n', '"', '\'', ' '])
                .unwrap_or(rest.len());
            let end = payload_start + end_rel;
            cur.replace_range(payload_start..end, GPS_REDACTED);
            search_from = payload_start + GPS_REDACTED.len();
        }
    }
    cur
}

fn scrub_kv_group(line: &str, keys: &[&str], replacement: &str, allow_mzd_ap: bool) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let lower = line.to_ascii_lowercase();
    let lb = lower.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if let Some(klen) = match_key_at(lb, i, keys)
            && let Some((vstart, vend, quote)) = find_val_span(bytes, i + klen)
        {
            let val = &line[vstart..vend];
            if allow_mzd_ap && val == "MZD-AP" {
                out.push_str(&line[i..vend]);
                i = vend;
                continue;
            }
            out.push_str(&line[i..vstart]);
            out.push_str(replacement);
            if let Some(q) = quote
                && vend < bytes.len()
                && bytes[vend] == q
            {
                out.push(q as char);
                i = vend + 1;
            } else {
                i = vend;
            }
            continue;
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn scrub_iphone_possessive_names(line: &str) -> String {
    let mut cur = line.to_string();
    for marker in ["'s iPhone", "\u{2019}s iPhone", "'s iPad", "\u{2019}s iPad"] {
        while let Some(idx) = cur.find(marker) {
            let prefix = &cur[..idx];
            let owner_start = prefix
                .rfind(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
                .map(|p| p + prefix[p..].chars().next().map_or(1, char::len_utf8))
                .unwrap_or(0);
            let end = idx + marker.len();
            if owner_start < idx {
                cur.replace_range(owner_start..end, NAME_REDACTED);
            } else {
                cur.replace_range(idx..end, NAME_REDACTED);
            }
        }
    }
    cur
}

fn hash_mac_addresses(line: &str, salt: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 17 <= bytes.len()
            && is_mac_at(bytes, i)
            && (i == 0 || !bytes[i - 1].is_ascii_hexdigit())
            && (i + 17 == bytes.len() || !bytes[i + 17].is_ascii_hexdigit())
        {
            out.push_str(&hash_mac_address(&line[i..i + 17], salt));
            i += 17;
            continue;
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_mac_at(b: &[u8], pos: usize) -> bool {
    for oct in 0..6 {
        let base = pos + oct * 3;
        if !b[base].is_ascii_hexdigit() || !b[base + 1].is_ascii_hexdigit() {
            return false;
        }
        if oct < 5 && b[base + 2] != b':' {
            return false;
        }
    }
    true
}

fn match_key_at(lower: &[u8], pos: usize, keys: &[&str]) -> Option<usize> {
    if pos > 0 && is_ident(lower[pos - 1]) {
        return None;
    }
    for &key in keys {
        let kb = key.as_bytes();
        if pos + kb.len() <= lower.len() && &lower[pos..pos + kb.len()] == kb {
            let end = pos + kb.len();
            if end == lower.len() || !is_ident(lower[end]) {
                return Some(kb.len());
            }
        }
    }
    None
}

fn find_val_span(bytes: &[u8], mut pos: usize) -> Option<(usize, usize, Option<u8>)> {
    if pos < bytes.len() && (bytes[pos] == b'"' || bytes[pos] == b'\'') {
        pos += 1;
    }
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    if pos >= bytes.len() || !matches!(bytes[pos], b'=' | b':') {
        return None;
    }
    pos += 1;
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    if pos >= bytes.len() {
        return None;
    }
    if matches!(bytes[pos], b'"' | b'\'') {
        let q = bytes[pos];
        let start = pos + 1;
        let mut cur = start;
        while cur < bytes.len() {
            if bytes[cur] == b'\\' && cur + 1 < bytes.len() {
                cur += 2;
                continue;
            }
            if bytes[cur] == q {
                return Some((start, cur, Some(q)));
            }
            cur += 1;
        }
        return Some((start, bytes.len(), None));
    }
    if bytes[pos..].starts_with(b"null") && (pos + 4 == bytes.len() || is_delim(bytes[pos + 4])) {
        return None;
    }
    let start = pos;
    let mut cur = start;
    while cur < bytes.len() && !is_delim(bytes[cur]) {
        cur += 1;
    }
    (cur > start).then_some((start, cur, None))
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_delim(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'\r' | b'\n' | b',' | b';' | b'"' | b'\'' | b'}' | b']' | b')'
    )
}

pub(super) struct SummaryParams<'a> {
    pub(super) created_epoch_s: u64,
    pub(super) device_id: Option<&'a str>,
    pub(super) os_version: &'a str,
    pub(super) privacy_scrubbed: bool,
    pub(super) crash_files: &'a [String],
    pub(super) has_shutdown_tail: bool,
    pub(super) log_file_count: usize,
    pub(super) raw_bytes: usize,
}

#[derive(Debug, Serialize)]
struct BundleSummary<'a> {
    schema: u32,
    created_epoch_s: u64,
    device_id: Option<&'a str>,
    os_version: &'a str,
    privacy_scrubbed: bool,
    crash_count: usize,
    crash_files: Vec<String>,
    has_shutdown_tail: bool,
    log_file_count: usize,
    raw_bytes: usize,
}

pub(super) fn build_bounded_summary_json(
    params: &SummaryParams<'_>,
) -> Result<Vec<u8>, LogBundleError> {
    let mut summary = BundleSummary {
        schema: 1,
        created_epoch_s: params.created_epoch_s,
        device_id: params.device_id,
        os_version: params.os_version,
        privacy_scrubbed: params.privacy_scrubbed,
        crash_count: params.crash_files.len(),
        crash_files: params.crash_files.to_vec(),
        has_shutdown_tail: params.has_shutdown_tail,
        log_file_count: params.log_file_count,
        raw_bytes: params.raw_bytes,
    };
    loop {
        let mut bytes = serde_json::to_vec(&summary)
            .map_err(|e| LogBundleError::Bundle(format!("serialize summary.json: {e}")))?;
        bytes.push(b'\n');
        if bytes.len() <= MAX_SUMMARY_JSON_BYTES {
            return Ok(bytes);
        }
        if summary.crash_files.pop().is_none() {
            return Err(LogBundleError::Bundle(format!(
                "summary.json exceeds {MAX_SUMMARY_JSON_BYTES} byte cap"
            )));
        }
    }
}
