// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for CarPlay screen focus arbitration, Borrow/Unborrow, multi-phone targeting,
//! and pending first-IDR foreground holds.

use super::mode_snapshot;
use crate::subsystems::*;
use greenlight_carplay::{ButtonRouterConfig, ContinuityCommand, ContinuityEvent, Entity};
use greenlight_kodo::state::{HardKey, KodoAction, KodoEngine, KodoInput, Screen};
use mzd_protocol::CarKey;

#[test]
fn greenlight_73_explicit_back_out_blocks_status_replay_and_reconnect_steal() {
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Fresh boot: initial CarPlay arrival foregrounds CarPlay cleanly once first IDR binds.
    engine.handle_input(KodoInput::CarPlayVideoReady(true), 0.9);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut engine,
        1.0,
    );
    assert!(subsys.modes.carplay_connected());
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    assert!(!subsys.is_carplay_backgrounded());
    assert!(
        subsys
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio)
    );
    subsys.outbox_continuity.clear();
    subsys.outbox_directives.clear();

    // 2. User explicitly backs out of CarPlay (e.g. ReturnFromCarPlay -> Home) and opens FM Radio.
    subsys.return_from_carplay(2_000, &mut engine, 2.0);
    assert_eq!(engine.frame().screen, Screen::Home);
    assert!(subsys.is_carplay_backgrounded());
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);
    assert!(subsys.outbox_continuity.iter().any(|c| matches!(
        c,
        ContinuityCommand::ChangeModes { request }
            if request.screen.is_some_and(|s| s.entity == Entity::Accessory)
    )));
    engine.handle_input(KodoInput::GoScreen(Screen::Fm), 2.1);
    subsys.sync_local_screen_owner(Screen::Fm, 2_100, &mut engine, 2.1);
    assert_eq!(engine.frame().screen, Screen::Fm);
    subsys.outbox_continuity.clear();
    subsys.outbox_directives.clear();

    // 3. Stray status replay (duplicate SessionState + ModesChanged with permanent Controller)
    //    MUST NOT steal focus or stop native audio!
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        2_200,
        &mut engine,
        2.2,
    );
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Controller, Entity::Controller, false),
        },
        2_250,
        &mut engine,
        2.25,
    );
    assert_eq!(engine.frame().screen, Screen::Fm);
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);
    assert!(subsys.is_carplay_backgrounded());
    assert!(
        !subsys
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio),
        "stray status replay must never stop native audio"
    );
    // Inside 500 ms cooldown -> no redundant ChangeModes spam.
    assert!(subsys.outbox_continuity.is_empty());

    // 4. Transient drop + auto-reconnect of the same phone + renegotiation ModesChanged:
    //    MUST stay on FM Radio with zero audio stop, while CarPlay tile updates to Connected!
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        3_000,
        &mut engine,
        3.0,
    );
    assert!(!subsys.modes.carplay_connected());
    assert!(!engine.frame().carplay.live);
    assert_eq!(engine.frame().screen, Screen::Fm);
    assert!(subsys.is_carplay_backgrounded());

    subsys.outbox_continuity.clear();
    subsys.outbox_directives.clear();
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        3_500,
        &mut engine,
        3.5,
    );
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Controller, Entity::Controller, false),
        },
        3_550,
        &mut engine,
        3.55,
    );
    assert!(subsys.modes.carplay_connected());
    assert!(engine.frame().carplay.live);
    assert_eq!(engine.frame().screen, Screen::Fm);
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);
    assert!(subsys.is_carplay_backgrounded());
    assert!(
        !subsys
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio),
        "background auto-reconnect must never stop native USB audio"
    );
    assert!(subsys.outbox_continuity.iter().any(|c| matches!(
        c,
        ContinuityCommand::ChangeModes { request }
            if request.screen.is_some_and(|s| s.entity == Entity::Accessory)
    )));
}

#[test]
fn greenlight_73_explicit_back_out_survives_continuity_eof_and_reenters_on_focus_carplay() {
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    engine.handle_input(KodoInput::CarPlayVideoReady(true), 0.9);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut engine,
        1.0,
    );
    subsys.return_from_carplay(2_000, &mut engine, 2.0);
    engine.handle_input(KodoInput::GoScreen(Screen::Fm), 2.1);
    subsys.sync_local_screen_owner(Screen::Fm, 2_100, &mut engine, 2.1);

    // 5. Control socket EOF (cprxd restart) + unnamed SessionState(true) + video stream resume:
    //    still zero focus steal and zero native audio stop!
    subsys.on_continuity_disconnected(4_500, &mut engine, 4.5);
    assert!(!subsys.modes.carplay_connected());
    assert_eq!(engine.frame().screen, Screen::Fm);
    subsys.outbox_directives.clear();
    assert!(!subsys.on_video_stream_live(true, 5_000, &mut engine, 5.0));
    assert!(subsys.modes.carplay_connected());
    assert_eq!(engine.frame().screen, Screen::Fm);
    assert!(
        !subsys
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio)
    );
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: None,
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        5_100,
        &mut engine,
        5.1,
    );
    assert_eq!(engine.frame().screen, Screen::Fm);
    assert!(subsys.is_carplay_backgrounded());

    // 6. Explicit user re-entry (e.g. CarPlay Home tile or Favorites toggle) enters cleanly!
    subsys.outbox_continuity.clear();
    subsys.outbox_directives.clear();
    subsys.focus_carplay(None, 6_000, &mut engine, 6.0);
    assert!(!subsys.is_carplay_backgrounded());
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);
    assert!(
        subsys
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio)
    );
    assert!(subsys.outbox_continuity.iter().any(|c| matches!(
        c,
        ContinuityCommand::ChangeModes { request }
            if request.screen.is_some_and(|s| s.entity == Entity::Controller)
    )));
}

#[test]
fn greenlight_73_physical_home_favorites_oem_return_and_explicit_disconnect_all_suppress_steal() {
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // Connect Driver iPhone -> foreground CarPlay
    engine.handle_input(KodoInput::CarPlayVideoReady(true), 0.9);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut engine,
        1.0,
    );
    assert_eq!(engine.frame().screen, Screen::CarPlay);

    // (a0) StockMazda short-press Home inside CarPlay sends AC Home HID without leaking
    //      HardKey::Home to Kodo or exiting CarPlay.
    subsys.outbox_directives.clear();
    subsys.handle_button(CarKey::Home, true, 1_500, &mut engine, 1.5);
    assert!(
        !subsys
            .outbox_directives
            .contains(&DaemonDirective::ForwardToKodo(HardKey::Home)),
        "Home key-down inside CarPlay must not bypass ButtonRouter into Kodo"
    );
    subsys.handle_button(CarKey::Home, false, 1_600, &mut engine, 1.6);
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    assert!(
        subsys
            .outbox_directives
            .contains(&DaemonDirective::CarPlayHidHome { pressed: true })
    );
    assert!(!subsys.is_carplay_backgrounded());

    // (a) StockMazda Commander Home 600 ms long-press exits CarPlay -> Home, blocking reconnect steal
    subsys.handle_button(CarKey::Home, true, 2_000, &mut engine, 2.0);
    subsys.tick(2_650, &mut engine, 2.65);
    subsys.handle_button(CarKey::Home, false, 2_700, &mut engine, 2.7);
    assert_eq!(engine.frame().screen, Screen::Home);
    assert!(subsys.is_carplay_backgrounded());
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        3_000,
        &mut engine,
        3.0,
    );
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        3_500,
        &mut engine,
        3.5,
    );
    assert_eq!(engine.frame().screen, Screen::Home);
    assert!(engine.frame().carplay.live);

    // (b) Favorites toggle re-enters CarPlay, then toggles back out cleanly
    subsys.handle_button(CarKey::Favorites, true, 4_000, &mut engine, 4.0);
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    assert!(!subsys.is_carplay_backgrounded());
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);

    subsys.handle_button(CarKey::Favorites, true, 4_200, &mut engine, 4.2);
    assert_eq!(engine.frame().screen, Screen::Home);
    assert!(subsys.is_carplay_backgrounded());
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);

    // (c) Re-enter CarPlay, then user taps Mazda OEM Return icon inside CarPlay
    //     (ModesChanged permanent screen_owner = Accessory after focus grace expires)
    subsys.focus_carplay(None, 5_000, &mut engine, 5.0);
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    let after_grace_ms = 5_000 + CARPLAY_FOCUS_GRACE_MS + 100;
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Accessory, Entity::Accessory, false),
        },
        after_grace_ms,
        &mut engine,
        after_grace_ms as f64 / 1000.0,
    );
    assert_eq!(engine.frame().screen, Screen::Home);
    assert!(subsys.is_carplay_backgrounded());

    // Drop + reconnect after OEM Return icon must NOT hijack focus
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        after_grace_ms + 500,
        &mut engine,
        (after_grace_ms + 500) as f64 / 1000.0,
    );
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 3,
        },
        after_grace_ms + 1_000,
        &mut engine,
        (after_grace_ms + 1_000) as f64 / 1000.0,
    );
    assert_eq!(engine.frame().screen, Screen::Home);

    // (d) Explicit Disconnect -> same phone bounces back -> stays on Settings (no focus steal)
    subsys.focus_carplay(None, after_grace_ms + 2_000, &mut engine, 9.0);
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    subsys.on_disconnect_carplay_session(
        Some("AA:BB:CC:DD:EE:FF".into()),
        false,
        true,
        8_500,
        &mut engine,
        8.5,
    );
    engine.handle_input(KodoInput::GoScreen(Screen::Settings), 8.6);
    assert!(subsys.is_carplay_backgrounded());
    subsys.outbox_directives.clear();
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 4,
        },
        9_500,
        &mut engine,
        9.5,
    );
    assert_eq!(engine.frame().screen, Screen::Settings);
    assert!(engine.frame().carplay.live);
    assert!(
        !subsys
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio)
    );
}

