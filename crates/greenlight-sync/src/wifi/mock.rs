// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic mock [`WifiPlatform`] recording every AP <-> STA transition, firewall policy,
//! and SSH inbound toggle.

use super::{StaFirewallPolicy, StaLease, WifiError, WifiPlatform};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WifiOp {
    StopApServices(String),
    SwitchToManaged(String),
    ApplyFirewallAndDropIpv6Ra(String),
    LinkUp(String),
    WriteWpaConfig { path: PathBuf, content: String },
    StartWpaSupplicant { iface: String, conf_path: PathBuf },
    WaitAssociated(String),
    AcquireDhcpV4(String),
    SetSshInbound { iface: String, port: Option<u16> },
    StopStaServices(String),
    RemoveWpaConfig(PathBuf),
    ClearFirewall(String),
    LinkDown(String),
    RestoreApMode(String),
}

#[derive(Debug, Default)]
pub struct MockWifiPlatform {
    pub ops: Vec<WifiOp>,
    pub firewall_policy: StaFirewallPolicy,
    pub fail_firewall: Option<String>,
    pub fail_link_up: Option<String>,
    pub fail_assoc: Option<String>,
    pub fail_dhcp: Option<String>,
    pub fail_teardown: Option<String>,
    pub fail_restore_ap: Option<String>,
    pub fail_ssh_inbound: Option<String>,
    pub lease_ip: Option<String>,
}

impl WifiPlatform for MockWifiPlatform {
    fn set_firewall_policy(&mut self, policy: StaFirewallPolicy) {
        self.firewall_policy = policy;
    }

    fn set_ssh_inbound(&mut self, iface: &str, port: Option<u16>) -> Result<(), WifiError> {
        if port == Some(0) {
            return Err(WifiError::FirewallFailed(
                "refusing SSH inbound firewall rule on port 0".to_string(),
            ));
        }
        self.ops.push(WifiOp::SetSshInbound {
            iface: iface.to_string(),
            port,
        });
        if let Some(ref msg) = self.fail_ssh_inbound {
            return Err(WifiError::FirewallFailed(msg.clone()));
        }
        self.firewall_policy.ssh_inbound_port = port;
        Ok(())
    }

    fn stop_ap_services(&mut self, iface: &str) -> Result<(), WifiError> {
        self.ops.push(WifiOp::StopApServices(iface.to_string()));
        Ok(())
    }

    fn switch_to_managed_mode(&mut self, iface: &str) -> Result<(), WifiError> {
        self.ops.push(WifiOp::SwitchToManaged(iface.to_string()));
        Ok(())
    }

    fn apply_sta_firewall_and_drop_ipv6_ra(&mut self, iface: &str) -> Result<(), WifiError> {
        self.ops
            .push(WifiOp::ApplyFirewallAndDropIpv6Ra(iface.to_string()));
        if let Some(ref msg) = self.fail_firewall {
            return Err(WifiError::FirewallFailed(msg.clone()));
        }
        Ok(())
    }

    fn link_up(&mut self, iface: &str) -> Result<(), WifiError> {
        self.ops.push(WifiOp::LinkUp(iface.to_string()));
        if let Some(ref msg) = self.fail_link_up {
            return Err(WifiError::LinkUpFailed(msg.clone()));
        }
        Ok(())
    }

    fn write_wpa_config(&mut self, path: &Path, content: &str) -> Result<(), WifiError> {
        self.ops.push(WifiOp::WriteWpaConfig {
            path: path.to_path_buf(),
            content: content.to_string(),
        });
        Ok(())
    }

    fn start_wpa_supplicant(&mut self, iface: &str, conf_path: &Path) -> Result<(), WifiError> {
        self.ops.push(WifiOp::StartWpaSupplicant {
            iface: iface.to_string(),
            conf_path: conf_path.to_path_buf(),
        });
        Ok(())
    }

    fn wait_sta_associated(&mut self, iface: &str, _timeout: Duration) -> Result<(), WifiError> {
        self.ops.push(WifiOp::WaitAssociated(iface.to_string()));
        if let Some(ref msg) = self.fail_assoc {
            return Err(WifiError::AssociationTimeout(msg.clone()));
        }
        Ok(())
    }

    fn acquire_dhcp_v4(&mut self, iface: &str, _timeout: Duration) -> Result<StaLease, WifiError> {
        self.ops.push(WifiOp::AcquireDhcpV4(iface.to_string()));
        if let Some(ref msg) = self.fail_dhcp {
            return Err(WifiError::DhcpFailed(msg.clone()));
        }
        Ok(StaLease {
            iface: iface.to_string(),
            ipv4_addr: self
                .lease_ip
                .clone()
                .unwrap_or_else(|| "192.168.1.42".to_string()),
            gateway: Some("192.168.1.1".to_string()),
        })
    }

    fn stop_sta_services(&mut self, iface: &str) -> Result<(), WifiError> {
        self.ops.push(WifiOp::StopStaServices(iface.to_string()));
        if let Some(ref msg) = self.fail_teardown {
            return Err(WifiError::TeardownFailed(msg.clone()));
        }
        Ok(())
    }

    fn remove_wpa_config(&mut self, path: &Path) -> Result<(), WifiError> {
        self.ops.push(WifiOp::RemoveWpaConfig(path.to_path_buf()));
        Ok(())
    }

    fn clear_sta_firewall(&mut self, iface: &str) -> Result<(), WifiError> {
        self.firewall_policy.ssh_inbound_port = None;
        self.ops.push(WifiOp::ClearFirewall(iface.to_string()));
        Ok(())
    }

    fn link_down(&mut self, iface: &str) -> Result<(), WifiError> {
        self.ops.push(WifiOp::LinkDown(iface.to_string()));
        Ok(())
    }

    fn restore_ap_mode(&mut self, iface: &str) -> Result<(), WifiError> {
        self.ops.push(WifiOp::RestoreApMode(iface.to_string()));
        if let Some(ref msg) = self.fail_restore_ap {
            return Err(WifiError::RestoreApFailed(msg.clone()));
        }
        Ok(())
    }
}
