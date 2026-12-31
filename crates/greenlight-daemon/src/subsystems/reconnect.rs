// SPDX-License-Identifier: GPL-3.0-or-later
//! Typed CarPlay reconnection policy (`CarPlayReconnectPolicy`) and WL1285Q Bluetooth
//! pairing/post-bond coexistence state machine (`PairingCoexState`).
//!
//! Replaces overlapping `user_disconnected_carplay`, `shutdown_disconnected_carplay`,
//! `bt_pairing_active`, `deferred_wifi_priority_during_pairing`, and `pairing_handoff`
//! fields in `GuestSubsystems` with exhaustive, compile-time-checked Rust enums.

use mzd_protocol::BluetoothDevice;

use super::{
    PAIRING_HANDOFF_COEX_GUARD_MS, PAIRING_HANDOFF_EARLY_DROP_MIN_MS, PAIRING_HANDOFF_TIMEOUT_MS,
};

/// Post-wake settle delay (`ms`) before cancelled-quiesce recovery emits `ConnectSession`,
/// giving `mzdd`'s async `mzd-ap-recover` (~750 ms `hostapd` bring-up) time to finish before
/// `cprxd` pages the phone over Bluetooth.
pub const CANCELLED_QUIESCE_AP_SETTLE_MS: u64 = 1_000;
/// Minimum interval (`ms`) between consecutive `HalCommand::EvictWifiSta` emissions so rapid
/// disconnect/retry bursts never thrash `hostapd` deauthentications.
pub const WIFI_STA_EVICT_COOLDOWN_MS: u64 = 10_000;
/// Minimum stall duration (`ms`) after an unconnected Connect attempt or clean disconnect before
/// a manual Connect retry evicts stale non-service STAs (`0.0.0.0`).
pub const WIFI_STA_CONNECT_STALL_MS: u64 = 5_000;
/// Clear-all non-service STA sentinel for `HalCommand::EvictWifiSta` (`mzdd` protects `:80`/`:22`).
pub const WIFI_STA_EVICT_ALL_NON_SERVICE: [u8; 4] = [0, 0, 0, 0];

/// Parse a dotted-quad IPv4 (or IPv4-mapped IPv6) peer address strictly inside `mzdd`'s local
/// SoftAP DHCP client range (`192.168.100.100..=200`).
pub fn parse_ap_client_ipv4(raw: Option<&str>) -> Option<[u8; 4]> {
    let ip: std::net::IpAddr = raw?.trim().parse().ok()?;
    let v4 = match ip {
        std::net::IpAddr::V4(v4) => v4,
        std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped()?,
    };
    let octets = v4.octets();
    (octets[0] == 192 && octets[1] == 168 && octets[2] == 100 && (100..=200).contains(&octets[3]))
        .then_some(octets)
}

/// Validate canonical 17-character Bluetooth MAC (`XX:XX:XX:XX:XX:XX`).
///
/// Rejects malformed receiver metadata so `ConnectSession { bt_mac: Some(..) }` never forwards
/// an invalid address string to `cprxd`.
#[inline]
pub fn is_valid_bt_mac(mac: &str) -> bool {
    mac.len() == 17
        && mac.bytes().enumerate().all(|(i, b)| {
            if i % 3 == 2 {
                b == b':'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

/// Power and speaker-output readiness for cancelled-quiesce CarPlay reconnection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryPowerReadiness {
    /// Display power or ACC speaker audio output is not yet awake; resets the AP settle timer.
    Sleeping,
    /// Display power and ACC speaker audio output are both awake; advances the AP settle timer.
    Awake,
}

/// Transient operational blockers that defer (without disarming) cancelled-quiesce recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryDeferReason {
    None,
    ReverseEngaged,
    ActiveCall,
    PairingActive,
}

/// Inputs for one 60 Hz tick of [`CarPlayReconnectPolicy::poll_cancelled_quiesce_recovery`].
#[derive(Debug, Clone, Copy)]
pub struct CancelledQuiescePoll<'a> {
    pub now_ms: u64,
    pub power: RecoveryPowerReadiness,
    pub defer: RecoveryDeferReason,
    pub carplay_connected: bool,
    /// Live, non-cached BlueZ paired-device snapshot (`None` while hydrating from disk cache or
    /// before the first authoritative `HalEvent::Bluetooth` arrives).
    pub live_bt_devices: Option<&'a [BluetoothDevice]>,
}

/// Action returned by [`CarPlayReconnectPolicy::poll_cancelled_quiesce_recovery`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelledQuiesceAction {
    /// Keep waiting (not armed, sleeping, settling, deferred, or waiting for live BT snapshot).
    Wait,
    /// Emit `ContinuityCommand::ConnectSession { bt_mac }` and transition policy to `Auto`.
    Connect { bt_mac: Option<String> },
    /// Target phone is no longer in the live paired-device list; disarmed to `Auto` without paging.
    SuppressedForgotten { target_bt_mac: String },
}

