//! WL1285Q sequential AP -> STA Home Wi-Fi sync controller with strict inbound/outbound/forward
//! firewall, IPv6 RA drop, and IPv4-only CarPlay AP return (Issue #4, Milestone 2).
//!
//! Hardware note (Mazda Gen-1 TI WL1285Q on `usdhc2`):
//! Switching sequentially (`stop hostapd/udhcpd` -> `ip link set wlan0 down` ->
//! `iw dev wlan0 set type managed` -> firewall + IPv6 RA/disable -> `ip link set wlan0 up` ->
//! `wpa_supplicant` -> `udhcpc`) reuses the already loaded `wl128x-fw-5-sr.bin` /
//! `wl128x-fw-5-mr.bin` firmware with ZERO firmware reload.
//!
//! Security invariants:
//! - `wlan0` MUST stay `DOWN` while switching to `managed` mode and applying the firewall
//!   (`INPUT` + `OUTPUT` + `FORWARD` DROP chains) and IPv6 disable (`accept_ra=0`,
//!   `disable_ipv6=1`). Link `UP` and `wpa_supplicant` MUST NOT run unless firewall setup succeeds.
//! - Temporary `wpa_supplicant.conf` is written inside a `0700` non-symlink runtime directory
//!   (`/run/greenlight/sta-wpa.conf`) using `O_CREAT | O_EXCL | O_NOFOLLOW` + `fchmod(0600)`,
//!   scrubbed from RAM via volatile zeroization immediately after writing, and overwritten with
//!   zeros + `fsync` before unlinking on teardown.
//! - On AP restore (`ACC_ON`), `net.ipv6.conf.<iface>.disable_ipv6` is kept at `1` so Wireless
//!   CarPlay stays IPv4-only and iOS tags UDP TimeSync replies WMM AC_VO (`0xC0`) instead of `0x00`.

mod fs_hygiene;
#[cfg(target_os = "linux")]
mod linux;
mod mock;

pub use fs_hygiene::{
    enforce_iface_ipv4_only_at, ensure_secure_dir, remove_wpa_config_secure, stop_pidfile,
    write_wpa_config_secure,
};
#[cfg(target_os = "linux")]
pub use linux::LinuxWifiPlatform;
pub use mock::{MockWifiPlatform, WifiOp};

use crate::crypto::zeroize_string;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const DEFAULT_WLAN_IFACE: &str = "wlan0";
pub const DEFAULT_RUNTIME_DIR: &str = "/run/greenlight";
pub const DEFAULT_WPA_CONF_PATH: &str = "/run/greenlight/sta-wpa.conf";
pub const DEFAULT_CA_BUNDLE_PATH: &str = "/etc/ssl/certs/ca-certificates.crt";

/// RAII wrapper ensuring temporary secret strings (e.g., rendered `wpa_supplicant.conf`) are
/// zeroized in RAM on every exit path (normal return, error, or panic).
struct ZeroizingString(String);

impl ZeroizingString {
    fn as_str(&self) -> &str {
        &self.0
    }
}

impl Drop for ZeroizingString {
    fn drop(&mut self) {
        zeroize_string(&mut self.0);
    }
}

/// Validated Home Wi-Fi STA credentials and timeouts.
///
/// The `psk` field is redacted in [`fmt::Debug`] and zeroized in RAM on [`Drop`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeWifiProfile {
    pub ssid: String,
    /// WPA2-PSK passphrase (8..=63 printable ASCII `0x20..=0x7e`) or 64-char hex PMK.
    pub psk: String,
    #[serde(default = "default_iface")]
    pub iface: String,
    #[serde(default = "default_country")]
    pub country_code: String,
    #[serde(default = "default_assoc_timeout_ms")]
    pub assoc_timeout_ms: u64,
    #[serde(default = "default_dhcp_timeout_ms")]
    pub dhcp_timeout_ms: u64,
    #[serde(default = "default_ca_bundle")]
    pub ca_bundle_path: PathBuf,
}

impl Drop for HomeWifiProfile {
    fn drop(&mut self) {
        zeroize_string(&mut self.psk);
    }
}

impl fmt::Debug for HomeWifiProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HomeWifiProfile")
            .field("ssid", &self.ssid)
            .field("psk", &"<redacted>")
            .field("iface", &self.iface)
            .field("country_code", &self.country_code)
            .field("assoc_timeout_ms", &self.assoc_timeout_ms)
            .field("dhcp_timeout_ms", &self.dhcp_timeout_ms)
            .field("ca_bundle_path", &self.ca_bundle_path)
            .finish()
    }
}

