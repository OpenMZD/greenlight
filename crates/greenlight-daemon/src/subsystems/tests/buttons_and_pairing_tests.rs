// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for physical Commander/SWC button routing, modal preemption, and BT pairing
//! radio coexistence.

use super::mode_snapshot;
use crate::subsystems::*;
use greenlight_carplay::{
    ButtonRouterConfig, CarPlayHidAction, CarPlayUiUrl, ContinuityCommand, ContinuityEvent, Entity,
    ModeStateSnapshot, ModeTransferType,
};
use greenlight_kodo::state::{
    AudioSource, HardKey, KodoAction, KodoEngine, KodoInput, PairedDeviceUi, Screen, StackStr,
};
use mzd_protocol::{CarKey, HalCommand};

#[test]
fn v1_silicon_p1_pairing_mode_blocks_bouncing_carplay_session_video_modes_and_wifi_coex() {
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Existing paired phone is live in CarPlay (SessionState + live video IDR)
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
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    subsys.outbox_continuity.clear();
    subsys.outbox_hal.clear();
    let _ = engine.drain_actions().count();

    // 2. Enter Pair New Phone: SetPairingMode(true) MUST precede DisconnectSession!
    subsys.on_set_pairing_mode(true);
    subsys.on_disconnect_carplay_session(
        Some("AA:BB:CC:DD:EE:FF".into()),
        false,
        true,
        2_000,
        &mut engine,
        2.0,
    );
    engine.disarm_boot_auto_launch();
    engine.set_pairing_state(true, 120.0, false, "Mazda Greenlight");
    assert!(subsys.is_bt_pairing_active());
    assert!(!subsys.modes.carplay_connected());
    assert_eq!(engine.frame().screen, Screen::Home);

    let cmds: Vec<ContinuityCommand> = subsys.outbox_continuity.drain(..).collect();
    assert_eq!(
        cmds.first(),
        Some(&ContinuityCommand::SetPairingMode { active: true }),
        "SetPairingMode(true) must precede DisconnectSession on wire"
    );
    assert!(matches!(
        cmds.get(1),
        Some(ContinuityCommand::DisconnectSession {
            clear_bt_last: false,
            bt_mac: Some(mac),
        }) if mac == "AA:BB:CC:DD:EE:FF"
    ));
    subsys.outbox_hal.clear();
    let _ = engine.drain_actions().count();

    // 3. Simulate +1.92 s already-paired phone bounce: SessionState, ModesChanged,
    //    RadioPriority(wifi=true), live video frames, and cprxd Hello reconnect!
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        3_920,
        &mut engine,
        3.92,
    );
    let mut bounce_modes = mode_snapshot(Entity::Controller, Entity::Controller, false);
    bounce_modes.main_audio_owner = Entity::Controller;
    bounce_modes.main_audio_permanent_owner = Entity::Controller;
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: bounce_modes,
        },
        3_930,
        &mut engine,
        3.93,
    );
    subsys.on_continuity_event(
        ContinuityEvent::RadioPriority {
            wifi_priority: true,
        },
        3_940,
        &mut engine,
        3.94,
    );
    assert!(!subsys.on_video_stream_live(true, 3_950, &mut engine, 3.95));
    subsys.on_continuity_event(
        ContinuityEvent::Hello {
            rx_version: "1.0".into(),
            capabilities: vec!["pairing_control".into()],
        },
        4_000,
        &mut engine,
        4.0,
    );

    assert!(subsys.is_bt_pairing_active());
    assert!(!subsys.modes.carplay_connected());
    assert_eq!(engine.frame().screen, Screen::Home);
    assert!(engine.frame().pairing.session.is_active());
    let kodo_actions: Vec<KodoAction> = engine.drain_actions().collect();
    assert!(
        !kodo_actions
            .iter()
            .any(|a| matches!(a, KodoAction::CancelBtPairing { .. })),
        "bouncing CarPlay reconnect must NEVER emit CancelBtPairing: {kodo_actions:?}"
    );
    assert!(
        !subsys.outbox_hal.iter().any(|c| matches!(
            c,
            HalCommand::SetRadioCoex {
                wifi_priority: true
            }
        )),
        "wifi_priority=true must be suppressed while BT pairing is active"
    );
    let bounce_cmds: Vec<ContinuityCommand> = subsys.outbox_continuity.drain(..).collect();
    assert!(
        bounce_cmds.contains(&ContinuityCommand::SetPairingMode { active: true }),
        "must re-assert SetPairingMode(true) on bounce and Hello"
    );
    assert!(
        bounce_cmds.contains(&ContinuityCommand::DisconnectSession {
            clear_bt_last: false,
            bt_mac: None,
        }),
        "must disconnect unwanted bouncing CarPlay session during BT pairing"
    );

    // 4. Close pairing window (e.g. new phone paired) -> new CarPlay session connects cleanly
    //    and sweeps unbroken into CarPlay once first IDR binds!
    subsys.on_set_pairing_mode(false);
    engine.set_pairing_state(false, 0.0, false, "Mazda Greenlight");
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("New iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        6_000,
        &mut engine,
        6.0,
    );
    assert!(!subsys.is_bt_pairing_active());
    assert!(subsys.modes.carplay_connected());
    assert!(subsys.is_pending_carplay_foreground());
    engine.handle_input(KodoInput::CarPlayVideoReady(true), 6.2);
    assert!(subsys.on_video_stream_live(true, 6_200, &mut engine, 6.2));
    assert_eq!(engine.frame().screen, Screen::CarPlay);
}

