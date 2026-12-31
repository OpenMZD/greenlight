// SPDX-License-Identifier: GPL-3.0-or-later
//! Deterministic unit tests for strict monotonic `ContinuityEvent::SessionState.session_id`
//! epoch guards, stale teardown/disconnect suppression, authoritative session classification,
//! idle attach replay, and control-socket EOF reset (`OpenMZD/greenlight#88`).

use super::super::{
    ActiveCarPlayTransport, CarPlayReconnectPolicy, ConnectCarPlayRequest, DaemonDirective,
    ForgetCarPlayScope, GuestSubsystems, PendingTargetState,
};
use super::mode_snapshot;
use greenlight_carplay::{
    ButtonRouterConfig, ContinuityCommand, ContinuityEvent, Entity, ModeTransferType,
};
use greenlight_kodo::state::{KodoEngine, KodoInput, Screen};

fn live_pair() -> (GuestSubsystems, KodoEngine) {
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let engine = KodoEngine::new_live();
    subsys.on_continuity_connected();
    subsys.outbox_continuity.clear();
    (subsys, engine)
}

fn drain_continuity(subsys: &mut GuestSubsystems) -> Vec<ContinuityCommand> {
    subsys.outbox_continuity.drain(..).collect()
}

fn session_event(
    connected: bool,
    device_name: Option<&str>,
    wireless: bool,
    bt_mac: Option<&str>,
    session_id: u64,
) -> ContinuityEvent {
    ContinuityEvent::SessionState {
        connected,
        device_name: device_name.map(str::to_string),
        wireless,
        peer_ip: None,
        bt_mac: bt_mac.map(str::to_string),
        session_id,
    }
}

#[test]
fn dying_session_inflight_connect_after_local_teardown_is_ignored_and_newer_session_supersedes() {
    let (mut subsys, mut engine) = live_pair();

    // 1. Phone A connects on session_id=1 and takes foreground CarPlay.
    subsys.on_continuity_event(
        session_event(true, Some("Phone A"), true, Some("AA:BB:CC:DD:EE:01"), 1),
        1_000,
        &mut engine,
        1.0,
    );
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Controller, Entity::Controller, false),
        },
        1_050,
        &mut engine,
        1.05,
    );
    assert!(subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), Some(1));
    assert_eq!(subsys.latest_seen_session_id(), Some(1));
    assert_eq!(subsys.tearing_down_session_id(), None);
    subsys.outbox_continuity.clear();

    // 2. User triggers 2-phone hot-swap to Phone B -> force_local_carplay_teardown() marks
    //    tearing_down_session_id = Some(1) and arms explicit target for Phone B.
    subsys.on_connect_carplay_session(
        ConnectCarPlayRequest {
            target_bt_mac: Some("AA:BB:CC:DD:EE:02".into()),
            target_device_name: Some("Phone B".into()),
            active_bt_mac_to_preempt: Some("AA:BB:CC:DD:EE:01".into()),
            force_local_teardown: true,
        },
        2_000,
        &mut engine,
        2.0,
    );
    assert!(!subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), None);
    assert_eq!(subsys.tearing_down_session_id(), Some(1));
    assert_eq!(subsys.latest_seen_session_id(), Some(1));
    assert_eq!(
        subsys.explicit_target_relation("AA:BB:CC:DD:EE:02", Some("Phone B")),
        PendingTargetState::MatchesDevice
    );
    subsys.outbox_continuity.clear();

    // 3. Dying session_id=1 in-flight SessionState(true) refresh arrives before cprxd finishes
    //    teardown -> MUST be ignored loudly without reconnecting, hijacking focus, or clobbering
    //    the armed Phone B explicit target!
    subsys.on_continuity_event(
        session_event(true, Some("Phone A"), true, Some("AA:BB:CC:DD:EE:01"), 1),
        2_080,
        &mut engine,
        2.08,
    );
    assert!(!subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), None);
    assert_eq!(subsys.tearing_down_session_id(), Some(1));
    assert_eq!(engine.frame().screen, Screen::Home);
    assert_eq!(
        subsys.explicit_target_relation("AA:BB:CC:DD:EE:02", Some("Phone B")),
        PendingTargetState::MatchesDevice
    );
    assert!(drain_continuity(&mut subsys).is_empty());

    // 4. Phone B connects on strictly newer session_id=2 -> immediately supersedes
    //    tearing_down_session_id=1 and attaches cleanly!
    subsys.on_continuity_event(
        session_event(true, Some("Phone B"), true, Some("AA:BB:CC:DD:EE:02"), 2),
        2_300,
        &mut engine,
        2.3,
    );
    assert!(subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), Some(2));
    assert_eq!(subsys.tearing_down_session_id(), None);
    assert_eq!(subsys.latest_seen_session_id(), Some(2));
    assert_eq!(
        *subsys.active_carplay_transport(),
        ActiveCarPlayTransport::Wireless {
            bt_mac: Some("AA:BB:CC:DD:EE:02".into()),
        }
    );

    // 5. Delayed SessionState(false, session_id=1) from already-superseded Phone A arrives while
    //    Phone B (session_id=2) is live -> MUST be ignored loudly without tearing down session 2!
    subsys.on_continuity_event(
        session_event(false, Some("Phone A"), true, Some("AA:BB:CC:DD:EE:01"), 1),
        2_400,
        &mut engine,
        2.4,
    );
    assert!(subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), Some(2));
    assert_eq!(subsys.latest_seen_session_id(), Some(2));
    assert_eq!(
        *subsys.active_carplay_transport(),
        ActiveCarPlayTransport::Wireless {
            bt_mac: Some("AA:BB:CC:DD:EE:02".into()),
        }
    );
}

