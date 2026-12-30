// SPDX-License-Identifier: GPL-3.0-or-later
//! Linux `iw` / `ip` CLI builders and bounded subprocess backend for nearby Wi-Fi scanning.

#[cfg(target_os = "linux")]
use super::wifi_scan::{SCAN_ABORT_TIMEOUT, WifiScanBackend, is_scan_timeout_err};
#[cfg(target_os = "linux")]
use super::wifi_scan_parse::parse_iw_scan_ssids;
#[cfg(target_os = "linux")]
use crate::wifi::validate_iface_name;
#[cfg(target_os = "linux")]
use std::process::ExitStatus;
use std::sync::atomic::AtomicBool;
#[cfg(target_os = "linux")]
use std::sync::atomic::Ordering;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

/// POSIX waitpid 8-bit exit code for `iw` returning `-EBUSY` (`-16 & 0xff = 240`).
pub const IW_EXIT_EBUSY: i32 = 240;

/// POSIX waitpid 8-bit exit code for `iw` returning `-ENOENT` (`-2 & 0xff = 254`), emitted by
/// `NL80211_CMD_ABORT_SCAN` when no scan is active on the interface (already completed/idle).
pub const IW_EXIT_ENOENT: i32 = 254;

/// Classify the exit code of `iw dev <iface> scan abort`:
/// - `Some(0)`: active in-kernel scan aborted cleanly.
/// - `Some(254)` (`-ENOENT`): no scan active on `<iface>` (already finished/idle), treated as `Ok`.
/// - Any other exit code (e.g. `-EOPNOTSUPP` / `161`, `-EPERM`, or signal `None`): hard error.
pub fn classify_iw_scan_abort_exit(code: Option<i32>) -> Result<(), String> {
    match code {
        Some(0 | IW_EXIT_ENOENT) => Ok(()),
        Some(c) => Err(format!("iw scan abort failed (exit status: {c})")),
        None => Err("iw scan abort terminated by signal".to_string()),
    }
}

/// Construct exact `iw` CLI arguments for `iw dev <iface> scan [freq <mhz>...] [flush]`.
pub fn build_iw_scan_args(iface: &str, freqs_mhz: &[u16], flush: bool) -> Vec<String> {
    let mut args = Vec::with_capacity(3 + usize::from(!freqs_mhz.is_empty()) + freqs_mhz.len() + 1);
    args.push("dev".to_string());
    args.push(iface.to_string());
    args.push("scan".to_string());
    if !freqs_mhz.is_empty() {
        args.push("freq".to_string());
        for &mhz in freqs_mhz {
            args.push(mhz.to_string());
        }
    }
    if flush {
        args.push("flush".to_string());
    }
    args
}

/// Construct exact `iw` CLI arguments for `iw dev <iface> scan abort`.
pub fn build_iw_scan_abort_args(iface: &str) -> Vec<String> {
    vec![
        "dev".to_string(),
        iface.to_string(),
        "scan".to_string(),
        "abort".to_string(),
    ]
}

/// Production Linux [`WifiScanBackend`] invoking `iw` and `ip` with bounded timeouts and zero
/// leaked child processes.
#[cfg(target_os = "linux")]
pub struct LinuxWifiScanBackend;

#[cfg(target_os = "linux")]
impl WifiScanBackend for LinuxWifiScanBackend {
    fn del_vif(&self, scan_vif: &str) -> Result<(), String> {
        run_short_cmd_bounded("iw", &["dev", scan_vif, "del"], Duration::from_secs(2))
    }

    fn add_managed_vif(&self, ap_iface: &str, scan_vif: &str) -> Result<(), String> {
        run_short_cmd_bounded(
            "iw",
            &[
                "dev",
                ap_iface,
                "interface",
                "add",
                scan_vif,
                "type",
                "managed",
            ],
            Duration::from_secs(3),
        )
    }

    fn link_up(&self, scan_vif: &str) -> Result<(), String> {
        run_short_cmd_bounded(
            "ip",
            &["link", "set", "dev", scan_vif, "up"],
            Duration::from_secs(3),
        )
    }