#[test]
fn usb_os_modal_over_carplay_routes_commander_to_kodo_and_preserves_carplay_audio() {
    let mut engine = KodoEngine::new_live();
    engine.set_system_lifecycle(greenlight_kodo::state::SystemLifecycleUiState::default());
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // Bring up active CarPlay foreground session + audio.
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
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);

    // Insert USB OS bundle while parked on CarPlay -> modal opens WITHOUT stealing CarPlay screen/audio!
    let bundle =
        greenlight_kodo::state::UsbOsBundleUi::new("Greenlight", "2.1.0", "fp-cp-usb", true);
    subsys.outbox_continuity.clear();
    subsys.outbox_directives.clear();
    engine.handle_input(KodoInput::UsbOsBundleChanged(Some(bundle)), 1.5);
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    assert!(engine.frame().confirm.active.is_some());
    assert!(subsys.outbox_continuity.is_empty());

    // Commander Home/Back/Push/Right MUST route directly to Kodo (NOT CarPlay AcHomePulse!).
    subsys.handle_button(CarKey::CommanderRight, true, 1_600, &mut engine, 1.6);
    subsys.handle_button(CarKey::Home, true, 1_700, &mut engine, 1.7);
    assert!(
        subsys
            .outbox_directives
            .contains(&DaemonDirective::ForwardToKodo(HardKey::Right))
    );
    assert!(
        subsys
            .outbox_directives
            .contains(&DaemonDirective::ForwardToKodo(HardKey::Home))
    );
    assert!(
        !subsys
            .outbox_directives
            .iter()
            .any(|d| matches!(d, DaemonDirective::CarPlayHidHome { .. }))
    );
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);
}

#[test]
fn pair_coex_1_defers_wifi_priority_during_pairing_and_flushes_on_close() {
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Enter BT pairing -> RadioPriority(true) MUST stay blocked (`PAIR_COEX_1`)!
    subsys.on_set_pairing_mode(true);
    subsys.outbox_hal.clear();
    subsys.outbox_continuity.clear();

    subsys.on_continuity_event(
        ContinuityEvent::RadioPriority {
            wifi_priority: true,
        },
        1_000,
        &mut engine,
        1.0,
    );
    assert!(
        subsys.outbox_hal.is_empty(),
        "RadioPriority(true) MUST NOT emit SetRadioCoex(true) while BT pairing is active"
    );

    // 2. If RadioPriority(false) arrives before pairing ends, deferred latch clears cleanly.
    subsys.on_continuity_event(
        ContinuityEvent::RadioPriority {
            wifi_priority: false,
        },
        1_100,
        &mut engine,
        1.1,
    );
    assert_eq!(
        subsys.outbox_hal.drain(..).collect::<Vec<_>>(),
        vec![HalCommand::SetRadioCoex {
            wifi_priority: false,
        }]
    );
    subsys.on_set_pairing_mode(false);
    assert!(
        subsys.outbox_hal.is_empty(),
        "closing pairing after RadioPriority(false) must not spuriously emit wifi_priority=true"
    );

    // 3. Race case: cprxd WifiCredentialsSent -> RadioPriority(true) arrives right before
    //    pairing closes -> stays suppressed during pairing, then flushes IMMEDIATELY when
    //    on_set_pairing_mode(false) runs!
    subsys.on_set_pairing_mode(true);
    subsys.outbox_hal.clear();
    subsys.outbox_continuity.clear();
    subsys.on_continuity_event(
        ContinuityEvent::RadioPriority {
            wifi_priority: true,
        },
        2_000,
        &mut engine,
        2.0,
    );
    assert!(subsys.outbox_hal.is_empty());

    subsys.on_set_pairing_mode(false);
    assert_eq!(
        subsys.outbox_hal.drain(..).collect::<Vec<_>>(),
        vec![HalCommand::SetRadioCoex {
            wifi_priority: true,
        }],
        "closing pairing must immediately flush deferred SetRadioCoex(wifi_priority=true)"
    );
    assert_eq!(
        subsys.outbox_continuity.drain(..).collect::<Vec<_>>(),
        vec![ContinuityCommand::SetPairingMode { active: false }]
    );

    // 4. Continuity disconnect clears any pending deferred latch.
    subsys.on_set_pairing_mode(true);
    subsys.outbox_hal.clear();
    subsys.on_continuity_event(
        ContinuityEvent::RadioPriority {
            wifi_priority: true,
        },
        3_000,
        &mut engine,
        3.0,
    );
    subsys.on_continuity_disconnected(3_100, &mut engine, 3.1);
    subsys.outbox_hal.clear();
    subsys.on_set_pairing_mode(false);
    assert!(subsys.outbox_hal.is_empty());
}

#[test]
fn walkup3_hold_home_on_greenlight_home_enters_and_stays_in_carplay_and_hold_returns_home() {
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. CarPlay connects live in foreground, then user backs out to Greenlight Home.
    engine.handle_input(KodoInput::CarPlayVideoReady(true), 0.9);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alex's iPhone".into()),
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
    assert!(matches!(
        subsys.carplay_focus(),
        CarPlayFocus::Foreground { .. }
    ));

    // Hold Home inside CarPlay for 600 ms -> cleanly exits to Greenlight Home (Backgrounded).
    subsys.outbox_directives.clear();
    subsys.handle_button(CarKey::Home, true, 2_000, &mut engine, 2.0);
    assert!(
        !subsys
            .outbox_directives
            .contains(&DaemonDirective::ForwardToKodo(HardKey::Home)),
        "Home key-down in CarPlay must not leak ForwardToKodo(Home)"
    );
    subsys.tick(2_600, &mut engine, 2.6);
    assert_eq!(engine.frame().screen, Screen::Home);
    assert!(matches!(
        subsys.carplay_focus(),
        CarPlayFocus::Backgrounded { .. }
    ));
    subsys.handle_button(CarKey::Home, false, 2_800, &mut engine, 2.8);
    assert_eq!(engine.frame().screen, Screen::Home);

    // 2. Walk-Up #3 bug repro: HOLD Home on Greenlight Home with background CarPlay!
    //    - Key-down at t=4000 MUST NOT leak HardKey::Home to Kodo (which used to jump into
    //      CarPlay at t=0 so ButtonRouter::tick(600) bounced back to Home!).
    //    - Tick at t=4600 MUST enter CarPlay smoothly and STAY in CarPlay!
    //    - Release at t=4900 MUST keep Screen::CarPlay!
    subsys.outbox_directives.clear();
    subsys.outbox_continuity.clear();
    subsys.handle_button(CarKey::Home, true, 4_000, &mut engine, 4.0);
    assert!(
        !subsys
            .outbox_directives
            .contains(&DaemonDirective::ForwardToKodo(HardKey::Home)),
        "Home key-down on Greenlight Home must be owned exclusively by ButtonRouter"
    );
    assert_eq!(
        engine.frame().screen,
        Screen::Home,
        "Home key-down must wait for hold/release rather than jumping prematurely"
    );

    subsys.tick(4_600, &mut engine, 4.6);
    assert_eq!(
        engine.frame().screen,
        Screen::CarPlay,
        "Holding Home on Greenlight Home for 600 ms must focus background CarPlay"
    );
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);
    assert!(matches!(
        subsys.carplay_focus(),
        CarPlayFocus::Foreground { entering_until_ms } if entering_until_ms == 4_600 + CARPLAY_FOCUS_GRACE_MS
    ));

    subsys.handle_button(CarKey::Home, false, 4_900, &mut engine, 4.9);
    subsys.tick(5_100, &mut engine, 5.1);
    assert_eq!(
        engine.frame().screen,
        Screen::CarPlay,
        "Releasing Home after 600 ms hold MUST STAY in CarPlay (zero ~1 s bounceback!)"
    );

    // 3. Stale pre-ACK ModesChanged(Accessory) arriving at +900 ms (within 1500 ms grace)
    //    MUST NOT bounce CarPlay back to Home!
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Accessory, Entity::Accessory, false),
        },
        5_500,
        &mut engine,
        5.5,
    );
    assert_eq!(
        engine.frame().screen,
        Screen::CarPlay,
        "stale pre-ACK ModesChanged(Accessory) within 1500 ms grace must not bounce back"
    );

    // 4. ModesChanged confirming permanent Controller clears grace immediately so a subsequent
    //    Mazda OEM Return icon (Accessory) responds right away!
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Controller, Entity::Controller, false),
        },
        5_600,
        &mut engine,
        5.6,
    );
    assert_eq!(
        subsys.carplay_focus(),
        CarPlayFocus::Foreground {
            entering_until_ms: 0
        }
    );
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Accessory, Entity::Accessory, false),
        },
        5_700,
        &mut engine,
        5.7,
    );
    assert_eq!(
        engine.frame().screen,
        Screen::Home,
        "OEM Return icon must exit CarPlay immediately once Controller ACK cleared grace"
    );
    assert!(matches!(
        subsys.carplay_focus(),
        CarPlayFocus::Backgrounded { .. }
    ));
}

