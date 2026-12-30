// SPDX-License-Identifier: GPL-3.0-or-later
//! Real Linux per-interface AP <-> STA implementation with Layer-1 `mzd-wifi-ap` handoff,
//! EROFS-safe `/run/mzd-init/resolv.conf` DHCPv4 DNS, strict `iptables` firewall, and SSH gate.

use super::fs_hygiene::{
    enforce_iface_ipv4_only_at, ensure_secure_dir, remove_wpa_config_secure,
    resolve_trusted_helper_path, stop_pidfile, write_sysctl_value_no_follow,
    write_wpa_config_secure,
};
use super::linux_rules::{
    CHAIN_STA_FWD, CHAIN_STA_IN, CHAIN_STA_OUT, DEFAULT_EROFS_RESOLV_CONF_PATH,
    DEFAULT_MZD_WIFI_AP_BIN, DEFAULT_MZD_WIFI_AP_SCRIPT, build_sta_in_rules, build_sta_out_rules,
    render_erofs_udhcpc_script,
};
use super::{DEFAULT_RUNTIME_DIR, StaFirewallPolicy, StaLease, WifiError, WifiPlatform};
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const HOSTAPD_PID_PATH: &str = "/run/mzd-init/hostapd.pid";
const UDHCPD_PID_PATH: &str = "/run/mzd-init/udhcpd.pid";

#[derive(Debug, Clone)]
pub struct LinuxWifiPlatform {
    runtime_dir: PathBuf,
    mzd_wifi_ap_bin: PathBuf,
    resolv_conf_path: PathBuf,
    firewall_policy: StaFirewallPolicy,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl Default for LinuxWifiPlatform {
    fn default() -> Self {
        Self {
            runtime_dir: PathBuf::from(DEFAULT_RUNTIME_DIR),
            mzd_wifi_ap_bin: PathBuf::from(DEFAULT_MZD_WIFI_AP_BIN),
            resolv_conf_path: PathBuf::from(DEFAULT_EROFS_RESOLV_CONF_PATH),
            firewall_policy: StaFirewallPolicy::default(),
            cancel: None,
        }
    }
}

impl LinuxWifiPlatform {
    pub fn with_runtime_dir(runtime_dir: impl Into<PathBuf>) -> Self {
        Self {
            runtime_dir: runtime_dir.into(),
            ..Self::default()
        }
    }

    pub fn with_mzd_wifi_ap_bin(mut self, path: impl Into<PathBuf>) -> Self {
        self.mzd_wifi_ap_bin = path.into();
        self
    }

    pub fn with_resolv_conf_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.resolv_conf_path = path.into();
        self
    }

