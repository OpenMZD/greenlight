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

/// Exclusive policy governing automatic vs user-suppressed vs cancelled-quiesce CarPlay reconnection.
#[derive(Debug, Default, PartialEq, Eq)]
pub enum CarPlayReconnectPolicy {
    /// Normal automatic CarPlay reconnection managed by `cprxd`.
    #[default]
    Auto,
    /// Driver explicitly disconnected, forgot, cleared pairings, or cancelled connecting;
    /// a subsequent cancelled shutdown quiesce must NEVER override explicit user intent.
    UserDisconnected,
    /// `HalEvent::ShutdownRequested` transmitted `DisconnectSession` during quiesce without prior
    /// explicit user disconnect. The interrupted peer can be paged once after ACC returns.
    PendingCancelledQuiesceRecovery {
        target: String,
        deadline_ms: u64,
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
        *self = match *self {
            Self::UserDisconnected => Self::PairingWindow {
                restore_user_disconnected: true,
            },
            Self::PairingWindow {
                restore_user_disconnected,
            } => Self::PairingWindow {
                restore_user_disconnected,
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
        match *self {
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
        *self = match *self {
            Self::PairingWindow { .. } => Self::PairingWindow {
                restore_user_disconnected: true,
            },
            Self::Auto | Self::UserDisconnected | Self::PendingCancelledQuiesceRecovery { .. } => {
                Self::UserDisconnected
            }
        };
    }

    /// Arm only after a successful shutdown disconnect from an identified wireless peer.
    pub(super) fn on_shutdown_disconnect_sent(&mut self, target: Option<String>, deadline_ms: u64) {
        if let Some(target) = target
            && matches!(*self, Self::Auto)
        {
            *self = Self::PendingCancelledQuiesceRecovery {
                target,
                deadline_ms,
                awake_since_ms: None,
            };
        }
    }

    pub const fn is_recovery_pending(&self) -> bool {
        matches!(self, Self::PendingCancelledQuiesceRecovery { .. })
    }

    /// Take the interrupted peer at most once, without ever clearing a driver suppression.
    pub(super) fn take_cancelled_quiesce_recovery(&mut self) -> Option<String> {
        if let Self::PendingCancelledQuiesceRecovery { target, .. } = self {
            let peer = std::mem::take(target);
            *self = Self::Auto;
            Some(peer)
        } else {
            None
        }
    }

    /// FMVSS 111 Reverse can hold the screen awake during quiesce. A delayed session
    /// update for the same phone must not wipe the pending target until audio wakes too.
    pub(super) fn on_session_connected(&mut self, awake_and_audio_ready: bool, peer: Option<&str>) {
        match self {
            Self::UserDisconnected => *self = Self::Auto,
            Self::PendingCancelledQuiesceRecovery { target, .. }
                if awake_and_audio_ready
                    || !peer.is_some_and(|p| p.eq_ignore_ascii_case(target)) =>
            {
                *self = Self::Auto;
            }
            Self::Auto
            | Self::PendingCancelledQuiesceRecovery { .. }
            | Self::PairingWindow { .. } => {}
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

#[cfg(test)]
#[path = "reconnect_tests.rs"]
mod tests;
