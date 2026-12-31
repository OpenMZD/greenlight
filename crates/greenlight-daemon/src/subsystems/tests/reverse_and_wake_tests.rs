// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for single-owner Reverse synchronization, Boot Veil handoff, stealth pre-wake,
//! and link/video watchdog state machines.

use crate::subsystems::link_video::{
    CarPlayVideoWatchdog, ContinuityLinkState, VIDEO_DISCONNECT_GRACE_MS, VideoWatchdogStep,
};
use crate::subsystems::*;
use greenlight_carplay::{
    ButtonRouterConfig, ContinuityCommand, ContinuityEvent, Entity, ModeStateSnapshot,
};
use greenlight_kodo::state::{KodoEngine, KodoInput, Screen, StackStr};
use mzd_protocol::CarKey;

#[test]
fn wave19c_reverse_exit_arms_carplay_focus_grace_against_late_borrow_modes_changed() {
    let mut eng = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    // Connect live CarPlay and enter foreground CarPlay.
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 0.1);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alex's iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        100,
        &mut eng,
        0.1,
    );
    subsys.focus_carplay(None, 200, &mut eng, 0.2);
    // Clear initial focus grace as settled CarPlay does when Controller confirms screen.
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
        300,
        &mut eng,
        0.3,
    );
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    // Engage Reverse (sends Borrow(Accessory)) then disengage Reverse (sends Unborrow(Accessory)).
    subsys.on_reverse_changed(true, 1_000, &mut eng, 1.0);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    subsys.on_reverse_changed(false, 2_000, &mut eng, 2.0);
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    // Delayed `ModesChanged(screen_owner=Accessory)` arrives 50 ms after Reverse exit during
    // the `Unborrow` round-trip -> focus grace MUST prevent kicking CarPlay -> Home!
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: ModeStateSnapshot {
                carplay_connected: true,
                screen_owner: Entity::Accessory,
                screen_permanent_owner: Entity::Accessory,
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
        2_050,
        &mut eng,
        2.05,
    );
    assert_eq!(
        eng.frame().screen,
        Screen::CarPlay,
        "delayed Borrow(Accessory) ModesChanged right after Reverse exit must not hijack CarPlay -> Home"
    );
}

#[test]
fn wave22b_boot_veil_commander_push_during_pending_idr_and_reverse_exit_carplay() {
    // 1. CommanderPush on active Boot Veil while `pending_carplay_foreground` is waiting for
    //    first IDR MUST disarm pending CarPlay foreground and dissolve Veil straight to Home!
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let mut eng = KodoEngine::new_live();
    eng.set_paired_devices(&[greenlight_kodo::state::PairedDeviceUi::new(
        "Alexander’s iPhone",
        false,
        true,
    )]);
    assert!(eng.try_arm_boot_veil());
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander’s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_000,
        &mut eng,
        1.0,
    );
    assert!(subsys.is_pending_carplay_foreground());
    assert!(eng.is_boot_veil_active());

    subsys.handle_button(CarKey::CommanderPush, true, 1_100, &mut eng, 1.1);
    assert!(
        !subsys.is_pending_carplay_foreground(),
        "CommanderPush on Boot Veil must disarm pending CarPlay foreground"
    );
    assert!(!eng.is_pending_carplay_foreground());

    // 2. CarPlay connects while in hardware Reverse during Boot Veil -> exiting Reverse must
    //    request a keyframe and enter CarPlay directly!
    let mut subsys2 = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let mut eng2 = KodoEngine::new_live();
    eng2.set_paired_devices(&[greenlight_kodo::state::PairedDeviceUi::new(
        "Alexander’s iPhone",
        false,
        true,
    )]);
    assert!(eng2.try_arm_boot_veil());
    subsys2.on_reverse_changed(true, 1_000, &mut eng2, 1.0);
    subsys2.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander’s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_500,
        &mut eng2,
        1.5,
    );
    eng2.handle_input(KodoInput::CarPlayVideoReady(true), 1.6);
    subsys2.outbox_continuity.clear();
    subsys2.on_reverse_changed(false, 2_000, &mut eng2, 2.0);
    assert_eq!(eng2.frame().screen, Screen::CarPlay);
    assert!(
        subsys2
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::RequestKeyframe)),
        "exiting Reverse into freshly connected CarPlay must request an IDR keyframe"
    );
}