#[test]
fn wave8_stateful_long_press_home_and_short_press_home_rules() {
    use greenlight_kodo::state::{
        HOME_STOP_CARPLAY, HOME_STOP_MAPS, HOME_STOP_SETTINGS, SettingCategoryId, SettingsZone,
    };

    let mut eng = KodoEngine::new_live();
    eng.step(0.5, 0.5);
    eng.step(0.5, 1.0);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Boot auto-launch into CarPlay -> long-press Home falls back cleanly to Home Stop 0.
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 0.9);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alex's iPhone".into()),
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
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);

    subsys.handle_button(CarKey::Home, true, 2_000, &mut eng, 2.0);
    subsys.tick(2_650, &mut eng, 2.65);
    subsys.handle_button(CarKey::Home, false, 2_700, &mut eng, 2.7);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, HOME_STOP_CARPLAY);
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);

    // 2. Navigate deep into Settings -> Display -> Pane -> Row 2, then long-press Home into
    //    CarPlay and long-press Home back: MUST restore exact Settings subpage/row verbatim!
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), 3.0);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Display),
        3.01,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), 3.02);
    eng.handle_input(KodoInput::CommanderRotate(2), 3.03);
    let saved_cat = eng.frame().set_cat_idx;
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);
    assert_eq!(eng.frame().set_row_idx, 2);

    subsys.handle_button(CarKey::Home, true, 4_000, &mut eng, 4.0);
    subsys.tick(4_650, &mut eng, 4.65);
    subsys.handle_button(CarKey::Home, false, 4_700, &mut eng, 4.7);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);

    // Long-press Home inside CarPlay -> returns verbatim to Settings -> Display -> Pane -> Row 2
    // with ZERO duplicate `KodoAction::ReturnFromCarPlay` and strictly 1 `ChangeModes` command!
    let _ = eng.drain_actions().count();
    subsys.outbox_continuity.clear();
    subsys.handle_button(CarKey::Home, true, 5_000, &mut eng, 5.0);
    subsys.tick(5_650, &mut eng, 5.65);
    subsys.handle_button(CarKey::Home, false, 5_700, &mut eng, 5.7);
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert_eq!(eng.frame().set_cat_idx, saved_cat);
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);
    assert_eq!(eng.frame().set_row_idx, 2);
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);
    assert_eq!(
        eng.drain_actions().count(),
        0,
        "ToggleReturnToNative must NOT push duplicate KodoAction::ReturnFromCarPlay"
    );
    let change_modes_count = subsys
        .outbox_continuity
        .iter()
        .filter(|c| matches!(c, ContinuityCommand::ChangeModes { .. }))
        .count();
    assert_eq!(
        change_modes_count, 1,
        "ToggleReturnToNative must emit strictly 1 ChangeModes command (got {change_modes_count})"
    );

    // 3. Short-press Home from Settings -> Home Stop 3 (Settings).
    subsys.handle_button(CarKey::Home, true, 6_000, &mut eng, 6.0);
    subsys.handle_button(CarKey::Home, false, 6_100, &mut eng, 6.1);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, HOME_STOP_SETTINGS);

    // 4. Short-press Home on Home Stop 3 (Settings) while CarPlay is live -> glides calmly
    //    to Home Stop 0 WITHOUT entering CarPlay!
    subsys.handle_button(CarKey::Home, true, 6_500, &mut eng, 6.5);
    subsys.handle_button(CarKey::Home, false, 6_600, &mut eng, 6.6);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, HOME_STOP_CARPLAY);
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);

    // 5. Short-press Home on Home Stop 0 (or Stop 2 Maps) while CarPlay is live -> jumps
    //    straight into CarPlay AND claims Controller screen ownership (zero focus fight!).
    eng.handle_input(KodoInput::CommanderRotate(2), 7.0);
    assert_eq!(eng.frame().home_idx, HOME_STOP_MAPS);
    subsys.handle_button(CarKey::Home, true, 7_100, &mut eng, 7.1);
    subsys.handle_button(CarKey::Home, false, 7_200, &mut eng, 7.2);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(
        subsys.modes.screen_owner(),
        Entity::Controller,
        "short-press Home -> CarPlay must sync Controller screen ownership cleanly"
    );

    // Long-press Home again returns verbatim to Home Stop 2 (Maps)!
    subsys.handle_button(CarKey::Home, true, 8_000, &mut eng, 8.0);
    subsys.tick(8_650, &mut eng, 8.65);
    subsys.handle_button(CarKey::Home, false, 8_700, &mut eng, 8.7);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, HOME_STOP_MAPS);
    assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);
}

