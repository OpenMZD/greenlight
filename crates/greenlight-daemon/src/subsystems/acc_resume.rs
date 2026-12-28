// SPDX-License-Identifier: GPL-3.0-or-later
//! One-shot recovery when ACC returns without a receiver or guest restart.

use super::{CarPlayReconnectPolicy, GuestSubsystems};
use greenlight_carplay::ContinuityCommand;
use greenlight_kodo::state::{KodoFrameState, Screen};
use mzd_protocol::{BluetoothDevice, MzdFlags, ShutdownReason, StateSnapshot};

// IPC V1 has no AP-ready event. Allow the AP to restart after wake, but stop waiting
// if the car stays off or another operation holds the display for too long.
const AP_SETTLE_MS: u64 = 1_000;
const RESUME_WINDOW_MS: u64 = 30_000;

// An invalid target would turn ConnectSession into an untargeted page in cprxd.
pub(super) fn valid_address(mac: &str) -> bool {
    mac.len() == 17
        && mac.bytes().enumerate().all(|(i, b)| {
            if i % 3 == 2 {
                b == b':'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

impl GuestSubsystems {
    pub(super) fn clear_acc_recovery(&mut self) {
        self.wireless_peer = None;
        self.reconnect_policy.take_cancelled_quiesce_recovery();
    }

    pub fn on_shutdown_carplay_disconnect_sent(
        &mut self,
        sent: bool,
        reason: ShutdownReason,
        now_ms: u64,
    ) {
        if !sent
            || reason != ShutdownReason::AccOff
            || self.is_bt_pairing_active()
            || self.is_pairing_handoff_active()
            || self.explicit_target.has_target()
            || self.audio_nav.is_call_active()
            || self.modes.phone_call_owner().is_some()
        {
            self.clear_acc_recovery();
            return;
        }
        self.reconnect_policy.on_shutdown_disconnect_sent(
            self.wireless_peer.take(),
            now_ms.saturating_add(RESUME_WINDOW_MS),
        );
    }

    /// Run after processing phone actions so a manual choice in this frame always wins.
    pub fn poll_acc_resume(
        &mut self,
        now_ms: u64,
        snap: &StateSnapshot,
        frame: &KodoFrameState,
        paired: Option<&[BluetoothDevice]>,
    ) {
        let audio_ready = self.is_audio_output_ready();
        let CarPlayReconnectPolicy::PendingCancelledQuiesceRecovery {
            target,
            deadline_ms,
            awake_since_ms,
        } = &mut self.reconnect_policy
        else {
            return;
        };
        if now_ms >= *deadline_ms
            || self.audio_nav.is_call_active()
            || self.modes.phone_call_owner().is_some()
            || snap.is_bt_pairing_active()
            || frame.pairing.session.is_active()
        {
            self.clear_acc_recovery();
            gl_log!("CARPLAY_ACC_RESUME: cancelled or expired");
            return;
        }
        if !audio_ready
            || !snap.is_acc_on()
            || !snap.is_hal_ready()
            || snap.flags & (MzdFlags::STEALTH_DARK | MzdFlags::QUIESCING) != 0
        {
            *awake_since_ms = None;
            return;
        }
        if now_ms.saturating_sub(*awake_since_ms.get_or_insert(now_ms)) < AP_SETTLE_MS
            || self.modes.is_reverse_active()
            || snap.is_reverse()
            || frame.screen == Screen::Reverse
            || self.link.is_session_active()
            || self.modes.carplay_connected()
        {
            return;
        }
        let Some(devices) = paired else { return };
        if !devices
            .iter()
            .any(|d| d.address.eq_ignore_ascii_case(target))
            || devices.iter().any(|d| d.connecting)
        {
            self.clear_acc_recovery();
            gl_log!("CARPLAY_ACC_RESUME: paired phone unavailable or already connecting");
            return;
        }
        // Leave focus to the existing session and first-frame logic, including a user
        // who had returned to native screens before ACC fell.
        if let Some(peer) = self.reconnect_policy.take_cancelled_quiesce_recovery() {
            self.push_continuity(ContinuityCommand::ConnectSession { bt_mac: Some(peer) });
            gl_log!("CARPLAY_ACC_RESUME: queued targeted reconnect");
        }
    }
}