    /// Attach a cooperative cancellation flag polled during `wait_sta_associated` and
    /// `acquire_dhcp_v4` so `ACC ON` / Reverse / emergency sleep aborts within `<= 200 ms`.
    pub fn with_cancel_flag(
        mut self,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        self.cancel = Some(cancel);
        self
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire))
    }

    fn wpa_pid_path(&self, iface: &str) -> PathBuf {
        self.runtime_dir.join(format!("sta-wpa-{iface}.pid"))
    }

    fn udhcpc_pid_path(&self, iface: &str) -> PathBuf {
        self.runtime_dir.join(format!("sta-udhcpc-{iface}.pid"))
    }

    fn udhcpc_script_path(&self) -> PathBuf {
        self.runtime_dir.join("sta-udhcpc.script")
    }

    fn resolve_mzd_wifi_ap_helper(&self) -> Option<PathBuf> {
        if let Some(resolved) = resolve_trusted_helper_path(&self.mzd_wifi_ap_bin) {
            return Some(resolved);
        }
        if self.mzd_wifi_ap_bin == Path::new(DEFAULT_MZD_WIFI_AP_BIN) {
            return resolve_trusted_helper_path(Path::new(DEFAULT_MZD_WIFI_AP_SCRIPT));
        }
        None
    }

    fn run_cmd(prog: &str, args: &[&str]) -> Result<String, String> {
        let out = std::process::Command::new(prog)
            .args(args)
            .output()
            .map_err(|e| format!("{prog}: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(format!(
                "{prog} {:?} exited {:?}: {}",
                args,
                out.status.code(),
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }

    fn run_iptables_owned(args: &[String]) -> Result<(), WifiError> {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        Self::run_cmd("iptables", &refs)
            .map(|_| ())
            .map_err(WifiError::FirewallFailed)
    }

    fn iptables_delete_all(args: &[&str]) {
        for _ in 0..16 {
            if Self::run_cmd("iptables", args).is_err() {
                break;
            }
        }
    }

    fn add_established_accept(chain: &str) -> Result<(), WifiError> {
        Self::run_cmd(
            "iptables",
            &[
                "-A",
                chain,
                "-m",
                "conntrack",
                "--ctstate",
                "ESTABLISHED,RELATED",
                "-j",
                "ACCEPT",
            ],
        )
        .or_else(|_| {
            Self::run_cmd(
                "iptables",
                &[
                    "-A",
                    chain,
                    "-m",
                    "state",
                    "--state",
                    "ESTABLISHED,RELATED",
                    "-j",
                    "ACCEPT",
                ],
            )
        })
        .map(|_| ())
        .map_err(WifiError::FirewallFailed)
    }

    fn ensure_fresh_chain(chain: &str) -> Result<(), WifiError> {
        let _ = Self::run_cmd("iptables", &["-N", chain]);
        Self::run_cmd("iptables", &["-F", chain]).map_err(WifiError::FirewallFailed)?;
        Ok(())
    }

    fn prepare_erofs_udhcpc_script(&self) -> Result<PathBuf, WifiError> {
        let resolv = self.resolv_conf_path.to_str().ok_or_else(|| {
            WifiError::DhcpFailed("resolv_conf_path is not valid UTF-8".to_string())
        })?;
        let script = render_erofs_udhcpc_script(resolv)?;
        let script_path = self.udhcpc_script_path();
        write_wpa_config_secure(&script_path, &script)
            .map_err(|e| WifiError::DhcpFailed(format!("write udhcpc script: {e}")))?;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700))
            .map_err(|e| WifiError::DhcpFailed(format!("chmod 0700 udhcpc script: {e}")))?;
        Ok(script_path)
    }

    fn parse_default_gateway(iface: &str) -> Option<String> {
        let out = Self::run_cmd("ip", &["-4", "route", "show", "dev", iface]).ok()?;
        out.lines().find_map(|ln| {
            let mut toks = ln.split_whitespace();
            if toks.next()? != "default" {
                return None;
            }
            while let Some(tok) = toks.next() {
                if tok == "via" {
                    return toks.next().map(str::to_string);
                }
            }
            None
        })
    }
}

impl WifiPlatform for LinuxWifiPlatform {
    fn set_firewall_policy(&mut self, policy: StaFirewallPolicy) {
        self.firewall_policy = policy;
    }

    fn set_ssh_inbound(&mut self, _iface: &str, port: Option<u16>) -> Result<(), WifiError> {
        if port == Some(0) {
            return Err(WifiError::FirewallFailed(
                "refusing SSH inbound firewall rule on port 0".to_string(),
            ));
        }
        let prev_port = self.firewall_policy.ssh_inbound_port.take();
        if let Some(old) = prev_port {
            let old_str = old.to_string();
            Self::iptables_delete_all(&[
                "-D",
                CHAIN_STA_IN,
                "-p",
                "tcp",
                "--dport",
                &old_str,
                "-j",
                "ACCEPT",
            ]);
        }
        if let Some(new_port) = port {
            let port_str = new_port.to_string();
            if prev_port != Some(new_port) {
                Self::iptables_delete_all(&[
                    "-D",
                    CHAIN_STA_IN,
                    "-p",
                    "tcp",
                    "--dport",
                    &port_str,
                    "-j",
                    "ACCEPT",
                ]);
            }
            Self::run_cmd(
                "iptables",
                &[
                    "-I",
                    CHAIN_STA_IN,
                    "2",
                    "-p",
                    "tcp",
                    "--dport",
                    &port_str,
                    "-j",
                    "ACCEPT",
                ],
            )
            .map_err(WifiError::FirewallFailed)?;
            self.firewall_policy.ssh_inbound_port = Some(new_port);
        }
        Ok(())
    }

