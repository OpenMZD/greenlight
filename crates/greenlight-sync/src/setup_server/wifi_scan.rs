// SPDX-License-Identifier: GPL-3.0-or-later
//! Nearby Wi-Fi scanner for the parked Kodo Companion UI and STA away-from-home pre-filtering.
//!
//! Supports both direct scanning on a dedicated non-AP STA interface (e.g. USB `wlan1`) and
//! fail-closed concurrent scanning on WL1285Q Multi-Role (`wl128x-fw-5-mr.bin` + `prefer_mr=Y/1`)
//! via a transient managed VIF (`scan0`) with unconditional RAII teardown and serialized access.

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

use super::wifi_scan_parse::{finalize_scanned_networks, merge_iw_scan_networks_excluding};
use crate::wifi::validate_iface_name;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Sysfs parameter proving the loaded `wlcore` driver booted with Multi-Role enabled (`Y` or `1`).
pub const DEFAULT_WLCORE_PREFER_MR_PATH: &str = "/sys/module/wlcore/parameters/prefer_mr";

/// TI WL1285Q Multi-Role firmware image required for concurrent AP + transient `scan0` managed VIF.
pub const DEFAULT_WL128X_MR_FW_PATH: &str = "/lib/firmware/ti-connectivity/wl128x-fw-5-mr.bin";

/// Transient managed VIF name created on `ap_iface`'s phy during concurrent WL1285Q scanning.
pub const DEFAULT_CONCURRENT_SCAN_VIF: &str = "scan0";

/// Explicit 2.4 GHz active-scan channel frequencies (channels 1..=11) scanned one channel per
/// `iw dev scan0 scan freq <mhz> flush` call on concurrent WL1285Q Multi-Role so each single-channel
/// `CMD_SCAN` (~30 ms) fits inside the 40.96 ms CarPlay AP beacon interval (`BI=40`), skips 5 GHz
/// DFS passive channels, and works out of the box on both `mzd-kit v0.4.6` and newer kernels.
pub const CONCURRENT_24GHZ_SCAN_FREQS_MHZ: &[u16] = &[
    2412, 2417, 2422, 2427, 2432, 2437, 2442, 2447, 2452, 2457, 2462,
];

/// Number of sequential 2.4 GHz active scan passes across channels 1..=11 during concurrent
/// WL1285Q Multi-Role scanning (`BI=40`, ~9.96 ms dwell per channel).
///
/// Empirical bench data showed a single pass sees all -50 dBm APs only ~56% of the time and
/// returns 0 APs ~19% of the time; 4 sequential passes (~1.8-3.4 s total) reach 100% recall with
/// zero CarPlay disconnects while fitting comfortably inside [`CONCURRENT_SCAN_TIMEOUT`] (18 s).
pub const CONCURRENT_SCAN_PASSES: usize = 4;

/// Total scan deadline across all sequential 2.4 GHz passes on an active AP radio (18 s).
///
/// Idle 4-pass sweeps finish in ~1.8-3.4 s; the 18 s ceiling provides headroom during active
/// Wireless CarPlay video while staying cleanly inside the Companion UI 25 s client timeout.
pub const CONCURRENT_SCAN_TIMEOUT: Duration = Duration::from_secs(18);

/// Bounded per-channel timeout for each single-channel `iw dev scan0 scan freq <mhz> flush` (4 s).
///
/// Sized above the ~2.64 s single-channel latency observed on busy channels during live 43 fps
/// Wireless CarPlay video while keeping stall recovery and cancellation responsive.
pub const CONCURRENT_CHANNEL_SCAN_TIMEOUT: Duration = Duration::from_secs(4);

/// Bounded timeout for Companion scans on a dedicated non-AP STA interface such as `wlan1` (10 s).
pub const DEDICATED_SCAN_TIMEOUT: Duration = Duration::from_secs(10);

/// Bounded cap for `iw dev <iface> scan abort` when cancelling a timed-out, cancelled, or
/// `-EBUSY` in-kernel nl80211 scan (500 ms).
pub const SCAN_ABORT_TIMEOUT: Duration = Duration::from_millis(500);

const LOCK_WAIT_BUDGET: Duration = Duration::from_millis(150);
const LOCK_POLL_SLICE: Duration = Duration::from_millis(15);

/// Process-wide serializer for real Linux `iw` / `scan0` operations so two concurrent HTTP
/// requests or a rapid Companion close + reopen can never race on creating/deleting `scan0`.
static LINUX_SCAN_LOCK: Mutex<()> = Mutex::new(());

