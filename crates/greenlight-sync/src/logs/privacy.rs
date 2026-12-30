// SPDX-License-Identifier: GPL-3.0-or-later
//! On-car public-upload privacy scrubber for drive diagnostic logs.
//!
//! Always applies unconditional secret redaction ([`super::redact_log_bytes`]) first, and when
//! `enabled` is true (default for public HTTPS telemetry uploads) additionally scrubs:
//! - GPS NMEA-0183 sentences and numeric `lat`/`lon`/`latitude`/`longitude` coordinates
//! - Phone friendly names (`phone_name`, `device_name`, `bt_name`, `<Name>'s iPhone`)
//! - Home / saved & SoftAP Wi-Fi SSIDs (multi-word known SSIDs, `iw dev` `ssid` lines, and KV fields)
//! - Bluetooth / Wi-Fi MAC addresses (replaced by deterministic salted hash `bt#<8-hex>`)
//! - Temporary home/lab private RFC1918 IPv4 addresses outside the `192.168.100.x` CarPlay AP subnet
//! - 17-character vehicle VIN fields (`vin=...` / `"vin": ...`)

use super::redact::redact_log_bytes;
use crate::crypto::Sha256;
use std::net::Ipv4Addr;

const GPS_REDACTED: &str = "<gps-redacted>";
const NAME_REDACTED: &str = "<name-redacted>";
const SSID_REDACTED: &str = "<ssid-redacted>";
const VIN_REDACTED: &str = "<vin-redacted>";
const IP_REDACTED: &str = "<ip-redacted>";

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

const NMEA_TALKERS: &[&str] = &["GP", "GN", "GL", "GA", "GB", "BD", "GQ"];
const NMEA_SENTENCES: &[&str] = &["GGA", "RMC", "VTG", "GLL", "GNS", "GSA", "GSV", "ZDA"];

const OWNER_STOP_WORDS: &[&str] = &[
    "peer",
    "device",
    "phone",
    "client",
    "name",
    "connected",
    "disconnected",
    "rejoined",
    "paired",
    "connecting",
    "pairing",
    "from",
    "to",
    "by",
    "for",
    "with",
    "on",
    "of",
    "at",
    "in",
    "via",
    "the",
    "and",
    "or",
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
        cur = scrub_kv_group(&cur, GPS_KEYS, GPS_REDACTED, false);
        cur = scrub_kv_group(&cur, NAME_KEYS, NAME_REDACTED, false);
        cur = scrub_kv_group(&cur, VIN_KEYS, VIN_REDACTED, false);
        cur = scrub_iw_ssid_line(&cur);
        cur = scrub_known_ssids(&cur, &known_ssids);
        cur = scrub_kv_group(&cur, SSID_KEYS, SSID_REDACTED, true);
        cur = scrub_iphone_possessive_names(&cur);
        cur = hash_mac_addresses(&cur, &cfg.mac_hash_salt);
        cur = scrub_private_ipv4s(&cur);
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
    let mut search_from = 0usize;
    while search_from < cur.len() {
        let Some(rel) = cur[search_from..].find('$') else {
            break;
        };
        let pos = search_from + rel;
        if pos + 7 <= cur.len()
            && cur.as_bytes()[pos + 6] == b','
            && cur.as_bytes()[pos + 1..pos + 6]
                .iter()
                .all(u8::is_ascii_alphabetic)
        {
            let talker = cur[pos + 1..pos + 3].to_ascii_uppercase();
            let sentence = cur[pos + 3..pos + 6].to_ascii_uppercase();
            if NMEA_TALKERS.contains(&talker.as_str())
                && NMEA_SENTENCES.contains(&sentence.as_str())
            {
                let payload_start = pos + 7;
                let rest = &cur[payload_start..];
                let end_rel = rest
                    .find(['\r', '\n', '"', '\'', ' '])
                    .unwrap_or(rest.len());
                let end = payload_start + end_rel;
                cur.replace_range(payload_start..end, GPS_REDACTED);
                search_from = payload_start + GPS_REDACTED.len();
                continue;
            }
        }
        search_from = pos + 1;
    }
    cur
}

fn scrub_known_ssids(line: &str, known_ssids: &[&str]) -> String {
    let mut cur = line.to_string();
    for &ssid in known_ssids {
        if !cur.contains(ssid) {
            continue;
        }
        let require_boundaries = ssid.is_ascii() && ssid.len() <= 4;
        cur = replace_ssid_safe(&cur, ssid, require_boundaries);
    }
    cur
}

