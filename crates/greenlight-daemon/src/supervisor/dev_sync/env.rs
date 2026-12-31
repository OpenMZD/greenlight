// SPDX-License-Identifier: GPL-3.0-or-later
//! Runtime environment abstraction, `dev-diag-ram` marker hygiene, live SoftAP SSID discovery,
//! and UI snapshot builders for the Layer-2 Developer Sync controller.

use super::net_ifaces::{default_eth0_dhcp_enabled, list_active_ipv4_addrs};
#[cfg(not(target_os = "linux"))]
use super::platform::UnsupportedWifiPlatform;
use greenlight_kodo::state::{
    DEV_DEFAULT_AP_SSID, DevQrPhase, DevSyncConfigUi, DevUploadState, DevUploadStatusUi,
    DevWifiSetupUi, KodoInput, ManualUploadTransport, StackStr,
};
#[cfg(target_os = "linux")]
use greenlight_sync::LinuxWifiPlatform;
use greenlight_sync::{
    DEFAULT_AP_IFACE, DEFAULT_CA_BUNDLE_PATH, DEFAULT_DIAG_QUEUE_DIR, DEFAULT_MZD_PERSIST_DIR,
    DEFAULT_SSH_AUTH_CMD_BIN, DEFAULT_SSH_AUTH_SOCK_PATH, DEFAULT_SSH_PORT,
    DEFAULT_SSH_RUNTIME_DIR, DEFAULT_SSHD_BIN, DEFAULT_UPLOAD_CONNECT_TIMEOUT_SECS,
    DEFAULT_WPA_CONF_PATH, DevSyncConfig, DiagQueue, DiagQueueConfig, HttpLogUploader,
    HttpUploadConfig, LogBundleSources, LogUploader, SSH_AUTH_SOCK_ENV, UploadMethod,
    UploadUrlPolicy, WifiPlatform, WifiScanBackend, WifiScannerFn, default_setup_bind_addr,
    detect_wlan_ifaces_at,
};
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// Default persistent marker polled by Layer-1 `drive-diag.sh` to arm RAM-only drive logging.
pub(super) const DEFAULT_DEV_DIAG_RAM_MARKER: &str = "/var/lib/mzd/system/dev-diag-ram";

/// Default hostapd runtime configuration path written by Layer-1 `lib-init-radio.sh`.
pub(super) const DEFAULT_HOSTAPD_CONF_PATH: &str = "/tmp/hostapd.conf";

/// Bounded post-drive `PowerHold` budget (40 s: strictly below Layer-1's 45/50 s cap and 53 s VIP cut).
pub(super) const DEFAULT_POST_DRIVE_HOLD_BUDGET_SECS: u64 = 40;

/// Brief delay after sending `cprxd` `DisconnectSession` before pausing `wlan0` AP on ACC-OFF.
pub(super) const DEFAULT_PRE_PAUSE_AP_DELAY_MS: u64 = 120;

/// Factory producing a fresh [`WifiPlatform`] per STA worker session with cooperative cancel flag.
pub(in crate::supervisor) type WifiPlatformFactory =
    Arc<dyn Fn(Arc<AtomicBool>) -> Box<dyn WifiPlatform> + Send + Sync>;

/// Factory producing a fresh [`LogUploader`] per upload pass.
pub(in crate::supervisor) type UploaderFactory = Arc<
    dyn Fn(&DevSyncConfig, &DevSyncEnv, Duration, Arc<AtomicBool>) -> Box<dyn LogUploader>
        + Send
        + Sync,
>;

/// Callback returning available `wlan*` interface names (sorted).
pub(in crate::supervisor) type IfaceDetector = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// Callback returning active non-loopback, non-link-local `(iface, ipv4)` pairs.
pub(in crate::supervisor) type NetIpv4Detector =
    Arc<dyn Fn() -> Vec<(String, Ipv4Addr)> + Send + Sync>;

/// Callback checking whether the away-from-home `DiagQueue` directory on `p4` is currently writable.
pub(in crate::supervisor) type P4WritableCheck = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// Cancel-aware nearby SSID scanner `(iface, cancel) -> Vec<String>` used by STA workers for fast
/// away-from-home filtering (aborts within `<= 25 ms` on cancel; empty list falls back safely).
pub(in crate::supervisor) type CancelableWifiScanner =
    Arc<dyn Fn(&str, &AtomicBool) -> Vec<String> + Send + Sync>;

