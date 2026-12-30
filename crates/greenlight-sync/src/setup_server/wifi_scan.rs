// SPDX-License-Identifier: GPL-3.0-or-later
//! Nearby Wi-Fi scanner for the parked Kodo Companion UI and STA away-from-home pre-filtering.
//!
//! Supports both direct scanning on a dedicated non-AP STA interface (e.g. USB `wlan1`) and
//! fail-closed concurrent scanning on WL1285Q Multi-Role (`wl128x-fw-5-mr.bin` + `prefer_mr=Y/1`)
//! via a transient managed VIF (`scan0`) with unconditional RAII teardown and serialized access.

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

/// Total scan deadline across all 11 sequential 2.4 GHz channels on an active AP radio (18 s).
///
/// Idle scans still finish in ~0.6 s; the 18 s ceiling provides headroom over live Wireless
/// CarPlay video sweeps (~7 s empirical across 11 channels) while staying cleanly inside the
/// Companion UI 25 s client timeout.
pub const CONCURRENT_SCAN_TIMEOUT: Duration = Duration::from_secs(18);

/// Bounded per-channel timeout for each single-channel `iw dev scan0 scan freq <mhz> flush` (4 s).
///
/// Sized above the ~2.64 s single-channel latency observed on busy channels during live 43 fps
/// Wireless CarPlay video while keeping stall recovery and cancellation responsive.
pub const CONCURRENT_CHANNEL_SCAN_TIMEOUT: Duration = Duration::from_secs(4);

/// Bounded timeout for Companion scans on a dedicated non-AP STA interface such as `wlan1` (10 s).
pub const DEDICATED_SCAN_TIMEOUT: Duration = Duration::from_secs(10);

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
            if let Err(e) = validate_iface_name(iface) {
                return WifiScanOutcome::Failed(format!("Invalid scan interface: {e}"));
            }
            let raw_res = backend.run_iw_scan(iface, &[], false, DEDICATED_SCAN_TIMEOUT, cancel);
            if cancel.load(Ordering::Acquire) {
                return WifiScanOutcome::Cancelled;
            }
            match raw_res {
                Ok(raw) => {
                    WifiScanOutcome::Ok(parse_iw_scan_networks_excluding(&raw, exclude_ssids))
                }
                Err(e) => WifiScanOutcome::Failed(e),
            }
        }
        WifiScanMode::ConcurrentMultiRoleVif { ap_iface, scan_vif } => {
            let _vif_guard = match ScanVifGuard::create(backend, ap_iface, scan_vif) {
                Ok(g) => g,
                Err(e) => return WifiScanOutcome::Failed(e),
            };
            scan_concurrent_24ghz_channels(backend, scan_vif, exclude_ssids, cancel)
        }
    }
}

/// Scan all 11 active 2.4 GHz channels sequentially (`1 channel per CMD_SCAN`) on `scan_vif`,
/// parsing and merging each channel incrementally into a deduplicated network map within a bounded
/// per-channel timeout and total scan deadline.
fn scan_concurrent_24ghz_channels(
    backend: &dyn WifiScanBackend,
    scan_vif: &str,
    exclude_ssids: &[&str],
    cancel: &AtomicBool,
) -> WifiScanOutcome {
    let deadline = Instant::now() + CONCURRENT_SCAN_TIMEOUT;
    let mut best: BTreeMap<String, (i32, WifiScanSecurity)> = BTreeMap::new();
    let mut succeeded = 0usize;
    let mut last_err: Option<String> = None;

    for &freq_mhz in CONCURRENT_24GHZ_SCAN_FREQS_MHZ {
        if cancel.load(Ordering::Acquire) {
            return WifiScanOutcome::Cancelled;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        let ch_timeout = CONCURRENT_CHANNEL_SCAN_TIMEOUT.min(remaining);
        match backend.run_iw_scan(scan_vif, &[freq_mhz], true, ch_timeout, cancel) {
            Ok(raw) => {
                succeeded += 1;
                merge_iw_scan_networks_excluding(&mut best, &raw, exclude_ssids);
            }
            Err(e) => {
                if cancel.load(Ordering::Acquire) {
                    return WifiScanOutcome::Cancelled;
                }
                last_err = Some(e);
            }
        }
    }

    if cancel.load(Ordering::Acquire) {
        return WifiScanOutcome::Cancelled;
    }
    if succeeded > 0 {
        WifiScanOutcome::Ok(finalize_scanned_networks(best))
    } else {
        WifiScanOutcome::Failed(last_err.unwrap_or_else(|| "Wi-Fi scan timed out".to_string()))
    }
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
        Err(_) => Vec::new(),
    }
}

#[cfg(not(target_os = "linux"))]
pub fn scan_nearby_ssids_cancelable(_iface: &str, _cancel: &AtomicBool) -> Vec<String> {
    Vec::new()
}

#[cfg(target_os = "linux")]
fn run_short_cmd_bounded(bin: &str, args: &[&str], timeout: Duration) -> Result<(), String> {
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
            Ok(Some(st)) if st.success() => return Ok(()),
            Ok(Some(st)) => return Err(format!("{bin} failed ({st})")),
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