/// How the Companion server acquires nearby Wi-Fi networks on Linux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WifiScanMode {
    /// Dedicated non-AP STA interface (e.g. USB `wlan1`): run `iw dev <iface> scan` directly.
    DedicatedStaIface(String),
    /// WL1285Q Multi-Role concurrent scan on `ap_iface` (`wlan0`): add transient `scan0` managed
    /// VIF, run bounded 2.4 GHz active `iw dev scan0 scan freq ... flush`, and unconditionally
    /// delete `scan0` on exit.
    ConcurrentMultiRoleVif { ap_iface: String, scan_vif: String },
}

/// Outcome of a serialized Companion Wi-Fi scan attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WifiScanOutcome {
    Ok(Vec<ScannedWifiNetwork>),
    Busy,
    Cancelled,
    Failed(String),
}

/// Injectable OS command seam for direct STA scans and transient WL1285Q `scan0` VIF management.
pub trait WifiScanBackend: Send + Sync {
    fn del_vif(&self, scan_vif: &str) -> Result<(), String>;
    fn add_managed_vif(&self, ap_iface: &str, scan_vif: &str) -> Result<(), String>;
    fn link_up(&self, scan_vif: &str) -> Result<(), String>;
    fn link_down(&self, scan_vif: &str) -> Result<(), String>;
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

/// Fail-closed check verifying BOTH `wlcore.prefer_mr` (`Y` or `1`) AND a non-empty
/// `wl128x-fw-5-mr.bin` firmware blob at the given paths.
///
/// Older single-role `mzd-kit <= 0.4.5` kernels return `false` so creating `scan0` is never
/// attempted on single-role firmware (where adding a second VIF crashes `wlcore`).
pub fn is_wl128x_multi_role_available_at(prefer_mr_path: &Path, mr_fw_path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(prefer_mr_path) else {
        return false;
    };
    let val = raw.trim();
    if !(val.eq_ignore_ascii_case("Y") || val == "1") {
        return false;
    }
    fs::metadata(mr_fw_path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// Fail-closed production check for WL1285Q Multi-Role capability on the running Linux host.
pub fn is_wl128x_multi_role_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        is_wl128x_multi_role_available_at(
            Path::new(DEFAULT_WLCORE_PREFER_MR_PATH),
            Path::new(DEFAULT_WL128X_MR_FW_PATH),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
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

/// RAII teardown guard ensuring a transient managed `scan0` VIF is ALWAYS brought down and
/// deleted on every exit path (success, timeout, error, cancel, or panic) without touching `wlan0`.
struct ScanVifGuard<'a> {
    backend: &'a dyn WifiScanBackend,
    scan_vif: String,
    active: bool,
}

impl<'a> ScanVifGuard<'a> {
    fn create(
        backend: &'a dyn WifiScanBackend,
        ap_iface: &str,
        scan_vif: &str,
    ) -> Result<Self, String> {
        validate_iface_name(ap_iface).map_err(|e| format!("invalid AP iface: {e}"))?;
        validate_iface_name(scan_vif).map_err(|e| format!("invalid scan VIF: {e}"))?;
        if ap_iface == scan_vif {
            return Err("scan VIF must differ from AP interface".to_string());
        }
        // Best-effort cleanup of any stale leftover `scan0` before adding a fresh managed VIF.
        let _ = backend.link_down(scan_vif);
        let _ = backend.del_vif(scan_vif);

        backend.add_managed_vif(ap_iface, scan_vif)?;
        let guard = Self {
            backend,
            scan_vif: scan_vif.to_string(),
            active: true,
        };
        backend.link_up(scan_vif)?;
        Ok(guard)
    }
}

impl Drop for ScanVifGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let _ = self.backend.link_down(&self.scan_vif);
            let _ = self.backend.del_vif(&self.scan_vif);
            self.active = false;
        }
    }
}

/// Acquire `scan_lock` without stalling concurrently on a busy scan, allowing a brief 150 ms
/// grace window for a just-cancelled previous scan to finish `scan0` teardown.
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
    let default_timeout = match mode {
        WifiScanMode::DedicatedStaIface(_) => DEDICATED_SCAN_TIMEOUT,
        WifiScanMode::ConcurrentMultiRoleVif { .. } => CONCURRENT_SCAN_TIMEOUT,
    };
    scan_nearby_networks_with_backend_timeout(
        backend,
        mode,
        exclude_ssids,
        cancel,
        scan_lock,
        default_timeout,
    )
}