fn new_stealth_prewake_fixture() -> (GuestSubsystems, KodoEngine) {
    let subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let mut eng = KodoEngine::new_live();
    eng.set_paired_devices(&[greenlight_kodo::state::PairedDeviceUi::new(
        "Alexander’s iPhone",
        false,
        true,
    )]);
    eng.enter_cold_stealth_sleep();
    eng.arm_boot_veil_for_wake();
    (subsys, eng)
}

fn assert_reclaim_controller_cmds(cmds: &[ContinuityCommand], ctx: &str) {
    assert_eq!(
        cmds.len(),
        3,
        "{ctx}: expected exact [ChangeModes(Take Controller), RequestUi(\"\"), RequestKeyframe], got {cmds:?}"
    );
    assert!(
        matches!(
            &cmds[0],
            ContinuityCommand::ChangeModes { request }
                if request.screen.is_some_and(|s| s.entity == Entity::Controller)
        ),
        "{ctx}: expected ChangeModes(Take Controller) first, got {cmds:?}"
    );
    assert_eq!(
        cmds[1],
        ContinuityCommand::RequestUi { url: String::new() },
        "{ctx}: expected empty RequestUi second, got {cmds:?}"
    );
    assert_eq!(
        cmds[2],
        ContinuityCommand::RequestKeyframe,
        "{ctx}: expected RequestKeyframe last, got {cmds:?}"
    );
}

#[test]
fn wave23b_stealth_prewake_preserves_controller_screen_and_wakes_straight_to_carplay() {
    let ctrl_snap = ModeStateSnapshot {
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
    };

    // 1. Pre-wake dark + SessionState(true) + ModesChanged(Controller) + IDR ready:
    let (mut subsys, mut eng) = new_stealth_prewake_fixture();
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander’s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        5_800,
        &mut eng,
        5.8,
    );
    assert_eq!(eng.frame().screen, Screen::Home);
    assert!(!eng.frame().awake);
    assert!(eng.frame().boot_auto_launch_armed);
    assert_eq!(
        subsys.carplay_focus(),
        CarPlayFocus::Foreground {
            entering_until_ms: 0
        }
    );
    assert!(
        !subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::ChangeModes { .. })),
        "Stealth pre-wake MUST NOT send screen=take:acc while asleep!"
    );
    assert!(
        !subsys
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio)
    );

    subsys.outbox_continuity.clear();
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: ctrl_snap,
        },
        5_900,
        &mut eng,
        5.9,
    );
    assert!(!eng.frame().awake);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert!(subsys.outbox_continuity.is_empty());

    eng.handle_input(KodoInput::CarPlayVideoReady(true), 6.0);
    eng.handle_input(KodoInput::WakeSleep { awake: true }, 24.5);
    subsys.on_wake_from_sleep(24_500, &mut eng, 24.5);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(matches!(
        subsys.carplay_focus(),
        CarPlayFocus::Foreground {
            entering_until_ms
        } if entering_until_ms > 24_500
    ));
    assert!(
        !subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::ChangeModes { .. })),
        "iOS already owned Controller screen -> no redundant ChangeModes on ACC ON"
    );
    assert!(
        !subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::RequestUi { .. })),
        "iOS already owned Controller screen -> no redundant RequestUi on ACC ON"
    );
    assert!(
        subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::RequestKeyframe))
    );
    assert!(
        subsys
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio)
    );

    // 2. If iOS had NOT yet reported `screen_owner == Controller` before ACC ON,
    //    `on_wake_from_sleep` MUST send `Take(Controller)` + `RequestUi("")` + `RequestKeyframe`!
    let (mut subsys2, mut eng2) = new_stealth_prewake_fixture();
    subsys2.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander’s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        5_800,
        &mut eng2,
        5.8,
    );
    subsys2.outbox_continuity.clear();
    eng2.handle_input(KodoInput::CarPlayVideoReady(true), 5.9);
    eng2.handle_input(KodoInput::WakeSleep { awake: true }, 6.0);
    subsys2.on_wake_from_sleep(6_000, &mut eng2, 6.0);
    assert_eq!(eng2.frame().screen, Screen::CarPlay);
    let wake_cmds: Vec<ContinuityCommand> = subsys2.outbox_continuity.drain(..).collect();
    assert_reclaim_controller_cmds(&wake_cmds, "wake reclaim");
}