#[test]
fn greenlight_73_borrow_unborrow_preserves_native_screen_and_background_intent() {
    use greenlight_carplay::{SpeechMode, SpeechState};

    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // Connect -> back out -> switch to FM Radio
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut engine,
        1.0,
    );
    subsys.return_from_carplay(2_000, &mut engine, 2.0);
    engine.handle_input(KodoInput::GoScreen(Screen::Fm), 2.1);
    subsys.sync_local_screen_owner(Screen::Fm, 2_100, &mut engine, 2.1);
    assert_eq!(engine.frame().screen, Screen::Fm);
    assert!(subsys.is_carplay_backgrounded());
    subsys.outbox_directives.clear();
    assert!(subsys.can_switch_main_audio());

    // 1. Siri transiently BORROWS Screen -> honors Borrow without clearing background intent
    //    and without stopping native USB audio permanently.
    let mut siri_borrow = mode_snapshot(Entity::Controller, Entity::Accessory, true);
    siri_borrow.speech = Some(SpeechState {
        entity: Entity::Controller,
        mode: SpeechMode::Speaking,
    });
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: siri_borrow,
        },
        3_000,
        &mut engine,
        3.0,
    );
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    assert!(!subsys.can_switch_main_audio());
    assert!(!subsys.take_carplay_media_request());
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);
    assert!(subsys.is_carplay_backgrounded());
    assert!(
        !subsys
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio)
    );

    // 2. Siri UNBORROWS Screen -> restores exact pre-borrow screen (Screen::Fm), keeping
    //    CarPlay backgrounded!
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Accessory, Entity::Accessory, false),
        },
        4_000,
        &mut engine,
        4.0,
    );
    assert_eq!(engine.frame().screen, Screen::Fm);
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);
    assert!(subsys.is_carplay_backgrounded());

    assert!(subsys.can_switch_main_audio());

    // 3. Incoming Phone Call borrows Screen, then session drops mid-call -> restores Screen::Fm
    //    and subsequent reconnect still does NOT steal focus!
    let mut call_borrow = mode_snapshot(Entity::Controller, Entity::Accessory, true);
    call_borrow.phone_call = Some(Entity::Controller);
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: call_borrow,
        },
        5_000,
        &mut engine,
        5.0,
    );
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    assert!(!subsys.can_switch_main_audio());
    assert!(!subsys.take_carplay_media_request());
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        5_500,
        &mut engine,
        5.5,
    );
    assert_eq!(engine.frame().screen, Screen::Fm);
    assert!(subsys.is_carplay_backgrounded());

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        6_000,
        &mut engine,
        6.0,
    );
    assert_eq!(engine.frame().screen, Screen::Fm);
    assert!(subsys.modes.carplay_connected());
}

#[test]
fn greenlight_73_distinct_device_or_explicit_connect_rearms_foreground_focus() {
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Driver iPhone connects, user backs out to Settings
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut engine,
        1.0,
    );
    subsys.return_from_carplay(2_000, &mut engine, 2.0);
    engine.handle_input(KodoInput::GoScreen(Screen::Settings), 2.1);
    subsys.sync_local_screen_owner(Screen::Settings, 2_100, &mut engine, 2.1);
    assert!(subsys.is_carplay_backgrounded());

    // 2. Driver iPhone disconnects and a distinct device ("Passenger iPhone") connects ->
    //    re-arms foreground focus, holds Settings crisp until first IDR, then sweeps into CarPlay!
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        3_000,
        &mut engine,
        3.0,
    );
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Passenger iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        3_500,
        &mut engine,
        3.5,
    );
    assert!(!subsys.is_carplay_backgrounded());
    assert!(subsys.is_pending_carplay_foreground());
    assert_eq!(engine.frame().screen, Screen::Settings);
    engine.handle_input(KodoInput::CarPlayVideoReady(true), 3.7);
    assert!(subsys.on_video_stream_live(true, 3_700, &mut engine, 3.7));
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);

    // 3. Back out & disconnect Passenger iPhone, then explicitly request connecting it ->
    //    re-arms foreground focus so arrival enters CarPlay cleanly once first IDR arrives!
    subsys.on_disconnect_carplay_session(None, false, true, 4_000, &mut engine, 4.0);
    assert!(subsys.is_carplay_backgrounded());
    subsys.on_explicit_carplay_connect_requested();
    assert!(!subsys.is_carplay_backgrounded());
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Passenger iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 3,
        },
        4_500,
        &mut engine,
        4.5,
    );
    assert!(subsys.is_pending_carplay_foreground());
    engine.handle_input(KodoInput::CarPlayVideoReady(true), 4.7);
    assert!(subsys.on_video_stream_live(true, 4_700, &mut engine, 4.7));
    assert_eq!(engine.frame().screen, Screen::CarPlay);
}

#[test]
fn greenlight_73_reverse_gear_never_interrupted_and_preserves_background_intent() {
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // Connect -> back out -> FM Radio
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut engine,
        1.0,
    );
    subsys.return_from_carplay(2_000, &mut engine, 2.0);
    engine.handle_input(KodoInput::GoScreen(Screen::Fm), 2.1);
    subsys.sync_local_screen_owner(Screen::Fm, 2_100, &mut engine, 2.1);
    subsys.outbox_continuity.clear();

    // Engage Reverse while CarPlay is backgrounded -> no CarPlay Borrow needed
    subsys.on_reverse_changed(true, 3_000, &mut engine, 3.0);
    assert_eq!(engine.frame().screen, Screen::Reverse);
    assert!(subsys.outbox_continuity.is_empty());

    // CarPlay drops + reconnects + sends ModesChanged(Controller) during Reverse ->
    // MUST stay on Reverse!
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        3_200,
        &mut engine,
        3.2,
    );
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        3_400,
        &mut engine,
        3.4,
    );
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Controller, Entity::Controller, false),
        },
        3_450,
        &mut engine,
        3.45,
    );
    assert_eq!(engine.frame().screen, Screen::Reverse);

    // Disengage Reverse -> restores FM Radio cleanly (NOT CarPlay!) and flushes deferred
    // `Take(Accessory)` so `cprxd` stays synchronized after the Reverse-window reconnect (P2-1).
    subsys.outbox_continuity.clear();
    subsys.on_reverse_changed(false, 4_000, &mut engine, 4.0);
    assert_eq!(engine.frame().screen, Screen::Fm);
    assert!(subsys.is_carplay_backgrounded());
    assert!(subsys.modes.carplay_connected());
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);
    assert!(subsys.outbox_continuity.iter().any(|c| matches!(
        c,
        ContinuityCommand::ChangeModes { request }
            if request.screen.is_some_and(|s| s.entity == Entity::Accessory)
    )));
}

#[test]
fn greenlight_73_active_session_resumes_on_drop_and_pre_connect_native_screen_stays() {
    // Part A: User IS actively in CarPlay (never backed out) -> brief drop falls back to Home
    //         -> reconnect seamlessly resumes CarPlay once first IDR binds!
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    engine.handle_input(KodoInput::CarPlayVideoReady(true), 0.9);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut engine,
        1.0,
    );
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    assert!(!subsys.is_carplay_backgrounded());

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        2_000,
        &mut engine,
        2.0,
    );
    assert_eq!(engine.frame().screen, Screen::Home);
    assert!(!subsys.is_carplay_backgrounded());

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        2_500,
        &mut engine,
        2.5,
    );
    assert!(subsys.is_pending_carplay_foreground());
    engine.handle_input(KodoInput::CarPlayVideoReady(true), 2.7);
    assert!(subsys.on_video_stream_live(true, 2_700, &mut engine, 2.7));
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);

    // Part B: Fresh boot where user already opened Settings before CarPlay ever arrives ->
    //         SessionState(true) + handshake ModesChanged(Controller) stay in background!
    let mut engine2 = KodoEngine::new_live();
    let mut subsys2 = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    engine2.handle_input(KodoInput::GoScreen(Screen::Settings), 0.5);
    engine2.disarm_boot_auto_launch();

    subsys2.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        3_000,
        &mut engine2,
        3.0,
    );
    subsys2.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Controller, Entity::Controller, false),
        },
        3_050,
        &mut engine2,
        3.05,
    );
    assert_eq!(engine2.frame().screen, Screen::Settings);
    assert!(subsys2.modes.carplay_connected());
    assert!(engine2.frame().carplay.live);
    assert!(subsys2.is_carplay_backgrounded());
    assert!(
        !subsys2
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio)
    );
}

