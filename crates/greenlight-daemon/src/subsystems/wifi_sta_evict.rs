// SPDX-License-Identifier: GPL-3.0-or-later
//! Event-driven Layer-2 `wlan0` SoftAP STA eviction controller (`HalCommand::EvictWifiSta`,
//! `0x0158`).
//!
//! Tracks the validated SoftAP client IPv4 (`192.168.100.100..=200`) reported by `cprxd` in
//! `ContinuityEvent::SessionState.peer_ip` alongside a bounded per-boot `BT_MAC -> last_peer_ip`
//! map. Arms post-teardown eviction strictly on intentional user actions (Disconnect, StartPairing
//! preempt, 2-phone Connect preempt, ForgetDevice, ClearPairings) and flushes immediately on
//! `SessionState(false)` so RTSP `TEARDOWN` reaches the iPhone cleanly before `hostapd`
//! deauthenticates the STA. Never evicts on involuntary RF drops or shutdown quiesce.

use super::reconnect::is_valid_bt_mac;
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr};

const AP_POOL_PREFIX: [u8; 3] = [192, 168, 100];
const AP_POOL_OCTET_MIN: u8 = 100;
const AP_POOL_OCTET_MAX: u8 = 200;
const MAX_KNOWN_PEER_IPS: usize = 16;

/// Sentinel IPv4 instructing Layer-1 `mzdd` (`CmdEvictWifiSta 0x0158`) to evict every associated
/// non-service STA on `wlan0` while protecting `:80` Companion HTTP and `:22` Standing SSH peers.
pub const EVICT_ALL_NON_SERVICE_IPV4: [u8; 4] = [0, 0, 0, 0];

