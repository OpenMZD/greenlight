// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for [`CarPlayReconnectPolicy`] and [`PairingCoexState`].

use super::{
    CANCELLED_QUIESCE_AP_SETTLE_MS, CancelledQuiesceAction, CancelledQuiescePoll,
    CarPlayReconnectPolicy, PairingCoexState, RecoveryDeferReason, RecoveryPowerReadiness,
    WIFI_STA_CONNECT_STALL_MS, WIFI_STA_EVICT_ALL_NON_SERVICE, WIFI_STA_EVICT_COOLDOWN_MS,
    WifiStaEvictGuard, is_valid_bt_mac, parse_ap_client_ipv4,
};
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

fn awake_poll<'a>(
    now_ms: u64,
    defer: RecoveryDeferReason,
    live_bt_devices: Option<&'a [BluetoothDevice]>,
) -> CancelledQuiescePoll<'a> {
    CancelledQuiescePoll {
        now_ms,
        power: RecoveryPowerReadiness::Awake,
        defer,
        carplay_connected: false,
        live_bt_devices,
    }
}

#[test]
fn bt_mac_validator_accepts_canonical_and_rejects_malformed() {
    assert!(is_valid_bt_mac("AA:BB:CC:DD:EE:FF"));
    assert!(is_valid_bt_mac("01:23:45:67:89:ab"));
    assert!(!is_valid_bt_mac(""));
    assert!(!is_valid_bt_mac("AA:BB:CC:DD:EE"));
    assert!(!is_valid_bt_mac("AA-BB-CC-DD-EE-FF"));
    assert!(!is_valid_bt_mac("GG:BB:CC:DD:EE:FF"));
    assert!(!is_valid_bt_mac("AA:BB:CC:DD:EE:FF:00"));
}

#[test]
fn reconnect_policy_preserves_user_disconnect_across_pairing_and_guards_reverse_quiesce() {
    let mut pol = CarPlayReconnectPolicy::default();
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
    pol.on_shutdown_disconnect_sent(true, Some("AA:BB:CC:DD:EE:FF".into()));
    assert_eq!(pol, CarPlayReconnectPolicy::UserDisconnected);
    assert_eq!(
        pol.poll_cancelled_quiesce_recovery(awake_poll(5_000, RecoveryDeferReason::None, None)),
        CancelledQuiesceAction::Wait
    );

    // Explicit connect returns to Auto; ShutdownRequested with sent=false leaves Auto intact.
    pol.on_explicit_connect_or_pair();
    assert_eq!(pol, CarPlayReconnectPolicy::Auto);
    pol.on_shutdown_disconnect_sent(false, Some("AA:BB:CC:DD:EE:FF".into()));
    assert_eq!(pol, CarPlayReconnectPolicy::Auto);

    // ShutdownRequested with no wireless MAC falls back to untargeted ConnectSession(None).
    pol.on_shutdown_disconnect_sent(true, None);
    assert_eq!(
        pol,
        CarPlayReconnectPolicy::PendingCancelledQuiesceRecovery {
            target_bt_mac: None,
            awake_since_ms: None,
        }
    );

    // In-flight SessionState(true) while FMVSS 111 Reverse holds awake && !audio_output_ready
    // MUST NOT disarm PendingCancelledQuiesceRecovery.
    pol.on_session_connected(false, None);
    assert!(matches!(
        pol,
        CarPlayReconnectPolicy::PendingCancelledQuiesceRecovery {
            target_bt_mac: None,
            ..
        }
    ));

    // Enforces AP_SETTLE_MS (1_000 ms) then emits untargeted ConnectSession(None) once.
    assert_eq!(
        pol.poll_cancelled_quiesce_recovery(awake_poll(1_000, RecoveryDeferReason::None, None)),
        CancelledQuiesceAction::Wait
    );
    assert_eq!(
        pol.poll_cancelled_quiesce_recovery(awake_poll(
            1_000 + CANCELLED_QUIESCE_AP_SETTLE_MS - 1,
            RecoveryDeferReason::None,
            None
        )),
        CancelledQuiesceAction::Wait
    );
    assert_eq!(
        pol.poll_cancelled_quiesce_recovery(awake_poll(
            1_000 + CANCELLED_QUIESCE_AP_SETTLE_MS,
            RecoveryDeferReason::None,
            None
        )),
        CancelledQuiesceAction::Connect { bt_mac: None }
    );
    assert_eq!(pol, CarPlayReconnectPolicy::Auto);

    // Live awake+audio SessionState(true) disarms PendingCancelledQuiesceRecovery cleanly.
    pol.on_shutdown_disconnect_sent(true, None);
    pol.on_session_connected(true, None);
    assert_eq!(pol, CarPlayReconnectPolicy::Auto);

    // Forget/cancel inside PairingWindow flips restore_user_disconnected = true.
    pol.enter_pairing_window();
    pol.on_user_forget_or_cancel();
    pol.exit_pairing_window();
    assert_eq!(pol, CarPlayReconnectPolicy::UserDisconnected);
}