#[test]
fn greenlight_73_p1_1_back_out_during_active_call_keeps_native_routing_and_blocks_steal() {
    use greenlight_carplay::{SpeechMode, SpeechState};

    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Connect CarPlay and enter an active Phone Call (inserts BorrowReason::PhoneCall
    //    on ModeArbitrator's screen slot).
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut engine,
        1.0,
    );
    let mut call_snap = mode_snapshot(Entity::Controller, Entity::Controller, true);
    call_snap.phone_call = Some(Entity::Controller);
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: call_snap,
        },
        1_500,
        &mut engine,
        1.5,
    );
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);
    assert_eq!(subsys.modes.phone_call_owner(), Some(Entity::Controller));

    // 2. User explicitly backs out of CarPlay during the ongoing call (Kodo shows top-bar
    //    emerald mid-call timer on native UI) -> modes.screen_owner() MUST become Accessory!
    subsys.handle_button(CarKey::Favorites, true, 2_000, &mut engine, 2.0);
    assert_eq!(engine.frame().screen, Screen::Home);
    assert!(subsys.is_carplay_backgrounded());
    assert_eq!(
        subsys.modes.screen_owner(),
        Entity::Accessory,
        "backing out during active call must clear Controller PhoneCall screen borrow"
    );
    assert_eq!(
        subsys.modes.phone_call_owner(),
        Some(Entity::Controller),
        "phone call domain state remains active for mid-call timer"
    );

    // Navigate to FM Radio and verify Commander Home routes natively (never CarPlayHidHome!)
    engine.handle_input(KodoInput::GoScreen(Screen::Fm), 2.1);
    subsys.sync_local_screen_owner(Screen::Fm, 2_100, &mut engine, 2.1);
    subsys.outbox_directives.clear();
    subsys.handle_button(CarKey::Home, true, 2_200, &mut engine, 2.2);
    subsys.handle_button(CarKey::Home, false, 2_300, &mut engine, 2.3);
    assert!(
        !subsys
            .outbox_directives
            .contains(&DaemonDirective::CarPlayHidHome { pressed: true }),
        "Home press on native UI during active call must NOT leak AcHomePulse to CarPlay"
    );
    assert_eq!(engine.frame().screen, Screen::Home);

    // Move back to FM and verify replayed ModesChanged snapshots for the SAME ongoing call
    // (both screen_borrowed=false and screen_borrowed=true) do NOT steal focus!
    engine.handle_input(KodoInput::GoScreen(Screen::Fm), 2.4);
    subsys.sync_local_screen_owner(Screen::Fm, 2_400, &mut engine, 2.4);
    for (ts_ms, borrowed) in [(2_450_u64, false), (3_000_u64, true)] {
        let mut replay = mode_snapshot(Entity::Controller, Entity::Controller, borrowed);
        replay.phone_call = Some(Entity::Controller);
        subsys.on_continuity_event(
            ContinuityEvent::ModesChanged { snapshot: replay },
            ts_ms,
            &mut engine,
            ts_ms as f64 / 1000.0,
        );
        assert_eq!(
            engine.frame().screen,
            Screen::Fm,
            "ongoing backed-out call replay (borrowed={borrowed}) must not steal focus"
        );
        assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);
    }

    // 3. A FRESH Siri activation while backed out during the call IS honored transiently,
    //    and ending Siri restores Screen::Fm without re-stealing for the ongoing call!
    let mut siri_snap = mode_snapshot(Entity::Controller, Entity::Accessory, true);
    siri_snap.phone_call = Some(Entity::Controller);
    siri_snap.speech = Some(SpeechState {
        entity: Entity::Controller,
        mode: SpeechMode::Speaking,
    });
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: siri_snap,
        },
        3_500,
        &mut engine,
        3.5,
    );
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    let mut siri_end = mode_snapshot(Entity::Controller, Entity::Accessory, true);
    siri_end.phone_call = Some(Entity::Controller);
    siri_end.speech = None;
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged { snapshot: siri_end },
        4_000,
        &mut engine,
        4.0,
    );
    assert_eq!(engine.frame().screen, Screen::Fm);
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);

    // 4. Call finally ends -> a brand-new incoming call later DOES borrow Screen cleanly,
    //    and restores Screen::Fm on Unborrow.
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Accessory, Entity::Accessory, false),
        },
        4_500,
        &mut engine,
        4.5,
    );
    let mut new_call = mode_snapshot(Entity::Controller, Entity::Accessory, true);
    new_call.phone_call = Some(Entity::Controller);
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged { snapshot: new_call },
        5_000,
        &mut engine,
        5.0,
    );
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Accessory, Entity::Accessory, false),
        },
        5_500,
        &mut engine,
        5.5,
    );
    assert_eq!(engine.frame().screen, Screen::Fm);
}

#[test]
fn greenlight_73_p1_2_fresh_boot_home_knob_device_horizon_and_sleep_never_hijacked() {
    use greenlight_kodo::state::PairedDeviceUi;

    // (a) Fresh boot -> driver rotates Commander knob on Home to Stop 1 (FM tile, disarms
    //     boot_auto_launch_armed) -> CarPlay connects quietly in background with zero hijack!
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    engine.handle_input(KodoInput::CommanderRotate(1), 0.5);
    assert_eq!(engine.frame().screen, Screen::Home);
    assert_eq!(engine.frame().home_idx, 1);
    assert!(!engine.frame().boot_auto_launch_armed);

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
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
    assert_eq!(engine.frame().screen, Screen::Home);
    assert_eq!(engine.frame().home_idx, 1);
    assert!(engine.frame().carplay.live);
    assert!(subsys.is_carplay_backgrounded());
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);
    assert!(
        !subsys
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio),
        "fresh-boot CarPlay arrival while browsing Home carousel must not stop native audio"
    );

    // (b) Fresh boot -> driver opens Home Spatial Device Horizon -> CarPlay connects quietly
    //     without closing Device Horizon or hijacking focus!
    let mut engine2 = KodoEngine::new_live();
    let mut subsys2 = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    engine2.set_paired_devices(&[
        PairedDeviceUi::new("Driver iPhone", true, false),
        PairedDeviceUi::new("Passenger iPhone", false, false),
    ]);
    engine2.handle_input(KodoInput::KeyPress(HardKey::Down), 0.5);
    assert!(engine2.frame().pairing.horizon.is_device_horizon_open());
    assert!(!engine2.frame().boot_auto_launch_armed);

    subsys2.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut engine2,
        1.0,
    );
    assert_eq!(engine2.frame().screen, Screen::Home);
    assert!(engine2.frame().pairing.horizon.is_device_horizon_open());
    assert!(engine2.frame().carplay.live);
    assert!(
        !subsys2
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio)
    );

    // (c) Fresh boot in Stealth-Dark sleep (!awake) -> CarPlay connects quietly without
    //     waking or stealing screen!
    let mut engine3 = KodoEngine::new_live();
    let mut subsys3 = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    engine3.handle_input(KodoInput::WakeSleep { awake: false }, 0.5);
    assert!(!engine3.frame().awake);

    subsys3.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut engine3,
        1.0,
    );
    assert_eq!(engine3.frame().screen, Screen::Home);
    assert!(!engine3.frame().awake);
    assert!(engine3.frame().carplay.live);
    assert!(
        !subsys3
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio)
    );

    // (d) Active CarPlay drops involuntarily -> falls back to Home Stop 0 -> BEFORE reconnect,
    //     driver rotates knob to Stop 1 (FM) -> reconnect respects navigation (no focus steal)!
    let mut engine4 = KodoEngine::new_live();
    let mut subsys4 = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    engine4.handle_input(KodoInput::CarPlayVideoReady(true), 0.9);
    subsys4.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut engine4,
        1.0,
    );
    assert_eq!(engine4.frame().screen, Screen::CarPlay);
    subsys4.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        2_000,
        &mut engine4,
        2.0,
    );
    assert_eq!(engine4.frame().screen, Screen::Home);
    engine4.handle_input(KodoInput::CommanderRotate(1), 2.1);
    assert_eq!(engine4.frame().home_idx, 1);
    subsys4.outbox_directives.clear();

    subsys4.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        2_500,
        &mut engine4,
        2.5,
    );
    assert_eq!(engine4.frame().screen, Screen::Home);
    assert_eq!(engine4.frame().home_idx, 1);
    assert!(subsys4.is_carplay_backgrounded());
    assert!(
        !subsys4
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio)
    );
}

#[test]
fn wave10_targeted_explicit_connect_blocks_old_phone_hijack_and_foregrounds_target() {
    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    for i in 1..=60 {
        eng.step(1.0 / 60.0, i as f64 / 60.0);
    }
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Phone A ("Alexander’s iPhone") connects live in foreground.
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 0.9);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander\u{2019}s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut eng,
        1.0,
    );
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    // 2. User backs out to Home and taps Connect on Phone B ("iPhone").
    subsys.return_from_carplay(1_500, &mut eng, 1.5);
    assert_eq!(eng.frame().screen, Screen::Home);
    subsys.outbox_continuity.clear();
    subsys.on_connect_carplay_session(
        ConnectCarPlayRequest {
            target_bt_mac: Some("02:00:00:00:00:5E".into()),
            target_device_name: Some("iPhone".into()),
            active_bt_mac_to_preempt: Some("02:00:00:00:00:17".into()),
            force_local_teardown: true,
        },
        2_000,
        &mut eng,
        2.0,
    );
    assert_eq!(
        subsys.outbox_continuity.drain(..).collect::<Vec<_>>(),
        vec![
            ContinuityCommand::DisconnectSession {
                clear_bt_last: false,
                bt_mac: Some("02:00:00:00:00:17".into()),
            },
            ContinuityCommand::ConnectSession {
                bt_mac: Some("02:00:00:00:00:5E".into()),
            },
        ]
    );

    // 3. Old Phone A bounces back over mDNS -> MUST stay backgrounded (NEVER steal focus!)
    //    and keep explicit_connect armed for Phone B!
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander's iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        2_300,
        &mut eng,
        2.3,
    );
    assert_eq!(eng.frame().screen, Screen::Home);
    assert!(subsys.is_carplay_backgrounded());
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);

    // 4. Target Phone B ("iPhone") connects -> arms pending foreground until first IDR, then
    //    sweeps unbroken into CarPlay!
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 3,
        },
        3_200,
        &mut eng,
        3.2,
    );
    assert!(subsys.is_pending_carplay_foreground());
    assert_eq!(eng.frame().screen, Screen::Home);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 3.4);
    assert!(subsys.on_video_stream_live(true, 3_400, &mut eng, 3.4));
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);
}