/// Parse `ContinuityEvent::SessionState.peer_ip` into a validated Mazda `wlan0` SoftAP DHCP
/// client IPv4 (`192.168.100.100..=200`), matching Layer-1 `mzdd`'s `CmdEvictWifiSta` bounds.
pub fn parse_ap_client_ipv4(raw: &str) -> Option<Ipv4Addr> {
    let trimmed = raw.trim();
    let ip = trimmed.parse::<Ipv4Addr>().ok().or_else(|| {
        trimmed
            .parse::<Ipv6Addr>()
            .ok()
            .and_then(|v6| v6.to_ipv4_mapped())
    })?;
    let octets = ip.octets();
    (octets[0] == AP_POOL_PREFIX[0]
        && octets[1] == AP_POOL_PREFIX[1]
        && octets[2] == AP_POOL_PREFIX[2]
        && (AP_POOL_OCTET_MIN..=AP_POOL_OCTET_MAX).contains(&octets[3]))
    .then_some(ip)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingWifiEvict {
    TargetIp {
        ip: Ipv4Addr,
        bt_mac: Option<String>,
        suppress_cache_record: bool,
    },
    ClearAllNonService,
}

impl PendingWifiEvict {
    const fn to_ipv4_bytes(&self) -> [u8; 4] {
        match self {
            Self::TargetIp { ip, .. } => ip.octets(),
            Self::ClearAllNonService => EVICT_ALL_NON_SERVICE_IPV4,
        }
    }
}

/// Event-driven owner of active wireless CarPlay peer IP, per-boot `BT_MAC -> peer_ip` cache,
/// and pending post-teardown `CmdEvictWifiSta` intent.
#[derive(Debug, Default)]
pub(super) struct WifiStaEvictionController {
    active_peer_ip: Option<Ipv4Addr>,
    bt_mac_to_ip: BTreeMap<String, Ipv4Addr>,
    pending_evict: Option<PendingWifiEvict>,
}

impl WifiStaEvictionController {
    #[inline]
    pub(super) const fn active_peer_ip(&self) -> Option<Ipv4Addr> {
        self.active_peer_ip
    }

    pub(super) fn known_ip_for_mac(&self, bt_mac: &str) -> Option<Ipv4Addr> {
        let key = normalize_mac_key(bt_mac)?;
        self.bt_mac_to_ip.get(&key).copied()
    }

    /// Clear only the local active session peer IP during optimistic local teardown while
    /// preserving any armed `pending_evict` waiting for `cprxd`'s `SessionState(false)` edge.
    pub(super) fn clear_active_peer_local(&mut self) {
        self.active_peer_ip = None;
    }

    /// Clear any stale pending eviction when a brand-new phone completes Bluetooth bonding so
    /// the newly paired phone is never evicted.
    pub(super) fn on_new_phone_paired(&mut self) {
        if self.pending_evict.take().is_some() {
            gl_log!("WIFI_STA_EVICT_CANCELLED: reason=new_phone_paired");
        }
    }

    /// Clear any armed pending eviction during ACC-OFF `ShutdownRequested` quiesce so shutdown
    /// never emits `EvictWifiSta` or leaks a stale eviction target across a cancelled quiesce.
    pub(super) fn cancel_on_shutdown(&mut self) {
        if self.pending_evict.take().is_some() {
            gl_log!("WIFI_STA_EVICT_CANCELLED: reason=shutdown_quiesce");
        }
    }

    /// Record a strictly newer, accepted live `SessionState(true)` session (`session_id > latest`).
    ///
    /// Dying in-flight refreshes (`session_id <= latest_seen` / `tearing_down`) are rejected
    /// earlier by `ActiveSessionIdentity::is_stale_connected()`, so reaching here always means a
    /// new live session is taking ownership:
    /// - `TargetIp`: if the new live session owns the same IP or same MAC (`same_peer`), cancel
    ///   `pending_evict` loudly (`WIFI_STA_EVICT_CANCELLED`) so the live session records its
    ///   `bt_mac -> ip` cleanly and is never evicted on a later involuntary RF drop; if it is a
    ///   different peer, flush `evict_ip` immediately.
    /// - `ClearAllNonService`: cancel `pending_evict` loudly (`WIFI_STA_EVICT_CANCELLED`) so the
    ///   newly accepted live session is neither stripped of cache entries nor evicted on an
    ///   involuntary RF drop.
    pub(super) fn on_session_connected(
        &mut self,
        wireless_peer_ip: Option<Ipv4Addr>,
        wireless_bt_mac: Option<&str>,
    ) -> Option<[u8; 4]> {
        self.active_peer_ip = wireless_peer_ip;
        let normalized_mac = wireless_bt_mac.and_then(normalize_mac_key);
        let flushed = match self.pending_evict.take() {
            None => None,
            Some(PendingWifiEvict::TargetIp {
                ip: evict_ip,
                bt_mac: pending_mac,
                ..
            }) => {
                let same_peer = wireless_peer_ip == Some(evict_ip)
                    || (pending_mac.is_some() && pending_mac == normalized_mac);
                if same_peer {
                    gl_log!(
                        "WIFI_STA_EVICT_CANCELLED: reason=new_live_session_same_peer ip={evict_ip}"
                    );
                    None
                } else {
                    gl_log!("WIFI_STA_EVICT_FLUSH: trigger=replaced_by_new_session ip={evict_ip}");
                    Some(evict_ip.octets())
                }
            }
            Some(PendingWifiEvict::ClearAllNonService) => {
                gl_log!("WIFI_STA_EVICT_CANCELLED: reason=new_live_session_accepted ipv4=0.0.0.0");
                None
            }
        };
        if let (Some(ip), Some(mac)) = (wireless_peer_ip, wireless_bt_mac) {
            self.record_mac_ip(mac, ip);
        }
        flushed
    }

    /// Record an in-session `SessionState(true)` identity refresh (`bt_mac: None -> Some(mac)` or
    /// repeated `peer_ip`). Never flushes or cancels a pending eviction armed on a dying session,
    /// and never resurrects forgotten or cleared `BT_MAC -> peer_ip` entries.
    pub(super) fn on_session_identity_refreshed(
        &mut self,
        wireless_peer_ip: Option<Ipv4Addr>,
        wireless_bt_mac: Option<&str>,
    ) {
        if let Some(ip) = wireless_peer_ip {
            self.active_peer_ip = Some(ip);
        }
        if let (Some(ip), Some(mac)) = (self.active_peer_ip, wireless_bt_mac)
            && !self.should_suppress_cache_record(ip)
        {
            self.record_mac_ip(mac, ip);
        }
    }

    /// Arm eviction for a wireless peer rejected because Bluetooth pairing mode is open.
    /// Never downgrades an already-armed `ClearAllNonService` (`0.0.0.0`) eviction.
    pub(super) fn on_rejected_during_pairing(
        &mut self,
        wireless_peer_ip: Option<Ipv4Addr>,
        wireless_bt_mac: Option<&str>,
    ) {
        self.active_peer_ip = None;
        if matches!(
            self.pending_evict,
            Some(PendingWifiEvict::ClearAllNonService)
        ) {
            gl_log!("WIFI_STA_EVICT_PRESERVED: reason=pairing_window_reject_keep_clear_all");
            return;
        }
        if let Some(ip) = wireless_peer_ip {
            self.pending_evict = Some(PendingWifiEvict::TargetIp {
                ip,
                bt_mac: wireless_bt_mac.and_then(normalize_mac_key),
                suppress_cache_record: false,
            });
            gl_log!("WIFI_STA_EVICT_ARMED: reason=pairing_window_reject ip={ip}");
        }
    }

    /// Consume `SessionState(false)`. Flushes any armed intentional eviction immediately now that
    /// `cprxd` has finished RTSP `TEARDOWN`; returns `None` on involuntary RF drops.
    pub(super) fn on_session_disconnected(&mut self) -> Option<[u8; 4]> {
        self.active_peer_ip = None;
        let pending = self.pending_evict.take()?;
        let ipv4 = pending.to_ipv4_bytes();
        gl_log!(
            "WIFI_STA_EVICT_FLUSH: trigger=session_disconnected ipv4={}.{}.{}.{}",
            ipv4[0],
            ipv4[1],
            ipv4[2],
            ipv4[3]
        );
        Some(ipv4)
    }

    /// Consume `/run/cprxd/control.sock` EOF/drop: clears active peer IP and flushes any pending
    /// intentional eviction that will no longer receive a `SessionState(false)` confirmation.
    pub(super) fn on_continuity_disconnected(&mut self) -> Option<[u8; 4]> {
        self.active_peer_ip = None;
        let pending = self.pending_evict.take()?;
        let ipv4 = pending.to_ipv4_bytes();
        gl_log!(
            "WIFI_STA_EVICT_FLUSH: trigger=continuity_eof ipv4={}.{}.{}.{}",
            ipv4[0],
            ipv4[1],
            ipv4[2],
            ipv4[3]
        );
        Some(ipv4)
    }

    /// Cancel any pending eviction that would target `target_bt_mac` (or a stale clear-all) right
    /// before starting an explicit user connect to `target_bt_mac`.
    pub(super) fn cancel_pending_for_target(&mut self, target_bt_mac: Option<&str>) {
        let Some(pending) = &self.pending_evict else {
            return;
        };
        let target_key = target_bt_mac.and_then(normalize_mac_key);
        let should_cancel = match pending {
            PendingWifiEvict::ClearAllNonService => true,
            PendingWifiEvict::TargetIp { ip, bt_mac, .. } => {
                let ip_match = target_bt_mac
                    .and_then(|m| self.known_ip_for_mac(m))
                    .is_some_and(|target_ip| target_ip == *ip);
                let mac_match = target_key.is_some() && *bt_mac == target_key;
                ip_match || mac_match
            }
        };
        if should_cancel {
            self.pending_evict = None;
            gl_log!("WIFI_STA_EVICT_CANCELLED: reason=explicit_connect_target");
        }
    }

    /// Arm (or immediately emit when no live Continuity session exists) targeted eviction of a
    /// peer displaced by a 2-phone `ConnectDevice` switch, strictly excluding `target_bt_mac`.
    pub(super) fn request_evict_preempted_peer(
        &mut self,
        active_session_mac: Option<&str>,
        preempt_bt_mac: Option<&str>,
        target_bt_mac: Option<&str>,
        await_session_end: bool,
    ) -> Option<[u8; 4]> {
        let excluded_ip = target_bt_mac.and_then(|m| self.known_ip_for_mac(m));
        let active_is_target = match (active_session_mac, target_bt_mac) {
            (Some(a), Some(t)) => a.eq_ignore_ascii_case(t),
            _ => false,
        };
        let (candidate, evict_mac) = if !active_is_target {
            let mac = active_session_mac.or(preempt_bt_mac);
            let ip = self
                .active_peer_ip
                .or_else(|| preempt_bt_mac.and_then(|m| self.known_ip_for_mac(m)));
            (ip, mac)
        } else {
            let ip = preempt_bt_mac.and_then(|m| self.known_ip_for_mac(m));
            (ip, preempt_bt_mac)
        };
        let ip = candidate.filter(|ip| excluded_ip != Some(*ip))?;
        let evict_mac = evict_mac.filter(|m| {
            target_bt_mac
                .map(|t| !m.eq_ignore_ascii_case(t))
                .unwrap_or(true)
        });
        self.arm_or_emit_target(ip, evict_mac, false, await_session_end, "switch_preempt")
    }

    /// Arm (or immediately emit when idle) targeted eviction for an explicit user `Disconnect`
    /// or `StartPairing` preempt.
    pub(super) fn request_evict_on_disconnect(
        &mut self,
        active_session_mac: Option<&str>,
        disconnect_bt_mac: Option<&str>,
        await_session_end: bool,
    ) -> Option<[u8; 4]> {
        let matches_active = match (active_session_mac, disconnect_bt_mac) {
            (Some(a), Some(d)) => a.eq_ignore_ascii_case(d),
            _ => true,
        };
        let (ip, evict_mac, wait_for_end) = if matches_active {
            let ip = self
                .active_peer_ip
                .or_else(|| disconnect_bt_mac.and_then(|m| self.known_ip_for_mac(m)))?;
            let mac = active_session_mac.or(disconnect_bt_mac);
            (ip, mac, await_session_end)
        } else {
            let ip = disconnect_bt_mac
                .and_then(|m| self.known_ip_for_mac(m))
                .filter(|ip| self.active_peer_ip != Some(*ip))?;
            (ip, disconnect_bt_mac, false)
        };
        self.arm_or_emit_target(ip, evict_mac, false, wait_for_end, "user_disconnect")
    }

    /// Prune a forgotten peer's cached MAC->IP entry and arm (when forgetting the active session)
    /// or immediately emit (when forgetting an idle/unrelated peer) targeted STA eviction.
    pub(super) fn request_evict_on_forget(
        &mut self,
        active_session_mac: Option<&str>,
        forgotten_bt_mac: Option<&str>,
        is_active_session: bool,
        await_session_end: bool,
    ) -> Option<[u8; 4]> {
        let cached_ip = forgotten_bt_mac.and_then(|m| self.remove_mac(m));
        if is_active_session {
            let active_cached = active_session_mac.and_then(|m| self.remove_mac(m));
            let ip = self.active_peer_ip.or(cached_ip).or(active_cached)?;
            self.prune_ip(ip);
            let evict_mac = active_session_mac.or(forgotten_bt_mac);
            self.arm_or_emit_target(ip, evict_mac, true, await_session_end, "forget_active")
        } else {
            let ip = cached_ip.filter(|ip| self.active_peer_ip != Some(*ip))?;
            self.arm_or_emit_target(ip, forgotten_bt_mac, true, false, "forget_idle")
        }
    }

    /// Clear all cached MAC->IP entries on `ClearPairings` and arm (if a live session is tearing
    /// down) or immediately emit `0.0.0.0` clear-all non-service STA eviction.
    pub(super) fn request_evict_clear_all(&mut self, await_session_end: bool) -> Option<[u8; 4]> {
        self.bt_mac_to_ip.clear();
        if await_session_end {
            self.pending_evict = Some(PendingWifiEvict::ClearAllNonService);
            gl_log!("WIFI_STA_EVICT_ARMED: reason=clear_pairings ipv4=0.0.0.0");
            None
        } else {
            self.pending_evict = None;
            gl_log!("WIFI_STA_EVICT_IMMEDIATE: reason=clear_pairings ipv4=0.0.0.0");
            Some(EVICT_ALL_NON_SERVICE_IPV4)
        }
    }

    fn arm_or_emit_target(
        &mut self,
        ip: Ipv4Addr,
        bt_mac: Option<&str>,
        suppress_cache_record: bool,
        await_session_end: bool,
        reason: &'static str,
    ) -> Option<[u8; 4]> {
        if await_session_end {
            if matches!(
                self.pending_evict,
                Some(PendingWifiEvict::ClearAllNonService)
            ) {
                gl_log!("WIFI_STA_EVICT_PRESERVED: reason={reason}_keep_clear_all ip={ip}");
                return None;
            }
            self.pending_evict = Some(PendingWifiEvict::TargetIp {
                ip,
                bt_mac: bt_mac.and_then(normalize_mac_key),
                suppress_cache_record,
            });
            gl_log!("WIFI_STA_EVICT_ARMED: reason={reason} ip={ip}");
            None
        } else {
            if matches!(
                self.pending_evict,
                Some(PendingWifiEvict::TargetIp { ip: p, .. }) if p == ip
            ) {
                self.pending_evict = None;
            }
            gl_log!("WIFI_STA_EVICT_IMMEDIATE: reason={reason} ip={ip}");
            Some(ip.octets())
        }
    }

    fn should_suppress_cache_record(&self, ip: Ipv4Addr) -> bool {
        match &self.pending_evict {
            Some(PendingWifiEvict::ClearAllNonService) => true,
            Some(PendingWifiEvict::TargetIp {
                ip: evict_ip,
                suppress_cache_record: true,
                ..
            }) => *evict_ip == ip,
            _ => false,
        }
    }

    fn record_mac_ip(&mut self, bt_mac: &str, ip: Ipv4Addr) {
        let Some(key) = normalize_mac_key(bt_mac) else {
            return;
        };
        // Enforce 1:1 IP ownership so a recycled SoftAP DHCP lease never causes a stale MAC entry
        // to evict the new occupant of that IP.
        self.bt_mac_to_ip
            .retain(|existing_mac, existing_ip| existing_mac == &key || *existing_ip != ip);
        if !self.bt_mac_to_ip.contains_key(&key)
            && self.bt_mac_to_ip.len() >= MAX_KNOWN_PEER_IPS
            && let Some(oldest) = self.bt_mac_to_ip.keys().next().cloned()
        {
            self.bt_mac_to_ip.remove(&oldest);
        }
        self.bt_mac_to_ip.insert(key, ip);
    }

    fn remove_mac(&mut self, bt_mac: &str) -> Option<Ipv4Addr> {
        let key = normalize_mac_key(bt_mac)?;
        self.bt_mac_to_ip.remove(&key)
    }

    fn prune_ip(&mut self, ip: Ipv4Addr) {
        self.bt_mac_to_ip.retain(|_, existing| *existing != ip);
    }
}

fn normalize_mac_key(mac: &str) -> Option<String> {
    let trimmed = mac.trim();
    is_valid_bt_mac(trimmed).then(|| trimmed.to_ascii_uppercase())
}