/// Exclusive policy governing automatic vs user-suppressed vs cancelled-quiesce CarPlay reconnection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CarPlayReconnectPolicy {
    /// Normal automatic CarPlay reconnection managed by `cprxd`.
    #[default]
    Auto,
    /// Driver explicitly disconnected, forgot, cleared pairings, or cancelled connecting;
    /// a subsequent cancelled shutdown quiesce must NEVER override explicit user intent.
    UserDisconnected,
    /// `HalEvent::ShutdownRequested` transmitted `DisconnectSession` during quiesce without prior
    /// explicit user disconnect; after ACC wakes and `CANCELLED_QUIESCE_AP_SETTLE_MS` elapses
    /// (outside Reverse, active call, or pairing), emits `ConnectSession` once.
    PendingCancelledQuiesceRecovery {
        /// Verified wireless Bluetooth MAC captured from `SessionState` before shutdown, if any.
        /// When `Some`, verified against live paired devices before paging; when `None`, falls
        /// back to untargeted `ConnectSession { bt_mac: None }` so `cprxd` is never stranded in
        /// `UserDisconnected`.
        target_bt_mac: Option<String>,
        /// Monotonic timestamp (`ms`) when display power and audio output became awake after
        /// shutdown quiesce, enforcing the `1_000 ms` `hostapd` AP settle delay.
        awake_since_ms: Option<u64>,
    },
    /// Bluetooth pairing window is open (`SetPairingMode { active: true }`); suppresses automatic
    /// reconnects and remembers whether `UserDisconnected` was set before opening pairing.
    PairingWindow { restore_user_disconnected: bool },
}

impl CarPlayReconnectPolicy {
    /// Enter Bluetooth pairing mode (`SetPairingMode { active: true }`).
    #[inline]
    pub fn enter_pairing_window(&mut self) {
        *self = match self {
            Self::UserDisconnected => Self::PairingWindow {
                restore_user_disconnected: true,
            },
            Self::PairingWindow {
                restore_user_disconnected,
            } => Self::PairingWindow {
                restore_user_disconnected: *restore_user_disconnected,
            },
            Self::Auto | Self::PendingCancelledQuiesceRecovery { .. } => Self::PairingWindow {
                restore_user_disconnected: false,
            },
        };
    }

    /// Exit Bluetooth pairing mode without a new bond (`SetPairingMode { active: false }`).
    #[inline]
    pub fn exit_pairing_window(&mut self) {
        if let Self::PairingWindow {
            restore_user_disconnected,
        } = *self
        {
            *self = if restore_user_disconnected {
                Self::UserDisconnected
            } else {
                Self::Auto
            };
        }
    }

    /// Clear disconnect suppression when a newly bonded phone or explicit user connect begins.
    #[inline]
    pub fn on_explicit_connect_or_pair(&mut self) {
        *self = Self::Auto;
    }

    /// Record an explicit `DisconnectSession` initiated by the driver (ignored while inside
    /// `PairingWindow`, where tearing down an existing session prepares the radio for pairing).
    #[inline]
    pub fn on_user_disconnect_session(&mut self) {
        match self {
            Self::PairingWindow { .. } => {}
            Self::Auto | Self::UserDisconnected | Self::PendingCancelledQuiesceRecovery { .. } => {
                *self = Self::UserDisconnected;
            }
        }
    }

    /// Record explicit forget, clear-pairings, or cancel-connect intent (always suppresses
    /// cancelled-quiesce auto-recovery).
    #[inline]
    pub fn on_user_forget_or_cancel(&mut self) {
        *self = match self {
            Self::PairingWindow { .. } => Self::PairingWindow {
                restore_user_disconnected: true,
            },
            Self::Auto | Self::UserDisconnected | Self::PendingCancelledQuiesceRecovery { .. } => {
                Self::UserDisconnected
            }
        };
    }