#[test]
fn wave12_pending_carplay_foreground_holds_native_until_idr_and_routes_buttons() {
    // 1. SE cold connect on Settings: `SessionState(true)` + `ModesChanged(Controller)` while
    //    `!carplay_video_ready` keep Settings crisp at 1.0 alpha until `CarPlayVideoReady(true)`!
    let mut eng = KodoEngine::new_live();
    eng.step(0.5, 0.5);
    eng.step(0.5, 1.0);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), 1.1);
    subsys.on_explicit_carplay_connect_requested();
    subsys.outbox_continuity.clear();

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("iPhone SE".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_200,
        &mut eng,
        1.2,
    );
    assert!(subsys.is_pending_carplay_foreground());
    assert!(eng.is_pending_carplay_foreground());
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);
    assert!(
        subsys
            .outbox_continuity
            .contains(&ContinuityCommand::RequestKeyframe)
    );
    assert!(
        subsys
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio)
    );

    // Handshake ModesChanged(Controller) BEFORE first IDR MUST NOT flip UI prematurely!
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Controller, Entity::Controller, false),
        },
        1_350,
        &mut eng,
        1.35,
    );
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert!(subsys.is_pending_carplay_foreground());

    // First real H.264 IDR arrives -> ONE unbroken transition straight to Screen::CarPlay with
    // ZERO duplicate KodoAction::FocusCarPlay!
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 1.7);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(eng.frame().carplay.enter_from, Some(Screen::Settings));
    assert_eq!(eng.drain_actions().count(), 0);
    assert!(subsys.on_video_stream_live(true, 1_700, &mut eng, 1.7));
    assert!(!subsys.is_pending_carplay_foreground());
    assert!(!eng.is_pending_carplay_foreground());

    // 2. Physical Back key pressed while pending_carplay_foreground is armed MUST route to Kodo
    //    (NOT invisible CarPlay HID!) and cleanly background CarPlay (`Take(Accessory)`).
    let mut eng2 = KodoEngine::new_live();
    eng2.step(0.5, 0.5);
    eng2.step(0.5, 1.0);
    let mut subsys2 = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    eng2.handle_input(KodoInput::GoScreen(Screen::Settings), 1.1);
    subsys2.on_explicit_carplay_connect_requested();
    subsys2.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("iPhone SE".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_200,
        &mut eng2,
        1.2,
    );
    assert!(subsys2.is_pending_carplay_foreground());
    subsys2.outbox_directives.clear();
    subsys2.outbox_continuity.clear();

    subsys2.handle_button(CarKey::Back, true, 1_300, &mut eng2, 1.3);
    assert!(!subsys2.is_pending_carplay_foreground());
    assert!(!eng2.is_pending_carplay_foreground());
    assert!(subsys2.is_carplay_backgrounded());
    assert_eq!(subsys2.modes.screen_owner(), Entity::Accessory);
    assert!(
        subsys2
            .outbox_directives
            .contains(&DaemonDirective::ForwardToKodo(HardKey::Back)),
        "Back key while native screen is still visible must route to Kodo, not invisible CarPlay HID"
    );
    assert!(
        !subsys2
            .outbox_directives
            .contains(&DaemonDirective::CarPlayHidBack { pressed: true })
    );
}

#[test]
fn wave12_pending_carplay_foreground_disarm_and_timeout() {
    // 3. Commander rotation on Home disarming engine.pending_carplay_foreground causes tick()
    //    to yield Entity::Accessory so CarPlay settles quietly in background.
    let mut eng3 = KodoEngine::new_live();
    eng3.step(0.5, 0.5);
    eng3.step(0.5, 1.0);
    let mut subsys3 = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys3.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("iPhone SE".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        2_000,
        &mut eng3,
        2.0,
    );
    assert!(subsys3.is_pending_carplay_foreground());
    eng3.handle_input(KodoInput::CommanderRotate(1), 2.1);
    assert!(!eng3.is_pending_carplay_foreground());
    subsys3.tick(2_120, &mut eng3, 2.12);
    assert!(!subsys3.is_pending_carplay_foreground());
    assert!(subsys3.is_carplay_backgrounded());
    assert_eq!(subsys3.modes.screen_owner(), Entity::Accessory);

    // 4. Safety timeout (`PENDING_CARPLAY_VIDEO_TIMEOUT_MS = 4000 ms`): if iOS never delivers
    //    an IDR frame, disarms cleanly and restores Entity::Accessory ownership!
    let mut eng4 = KodoEngine::new_live();
    eng4.step(0.5, 0.5);
    eng4.step(0.5, 1.0);
    let mut subsys4 = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys4.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Broken Stream iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        5_000,
        &mut eng4,
        5.0,
    );
    assert!(subsys4.is_pending_carplay_foreground());
    subsys4.tick(
        5_000 + PENDING_CARPLAY_VIDEO_TIMEOUT_MS - 10,
        &mut eng4,
        8.99,
    );
    assert!(subsys4.is_pending_carplay_foreground());
    subsys4.tick(5_000 + PENDING_CARPLAY_VIDEO_TIMEOUT_MS, &mut eng4, 9.0);
    assert!(!subsys4.is_pending_carplay_foreground());
    assert!(!eng4.is_pending_carplay_foreground());
    assert!(subsys4.is_carplay_backgrounded());
    assert_eq!(subsys4.modes.screen_owner(), Entity::Accessory);
    assert_eq!(eng4.frame().screen, Screen::Home);
}

#[test]
fn wave12_pending_carplay_foreground_race_triggers_and_cold_idr_abort() {
    // 5. Trigger A: CommanderRotate(1) disarms `engine.pending_carplay_foreground`, then
    //    first IDR arrives (`CarPlayVideoReady(true)` + `on_video_stream_live(true)`) BEFORE
    //    `subsys.tick()` runs -> MUST yield `Entity::Accessory` and background CarPlay!
    let mut eng5 = KodoEngine::new_live();
    eng5.step(0.5, 0.5);
    eng5.step(0.5, 1.0);
    let mut subsys5 = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys5.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("iPhone SE".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut eng5,
        1.0,
    );
    assert!(subsys5.is_pending_carplay_foreground());
    eng5.handle_input(KodoInput::CommanderRotate(1), 1.1);
    assert!(!eng5.is_pending_carplay_foreground());
    eng5.handle_input(KodoInput::CarPlayVideoReady(true), 1.2);
    assert!(!subsys5.on_video_stream_live(true, 1_200, &mut eng5, 1.2));
    assert!(!subsys5.is_pending_carplay_foreground());
    assert_eq!(eng5.frame().screen, Screen::Home);
    assert_eq!(eng5.frame().home_idx, 1);
    assert!(subsys5.is_carplay_backgrounded());
    assert_eq!(subsys5.modes.screen_owner(), Entity::Accessory);

    // 6. Trigger B: USB OS confirmation modal opens while pending_carplay_foreground is
    //    armed -> `CarPlayVideoReady(true)` blocks entering CarPlay and `on_video_stream_live`
    //    MUST yield `Entity::Accessory` instead of stranding `Controller` behind the modal!
    let mut eng6 = KodoEngine::new_live();
    eng6.step(0.5, 0.5);
    eng6.step(0.5, 1.0);
    eng6.set_system_lifecycle(greenlight_kodo::state::SystemLifecycleUiState::default());
    let mut subsys6 = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys6.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("iPhone SE".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut eng6,
        1.0,
    );
    assert!(subsys6.is_pending_carplay_foreground());
    let bundle = greenlight_kodo::state::UsbOsBundleUi::new("Greenlight", "2.1.0", "fp-p1-1", true);
    eng6.handle_input(KodoInput::UsbOsBundleChanged(Some(bundle)), 1.1);
    assert!(eng6.frame().confirm.active.is_some());
    eng6.handle_input(KodoInput::CarPlayVideoReady(true), 1.2);
    assert!(!subsys6.on_video_stream_live(true, 1_200, &mut eng6, 1.2));
    assert_eq!(eng6.frame().screen, Screen::Home);
    assert!(subsys6.is_carplay_backgrounded());
    assert_eq!(subsys6.modes.screen_owner(), Entity::Accessory);

    // 7. Trigger C: Handshake `ModesChanged(Controller)` arriving after `CommanderRotate(1)`
    //    and BEFORE `tick()` MUST yield `Entity::Accessory` instead of hijacking back!
    let mut eng7 = KodoEngine::new_live();
    eng7.step(0.5, 0.5);
    eng7.step(0.5, 1.0);
    let mut subsys7 = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys7.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("iPhone SE".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut eng7,
        1.0,
    );
    eng7.handle_input(KodoInput::CommanderRotate(1), 1.1);
    subsys7.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Controller, Entity::Controller, false),
        },
        1_150,
        &mut eng7,
        1.15,
    );
    assert_eq!(eng7.frame().screen, Screen::Home);
    assert_eq!(eng7.frame().home_idx, 1);
    assert!(subsys7.is_carplay_backgrounded());
    assert_eq!(subsys7.modes.screen_owner(), Entity::Accessory);

    // 8. Explicit `focus_carplay()` 4.0 s cold-IDR timeout emits `ReturnFromCarPlay`,
    //    preserving `Settings` AND restoring `CarPlayFocus::Backgrounded` + `Entity::Accessory`!
    let mut eng8 = KodoEngine::new_live();
    eng8.step(0.5, 0.5);
    eng8.step(0.5, 1.0);
    let mut subsys8 = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    eng8.handle_input(KodoInput::CarPlayVideoReady(true), 1.0);
    subsys8.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("iPhone SE".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut eng8,
        1.0,
    );
    subsys8.return_from_carplay(1_500, &mut eng8, 1.5);
    eng8.handle_input(KodoInput::GoScreen(Screen::Settings), 1.6);
    subsys8.sync_local_screen_owner(Screen::Settings, 1_600, &mut eng8, 1.6);
    eng8.handle_input(KodoInput::CarPlayVideoReady(false), 1.7);
    subsys8.focus_carplay(None, 2_000, &mut eng8, 2.0);
    assert_eq!(eng8.frame().screen, Screen::CarPlay);
    assert_eq!(subsys8.modes.screen_owner(), Entity::Controller);
    let _ = eng8.drain_actions().count();
    let mut t8 = 2.0;
    for _ in 0..250 {
        t8 += 1.0 / 60.0;
        eng8.step(1.0 / 60.0, t8);
    }
    assert_eq!(eng8.frame().screen, Screen::Settings);
    assert!(
        eng8.drain_actions()
            .any(|a| a == KodoAction::ReturnFromCarPlay),
        "4.0 s FocusCarPlay cold-IDR abort must emit ReturnFromCarPlay"
    );
    subsys8.return_from_carplay(6_200, &mut eng8, t8);
    assert_eq!(eng8.frame().screen, Screen::Settings);
    assert!(subsys8.is_carplay_backgrounded());
    assert_eq!(subsys8.modes.screen_owner(), Entity::Accessory);
}