fn replace_ssid_safe(line: &str, ssid: &str, require_boundaries: bool) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        // Never corrupt existing redaction placeholders like `<gps-redacted>`.
        if bytes[i] == b'<'
            && let Some(rel_end) = line[i..].find('>')
            && line[i..=i + rel_end].contains("redacted")
        {
            out.push_str(&line[i..=i + rel_end]);
            i += rel_end + 1;
            continue;
        }
        if line[i..].starts_with(ssid) {
            let end = i + ssid.len();
            let left_ok = !require_boundaries || i == 0 || !is_ident(bytes[i - 1]);
            let right_ok = !require_boundaries
                || end == bytes.len()
                || (!is_ident(bytes[end])
                    && !matches!(bytes[end], b'=' | b':')
                    && !(bytes[end] == b'"' && bytes.get(end + 1) == Some(&b':')));
            if left_ok && right_ok {
                out.push_str(SSID_REDACTED);
                i = end;
                continue;
            }
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Scrub tab/space-indented `iw dev` lines of the form `\tssid <multi-word SSID>`.
fn scrub_iw_ssid_line(line: &str) -> String {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let lead = line.len() - trimmed.len();
    if lead > 0
        && trimmed.len() > 5
        && trimmed.as_bytes()[..4].eq_ignore_ascii_case(b"ssid")
        && matches!(trimmed.as_bytes()[4], b' ' | b'\t')
    {
        let val = trimmed[4..].trim_start_matches([' ', '\t']);
        let val_trimmed = val.trim_end_matches(['\r', ' ', '\t']);
        if !val_trimmed.is_empty()
            && val_trimmed != "MZD-AP"
            && val_trimmed != SSID_REDACTED
            && !val_trimmed.starts_with(['=', ':'])
        {
            let sep_end = line.len() - val.len();
            let cr = if line.ends_with('\r') { "\r" } else { "" };
            return format!("{}{SSID_REDACTED}{cr}", &line[..sep_end]);
        }
    }
    line.to_string()
}

fn scrub_kv_group(line: &str, keys: &[&str], replacement: &str, is_ssid: bool) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let lower = line.to_ascii_lowercase();
    let lb = lower.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if let Some(klen) = match_key_at(lb, i, keys)
            && let Some((vstart, vend, quote)) = find_val_span(bytes, i + klen, is_ssid)
        {
            let val = &line[vstart..vend];
            if is_ssid && val == "MZD-AP" {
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
    const MARKERS: &[&str] = &[
        "'s iphone",
        "\u{2019}s iphone",
        "s' iphone",
        "s\u{2019} iphone",
        "'s ipad",
        "\u{2019}s ipad",
        "s' ipad",
        "s\u{2019} ipad",
    ];
    let mut cur = line.to_string();
    for &marker in MARKERS {
        let mut search_from = 0usize;
        while search_from < cur.len() {
            let Some((idx, end)) = find_ascii_ci_from(&cur, marker, search_from) else {
                break;
            };
            let owner_start = find_possessive_owner_start(&cur[..idx]);
            let span_start = if owner_start < idx { owner_start } else { idx };
            cur.replace_range(span_start..end, NAME_REDACTED);
            search_from = span_start + NAME_REDACTED.len();
        }
    }
    cur
}

fn find_ascii_ci_from(haystack: &str, needle_lower: &str, start: usize) -> Option<(usize, usize)> {
    let nb = needle_lower.as_bytes();
    let hb = haystack.as_bytes();
    if nb.is_empty() || start + nb.len() > hb.len() {
        return None;
    }
    let mut i = start;
    while i + nb.len() <= hb.len() {
        if haystack.is_char_boundary(i)
            && haystack.is_char_boundary(i + nb.len())
            && hb[i..i + nb.len()]
                .iter()
                .zip(nb.iter())
                .all(|(&a, &b)| a.to_ascii_lowercase() == b)
        {
            return Some((i, i + nb.len()));
        }
        i += 1;
    }
    None
}

fn find_possessive_owner_start(prefix: &str) -> usize {
    let mut owner_start = prefix.len();
    let mut words_taken = 0usize;
    let mut cursor = prefix.len();

    while cursor > 0 && words_taken < 3 {
        let sub = &prefix[..cursor];
        let Some(last_ch) = sub.chars().next_back() else {
            break;
        };
        if words_taken > 0 {
            if last_ch != ' ' {
                break;
            }
            cursor -= 1;
        }
        let word_end = cursor;
        let word_start = prefix[..word_end]
            .rfind(|c: char| !c.is_alphanumeric() && c != '-' && c != '_' && c != '.')
            .map(|p| p + prefix[p..].chars().next().map_or(1, char::len_utf8))
            .unwrap_or(0);
        if word_start == word_end {
            break;
        }
        let word = &prefix[word_start..word_end];
        if words_taken > 0 && is_owner_stop_word(word) {
            break;
        }
        owner_start = word_start;
        cursor = word_start;
        words_taken += 1;
    }
    owner_start
}

fn is_owner_stop_word(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    OWNER_STOP_WORDS.contains(&lower.as_str())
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

/// Redact private RFC1918 home/lab STA IPv4s (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`)
/// while preserving the `192.168.100.0/24` CarPlay SoftAP subnet, loopback, and link-local IPs.
fn scrub_private_ipv4s(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit()
            && (i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'.'))
            && let Some((end, ip)) = parse_ipv4_at(bytes, i)
            && (end == bytes.len() || (!bytes[end].is_ascii_alphanumeric() && bytes[end] != b'.'))
            && is_home_lan_private_ipv4(ip)
        {
            out.push_str(IP_REDACTED);
            i = end;
            continue;
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn parse_ipv4_at(b: &[u8], start: usize) -> Option<(usize, Ipv4Addr)> {
    let mut pos = start;
    let mut octets = [0u8; 4];
    for (idx, slot) in octets.iter_mut().enumerate() {
        let seg_start = pos;
        let mut val: u16 = 0;
        while pos < b.len() && b[pos].is_ascii_digit() && pos - seg_start < 3 {
            val = val * 10 + u16::from(b[pos] - b'0');
            pos += 1;
        }
        let len = pos - seg_start;
        if len == 0 || (len > 1 && b[seg_start] == b'0') || val > 255 {
            return None;
        }
        *slot = val as u8;
        if idx < 3 {
            if pos >= b.len() || b[pos] != b'.' {
                return None;
            }
            pos += 1;
        }
    }
    Some((pos, Ipv4Addr::from(octets)))
}

#[inline]
fn is_home_lan_private_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168 && c != 100)
}

fn find_val_span(
    bytes: &[u8],
    mut pos: usize,
    multi_word: bool,
) -> Option<(usize, usize, Option<u8>)> {
    if pos < bytes.len() && (bytes[pos] == b'"' || bytes[pos] == b'\'') {
        pos += 1;
    }
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    if pos < bytes.len() && matches!(bytes[pos], b'=' | b':') {
        pos += 1;
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
            pos += 1;
        }
    } else if !(multi_word && pos < bytes.len() && matches!(bytes[pos], b'"' | b'\'')) {
        return None;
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
    while cur < bytes.len() {
        if is_hard_delim(bytes[cur]) {
            // Preserve internal apostrophes in unquoted multi-word SSIDs (e.g. `ssid=Bob's Cafe`).
            let is_inner_apostrophe = multi_word
                && bytes[cur] == b'\''
                && cur > start
                && cur + 1 < bytes.len()
                && bytes[cur - 1].is_ascii_alphanumeric()
                && bytes[cur + 1].is_ascii_alphanumeric();
            if !is_inner_apostrophe {
                break;
            }
        }
        if matches!(bytes[cur], b' ' | b'\t') {
            if !multi_word {
                break;
            }
            let mut next = cur;
            while next < bytes.len() && matches!(bytes[next], b' ' | b'\t') {
                next += 1;
            }
            if next >= bytes.len() || is_hard_delim(bytes[next]) || starts_kv_token(&bytes[next..])
            {
                break;
            }
            cur = next;
            continue;
        }
        cur += 1;
    }
    (cur > start).then_some((start, cur, None))
}

fn starts_kv_token(slice: &[u8]) -> bool {
    let Some(&first) = slice.first() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    let mut i = 1usize;
    while i < slice.len() && i < 32 && (slice[i].is_ascii_alphanumeric() || slice[i] == b'_') {
        i += 1;
    }
    slice.get(i) == Some(&b'=')
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_hard_delim(b: u8) -> bool {
    matches!(
        b,
        b'\r' | b'\n' | b',' | b';' | b'"' | b'\'' | b'}' | b']' | b')'
    )
}

fn is_delim(b: u8) -> bool {
    matches!(b, b' ' | b'\t') || is_hard_delim(b)
}