    /// Disarm pending cancelled-quiesce recovery strictly if it was targeting the forgotten
    /// Bluetooth MAC; leave active/auto or other-phone recovery policies untouched.
    #[inline]
    pub fn on_unrelated_device_forgotten(&mut self, forgotten_bt_mac: &str) {
        if let Self::PendingCancelledQuiesceRecovery {
            target_bt_mac: Some(target),
            ..
        } = self
            && target.eq_ignore_ascii_case(forgotten_bt_mac)
        {
            *self = Self::UserDisconnected;
        }
    }

    /// Handle `/run/cprxd/control.sock` EOF/drop (`cprxd` restart): disarm any pending
    /// cancelled-quiesce recovery (a freshly restarted `cprxd` is no longer latched in
    /// `UserDisconnected`), while preserving explicit `UserDisconnected` and `PairingWindow`.
    #[inline]
    pub fn on_continuity_disconnected(&mut self) {
        if matches!(self, Self::PendingCancelledQuiesceRecovery { .. }) {
            *self = Self::Auto;
        }
    }

    /// Record whether `HalEvent::ShutdownRequested` transmitted `DisconnectSession` over a live
    /// Continuity socket. Arms cancelled-quiesce recovery strictly from [`Self::Auto`] (or resets
    /// `awake_since_ms` when already armed across a brief ACC flicker).
    #[inline]
    pub fn on_shutdown_disconnect_sent(
        &mut self,
        sent_disconnect: bool,
        target_bt_mac: Option<String>,
    ) {
        if !sent_disconnect {
            return;
        }
        let valid_mac = target_bt_mac.filter(|m| is_valid_bt_mac(m));
        match self {
            Self::Auto => {
                *self = Self::PendingCancelledQuiesceRecovery {
                    target_bt_mac: valid_mac,
                    awake_since_ms: None,
                };
            }
            Self::PendingCancelledQuiesceRecovery {
                target_bt_mac: existing,
                awake_since_ms,
            } => {
                if valid_mac.is_some() {
                    *existing = valid_mac;
                }
                *awake_since_ms = None;
            }
            Self::UserDisconnected | Self::PairingWindow { .. } => {}
        }
    }

    /// Advance pending cancelled-quiesce recovery on each 60 Hz supervisor tick.
    ///
    /// Defers (without disarming) while `poll.carplay_connected` is still `true` so a fast ACC
    /// wake racing `cprxd`'s asynchronous `DisconnectSession` teardown (`SessionState(false)`)
    /// never strands `cprxd` in `UserDisconnected`; genuinely fresh post-wake sessions disarm
    /// via [`Self::on_session_connected`].
    pub fn poll_cancelled_quiesce_recovery(
        &mut self,
        poll: CancelledQuiescePoll<'_>,
    ) -> CancelledQuiesceAction {
        let Self::PendingCancelledQuiesceRecovery {
            target_bt_mac,
            awake_since_ms,
        } = self
        else {
            return CancelledQuiesceAction::Wait;
        };
        if !matches!(poll.power, RecoveryPowerReadiness::Awake) {
            *awake_since_ms = None;
            return CancelledQuiesceAction::Wait;
        }
        let started_ms = *awake_since_ms.get_or_insert(poll.now_ms);
        if poll.now_ms.saturating_sub(started_ms) < CANCELLED_QUIESCE_AP_SETTLE_MS {
            return CancelledQuiesceAction::Wait;
        }
        if !matches!(poll.defer, RecoveryDeferReason::None) || poll.carplay_connected {
            return CancelledQuiesceAction::Wait;
        }
        match target_bt_mac.as_deref() {
            Some(mac) => {
                let Some(devices) = poll.live_bt_devices else {
                    return CancelledQuiesceAction::Wait;
                };
                if devices.iter().any(|d| d.address.eq_ignore_ascii_case(mac)) {
                    let bt_mac = target_bt_mac.take();
                    *self = Self::Auto;
                    CancelledQuiesceAction::Connect { bt_mac }
                } else {
                    let forgotten = target_bt_mac.take().unwrap_or_default();
                    *self = Self::Auto;
                    CancelledQuiesceAction::SuppressedForgotten {
                        target_bt_mac: forgotten,
                    }
                }
            }
            None => {
                *self = Self::Auto;
                CancelledQuiesceAction::Connect { bt_mac: None }
            }
        }
    }

