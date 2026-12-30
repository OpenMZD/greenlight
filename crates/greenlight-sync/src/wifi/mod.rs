// SPDX-License-Identifier: GPL-3.0-or-later
//! Per-interface AP/STA Home Wi-Fi sync controller with strict `INPUT`/`OUTPUT`/`FORWARD`
//! firewall, IPv6 RA/disable before link UP, dual-radio USB STA support, and IPv4-only CarPlay AP return.

mod fs_hygiene;
#[cfg(target_os = "linux")]
mod linux;
mod linux_rules;
mod mock;

pub use fs_hygiene::{
    enforce_iface_ipv4_only_at, ensure_secure_dir, remove_wpa_config_secure,
    resolve_trusted_helper_path, stop_pidfile, write_wpa_config_secure,
};
#[cfg(target_os = "linux")]
pub use linux::LinuxWifiPlatform;
pub use linux_rules::{
    CHAIN_STA_FWD, CHAIN_STA_IN, CHAIN_STA_OUT, DEFAULT_EROFS_RESOLV_CONF_PATH,
    DEFAULT_MZD_WIFI_AP_BIN, DEFAULT_MZD_WIFI_AP_SCRIPT, build_sta_in_rules, build_sta_out_rules,
    render_erofs_eth0_udhcpc_script, render_erofs_udhcpc_script,
};
pub use mock::{MockWifiPlatform, WifiOp};

use crate::config::{SavedWifiNetwork, validate_ssid_utf8, validate_wpa_psk};
use crate::crypto::{encode_hex, zeroize_string};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const DEFAULT_WLAN_IFACE: &str = "wlan0";
pub const DEFAULT_AP_IFACE: &str = "wlan0";
pub const DEFAULT_USB_STA_IFACE: &str = "wlan1";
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

/// Firewall exceptions applied strictly on the active STA interface.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StaFirewallPolicy {
    /// Explicit validated RFC1918 LAN HTTP upload target `(ip, port)` permitted in `GREENLIGHT_STA_OUT`.
    pub lan_upload_target: Option<(Ipv4Addr, u16)>,
    /// Permit inbound TCP `<port>` in `GREENLIGHT_STA_IN` ONLY while Live SSH Debug is active.
    pub ssh_inbound_port: Option<u16>,
}

/// Select the STA wireless interface cleanly:
/// - At ACC-OFF (`acc_off == true`): ALWAYS force internal `ap_iface` (`wlan0`) because external
///   USB hub power cuts at `0.41 s`.
/// - While parked with ACC-ON (`acc_off == false`): prefer secondary USB Wi-Fi dongle (`wlan1`,
///   or first sorted non-`ap_iface` `wlan*` interface), falling back to `ap_iface`.
pub fn select_sta_iface(ap_iface: &str, available_ifaces: &[String], acc_off: bool) -> String {
    if acc_off {
        return ap_iface.to_string();
    }
    if available_ifaces
        .iter()
        .any(|i| i == DEFAULT_USB_STA_IFACE && i != ap_iface)
    {
        return DEFAULT_USB_STA_IFACE.to_string();
    }
    let mut secondary: Vec<&str> = available_ifaces
        .iter()
        .map(String::as_str)
        .filter(|i| *i != ap_iface && i.starts_with("wlan"))
        .collect();
    secondary.sort_unstable();
    secondary
        .first()
        .map(|s| (*s).to_string())
        .unwrap_or_else(|| ap_iface.to_string())
}

/// Discover available wireless interfaces under `sys_class_net` (typically `/sys/class/net`).
pub fn detect_wlan_ifaces_at(sys_class_net: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(sys_class_net) else {
        return Vec::new();
    };
    let mut ifaces: Vec<String> = rd
        .flatten()
        .filter_map(|ent| {
            let name = ent.file_name().to_str()?.to_string();
            let is_wlan = name.starts_with("wlan") || ent.path().join("wireless").exists();
            is_wlan.then_some(name)
        })
        .collect();
    ifaces.sort();
    ifaces
}

