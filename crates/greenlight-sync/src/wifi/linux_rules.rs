// SPDX-License-Identifier: GPL-3.0-or-later
//! Platform-neutral Linux `iptables` rule builders, `mzd-wifi-ap` CLI argument helpers,
//! and EROFS-compatible `udhcpc` hook script generator (writing DNS to `/run/mzd-init/resolv.conf`).

use super::WifiError;
use crate::config::{CARPLAY_AP_IP, is_rfc1918_ipv4};
use std::net::Ipv4Addr;

/// Layer-1 helper binary coordinating CarPlay SoftAP pause/resume cleanly (typically a symlink
/// to [`DEFAULT_MZD_WIFI_AP_SCRIPT`] in Mazda Gen-1 base images).
pub const DEFAULT_MZD_WIFI_AP_BIN: &str = "/usr/sbin/mzd-wifi-ap";

/// Canonical root-owned non-symlink script target for [`DEFAULT_MZD_WIFI_AP_BIN`].
pub const DEFAULT_MZD_WIFI_AP_SCRIPT: &str = "/etc/mzd/init/mzd-wifi-ap.sh";

/// EROFS-compatible writable DNS resolver target on tmpfs (`/etc/resolv.conf` points here).
pub const DEFAULT_EROFS_RESOLV_CONF_PATH: &str = "/run/mzd-init/resolv.conf";

pub const CHAIN_STA_IN: &str = "GREENLIGHT_STA_IN";
pub const CHAIN_STA_OUT: &str = "GREENLIGHT_STA_OUT";
pub const CHAIN_STA_FWD: &str = "GREENLIGHT_STA_FWD";