    fn stop_ap_services(&mut self, iface: &str) -> Result<(), WifiError> {
        if let Some(helper_path) = self.resolve_mzd_wifi_ap_helper() {
            let helper = helper_path.to_string_lossy().into_owned();
            if Self::run_cmd(&helper, &["pause", "--iface", iface]).is_ok() {
                return Ok(());
            }
        }
        let _ = stop_pidfile(
            Path::new(HOSTAPD_PID_PATH),
            Some("hostapd"),
            Duration::from_millis(800),
        );
        let _ = stop_pidfile(
            Path::new(UDHCPD_PID_PATH),
            Some("udhcpd"),
            Duration::from_millis(500),
        );
        let _ = Self::run_cmd("killall", &["hostapd"]);
        let _ = Self::run_cmd("killall", &["udhcpd"]);
        let _ = Self::run_cmd("ip", &["addr", "flush", "dev", iface]);
        Ok(())
    }

    fn switch_to_managed_mode(&mut self, iface: &str) -> Result<(), WifiError> {
        // Keep link DOWN until firewall & IPv6 disable are installed.
        Self::run_cmd("ip", &["link", "set", iface, "down"])
            .map_err(WifiError::ModeSwitchFailed)?;
        Self::run_cmd("iw", &["dev", iface, "set", "type", "managed"])
            .map_err(WifiError::ModeSwitchFailed)?;
        Ok(())
    }

    fn apply_sta_firewall_and_drop_ipv6_ra(&mut self, iface: &str) -> Result<(), WifiError> {
        // 1. Drop IPv6 Router Advertisements & disable IPv6 on STA interface while link is DOWN.
        let accept_ra = format!("/proc/sys/net/ipv6/conf/{iface}/accept_ra");
        let disable_v6 = format!("/proc/sys/net/ipv6/conf/{iface}/disable_ipv6");
        write_sysctl_value_no_follow(Path::new(&accept_ra), "0\n")
            .map_err(|e| WifiError::FirewallFailed(format!("{accept_ra}: {e}")))?;
        enforce_iface_ipv4_only_at(Path::new(&disable_v6))
            .map_err(|e| WifiError::FirewallFailed(format!("{disable_v6}: {e}")))?;

        // 2. INPUT chain: ESTABLISHED,RELATED + DHCPv4 (+ optional SSH TCP port) + DROP.
        let in_rules = build_sta_in_rules(self.firewall_policy.ssh_inbound_port)?;
        Self::ensure_fresh_chain(CHAIN_STA_IN)?;
        Self::add_established_accept(CHAIN_STA_IN)?;
        for rule in in_rules {
            Self::run_iptables_owned(&rule)?;
        }
        Self::iptables_delete_all(&["-D", "INPUT", "-i", iface, "-j", CHAIN_STA_IN]);
        Self::run_cmd(
            "iptables",
            &["-I", "INPUT", "1", "-i", iface, "-j", CHAIN_STA_IN],
        )
        .map_err(WifiError::FirewallFailed)?;

        // 3. OUTPUT chain: ESTABLISHED,RELATED + DHCPv4 + DNS + HTTPS 443 (+ optional exact LAN target) + DROP.
        let out_rules = build_sta_out_rules(self.firewall_policy.lan_upload_target)?;
        Self::ensure_fresh_chain(CHAIN_STA_OUT)?;
        Self::add_established_accept(CHAIN_STA_OUT)?;
        for rule in out_rules {
            Self::run_iptables_owned(&rule)?;
        }
        Self::iptables_delete_all(&["-D", "OUTPUT", "-o", iface, "-j", CHAIN_STA_OUT]);
        Self::run_cmd(
            "iptables",
            &["-I", "OUTPUT", "1", "-o", iface, "-j", CHAIN_STA_OUT],
        )
        .map_err(WifiError::FirewallFailed)?;

        // 4. FORWARD chain: unconditionally DROP traffic forwarded to/from STA interface.
        Self::ensure_fresh_chain(CHAIN_STA_FWD)?;
        Self::run_cmd("iptables", &["-A", CHAIN_STA_FWD, "-j", "DROP"])
            .map_err(WifiError::FirewallFailed)?;
        Self::iptables_delete_all(&["-D", "FORWARD", "-i", iface, "-j", CHAIN_STA_FWD]);
        Self::iptables_delete_all(&["-D", "FORWARD", "-o", iface, "-j", CHAIN_STA_FWD]);
        Self::run_cmd(
            "iptables",
            &["-I", "FORWARD", "1", "-i", iface, "-j", CHAIN_STA_FWD],
        )
        .map_err(WifiError::FirewallFailed)?;
        Self::run_cmd(
            "iptables",
            &["-I", "FORWARD", "1", "-o", iface, "-j", CHAIN_STA_FWD],
        )
        .map_err(WifiError::FirewallFailed)?;

        Ok(())
    }