#[test]
fn wave23b_stealth_prewake_pending_idr_timeout_and_modal_yield() {
    // 3. Pre-wake SessionState(true) WITHOUT IDR yet -> ACC ON opens straight into dark
    //    `Screen::CarPlay` while `pending_carplay_foreground` guards first IDR!
    let (mut subsys3, mut eng3) = new_stealth_prewake_fixture();
    subsys3.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander’s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        5_950,
        &mut eng3,
        5.95,
    );
    subsys3.outbox_continuity.clear();
    eng3.handle_input(KodoInput::WakeSleep { awake: true }, 6.0);
    subsys3.on_wake_from_sleep(6_000, &mut eng3, 6.0);
    assert!(!eng3.is_boot_veil_active());
    assert_eq!(eng3.frame().screen, Screen::CarPlay);
    assert!(eng3.frame().carplay.enter_from_boot_veil);
    assert!(subsys3.is_pending_carplay_foreground());
    assert!(
        subsys3
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::RequestKeyframe))
    );

    eng3.handle_input(KodoInput::CarPlayVideoReady(true), 6.1);
    assert!(subsys3.on_video_stream_live(true, 6_100, &mut eng3, 6.1));
    assert_eq!(eng3.frame().screen, Screen::CarPlay);
    assert!(!subsys3.is_pending_carplay_foreground());

    // 3b. If first IDR stalls past `PENDING_CARPLAY_VIDEO_TIMEOUT_MS`, `tick()` exits dark
    //     `Screen::CarPlay` cleanly back to Home and yields `Entity::Accessory`!
    let (mut subsys3b, mut eng3b) = new_stealth_prewake_fixture();
    subsys3b.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander’s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        5_950,
        &mut eng3b,
        5.95,
    );
    eng3b.handle_input(KodoInput::WakeSleep { awake: true }, 6.0);
    subsys3b.on_wake_from_sleep(6_000, &mut eng3b, 6.0);
    assert!(!eng3b.is_boot_veil_active());
    assert_eq!(eng3b.frame().screen, Screen::CarPlay);
    assert!(subsys3b.is_pending_carplay_foreground());
    subsys3b.outbox_continuity.clear();
    subsys3b.tick(6_000 + PENDING_CARPLAY_VIDEO_TIMEOUT_MS, &mut eng3b, 10.5);
    assert!(!eng3b.is_boot_veil_active());
    assert_eq!(eng3b.frame().screen, Screen::Home);
    assert!(!subsys3b.is_pending_carplay_foreground());
    assert!(subsys3b.is_carplay_backgrounded());
    assert!(
        subsys3b.outbox_continuity.iter().any(|c| matches!(
            c,
            ContinuityCommand::ChangeModes { request }
                if request.screen.is_some_and(|s| s.entity == Entity::Accessory)
        )),
        "IDR stall timeout must fall back to Home and yield Entity::Accessory"
    );

    // 4. Pre-wake SessionState(true) + USB OS bundle modal at ACC ON -> modal wins AND
    //    `on_wake_from_sleep` yields `Entity::Accessory` so CarPlay cannot hijack the modal!
    let (mut subsys4, mut eng4) = new_stealth_prewake_fixture();
    subsys4.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander’s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        5_000,
        &mut eng4,
        5.0,
    );
    eng4.handle_input(KodoInput::CarPlayVideoReady(true), 5.1);
    eng4.handle_input(
        KodoInput::UsbOsBundleChanged(Some(greenlight_kodo::state::UsbOsBundleUi {
            label: StackStr::from_str_trunc("Greenlight 2.3.0"),
            name: StackStr::from_str_trunc("Greenlight"),
            version: StackStr::from_str_trunc("2.3.0"),
            fingerprint: StackStr::from_str_trunc("fp-w23b-modal"),
            can_install: true,
        })),
        5.2,
    );
    subsys4.outbox_continuity.clear();
    eng4.handle_input(KodoInput::WakeSleep { awake: true }, 6.0);
    subsys4.on_wake_from_sleep(6_000, &mut eng4, 6.0);
    assert_eq!(eng4.frame().screen, Screen::Home);
    assert!(subsys4.is_carplay_backgrounded());
    assert!(
        subsys4.outbox_continuity.iter().any(|c| matches!(
            c,
            ContinuityCommand::ChangeModes { request }
                if request.screen.is_some_and(|s| s.entity == Entity::Accessory)
        )),
        "modal at ACC ON must yield Entity::Accessory so pre-wake CarPlay cannot hijack modal"
    );
}