    /// Reconcile policy on `ContinuityEvent::SessionState { connected: true }`.
    ///
    /// Requires `audio_output_ready` (`false` unconditionally across `ShutdownRequested` quiesce,
    /// including under FMVSS 111 Reverse where `engine.frame().awake == true`, and `true` whenever
    /// ACC power is awake, including manual Screen Off) before disarming
    /// `PendingCancelledQuiesceRecovery`.
    #[inline]
    pub fn on_session_connected(
        &mut self,
        audio_output_ready: bool,
        wireless_bt_mac: Option<&str>,
    ) {
        match self {
            Self::UserDisconnected => {
                *self = Self::Auto;
            }
            Self::PendingCancelledQuiesceRecovery { .. } if audio_output_ready => {
                *self = Self::Auto;
            }
            Self::PendingCancelledQuiesceRecovery { target_bt_mac, .. } => {
                if target_bt_mac.is_none()
                    && let Some(mac) = wireless_bt_mac.filter(|m| is_valid_bt_mac(m))
                {
                    *target_bt_mac = Some(mac.to_string());
                }
            }
            Self::Auto | Self::PairingWindow { .. } => {}
        }
    }

    /// Enrich `target_bt_mac` during an in-session `SessionState(true)` identity refresh without
    /// ever disarming `PendingCancelledQuiesceRecovery` or `UserDisconnected`.
    ///
    /// A dying pre-shutdown or user-disconnected session can emit an in-flight metadata refresh
    /// before `cprxd` completes teardown with `SessionState(false)`. Only a fresh or
    /// distinct-device connect edge may reset reconnect policy via [`Self::on_session_connected`].
    #[inline]
    pub fn on_session_identity_refreshed(&mut self, wireless_bt_mac: Option<&str>) {
        if let Self::PendingCancelledQuiesceRecovery { target_bt_mac, .. } = self
            && target_bt_mac.is_none()
            && let Some(mac) = wireless_bt_mac.filter(|m| is_valid_bt_mac(m))
        {
            *target_bt_mac = Some(mac.to_string());
        }
    }
}

/// Bounded post-bond Bluetooth -> Wi-Fi CarPlay handoff shield.
///
/// Immediately after bare BlueZ `Bonded=true`, iOS + BlueZ still need WL1285Q BT airtime
/// (`bt_coex_state = 1`) for post-SSP SDP (`search_cb`) and iAP2 RFCOMM ch 19 before Wi-Fi
/// credentials are sent. Holding off premature `SetRadioCoex { wifi_priority: true }` prevents
/// `ETIMEDOUT 110` on the newly paired phone even if another already-paired phone advertises mDNS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingHandoffState {
    pub target_bt_mac: Option<String>,
    pub started_at_ms: u64,
    pub bt_coex_guard_until_ms: u64,
    pub expires_at_ms: u64,
    pub deferred_wifi_priority: bool,
    pub target_bt_seen_connected: bool,
}

impl PairingHandoffState {
    pub fn new(target_bt_mac: Option<String>, target_bt_seen_connected: bool, now_ms: u64) -> Self {
        Self {
            target_bt_mac,
            started_at_ms: now_ms,
            bt_coex_guard_until_ms: now_ms.saturating_add(PAIRING_HANDOFF_COEX_GUARD_MS),
            expires_at_ms: now_ms.saturating_add(PAIRING_HANDOFF_TIMEOUT_MS),
            deferred_wifi_priority: false,
            target_bt_seen_connected,
        }
    }
}

/// Exclusive WL1285Q Bluetooth pairing window & post-bond radio coexistence state machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum PairingCoexState {
    /// Neither Bluetooth pairing nor post-bond handoff shield is active.
    #[default]
    Idle,
    /// Timed 120 s Bluetooth pairing window is open (`SetPairingMode { active: true }`);
    /// suppresses `SetRadioCoex { wifi_priority: true }` until pairing closes.
    PairingWindow { deferred_wifi_priority: bool },
    /// Bounded post-bond BT SDP / iAP2 handoff shield (`bt_coex_state = 1`).
    PostBondHandoff(PairingHandoffState),
}

impl PairingCoexState {
    #[inline]
    pub const fn is_pairing_window(&self) -> bool {
        matches!(self, Self::PairingWindow { .. })
    }

    #[inline]
    pub const fn is_handoff_active(&self) -> bool {
        matches!(self, Self::PostBondHandoff(_))
    }

    #[inline]
    pub fn matches_handoff_target(&self, bt_mac: &str) -> bool {
        matches!(
            self,
            Self::PostBondHandoff(h)
                if h.target_bt_mac
                    .as_deref()
                    .is_some_and(|m| m.eq_ignore_ascii_case(bt_mac))
        )
    }

