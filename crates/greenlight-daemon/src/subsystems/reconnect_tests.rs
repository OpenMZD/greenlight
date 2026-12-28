// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for [`CarPlayReconnectPolicy`] and [`PairingCoexState`].

use super::{CarPlayReconnectPolicy, PairingCoexState};
use crate::subsystems::{
    PAIRING_HANDOFF_COEX_GUARD_MS, PAIRING_HANDOFF_EARLY_DROP_MIN_MS, PAIRING_HANDOFF_TIMEOUT_MS,
};
use mzd_protocol::BluetoothDevice;

fn bt_dev(addr: &str, connected: bool) -> BluetoothDevice {
    BluetoothDevice {
        address: addr.to_string(),
        name: "Phone".to_string(),
        connected,
        connecting: false,
    }
}

#[test]
fn reconnect_policy_preserves_user_disconnect_across_pairing_and_guards_reverse_quiesce() {
    let mut pol = CarPlayReconnectPolicy::default();
    let peer = "AA:BB:CC:DD:EE:FF";
    let pending = CarPlayReconnectPolicy::PendingCancelledQuiesceRecovery {
        target: peer.into(),
        deadline_ms: 30_000,
        awake_since_ms: None,
    };
    assert_eq!(pol, CarPlayReconnectPolicy::Auto);

    // Explicit user disconnect is remembered across entering & exiting Bluetooth pairing.
    pol.on_user_disconnect_session();
    assert_eq!(pol, CarPlayReconnectPolicy::UserDisconnected);
    pol.enter_pairing_window();
    assert_eq!(
        pol,
        CarPlayReconnectPolicy::PairingWindow {
            restore_user_disconnected: true,
        }
    );
    // Tearing down a session inside PairingWindow does not clobber state.
    pol.on_user_disconnect_session();
    pol.exit_pairing_window();
    assert_eq!(pol, CarPlayReconnectPolicy::UserDisconnected);

    // ShutdownRequested while UserDisconnected NEVER arms cancelled-quiesce auto-recovery.
    pol.on_shutdown_disconnect_sent(Some(peer.into()), 30_000);
    assert_eq!(pol, CarPlayReconnectPolicy::UserDisconnected);
    assert!(pol.take_cancelled_quiesce_recovery().is_none());

    // Explicit connect returns to Auto; ShutdownRequested now arms PendingCancelledQuiesceRecovery.
    pol.on_explicit_connect_or_pair();
    assert_eq!(pol, CarPlayReconnectPolicy::Auto);
    pol.on_shutdown_disconnect_sent(None, 30_000);
    assert_eq!(pol, CarPlayReconnectPolicy::Auto);
    pol.on_shutdown_disconnect_sent(Some(peer.into()), 30_000);
    assert_eq!(pol, pending);

    // In-flight SessionState(true) while FMVSS 111 Reverse holds awake && !audio_output_ready
    // MUST NOT disarm PendingCancelledQuiesceRecovery.
    pol.on_session_connected(false, Some(peer));
    assert_eq!(pol, pending);

    // Consumed once on ACC-ON wake when Kodo pairing is inactive.
    assert_eq!(pol.take_cancelled_quiesce_recovery().as_deref(), Some(peer));
    assert_eq!(pol, CarPlayReconnectPolicy::Auto);
    assert!(pol.take_cancelled_quiesce_recovery().is_none());

    // When Kodo pairing is active at wake, recovery is consumed without emitting ConnectSession.
    pol.on_shutdown_disconnect_sent(Some(peer.into()), 30_000);
    pol.enter_pairing_window();
    pol.exit_pairing_window();
    assert!(pol.take_cancelled_quiesce_recovery().is_none());
    assert_eq!(pol, CarPlayReconnectPolicy::Auto);

    // Live awake+audio SessionState(true) disarms PendingCancelledQuiesceRecovery cleanly.
    pol.on_shutdown_disconnect_sent(Some(peer.into()), 30_000);
    pol.on_session_connected(true, Some(peer));
    assert_eq!(pol, CarPlayReconnectPolicy::Auto);

    // Forget/cancel inside PairingWindow flips restore_user_disconnected = true.
    pol.enter_pairing_window();
    assert_eq!(
        pol,
        CarPlayReconnectPolicy::PairingWindow {
            restore_user_disconnected: false,
        }
    );
    pol.on_user_forget_or_cancel();
    pol.exit_pairing_window();
    assert_eq!(pol, CarPlayReconnectPolicy::UserDisconnected);
}