/// Execute one serialized, cancel-aware Companion Wi-Fi scan through `backend` using an explicit
/// total sweep timeout (used in deterministic deadline tests alongside production defaults).
pub fn scan_nearby_networks_with_backend_timeout(
    backend: &dyn WifiScanBackend,
    mode: &WifiScanMode,
    exclude_ssids: &[&str],
    cancel: &AtomicBool,
    scan_lock: &Mutex<()>,
    total_timeout: Duration,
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

    match mode {
        WifiScanMode::DedicatedStaIface(iface) => {
            scan_dedicated_sta_iface(backend, iface, exclude_ssids, total_timeout, cancel)
        }
        WifiScanMode::ConcurrentMultiRoleVif { ap_iface, scan_vif } => {
            let _vif_guard = match ScanVifGuard::create(backend, ap_iface, scan_vif) {
                Ok(g) => g,
                Err(e) => return WifiScanOutcome::Failed(e),
            };
            scan_concurrent_24ghz_channels(backend, scan_vif, exclude_ssids, total_timeout, cancel)
        }
    }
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

enum ChannelStep {
    Ok(String),
    Cancelled,
    /// Single-channel failure where subsequent channels may still succeed.
    Continue(String),
    /// In-kernel scan stayed wedged (abort failed or `-EBUSY` persisted) or sweep budget expired;
    /// stop early so `ScanVifGuard` tears down `scan0` instead of burning remaining channels.
    AbortSweep(String),
}

#[derive(Default)]
struct SweepRecoveryState {
    after_timeout_abort: bool,
    ebusy_recoveries: usize,
}

fn scan_single_concurrent_channel(
    backend: &dyn WifiScanBackend,
    scan_vif: &str,
    freq_mhz: u16,
    deadline: Instant,
    cancel: &AtomicBool,
    state: &mut SweepRecoveryState,
) -> ChannelStep {
    let Some(remaining) = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
    else {
        return ChannelStep::AbortSweep("Wi-Fi scan timed out".to_string());
    };
    let ch_timeout = CONCURRENT_CHANNEL_SCAN_TIMEOUT.min(remaining);
    match backend.run_iw_scan(scan_vif, &[freq_mhz], true, ch_timeout, cancel) {
        Ok(_) if cancel.load(Ordering::Acquire) => ChannelStep::Cancelled,
        Ok(raw) => {
            state.after_timeout_abort = false;
            ChannelStep::Ok(raw)
        }
        Err(_) if cancel.load(Ordering::Acquire) => {
            let _ = backend.abort_scan(scan_vif);
            ChannelStep::Cancelled
        }
        Err(e) if is_scan_timeout_err(&e) => {
            let abort_ok = backend.abort_scan(scan_vif).is_ok();
            if cancel.load(Ordering::Acquire) {
                return ChannelStep::Cancelled;
            }
            if abort_ok {
                state.after_timeout_abort = true;
                ChannelStep::Continue(e)
            } else {
                ChannelStep::AbortSweep(e)
            }
        }
        Err(e) if is_scan_ebusy_err(&e) => {
            recover_concurrent_ebusy(backend, scan_vif, freq_mhz, deadline, cancel, state, e)
        }
        Err(e) => {
            state.after_timeout_abort = false;
            ChannelStep::Continue(e)
        }
    }
}

fn recover_concurrent_ebusy(
    backend: &dyn WifiScanBackend,
    scan_vif: &str,
    freq_mhz: u16,
    deadline: Instant,
    cancel: &AtomicBool,
    state: &mut SweepRecoveryState,
    first_err: String,
) -> ChannelStep {
    if state.after_timeout_abort {
        // An immediate `-EBUSY` right after a timeout + `abort_scan` proves the in-kernel scan
        // stayed wedged; stop immediately so `ScanVifGuard` tears down `scan0`.
        return ChannelStep::AbortSweep(first_err);
    }
    if state.ebusy_recoveries >= 1 {
        let _ = backend.abort_scan(scan_vif);
        return if cancel.load(Ordering::Acquire) {
            ChannelStep::Cancelled
        } else {
            ChannelStep::AbortSweep(first_err)
        };
    }
    state.ebusy_recoveries += 1;
    if backend.abort_scan(scan_vif).is_err() {
        return if cancel.load(Ordering::Acquire) {
            ChannelStep::Cancelled
        } else {
            ChannelStep::AbortSweep(first_err)
        };
    }
    if cancel.load(Ordering::Acquire) {
        return ChannelStep::Cancelled;
    }
    let Some(rem_retry) = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
    else {
        return ChannelStep::AbortSweep(first_err);
    };
    let retry_timeout = CONCURRENT_CHANNEL_SCAN_TIMEOUT.min(rem_retry);
    match backend.run_iw_scan(scan_vif, &[freq_mhz], true, retry_timeout, cancel) {
        Ok(_) if cancel.load(Ordering::Acquire) => ChannelStep::Cancelled,
        Ok(raw) => ChannelStep::Ok(raw),
        Err(_) if cancel.load(Ordering::Acquire) => {
            let _ = backend.abort_scan(scan_vif);
            ChannelStep::Cancelled
        }
        Err(retry_err) => {
            if is_scan_timeout_err(&retry_err) {
                let _ = backend.abort_scan(scan_vif);
                return if cancel.load(Ordering::Acquire) {
                    ChannelStep::Cancelled
                } else {
                    ChannelStep::AbortSweep(retry_err)
                };
            }
            if is_scan_ebusy_err(&retry_err) {
                ChannelStep::AbortSweep(retry_err)
            } else {
                ChannelStep::Continue(retry_err)
            }
        }
    }
}

/// Scan all 11 active 2.4 GHz channels across up to [`CONCURRENT_SCAN_PASSES`] sequential passes
/// (`1 channel per CMD_SCAN`) on `scan_vif`, merging every discovered BSS incrementally into one
/// strongest-RSSI map within `total_timeout`.
///
/// Pass 1 runs to completion or deadline; Passes 2..=4 continue while `!cancel` and deadline has
/// remaining budget. Never fails a sweep that already found networks (`!best.is_empty()`), returns
/// `Ok([])` whenever Pass 1 completed all 11 channels with zero errors, and surfaces Pass-1 errors
/// loudly whenever an empty sweep encountered Pass-1 failures or early cutoff.
fn scan_concurrent_24ghz_channels(
    backend: &dyn WifiScanBackend,
    scan_vif: &str,
    exclude_ssids: &[&str],
    total_timeout: Duration,
    cancel: &AtomicBool,
) -> WifiScanOutcome {
    let deadline = Instant::now() + total_timeout;
    let mut best: BTreeMap<String, (i32, WifiScanSecurity)> = BTreeMap::new();
    let mut pass1_succeeded = 0usize;
    let mut pass1_failed = 0usize;
    let mut pass1_first_err: Option<String> = None;
    let mut recovery = SweepRecoveryState::default();

    'passes: for pass in 0..CONCURRENT_SCAN_PASSES {
        if cancel.load(Ordering::Acquire) {
            return WifiScanOutcome::Cancelled;
        }
        if pass > 0 && Instant::now() >= deadline {
            break;
        }
        for &freq_mhz in CONCURRENT_24GHZ_SCAN_FREQS_MHZ {
            if cancel.load(Ordering::Acquire) {
                return WifiScanOutcome::Cancelled;
            }
            match scan_single_concurrent_channel(
                backend,
                scan_vif,
                freq_mhz,
                deadline,
                cancel,
                &mut recovery,
            ) {
                ChannelStep::Ok(raw) => {
                    if pass == 0 {
                        pass1_succeeded += 1;
                    }
                    merge_iw_scan_networks_excluding(&mut best, &raw, exclude_ssids);
                }
                ChannelStep::Cancelled => return WifiScanOutcome::Cancelled,
                ChannelStep::Continue(e) => {
                    if pass == 0 {
                        pass1_failed += 1;
                        if pass1_first_err.is_none() {
                            pass1_first_err = Some(e);
                        }
                    }
                }
                ChannelStep::AbortSweep(e) => {
                    if pass == 0 {
                        pass1_failed += 1;
                        if pass1_first_err.is_none() {
                            pass1_first_err = Some(e);
                        }
                    }
                    break 'passes;
                }
            }
        }
    }

    if cancel.load(Ordering::Acquire) {
        return WifiScanOutcome::Cancelled;
    }
    if !best.is_empty() {
        WifiScanOutcome::Ok(finalize_scanned_networks(best))
    } else if pass1_failed == 0 && pass1_succeeded == CONCURRENT_24GHZ_SCAN_FREQS_MHZ.len() {
        WifiScanOutcome::Ok(Vec::new())
    } else {
        WifiScanOutcome::Failed(
            pass1_first_err.unwrap_or_else(|| "Wi-Fi scan timed out".to_string()),
        )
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