    fn link_up(&mut self, iface: &str) -> Result<(), WifiError> {
        Self::run_cmd("ip", &["link", "set", iface, "up"]).map_err(WifiError::LinkUpFailed)?;
        Ok(())
    }

    fn write_wpa_config(&mut self, path: &Path, content: &str) -> Result<(), WifiError> {
        write_wpa_config_secure(path, content)
    }

    fn start_wpa_supplicant(&mut self, iface: &str, conf_path: &Path) -> Result<(), WifiError> {
        ensure_secure_dir(&self.runtime_dir)?;
        let pid_path = self.wpa_pid_path(iface);
        let _ = fs::remove_file(&pid_path);
        let conf = conf_path.to_string_lossy();
        let pid_arg = pid_path.to_string_lossy();
        Self::run_cmd(
            "wpa_supplicant",
            &["-B", "-Dnl80211", "-i", iface, "-c", &conf, "-P", &pid_arg],
        )
        .map_err(WifiError::WpaStartFailed)?;
        Ok(())
    }

    fn wait_sta_associated(&mut self, iface: &str, timeout: Duration) -> Result<(), WifiError> {
        let start = std::time::Instant::now();
        while start.elapsed() < timeout {
            if self.is_cancelled() {
                return Err(WifiError::AssociationTimeout(format!(
                    "association cancelled on {iface}"
                )));
            }
            if let Ok(out) = Self::run_cmd("iw", &["dev", iface, "link"])
                && out.contains("Connected to")
            {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err(WifiError::AssociationTimeout(format!(
            "timed out waiting for {iface} association after {} ms",
            timeout.as_millis()
        )))
    }

    fn acquire_dhcp_v4(&mut self, iface: &str, timeout: Duration) -> Result<StaLease, WifiError> {
        if self.is_cancelled() {
            return Err(WifiError::DhcpFailed(format!("DHCP cancelled on {iface}")));
        }
        ensure_secure_dir(&self.runtime_dir)?;
        let script_path = self.prepare_erofs_udhcpc_script()?;
        let pid_path = self.udhcpc_pid_path(iface);
        let _ = fs::remove_file(&pid_path);
        let pid_arg = pid_path.to_string_lossy().into_owned();
        let script_arg = script_path.to_string_lossy().into_owned();
        let tries = (timeout.as_secs() / 2).clamp(2, 10).to_string();
        let args = [
            "-i",
            iface,
            "-p",
            &pid_arg,
            "-s",
            &script_arg,
            "-n",
            "-q",
            "-t",
            &tries,
            "-T",
            "2",
        ];
        let mut child = std::process::Command::new("udhcpc")
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| WifiError::DhcpFailed(format!("udhcpc: {e}")))?;

        let deadline = std::time::Instant::now() + timeout + Duration::from_secs(5);
        let status = loop {
            if self.is_cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                let _ = fs::remove_file(&pid_path);
                return Err(WifiError::DhcpFailed(format!("DHCP cancelled on {iface}")));
            }
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = fs::remove_file(&pid_path);
                        return Err(WifiError::DhcpFailed(format!(
                            "udhcpc timed out on {iface}"
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = fs::remove_file(&pid_path);
                    return Err(WifiError::DhcpFailed(format!("wait udhcpc: {e}")));
                }
            }
        };
        let _ = fs::remove_file(&pid_path);
        if !status.success() {
            let mut stderr_buf = Vec::new();
            if let Some(se) = child.stderr.take() {
                let _ = se.take(2048).read_to_end(&mut stderr_buf);
            }
            return Err(WifiError::DhcpFailed(format!(
                "udhcpc {:?} exited {:?}: {}",
                args,
                status.code(),
                String::from_utf8_lossy(&stderr_buf).trim()
            )));
        }

        let out = Self::run_cmd("ip", &["-4", "addr", "show", "dev", iface])
            .map_err(WifiError::DhcpFailed)?;
        let ipv4 = out
            .lines()
            .find_map(|ln| {
                let t = ln.trim();
                t.strip_prefix("inet ")
                    .and_then(|rest| rest.split('/').next())
                    .map(str::to_string)
            })
            .ok_or_else(|| WifiError::DhcpFailed(format!("no IPv4 address on {iface}")))?;
        let gateway = Self::parse_default_gateway(iface);
        Ok(StaLease {
            iface: iface.to_string(),
            ipv4_addr: ipv4,
            gateway,
        })
    }

    fn stop_sta_services(&mut self, iface: &str) -> Result<(), WifiError> {
        let mut first_err = None;
        if let Err(e) = stop_pidfile(
            &self.udhcpc_pid_path(iface),
            Some("udhcpc"),
            Duration::from_millis(500),
        ) {
            first_err.get_or_insert(e);
        }
        if let Err(e) = stop_pidfile(
            &self.wpa_pid_path(iface),
            Some("wpa_supplicant"),
            Duration::from_millis(1_000),
        ) {
            first_err.get_or_insert(e);
        }
        let _ = fs::remove_file(self.udhcpc_script_path());
        let _ = Self::run_cmd("ip", &["addr", "flush", "dev", iface]);
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    fn remove_wpa_config(&mut self, path: &Path) -> Result<(), WifiError> {
        remove_wpa_config_secure(path)
    }

    fn clear_sta_firewall(&mut self, iface: &str) -> Result<(), WifiError> {
        self.firewall_policy.ssh_inbound_port = None;
        Self::iptables_delete_all(&["-D", "INPUT", "-i", iface, "-j", CHAIN_STA_IN]);
        let _ = Self::run_cmd("iptables", &["-F", CHAIN_STA_IN]);
        let _ = Self::run_cmd("iptables", &["-X", CHAIN_STA_IN]);

        Self::iptables_delete_all(&["-D", "OUTPUT", "-o", iface, "-j", CHAIN_STA_OUT]);
        let _ = Self::run_cmd("iptables", &["-F", CHAIN_STA_OUT]);
        let _ = Self::run_cmd("iptables", &["-X", CHAIN_STA_OUT]);

        Self::iptables_delete_all(&["-D", "FORWARD", "-i", iface, "-j", CHAIN_STA_FWD]);
        Self::iptables_delete_all(&["-D", "FORWARD", "-o", iface, "-j", CHAIN_STA_FWD]);
        let _ = Self::run_cmd("iptables", &["-F", CHAIN_STA_FWD]);
        let _ = Self::run_cmd("iptables", &["-X", CHAIN_STA_FWD]);
        Ok(())
    }

    fn link_down(&mut self, iface: &str) -> Result<(), WifiError> {
        let _ = Self::run_cmd("ip", &["link", "set", iface, "down"]);
        Ok(())
    }

    fn restore_ap_mode(&mut self, iface: &str) -> Result<(), WifiError> {
        let disable_v6 = format!("/proc/sys/net/ipv6/conf/{iface}/disable_ipv6");
        if let Some(helper_path) = self.resolve_mzd_wifi_ap_helper() {
            let helper = helper_path.to_string_lossy().into_owned();
            let helper_res = Self::run_cmd(&helper, &["resume", "--iface", iface])
                .map(|_| ())
                .map_err(WifiError::RestoreApFailed);
            let ipv6_res = enforce_iface_ipv4_only_at(Path::new(&disable_v6))
                .map_err(|e| WifiError::RestoreApFailed(format!("{disable_v6}: {e}")));
            return helper_res.and(ipv6_res);
        }

        let iw_res = Self::run_cmd("iw", &["dev", iface, "set", "type", "__ap"])
            .map(|_| ())
            .map_err(WifiError::RestoreApFailed);
        let ipv6_res = enforce_iface_ipv4_only_at(Path::new(&disable_v6))
            .map_err(|e| WifiError::RestoreApFailed(format!("{disable_v6}: {e}")));
        iw_res.and(ipv6_res)
    }
}
