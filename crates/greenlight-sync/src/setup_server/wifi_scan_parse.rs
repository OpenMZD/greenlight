// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure `iw dev <iface> scan` output parser: classifies WPA3 / WPA2 / 802.1X / Open security,
//! unescapes `\xNN` UTF-8 SSID bytes, filters hidden/blank and excluded CarPlay SoftAP SSIDs,
//! deduplicates BSSIDs by strongest RSSI, and sorts descending by signal strength.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Classified Wi-Fi security advertised by a nearby BSS in `iw dev <iface> scan`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WifiScanSecurity {
    Open,
    Wpa2,
    Wpa3,
    Enterprise,
}

impl WifiScanSecurity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Wpa3 => "WPA3",
            Self::Wpa2 => "WPA2",
            Self::Enterprise => "802.1X",
            Self::Open => "Open",
        }
    }

    /// Matching Companion UI `auth_type` segment value when a user taps this scanned network.
    pub fn auth_type_hint(self) -> &'static str {
        match self {
            Self::Enterprise => "eap_peap",
            Self::Wpa3 | Self::Wpa2 | Self::Open => "wpa_psk",
        }
    }
}

/// Deduplicated nearby Wi-Fi network discovered via `iw scan`, sorted by descending signal strength.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScannedWifiNetwork {
    pub ssid: String,
    pub rssi_dbm: i32,
    pub security: WifiScanSecurity,
}

#[derive(Debug, Clone, Copy, Default)]
struct BssSecurityAcc {
    /// Privacy capability bit or RSN/WPA IE header observed (fallback when no explicit
    /// `Authentication suites:` line is present).
    implied_encrypted: bool,
    /// Explicit RFC 8110 `OWE` (Enhanced Open, passwordless) suite observed.
    saw_owe: bool,
    /// Strongest explicit authenticated suite (`PSK`, `SAE`, or `802.1X`/`Suite-B`/`EAP`).
    explicit_suite: Option<WifiScanSecurity>,
}

impl BssSecurityAcc {
    fn record_explicit(&mut self, level: WifiScanSecurity) {
        self.explicit_suite = Some(match self.explicit_suite {
            Some(prev) if prev > level => prev,
            _ => level,
        });
    }

    fn resolve(self) -> WifiScanSecurity {
        if let Some(sec) = self.explicit_suite {
            sec
        } else if self.saw_owe {
            WifiScanSecurity::Open
        } else if self.implied_encrypted {
            WifiScanSecurity::Wpa2
        } else {
            WifiScanSecurity::Open
        }
    }
}

struct BssAcc {
    seen: bool,
    ssid: Option<String>,
    rssi_dbm: i32,
    sec: BssSecurityAcc,
}

impl Default for BssAcc {
    fn default() -> Self {
        Self {
            seen: false,
            ssid: None,
            rssi_dbm: -100,
            sec: BssSecurityAcc::default(),
        }
    }
}

impl BssAcc {
    fn reset(&mut self) {
        self.seen = true;
        self.ssid = None;
        self.rssi_dbm = -100;
        self.sec = BssSecurityAcc::default();
    }

    fn flush_into(
        &mut self,
        best: &mut BTreeMap<String, (i32, WifiScanSecurity)>,
        exclude_ssids: &[&str],
    ) {
        if !self.seen {
            return;
        }
        let Some(ssid) = self.ssid.take() else {
            return;
        };
        if ssid == "MZD-AP" || exclude_ssids.iter().any(|ex| *ex == ssid) {
            return;
        }
        let rssi = self.rssi_dbm;
        let sec = self.sec.resolve();
        best.entry(ssid)
            .and_modify(|(prev_rssi, prev_sec)| {
                if rssi > *prev_rssi || (rssi == *prev_rssi && sec > *prev_sec) {
                    *prev_rssi = rssi;
                    *prev_sec = sec;
                }
            })
            .or_insert((rssi, sec));
    }
}

