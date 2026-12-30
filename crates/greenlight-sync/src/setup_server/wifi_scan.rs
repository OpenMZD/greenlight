// SPDX-License-Identifier: GPL-3.0-or-later
//! Optional nearby Wi-Fi SSID scanner (`iw dev <iface> scan`) for the parked Kodo Companion UI,
//! with safe UTF-8 `\xNN` unescaping, RSSI ordering, and CarPlay SoftAP `"MZD-AP"` exclusion.

use std::collections::BTreeMap;

/// Parse raw `iw dev <iface> scan` output into unique visible SSIDs ordered by strongest signal
/// (descending dBm), unescaping `\xNN` UTF-8 bytes and excluding `MZD-AP`.
pub fn parse_iw_scan_ssids(raw: &str) -> Vec<String> {
    let mut best_rssi: BTreeMap<String, i32> = BTreeMap::new();
    let mut cur_rssi: i32 = -100;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("BSS ") {
            cur_rssi = -100;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("signal:") {
            let num_str = rest.split_whitespace().next().unwrap_or("");
            if let Ok(val) = num_str.parse::<f32>() {
                cur_rssi = val.round() as i32;
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("SSID:") {
            let raw_ssid = rest.trim_start_matches(' ');
            if raw_ssid.is_empty() {
                continue;
            }
            let Some(ssid) = unescape_iw_ssid(raw_ssid) else {
                continue;
            };
            if ssid.is_empty() || ssid == "MZD-AP" || ssid.bytes().any(|b| b < 0x20 || b == 0x7f) {
                continue;
            }
            best_rssi
                .entry(ssid)
                .and_modify(|prev| {
                    if cur_rssi > *prev {
                        *prev = cur_rssi;
                    }
                })
                .or_insert(cur_rssi);
        }
    }

    let mut items: Vec<(String, i32)> = best_rssi.into_iter().collect();
    items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    items.into_iter().map(|(s, _)| s).take(24).collect()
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

/// Scan nearby visible Wi-Fi SSIDs on `iface` using bounded `iw dev <iface> scan` (Linux only;
/// returns an empty list gracefully when `iw` is absent or scanning is unavailable).
pub fn scan_nearby_ssids(iface: &str) -> Vec<String> {
    let never = std::sync::atomic::AtomicBool::new(false);
    scan_nearby_ssids_cancelable(iface, &never)
}

/// Cancel-aware nearby Wi-Fi SSID scanner aborting `iw dev <iface> scan` within `<= 25 ms` when
/// `cancel` is asserted (e.g. car shifts out of Park while Companion UI is open).
#[cfg(target_os = "linux")]
pub fn scan_nearby_ssids_cancelable(
    iface: &str,
    cancel: &std::sync::atomic::AtomicBool,
) -> Vec<String> {
    use crate::wifi::validate_iface_name;
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    if cancel.load(Ordering::Acquire) || validate_iface_name(iface).is_err() {
        return Vec::new();
    }
    let Ok(mut child) = Command::new("iw")
        .args(["dev", iface, "scan"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Vec::new();
    };
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.take(256 * 1024).read_to_end(&mut buf);
        buf
    });
    let start = Instant::now();
    let timeout = Duration::from_secs(4);
    let exited_ok = loop {
        if cancel.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
            break false;
        }
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let raw = reader.join().unwrap_or_default();
    if !exited_ok {
        return Vec::new();
    }
    parse_iw_scan_ssids(&String::from_utf8_lossy(&raw))
}

#[cfg(not(target_os = "linux"))]
pub fn scan_nearby_ssids_cancelable(
    _iface: &str,
    _cancel: &std::sync::atomic::AtomicBool,
) -> Vec<String> {
    Vec::new()
}