#[test]
fn cancelled_quiesce_targets_paired_bt_mac_suppresses_forgotten_and_defers_blockers() {
    let mac = "AA:BB:CC:DD:EE:FF";
    let devs = [bt_dev("aa:bb:cc:dd:ee:ff", false)];

    // 1. Targeted bt_mac waits for AP settle, waits while live_bt_devices is None (cache),
    //    defers across Reverse/Call/Pairing, then emits targeted ConnectSession(Some(mac)).
    let mut pol = CarPlayReconnectPolicy::Auto;
    pol.on_shutdown_disconnect_sent(true, Some(mac.into()));

    // First wake latches awake_since_ms=2_000; sleep bounce at 2_600 resets settle timer.
    assert_eq!(
        pol.poll_cancelled_quiesce_recovery(awake_poll(2_000, RecoveryDeferReason::None, None)),
        CancelledQuiesceAction::Wait
    );
    assert_eq!(
        pol.poll_cancelled_quiesce_recovery(CancelledQuiescePoll {
            now_ms: 2_600,
            power: RecoveryPowerReadiness::Sleeping,
            defer: RecoveryDeferReason::None,
            carplay_connected: false,
            live_bt_devices: Some(&devs),
        }),
        CancelledQuiesceAction::Wait
    );
    // Second wake at 3_000 requires a full 1_000 ms settle (no emit at 3_999).
    assert_eq!(
        pol.poll_cancelled_quiesce_recovery(awake_poll(
            3_000,
            RecoveryDeferReason::None,
            Some(&devs)
        )),
        CancelledQuiesceAction::Wait
    );
    assert_eq!(
        pol.poll_cancelled_quiesce_recovery(awake_poll(
            3_999,
            RecoveryDeferReason::None,
            Some(&devs)
        )),
        CancelledQuiesceAction::Wait
    );
    // Reverse, ActiveCall, and PairingActive all defer without disarming.
    for reason in [
        RecoveryDeferReason::ReverseEngaged,
        RecoveryDeferReason::ActiveCall,
        RecoveryDeferReason::PairingActive,
    ] {
        assert_eq!(
            pol.poll_cancelled_quiesce_recovery(awake_poll(4_000, reason, Some(&devs))),
            CancelledQuiesceAction::Wait
        );
    }
    // Cached/non-authoritative BT list (`None`) defers without disarming.
    assert_eq!(
        pol.poll_cancelled_quiesce_recovery(awake_poll(4_100, RecoveryDeferReason::None, None)),
        CancelledQuiesceAction::Wait
    );
    // Stale pre-shutdown `carplay_connected == true` (wake racing async `SessionState(false)`)
    // MUST defer without disarming until teardown completes.
    assert_eq!(
        pol.poll_cancelled_quiesce_recovery(CancelledQuiescePoll {
            now_ms: 4_150,
            power: RecoveryPowerReadiness::Awake,
            defer: RecoveryDeferReason::None,
            carplay_connected: true,
            live_bt_devices: Some(&devs),
        }),
        CancelledQuiesceAction::Wait
    );
    assert!(matches!(
        pol,
        CarPlayReconnectPolicy::PendingCancelledQuiesceRecovery { .. }
    ));
    // Live BT list confirming `mac` emits targeted ConnectSession once teardown clears.
    assert_eq!(
        pol.poll_cancelled_quiesce_recovery(awake_poll(
            4_200,
            RecoveryDeferReason::None,
            Some(&devs)
        )),
        CancelledQuiesceAction::Connect {
            bt_mac: Some(mac.into()),
        }
    );
    assert_eq!(pol, CarPlayReconnectPolicy::Auto);

    // 2. Forgotten device suppression: live BT list omits target MAC -> disarmed, zero page.
    let other_devs = [bt_dev("11:22:33:44:55:66", false)];
    pol.on_shutdown_disconnect_sent(true, Some(mac.into()));
    assert_eq!(
        pol.poll_cancelled_quiesce_recovery(awake_poll(
            5_000,
            RecoveryDeferReason::None,
            Some(&other_devs)
        )),
        CancelledQuiesceAction::Wait
    );
    assert_eq!(
        pol.poll_cancelled_quiesce_recovery(awake_poll(
            6_000,
            RecoveryDeferReason::None,
            Some(&other_devs)
        )),
        CancelledQuiesceAction::SuppressedForgotten {
            target_bt_mac: mac.into(),
        }
    );
    assert_eq!(pol, CarPlayReconnectPolicy::Auto);

    // 3. Malformed receiver bt_mac falls back safely to untargeted ConnectSession(None).
    pol.on_shutdown_disconnect_sent(true, Some("not-a-mac".into()));
    assert_eq!(
        pol,
        CarPlayReconnectPolicy::PendingCancelledQuiesceRecovery {
            target_bt_mac: None,
            awake_since_ms: None,
        }
    );
    assert_eq!(
        pol.poll_cancelled_quiesce_recovery(awake_poll(7_000, RecoveryDeferReason::None, None)),
        CancelledQuiesceAction::Wait
    );
    assert_eq!(
        pol.poll_cancelled_quiesce_recovery(awake_poll(8_000, RecoveryDeferReason::None, None)),
        CancelledQuiesceAction::Connect { bt_mac: None }
    );

    // 4. Continuity EOF (`cprxd` restart) disarms PendingCancelledQuiesceRecovery while preserving
    //    UserDisconnected and PairingWindow.
    pol.on_shutdown_disconnect_sent(true, Some(mac.into()));
    pol.on_continuity_disconnected();
    assert_eq!(pol, CarPlayReconnectPolicy::Auto);
    pol.on_user_disconnect_session();
    pol.on_continuity_disconnected();
    assert_eq!(pol, CarPlayReconnectPolicy::UserDisconnected);

    // 5. In-session identity refresh only enriches missing target_bt_mac in
    //    PendingCancelledQuiesceRecovery without disarming recovery or UserDisconnected.
    pol.on_session_identity_refreshed(Some(mac));
    assert_eq!(pol, CarPlayReconnectPolicy::UserDisconnected);
    pol.on_explicit_connect_or_pair();
    pol.on_shutdown_disconnect_sent(true, None);
    pol.on_session_identity_refreshed(Some("not-a-mac"));
    assert_eq!(
        pol,
        CarPlayReconnectPolicy::PendingCancelledQuiesceRecovery {
            target_bt_mac: None,
            awake_since_ms: None,
        }
    );
    pol.on_session_identity_refreshed(Some(mac));
    assert_eq!(
        pol,
        CarPlayReconnectPolicy::PendingCancelledQuiesceRecovery {
            target_bt_mac: Some(mac.into()),
            awake_since_ms: None,
        }
    );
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

#[test]
fn wifi_sta_evict_guard_parses_ap_ipv4_and_enforces_stall_and_cooldown() {
    assert_eq!(
        parse_ap_client_ipv4(Some("192.168.100.100")),
        Some([192, 168, 100, 100])
    );
    assert_eq!(
        parse_ap_client_ipv4(Some(" ::ffff:192.168.100.200 ")),
        Some([192, 168, 100, 200])
    );
    for bad in [
        None,
        Some(""),
        Some("192.168.100.1"),
        Some("192.168.100.99"),
        Some("192.168.100.201"),
        Some("192.0.2.10"),
        Some("fe80::1"),
        Some("0.0.0.0"),
    ] {
        assert_eq!(parse_ap_client_ipv4(bad), None, "must reject {bad:?}");
    }

    let mut guard = WifiStaEvictGuard::default();
    // Fresh first connect arms stall detection without evicting; rapid double-tap before stall does not evict.
    assert_eq!(guard.on_explicit_connect(false, false, 1_000), None);
    assert_eq!(
        guard.on_explicit_connect(false, false, 1_000 + WIFI_STA_CONNECT_STALL_MS - 1),
        None
    );
    // Stalled retry emits clear-all 0.0.0.0; repeated taps inside cooldown are suppressed.
    let retry_t = 1_000 + WIFI_STA_CONNECT_STALL_MS;
    assert_eq!(
        guard.on_explicit_connect(false, false, retry_t),
        Some(WIFI_STA_EVICT_ALL_NON_SERVICE)
    );
    assert_eq!(
        guard.on_explicit_connect(false, false, retry_t + WIFI_STA_EVICT_COOLDOWN_MS - 1),
        None
    );
    assert_eq!(
        guard.on_explicit_connect(false, true, retry_t + WIFI_STA_EVICT_COOLDOWN_MS),
        None
    );
    assert_eq!(
        guard.on_explicit_connect(false, false, retry_t + WIFI_STA_EVICT_COOLDOWN_MS),
        Some(WIFI_STA_EVICT_ALL_NON_SERVICE)
    );

    // Explicit Cancel of a stalled attempt makes immediate retry eligible once cooldown passes.
    guard.on_session_connected();
    let base = 40_000;
    assert_eq!(guard.on_explicit_connect(false, false, base), None);
    guard.on_connect_cancelled();
    assert_eq!(
        guard.on_explicit_connect(false, false, base + 500),
        Some(WIFI_STA_EVICT_ALL_NON_SERVICE)
    );
}