#[test]
fn stale_dying_session_after_disconnect_or_pairing_preserves_policy_and_avoids_duplicate_disconnect()
 {
    let (mut subsys, mut engine) = live_pair();

    // Live session_id=3
    subsys.on_continuity_event(
        session_event(true, Some("Phone A"), true, Some("AA:BB:CC:DD:EE:01"), 3),
        1_000,
        &mut engine,
        1.0,
    );
    assert_eq!(subsys.active_session_id(), Some(3));
    subsys.outbox_continuity.clear();

    // User disconnects and immediately enters Bluetooth pairing mode (force_local_teardown=true).
    subsys.on_disconnect_carplay_session(
        Some("AA:BB:CC:DD:EE:01".into()),
        false,
        true,
        2_000,
        &mut engine,
        2.0,
    );
    assert_eq!(
        *subsys.reconnect_policy(),
        CarPlayReconnectPolicy::UserDisconnected
    );
    subsys.on_set_pairing_mode(true);
    subsys.outbox_continuity.clear();
    assert_eq!(subsys.tearing_down_session_id(), Some(3));
    assert_eq!(
        *subsys.reconnect_policy(),
        CarPlayReconnectPolicy::PairingWindow {
            restore_user_disconnected: true,
        }
    );
    assert!(subsys.is_bt_pairing_active());

    // Dying session_id=3 in-flight SessionState(true) arrives during pairing -> ignored loudly
    // BEFORE pairing rejection fires a redundant DisconnectSession or mutates policy!
    subsys.on_continuity_event(
        session_event(true, Some("Phone A"), true, Some("AA:BB:CC:DD:EE:01"), 3),
        2_050,
        &mut engine,
        2.05,
    );
    assert!(!subsys.modes.carplay_connected());
    assert!(drain_continuity(&mut subsys).is_empty());
    assert_eq!(subsys.tearing_down_session_id(), Some(3));
    assert_eq!(
        *subsys.reconnect_policy(),
        CarPlayReconnectPolicy::PairingWindow {
            restore_user_disconnected: true,
        }
    );

    // A genuinely new intruder session_id=4 arriving during pairing IS rejected once with
    // DisconnectSession and recorded as tearing_down_session_id=4, so its own in-flight refresh
    // does NOT fire a second DisconnectSession!
    subsys.on_continuity_event(
        session_event(true, Some("Intruder"), true, Some("AA:BB:CC:DD:EE:09"), 4),
        2_100,
        &mut engine,
        2.1,
    );
    let cmds = drain_continuity(&mut subsys);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, ContinuityCommand::DisconnectSession { .. }))
    );
    assert_eq!(subsys.tearing_down_session_id(), Some(4));
    assert_eq!(subsys.latest_seen_session_id(), Some(4));

    subsys.on_continuity_event(
        session_event(true, Some("Intruder"), true, Some("AA:BB:CC:DD:EE:09"), 4),
        2_150,
        &mut engine,
        2.15,
    );
    assert!(drain_continuity(&mut subsys).is_empty());

    // Delayed SessionState(false, session_id=3) from older session 3 is ignored while session 4
    // is still tearing down (must NOT prematurely clear tearing_down_session_id=4!).
    subsys.on_continuity_event(
        session_event(false, Some("Phone A"), true, None, 3),
        2_200,
        &mut engine,
        2.2,
    );
    assert_eq!(subsys.tearing_down_session_id(), Some(4));

    // Matching SessionState(false, session_id=4) clears tearing_down_session_id cleanly!
    subsys.on_continuity_event(
        session_event(false, Some("Intruder"), true, None, 4),
        2_250,
        &mut engine,
        2.25,
    );
    assert_eq!(subsys.tearing_down_session_id(), None);
    assert_eq!(subsys.latest_seen_session_id(), Some(4));

    // Once session_id=4 has completed SessionState(false), even after exiting pairing mode, a
    // reordered SessionState(true, session_id=4) can never resurrect the dead session!
    subsys.on_set_pairing_mode(false);
    subsys.outbox_continuity.clear();
    subsys.on_continuity_event(
        session_event(true, Some("Intruder"), true, Some("AA:BB:CC:DD:EE:09"), 4),
        2_300,
        &mut engine,
        2.3,
    );
    assert!(!subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), None);
    assert!(drain_continuity(&mut subsys).is_empty());
}