fn default_iface() -> String {
    DEFAULT_WLAN_IFACE.to_string()
}
fn default_country() -> String {
    "US".to_string()
}
fn default_assoc_timeout_ms() -> u64 {
    12_000
}
fn default_dhcp_timeout_ms() -> u64 {
    10_000
}
fn default_ca_bundle() -> PathBuf {
    PathBuf::from(DEFAULT_CA_BUNDLE_PATH)
}

impl HomeWifiProfile {
    pub fn validate(&self) -> Result<(), WifiError> {
        let iface_bytes = self.iface.as_bytes();
        if iface_bytes.is_empty()
            || iface_bytes.len() > 15
            || !iface_bytes[0].is_ascii_alphabetic()
            || !iface_bytes
                .iter()
                .all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(WifiError::InvalidConfig(format!(
                "invalid wireless interface name {:?} (must start with ASCII letter, 1..=15 chars)",
                self.iface
            )));
        }
        if self.country_code.len() != 2
            || !self.country_code.bytes().all(|b| b.is_ascii_uppercase())
        {
            return Err(WifiError::InvalidConfig(format!(
                "invalid regulatory country_code {:?}",
                self.country_code
            )));
        }
        if self.ssid.is_empty()
            || self.ssid.len() > 32
            || self
                .ssid
                .bytes()
                .any(|b| b < 0x20 || b == 0x7f || b == b'"' || b == b'\\')
        {
            return Err(WifiError::InvalidConfig(
                "SSID must be 1..=32 printable chars without quotes, backslashes, or control chars"
                    .to_string(),
            ));
        }

        let is_hex_pmk = self.psk.len() == 64 && self.psk.bytes().all(|b| b.is_ascii_hexdigit());
        let is_passphrase = (8..=63).contains(&self.psk.len())
            && self
                .psk
                .bytes()
                .all(|b| (0x20..=0x7e).contains(&b) && b != b'"' && b != b'\\');
        if !is_hex_pmk && !is_passphrase {
            return Err(WifiError::InvalidConfig(
                "PSK must be an 8..=63 char printable ASCII (0x20..=0x7e, no quotes/backslashes) WPA2 passphrase or 64-hex PMK"
                    .to_string(),
            ));
        }
        Ok(())
    }

    /// Render a hardened WPA2-AES (`RSN`/`CCMP`) `wpa_supplicant.conf` after validation.
    /// Omits unused `ctrl_interface` to minimize local attack surface.
    pub fn render_wpa_supplicant_conf(&self) -> Result<String, WifiError> {
        self.validate()?;
        let is_hex_pmk = self.psk.len() == 64 && self.psk.bytes().all(|b| b.is_ascii_hexdigit());
        let psk_line = if is_hex_pmk {
            format!("    psk={}", self.psk)
        } else {
            format!("    psk=\"{}\"", self.psk)
        };
        Ok(format!(
            "\
update_config=0
country={}
ap_scan=1

network={{
    ssid=\"{}\"
    scan_ssid=1
    key_mgmt=WPA-PSK
    proto=RSN
    pairwise=CCMP
    group=CCMP
{}
}}
",
            self.country_code, self.ssid, psk_line
        ))
    }
}

/// Acquired IPv4 DHCP lease info for STA sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaLease {
    pub iface: String,
    pub ipv4_addr: String,
    pub gateway: Option<String>,
}

/// Errors produced during AP -> STA switching, firewall setup, or teardown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WifiError {
    InvalidConfig(String),
    StopApFailed(String),
    ModeSwitchFailed(String),
    FirewallFailed(String),
    LinkUpFailed(String),
    WpaConfigFailed(String),
    WpaStartFailed(String),
    AssociationTimeout(String),
    DhcpFailed(String),
    TeardownFailed(String),
    RestoreApFailed(String),
}

