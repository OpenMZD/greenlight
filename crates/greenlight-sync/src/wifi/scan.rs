// SPDX-License-Identifier: GPL-3.0-or-later
//! Minimal cancelable `iw dev <iface> scan` SSID pre-filter for away-from-home STA sync.

use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
#[cfg(target_os = "linux")]
use std::sync::atomic::Ordering;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

/// Cancel-aware nearby Wi-Fi SSID scanner aborting `iw dev <iface> scan` within `<= 25 ms` when
/// `cancel` is asserted (used by STA away-from-home pre-filtering with a 4 s cap).
#[cfg(target_os = "linux")]
pub fn scan_nearby_ssids_cancelable(iface: &str, cancel: &AtomicBool) -> Vec<String> {
    if cancel.load(Ordering::Acquire) || super::validate_iface_name(iface).is_err() {
        return Vec::new();
    }
    match run_iw_scan_linux(iface, Duration::from_secs(4), cancel) {
        Ok(raw) => parse_iw_scan_ssids(&raw),
        Err(timed_out) => {
            if timed_out && !cancel.load(Ordering::Acquire) {
                abort_scan_best_effort(iface);
            }
            Vec::new()
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn scan_nearby_ssids_cancelable(_iface: &str, _cancel: &AtomicBool) -> Vec<String> {
    Vec::new()
}

/// Parse raw `iw dev <iface> scan` output into unique visible SSIDs ordered by strongest signal
/// (descending dBm), unescaping `\xNN` UTF-8 bytes and excluding `MZD-AP`.
pub fn parse_iw_scan_ssids(raw: &str) -> Vec<String> {
    let mut best: BTreeMap<String, i32> = BTreeMap::new();
    let mut seen = false;
    let mut cur_ssid: Option<String> = None;
    let mut cur_rssi = -100i32;

    let flush = |best: &mut BTreeMap<String, i32>, seen: bool, ssid: Option<String>, rssi: i32| {
        if !seen {
            return;
        }
        let Some(ssid) = ssid else {
            return;
        };
        if ssid == "MZD-AP" {
            return;
        }
        best.entry(ssid)
            .and_modify(|prev| {
                if rssi > *prev {
                    *prev = rssi;
                }
            })
            .or_insert(rssi);
    };

    for raw_line in raw.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.starts_with("BSS ") {
            flush(&mut best, seen, cur_ssid.take(), cur_rssi);
            seen = true;
            cur_rssi = -100;
            continue;
        }
        if !seen {
            continue;
        }
        let lead_trimmed = line.trim_start();
        if let Some(rest) = lead_trimmed.strip_prefix("SSID:") {
            let raw_ssid = rest.strip_prefix(' ').unwrap_or(rest);
            if let Some(ssid) = unescape_iw_ssid(raw_ssid)
                && !ssid.trim().is_empty()
                && !ssid.bytes().any(|b| b < 0x20 || b == 0x7f)
            {
                cur_ssid = Some(ssid);
            }
            continue;
        }
        if let Some(rest) = lead_trimmed.trim_end().strip_prefix("signal:") {
            let num_str = rest.split_whitespace().next().unwrap_or("");
            if let Ok(val) = num_str.parse::<f32>()
                && val.is_finite()
            {
                cur_rssi = val.clamp(-120.0, 0.0).round() as i32;
            }
        }
    }
    flush(&mut best, seen, cur_ssid.take(), cur_rssi);

    let mut items: Vec<(String, i32)> = best.into_iter().collect();
    items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    items.truncate(24);
    items.into_iter().map(|(ssid, _)| ssid).collect()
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

#[cfg(target_os = "linux")]
fn run_iw_scan_linux(iface: &str, timeout: Duration, cancel: &AtomicBool) -> Result<String, bool> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let mut child = Command::new("iw")
        .args(["dev", iface, "scan"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| false)?;

    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(false);
    };
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.take(512 * 1024).read_to_end(&mut buf);
        buf
    });
    let start = Instant::now();
    let res = loop {
        if cancel.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
            break Err(false);
        }
        match child.try_wait() {
            Ok(Some(st)) if st.success() => break Ok(()),
            Ok(Some(_)) => break Err(false),
            Ok(None) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(true);
            }
        }
    };
    let raw = reader.join().unwrap_or_default();
    res?;
    Ok(String::from_utf8_lossy(&raw).into_owned())
}

#[cfg(target_os = "linux")]
fn abort_scan_best_effort(iface: &str) {
    use std::process::{Command, Stdio};

    let Ok(mut child) = Command::new("iw")
        .args(["dev", iface, "scan", "abort"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if start.elapsed() < Duration::from_millis(500) => {
                std::thread::sleep(Duration::from_millis(15));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}