#[test]
fn session_id_classifies_duplicate_names_as_distinct_and_renamed_same_id_as_refresh() {
    let (mut subsys, mut engine) = live_pair();

    // 1. Phone 1 named "iPhone" with bt_mac=None connects on session_id=1.
    subsys.on_explicit_carplay_connect_requested();
    subsys.on_continuity_event(
        session_event(true, Some("iPhone"), true, None, 1),
        1_000,
        &mut engine,
        1.0,
    );
    assert!(subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), Some(1));
    assert!(subsys.is_pending_carplay_foreground());
    subsys.outbox_continuity.clear();

    // 2. Same session_id=1 emits a renamed display name AND late verified bt_mac ->
    //    authoritative SameSessionRefresh (preserves pending_foreground, zero Take Accessory!).
    subsys.on_continuity_event(
        session_event(
            true,
            Some("Alex's Renamed iPhone"),
            true,
            Some("11:22:33:44:55:66"),
            1,
        ),
        1_150,
        &mut engine,
        1.15,
    );
    assert_eq!(subsys.active_session_id(), Some(1));
    assert!(subsys.is_pending_carplay_foreground());
    assert_eq!(
        *subsys.active_carplay_transport(),
        ActiveCarPlayTransport::Wireless {
            bt_mac: Some("11:22:33:44:55:66".into()),
        }
    );
    assert!(drain_continuity(&mut subsys).is_empty());

    // 3. Another phone ALSO named "iPhone" with bt_mac=None replaces it directly on session_id=2 ->
    //    authoritative DistinctSession! Must replace active_session_id=2 and clear Phone 1's MAC.
    subsys.on_continuity_event(
        session_event(true, Some("iPhone"), true, None, 2),
        2_000,
        &mut engine,
        2.0,
    );
    assert!(subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), Some(2));
    assert_eq!(subsys.latest_seen_session_id(), Some(2));
    assert_eq!(
        *subsys.active_carplay_transport(),
        ActiveCarPlayTransport::Wireless { bt_mac: None }
    );
    let cmds = drain_continuity(&mut subsys);
    // Fresh DistinctSession triggers fresh night-mode synchronization.
    assert!(
        cmds.iter()
            .any(|c| matches!(c, ContinuityCommand::SetNightMode { .. }))
    );

    // 4. Stale session_id=1 refresh arriving after session_id=2 is live is ignored loudly!
    subsys.on_continuity_event(
        session_event(
            true,
            Some("Alex's Renamed iPhone"),
            true,
            Some("11:22:33:44:55:66"),
            1,
        ),
        2_050,
        &mut engine,
        2.05,
    );
    assert_eq!(subsys.active_session_id(), Some(2));
    assert_eq!(
        *subsys.active_carplay_transport(),
        ActiveCarPlayTransport::Wireless { bt_mac: None }
    );
}