#[test]
fn carplay_oem_return_icon_restores_stateful_target_and_preserves_critical_modal() {
    use greenlight_kodo::state::{HOME_STOP_CARPLAY, HOME_STOP_VEHICLE, VehicleTab};
    use mzd_protocol::{VehicleWarningsEvent, WARN_OIL_PRESSURE, WARN_SRC_0157};

    // 1. Starting on Vehicle -> Maintenance (Row 2 Scheduled), entering CarPlay, and tapping the
    //    CarPlay OEM return icon (Entity::Accessory yield) restores exact Vehicle -> Maintenance
    //    Row 2 + home_idx=3 (matching Long-Press Home 1:1 instead of jumping to Home Stop 0).
    let mut eng = KodoEngine::new_live();
    eng.step(0.5, 0.5);
    eng.step(0.5, 1.0);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    eng.handle_input(KodoInput::CarPlayVideoReady(true), 1.0);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut eng,
        1.0,
    );
    subsys.return_from_carplay(1_500, &mut eng, 1.5);
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), 1.6);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Maintenance);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.62);
    eng.handle_input(KodoInput::CommanderRotate(2), 1.64);
    assert_eq!(eng.frame().screen, Screen::Vehicle);
    assert_eq!(eng.frame().vehicle.maint_focus_row, 2);
    subsys.sync_local_screen_owner(Screen::Vehicle, 1_650, &mut eng, 1.65);

    subsys.focus_carplay(None, 2_000, &mut eng, 2.0);
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    let after_grace_ms = 2_000 + CARPLAY_FOCUS_GRACE_MS + 100;
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Accessory, Entity::Accessory, false),
        },
        after_grace_ms,
        &mut eng,
        after_grace_ms as f64 / 1000.0,
    );
    assert_eq!(eng.frame().screen, Screen::Vehicle);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Maintenance);
    assert_eq!(eng.frame().vehicle.maint_focus_row, 2);
    assert_eq!(eng.frame().home_idx, HOME_STOP_VEHICLE);
    assert!(subsys.is_carplay_backgrounded());
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);

    // 2. Starting on Home Stop 3 (Vehicle), entering CarPlay, and exiting via OEM return icon
    //    or return_from_carplay() restores Home Stop 3 without scrolling back to Stop 0.
    eng.handle_input(KodoInput::GoScreen(Screen::Home), 7.0);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, HOME_STOP_VEHICLE);
    subsys.sync_local_screen_owner(Screen::Home, 7_050, &mut eng, 7.05);

    subsys.focus_carplay(None, 7_200, &mut eng, 7.2);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    let oem_ms = 7_200 + CARPLAY_FOCUS_GRACE_MS + 100;
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Accessory, Entity::Accessory, false),
        },
        oem_ms,
        &mut eng,
        oem_ms as f64 / 1000.0,
    );
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, HOME_STOP_VEHICLE);

    subsys.focus_carplay(None, oem_ms + 500, &mut eng, (oem_ms + 500) as f64 / 1000.0);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    subsys.return_from_carplay(oem_ms + 700, &mut eng, (oem_ms + 700) as f64 / 1000.0);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, HOME_STOP_VEHICLE);

    // 3. CriticalWarning modal open on top of Screen::CarPlay:
    //    - OEM yield exits to saved Home Stop 3 keeping CriticalWarning intact.
    //    - Involuntary disconnect exits to Home Stop 0 keeping CriticalWarning intact.
    subsys.focus_carplay(
        None,
        oem_ms + 1_000,
        &mut eng,
        (oem_ms + 1_000) as f64 / 1000.0,
    );
    eng.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157,
            warning_bits_lo: WARN_OIL_PRESSURE,
            ..Default::default()
        }),
        (oem_ms + 1_100) as f64 / 1000.0,
    );
    assert!(eng.frame().confirm.active.is_some());
    let modal_oem_ms = oem_ms + 1_000 + CARPLAY_FOCUS_GRACE_MS + 100;
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Accessory, Entity::Accessory, false),
        },
        modal_oem_ms,
        &mut eng,
        modal_oem_ms as f64 / 1000.0,
    );
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, HOME_STOP_VEHICLE);
    assert!(
        eng.frame().confirm.active.is_some(),
        "CarPlay OEM yield must not cancel an active CriticalWarning modal"
    );

    subsys.focus_carplay(
        None,
        modal_oem_ms + 500,
        &mut eng,
        (modal_oem_ms + 500) as f64 / 1000.0,
    );
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        modal_oem_ms + 700,
        &mut eng,
        (modal_oem_ms + 700) as f64 / 1000.0,
    );
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, HOME_STOP_CARPLAY);
    assert!(
        eng.frame().confirm.active.is_some(),
        "CarPlay disconnect must not cancel an active CriticalWarning modal"
    );
}

#[test]
fn involuntary_carplay_drop_from_vehicle_lands_on_home_stop_0_and_resumes_on_reconnect() {
    use greenlight_kodo::state::{HOME_STOP_CARPLAY, VehicleTab};

    let mut eng = KodoEngine::new_live();
    eng.step(0.5, 0.5);
    eng.step(0.5, 1.0);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // Connect -> back out -> enter Screen::Vehicle (Maintenance), then re-enter CarPlay.
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 1.0);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut eng,
        1.0,
    );
    subsys.return_from_carplay(1_500, &mut eng, 1.5);
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), 1.6);
    assert_eq!(eng.frame().vehicle.tab, VehicleTab::Maintenance);
    subsys.sync_local_screen_owner(Screen::Vehicle, 1_650, &mut eng, 1.65);

    subsys.focus_carplay(None, 2_000, &mut eng, 2.0);
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    // Involuntary drop while active in CarPlay MUST land on Home Stop 0 so live reconnect status
    // is shown and can_resume_dropped_active automatically resumes Screen::CarPlay on reconnect!
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        2_500,
        &mut eng,
        2.5,
    );
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, HOME_STOP_CARPLAY);
    assert!(!subsys.is_carplay_backgrounded());

    // Phone reconnects + first IDR arrives -> automatically resumes Screen::CarPlay!
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 3.0);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        3_100,
        &mut eng,
        3.1,
    );
    assert_eq!(
        eng.frame().screen,
        Screen::CarPlay,
        "involuntary drop reconnect must automatically resume Screen::CarPlay"
    );
    assert!(!subsys.is_carplay_backgrounded());
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);
}

fn has_controller_screen_take(cmds: &[ContinuityCommand]) -> bool {
    cmds.iter().any(|c| {
        matches!(
            c,
            ContinuityCommand::ChangeModes { request }
                if request.screen.is_some_and(|s| {
                    s.transfer == greenlight_carplay::ModeTransferType::Take
                        && s.entity == Entity::Controller
                })
        )
    })
}

fn has_accessory_screen_take(cmds: &[ContinuityCommand]) -> bool {
    cmds.iter().any(|c| {
        matches!(
            c,
            ContinuityCommand::ChangeModes { request }
                if request.screen.is_some_and(|s| {
                    s.transfer == greenlight_carplay::ModeTransferType::Take
                        && s.entity == Entity::Accessory
                })
        )
    })
}