    #[inline]
    pub fn handoff_relation(&self, bt_mac: &str) -> super::PendingTargetState {
        match self {
            Self::PostBondHandoff(h) => match h.target_bt_mac.as_deref() {
                Some(m) if m.eq_ignore_ascii_case(bt_mac) => {
                    super::PendingTargetState::MatchesDevice
                }
                _ => super::PendingTargetState::OtherDevice,
            },
            Self::Idle | Self::PairingWindow { .. } => super::PendingTargetState::None,
        }
    }

    /// Open Bluetooth pairing mode (`SetPairingMode { active: true }`).
    #[inline]
    pub fn enter_pairing_window(&mut self) {
        *self = Self::PairingWindow {
            deferred_wifi_priority: false,
        };
    }

    /// Close Bluetooth pairing mode without a new bond (`SetPairingMode { active: false }`).
    /// Returns `true` iff a deferred `SetRadioCoex { wifi_priority: true }` must now be flushed.
    #[inline]
    pub fn exit_pairing_window(&mut self) -> bool {
        let flush = matches!(
            *self,
            Self::PairingWindow {
                deferred_wifi_priority: true
            }
        );
        *self = Self::Idle;
        flush
    }

    /// Enter post-bond WL1285Q BT handoff shield right after bare BlueZ `Bonded=true`.
    #[inline]
    pub fn begin_post_bond_handoff(
        &mut self,
        target_bt_mac: Option<String>,
        target_bt_seen_connected: bool,
        now_ms: u64,
    ) {
        *self = Self::PostBondHandoff(PairingHandoffState::new(
            target_bt_mac,
            target_bt_seen_connected,
            now_ms,
        ));
    }

    /// Clear any active post-bond handoff shield without disturbing an open `PairingWindow`.
    #[inline]
    pub fn clear_handoff(&mut self) {
        if matches!(*self, Self::PostBondHandoff(_)) {
            *self = Self::Idle;
        }
    }

    /// Handle `/run/cprxd/control.sock` EOF/drop: preserve an open `PairingWindow` (clearing only
    /// its deferred coex flag so reconnect re-syncs `SetPairingMode { active: true }`), and clear
    /// any active `PostBondHandoff`.
    #[inline]
    pub fn on_continuity_disconnected(&mut self) {
        match self {
            Self::PairingWindow {
                deferred_wifi_priority,
            } => *deferred_wifi_priority = false,
            Self::PostBondHandoff(_) | Self::Idle => *self = Self::Idle,
        }
    }

    /// Process `ContinuityEvent::RadioPriority { wifi_priority }`.
    /// Returns `Some(wifi_priority)` to forward immediately to `mzdd`, or `None` when suppressed
    /// by an active pairing window or post-bond BT coex guard.
    pub fn on_radio_priority(&mut self, wifi_priority: bool, now_ms: u64) -> Option<bool> {
        match self {
            Self::PairingWindow {
                deferred_wifi_priority,
            } => {
                if wifi_priority {
                    *deferred_wifi_priority = true;
                    None
                } else {
                    *deferred_wifi_priority = false;
                    Some(false)
                }
            }
            Self::PostBondHandoff(handoff) => {
                if wifi_priority && now_ms < handoff.bt_coex_guard_until_ms {
                    handoff.deferred_wifi_priority = true;
                    None
                } else {
                    handoff.deferred_wifi_priority = false;
                    Some(wifi_priority)
                }
            }
            Self::Idle => Some(wifi_priority),
        }
    }

    /// Observe live `HalEvent::Bluetooth` snapshots during post-bond handoff so a clean target BT
    /// ACL detach after iAP2 `WifiCredentialsSent` + `LMP_DETACH` (`>= 500 ms` post-bond) releases
    /// the BT coex guard early. Returns `true` iff `SetRadioCoex { wifi_priority: true }` flushes.
    pub fn on_bt_devices_observed(&mut self, devices: &[BluetoothDevice], now_ms: u64) -> bool {
        let Self::PostBondHandoff(handoff) = self else {
            return false;
        };
        let Some(ref target_mac) = handoff.target_bt_mac else {
            return false;
        };
        let target_connected = devices
            .iter()
            .any(|d| d.address.eq_ignore_ascii_case(target_mac) && d.connected);
        if target_connected {
            handoff.target_bt_seen_connected = true;
            false
        } else if handoff.target_bt_seen_connected
            && now_ms.saturating_sub(handoff.started_at_ms) >= PAIRING_HANDOFF_EARLY_DROP_MIN_MS
        {
            handoff.bt_coex_guard_until_ms = now_ms;
            std::mem::take(&mut handoff.deferred_wifi_priority)
        } else {
            false
        }
    }

