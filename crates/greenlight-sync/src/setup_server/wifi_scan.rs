// SPDX-License-Identifier: GPL-3.0-or-later
//! Nearby Wi-Fi scanner for the parked Kodo Companion UI and STA away-from-home pre-filtering.
//!
//! Supports direct scanning on a dedicated non-AP STA interface (e.g. USB `wlan1`) with
//! serialized access and bounded `iw dev <iface> scan abort` recovery. Single-radio WL1285Q
//! boots (`wl128x-fw-5-sr.bin` SR-only) leave CarPlay SoftAP untouched and use Companion's
//! manual SSID entry instead of creating a second managed VIF.

#[cfg(target_os = "linux")]
pub use super::wifi_scan_linux::LinuxWifiScanBackend;
pub use super::wifi_scan_linux::{
    IW_EXIT_EBUSY, IW_EXIT_ENOENT, build_iw_scan_abort_args, build_iw_scan_args,
    classify_iw_scan_abort_exit, scan_nearby_ssids, scan_nearby_ssids_cancelable,
};
pub use super::wifi_scan_parse::{
    ScannedWifiNetwork, WifiScanSecurity, parse_iw_scan_networks, parse_iw_scan_networks_excluding,
    parse_iw_scan_ssids, unescape_iw_ssid,
};

use crate::wifi::validate_iface_name;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Bounded timeout for Companion scans on a dedicated non-AP STA interface such as `wlan1` (10 s).
pub const DEDICATED_SCAN_TIMEOUT: Duration = Duration::from_secs(10);

/// Bounded cap for `iw dev <iface> scan abort` when cancelling a timed-out, cancelled, or
/// `-EBUSY` in-kernel nl80211 scan (500 ms).
pub const SCAN_ABORT_TIMEOUT: Duration = Duration::from_millis(500);

const LOCK_WAIT_BUDGET: Duration = Duration::from_millis(150);
const LOCK_POLL_SLICE: Duration = Duration::from_millis(15);

/// Process-wide serializer for real Linux `iw` scan operations so concurrent HTTP requests
/// never race on the same STA interface.
static LINUX_SCAN_LOCK: Mutex<()> = Mutex::new(());

/// How the Companion server acquires nearby Wi-Fi networks on Linux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WifiScanMode {
    /// Dedicated non-AP STA interface (e.g. USB `wlan1`): run `iw dev <iface> scan` directly.
    DedicatedStaIface(String),
}

/// Outcome of a serialized Companion Wi-Fi scan attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WifiScanOutcome {
    Ok(Vec<ScannedWifiNetwork>),
    Busy,
    Cancelled,
    Failed(String),
}

/// Injectable OS command seam for direct STA interface scans.
pub trait WifiScanBackend: Send + Sync {
    /// Best-effort bounded abort (`iw dev <iface> scan abort`, `<= 500 ms`) to cancel an active
    /// in-kernel nl80211 scan after killing a timed-out/cancelled `iw` child or seeing `-EBUSY`.
    fn abort_scan(&self, _iface: &str) -> Result<(), String> {
        Ok(())
    }
    fn run_iw_scan(
        &self,
        iface: &str,
        freqs_mhz: &[u16],
        flush: bool,
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<String, String>;
}

pub(super) fn is_scan_timeout_err(err: &str) -> bool {
    err.to_ascii_lowercase().contains("timed out")
}

fn is_scan_ebusy_err(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("exit status: 240")
        || lower.contains("exit status 240")
        || lower.contains("ebusy")
        || lower.contains("device or resource busy")
}

/// Acquire `scan_lock` without stalling concurrently on a busy scan, allowing a brief 150 ms
/// grace window for a just-cancelled previous scan to finish aborting.
fn acquire_scan_lock<'a>(
    scan_lock: &'a Mutex<()>,
    cancel: &AtomicBool,
) -> Result<std::sync::MutexGuard<'a, ()>, WifiScanOutcome> {
    let deadline = Instant::now() + LOCK_WAIT_BUDGET;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(WifiScanOutcome::Cancelled);
        }
        match scan_lock.try_lock() {
            Ok(g) => return Ok(g),
            Err(std::sync::TryLockError::Poisoned(p)) => return Ok(p.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(WifiScanOutcome::Busy);
                }
                std::thread::sleep(LOCK_POLL_SLICE);
            }
        }
    }
}