#[test]
fn first_time_pair_session_identity_refresh_keeps_pending_foreground_until_first_idr() {
    use greenlight_kodo::state::{PairedDeviceUi, StackStr};

    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    eng.step(0.5, 0.5);
    eng.step(0.5, 1.0);
    let mac = "E4:53:41:B8:C2:05";
    eng.set_paired_devices_with_macs(
        &[PairedDeviceUi::new("Alexander's iPhone", true, false)],
        &[StackStr::from_str_trunc(mac)],
    );

    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.on_continuity_connected();
    subsys.outbox_continuity.clear();

    // 1. Fresh first-time pairing completes (`BtDeviceBonded` -> `on_new_phone_paired`).
    subsys.on_new_phone_paired(
        Some(mac.into()),
        Some("Alexander\u{2019}s iPhone".into()),
        true,
        32_240_000,
    );
    eng.on_new_bt_device_paired_with_mac(Some(mac), Some("Alexander\u{2019}s iPhone"));
    subsys.outbox_continuity.clear();

    // 2. SessionState #1 at SESSION_CONNECTED (32251.615s): bt_mac is still None before encrypted
    //    `disableBluetooth` runs; pending_foreground arms waiting for first IDR.
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander\u{2019}s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        32_251_615,
        &mut eng,
        32_251.615,
    );
    assert!(subsys.is_pending_carplay_foreground());
    assert!(eng.is_pending_carplay_foreground());
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);
    assert_eq!(subsys.active_wireless_bt_mac(), None);
    let cmds1: Vec<ContinuityCommand> = subsys.outbox_continuity.drain(..).collect();
    assert!(!has_accessory_screen_take(&cmds1));

    // 3. ModesChanged(screen=Controller) confirms Controller ownership before first IDR.
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Controller, Entity::Controller, false),
        },
        32_251_650,
        &mut eng,
        32_251.650,
    );
    assert!(subsys.is_pending_carplay_foreground());
    assert!(eng.is_pending_carplay_foreground());
    let cmds_m1: Vec<ContinuityCommand> = subsys.outbox_continuity.drain(..).collect();
    assert!(!has_accessory_screen_take(&cmds_m1));

    // 4. SessionState #2 (+201 ms later, BEFORE first IDR at 32251.907s) enriches verified bt_mac:
    //    must update identity/preferred primary WITHOUT wiping pending_foreground or emitting
    //    spurious fresh-connect commands or Take(Accessory).
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander\u{2019}s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some(mac.into()),
            session_id: 1,
        },
        32_251_816,
        &mut eng,
        32_251.816,
    );
    assert_eq!(subsys.active_wireless_bt_mac(), Some(mac));
    assert_eq!(eng.preferred_primary_mac(), Some(mac));
    assert!(eng.is_device_carplay_connected(0));
    assert!(subsys.is_pending_carplay_foreground());
    assert!(eng.is_pending_carplay_foreground());
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert!(
        subsys.outbox_continuity.is_empty(),
        "same-session identity refresh must not emit duplicate Continuity commands: {:?}",
        subsys.outbox_continuity
    );

    // 5. Follow-up ModesChanged (+7 ms later) and 60 Hz tick MUST NOT misinterpret refresh as
    //    user cancel or emit ChangeModes(Take Accessory)!
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Controller, Entity::Controller, false),
        },
        32_251_823,
        &mut eng,
        32_251.823,
    );
    subsys.tick(32_251_840, &mut eng, 32_251.840);
    assert!(subsys.is_pending_carplay_foreground());
    assert!(eng.is_pending_carplay_foreground());
    assert!(!subsys.is_carplay_backgrounded());
    let cmds_m2: Vec<ContinuityCommand> = subsys.outbox_continuity.drain(..).collect();
    assert!(
        !has_accessory_screen_take(&cmds_m2),
        "must not emit Take(Accessory) after SessionState bt_mac enrichment: {cmds_m2:?}"
    );

    // 6. First IDR arrives (32251.907s) -> clean automatic entry into Screen::CarPlay!
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 32_251.907);
    assert!(subsys.on_video_stream_live(true, 32_251_907, &mut eng, 32_251.907));
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(!subsys.is_pending_carplay_foreground());
    assert!(!eng.is_pending_carplay_foreground());
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);
    let cmds_final: Vec<ContinuityCommand> = subsys.outbox_continuity.drain(..).collect();
    assert!(!has_accessory_screen_take(&cmds_final));
}

#[test]
fn session_identity_refresh_monotonic_and_distinct_session_id_takeover() {
    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    eng.step(0.5, 0.5);
    eng.step(0.5, 1.0);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Monotonicity: once verified bt_mac is captured, a repeat SessionState with same session_id
    //    and bt_mac=None preserves the verified MAC and leaves focus intact.
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 1.0);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alex's iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some("02:00:00:00:00:AA".into()),
            session_id: 1,
        },
        1_000,
        &mut eng,
        1.0,
    );
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(subsys.active_wireless_bt_mac(), Some("02:00:00:00:00:AA"));
    subsys.outbox_continuity.clear();

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alex's iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_200,
        &mut eng,
        1.2,
    );
    assert_eq!(subsys.active_wireless_bt_mac(), Some("02:00:00:00:00:AA"));
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(subsys.outbox_continuity.is_empty());

    // 2. Duplicate-named phones ("iPhone" A = ..:AA, "iPhone" B = ..:BB):
    //    Explicit connect targets Phone B. Phone A bounces back with new session_id=2 -> rejected
    //    as WrongPhone even though display names are identical! Then Phone B replaces it directly
    //    with session_id=3 -> classified DistinctSession, matched by MAC, enters CarPlay!
    eng.handle_input(KodoInput::CarPlayVideoReady(false), 2.0);
    subsys.on_connect_carplay_session(
        ConnectCarPlayRequest {
            target_bt_mac: Some("02:00:00:00:00:BB".into()),
            target_device_name: Some("iPhone".into()),
            active_bt_mac_to_preempt: Some("02:00:00:00:00:AA".into()),
            force_local_teardown: true,
        },
        2_000,
        &mut eng,
        2.0,
    );
    subsys.outbox_continuity.clear();

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some("02:00:00:00:00:AA".into()),
            session_id: 2,
        },
        2_300,
        &mut eng,
        2.3,
    );
    assert_eq!(eng.frame().screen, Screen::Home);
    assert!(subsys.is_carplay_backgrounded());
    assert_eq!(subsys.active_wireless_bt_mac(), Some("02:00:00:00:00:AA"));

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some("02:00:00:00:00:BB".into()),
            session_id: 3,
        },
        2_700,
        &mut eng,
        2.7,
    );
    assert_eq!(subsys.active_wireless_bt_mac(), Some("02:00:00:00:00:BB"));
    assert!(subsys.is_pending_carplay_foreground());
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 2.9);
    assert!(subsys.on_video_stream_live(true, 2_900, &mut eng, 2.9));
    assert_eq!(eng.frame().screen, Screen::CarPlay);
}

#[test]
fn deferred_mac_proof_emits_take_controller_and_rejects_unsupported_wired_session() {
    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    eng.step(0.5, 0.5);
    eng.step(0.5, 1.0);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Renamed phone deferred MAC proof: target armed for ("..:CC", "Old BlueZ Name"),
    //    SessionState #1 arrives as ("Renamed CarPlay", bt_mac=None, session_id=1) -> sends
    //    Take(Accessory) and iOS ACKs ModesChanged(Accessory); SessionState #2 enriches
    //    bt_mac=Some("..:CC") with same session_id=1 -> proves identity, MUST emit
    //    ChangeModes(Take Controller) + RequestUi("") + RequestKeyframe (zero duplicate
    //    SetNightMode/SetOemIcons), resist stale ModesChanged(Accessory) within grace, and enter
    //    Screen::CarPlay on first IDR!
    subsys.on_connect_carplay_session(
        ConnectCarPlayRequest {
            target_bt_mac: Some("02:00:00:00:00:CC".into()),
            target_device_name: Some("Old BlueZ Name".into()),
            active_bt_mac_to_preempt: Some("02:00:00:00:00:BB".into()),
            force_local_teardown: false,
        },
        4_000,
        &mut eng,
        4.0,
    );
    subsys.outbox_continuity.clear();
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Renamed CarPlay".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        4_300,
        &mut eng,
        4.3,
    );
    assert!(subsys.is_carplay_backgrounded());
    assert!(!subsys.is_pending_carplay_foreground());
    let cmds_wrong: Vec<ContinuityCommand> = subsys.outbox_continuity.drain(..).collect();
    assert!(
        has_accessory_screen_take(&cmds_wrong),
        "SessionState #1 name mismatch must yield screen to Accessory: {cmds_wrong:?}"
    );

    // Intervening ModesChanged(Accessory) ACK from iOS confirms iOS yielded screen ownership.
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Accessory, Entity::Accessory, false),
        },
        4_400,
        &mut eng,
        4.4,
    );
    assert!(subsys.is_carplay_backgrounded());
    subsys.outbox_continuity.clear();
    subsys.outbox_directives.clear();

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Renamed CarPlay".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some("02:00:00:00:00:CC".into()),
            session_id: 1,
        },
        4_500,
        &mut eng,
        4.5,
    );
    assert_eq!(subsys.active_wireless_bt_mac(), Some("02:00:00:00:00:CC"));
    assert!(subsys.is_pending_carplay_foreground());
    assert!(eng.is_pending_carplay_foreground());
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);
    let cmds_reclaim: Vec<ContinuityCommand> = subsys.outbox_continuity.drain(..).collect();
    assert_eq!(
        cmds_reclaim.len(),
        3,
        "deferred MAC proof must emit exact [ChangeModes(Take Controller), RequestUi(\"\"), RequestKeyframe]: {cmds_reclaim:?}"
    );
    assert!(
        has_controller_screen_take(&cmds_reclaim[..1]),
        "deferred MAC proof must emit ChangeModes(Take Controller) first: {cmds_reclaim:?}"
    );
    assert_eq!(
        cmds_reclaim[1],
        ContinuityCommand::RequestUi { url: String::new() },
        "deferred MAC proof must emit empty RequestUi to wake iOS CarPlay screen: {cmds_reclaim:?}"
    );
    assert_eq!(
        cmds_reclaim[2],
        ContinuityCommand::RequestKeyframe,
        "deferred MAC proof must emit RequestKeyframe last: {cmds_reclaim:?}"
    );
    assert!(
        !cmds_reclaim
            .iter()
            .any(|c| matches!(c, ContinuityCommand::SetNightMode { .. })),
        "same-session deferred target promotion must not re-emit SetNightMode: {cmds_reclaim:?}"
    );
    assert!(
        !cmds_reclaim
            .iter()
            .any(|c| matches!(c, ContinuityCommand::SetOemIcons { .. })),
        "same-session deferred target promotion must not re-emit SetOemIcons: {cmds_reclaim:?}"
    );
    assert!(
        subsys
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio)
    );

    // Stale ModesChanged(Accessory) inside the 1.5 s focus grace must not bounce back to Home;
    // then iOS ACKs ModesChanged(Controller) and delivers first IDR -> Screen::CarPlay!
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Accessory, Entity::Accessory, false),
        },
        4_550,
        &mut eng,
        4.55,
    );
    assert!(subsys.is_pending_carplay_foreground());
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Controller, Entity::Controller, false),
        },
        4_600,
        &mut eng,
        4.6,
    );
    assert!(subsys.is_pending_carplay_foreground());
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 4.7);
    assert!(subsys.on_video_stream_live(true, 4_700, &mut eng, 4.7));
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    // 2. Unsupported SessionState(connected=true, wireless=false) fails loud and is ignored
    //    without clobbering the active wireless session or latest_session_id.
    subsys.return_from_carplay(5_000, &mut eng, 5.0);
    assert!(subsys.is_carplay_backgrounded());
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("USB Phone".into()),
            wireless: false,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        5_200,
        &mut eng,
        5.2,
    );
    assert_eq!(subsys.active_wireless_bt_mac(), Some("02:00:00:00:00:CC"));
    assert_eq!(subsys.latest_session_id(), 1);
    assert_eq!(eng.frame().screen, Screen::Home);
}