#[test]
fn wave25_level_driven_sync_reverse_state_cold_boot_recovery_and_carplay_jump() {
    // 1. Exact `boot-004`/`boot-005` scenario: cold-boot into hardware Reverse, sync `subsys`
    //    at boot -> CarPlay connects during Reverse (MUST NOT send `Take(Accessory)`!) ->
    //    shift out of Reverse -> exits on Tick 0 straight into `Screen::CarPlay` with
    //    `Entity::Controller`, focus grace, `RequestKeyframe`, and `StopNativeUsbAudio`!
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let mut eng = KodoEngine::new_live();
    eng.set_paired_devices(&[greenlight_kodo::state::PairedDeviceUi::new(
        "Alexander’s iPhone",
        false,
        true,
    )]);
    eng.enter_cold_reverse_boot(true, false);
    subsys.sync_reverse_state(true, 100, &mut eng, 0.1);
    assert!(subsys.modes.is_reverse_active());
    assert!(eng.hw_reverse_engaged());
    assert_eq!(eng.frame().screen, Screen::Reverse);

    // Idempotent repeated `sync_reverse_state(true)` is a clean no-op.
    subsys.outbox_continuity.clear();
    subsys.sync_reverse_state(true, 150, &mut eng, 0.15);
    assert!(subsys.outbox_continuity.is_empty());

    // CarPlay connects during cold Reverse: MUST NOT send `Take(Accessory)`!
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander’s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        4_500,
        &mut eng,
        4.5,
    );
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 4.6);
    assert!(
        !subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::ChangeModes { .. })),
        "CarPlay connect during cold Reverse MUST NOT emit screen=take:acc!"
    );
    assert_eq!(eng.frame().screen, Screen::Reverse);

    // Driver shifts out of Reverse: exits on Tick 0 directly into `Screen::CarPlay`!
    subsys.outbox_continuity.clear();
    subsys.outbox_directives.clear();
    subsys.sync_reverse_state(false, 9_500, &mut eng, 9.5);
    assert!(!subsys.modes.is_reverse_active());
    assert!(!eng.hw_reverse_engaged());
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(matches!(
        subsys.carplay_focus(),
        CarPlayFocus::Foreground {
            entering_until_ms
        } if entering_until_ms > 9_500
    ));
    assert_eq!(subsys.modes.screen_owner(), Entity::Controller);
    let exit_cmds: Vec<ContinuityCommand> = subsys.outbox_continuity.drain(..).collect();
    assert_reclaim_controller_cmds(&exit_cmds, "exit_reverse reclaim");
    assert!(
        subsys
            .outbox_directives
            .contains(&DaemonDirective::StopNativeUsbAudio)
    );

    // Idempotent repeated `sync_reverse_state(false)` is a clean no-op.
    subsys.outbox_continuity.clear();
    subsys.sync_reverse_state(false, 9_600, &mut eng, 9.6);
    assert!(subsys.outbox_continuity.is_empty());

    // 2. Unsynced defense-in-depth recovery: even if `engine` entered cold Reverse without
    //    `modes` knowing (`!subsys.modes.is_reverse_active() && eng.hw_reverse_engaged()`),
    //    `sync_reverse_state(false)` STILL exits Reverse immediately (zero 17-18 s latch!).
    let mut subsys_desync = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let mut eng_desync = KodoEngine::new_live();
    eng_desync.enter_cold_reverse_boot(true, false);
    assert!(!subsys_desync.modes.is_reverse_active());
    assert!(eng_desync.hw_reverse_engaged());
    subsys_desync.sync_reverse_state(false, 2_000, &mut eng_desync, 2.0);
    assert!(!subsys_desync.modes.is_reverse_active());
    assert!(!eng_desync.hw_reverse_engaged());
    assert_eq!(eng_desync.frame().screen, Screen::Home);

    // 3. Settings -> Reverse -> CarPlay connects -> Exit Reverse returns to Settings AND
    //    yields `Entity::Accessory` so iOS knows Accessory keeps screen!
    let mut subsys_set = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let mut eng_set = KodoEngine::new_live();
    eng_set.handle_input(KodoInput::GoScreen(Screen::Settings), 0.5);
    assert_eq!(eng_set.frame().screen, Screen::Settings);
    subsys_set.sync_reverse_state(true, 1_000, &mut eng_set, 1.0);
    subsys_set.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander’s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_500,
        &mut eng_set,
        1.5,
    );
    subsys_set.outbox_continuity.clear();
    subsys_set.sync_reverse_state(false, 2_000, &mut eng_set, 2.0);
    assert_eq!(eng_set.frame().screen, Screen::Settings);
    assert!(subsys_set.is_carplay_backgrounded());
    assert!(subsys_set.outbox_continuity.iter().any(|c| matches!(
        c,
        ContinuityCommand::ChangeModes { request }
            if request.screen.is_some_and(|s| s.entity == Entity::Accessory)
    )));
}