#[test]
fn continuity_eof_resets_monotonic_session_ids_and_zero_id_rules_enforce_strict_abi() {
    let (mut subsys, mut engine) = live_pair();

    // Idle/no-session attach replay (`connected: false, session_id: 0`) is a clean no-op on a
    // freshly attached control.sock before any session has started.
    subsys.on_continuity_event(
        session_event(false, None, false, None, 0),
        500,
        &mut engine,
        0.5,
    );
    assert!(!subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), None);
    assert_eq!(subsys.latest_seen_session_id(), None);

    // Invalid `connected: true, session_id: 0` is rejected loudly (no legacy fallback!).
    subsys.on_continuity_event(
        session_event(true, Some("Invalid Peer"), true, None, 0),
        600,
        &mut engine,
        0.6,
    );
    assert!(!subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), None);
    assert_eq!(subsys.latest_seen_session_id(), None);

    // Advance monotonic counter to session_id=5 and enter local teardown via Forget Active.
    subsys.on_continuity_event(
        session_event(true, Some("Phone A"), true, Some("AA:BB:CC:DD:EE:01"), 5),
        1_000,
        &mut engine,
        1.0,
    );
    // Stray idle `session_id: 0` disconnect while session 5 is live is ignored loudly!
    subsys.on_continuity_event(
        session_event(false, None, false, None, 0),
        1_200,
        &mut engine,
        1.2,
    );
    assert!(subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), Some(5));

    subsys.on_forget_carplay_device(
        Some("AA:BB:CC:DD:EE:01".into()),
        None,
        ForgetCarPlayScope::ActiveSession,
        1_500,
        &mut engine,
        1.5,
    );
    assert_eq!(subsys.latest_seen_session_id(), Some(5));
    assert_eq!(subsys.tearing_down_session_id(), Some(5));

    // Control socket EOF (cprxd restarted!) resets active, latest_seen, and tearing_down IDs.
    subsys.on_continuity_disconnected(2_000, &mut engine, 2.0);
    assert_eq!(subsys.active_session_id(), None);
    assert_eq!(subsys.latest_seen_session_id(), None);
    assert_eq!(subsys.tearing_down_session_id(), None);

    // Restarted cprxd starts back at session_id=1 -> connects cleanly!
    subsys.on_continuity_connected();
    subsys.on_continuity_event(
        session_event(true, Some("Phone B"), true, Some("AA:BB:CC:DD:EE:02"), 1),
        2_500,
        &mut engine,
        2.5,
    );
    assert!(subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), Some(1));
    assert_eq!(subsys.latest_seen_session_id(), Some(1));
}

