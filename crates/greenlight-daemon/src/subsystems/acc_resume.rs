// SPDX-License-Identifier: GPL-3.0-or-later
//! One-shot recovery when ACC returns without a receiver or guest restart.

use super::GuestSubsystems;
use greenlight_carplay::ContinuityCommand;
use greenlight_kodo::state::{KodoFrameState, Screen};
use mzd_protocol::{BluetoothDevice, MzdFlags, ShutdownReason, StateSnapshot};

// IPC V1 has no AP-ready event. Allow the AP to restart after wake, but stop waiting
// if the car stays off or another operation holds the display for too long.
const AP_SETTLE_MS: u64 = 1_000;
const RESUME_WINDOW_MS: u64 = 30_000;

pub(super) enum AccSession {
    Idle,
    Wireless(String),
    Interrupted {
        target: String,
        deadline_ms: u64,
        awake_since_ms: Option<u64>,
    },
}

impl AccSession {
    pub(super) fn observe(&mut self, connected: bool, wireless: bool, bt_mac: Option<String>) {
        // The expected teardown clears the live session, but we need its exact peer until
        // wake. Any new session supersedes the pending request, even on a different phone.
        if !connected && matches!(self, Self::Interrupted { .. }) {
            return;
        }
        *self = match bt_mac {
            Some(mac) if connected && wireless && valid_address(&mac) => Self::Wireless(mac),
            _ => Self::Idle,
        };
    }
}

// An invalid target would turn ConnectSession into an untargeted page in cprxd.
fn valid_address(mac: &str) -> bool {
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
    pub fn on_shutdown_disconnect(&mut self, reason: ShutdownReason, now_ms: u64) {
        if reason != ShutdownReason::AccOff
            || self.bt_pairing_active
            || self.pairing_handoff.is_some()
            || self.explicit_connect_target.is_some()
            || self.call_active
            || self.modes.phone_call_owner().is_some()
        {
            self.acc_session = AccSession::Idle;
            return;
        }
        if let AccSession::Wireless(target) = &mut self.acc_session {
            self.acc_session = AccSession::Interrupted {
                target: std::mem::take(target),
                deadline_ms: now_ms.saturating_add(RESUME_WINDOW_MS),
                awake_since_ms: None,
            };
            gl_log!("CARPLAY_ACC_RESUME: armed");
        }
    }

    /// Run after processing phone actions so a manual choice in this frame always wins.
    pub fn poll_acc_resume(
        &mut self,
        now_ms: u64,
        snap: &StateSnapshot,
        frame: &KodoFrameState,
        paired: Option<&[BluetoothDevice]>,
    ) {
        let AccSession::Interrupted {
            target,
            deadline_ms,
            awake_since_ms,
        } = &mut self.acc_session
        else {
            return;
        };
        if now_ms >= *deadline_ms
            || self.call_active
            || self.modes.phone_call_owner().is_some()
            || self.bt_pairing_active
            || snap.is_bt_pairing_active()
            || frame.pairing_active
        {
            self.acc_session = AccSession::Idle;
            gl_log!("CARPLAY_ACC_RESUME: cancelled or expired");
            return;
        }
        if !self.audio_output_ready
            || !snap.is_acc_on()
            || !snap.is_hal_ready()
            || snap.flags & (MzdFlags::STEALTH_DARK | MzdFlags::QUIESCING) != 0
        {
            *awake_since_ms = None;
            return;
        }
        if now_ms.saturating_sub(*awake_since_ms.get_or_insert(now_ms)) < AP_SETTLE_MS
            || self.reverse_borrowed
            || snap.is_reverse()
            || frame.screen == Screen::Reverse
            || self.continuity_session_active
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
            self.acc_session = AccSession::Idle;
            gl_log!("CARPLAY_ACC_RESUME: paired phone unavailable or already connecting");
            return;
        }
        // Leave focus to the existing session and first-frame logic, including a user
        // who had returned to native screens before ACC fell.
        let bt_mac = Some(std::mem::take(target));
        self.push_continuity(ContinuityCommand::ConnectSession { bt_mac });
        gl_log!("CARPLAY_ACC_RESUME: queued targeted reconnect");
    }
}