#[test]
fn boot_veil_to_carplay_via_subsystems_preserves_exiting_to_carplay_transition() {
    use greenlight_kodo::state::{BootVeilPhase, PairedDeviceUi};

    // Case 1: Session connects during active BootVeil before first H.264 IDR arrives, then
    // `on_video_stream_live(true)` resolves pending foreground via `GoScreen(Screen::CarPlay)`:
    // BootVeil MUST transition directly `Active -> ExitingToCarPlay` (never `ExitingToHome`!).
    let mut eng = KodoEngine::new_live();
    eng.set_paired_devices(&[PairedDeviceUi::new("Driver iPhone", false, true)]);
    assert!(eng.try_arm_boot_veil());
    assert_eq!(eng.boot_veil_phase(), BootVeilPhase::Active);

    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.on_continuity_connected(0, &mut eng, 0.0);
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
    assert_eq!(eng.boot_veil_phase(), BootVeilPhase::Active);
    assert!(eng.is_pending_carplay_foreground());

    eng.handle_input(KodoInput::CarPlayVideoReady(true), 1.3);
    assert!(subsys.on_video_stream_live(true, 1_300, &mut eng, 1.3));
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(eng.boot_veil_phase(), BootVeilPhase::ExitingToCarPlay);
    assert!(eng.frame().carplay.enter_from_boot_veil);
    assert_eq!(eng.frame().carplay.enter_start_bg_vis, 0.0);
    assert!(!eng.frame().boot_auto_launch_armed);

    // Case 2: `carplay_video_ready` is ALREADY true when `SessionState(true)` arrives during
    // active BootVeil -> immediate `GoScreen(Screen::CarPlay)` also enters `ExitingToCarPlay`.
    let mut eng2 = KodoEngine::new_live();
    eng2.set_paired_devices(&[PairedDeviceUi::new("Driver iPhone", false, true)]);
    assert!(eng2.try_arm_boot_veil());
    eng2.handle_input(KodoInput::CarPlayVideoReady(true), 0.5);
    let mut subsys2 = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys2.on_continuity_connected(0, &mut eng2, 0.0);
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
        &mut eng2,
        1.0,
    );
    assert_eq!(eng2.frame().screen, Screen::CarPlay);
    assert_eq!(eng2.boot_veil_phase(), BootVeilPhase::ExitingToCarPlay);
    assert!(eng2.frame().carplay.enter_from_boot_veil);
    assert_eq!(eng2.frame().carplay.enter_start_bg_vis, 0.0);
    assert!(!eng2.frame().boot_auto_launch_armed);
}