    fn link_down(&self, scan_vif: &str) -> Result<(), String> {
        run_short_cmd_bounded(
            "ip",
            &["link", "set", "dev", scan_vif, "down"],
            Duration::from_secs(2),
        )
    }

    fn abort_scan(&self, iface: &str) -> Result<(), String> {
        abort_scan_linux(iface)
    }

    fn run_iw_scan(
        &self,
        iface: &str,
        freqs_mhz: &[u16],
        flush: bool,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<String, String> {
        run_iw_scan_linux(iface, freqs_mhz, flush, timeout, cancel)
    }
}

/// Scan nearby visible Wi-Fi SSIDs on `iface` using bounded `iw dev <iface> scan` (Linux only;
/// returns an empty list gracefully when `iw` is absent or scanning is unavailable).
pub fn scan_nearby_ssids(iface: &str) -> Vec<String> {
    let never = AtomicBool::new(false);
    scan_nearby_ssids_cancelable(iface, &never)
}

/// Cancel-aware nearby Wi-Fi SSID scanner aborting `iw dev <iface> scan` within `<= 25 ms` when
/// `cancel` is asserted (used by STA away-from-home pre-filtering with a 4 s cap).
#[cfg(target_os = "linux")]
pub fn scan_nearby_ssids_cancelable(iface: &str, cancel: &AtomicBool) -> Vec<String> {
    if cancel.load(Ordering::Acquire) || validate_iface_name(iface).is_err() {
        return Vec::new();
    }
    match run_iw_scan_linux(iface, &[], false, Duration::from_secs(4), cancel) {
        Ok(raw) => parse_iw_scan_ssids(&raw),
        Err(e) => {
            if is_scan_timeout_err(&e) && !cancel.load(Ordering::Acquire) {
                let _ = abort_scan_linux(iface);
            }
            Vec::new()
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn scan_nearby_ssids_cancelable(_iface: &str, _cancel: &AtomicBool) -> Vec<String> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn abort_scan_linux(iface: &str) -> Result<(), String> {
    validate_iface_name(iface).map_err(|e| format!("Invalid scan interface: {e}"))?;
    let args = build_iw_scan_abort_args(iface);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let st = run_short_cmd_status_bounded("iw", &arg_refs, SCAN_ABORT_TIMEOUT)?;
    classify_iw_scan_abort_exit(st.code())
}

#[cfg(target_os = "linux")]
fn run_short_cmd_bounded(bin: &str, args: &[&str], timeout: Duration) -> Result<(), String> {
    let st = run_short_cmd_status_bounded(bin, args, timeout)?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("{bin} failed ({st})"))
    }
}

#[cfg(target_os = "linux")]
fn run_short_cmd_status_bounded(
    bin: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<ExitStatus, String> {
    use std::process::{Command, Stdio};

    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn {bin}: {e}"))?;

    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return Ok(st),
            Ok(None) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(15));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{bin} timed out"));
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn run_iw_scan_linux(
    iface: &str,
    freqs_mhz: &[u16],
    flush: bool,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<String, String> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    if cancel.load(Ordering::Acquire) {
        return Err("Scan cancelled".to_string());
    }
    validate_iface_name(iface).map_err(|e| format!("Invalid scan interface: {e}"))?;

    let mut cmd = Command::new("iw");
    cmd.args(build_iw_scan_args(iface, freqs_mhz, flush));
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Unable to run Wi-Fi scan: {e}"))?;

    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("Unable to read scan output".to_string());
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
            break Err("Scan cancelled".to_string());
        }
        match child.try_wait() {
            Ok(Some(st)) if st.success() => break Ok(()),
            // `iw` returns `-EBUSY` (-16), which POSIX waitpid masks to exit code 240.
            Ok(Some(st)) if st.code() == Some(IW_EXIT_EBUSY) => {
                break Err("Wi-Fi scan busy (exit status: 240)".to_string());
            }
            Ok(Some(st)) => break Err(format!("Wi-Fi scan failed ({st})")),
            Ok(None) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break Err("Wi-Fi scan timed out".to_string());
            }
        }
    };
    let raw = reader.join().unwrap_or_default();
    res?;
    Ok(String::from_utf8_lossy(&raw).into_owned())
}