#[test]
fn wave17a_modes_changed_syncs_main_audio_unlocking_carplay_swc_tracks_and_music_button() {
    let mut eng = KodoEngine::new_live();
    eng.step(0.5, 0.5);
    eng.step(0.5, 1.0);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Connect CarPlay + foreground it.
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
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(subsys.modes.main_audio_owner(), Entity::Accessory);
    subsys.outbox_continuity.clear();
    subsys.outbox_hal.clear();

    // 2. ModesChanged grants mainAudio to Controller -> unlocks SwcTrackNext/Prev + Music NowPlaying!
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: ModeStateSnapshot {
                carplay_connected: true,
                screen_owner: Entity::Controller,
                screen_permanent_owner: Entity::Controller,
                screen_borrowed: false,
                main_audio_owner: Entity::Controller,
                main_audio_permanent_owner: Entity::Controller,
                main_audio_borrowed: false,
                turn_by_turn: None,
                phone_call: None,
                speech: None,
                reverse_active: false,
            },
        },
        1_100,
        &mut eng,
        1.1,
    );
    assert_eq!(subsys.modes.main_audio_owner(), Entity::Controller);
    assert_eq!(
        subsys.modes.main_audio_permanent_owner(),
        Entity::Controller
    );
    subsys.outbox_continuity.clear();
    subsys.outbox_hal.clear();

    subsys.handle_button(CarKey::SwcTrackNext, true, 1_200, &mut eng, 1.2);
    subsys.handle_button(CarKey::SwcTrackPrev, true, 1_300, &mut eng, 1.3);
    subsys.handle_button(CarKey::Music, true, 1_400, &mut eng, 1.4);
    assert_eq!(
        subsys.outbox_continuity.iter().cloned().collect::<Vec<_>>(),
        vec![
            ContinuityCommand::SendHid {
                action: CarPlayHidAction::NextTrackPulse,
            },
            ContinuityCommand::SendHid {
                action: CarPlayHidAction::PrevTrackPulse,
            },
            ContinuityCommand::RequestUi {
                url: "nowplaying:".to_string(),
            },
        ]
    );
    assert!(
        subsys.outbox_hal.is_empty(),
        "CarPlay-owned mainAudio must not emit native SeekRadio"
    );

    // 3. During Reverse while CarPlay owns mainAudio, SwcTrackNext must NOT leak native FM SeekRadio!
    subsys.on_reverse_changed(true, 1_500, &mut eng, 1.5);
    subsys.outbox_continuity.clear();
    subsys.outbox_hal.clear();
    subsys.handle_button(CarKey::SwcTrackNext, true, 1_600, &mut eng, 1.6);
    assert!(
        subsys.outbox_hal.is_empty(),
        "Reverse lockout while CarPlay owns mainAudio must not seek native FM"
    );
    subsys.on_reverse_changed(false, 1_700, &mut eng, 1.7);

    // 4. ModesChanged returns mainAudio to Accessory -> SwcTrackNext seeks native FM ONLY when
    //    FM tuner is available and active (never spuriously on installed CMUs without FM!).
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: mode_snapshot(Entity::Controller, Entity::Controller, false),
        },
        1_800,
        &mut eng,
        1.8,
    );
    assert_eq!(subsys.modes.main_audio_owner(), Entity::Accessory);
    subsys.outbox_continuity.clear();
    subsys.outbox_hal.clear();
    subsys.handle_button(CarKey::SwcTrackNext, true, 1_850, &mut eng, 1.85);
    assert!(
        subsys.outbox_hal.is_empty(),
        "unavailable/inactive FM must not emit spurious SeekRadio"
    );

    eng.set_fm_tuner_available(true);
    subsys.set_native_fm_active(true);
    subsys.handle_button(CarKey::SwcTrackNext, true, 1_900, &mut eng, 1.9);
    assert_eq!(
        subsys.outbox_hal.iter().cloned().collect::<Vec<_>>(),
        vec![HalCommand::SeekRadio { up: true }]
    );
    assert!(subsys.outbox_continuity.is_empty());
}