/// Build `GREENLIGHT_STA_IN` append rules (applied AFTER `ESTABLISHED,RELATED`).
///
/// Permits DHCPv4 replies (UDP 67 -> 68), optionally TCP `<port>` ONLY when `ssh_inbound_port`
/// is `Some(port)` (`port >= 1`), and terminates with unconditional `DROP`.
pub fn build_sta_in_rules(ssh_inbound_port: Option<u16>) -> Result<Vec<Vec<String>>, WifiError> {
    let mut rules = vec![
        vec![
            "-A",
            CHAIN_STA_IN,
            "-p",
            "udp",
            "--sport",
            "67",
            "--dport",
            "68",
            "-j",
            "ACCEPT",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
    ];

    if let Some(port) = ssh_inbound_port {
        if port == 0 {
            return Err(WifiError::FirewallFailed(
                "refusing SSH inbound firewall rule on port 0".to_string(),
            ));
        }
        rules.push(vec![
            "-A".to_string(),
            CHAIN_STA_IN.to_string(),
            "-p".to_string(),
            "tcp".to_string(),
            "--dport".to_string(),
            port.to_string(),
            "-j".to_string(),
            "ACCEPT".to_string(),
        ]);
    }

    rules.push(
        vec!["-A", CHAIN_STA_IN, "-j", "DROP"]
            .into_iter()
            .map(str::to_string)
            .collect(),
    );
    Ok(rules)
}

/// Build `GREENLIGHT_STA_OUT` append rules (applied AFTER `ESTABLISHED,RELATED`).
///
/// Permits DHCPv4 (UDP 68 -> 67), DNS (UDP/TCP 53), NTP/SNTP (UDP 123), HTTPS (TCP 443), and
/// optionally strictly ONE validated RFC1918 LAN upload target `(ip, port)`, terminating with
/// unconditional `DROP`.
pub fn build_sta_out_rules(
    lan_upload_target: Option<(Ipv4Addr, u16)>,
) -> Result<Vec<Vec<String>>, WifiError> {
    let mut rules: Vec<Vec<String>> = vec![
        vec![
            "-A",
            CHAIN_STA_OUT,
            "-p",
            "udp",
            "--sport",
            "68",
            "--dport",
            "67",
            "-j",
            "ACCEPT",
        ],
        vec![
            "-A",
            CHAIN_STA_OUT,
            "-p",
            "udp",
            "--dport",
            "53",
            "-j",
            "ACCEPT",
        ],
        vec![
            "-A",
            CHAIN_STA_OUT,
            "-p",
            "tcp",
            "--dport",
            "53",
            "-j",
            "ACCEPT",
        ],
        vec![
            "-A",
            CHAIN_STA_OUT,
            "-p",
            "udp",
            "--dport",
            "123",
            "-j",
            "ACCEPT",
        ],
        vec![
            "-A",
            CHAIN_STA_OUT,
            "-p",
            "tcp",
            "--dport",
            "443",
            "-j",
            "ACCEPT",
        ],
    ]
    .into_iter()
    .map(|r| r.into_iter().map(str::to_string).collect())
    .collect();

    if let Some((ip, port)) = lan_upload_target {
        if !is_rfc1918_ipv4(ip) || ip == CARPLAY_AP_IP || port == 0 {
            return Err(WifiError::FirewallFailed(format!(
                "refusing non-RFC1918 or invalid LAN firewall target {ip}:{port}"
            )));
        }
        rules.push(vec![
            "-A".to_string(),
            CHAIN_STA_OUT.to_string(),
            "-d".to_string(),
            ip.to_string(),
            "-p".to_string(),
            "tcp".to_string(),
            "--dport".to_string(),
            port.to_string(),
            "-j".to_string(),
            "ACCEPT".to_string(),
        ]);
    }

    rules.push(
        vec!["-A", CHAIN_STA_OUT, "-j", "DROP"]
            .into_iter()
            .map(str::to_string)
            .collect(),
    );
    Ok(rules)
}

/// Render an EROFS-compatible BusyBox `udhcpc` hook script writing DNS entries atomically
/// to `resolv_conf_path` (default `/run/mzd-init/resolv.conf`) instead of read-only `/etc`.
pub fn render_erofs_udhcpc_script(resolv_conf_path: &str) -> Result<String, WifiError> {
    render_udhcpc_script_impl(resolv_conf_path, None, false)
}

/// Render an EROFS-compatible BusyBox `udhcpc` hook script for secondary USB Ethernet (`eth0`):
/// installs any gateway at metric `200` (so Home Wi-Fi STA's metric-0 default route never collides
/// with `EEXIST`) and preserves any existing non-empty `resolv.conf` owned by Home Wi-Fi STA.
pub fn render_erofs_eth0_udhcpc_script(resolv_conf_path: &str) -> Result<String, WifiError> {
    render_udhcpc_script_impl(resolv_conf_path, Some(200), true)
}

fn render_udhcpc_script_impl(
    resolv_conf_path: &str,
    default_route_metric: Option<u32>,
    preserve_existing_resolv: bool,
) -> Result<String, WifiError> {
    if resolv_conf_path.is_empty()
        || !resolv_conf_path.starts_with('/')
        || resolv_conf_path.bytes().any(|b| {
            !(0x21..=0x7e).contains(&b)
                || matches!(b, b'\'' | b'"' | b'`' | b'$' | b'\\' | b';' | b'|' | b'&')
        })
    {
        return Err(WifiError::DhcpFailed(format!(
            "invalid resolv.conf target path {resolv_conf_path:?}"
        )));
    }
    let route_cmd = match default_route_metric {
        Some(m) => format!("ip -4 route replace default via \"$r\" dev \"$interface\" metric {m}"),
        None => "ip -4 route add default via \"$r\" dev \"$interface\"".to_string(),
    };
    let dns_guard = if preserve_existing_resolv {
        "if [ -n \"${dns:-}\" ] && [ ! -s \"$RESOLV_DST\" ]; then"
    } else {
        "if [ -n \"${dns:-}\" ]; then"
    };
    Ok(format!(
        "\
#!/bin/sh
# Hardened POSIX BusyBox udhcpc hook for Greenlight OS STA (EROFS-safe DNS).
set -u
[ -n \"${{1:-}}\" ] && [ -n \"${{interface:-}}\" ] || exit 0
case \"$interface\" in
  *[!A-Za-z0-9_.-]*) exit 1 ;;
esac

RESOLV_DST='{resolv_conf_path}'
RESOLV_DIR=$(dirname \"$RESOLV_DST\")

case \"$1\" in
  deconfig)
    del_i=0
    while [ \"$del_i\" -lt 8 ] && ip -4 route del default dev \"$interface\" 2>/dev/null; do
      del_i=$((del_i + 1))
    done
    ip -4 addr flush dev \"$interface\" 2>/dev/null || true
    ip link set dev \"$interface\" up 2>/dev/null || true
    ;;
  bound|renew)
    [ -n \"${{ip:-}}\" ] || exit 1
    case \"$ip\" in
      *[!0-9.]*) exit 1 ;;
    esac
    ip -4 addr flush dev \"$interface\" 2>/dev/null || true
    cidr=\"${{mask:-}}\"
    case \"$cidr\" in
      *[!0-9]*) cidr=\"\" ;;
    esac
    bcast_val=\"${{broadcast:-}}\"
    case \"$bcast_val\" in
      *[!0-9.]*) bcast_val=\"\" ;;
    esac
    if [ -n \"$cidr\" ]; then
      if [ -n \"$bcast_val\" ]; then
        ip -4 addr add \"${{ip}}/${{cidr}}\" broadcast \"$bcast_val\" dev \"$interface\"
      else
        ip -4 addr add \"${{ip}}/${{cidr}}\" dev \"$interface\"
      fi
    elif [ -n \"${{subnet:-}}\" ]; then
      case \"$subnet\" in
        *[!0-9.]*) exit 1 ;;
      esac
      ifconfig \"$interface\" \"$ip\" netmask \"$subnet\" up
    else
      ip -4 addr add \"${{ip}}/24\" dev \"$interface\"
    fi
    if [ -n \"${{router:-}}\" ]; then
      del_i=0
      while [ \"$del_i\" -lt 8 ] && ip -4 route del default dev \"$interface\" 2>/dev/null; do
        del_i=$((del_i + 1))
      done
      for r in $router; do
        case \"$r\" in
          *[!0-9.]*) continue ;;
        esac
        if {route_cmd} 2>/dev/null; then
          break
        fi
      done
    fi
    {dns_guard}
      mkdir -p \"$RESOLV_DIR\" 2>/dev/null || true
      tmp_rc=\"${{RESOLV_DST}}.udhcpc.$$\"
      : > \"$tmp_rc\"
      cnt=0
      for ns in $dns; do
        case \"$ns\" in
          *[!0-9.]*) continue ;;
        esac
        printf 'nameserver %s\\n' \"$ns\" >> \"$tmp_rc\"
        cnt=$((cnt + 1))
        [ \"$cnt\" -ge 3 ] && break
      done
      if [ \"$cnt\" -gt 0 ]; then
        chmod 644 \"$tmp_rc\" 2>/dev/null || true
        mv -f \"$tmp_rc\" \"$RESOLV_DST\"
      else
        rm -f \"$tmp_rc\"
      fi
    fi
    ;;
esac
exit 0
"
    ))
}