/// Parse one raw `iw dev <iface> scan` output chunk and merge its BSS records into `best`,
/// deduplicating by strongest RSSI (and strongest security on tie) while excluding `MZD-AP` and
/// caller-specified `exclude_ssids`.
pub(super) fn merge_iw_scan_networks_excluding(
    best: &mut BTreeMap<String, (i32, WifiScanSecurity)>,
    raw: &str,
    exclude_ssids: &[&str],
) {
    let mut cur = BssAcc::default();
    let mut in_sec_ie = false;

    for raw_line in raw.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        // Real `iw scan` BSS headers start strictly at column 0 (`BSS xx:xx:...`), whereas
        // child IEs like `\tBSS Load:` (IE 11) and `\tBSS Max Idle Period:` (IE 90) are indented.
        if line.starts_with("BSS ") {
            cur.flush_into(best, exclude_ssids);
            cur.reset();
            in_sec_ie = false;
            continue;
        }
        if !cur.seen {
            continue;
        }
        let lead_trimmed = line.trim_start();
        if let Some(rest) = lead_trimmed.strip_prefix("SSID:") {
            in_sec_ie = false;
            // Strip at most the single `iw` separator space after `SSID:` so intentional leading
            // or trailing spaces in valid UTF-8 SSIDs are preserved verbatim.
            let raw_ssid = rest.strip_prefix(' ').unwrap_or(rest);
            if let Some(ssid) = unescape_iw_ssid(raw_ssid)
                && !ssid.trim().is_empty()
                && !ssid.bytes().any(|b| b < 0x20 || b == 0x7f)
            {
                cur.ssid = Some(ssid);
            }
            continue;
        }
        let trimmed = lead_trimmed.trim_end();
        if let Some(rest) = trimmed.strip_prefix("capability:") {
            in_sec_ie = false;
            if rest.split_whitespace().any(|tok| tok == "Privacy") {
                cur.sec.implied_encrypted = true;
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("signal:") {
            in_sec_ie = false;
            let num_str = rest.split_whitespace().next().unwrap_or("");
            if let Ok(val) = num_str.parse::<f32>()
                && val.is_finite()
            {
                cur.rssi_dbm = val.clamp(-120.0, 0.0).round() as i32;
            }
            continue;
        }
        if trimmed.starts_with("RSN:") || trimmed.starts_with("WPA:") {
            cur.sec.implied_encrypted = true;
            in_sec_ie = true;
            continue;
        }
        if let Some(after_star) = trimmed.strip_prefix('*') {
            if in_sec_ie
                && let Some(suites_raw) = after_star.trim().strip_prefix("Authentication suites:")
            {
                let upper = suites_raw.to_ascii_uppercase();
                if upper.contains("802.1X") || upper.contains("SUITE-B") || upper.contains("EAP") {
                    cur.sec.record_explicit(WifiScanSecurity::Enterprise);
                }
                for tok in upper.split(|c: char| !c.is_ascii_alphanumeric()) {
                    match tok {
                        "SAE" => cur.sec.record_explicit(WifiScanSecurity::Wpa3),
                        "PSK" => cur.sec.record_explicit(WifiScanSecurity::Wpa2),
                        "OWE" => cur.sec.saw_owe = true,
                        _ => {}
                    }
                }
            }
            continue;
        }
        in_sec_ie = false;
    }
    cur.flush_into(best, exclude_ssids);
}

/// Finalize a deduplicated network map into the top 24 networks sorted by strongest RSSI (descending)
/// and SSID (ascending).
pub(super) fn finalize_scanned_networks(
    best: BTreeMap<String, (i32, WifiScanSecurity)>,
) -> Vec<ScannedWifiNetwork> {
    let mut items: Vec<ScannedWifiNetwork> = best
        .into_iter()
        .map(|(ssid, (rssi_dbm, security))| ScannedWifiNetwork {
            ssid,
            rssi_dbm,
            security,
        })
        .collect();
    items.sort_by(|a, b| {
        b.rssi_dbm
            .cmp(&a.rssi_dbm)
            .then_with(|| a.ssid.cmp(&b.ssid))
    });
    items.truncate(24);
    items
}

/// Parse raw `iw dev <iface> scan` output into deduplicated nearby networks ordered by strongest
/// RSSI (descending dBm), classifying WPA3 / WPA2 / 802.1X / Open and excluding `MZD-AP` plus any
/// caller-specified `exclude_ssids` (such as the car's live CarPlay SoftAP SSID).
pub fn parse_iw_scan_networks_excluding(
    raw: &str,
    exclude_ssids: &[&str],
) -> Vec<ScannedWifiNetwork> {
    let mut best: BTreeMap<String, (i32, WifiScanSecurity)> = BTreeMap::new();
    merge_iw_scan_networks_excluding(&mut best, raw, exclude_ssids);
    finalize_scanned_networks(best)
}

/// Parse raw `iw dev <iface> scan` output into deduplicated nearby networks (excluding `MZD-AP`).
pub fn parse_iw_scan_networks(raw: &str) -> Vec<ScannedWifiNetwork> {
    parse_iw_scan_networks_excluding(raw, &[])
}

/// Parse raw `iw dev <iface> scan` output into unique visible SSIDs ordered by strongest signal
/// (descending dBm), unescaping `\xNN` UTF-8 bytes and excluding `MZD-AP`.
pub fn parse_iw_scan_ssids(raw: &str) -> Vec<String> {
    parse_iw_scan_networks(raw)
        .into_iter()
        .map(|n| n.ssid)
        .collect()
}

/// Unescape `iw` `\xNN` hex-escaped UTF-8 SSID sequences (e.g. `\xf0\x9f\x8d\x82` -> `🍂`).
pub fn unescape_iw_ssid(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1] == b'x'
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 2]), hex_nibble(bytes[i + 3]))
        {
            out.push((hi << 4) | lo);
            i += 4;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    if out.len() > 32 {
        return None;
    }
    String::from_utf8(out).ok()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