#[test]
fn wave17a_native_fm_and_usb_swc_track_next_prev_routing() {
    use greenlight_kodo::state::{UsbDriveState, UsbTrack};

    let mut eng = KodoEngine::new_live();
    eng.step(0.5, 0.5);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // Verify logged-button allowlist covers steering-wheel & console mode keys without D-pad spam.
    for key in [
        CarKey::SwcVoice,
        CarKey::SwcTrackNext,
        CarKey::SwcTrackPrev,
        CarKey::SwcCallAnswer,
        CarKey::SwcCallHangup,
        CarKey::Music,
        CarKey::Nav,
        CarKey::Home,
        CarKey::Favorites,
    ] {
        assert!(is_logged_hard_button(key), "{key:?} should be logged");
    }
    for key in [
        CarKey::CommanderPush,
        CarKey::CommanderUp,
        CarKey::CommanderDown,
        CarKey::CommanderLeft,
        CarKey::CommanderRight,
    ] {
        assert!(!is_logged_hard_button(key), "{key:?} should not spam logs");
    }

    // 1a. Installed CMU (`fm_tuner_available == false`): SwcTrackNext/Prev must NOT emit SeekRadio
    //     on Home or even Screen::Fm (prevents spurious 'FM requires Live USB Try' flashes).
    eng.set_audio_source_silent(AudioSource::Fm);
    subsys.handle_button(CarKey::SwcTrackNext, true, 900, &mut eng, 0.9);
    subsys.handle_button(CarKey::SwcTrackPrev, true, 950, &mut eng, 0.95);
    assert!(subsys.outbox_hal.is_empty());

    // 1b. Live USB Try (`fm_tuner_available == true`) but FM inactive on Home (e.g. post-CarPlay
    //     disconnect): SwcTrackNext/Prev must still NOT emit SeekRadio.
    eng.set_fm_tuner_available(true);
    subsys.handle_button(CarKey::SwcTrackNext, true, 1_000, &mut eng, 1.0);
    subsys.handle_button(CarKey::SwcTrackPrev, true, 1_050, &mut eng, 1.05);
    assert!(subsys.outbox_hal.is_empty());

    // 1c. Native FM active (`fm_tuner_available == true` and tuned or on Screen::Fm): emits SeekRadio.
    subsys.set_native_fm_active(true);
    subsys.handle_button(CarKey::SwcTrackNext, true, 1_100, &mut eng, 1.1);
    subsys.handle_button(CarKey::SwcTrackPrev, true, 1_150, &mut eng, 1.15);
    assert_eq!(
        subsys.outbox_hal.iter().cloned().collect::<Vec<_>>(),
        vec![
            HalCommand::SeekRadio { up: true },
            HalCommand::SeekRadio { up: false },
        ]
    );
    subsys.outbox_hal.clear();

    // Screen::Fm itself also allows seeking when FM tuner is available (even before Tuned confirm).
    subsys.set_native_fm_active(false);
    eng.handle_input(KodoInput::GoScreen(Screen::Fm), 1.16);
    subsys.handle_button(CarKey::SwcTrackNext, true, 1_170, &mut eng, 1.17);
    assert_eq!(
        subsys.outbox_hal.iter().cloned().collect::<Vec<_>>(),
        vec![HalCommand::SeekRadio { up: true }]
    );
    subsys.outbox_hal.clear();
    eng.set_fm_tuner_available(false);
    subsys.handle_button(CarKey::SwcTrackNext, true, 1_190, &mut eng, 1.19);
    assert!(subsys.outbox_hal.is_empty());

    // 2. Native USB with empty library: cleanly no-op without panic or HAL seek.
    eng.set_audio_source_silent(AudioSource::Usb);
    eng.set_usb_tracks(UsbDriveState::MountedEmpty, &[]);
    let _ = eng.drain_actions().count();
    subsys.handle_button(CarKey::SwcTrackNext, true, 1_200, &mut eng, 1.2);
    assert!(subsys.outbox_hal.is_empty());
    assert_eq!(eng.drain_actions().count(), 0);

    // 3. Native USB with 3 tracks: SwcTrackNext/Prev wrap cleanly and queue UsbSelectTrack!
    let tracks = [
        UsbTrack::new(
            "Track One",
            "Artist A",
            "Album",
            "FLAC",
            180.0,
            0.0,
            0.5,
            120.0,
        ),
        UsbTrack::new(
            "Track Two",
            "Artist B",
            "Album",
            "FLAC",
            210.0,
            0.0,
            0.5,
            120.0,
        ),
        UsbTrack::new(
            "Track Three",
            "Artist C",
            "Album",
            "FLAC",
            240.0,
            0.0,
            0.5,
            120.0,
        ),
    ];
    eng.set_usb_tracks(UsbDriveState::Ready, &tracks);
    assert_eq!(eng.frame().audio.usb_idx, 0);
    let _ = eng.drain_actions().count();

    subsys.handle_button(CarKey::SwcTrackNext, true, 1_300, &mut eng, 1.3);
    assert_eq!(eng.frame().audio.usb_idx, 1);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::UsbSelectTrack(1)]
    );

    // Wrap backward 1 -> 0 -> 2.
    subsys.handle_button(CarKey::SwcTrackPrev, true, 1_400, &mut eng, 1.4);
    assert_eq!(eng.frame().audio.usb_idx, 0);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::UsbSelectTrack(0)]
    );

    subsys.handle_button(CarKey::SwcTrackPrev, true, 1_500, &mut eng, 1.5);
    assert_eq!(eng.frame().audio.usb_idx, 2);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::UsbSelectTrack(2)]
    );
    assert!(subsys.outbox_hal.is_empty());
}

#[test]
fn forget_unrelated_carplay_device_preserves_active_wireless_and_rejects_wired() {
    let mut eng = KodoEngine::new_live();
    eng.step(0.5, 0.5);
    eng.step(0.5, 1.0);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Active wireless CarPlay on Phone A (AA:AA) -> forget unrelated Phone B (BB:BB).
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
    assert!(subsys.modes.carplay_connected());
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(subsys.active_wireless_bt_mac(), Some("02:00:00:00:00:AA"));
    subsys.outbox_continuity.clear();

    subsys.on_forget_carplay_device(
        Some("02:00:00:00:00:BB".into()),
        None,
        ForgetCarPlayScope::Unrelated,
        1_500,
        &mut eng,
        1.5,
    );
    assert_eq!(
        subsys.outbox_continuity.drain(..).collect::<Vec<_>>(),
        vec![ContinuityCommand::ForgetDevice {
            bt_mac: Some("02:00:00:00:00:BB".into()),
            controller_id: None,
        }]
    );
    assert!(subsys.modes.carplay_connected());
    assert!(eng.frame().carplay.live);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(!subsys.is_carplay_backgrounded());
    assert_eq!(subsys.active_wireless_bt_mac(), Some("02:00:00:00:00:AA"));
    assert_eq!(*subsys.reconnect_policy(), CarPlayReconnectPolicy::Auto);

    // 2. Defense-in-depth: forgetting active wireless Phone A (even if passed Unrelated) tears down.
    subsys.on_forget_carplay_device(
        Some("02:00:00:00:00:aa".into()),
        None,
        ForgetCarPlayScope::Unrelated,
        2_000,
        &mut eng,
        2.0,
    );
    assert!(!subsys.modes.carplay_connected());
    assert!(!eng.frame().carplay.live);
    assert_eq!(subsys.active_wireless_bt_mac(), None);
    assert_eq!(
        *subsys.reconnect_policy(),
        CarPlayReconnectPolicy::UserDisconnected
    );
    assert!(subsys.outbox_continuity.iter().any(|c| matches!(
        c,
        ContinuityCommand::ForgetDevice {
            bt_mac: Some(m),
            controller_id: None,
        } if m.eq_ignore_ascii_case("02:00:00:00:00:AA")
    )));

    // 3. Unsupported wired SessionState(connected=true, wireless=false) fails loud and is ignored
    //    without attaching CarPlay or advancing latest_session_id.
    subsys.outbox_continuity.clear();
    eng.set_paired_devices_with_macs(
        &[PairedDeviceUi::new("Work USB iPhone", true, false)],
        &[StackStr::from_str_trunc("02:00:00:00:00:BB")],
    );
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 2.5);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Work USB iPhone".into()),
            wireless: false,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        2_600,
        &mut eng,
        2.6,
    );
    assert!(!subsys.modes.carplay_connected());
    assert!(!eng.frame().carplay.live);
    assert_eq!(subsys.latest_session_id(), 1);
    assert!(subsys.outbox_continuity.is_empty());
}