/// Runtime paths, timeouts, and pluggable OS seams for [`super::DevSyncController`].
#[derive(Clone)]
pub(in crate::supervisor) struct DevSyncEnv {
    pub(in crate::supervisor) setup_bind_addr: SocketAddr,
    pub(in crate::supervisor) ap_iface: String,
    pub(in crate::supervisor) hostapd_conf_path: PathBuf,
    pub(in crate::supervisor) mzd_persist_dir: PathBuf,
    pub(in crate::supervisor) staged_update_supported: bool,
    pub(in crate::supervisor) dev_diag_ram_marker: PathBuf,
    pub(in crate::supervisor) diag_queue_dir: PathBuf,
    pub(in crate::supervisor) ssh_runtime_dir: PathBuf,
    pub(in crate::supervisor) ssh_auth_sock_path: PathBuf,
    pub(in crate::supervisor) sshd_bin: PathBuf,
    pub(in crate::supervisor) auth_command_bin: PathBuf,
    pub(in crate::supervisor) ssh_port: u16,
    pub(in crate::supervisor) wpa_conf_path: PathBuf,
    pub(in crate::supervisor) ca_bundle_path: PathBuf,
    pub(in crate::supervisor) upload_url_policy: UploadUrlPolicy,
    pub(in crate::supervisor) os_version: String,
    pub(in crate::supervisor) post_drive_budget: Duration,
    pub(in crate::supervisor) pre_pause_ap_delay: Duration,
    pub(in crate::supervisor) assoc_timeout: Duration,
    pub(in crate::supervisor) dhcp_timeout: Duration,
    pub(in crate::supervisor) log_sources_override: Option<LogBundleSources>,
    pub(in crate::supervisor) wifi_scanner: Option<WifiScannerFn>,
    pub(in crate::supervisor) wifi_scan_backend: Option<Arc<dyn WifiScanBackend>>,
    pub(in crate::supervisor) sta_wifi_scanner: Option<CancelableWifiScanner>,
    pub(in crate::supervisor) wifi_platform_factory: WifiPlatformFactory,
    pub(in crate::supervisor) uploader_factory: UploaderFactory,
    pub(in crate::supervisor) iface_detector: IfaceDetector,
    pub(in crate::supervisor) net_ipv4_detector: NetIpv4Detector,
    pub(in crate::supervisor) eth0_dhcp_enabled: bool,
    pub(in crate::supervisor) p4_writable_check: P4WritableCheck,
}

impl DevSyncEnv {
    /// Production runtime environment using canonical Mazda Gen-1 Linux paths with env overrides.
    pub(in crate::supervisor) fn for_runtime() -> Self {
        let setup_bind_addr = std::env::var("GREENLIGHT_SETUP_BIND_ADDR")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(default_setup_bind_addr);
        let os_version = option_env!("GREENLIGHT_RELEASE_VERSION")
            .filter(|s| !s.is_empty())
            .unwrap_or(env!("CARGO_PKG_VERSION"))
            .to_string();

        Self {
            setup_bind_addr,
            ap_iface: env_string_or("GREENLIGHT_AP_IFACE", DEFAULT_AP_IFACE),
            hostapd_conf_path: env_path_or("MZD_WIFI_AP_HOSTAPD_CONF", DEFAULT_HOSTAPD_CONF_PATH),
            mzd_persist_dir: env_path_or("GREENLIGHT_MZD_PERSIST_DIR", DEFAULT_MZD_PERSIST_DIR),
            // Flipped to `true` once Layer-1 `mzd-protocol` exposes `UsbUpdateMode::ApplyStaged`.
            staged_update_supported: false,
            dev_diag_ram_marker: env_path_or(
                "GREENLIGHT_DEV_DIAG_RAM_MARKER",
                DEFAULT_DEV_DIAG_RAM_MARKER,
            ),
            diag_queue_dir: env_path_or("GREENLIGHT_DIAG_QUEUE_DIR", DEFAULT_DIAG_QUEUE_DIR),
            ssh_runtime_dir: env_path_or("GREENLIGHT_SSH_RUNTIME_DIR", DEFAULT_SSH_RUNTIME_DIR),
            ssh_auth_sock_path: env_path_or(SSH_AUTH_SOCK_ENV, DEFAULT_SSH_AUTH_SOCK_PATH),
            sshd_bin: env_path_or("GREENLIGHT_SSHD_BIN", DEFAULT_SSHD_BIN),
            auth_command_bin: resolve_auth_cmd_bin(),
            ssh_port: DEFAULT_SSH_PORT,
            wpa_conf_path: env_path_or("GREENLIGHT_WPA_CONF_PATH", DEFAULT_WPA_CONF_PATH),
            ca_bundle_path: env_path_or("GREENLIGHT_CA_BUNDLE_PATH", DEFAULT_CA_BUNDLE_PATH),
            upload_url_policy: UploadUrlPolicy::Strict,
            os_version,
            post_drive_budget: Duration::from_secs(DEFAULT_POST_DRIVE_HOLD_BUDGET_SECS),
            pre_pause_ap_delay: Duration::from_millis(DEFAULT_PRE_PAUSE_AP_DELAY_MS),
            assoc_timeout: Duration::from_secs(12),
            dhcp_timeout: Duration::from_secs(10),
            log_sources_override: None,
            wifi_scanner: None,
            wifi_scan_backend: None,
            sta_wifi_scanner: default_sta_wifi_scanner(),
            wifi_platform_factory: default_wifi_platform_factory(),
            uploader_factory: default_uploader_factory(),
            iface_detector: Arc::new(|| detect_wlan_ifaces_at(Path::new("/sys/class/net"))),
            net_ipv4_detector: Arc::new(list_active_ipv4_addrs),
            eth0_dhcp_enabled: default_eth0_dhcp_enabled(),
            p4_writable_check: Arc::new(is_dir_writable_unix),
        }
    }