#[test]
fn same_phone_disconnect_free_reconnect_preserves_background_and_distinct_phone_foregrounds() {
    let (mut subsys, mut engine) = live_pair();
    let mac_a = "AA:BB:CC:DD:EE:01";
    let mac_b = "AA:BB:CC:DD:EE:02";

    // 1. Phone A connects on session_id=1 with live video and takes foreground CarPlay.
    engine.handle_input(KodoInput::CarPlayVideoReady(true), 0.9);
    subsys.on_continuity_event(
        session_event(true, Some("Phone A"), true, Some(mac_a), 1),
        1_000,
        &mut engine,
        1.0,
    );
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    assert_eq!(subsys.active_session_id(), Some(1));

    // 2. Driver intentionally backs out to FM Radio -> CarPlay is backgrounded.
    subsys.return_from_carplay(2_000, &mut engine, 2.0);
    engine.handle_input(KodoInput::GoScreen(Screen::Fm), 2.1);
    subsys.sync_local_screen_owner(Screen::Fm, 2_100, &mut engine, 2.1);
    assert_eq!(engine.frame().screen, Screen::Fm);
    assert!(subsys.is_carplay_backgrounded());
    subsys.outbox_continuity.clear();
    subsys.outbox_directives.clear();

    // 3. Phone A restarts its RTSP session directly on session_id=2 (no SessionState(false)):
    //    MUST advance active_session_id=2, re-sync SetNightMode + ChangeModes(Take Accessory),
    //    keep FM Radio focused with zero StopNativeUsbAudio, and preserve backgrounded intent!
    subsys.on_continuity_event(
        session_event(true, Some("Phone A"), true, Some(mac_a), 2),
        3_000,
        &mut engine,
        3.0,
    );
    assert!(subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), Some(2));
    assert_eq!(subsys.latest_seen_session_id(), Some(2));
    assert_eq!(engine.frame().screen, Screen::Fm);
    assert!(subsys.is_carplay_backgrounded());
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);
    assert!(
        !subsys
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio),
        "same-phone background epoch replace must not stop native audio"
    );
    let cmds = drain_continuity(&mut subsys);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, ContinuityCommand::SetNightMode { .. })),
        "same-phone epoch replace must re-sync SetNightMode: {cmds:?}"
    );
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            ContinuityCommand::ChangeModes { request }
                if request.screen.is_some_and(|s| {
                    s.transfer == ModeTransferType::Take && s.entity == Entity::Accessory
                })
        )),
        "same-phone background epoch replace must assert Take(Accessory) for new epoch: {cmds:?}"
    );

    // 4. Distinct Phone B (mac_b) replaces directly on session_id=3 -> auto-foregrounds cleanly!
    subsys.on_continuity_event(
        session_event(true, Some("Phone B"), true, Some(mac_b), 3),
        4_000,
        &mut engine,
        4.0,
    );
    assert_eq!(subsys.active_session_id(), Some(3));
    assert_eq!(subsys.latest_seen_session_id(), Some(3));
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    assert!(!subsys.is_carplay_backgrounded());
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);
    assert_eq!(
        *subsys.active_carplay_transport(),
        ActiveCarPlayTransport::Wireless {
            bt_mac: Some(mac_b.into()),
        }
    );

    // 5. While already foreground on Screen::CarPlay, a same-phone disconnect-free reconnect
    //    (mac_b, session_id=4) re-syncs SetNightMode + RequestKeyframe and stays foreground!
    subsys.outbox_continuity.clear();
    subsys.on_continuity_event(
        session_event(true, Some("Phone B"), true, Some(mac_b), 4),
        5_000,
        &mut engine,
        5.0,
    );
    assert_eq!(subsys.active_session_id(), Some(4));
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    assert!(!subsys.is_carplay_backgrounded());
    let fg_cmds = drain_continuity(&mut subsys);
    assert!(
        fg_cmds
            .iter()
            .any(|c| matches!(c, ContinuityCommand::SetNightMode { .. }))
    );
    assert!(fg_cmds.contains(&ContinuityCommand::RequestKeyframe));
}