#[test]
fn session_id_ignores_stale_events_and_resets_across_disconnect_and_hello() {
    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    eng.step(0.5, 0.5);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.on_continuity_connected();
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 0.9);

    // 1. Live session with invalid session_id=0 is rejected loudly.
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Bad".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 0,
        },
        950,
        &mut eng,
        0.95,
    );
    assert!(!subsys.modes.carplay_connected());
    assert_eq!(subsys.latest_session_id(), 0);

    // 2. Session 1 connects, then Session 2 takes over directly (even with identical display name
    //    and bt_mac=None -> DistinctSession driven strictly by session_id, zero name-guessing!).
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some("02:00:00:00:00:AA".into()),
            session_id: 1,
        },
        1_000,
        &mut eng,
        1.0,
    );
    assert_eq!(subsys.latest_session_id(), 1);
    assert_eq!(subsys.active_wireless_bt_mac(), Some("02:00:00:00:00:AA"));

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        1_500,
        &mut eng,
        1.5,
    );
    assert_eq!(subsys.latest_session_id(), 2);
    assert_eq!(subsys.active_wireless_bt_mac(), None);
    assert!(subsys.modes.carplay_connected());

    // 3. Stale session_id=1 disconnect AND refresh are ignored without disturbing live session 2!
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: None,
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_600,
        &mut eng,
        1.6,
    );
    assert!(subsys.modes.carplay_connected());
    assert_eq!(subsys.latest_session_id(), 2);

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Old Phone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some("02:00:00:00:00:AA".into()),
            session_id: 1,
        },
        1_650,
        &mut eng,
        1.65,
    );
    assert_eq!(subsys.active_wireless_bt_mac(), None);
    assert_eq!(subsys.latest_session_id(), 2);

    // 4. Matching session_id=2 teardown succeeds; lagging connected=true for ended session_id=2
    //    is rejected as stale (never revives an ended session!).
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: None,
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        2_000,
        &mut eng,
        2.0,
    );
    assert!(!subsys.modes.carplay_connected());
    assert_eq!(subsys.latest_session_id(), 2);

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        2_050,
        &mut eng,
        2.05,
    );
    assert!(!subsys.modes.carplay_connected());

    // 5. ContinuityEvent::Hello resets latest_session_id to 0 so a restarted cprxd's session_id=1
    //    attaches cleanly; on_continuity_disconnected also resets latest_session_id to 0.
    subsys.on_continuity_event(
        ContinuityEvent::Hello {
            rx_version: "cprxd-0.4.9".into(),
            capabilities: vec![],
        },
        2_500,
        &mut eng,
        2.5,
    );
    assert_eq!(subsys.latest_session_id(), 0);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Restarted Phone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        2_600,
        &mut eng,
        2.6,
    );
    assert!(subsys.modes.carplay_connected());
    assert_eq!(subsys.latest_session_id(), 1);

    subsys.on_continuity_disconnected(3_000, &mut eng, 3.0);
    assert_eq!(subsys.latest_session_id(), 0);
    assert!(!subsys.modes.carplay_connected());
}

#[test]
fn same_session_identity_refresh_preserves_cancelled_quiesce_and_user_disconnected_policies() {
    use crate::subsystems::{CANCELLED_QUIESCE_AP_SETTLE_MS, CarPlayReconnectPolicy};
    use mzd_protocol::BluetoothDevice;

    let mac = "E4:53:41:B8:C2:05";
    let paired = [BluetoothDevice {
        address: mac.into(),
        name: "Alexander's iPhone".into(),
        connected: false,
        connecting: false,
    }];

    // 1. Cancelled-quiesce ACC wake race: SessionState #1 connected with bt_mac=None ->
    //    ShutdownRequested arms PendingCancelledQuiesceRecovery (target_bt_mac=None) without local
    //    teardown -> ACC wakes (audio_output_ready=true) -> in-flight SessionState #2 metadata
    //    refresh drains BEFORE SessionState(false)! Policy MUST stay armed (enriching target MAC)
    //    and fire ConnectSession(Some(mac)) after SessionState(false) + AP settle!
    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    eng.step(0.5, 0.5);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.on_continuity_connected();
    subsys.set_audio_output_ready(true);

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander\u{2019}s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut eng,
        1.0,
    );
    assert!(subsys.modes.carplay_connected());

    subsys.set_audio_output_ready(false);
    subsys.on_shutdown_carplay_disconnect_sent(true);
    assert_eq!(
        *subsys.reconnect_policy(),
        CarPlayReconnectPolicy::PendingCancelledQuiesceRecovery {
            target_bt_mac: None,
            awake_since_ms: None,
        }
    );

    // ACC quickly wakes before cprxd delivers SessionState(false), then dying session's in-flight
    // bt_mac refresh arrives.
    subsys.set_audio_output_ready(true);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander\u{2019}s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some(mac.into()),
            session_id: 1,
        },
        1_200,
        &mut eng,
        1.2,
    );
    assert_eq!(
        *subsys.reconnect_policy(),
        CarPlayReconnectPolicy::PendingCancelledQuiesceRecovery {
            target_bt_mac: Some(mac.into()),
            awake_since_ms: None,
        },
        "in-flight SameSessionRefresh must enrich target_bt_mac without disarming recovery"
    );

    // Now cprxd delivers SessionState(false) for the shutdown DisconnectSession.
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: Some("Alexander\u{2019}s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some(mac.into()),
            session_id: 1,
        },
        1_300,
        &mut eng,
        1.3,
    );
    subsys.outbox_continuity.clear();

    assert!(!subsys.tick_cancelled_quiesce_recovery(1_400, true, &eng, Some(&paired)));
    assert!(subsys.tick_cancelled_quiesce_recovery(
        1_400 + CANCELLED_QUIESCE_AP_SETTLE_MS,
        true,
        &eng,
        Some(&paired)
    ));
    assert_eq!(
        subsys.outbox_continuity.drain(..).collect::<Vec<_>>(),
        vec![ContinuityCommand::ConnectSession {
            bt_mac: Some(mac.into()),
        }]
    );
    assert_eq!(*subsys.reconnect_policy(), CarPlayReconnectPolicy::Auto);

    // 2. Async UserDisconnected teardown race: user disconnects without local teardown ->
    //    in-flight SameSessionRefresh arrives before SessionState(false) -> MUST preserve
    //    UserDisconnected!
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander\u{2019}s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        5_000,
        &mut eng,
        5.0,
    );
    subsys.on_disconnect_carplay_session(Some(mac.into()), false, false, 5_100, &mut eng, 5.1);
    assert_eq!(
        *subsys.reconnect_policy(),
        CarPlayReconnectPolicy::UserDisconnected
    );
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander\u{2019}s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some(mac.into()),
            session_id: 2,
        },
        5_150,
        &mut eng,
        5.15,
    );
    assert_eq!(
        *subsys.reconnect_policy(),
        CarPlayReconnectPolicy::UserDisconnected,
        "in-flight SameSessionRefresh during async user disconnect must not reset to Auto"
    );
}