impl fmt::Display for WifiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(s) => write!(f, "invalid Wi-Fi profile: {s}"),
            Self::StopApFailed(s) => write!(f, "failed stopping CarPlay AP services: {s}"),
            Self::ModeSwitchFailed(s) => write!(f, "failed switching wlan0 to managed STA: {s}"),
            Self::FirewallFailed(s) => {
                write!(f, "failed applying strict STA firewall / IPv6 RA drop: {s}")
            }
            Self::LinkUpFailed(s) => write!(f, "failed bringing STA link up: {s}"),
            Self::WpaConfigFailed(s) => write!(f, "failed writing 0600 wpa_supplicant.conf: {s}"),
            Self::WpaStartFailed(s) => write!(f, "failed starting wpa_supplicant: {s}"),
            Self::AssociationTimeout(s) => write!(f, "Home Wi-Fi STA association failed: {s}"),
            Self::DhcpFailed(s) => write!(f, "DHCPv4 lease acquisition failed: {s}"),
            Self::TeardownFailed(s) => write!(f, "STA teardown error: {s}"),
            Self::RestoreApFailed(s) => {
                write!(f, "failed restoring CarPlay AP mode / IPv4-only state: {s}")
            }
        }
    }
}

impl std::error::Error for WifiError {}

/// Testable OS interface for WL1285Q AP <-> STA transitions and firewall enforcement.
pub trait WifiPlatform: Send {
    fn stop_ap_services(&mut self, iface: &str) -> Result<(), WifiError>;
    /// Bring `iface` DOWN and switch to `managed` mode (MUST keep link DOWN until firewall succeeds).
    fn switch_to_managed_mode(&mut self, iface: &str) -> Result<(), WifiError>;
    fn apply_sta_firewall_and_drop_ipv6_ra(&mut self, iface: &str) -> Result<(), WifiError>;
    /// Bring `iface` UP strictly AFTER firewall + IPv6 disable succeed.
    fn link_up(&mut self, iface: &str) -> Result<(), WifiError>;
    fn write_wpa_config(&mut self, path: &Path, content: &str) -> Result<(), WifiError>;
    fn start_wpa_supplicant(&mut self, iface: &str, conf_path: &Path) -> Result<(), WifiError>;
    fn wait_sta_associated(&mut self, iface: &str, timeout: Duration) -> Result<(), WifiError>;
    fn acquire_dhcp_v4(&mut self, iface: &str, timeout: Duration) -> Result<StaLease, WifiError>;
    fn stop_sta_services(&mut self, iface: &str) -> Result<(), WifiError>;
    fn remove_wpa_config(&mut self, path: &Path) -> Result<(), WifiError>;
    fn clear_sta_firewall(&mut self, iface: &str) -> Result<(), WifiError>;
    fn link_down(&mut self, iface: &str) -> Result<(), WifiError>;
    /// Switch `iface` back to `__ap` mode and keep `iface` IPv4-only (`disable_ipv6=1`) for CarPlay.
    fn restore_ap_mode(&mut self, iface: &str) -> Result<(), WifiError>;
}

/// Orchestrates the sequential WL1285Q AP -> STA switch with guaranteed fail-closed cleanup.
///
/// Implements [`Drop`] so early returns or panics while STA/firewall/PSK state is active
/// always run fail-closed teardown.
pub struct WifiStaController<P: WifiPlatform> {
    platform: P,
    wpa_conf_path: PathBuf,
    sta_active: bool,
    firewall_attempted: bool,
    wpa_conf_written: bool,
    active_iface: Option<String>,
}

impl<P: WifiPlatform> Drop for WifiStaController<P> {
    fn drop(&mut self) {
        if self.sta_active || self.firewall_attempted || self.wpa_conf_written {
            let _ = self.teardown_for_sleep();
        }
    }
}

impl<P: WifiPlatform> WifiStaController<P> {
    pub fn new(platform: P) -> Self {
        Self {
            platform,
            wpa_conf_path: PathBuf::from(DEFAULT_WPA_CONF_PATH),
            sta_active: false,
            firewall_attempted: false,
            wpa_conf_written: false,
            active_iface: None,
        }
    }