#[test]
fn pairing_coex_window_defers_and_flushes_radio_priority() {
    let mut coex = PairingCoexState::default();
    assert_eq!(coex, PairingCoexState::Idle);
    assert_eq!(coex.on_radio_priority(true, 1_000), Some(true));
    assert_eq!(coex.on_radio_priority(false, 1_000), Some(false));

    // PairingWindow defers wifi_priority=true and flushes it on clean exit.
    coex.enter_pairing_window();
    assert!(coex.is_pairing_window());
    assert!(!coex.is_handoff_active());
    assert_eq!(coex.on_radio_priority(true, 1_000), None);
    assert_eq!(coex.on_radio_priority(false, 1_100), Some(false));
    // Re-defer wifi_priority=true, then verify continuity drop preserves PairingWindow while
    // clearing deferred_wifi_priority.
    assert_eq!(coex.on_radio_priority(true, 1_200), None);
    coex.on_continuity_disconnected();
    assert!(coex.is_pairing_window());
    assert!(!coex.exit_pairing_window());
    assert_eq!(coex, PairingCoexState::Idle);

    // Re-enter PairingWindow, defer wifi_priority=true, exit cleanly -> flushes once.
    coex.enter_pairing_window();
    assert_eq!(coex.on_radio_priority(true, 2_000), None);
    coex.clear_handoff(); // must not disturb PairingWindow
    assert!(coex.is_pairing_window());
    assert!(coex.exit_pairing_window());
    assert_eq!(coex, PairingCoexState::Idle);
}

#[test]
fn pairing_coex_post_bond_handoff_releases_on_bt_detach_or_timeout() {
    let mut coex = PairingCoexState::default();

    // PostBondHandoff guards BT airtime until target BT ACL detaches (>= 500 ms) or guard expires.
    coex.begin_post_bond_handoff(Some("AA:BB:CC:DD:EE:FF".into()), false, 10_000);
    assert!(coex.is_handoff_active());
    assert!(!coex.is_pairing_window());
    assert_eq!(coex.on_radio_priority(true, 10_100), None);

    // Target BT ACL connects at +100 ms, then detaches at +600 ms -> flushes deferred Wi-Fi coex.
    assert!(!coex.on_bt_devices_observed(&[bt_dev("aa:bb:cc:dd:ee:ff", true)], 10_100));
    assert!(!coex.on_bt_devices_observed(&[bt_dev("aa:bb:cc:dd:ee:ff", false)], 10_300));
    assert!(coex.on_bt_devices_observed(
        &[bt_dev("aa:bb:cc:dd:ee:ff", false)],
        10_000 + PAIRING_HANDOFF_EARLY_DROP_MIN_MS
    ));
    // Guard expired -> subsequent wifi_priority=true passes through immediately.
    assert_eq!(
        coex.on_radio_priority(true, 10_000 + PAIRING_HANDOFF_EARLY_DROP_MIN_MS + 1),
        Some(true)
    );

    // Timeout clears PostBondHandoff back to Idle.
    assert!(!coex.tick(10_000 + PAIRING_HANDOFF_TIMEOUT_MS - 1));
    assert!(coex.is_handoff_active());
    assert!(!coex.tick(10_000 + PAIRING_HANDOFF_TIMEOUT_MS));
    assert_eq!(coex, PairingCoexState::Idle);

    // Guard expiration via tick flushes deferred wifi_priority, and session attach clears handoff.
    coex.begin_post_bond_handoff(None, false, 20_000);
    assert_eq!(coex.on_radio_priority(true, 20_500), None);
    assert!(coex.tick(20_000 + PAIRING_HANDOFF_COEX_GUARD_MS));
    assert!(coex.is_handoff_active());
    assert!(!coex.finish_handoff_on_session_connected());
    assert_eq!(coex, PairingCoexState::Idle);
}