/// Validate a Linux wireless network interface name (`1..=15` chars starting with ASCII letter).
pub fn validate_iface_name(iface: &str) -> Result<(), WifiError> {
    let iface_bytes = iface.as_bytes();
    if iface_bytes.is_empty()
        || iface_bytes.len() > 15
        || !iface_bytes[0].is_ascii_alphabetic()
        || !iface_bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(WifiError::InvalidConfig(format!(
            "invalid wireless interface name {iface:?} (must start with ASCII letter, 1..=15 chars)"
        )));
    }
    Ok(())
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
    /// Construct a [`HomeWifiProfile`] with standard timeouts and CA bundle defaults.
    pub fn new(ssid: impl Into<String>, psk: impl Into<String>, iface: impl Into<String>) -> Self {
        Self {
            ssid: ssid.into(),
            psk: psk.into(),
            iface: iface.into(),
            country_code: default_country(),
            assoc_timeout_ms: default_assoc_timeout_ms(),
            dhcp_timeout_ms: default_dhcp_timeout_ms(),
            ca_bundle_path: default_ca_bundle(),
        }
    }

    pub fn validate(&self) -> Result<(), WifiError> {
        validate_iface_name(&self.iface)?;
        if self.country_code.len() != 2
            || !self.country_code.bytes().all(|b| b.is_ascii_uppercase())
        {
            return Err(WifiError::InvalidConfig(format!(
                "invalid regulatory country_code {:?}",
                self.country_code
            )));
        }
        validate_ssid_utf8(&self.ssid).map_err(|e| WifiError::InvalidConfig(e.to_string()))?;
        validate_wpa_psk(&self.psk).map_err(|e| WifiError::InvalidConfig(e.to_string()))?;
        Ok(())
    }

    /// Render a hardened WPA2-AES (`RSN`/`CCMP`) `wpa_supplicant.conf` using injection-proof
    /// unquoted hex `ssid=<hex>` so UTF-8/emoji/quote SSIDs never inject syntax.
    pub fn render_wpa_supplicant_conf(&self) -> Result<String, WifiError> {
        self.validate()?;
        let ssid_hex = encode_hex(self.ssid.as_bytes());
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
    ssid={}
    scan_ssid=1
    key_mgmt=WPA-PSK
    proto=RSN
    pairwise=CCMP
    group=CCMP
{}
}}
",
            self.country_code, ssid_hex, psk_line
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
            Self::ModeSwitchFailed(s) => write!(f, "failed switching STA iface to managed: {s}"),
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

/// Testable OS interface for AP <-> STA transitions and per-interface firewall enforcement.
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
    /// Configure optional LAN upload target & SSH inbound firewall exceptions prior to link UP.
    fn set_firewall_policy(&mut self, _policy: StaFirewallPolicy) {}
    /// Dynamically open (`Some(port)`) or close (`None`) inbound SSH TCP on `iface` while Live
    /// SSH Debug is active.
    fn set_ssh_inbound(&mut self, _iface: &str, _port: Option<u16>) -> Result<(), WifiError> {
        Ok(())
    }
}