#[test]
fn continuity_link_state_makes_invalid_combinations_unrepresentable() {
    let mut link = ContinuityLinkState::default();
    assert_eq!(link, ContinuityLinkState::Disconnected);
    assert!(!link.is_connected());
    assert!(!link.is_boot_synced());
    assert!(!link.is_session_active());

    // Local teardown while disconnected stays disconnected.
    link.clear_session_local();
    assert_eq!(link, ContinuityLinkState::Disconnected);

    // Connecting + syncing marks peer connected and boot-synced without a session.
    link.mark_connected_and_synced();
    assert!(link.is_connected());
    assert!(link.is_boot_synced());
    assert!(!link.is_session_active());

    // SessionState(true) promotes to SessionActive while preserving boot_synced.
    link.on_session_state(true);
    assert!(link.is_connected());
    assert!(link.is_boot_synced());
    assert!(link.is_session_active());

    // Local teardown drops only the session while keeping peer connectivity and boot_synced.
    link.clear_session_local();
    assert!(link.is_connected());
    assert!(link.is_boot_synced());
    assert!(!link.is_session_active());

    // Peer disconnect wipes connectivity, boot_synced, and session atomically.
    link.on_session_state(true);
    link.mark_disconnected();
    assert_eq!(link, ContinuityLinkState::Disconnected);
    assert!(!link.is_connected());
    assert!(!link.is_boot_synced());
    assert!(!link.is_session_active());

    // SessionState(true) arriving before initial connect promotes straight to SessionActive
    // with boot_synced == false, then mark_connected_and_synced() sets boot_synced == true
    // without losing SessionActive.
    link.on_session_state(true);
    assert!(link.is_connected());
    assert!(!link.is_boot_synced());
    assert!(link.is_session_active());
    link.mark_connected_and_synced();
    assert!(link.is_boot_synced());
    assert!(link.is_session_active());
}

