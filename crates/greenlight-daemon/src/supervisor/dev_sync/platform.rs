// SPDX-License-Identifier: GPL-3.0-or-later
//! Object-safe [`WifiPlatform`] adapters bridging [`DevSyncEnv`] into `WifiStaController`.

use greenlight_sync::{StaFirewallPolicy, StaLease, WifiError, WifiPlatform};
use std::path::Path;
use std::time::Duration;

/// Newtype adapting `Box<dyn WifiPlatform>` to [`WifiPlatform`] for [`greenlight_sync::WifiStaController`].
pub(super) struct BoxedWifiPlatform(pub(super) Box<dyn WifiPlatform>);

impl WifiPlatform for BoxedWifiPlatform {
    fn stop_ap_services(&mut self, iface: &str) -> Result<(), WifiError> {
        self.0.stop_ap_services(iface)
    }

    fn switch_to_managed_mode(&mut self, iface: &str) -> Result<(), WifiError> {
        self.0.switch_to_managed_mode(iface)
    }

    fn apply_sta_firewall_and_drop_ipv6_ra(&mut self, iface: &str) -> Result<(), WifiError> {
        self.0.apply_sta_firewall_and_drop_ipv6_ra(iface)
    }

    fn link_up(&mut self, iface: &str) -> Result<(), WifiError> {
        self.0.link_up(iface)
    }

    fn write_wpa_config(&mut self, path: &Path, content: &str) -> Result<(), WifiError> {
        self.0.write_wpa_config(path, content)
    }

    fn start_wpa_supplicant(&mut self, iface: &str, conf_path: &Path) -> Result<(), WifiError> {
        self.0.start_wpa_supplicant(iface, conf_path)
    }

    fn wait_sta_associated(&mut self, iface: &str, timeout: Duration) -> Result<(), WifiError> {
        self.0.wait_sta_associated(iface, timeout)
    }

    fn acquire_dhcp_v4(&mut self, iface: &str, timeout: Duration) -> Result<StaLease, WifiError> {
        self.0.acquire_dhcp_v4(iface, timeout)
    }

    fn stop_sta_services(&mut self, iface: &str) -> Result<(), WifiError> {
        self.0.stop_sta_services(iface)
    }

    fn remove_wpa_config(&mut self, path: &Path) -> Result<(), WifiError> {
        self.0.remove_wpa_config(path)
    }

    fn clear_sta_firewall(&mut self, iface: &str) -> Result<(), WifiError> {
        self.0.clear_sta_firewall(iface)
    }

    fn link_down(&mut self, iface: &str) -> Result<(), WifiError> {
        self.0.link_down(iface)
    }

    fn restore_ap_mode(&mut self, iface: &str) -> Result<(), WifiError> {
        self.0.restore_ap_mode(iface)
    }

    fn set_firewall_policy(&mut self, policy: StaFirewallPolicy) {
        self.0.set_firewall_policy(policy);
    }

    fn set_ssh_inbound(&mut self, iface: &str, port: Option<u16>) -> Result<(), WifiError> {
        self.0.set_ssh_inbound(iface, port)
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) struct UnsupportedWifiPlatform;

#[cfg(not(target_os = "linux"))]
impl WifiPlatform for UnsupportedWifiPlatform {
    fn stop_ap_services(&mut self, _iface: &str) -> Result<(), WifiError> {
        Err(WifiError::StopApFailed(
            "Wi-Fi STA switching requires Linux".to_string(),
        ))
    }

    fn switch_to_managed_mode(&mut self, _iface: &str) -> Result<(), WifiError> {
        Err(WifiError::ModeSwitchFailed(
            "Wi-Fi STA switching requires Linux".to_string(),
        ))
    }

    fn apply_sta_firewall_and_drop_ipv6_ra(&mut self, _iface: &str) -> Result<(), WifiError> {
        Err(WifiError::FirewallFailed(
            "Wi-Fi STA firewall requires Linux".to_string(),
        ))
    }

    fn link_up(&mut self, _iface: &str) -> Result<(), WifiError> {
        Err(WifiError::LinkUpFailed(
            "Wi-Fi STA link requires Linux".to_string(),
        ))
    }

    fn write_wpa_config(&mut self, _path: &Path, _content: &str) -> Result<(), WifiError> {
        Ok(())
    }

    fn start_wpa_supplicant(&mut self, _iface: &str, _conf_path: &Path) -> Result<(), WifiError> {
        Err(WifiError::WpaStartFailed(
            "wpa_supplicant requires Linux".to_string(),
        ))
    }

    fn wait_sta_associated(&mut self, _iface: &str, _timeout: Duration) -> Result<(), WifiError> {
        Err(WifiError::AssociationTimeout(
            "Wi-Fi STA requires Linux".to_string(),
        ))
    }

    fn acquire_dhcp_v4(&mut self, _iface: &str, _timeout: Duration) -> Result<StaLease, WifiError> {
        Err(WifiError::DhcpFailed(
            "DHCPv4 STA requires Linux".to_string(),
        ))
    }

    fn stop_sta_services(&mut self, _iface: &str) -> Result<(), WifiError> {
        Ok(())
    }

    fn remove_wpa_config(&mut self, _path: &Path) -> Result<(), WifiError> {
        Ok(())
    }

    fn clear_sta_firewall(&mut self, _iface: &str) -> Result<(), WifiError> {
        Ok(())
    }

    fn link_down(&mut self, _iface: &str) -> Result<(), WifiError> {
        Ok(())
    }

    fn restore_ap_mode(&mut self, _iface: &str) -> Result<(), WifiError> {
        Ok(())
    }
}