    /// Complete post-bond handoff when the target CarPlay session attaches.
    /// Returns `true` iff a deferred `SetRadioCoex { wifi_priority: true }` must now flush.
    #[inline]
    pub fn finish_handoff_on_session_connected(&mut self) -> bool {
        if let Self::PostBondHandoff(handoff) = self {
            let flush = handoff.deferred_wifi_priority;
            *self = Self::Idle;
            flush
        } else {
            false
        }
    }

    /// Advance bounded post-bond coex guard and timeout on each supervisor tick.
    /// Returns `true` iff a deferred `SetRadioCoex { wifi_priority: true }` must now flush.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        let Self::PostBondHandoff(handoff) = self else {
            return false;
        };
        let flush = if now_ms >= handoff.bt_coex_guard_until_ms && handoff.deferred_wifi_priority {
            handoff.deferred_wifi_priority = false;
            true
        } else {
            false
        };
        if now_ms >= handoff.expires_at_ms {
            *self = Self::Idle;
        }
        flush
    }
}

/// Minimal rate-limited gate for emitting `HalCommand::EvictWifiSta` on abnormal CarPlay teardown
/// or stalled manual Connect retries (never while CarPlay is live, or during Reverse / pairing).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct WifiStaEvictGuard {
    last_evict_ms: Option<u64>,
    retry_eligible_at_ms: Option<u64>,
}

impl WifiStaEvictGuard {
    #[inline]
    fn cooldown_elapsed(&self, now_ms: u64) -> bool {
        self.last_evict_ms
            .is_none_or(|prev| now_ms.saturating_sub(prev) >= WIFI_STA_EVICT_COOLDOWN_MS)
    }

    #[inline]
    pub(super) fn on_session_connected(&mut self) {
        self.retry_eligible_at_ms = None;
    }

    #[inline]
    pub(super) fn on_clean_disconnect(&mut self, now_ms: u64) {
        let at = now_ms.saturating_add(WIFI_STA_CONNECT_STALL_MS);
        self.retry_eligible_at_ms = Some(self.retry_eligible_at_ms.map_or(at, |prev| prev.min(at)));
    }

    #[inline]
    pub(super) fn on_connect_cancelled(&mut self) {
        if self.retry_eligible_at_ms.is_some() {
            self.retry_eligible_at_ms = Some(0);
        }
    }

    #[inline]
    pub(super) fn on_shutdown_or_pairing(&mut self) {
        self.retry_eligible_at_ms = None;
    }

    /// Trigger 1: Unsolicited / abnormal CarPlay teardown (`was_active && policy == Auto`).
    pub(super) fn on_abnormal_teardown(
        &mut self,
        peer_ipv4: Option<[u8; 4]>,
        reverse_engaged: bool,
        now_ms: u64,
    ) -> Option<[u8; 4]> {
        self.retry_eligible_at_ms = Some(now_ms);
        if reverse_engaged || !self.cooldown_elapsed(now_ms) {
            return None;
        }
        self.last_evict_ms = Some(now_ms);
        Some(peer_ipv4.unwrap_or(WIFI_STA_EVICT_ALL_NON_SERVICE))
    }

    /// Trigger 2: Explicit user Connect tap while no CarPlay session is active.
    pub(super) fn on_explicit_connect(
        &mut self,
        carplay_active: bool,
        blocked: bool,
        now_ms: u64,
    ) -> Option<[u8; 4]> {
        if carplay_active {
            self.retry_eligible_at_ms = Some(now_ms.saturating_add(WIFI_STA_CONNECT_STALL_MS));
            return None;
        }
        let eligible = self.retry_eligible_at_ms.is_some_and(|at| now_ms >= at);
        if !eligible {
            self.retry_eligible_at_ms
                .get_or_insert_with(|| now_ms.saturating_add(WIFI_STA_CONNECT_STALL_MS));
            return None;
        }
        if blocked || !self.cooldown_elapsed(now_ms) {
            return None;
        }
        self.last_evict_ms = Some(now_ms);
        Some(WIFI_STA_EVICT_ALL_NON_SERVICE)
    }
}

#[cfg(test)]
#[path = "reconnect_tests.rs"]
mod tests;