    pub fn with_wpa_conf_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.wpa_conf_path = path.into();
        self
    }

    pub fn platform(&self) -> &P {
        &self.platform
    }

    pub fn platform_mut(&mut self) -> &mut P {
        &mut self.platform
    }

    pub fn is_sta_active(&self) -> bool {
        self.sta_active
    }

    /// Execute the exact WL1285Q sequential AP -> STA switch:
    /// 1. Validate profile & render hardened WPA2-AES config (wrapped in RAM-zeroizing guard)
    /// 2. Stop `hostapd` & `udhcpd`
    /// 3. Bring `wlan0` DOWN and switch to `managed` mode (zero WL1285Q firmware reload!)
    /// 4. Install strict `INPUT` + `OUTPUT` + `FORWARD` DROP firewall + IPv6 RA/disable (fail-closed!)
    /// 5. Bring `wlan0` UP (strictly AFTER step 4 succeeds!)
    /// 6. Write `0600` `wpa_supplicant.conf` (scrubbing RAM copy immediately), associate, and acquire DHCPv4
    ///
    /// On ANY error after step 2, automatically runs fail-closed STA teardown, firewall cleanup
    /// (including partial firewall installs), and PSK zeroization/removal.
    pub fn connect_sta(&mut self, profile: &HomeWifiProfile) -> Result<StaLease, WifiError> {
        let wpa_conf = ZeroizingString(profile.render_wpa_supplicant_conf()?);
        let iface = profile.iface.clone();
        self.active_iface = Some(iface.clone());

        self.platform.stop_ap_services(&iface)?;

        if let Err(e) = self.platform.switch_to_managed_mode(&iface) {
            let _ = self.teardown_for_sleep();
            return Err(e);
        }

        // Security invariant: mark attempted BEFORE running rules so partial failures always clean up,
        // and firewall + IPv6 disable MUST succeed BEFORE bringing link UP or starting wpa_supplicant!
        self.firewall_attempted = true;
        if let Err(e) = self.platform.apply_sta_firewall_and_drop_ipv6_ra(&iface) {
            let _ = self.teardown_for_sleep();
            return Err(e);
        }

        if let Err(e) = self.platform.link_up(&iface) {
            let _ = self.teardown_for_sleep();
            return Err(e);
        }

        self.wpa_conf_written = true;
        let write_res = self
            .platform
            .write_wpa_config(&self.wpa_conf_path, wpa_conf.as_str());
        // Scrub rendered PSK config from RAM immediately after handoff to disk.
        drop(wpa_conf);
        if let Err(e) = write_res {
            let _ = self.teardown_for_sleep();
            return Err(e);
        }

        self.sta_active = true;
        if let Err(e) = self
            .platform
            .start_wpa_supplicant(&iface, &self.wpa_conf_path)
        {
            let _ = self.teardown_for_sleep();
            return Err(e);
        }

        if let Err(e) = self
            .platform
            .wait_sta_associated(&iface, Duration::from_millis(profile.assoc_timeout_ms))
        {
            let _ = self.teardown_for_sleep();
            return Err(e);
        }

        match self
            .platform
            .acquire_dhcp_v4(&iface, Duration::from_millis(profile.dhcp_timeout_ms))
        {
            Ok(lease) => Ok(lease),
            Err(e) => {
                let _ = self.teardown_for_sleep();
                Err(e)
            }
        }
    }

    /// Cleanly tear down STA mode, zeroize & delete temporary PSK config, remove firewall rules,
    /// and power down `wlan0` for `0.002 A` deep sleep.
    pub fn teardown_for_sleep(&mut self) -> Result<(), WifiError> {
        let iface = self
            .active_iface
            .clone()
            .unwrap_or_else(|| DEFAULT_WLAN_IFACE.to_string());
        let mut first_err: Option<WifiError> = None;

        if let Err(e) = self.platform.stop_sta_services(&iface) {
            first_err.get_or_insert(e);
        }
        if let Err(e) = self.platform.remove_wpa_config(&self.wpa_conf_path) {
            first_err.get_or_insert(e);
        }
        self.wpa_conf_written = false;

        if let Err(e) = self.platform.link_down(&iface) {
            first_err.get_or_insert(e);
        }
        if self.firewall_attempted {
            if let Err(e) = self.platform.clear_sta_firewall(&iface) {
                first_err.get_or_insert(e);
            }
            self.firewall_attempted = false;
        }

        self.sta_active = false;
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Tear down STA mode and hand `wlan0` cleanly back to CarPlay AP mode (driver returned ACC ON).
    /// Always attempts `restore_ap_mode` (keeping `wlan0` IPv4-only) even if teardown returned an error.
    pub fn teardown_and_restore_ap(&mut self) -> Result<(), WifiError> {
        let iface = self
            .active_iface
            .clone()
            .unwrap_or_else(|| DEFAULT_WLAN_IFACE.to_string());
        let teardown_res = self.teardown_for_sleep();
        let restore_res = self.platform.restore_ap_mode(&iface);
        teardown_res.and(restore_res)
    }
}