/// Orchestrates per-interface AP/STA switching with guaranteed fail-closed cleanup.
///
/// Decouples `ap_iface` (default `"wlan0"`) from `sta_iface`: AP services are paused/resumed
/// ONLY when `sta_iface == ap_iface`, so a secondary USB Wi-Fi dongle (`wlan1`) leaves Wireless
/// CarPlay AP on `wlan0` completely uninterrupted.
pub struct WifiStaController<P: WifiPlatform> {
    platform: P,
    ap_iface: String,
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
            ap_iface: DEFAULT_AP_IFACE.to_string(),
            wpa_conf_path: PathBuf::from(DEFAULT_WPA_CONF_PATH),
            sta_active: false,
            firewall_attempted: false,
            wpa_conf_written: false,
            active_iface: None,
        }
    }

    pub fn with_ap_iface(mut self, ap_iface: impl Into<String>) -> Self {
        self.ap_iface = ap_iface.into();
        self
    }

    pub fn with_wpa_conf_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.wpa_conf_path = path.into();
        self
    }

    pub fn ap_iface(&self) -> &str {
        &self.ap_iface
    }

    pub fn active_iface(&self) -> Option<&str> {
        self.active_iface.as_deref()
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

    /// Connect STA using the strict default firewall policy (HTTPS 443 only, zero inbound SSH).
    pub fn connect_sta(&mut self, profile: &HomeWifiProfile) -> Result<StaLease, WifiError> {
        self.connect_sta_with_policy(profile, StaFirewallPolicy::default())
    }

    /// Connect STA using a multi-slot [`SavedWifiNetwork`] (WPA-PSK, 802.1X EAP-TLS, or PEAP)
    /// with the same fail-closed firewall-before-link-up guarantee.
    pub fn connect_saved_network(
        &mut self,
        network: &SavedWifiNetwork,
        iface: &str,
        country_code: &str,
        policy: StaFirewallPolicy,
        assoc_timeout: Duration,
        dhcp_timeout: Duration,
    ) -> Result<StaLease, WifiError> {
        validate_iface_name(iface)?;
        let conf_str = network
            .render_wpa_supplicant_conf(country_code)
            .map_err(|e| WifiError::InvalidConfig(e.to_string()))?;
        self.connect_with_rendered_conf(
            iface,
            ZeroizingString(conf_str),
            policy,
            assoc_timeout,
            dhcp_timeout,
        )
    }

    /// Connect STA with an explicit [`StaFirewallPolicy`], pausing CarPlay AP strictly when
    /// `profile.iface == self.ap_iface`.
    pub fn connect_sta_with_policy(
        &mut self,
        profile: &HomeWifiProfile,
        policy: StaFirewallPolicy,
    ) -> Result<StaLease, WifiError> {
        let wpa_conf = ZeroizingString(profile.render_wpa_supplicant_conf()?);
        self.connect_with_rendered_conf(
            &profile.iface,
            wpa_conf,
            policy,
            Duration::from_millis(profile.assoc_timeout_ms),
            Duration::from_millis(profile.dhcp_timeout_ms),
        )
    }

    fn connect_with_rendered_conf(
        &mut self,
        iface: &str,
        wpa_conf: ZeroizingString,
        policy: StaFirewallPolicy,
        assoc_timeout: Duration,
        dhcp_timeout: Duration,
    ) -> Result<StaLease, WifiError> {
        let iface = iface.to_string();
        self.active_iface = Some(iface.clone());
        self.platform.set_firewall_policy(policy);

        if iface == self.ap_iface {
            self.platform.stop_ap_services(&iface)?;
        }

        if let Err(e) = self.platform.switch_to_managed_mode(&iface) {
            let _ = self.teardown_for_sleep();
            return Err(e);
        }

        // Security invariant: mark attempted BEFORE running rules so partial failures always clean up,
        // and firewall + IPv6 disable MUST succeed BEFORE bringing link UP or starting wpa_supplicant.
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

        if let Err(e) = self.platform.wait_sta_associated(&iface, assoc_timeout) {
            let _ = self.teardown_for_sleep();
            return Err(e);
        }

        match self.platform.acquire_dhcp_v4(&iface, dhcp_timeout) {
            Ok(lease) => Ok(lease),
            Err(e) => {
                let _ = self.teardown_for_sleep();
                Err(e)
            }
        }
    }

    /// Open (`Some(port)`) or close (`None`) inbound SSH TCP on the active STA interface
    /// (used by `SshDebugManager`).
    pub fn set_ssh_inbound(&mut self, port: Option<u16>) -> Result<(), WifiError> {
        let Some(ref iface) = self.active_iface else {
            if port.is_some() {
                return Err(WifiError::FirewallFailed(
                    "cannot enable SSH inbound without an active STA interface".to_string(),
                ));
            }
            return Ok(());
        };
        if port.is_some() && !self.sta_active {
            return Err(WifiError::FirewallFailed(
                "cannot enable SSH inbound while STA is inactive".to_string(),
            ));
        }
        self.platform.set_ssh_inbound(iface, port)
    }

    /// Cleanly tear down STA mode, zeroize & delete temporary PSK config, remove firewall rules,
    /// and power down the STA interface.
    pub fn teardown_for_sleep(&mut self) -> Result<(), WifiError> {
        let iface = self
            .active_iface
            .clone()
            .unwrap_or_else(|| self.ap_iface.clone());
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

    /// Tear down STA mode and restore CarPlay AP mode ONLY when `active_iface == self.ap_iface`.
    /// When using a secondary USB STA dongle (`wlan1`), leaves `wlan0` CarPlay AP untouched.
    pub fn teardown_and_restore_ap(&mut self) -> Result<(), WifiError> {
        let iface = self
            .active_iface
            .clone()
            .unwrap_or_else(|| self.ap_iface.clone());
        let teardown_res = self.teardown_for_sleep();
        if iface == self.ap_iface {
            let restore_res = self.platform.restore_ap_mode(&iface);
            teardown_res.and(restore_res)
        } else {
            teardown_res
        }
    }
}