    pub(in crate::supervisor) fn diag_queue(&self) -> DiagQueue {
        DiagQueue::new(DiagQueueConfig {
            queue_dir: self.diag_queue_dir.clone(),
            ..DiagQueueConfig::default()
        })
    }

    pub(super) fn log_sources_for(&self, cfg: &DevSyncConfig) -> LogBundleSources {
        if let Some(ref custom) = self.log_sources_override {
            let mut s = custom.clone();
            s.device_id = cfg.device_id.clone();
            s.os_version = self.os_version.clone();
            return s;
        }
        let mut s = LogBundleSources::from_dev_sync_config(cfg, true);
        s.os_version = self.os_version.clone();
        s
    }

    pub(super) fn available_wlan_ifaces(&self) -> Vec<String> {
        (self.iface_detector)()
    }

    pub(super) fn is_p4_diag_writable(&self) -> bool {
        (self.p4_writable_check)(&self.diag_queue_dir)
    }
}

fn default_wifi_platform_factory() -> WifiPlatformFactory {
    #[cfg(target_os = "linux")]
    {
        Arc::new(|cancel| Box::new(LinuxWifiPlatform::default().with_cancel_flag(cancel)))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Arc::new(|_cancel| Box::new(UnsupportedWifiPlatform))
    }
}