#[test]
fn forget_unrelated_device_preserves_mid_connect_handoff_and_quiesce_recovery() {
    let mut eng = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Phone A (AA:AA) is mid-connect post-bond -> forgetting unrelated Phone B (BB:BB)
    //    preserves Phone A's handoff shield, explicit target, and Auto reconnect policy!
    subsys.on_new_phone_paired(
        Some("02:00:00:00:00:AA".into()),
        Some("Alex's iPhone".into()),
        true,
        1_000,
    );
    assert!(subsys.is_pairing_handoff_active());
    assert_eq!(
        subsys.explicit_target_relation("02:00:00:00:00:AA", Some("Alex's iPhone")),
        PendingTargetState::MatchesDevice
    );
    subsys.outbox_continuity.clear();

    subsys.on_forget_carplay_device(
        Some("02:00:00:00:00:BB".into()),
        None,
        ForgetCarPlayScope::Unrelated,
        1_200,
        &mut eng,
        1.2,
    );
    assert!(subsys.is_pairing_handoff_active());
    assert_eq!(
        subsys.explicit_target_relation("02:00:00:00:00:AA", Some("Alex's iPhone")),
        PendingTargetState::MatchesDevice
    );
    assert_eq!(*subsys.reconnect_policy(), CarPlayReconnectPolicy::Auto);
    assert_eq!(
        subsys.outbox_continuity.drain(..).collect::<Vec<_>>(),
        vec![ContinuityCommand::ForgetDevice {
            bt_mac: Some("02:00:00:00:00:BB".into()),
            controller_id: None,
        }]
    );

    // 2. Forgetting the mid-connect Phone A itself cancels handoff, explicit target, and policy.
    subsys.on_forget_carplay_device(
        Some("02:00:00:00:00:AA".into()),
        None,
        ForgetCarPlayScope::PendingConnect,
        1_400,
        &mut eng,
        1.4,
    );
    assert!(!subsys.is_pairing_handoff_active());
    assert_eq!(
        subsys.explicit_target_relation("02:00:00:00:00:AA", Some("Alex's iPhone")),
        PendingTargetState::None
    );
    assert_eq!(
        *subsys.reconnect_policy(),
        CarPlayReconnectPolicy::UserDisconnected
    );

    // 3. PendingCancelledQuiesceRecovery targeting Phone A survives forgetting Phone B, but
    //    disarms cleanly when Phone A itself is forgotten.
    let mut policy = CarPlayReconnectPolicy::Auto;
    policy.on_shutdown_disconnect_sent(true, Some("02:00:00:00:00:AA".into()));
    policy.on_unrelated_device_forgotten("02:00:00:00:00:BB");
    assert!(matches!(
        policy,
        CarPlayReconnectPolicy::PendingCancelledQuiesceRecovery { .. }
    ));
    policy.on_unrelated_device_forgotten("02:00:00:00:00:aa");
    assert_eq!(policy, CarPlayReconnectPolicy::UserDisconnected);
}

#[test]
fn music_nav_and_plain_enter_carplay_preserve_request_ui_deeplink_in_one_press() {
    let mut eng = KodoEngine::new_live();
    eng.step(0.5, 0.5);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // Connect live CarPlay and grant mainAudio ownership to Controller.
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
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: ModeStateSnapshot {
                carplay_connected: true,
                screen_owner: Entity::Controller,
                screen_permanent_owner: Entity::Controller,
                screen_borrowed: false,
                main_audio_owner: Entity::Controller,
                main_audio_permanent_owner: Entity::Controller,
                main_audio_borrowed: false,
                turn_by_turn: None,
                phone_call: None,
                speech: None,
                reverse_active: false,
            },
        },
        1_100,
        &mut eng,
        1.1,
    );
    assert_eq!(subsys.modes.main_audio_owner(), Entity::Controller);

    let assert_enter_carplay_with_url =
        |subsys: &mut GuestSubsystems, eng: &KodoEngine, expected_url: &str| {
            let cmds: Vec<ContinuityCommand> = subsys.outbox_continuity.drain(..).collect();
            assert_eq!(eng.frame().screen, Screen::CarPlay);
            assert_eq!(subsys.modes.screen_owner(), Entity::Controller);
            assert_eq!(
                cmds.len(),
                3,
                "expected exact [ChangeModes(Take Controller), RequestUi, RequestKeyframe], got {cmds:?}"
            );
            assert!(
                matches!(
                    &cmds[0],
                    ContinuityCommand::ChangeModes { request }
                        if request.screen.is_some_and(|s| {
                            s.transfer == ModeTransferType::Take && s.entity == Entity::Controller
                        })
                ),
                "first command must take Screen for Controller, got {:?}",
                cmds[0]
            );
            assert_eq!(
                cmds[1],
                ContinuityCommand::RequestUi {
                    url: expected_url.to_string(),
                }
            );
            assert_eq!(cmds[2], ContinuityCommand::RequestKeyframe);
            assert!(
                subsys
                    .outbox_directives
                    .contains(&DaemonDirective::StopNativeUsbAudio)
            );
        };

    // 1. From Greenlight Home, Vehicle, and Settings, ONE physical CarKey::Music press enters
    //    CarPlay AND deep-links directly to "nowplaying:".
    for (idx, screen) in [Screen::Home, Screen::Vehicle, Screen::Settings]
        .into_iter()
        .enumerate()
    {
        let base_ms = 2_000 + (idx as u64) * 1_000;
        let base_s = base_ms as f64 / 1000.0;
        subsys.return_from_carplay(base_ms, &mut eng, base_s);
        if screen != Screen::Home {
            eng.handle_input(KodoInput::GoScreen(screen), base_s + 0.05);
            subsys.sync_local_screen_owner(screen, base_ms + 50, &mut eng, base_s + 0.05);
        }
        assert_eq!(eng.frame().screen, screen);
        assert_eq!(subsys.modes.screen_owner(), Entity::Accessory);
        subsys.outbox_continuity.clear();
        subsys.outbox_directives.clear();

        subsys.handle_button(CarKey::Music, true, base_ms + 200, &mut eng, base_s + 0.2);
        assert_enter_carplay_with_url(&mut subsys, &eng, "nowplaying:");
    }

    // 2. From Greenlight Settings, ONE physical CarKey::Nav press deep-links to "maps:".
    subsys.return_from_carplay(5_000, &mut eng, 5.0);
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), 5.05);
    subsys.sync_local_screen_owner(Screen::Settings, 5_050, &mut eng, 5.05);
    subsys.outbox_continuity.clear();
    subsys.outbox_directives.clear();
    subsys.handle_button(CarKey::Nav, true, 5_200, &mut eng, 5.2);
    assert_enter_carplay_with_url(&mut subsys, &eng, "maps:");

    // 3. Plain Home -> CarPlay entry still emits empty RequestUi { url: "" }.
    subsys.return_from_carplay(6_000, &mut eng, 6.0);
    subsys.outbox_continuity.clear();
    subsys.outbox_directives.clear();
    subsys.focus_carplay(None, 6_200, &mut eng, 6.2);
    assert_enter_carplay_with_url(&mut subsys, &eng, "");
}