#[test]
fn carplay_video_watchdog_transitions_suppression_live_and_grace_exclusively() {
    let mut wd = CarPlayVideoWatchdog::default();
    let disconnected = ContinuityLinkState::Disconnected;
    let connected_no_session = ContinuityLinkState::Connected { boot_synced: true };
    let session_active = ContinuityLinkState::SessionActive { boot_synced: true };

    // Idle -> Live -> RemainedLive -> DroppedGrace -> Expired.
    assert_eq!(
        wd.observe(false, 100, disconnected, false),
        VideoWatchdogStep::NoOp
    );
    assert_eq!(
        wd.observe(true, 200, disconnected, false),
        VideoWatchdogStep::BecameLive
    );
    assert_eq!(
        wd.observe(true, 250, disconnected, true),
        VideoWatchdogStep::RemainedLive
    );
    assert_eq!(
        wd.observe(false, 300, connected_no_session, true),
        VideoWatchdogStep::BecameInactive
    );
    assert!(!wd.tick_expired(300 + VIDEO_DISCONNECT_GRACE_MS - 1, connected_no_session));
    assert!(wd.tick_expired(300 + VIDEO_DISCONNECT_GRACE_MS, connected_no_session));
    // Re-ticking after expiry is a no-op (state returned to Idle).
    assert!(!wd.tick_expired(300 + VIDEO_DISCONNECT_GRACE_MS + 100, connected_no_session));

    // Grace cancels cleanly if video recovers before expiry.
    assert_eq!(
        wd.observe(true, 2_000, connected_no_session, false),
        VideoWatchdogStep::BecameLive
    );
    assert_eq!(
        wd.observe(false, 2_100, connected_no_session, true),
        VideoWatchdogStep::BecameInactive
    );
    assert_eq!(
        wd.observe(true, 2_200, connected_no_session, true),
        VideoWatchdogStep::BecameLive
    );
    assert!(!wd.tick_expired(2_100 + VIDEO_DISCONNECT_GRACE_MS + 50, connected_no_session));

    // Grace does NOT fire disconnect if Continuity session is active when timer expires.
    assert_eq!(
        wd.observe(false, 3_000, connected_no_session, true),
        VideoWatchdogStep::BecameInactive
    );
    assert!(!wd.tick_expired(3_000 + VIDEO_DISCONNECT_GRACE_MS, session_active));

    // Stale-video suppression blocks live frames until explicit clear or offline drop.
    wd.suppress_stale();
    assert_eq!(
        wd.observe(true, 4_000, connected_no_session, false),
        VideoWatchdogStep::NoOp
    );
    assert_eq!(
        wd.observe(false, 4_100, connected_no_session, false),
        VideoWatchdogStep::NoOp
    );
    assert_eq!(
        wd.observe(true, 4_200, connected_no_session, false),
        VideoWatchdogStep::NoOp
    );
    // Offline drop clears suppression automatically.
    assert_eq!(
        wd.observe(false, 4_300, disconnected, false),
        VideoWatchdogStep::NoOp
    );
    assert_eq!(
        wd.observe(true, 4_400, disconnected, false),
        VideoWatchdogStep::BecameLive
    );

    // Explicit clear_suppression() leaves Live untouched, and clears SuppressingStaleUntilSession.
    wd.clear_suppression();
    assert_eq!(
        wd.observe(true, 4_500, session_active, true),
        VideoWatchdogStep::RemainedLive
    );
    wd.suppress_stale();
    wd.clear_suppression();
    assert_eq!(
        wd.observe(true, 4_600, session_active, true),
        VideoWatchdogStep::BecameLive
    );
}

#[test]
fn exit_reverse_skips_redundant_reclaim_when_ios_already_controller() {
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let mut eng = KodoEngine::new_live();
    eng.set_paired_devices(&[greenlight_kodo::state::PairedDeviceUi::new(
        "Alexander\u{2019}s iPhone",
        false,
        true,
    )]);
    eng.enter_cold_reverse_boot(true, false);
    subsys.sync_reverse_state(true, 100, &mut eng, 0.1);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Alexander\u{2019}s iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        4_500,
        &mut eng,
        4.5,
    );
    let ctrl_snap = ModeStateSnapshot {
        carplay_connected: true,
        screen_owner: Entity::Controller,
        screen_permanent_owner: Entity::Controller,
        screen_borrowed: false,
        main_audio_owner: Entity::Accessory,
        main_audio_permanent_owner: Entity::Accessory,
        main_audio_borrowed: false,
        turn_by_turn: None,
        phone_call: None,
        speech: None,
        reverse_active: true,
    };
    subsys.on_continuity_event(
        ContinuityEvent::ModesChanged {
            snapshot: ctrl_snap,
        },
        4_600,
        &mut eng,
        4.6,
    );
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 4.7);
    subsys.outbox_continuity.clear();

    subsys.sync_reverse_state(false, 9_500, &mut eng, 9.5);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(
        subsys.outbox_continuity.drain(..).collect::<Vec<_>>(),
        vec![ContinuityCommand::RequestKeyframe],
        "exit_reverse must not emit redundant ChangeModes or RequestUi when iOS already owns Controller"
    );
}