fn default_sta_wifi_scanner() -> Option<CancelableWifiScanner> {
    #[cfg(target_os = "linux")]
    {
        Some(Arc::new(greenlight_sync::scan_nearby_ssids_cancelable))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn default_uploader_factory() -> UploaderFactory {
    Arc::new(|cfg, env, total_timeout, cancel| {
        let connect_timeout = Duration::from_secs(DEFAULT_UPLOAD_CONNECT_TIMEOUT_SECS)
            .min(total_timeout.max(Duration::from_secs(1)));
        let up_cfg = HttpUploadConfig {
            ca_bundle_path: env.ca_bundle_path.clone(),
            connect_timeout,
            total_timeout,
            method: UploadMethod::PutDeviceScoped,
            url_policy: env.upload_url_policy,
            device_id: cfg.device_id.clone(),
            os_version: env.os_version.clone(),
        };
        Box::new(HttpLogUploader::new(up_cfg).with_cancel_flag(cancel))
    })
}

fn env_path_or(var: &str, default: &str) -> PathBuf {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(default))
}

fn env_string_or(var: &str, default: &str) -> String {
    std::env::var(var)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

/// Resolve the absolute binary path invoked by OpenSSH `AuthorizedKeysCommand`
/// (`<bin> ssh-auth %u %t %k %f`). Prefers `$GREENLIGHT_SSH_AUTH_CMD_BIN`, then the running
/// `greenlightd` executable (zero extra flash binary), falling back to `DEFAULT_SSH_AUTH_CMD_BIN`.
pub(super) fn resolve_auth_cmd_bin() -> PathBuf {
    if let Some(p) = std::env::var_os("GREENLIGHT_SSH_AUTH_CMD_BIN").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Ok(canon) = exe.canonicalize()
        && canon.is_absolute()
        && canon
            .to_str()
            .is_some_and(|s| s.bytes().all(|b| (0x21..=0x7e).contains(&b)))
    {
        return canon;
    }
    PathBuf::from(DEFAULT_SSH_AUTH_CMD_BIN)
}

/// Non-mutating check for whether `dir` (or its existing parent) is writable (returns `false` on
/// read-only `EROFS` mounts or missing directories without performing any disk writes).
pub(super) fn is_dir_writable_unix(dir: &Path) -> bool {
    let target = if dir.exists() {
        dir
    } else if let Some(parent) = dir.parent().filter(|p| p.exists()) {
        parent
    } else {
        return false;
    };
    let Ok(c_path) = CString::new(target.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a NUL-terminated path valid for the duration of `libc::access`.
    unsafe { libc::access(c_path.as_ptr(), libc::W_OK) == 0 }
}

/// Synchronize `/var/lib/mzd/system/dev-diag-ram` with zero eMMC writes when already in the
/// desired state, failing closed if the target path is a symlink.
pub(in crate::supervisor) fn sync_dev_diag_ram_marker(
    path: &Path,
    should_exist: bool,
) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing symlink dev-diag-ram marker {}",
                    path.display()
                ));
            }
            if should_exist {
                if !meta.file_type().is_file() {
                    return Err(format!(
                        "dev-diag-ram marker {} is not a regular file",
                        path.display()
                    ));
                }
                return Ok(false);
            }
            fs::remove_file(path)
                .map_err(|e| format!("remove dev-diag-ram marker {}: {e}", path.display()))?;
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if !should_exist {
                return Ok(false);
            }
            let Some(parent) = path.parent() else {
                return Err(format!("invalid dev-diag-ram path {}", path.display()));
            };
            if !parent.exists() {
                if parent.parent().is_some_and(Path::exists) {
                    fs::create_dir(parent).map_err(|ce| {
                        format!("create dev-diag-ram parent {}: {ce}", parent.display())
                    })?;
                } else {
                    return Err(format!(
                        "dev-diag-ram parent {} unavailable",
                        parent.display()
                    ));
                }
            }
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(path)
                .map_err(|oe| format!("create dev-diag-ram marker {}: {oe}", path.display()))?;
            Ok(true)
        }
        Err(e) => Err(format!("stat dev-diag-ram marker {}: {e}", path.display())),
    }
}

/// Read the active CarPlay SoftAP SSID from `hostapd.conf` (`ssid=...`), falling back cleanly
/// to [`DEV_DEFAULT_AP_SSID`] when absent or unreadable.
pub(super) fn read_live_ap_ssid(hostapd_conf_path: &Path) -> String {
    let Ok(raw) = fs::read_to_string(hostapd_conf_path) else {
        return DEV_DEFAULT_AP_SSID.to_string();
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(ssid) = trimmed.strip_prefix("ssid=") {
            let ssid = ssid.trim();
            if !ssid.is_empty() && ssid.len() <= 32 {
                return ssid.to_string();
            }
        }
    }
    DEV_DEFAULT_AP_SSID.to_string()
}

/// Format `"greenlight.local"` on `192.168.100.1:80` when mDNS is active, `"192.168.100.1"` on
/// port 80 fallback, or `"<ip>:<port>"` on non-80 test/simulator ports.
pub(super) fn format_host_port(addr: SocketAddr, mdns_active: bool) -> String {
    if addr.port() == 80 {
        if mdns_active && addr.ip() == std::net::IpAddr::V4(greenlight_sync::CARPLAY_AP_IP) {
            greenlight_sync::COMPANION_MDNS_HOSTNAME.to_string()
        } else {
            addr.ip().to_string()
        }
    } else {
        addr.to_string()
    }
}