#[test]
fn sync_local_screen_owner_carplay_reclaim_emits_request_ui_alongside_take_controller() {
    let mut eng = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    subsys.on_carplay_connected(true, 1_000, &mut eng, 1.0);
    subsys.sync_local_screen_owner(Screen::Home, 1_100, &mut eng, 1.1);
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Accessory, Entity::Accessory, false),
        },
        1_200,
        &mut eng,
        1.2,
    );
    subsys.outbox_continuity.clear();

    subsys.sync_local_screen_owner(Screen::CarPlay, 1_500, &mut eng, 1.5);
    let cmds: Vec<ContinuityCommand> = subsys.outbox_continuity.drain(..).collect();
    assert_eq!(
        cmds.len(),
        3,
        "sync_local_screen_owner(CarPlay) must emit exact [ChangeModes(Take Controller), RequestUi(\"\"), RequestKeyframe]: {cmds:?}"
    );
    assert!(has_controller_screen_take(&cmds[..1]));
    assert_eq!(cmds[1], ContinuityCommand::RequestUi { url: String::new() });
    assert_eq!(cmds[2], ContinuityCommand::RequestKeyframe);
}

#[test]
fn same_phone_session_replacement_preserves_backgrounded_and_clears_stale_state() {
    use super::base_route_guidance;
    use greenlight_carplay::{
        CallDirection, CallStatus, CarPlayCallState, CarPlayManeuverType, CarPlayRouteState,
        NmeaSentenceMask,
    };
    use mzd_protocol::{HalCommand, HudGuidanceSource};

    let mac_a = "02:00:00:00:00:AA";
    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    eng.step(0.5, 0.5);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.on_continuity_connected();
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 0.9);

    // 1. Connect Phone A (session_id=1), back out to FM Radio (CarPlayFocus::Backgrounded), and
    //    attach active call + HUD guidance + location streaming on the superseded session.
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some(mac_a.into()),
            session_id: 1,
        },
        1_000,
        &mut eng,
        1.0,
    );
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    subsys.return_from_carplay(1_100, &mut eng, 1.1);
    eng.handle_input(KodoInput::GoScreen(Screen::Fm), 1.2);
    subsys.sync_local_screen_owner(Screen::Fm, 1_200, &mut eng, 1.2);
    assert_eq!(eng.frame().screen, Screen::Fm);
    assert!(subsys.is_carplay_backgrounded());

    subsys.on_continuity_event(
        ContinuityEvent::CallState {
            call: CarPlayCallState {
                status: CallStatus::Active,
                call_uuid: Some("c1".into()),
                display_name: Some("Caller".into()),
                started_mono_ms: Some(1_250),
                direction: Some(CallDirection::Incoming),
                muted: false,
            },
        },
        1_250,
        &mut eng,
        1.25,
    );
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: base_route_guidance(CarPlayRouteState::Active, CarPlayManeuverType::Left),
        },
        1_300,
        &mut eng,
        1.3,
    );
    subsys.on_continuity_event(
        ContinuityEvent::LocationControl {
            active: true,
            mask: NmeaSentenceMask::all(),
        },
        1_350,
        &mut eng,
        1.35,
    );
    assert!(subsys.is_call_active());
    assert!(subsys.is_location_streaming());
    subsys.outbox_continuity.clear();
    subsys.outbox_hal.clear();
    subsys.outbox_directives.clear();

    // 2. Same phone reconnects disconnect-free (session_id 1 -> 2, same bt_mac):
    //    MUST clear superseded call/HUD/location state, re-send SetNightMode + Take(Accessory),
    //    keep Screen::Fm + Backgrounded (#73), and NOT emit StopNativeUsbAudio!
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some(mac_a.into()),
            session_id: 2,
        },
        2_000,
        &mut eng,
        2.0,
    );
    assert_eq!(eng.frame().screen, Screen::Fm);
    assert!(subsys.is_carplay_backgrounded());
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);
    assert!(!subsys.is_call_active());
    assert_eq!(eng.frame().volume.active_call_secs, None);
    assert!(!subsys.is_location_streaming());
    assert_eq!(subsys.latest_session_id(), 2);
    assert_eq!(subsys.last_carplay_bt_mac(), Some(mac_a));
    let cont_cmds: Vec<ContinuityCommand> = subsys.outbox_continuity.drain(..).collect();
    assert!(
        cont_cmds
            .iter()
            .any(|c| matches!(c, ContinuityCommand::SetNightMode { .. })),
        "replacement RTSP session must re-send SetNightMode: {cont_cmds:?}"
    );
    assert!(
        has_accessory_screen_take(&cont_cmds),
        "backgrounded same-phone replacement must emit Take(Accessory) for new RTSP session: {cont_cmds:?}"
    );
    assert!(
        !subsys
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio),
        "backgrounded same-phone replacement must never stop Native USB audio"
    );
    assert!(subsys.outbox_hal.iter().any(|c| matches!(
        c,
        HalCommand::ClearHud {
            source: HudGuidanceSource::Carplay
        }
    )));
}

#[test]
fn same_phone_borrow_replacement_restores_screen_and_nameless_mac_clears_stale_last_mac() {
    let mac_a = "02:00:00:00:00:AA";
    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    eng.step(0.5, 0.5);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.on_continuity_connected();
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 0.9);

    // 1. Connect Phone A, back out to FM Radio, then transiently borrow screen for a call.
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some(mac_a.into()),
            session_id: 1,
        },
        1_000,
        &mut eng,
        1.0,
    );
    subsys.return_from_carplay(1_100, &mut eng, 1.1);
    eng.handle_input(KodoInput::GoScreen(Screen::Fm), 1.2);
    subsys.sync_local_screen_owner(Screen::Fm, 1_200, &mut eng, 1.2);

    let mut call_borrow = mode_snapshot(Entity::Controller, Entity::Accessory, true);
    call_borrow.phone_call = Some(Entity::Controller);
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: call_borrow,
        },
        2_200,
        &mut eng,
        2.2,
    );
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(subsys.carplay_focus().is_borrowed_by_controller());
    subsys.outbox_continuity.clear();
    subsys.outbox_directives.clear();

    // 2. Same-phone disconnect-free replacement while BorrowedByController restores Screen::Fm
    //    and remains Backgrounded without stopping Native USB audio.
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some(mac_a.into()),
            session_id: 2,
        },
        2_500,
        &mut eng,
        2.5,
    );
    assert_eq!(eng.frame().screen, Screen::Fm);
    assert!(subsys.is_carplay_backgrounded());
    assert!(!subsys.carplay_focus().is_borrowed_by_controller());
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);
    assert!(
        !subsys
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio)
    );

    // 3. Same-name disconnect-free replacement with bt_mac=None clears stale last_bt_mac.
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 3,
        },
        3_000,
        &mut eng,
        3.0,
    );
    assert_eq!(subsys.active_wireless_bt_mac(), None);
    assert_eq!(subsys.last_carplay_bt_mac(), None);
}

#[test]
fn unexpected_hello_while_session_active_tears_down_before_epoch_reset() {
    use super::base_route_guidance;
    use crate::clock_sync::PhoneTimeUpdate;
    use greenlight_carplay::{
        CallDirection, CallStatus, CarPlayCallState, CarPlayManeuverType, CarPlayRouteState,
    };
    use mzd_protocol::{HalCommand, HudGuidanceSource};

    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    eng.step(0.5, 0.5);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.on_continuity_connected();
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 0.9);

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some("02:00:00:00:00:AA".into()),
            session_id: 3,
        },
        1_000,
        &mut eng,
        1.0,
    );
    subsys.on_continuity_event(
        ContinuityEvent::CallState {
            call: CarPlayCallState {
                status: CallStatus::Active,
                call_uuid: Some("c3".into()),
                display_name: Some("Caller".into()),
                started_mono_ms: Some(1_100),
                direction: Some(CallDirection::Incoming),
                muted: false,
            },
        },
        1_100,
        &mut eng,
        1.1,
    );
    subsys.on_continuity_event(
        ContinuityEvent::RouteGuidance {
            guidance: base_route_guidance(CarPlayRouteState::Active, CarPlayManeuverType::Right),
        },
        1_150,
        &mut eng,
        1.15,
    );
    assert!(subsys.modes.carplay_connected());
    assert!(subsys.is_call_active());
    subsys.outbox_hal.clear();
    let _ = subsys.drain_phone_time_updates().count();

    // Unexpected Hello without intervening disconnect tears down local session cleanly and resets epoch.
    subsys.on_continuity_event(
        ContinuityEvent::Hello {
            rx_version: "cprxd-0.4.9".into(),
            capabilities: vec![],
        },
        2_000,
        &mut eng,
        2.0,
    );
    assert!(!subsys.modes.carplay_connected());
    assert!(!subsys.is_call_active());
    assert_eq!(subsys.active_wireless_bt_mac(), None);
    assert_eq!(subsys.latest_session_id(), 0);
    assert!(subsys.outbox_hal.iter().any(|c| matches!(
        c,
        HalCommand::ClearHud {
            source: HudGuidanceSource::Carplay
        }
    )));
    assert!(
        subsys
            .drain_phone_time_updates()
            .any(|u| matches!(u, PhoneTimeUpdate::Disconnected))
    );

    // Fresh session_id=1 from the restarted cprxd attaches cleanly.
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        2_100,
        &mut eng,
        2.1,
    );
    assert!(subsys.modes.carplay_connected());
    assert_eq!(subsys.latest_session_id(), 1);
}