#[test]
fn focus_carplay_explicit_deeplink_not_suppressed_by_same_ms_dedup_or_pending_foreground() {
    let mut eng = KodoEngine::new_live();
    eng.step(0.5, 0.5);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // 1. Pending foreground (connected, waiting on first IDR on Home) + Controller mainAudio:
    //    pressing CarKey::Music enters CarPlay with "nowplaying:" directly with zero Take(Accessory).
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
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: ModeStateSnapshot {
                carplay_connected: true,
                screen_owner: Entity::Controller,
                screen_permanent_owner: Entity::Controller,
                screen_borrowed: false,
                main_audio_owner: Entity::Controller,
                main_audio_permanent_owner: Entity::Controller,
                main_audio_borrowed: false,
                turn_by_turn: None,
                phone_call: None,
                speech: None,
                reverse_active: false,
            },
        },
        1_050,
        &mut eng,
        1.05,
    );
    assert!(subsys.is_pending_carplay_foreground());
    assert_eq!(eng.frame().screen, Screen::Home);
    subsys.outbox_continuity.clear();
    subsys.outbox_directives.clear();

    subsys.handle_button(CarKey::Music, true, 1_100, &mut eng, 1.1);
    assert!(!subsys.is_pending_carplay_foreground());
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    let pending_cmds: Vec<ContinuityCommand> = subsys.outbox_continuity.drain(..).collect();
    assert!(
        !pending_cmds.iter().any(|c| matches!(
            c,
            ContinuityCommand::ChangeModes { request }
                if request.screen.is_some_and(|s| s.entity == Entity::Accessory)
        )),
        "pending-foreground Music deep-link must not emit spurious Take(Accessory): {pending_cmds:?}"
    );
    assert!(pending_cmds.contains(&ContinuityCommand::RequestUi {
        url: "nowplaying:".to_string(),
    }));
    assert!(pending_cmds.contains(&ContinuityCommand::RequestKeyframe));

    // 2. Same-ms dedup suppresses duplicate plain focus_carplay(None) at identical now_ms,
    //    but NEVER suppresses explicit Some(NowPlaying) or Some(Maps) deep-links!
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 2.0);
    subsys.outbox_continuity.clear();
    subsys.focus_carplay(None, 2_000, &mut eng, 2.0);
    assert!(
        subsys
            .outbox_continuity
            .contains(&ContinuityCommand::RequestUi { url: String::new() })
    );
    subsys.outbox_continuity.clear();

    subsys.focus_carplay(None, 2_000, &mut eng, 2.0);
    assert!(
        subsys.outbox_continuity.is_empty(),
        "duplicate same-ms plain focus_carplay(None) must still be deduped"
    );

    subsys.focus_carplay(Some(CarPlayUiUrl::NowPlaying), 2_000, &mut eng, 2.0);
    assert!(
        subsys
            .outbox_continuity
            .contains(&ContinuityCommand::RequestUi {
                url: "nowplaying:".to_string(),
            }),
        "explicit Some(NowPlaying) must never be suppressed by same-ms dedup"
    );
    subsys.outbox_continuity.clear();

    subsys.focus_carplay(Some(CarPlayUiUrl::Maps), 2_000, &mut eng, 2.0);
    assert!(
        subsys
            .outbox_continuity
            .contains(&ContinuityCommand::RequestUi {
                url: "maps:".to_string(),
            }),
        "explicit Some(Maps) must never be suppressed by same-ms dedup"
    );
}

fn drain_evict_wifi_sta(subsys: &mut GuestSubsystems) -> Vec<[u8; 4]> {
    subsys
        .outbox_hal
        .drain(..)
        .filter_map(|c| match c {
            HalCommand::EvictWifiSta { ipv4 } => Some(ipv4),
            _ => None,
        })
        .collect()
}

fn session_state_ev(
    connected: bool,
    device_name: Option<&str>,
    peer_ip: Option<&str>,
    bt_mac: Option<&str>,
    session_id: u64,
) -> ContinuityEvent {
    ContinuityEvent::SessionState {
        connected,
        device_name: device_name.map(str::to_string),
        wireless: true,
        peer_ip: peer_ip.map(str::to_string),
        bt_mac: bt_mac.map(str::to_string),
        session_id,
    }
}