/// Format elapsed time since last confirmed upload for Kodo (`"just now"`, `"5m ago"`, `"2h ago"`).
pub(super) fn format_upload_age(last_upload: Option<Instant>, now: Instant) -> String {
    let Some(t) = last_upload else {
        return String::new();
    };
    let secs = now.saturating_duration_since(t).as_secs();
    if secs < 60 {
        "just now".to_string()
    } else if secs < 3_600 {
        format!("{}m ago", secs / 60)
    } else {
        format!("{}h ago", secs / 3_600)
    }
}

/// Build Kodo's zero-allocation [`DevSyncConfigUi`] snapshot from current config, queue, and
/// native `authorized_keys` count.
pub(super) fn build_config_ui(
    cfg: &DevSyncConfig,
    queued_drives: u8,
    ap_ssid: &str,
    trusted_ssh_count: u16,
    manual_upload_transport: ManualUploadTransport,
) -> DevSyncConfigUi {
    let nets = cfg.effective_networks();
    let primary_ssid = nets
        .iter()
        .find(|n| n.is_auto_on_park())
        .or_else(|| nets.first())
        .map(|n| n.ssid.as_str())
        .unwrap_or("");
    DevSyncConfigUi {
        developer_mode: cfg.developer_mode_enabled,
        auto_download_updates: cfg.auto_download_updates,
        auto_upload_logs: cfg.share_diagnostics,
        saved_network_count: nets.len().min(u8::MAX as usize) as u8,
        configured_ssid: StackStr::from_str_trunc(primary_ssid),
        ssh_configured: trusted_ssh_count > 0,
        trusted_ssh_count,
        queued_drives,
        ap_ssid: StackStr::from_str_trunc(ap_ssid),
        manual_upload_transport,
    }
}

pub(super) fn load_config_logged(state_dir: &Path) -> DevSyncConfig {
    match DevSyncConfig::load_from_dir(state_dir) {
        Ok(Some(cfg)) => cfg,
        Ok(None) => DevSyncConfig::default(),
        Err(e) => {
            gl_warn!(
                "DEV_SYNC_CONFIG_LOAD_ERR: dir={} err={e} (using defaults)",
                state_dir.display()
            );
            DevSyncConfig::default()
        }
    }
}

pub(super) fn push_qr_failed(out: &mut super::DevSyncOutputs, ap_ssid: &str, msg: &str) {
    out.kodo_inputs
        .push(KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
            phase: DevQrPhase::Failed,
            ap_ssid: StackStr::from_str_trunc(ap_ssid),
            error: StackStr::from_str_trunc(msg),
            ..DevWifiSetupUi::default()
        }));
}

pub(super) fn push_upload_failed(out: &mut super::DevSyncOutputs, queued: u8, msg: &str) {
    out.kodo_inputs
        .push(KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
            state: DevUploadState::Failed,
            queued_drives: queued,
            last_upload_age: StackStr::new(),
            detail: StackStr::from_str_trunc(msg),
        }));
}

pub(super) fn short_err(raw: &str) -> String {
    raw.chars().take(48).collect()
}

impl super::DevSyncController {
    pub(super) fn sync_diag_marker_now(&mut self, vctx: super::DevSyncVehicleCtx) {
        if vctx.is_live_usb() {
            self.diag_marker_dirty = false;
            return;
        }
        let should_exist = self.config.share_diagnostics || self.config.developer_mode_enabled;
        match sync_dev_diag_ram_marker(&self.env.dev_diag_ram_marker, should_exist) {
            Ok(mutated) => {
                self.diag_marker_dirty = false;
                if mutated {
                    gl_log!(
                        "DEV_SYNC_DIAG_MARKER_SYNC: path={} armed={should_exist}",
                        self.env.dev_diag_ram_marker.display()
                    );
                }
            }
            Err(e) => {
                self.diag_marker_dirty = true;
                gl_warn!("DEV_SYNC_DIAG_MARKER_DEFER: {e}");
            }
        }
    }

    pub(super) fn maybe_sync_diag_marker(&mut self, vctx: super::DevSyncVehicleCtx, now: Instant) {
        if !self.diag_marker_dirty {
            return;
        }
        if self
            .last_diag_marker_attempt
            .is_some_and(|t| now.saturating_duration_since(t) < super::DIAG_MARKER_RETRY_INTERVAL)
        {
            return;
        }
        self.last_diag_marker_attempt = Some(now);
        self.sync_diag_marker_now(vctx);
    }
}