/// Execute one serialized, cancel-aware Companion Wi-Fi scan through `backend` using `scan_lock`.
pub fn scan_nearby_networks_with_backend(
    backend: &dyn WifiScanBackend,
    mode: &WifiScanMode,
    exclude_ssids: &[&str],
    cancel: &AtomicBool,
    scan_lock: &Mutex<()>,
) -> WifiScanOutcome {
    if cancel.load(Ordering::Acquire) {
        return WifiScanOutcome::Cancelled;
    }
    let _lock = match acquire_scan_lock(scan_lock, cancel) {
        Ok(g) => g,
        Err(outcome) => return outcome,
    };
    if cancel.load(Ordering::Acquire) {
        return WifiScanOutcome::Cancelled;
    }

    let WifiScanMode::DedicatedStaIface(iface) = mode;
    scan_dedicated_sta_iface(
        backend,
        iface,
        exclude_ssids,
        DEDICATED_SCAN_TIMEOUT,
        cancel,
    )
}

fn scan_dedicated_sta_iface(
    backend: &dyn WifiScanBackend,
    iface: &str,
    exclude_ssids: &[&str],
    total_timeout: Duration,
    cancel: &AtomicBool,
) -> WifiScanOutcome {
    if let Err(e) = validate_iface_name(iface) {
        return WifiScanOutcome::Failed(format!("Invalid scan interface: {e}"));
    }
    let deadline = Instant::now() + total_timeout;
    match backend.run_iw_scan(iface, &[], false, total_timeout, cancel) {
        Ok(_) if cancel.load(Ordering::Acquire) => WifiScanOutcome::Cancelled,
        Ok(raw) => WifiScanOutcome::Ok(parse_iw_scan_networks_excluding(&raw, exclude_ssids)),
        Err(_) if cancel.load(Ordering::Acquire) => {
            let _ = backend.abort_scan(iface);
            WifiScanOutcome::Cancelled
        }
        Err(e) if is_scan_timeout_err(&e) => {
            let _ = backend.abort_scan(iface);
            WifiScanOutcome::Failed(e)
        }
        Err(e) if is_scan_ebusy_err(&e) => {
            retry_dedicated_after_ebusy(backend, iface, exclude_ssids, deadline, cancel, e)
        }
        Err(e) => WifiScanOutcome::Failed(e),
    }
}

fn retry_dedicated_after_ebusy(
    backend: &dyn WifiScanBackend,
    iface: &str,
    exclude_ssids: &[&str],
    deadline: Instant,
    cancel: &AtomicBool,
    first_err: String,
) -> WifiScanOutcome {
    if backend.abort_scan(iface).is_err() {
        return if cancel.load(Ordering::Acquire) {
            WifiScanOutcome::Cancelled
        } else {
            WifiScanOutcome::Failed(first_err)
        };
    }
    if cancel.load(Ordering::Acquire) {
        return WifiScanOutcome::Cancelled;
    }
    let Some(rem) = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
    else {
        return WifiScanOutcome::Failed(first_err);
    };
    match backend.run_iw_scan(iface, &[], false, rem, cancel) {
        Ok(_) if cancel.load(Ordering::Acquire) => WifiScanOutcome::Cancelled,
        Ok(raw) => WifiScanOutcome::Ok(parse_iw_scan_networks_excluding(&raw, exclude_ssids)),
        Err(_) if cancel.load(Ordering::Acquire) => {
            let _ = backend.abort_scan(iface);
            WifiScanOutcome::Cancelled
        }
        Err(retry_err) => {
            if is_scan_timeout_err(&retry_err) {
                let _ = backend.abort_scan(iface);
            }
            WifiScanOutcome::Failed(retry_err)
        }
    }
}

/// Execute a Companion Wi-Fi scan on the running Linux host (returns `Failed` on non-Linux).
pub fn scan_nearby_networks(
    mode: &WifiScanMode,
    exclude_ssids: &[&str],
    cancel: &AtomicBool,
) -> WifiScanOutcome {
    #[cfg(target_os = "linux")]
    {
        scan_nearby_networks_with_backend(
            &LinuxWifiScanBackend,
            mode,
            exclude_ssids,
            cancel,
            &LINUX_SCAN_LOCK,
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (mode, exclude_ssids, cancel, &LINUX_SCAN_LOCK);
        WifiScanOutcome::Failed("Wi-Fi scanning requires Linux".to_string())
    }
}