#[test]
fn wifi_sta_evict_on_abnormal_teardown_and_stalled_connect_retry() {
    let mut eng = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.on_continuity_connected();

    // 1. Abnormal teardown of an active wireless session evicts its targeted AP peer IPv4.
    subsys.on_continuity_event(
        session_state_ev(
            true,
            Some("Driver iPhone"),
            Some("192.168.100.103"),
            Some("02:00:00:00:00:AA"),
            1,
        ),
        1_000,
        &mut eng,
        1.0,
    );
    assert!(drain_evict_wifi_sta(&mut subsys).is_empty());

    subsys.on_continuity_event(
        session_state_ev(false, None, None, None, 1),
        20_000,
        &mut eng,
        20.0,
    );
    assert_eq!(
        drain_evict_wifi_sta(&mut subsys),
        vec![[192, 168, 100, 103]]
    );

    // 2. Immediate Connect retry within cooldown is suppressed; retry after cooldown evicts 0.0.0.0.
    let req = ConnectCarPlayRequest {
        target_bt_mac: Some("02:00:00:00:00:AA".into()),
        target_device_name: Some("Driver iPhone".into()),
        active_bt_mac_to_preempt: None,
        force_local_teardown: false,
    };
    subsys.on_connect_carplay_session(req.clone(), 23_000, &mut eng, 23.0);
    assert!(drain_evict_wifi_sta(&mut subsys).is_empty());

    subsys.on_connect_carplay_session(req, 20_000 + WIFI_STA_EVICT_COOLDOWN_MS, &mut eng, 30.0);
    assert_eq!(
        drain_evict_wifi_sta(&mut subsys),
        vec![WIFI_STA_EVICT_ALL_NON_SERVICE]
    );

    // 3. Abnormal teardown without usable AP peer_ip (e.g. None / sim IP) falls back to 0.0.0.0.
    subsys.on_continuity_event(
        session_state_ev(
            true,
            Some("Driver iPhone"),
            Some("192.0.2.10"),
            Some("02:00:00:00:00:AA"),
            2,
        ),
        35_000,
        &mut eng,
        35.0,
    );
    assert!(drain_evict_wifi_sta(&mut subsys).is_empty());
    subsys.on_continuity_event(
        session_state_ev(false, None, None, None, 2),
        45_000,
        &mut eng,
        45.0,
    );
    assert_eq!(
        drain_evict_wifi_sta(&mut subsys),
        vec![WIFI_STA_EVICT_ALL_NON_SERVICE]
    );
}

#[test]
fn wifi_sta_evict_suppressed_on_clean_disconnect_shutdown_switch_and_reverse() {
    let mut eng = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.on_continuity_connected();

    // 1. Clean user disconnect must not evict.
    subsys.on_continuity_event(
        session_state_ev(
            true,
            Some("Driver iPhone"),
            Some("192.168.100.104"),
            Some("02:00:00:00:00:AA"),
            1,
        ),
        10_000,
        &mut eng,
        10.0,
    );
    subsys.on_disconnect_carplay_session(
        Some("02:00:00:00:00:AA".into()),
        false,
        true,
        15_000,
        &mut eng,
        15.0,
    );
    subsys.on_continuity_event(
        session_state_ev(false, None, None, None, 1),
        15_100,
        &mut eng,
        15.1,
    );
    assert!(drain_evict_wifi_sta(&mut subsys).is_empty());

    // 2. Shutdown quiesce teardown must not evict.
    subsys.on_continuity_event(
        session_state_ev(
            true,
            Some("Driver iPhone"),
            Some("192.168.100.105"),
            Some("02:00:00:00:00:AA"),
            2,
        ),
        30_000,
        &mut eng,
        30.0,
    );
    subsys.on_shutdown_carplay_disconnect_sent(true);
    subsys.on_continuity_event(
        session_state_ev(false, None, None, None, 2),
        30_100,
        &mut eng,
        30.1,
    );
    assert!(drain_evict_wifi_sta(&mut subsys).is_empty());

    // 3. Active CarPlay 2-phone switch must not evict.
    subsys.on_continuity_event(
        session_state_ev(
            true,
            Some("Driver iPhone"),
            Some("192.168.100.106"),
            Some("02:00:00:00:00:AA"),
            3,
        ),
        50_000,
        &mut eng,
        50.0,
    );
    subsys.on_connect_carplay_session(
        ConnectCarPlayRequest {
            target_bt_mac: Some("02:00:00:00:00:BB".into()),
            target_device_name: Some("Passenger iPhone".into()),
            active_bt_mac_to_preempt: Some("02:00:00:00:00:AA".into()),
            force_local_teardown: true,
        },
        65_000,
        &mut eng,
        65.0,
    );
    assert!(drain_evict_wifi_sta(&mut subsys).is_empty());

    // 4. Reverse must block abnormal teardown eviction.
    subsys.on_continuity_event(
        session_state_ev(
            true,
            Some("Passenger iPhone"),
            Some("192.168.100.107"),
            Some("02:00:00:00:00:BB"),
            4,
        ),
        70_000,
        &mut eng,
        70.0,
    );
    subsys.on_reverse_changed(true, 80_000, &mut eng, 80.0);
    subsys.on_continuity_event(
        session_state_ev(false, None, None, None, 4),
        85_000,
        &mut eng,
        85.0,
    );
    assert!(drain_evict_wifi_sta(&mut subsys).is_empty());

    // 5. Kodo pairing UI active (`engine.frame().pairing.session.is_active()`) blocks both
    //    abnormal teardown eviction and explicit Connect retry eviction even before `SetPairingMode`.
    subsys.on_reverse_changed(false, 90_000, &mut eng, 90.0);
    subsys.on_continuity_event(
        session_state_ev(
            true,
            Some("Passenger iPhone"),
            Some("192.168.100.108"),
            Some("02:00:00:00:00:BB"),
            5,
        ),
        95_000,
        &mut eng,
        95.0,
    );
    eng.set_pairing_state(true, 120.0, false, "Mazda Greenlight");
    assert!(eng.frame().pairing.session.is_active());
    subsys.on_continuity_event(
        session_state_ev(false, None, None, None, 5),
        110_000,
        &mut eng,
        110.0,
    );
    assert!(drain_evict_wifi_sta(&mut subsys).is_empty());
    subsys.on_connect_carplay_session(
        ConnectCarPlayRequest {
            target_bt_mac: Some("02:00:00:00:00:BB".into()),
            target_device_name: Some("Passenger iPhone".into()),
            active_bt_mac_to_preempt: None,
            force_local_teardown: false,
        },
        125_000,
        &mut eng,
        125.0,
    );
    assert!(drain_evict_wifi_sta(&mut subsys).is_empty());
}
