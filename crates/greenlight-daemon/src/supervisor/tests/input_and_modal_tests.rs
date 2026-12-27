// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for Layer-1 `/run/mzd/input.sock` HID forwarding, 100 Hz LVDS touch timestamping,
//! `RealtimeInputBridge` Reverse handoff, `UiEvent::SetView` gating, and CriticalWarning modal
//! input/touch interception over live CarPlay.

use super::make_clock;
use crate::carplay_hid::{CarPlayHidSender, CarPlayHidState};
use crate::media::UsbAudioPlayer;
use crate::subsystems::GuestSubsystems;
use crate::supervisor::input_dispatch::{
    InputDispatchCtx, dispatch_mzd_input_batch, dispatch_mzd_input_event, sync_carplay_hid_live,
};
use crate::supervisor::udp_control::apply_ui_set_view;
use greenlight_carplay::{
    ButtonRouterConfig, ContinuityCommand, ContinuityEvent, Entity, FavoritesMapping,
    LazyTakeScreenConfig, ModeTransferType,
};
use greenlight_compositor::ui::ActiveView;
use greenlight_daemon::multitouch::{MultiTouchRouter, TouchTimestampClock};
use greenlight_daemon::realtime_input::RealtimeInputBridge;
use greenlight_kodo::layout::confirm_action_hit_rect;
use greenlight_kodo::state::{
    ConfirmKind, KodoAction, KodoEngine, KodoInput, LifecycleOpState, NavRoute, Screen, WarningId,
};
use greenlight_recorder::FlightEmitter;
use mzd_protocol::{
    BODY_VALID_LIGHTS_WIPERS, BodyLightingWipersEvent, CarKey as MzdCarKey, INPUT_SOCK_FILE,
    InputClient, InputPhase, InputServer, MzdInputEvent, RotaryId, VehicleWarningsEvent,
    WARN_OIL_PRESSURE, WARN_SRC_0157,
};
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct InputHarness {
    engine: KodoEngine,
    subsys: GuestSubsystems,
    hid_sender: CarPlayHidSender,
    carplay_hid: CarPlayHidState,
    multitouch: MultiTouchRouter,
    touch_clock: TouchTimestampClock,
    ui_rec: FlightEmitter,
    audio_player: Option<UsbAudioPlayer>,
    in_live_carplay: bool,
    native_touch_down: bool,
    now: Instant,
}

impl InputHarness {
    fn new_live_carplay(cfg: ButtonRouterConfig, sock_path: PathBuf, with_audio: bool) -> Self {
        let mut engine = KodoEngine::new_live();
        let mut subsys = GuestSubsystems::new(cfg, None);
        subsys.on_continuity_connected();
        engine.handle_input(KodoInput::CarPlayVideoReady(true), 0.9);
        subsys.on_continuity_event(
            ContinuityEvent::SessionState {
                connected: true,
                device_name: Some("Test iPhone".into()),
                wireless: true,
            },
            1_000,
            &mut engine,
            1.0,
        );
        engine.handle_input(KodoInput::GoScreen(Screen::CarPlay), 1.0);
        engine.step(1.0 / 60.0, 1.016);
        let _ = engine.drain_actions().count();
        let in_live_carplay = compute_modal_aware_live(&engine);
        Self {
            engine,
            subsys,
            hid_sender: CarPlayHidSender::open_at(sock_path),
            carplay_hid: CarPlayHidState::default(),
            multitouch: MultiTouchRouter::new(),
            touch_clock: TouchTimestampClock::new(),
            ui_rec: FlightEmitter::new("test-input"),
            audio_player: with_audio.then(UsbAudioPlayer::new),
            in_live_carplay,
            native_touch_down: false,
            now: Instant::now(),
        }
    }

    fn dispatch_event(&mut self, ev: MzdInputEvent, now_ms: u64, elapsed_s: f64) {
        let mut ctx = InputDispatchCtx {
            in_live_carplay: &mut self.in_live_carplay,
            touch_clock: &mut self.touch_clock,
            multitouch: &mut self.multitouch,
            input_bridge: None,
            native_touch_down: &mut self.native_touch_down,
            carplay_hid: &mut self.carplay_hid,
            hid_sender: &self.hid_sender,
            ui_rec: &self.ui_rec,
            subsys: &mut self.subsys,
            audio_player: self.audio_player.as_mut(),
            engine: &mut self.engine,
        };
        dispatch_mzd_input_event(
            ev,
            make_clock(self.now, now_ms, elapsed_s),
            &mut ctx,
            &compute_modal_aware_live,
        );
    }

    fn sync_hid(&mut self, live: bool) {
        sync_carplay_hid_live(
            live,
            &mut self.carplay_hid,
            &mut self.multitouch,
            None,
            &self.hid_sender,
            &self.ui_rec,
        );
    }
}

fn compute_modal_aware_live(eng: &KodoEngine) -> bool {
    let modal = eng.frame().confirm_active.is_some()
        || !matches!(eng.frame().lifecycle_op_visible, LifecycleOpState::Idle);
    !modal && eng.frame().screen == Screen::CarPlay && eng.frame().carplay_live
}

fn drain_hid_dgrams(rx: &UnixDatagram) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = [0u8; 128];
    while let Ok(n) = rx.recv(&mut buf) {
        out.push(String::from_utf8_lossy(&buf[..n]).into_owned());
    }
    out
}

#[test]
fn carplay_hid_single_frame_fling_commander_knobs_and_mid_touch_exit_over_unix_sock() {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = PathBuf::from(format!("/tmp/gl-cp-hid-e2e-{}-{ns}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sock_path = dir.join("hid.sock");
    let rx = UnixDatagram::bind(&sock_path).unwrap();
    rx.set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();

    let mut h = InputHarness::new_live_carplay(ButtonRouterConfig::default(), sock_path, true);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);
    assert!(h.in_live_carplay);
    h.sync_hid(true);

    let fling_events = [
        MzdInputEvent::touch(1_000, 0, InputPhase::Down, 200, 240, 1),
        MzdInputEvent::touch(1_010, 0, InputPhase::Move, 260, 240, 2),
        MzdInputEvent::touch(1_020, 0, InputPhase::Move, 340, 240, 3),
        MzdInputEvent::touch(1_030, 0, InputPhase::Up, 420, 240, 4),
    ];
    for ev in fling_events {
        h.dispatch_event(ev, 5_000, 5.0);
    }
    assert_eq!(
        drain_hid_dgrams(&rx),
        vec![
            "T 1 200 240",
            "T 1 260 240",
            "T 1 340 240",
            "T 1 420 240",
            "T 0 420 240",
        ]
    );
    assert!(h.hid_sender.logged_first_touch());

    let commander_events = [
        MzdInputEvent::rotary(1_040, RotaryId::Commander, 1, 5),
        MzdInputEvent::rotary(1_050, RotaryId::Commander, -2, 6),
        MzdInputEvent::button(1_060, MzdCarKey::CommanderPush, true, 7),
        MzdInputEvent::button(1_070, MzdCarKey::CommanderPush, false, 8),
        MzdInputEvent::button(1_080, MzdCarKey::Back, true, 9),
        MzdInputEvent::button(1_090, MzdCarKey::Back, false, 10),
        MzdInputEvent::button(1_100, MzdCarKey::CommanderLeft, true, 11),
        MzdInputEvent::button(1_110, MzdCarKey::CommanderLeft, false, 12),
        MzdInputEvent::button(1_120, MzdCarKey::CommanderRight, true, 13),
        MzdInputEvent::button(1_130, MzdCarKey::CommanderRight, false, 14),
        MzdInputEvent::button(1_140, MzdCarKey::CommanderUp, true, 15),
        MzdInputEvent::button(1_150, MzdCarKey::CommanderUp, false, 16),
        MzdInputEvent::button(1_160, MzdCarKey::CommanderDown, true, 17),
        MzdInputEvent::button(1_170, MzdCarKey::CommanderDown, false, 18),
    ];
    let mut commander_rx = Vec::new();
    for ev in commander_events {
        h.dispatch_event(ev, 5_000, 5.0);
        commander_rx.extend(drain_hid_dgrams(&rx));
    }
    assert_eq!(
        commander_rx,
        vec![
            "K 0 0 0 0 0 1",
            "K 0 0 0 0 0 -1",
            "K 0 0 0 0 0 -1",
            "K 1 0 0 0 0 0",
            "K 0 0 0 0 0 0",
            "K 0 1 0 0 0 0",
            "K 0 0 0 0 0 0",
            "K 0 0 0 -127 0 0",
            "K 0 0 0 0 0 0",
            "K 0 0 0 127 0 0",
            "K 0 0 0 0 0 0",
            "K 0 0 0 0 -127 0",
            "K 0 0 0 0 0 0",
            "K 0 0 0 0 127 0",
            "K 0 0 0 0 0 0",
        ]
    );
    assert!(h.hid_sender.logged_first_key());

    h.dispatch_event(
        MzdInputEvent::touch(1_200, 0, InputPhase::Down, 310, 220, 19),
        5_000,
        5.0,
    );
    assert!(h.multitouch.any_down());
    assert_eq!(drain_hid_dgrams(&rx), vec!["T 1 310 220"]);

    h.dispatch_event(
        MzdInputEvent::button(1_210, MzdCarKey::Music, true, 20),
        5_050,
        5.05,
    );
    assert!(!h.in_live_carplay);
    assert!(!h.multitouch.any_down());
    assert_eq!(drain_hid_dgrams(&rx), vec!["T 0 310 220"]);

    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), 5.1);
    h.in_live_carplay = compute_modal_aware_live(&h.engine);
    h.sync_hid(h.in_live_carplay);
    for ev in [
        MzdInputEvent::touch(1_300, 0, InputPhase::Down, 240, 240, 21),
        MzdInputEvent::touch(1_310, 1, InputPhase::Down, 560, 240, 22),
    ] {
        h.dispatch_event(ev, 5_100, 5.1);
    }
    assert!(h.multitouch.any_down());
    let _ = drain_hid_dgrams(&rx);
    h.sync_hid(false);
    assert!(!h.multitouch.any_down());
    assert_eq!(drain_hid_dgrams(&rx), vec!["MT 2 0 0 240 240 1 0 560 240"]);
    assert_eq!(h.hid_sender.send_err_count(), 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wave14_native_touch_preserves_100hz_hardware_evdev_timestamps_within_single_frame() {
    let dir = std::env::temp_dir().join(format!(
        "gl-w14-native-touch-ts-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let hid_sender = CarPlayHidSender::open_at(dir.join("hid.sock"));
    let ui_rec = FlightEmitter::new("w14-test");
    let mut engine = KodoEngine::new_live();
    engine.step(0.6, 1.0);
    engine.handle_input(KodoInput::GoScreen(Screen::Settings), 1.0);
    engine.handle_input(KodoInput::CommanderRotate(1), 1.02);
    engine.step(0.016, 1.04);

    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let mut carplay_hid = CarPlayHidState::default();
    let mut multitouch = MultiTouchRouter::new();
    let mut touch_clock = TouchTimestampClock::new();
    let mut in_live_carplay = false;
    let mut native_touch_down = false;
    let compute_live = |e: &KodoEngine| e.frame().screen == Screen::CarPlay;

    let events = [
        MzdInputEvent::touch(5_000, 0, InputPhase::Down, 320, 380, 1),
        MzdInputEvent::touch(5_010, 0, InputPhase::Move, 320, 368, 2),
        MzdInputEvent::touch(5_020, 0, InputPhase::Move, 320, 356, 3),
        MzdInputEvent::touch(5_030, 0, InputPhase::Move, 320, 344, 4),
        MzdInputEvent::touch(5_040, 0, InputPhase::Up, 320, 344, 5),
    ];
    let mut ctx = InputDispatchCtx {
        in_live_carplay: &mut in_live_carplay,
        touch_clock: &mut touch_clock,
        multitouch: &mut multitouch,
        input_bridge: None,
        native_touch_down: &mut native_touch_down,
        carplay_hid: &mut carplay_hid,
        hid_sender: &hid_sender,
        ui_rec: &ui_rec,
        subsys: &mut subsys,
        audio_player: None,
        engine: &mut engine,
    };
    dispatch_mzd_input_batch(
        &events,
        make_clock(Instant::now(), 5_040, 5.0),
        &mut ctx,
        &compute_live,
    );
    let y_at_release = engine.frame().set_scroll_y;
    assert!(y_at_release > 25.0);
    for i in 1..=30 {
        engine.step(1.0 / 60.0, 5.0 + (i as f64) / 60.0);
    }
    assert!(engine.frame().set_scroll_y > y_at_release + 100.0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wave16b_sync_carplay_hid_live_bridge_handoff_zero_double_release_on_reverse() {
    let dir = std::env::temp_dir().join(format!("gl-w16b-bridge-handoff-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let input_sock = dir.join(INPUT_SOCK_FILE);
    let hid_sock = dir.join("hid.sock");

    let mut server = InputServer::bind(&input_sock).unwrap();
    let hid_rx = UnixDatagram::bind(&hid_sock).unwrap();
    hid_rx.set_nonblocking(true).unwrap();

    let hid_sender = Arc::new(CarPlayHidSender::open_at(hid_sock));
    let client = InputClient::connect(&input_sock).unwrap();
    let bridge =
        RealtimeInputBridge::spawn(dir.clone(), Some(client), Arc::clone(&hid_sender), false)
            .unwrap_or_else(|(e, _)| panic!("spawn failed: {e}"));
    let wait_dl = Instant::now() + Duration::from_secs(1);
    while server.client_count() == 0 && Instant::now() < wait_dl {
        server.accept_ready();
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(server.client_count(), 1);

    let mut carplay_hid = CarPlayHidState::default();
    let mut multitouch = MultiTouchRouter::new();
    let ui_rec = FlightEmitter::new("w16b-test");

    sync_carplay_hid_live(
        true,
        &mut carplay_hid,
        &mut multitouch,
        Some(&bridge),
        &hid_sender,
        &ui_rec,
    );

    server.broadcast(&MzdInputEvent::button(
        1_000,
        MzdCarKey::CommanderPush,
        true,
        1,
    ));
    let mut pkts = Vec::new();
    let mut buf = [0u8; 64];
    let dl = Instant::now() + Duration::from_millis(250);
    while pkts.is_empty() && Instant::now() < dl {
        match hid_rx.recv(&mut buf) {
            Ok(n) => pkts.push(String::from_utf8_lossy(&buf[..n]).into_owned()),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(_) => break,
        }
    }
    assert_eq!(pkts, vec!["K 1 0 0 0 0 0"]);

    sync_carplay_hid_live(
        false,
        &mut carplay_hid,
        &mut multitouch,
        Some(&bridge),
        &hid_sender,
        &ui_rec,
    );
    pkts.clear();
    let dl = Instant::now() + Duration::from_millis(40);
    while Instant::now() < dl {
        match hid_rx.recv(&mut buf) {
            Ok(n) => pkts.push(String::from_utf8_lossy(&buf[..n]).into_owned()),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(_) => break,
        }
    }
    assert_eq!(pkts, vec!["K 0 0 0 0 0 0"]);

    drop(bridge);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ui_set_view_carplay_preserves_post_idr_reveal_gate_and_reverse_priority() {
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new_with_lazy_take(
        ButtonRouterConfig::default(),
        None,
        LazyTakeScreenConfig {
            idle_timeout_secs: 2,
            post_idr_reveal_timeout_ms: 1_500,
        },
    );
    let now = Instant::now();
    subsys.on_continuity_connected();
    engine.handle_input(KodoInput::CarPlayVideoReady(true), 0.1);
    let _ = subsys.on_carplay_video_frame(1, 100, &mut engine, 0.1);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
        },
        100,
        &mut engine,
        0.1,
    );

    apply_ui_set_view(
        ActiveView::Entertainment,
        false,
        make_clock(now, 1_000, 1.0),
        &mut engine,
        &mut subsys,
    );
    assert_eq!(engine.frame().screen, Screen::Fm);
    subsys.tick(3_000, &mut engine, 3.0);
    assert!(subsys.is_screen_taken_by_accessory());

    subsys.outbox_continuity.clear();
    apply_ui_set_view(
        ActiveView::CarPlay,
        false,
        make_clock(now, 3_500, 3.5),
        &mut engine,
        &mut subsys,
    );
    assert_eq!(engine.frame().screen, Screen::Fm);
    assert!(subsys.is_awaiting_post_idr_reveal());
    assert!(engine.is_pending_carplay_foreground());
    assert!(subsys.outbox_continuity.iter().any(|c| matches!(
        c,
        ContinuityCommand::ChangeModes { request }
            if request.screen.is_some_and(|s| s.transfer == ModeTransferType::Take && s.entity == Entity::Controller)
    )));

    assert!(subsys.on_carplay_video_frame(2, 3_650, &mut engine, 3.65));
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    assert!(!subsys.is_awaiting_post_idr_reveal());
    assert!(!engine.is_pending_carplay_foreground());

    apply_ui_set_view(
        ActiveView::Entertainment,
        false,
        make_clock(now, 10_000, 10.0),
        &mut engine,
        &mut subsys,
    );
    subsys.tick(12_000, &mut engine, 12.0);
    assert!(subsys.is_screen_taken_by_accessory());
    subsys.sync_reverse_state(true, 12_500, &mut engine, 12.5);
    assert_eq!(engine.frame().screen, Screen::Reverse);
    apply_ui_set_view(
        ActiveView::CarPlay,
        true,
        make_clock(now, 12_600, 12.6),
        &mut engine,
        &mut subsys,
    );
    assert_eq!(engine.frame().screen, Screen::Reverse);
    assert!(!subsys.is_awaiting_post_idr_reveal());
}

#[test]
fn critical_warning_modal_over_live_carplay_intercepts_input_ok_and_details_cleanly() {
    let mut h = InputHarness::new_live_carplay(
        ButtonRouterConfig::default(),
        PathBuf::from("/tmp/gl-crit-warn-unused.sock"),
        false,
    );
    assert!(h.in_live_carplay);

    let oil_ev = VehicleWarningsEvent {
        valid_mask: WARN_SRC_0157,
        warning_bits_lo: WARN_OIL_PRESSURE,
        ..Default::default()
    };
    h.engine
        .handle_input(KodoInput::VehicleWarningsUpdated(oil_ev), 1.1);
    assert_eq!(
        h.engine.frame().confirm_active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    h.in_live_carplay = compute_modal_aware_live(&h.engine);
    assert!(!h.in_live_carplay);

    h.dispatch_event(
        MzdInputEvent::button(1_200, MzdCarKey::CommanderPush, true, 1),
        1_200,
        1.2,
    );
    assert_eq!(h.engine.frame().confirm_active, None);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);
    assert!(h.in_live_carplay);

    h.engine.handle_input(KodoInput::ClearVehicleWarnings, 1.3);
    h.engine
        .handle_input(KodoInput::VehicleWarningsUpdated(oil_ev), 1.4);
    h.in_live_carplay = compute_modal_aware_live(&h.engine);
    assert!(!h.in_live_carplay);

    h.dispatch_event(
        MzdInputEvent::rotary(1_500, RotaryId::Commander, 1, 2),
        1_500,
        1.5,
    );
    assert_eq!(h.engine.frame().confirm_focus_idx, 1);

    h.dispatch_event(
        MzdInputEvent::button(1_600, MzdCarKey::CommanderPush, true, 3),
        1_600,
        1.6,
    );
    assert_eq!(h.engine.frame().confirm_active, None);
    assert_eq!(h.engine.frame().screen, Screen::Vehicle);
    assert_eq!(
        h.engine.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::OilPressure)
    );
    let acts: Vec<_> = h.engine.drain_actions().collect();
    assert!(
        acts.iter()
            .any(|a| matches!(a, KodoAction::ReturnFromCarPlay))
    );
    h.subsys.return_from_carplay(1_600, &mut h.engine, 1.6);
    assert_eq!(
        h.engine.nav_route(),
        NavRoute::VehicleWarningDetail(WarningId::OilPressure)
    );
    assert!(h.subsys.modes.carplay_connected());
}

#[test]
fn critical_warning_modal_intercepts_favorites_and_cancels_inflight_home_hold() {
    let crit_oil = VehicleWarningsEvent {
        valid_mask: WARN_SRC_0157,
        warning_bits_lo: WARN_OIL_PRESSURE,
        ..Default::default()
    };

    for fav_map in [
        FavoritesMapping::ToggleCarPlayGreenlight,
        FavoritesMapping::NativeFavorites,
    ] {
        let cfg = ButtonRouterConfig {
            favorites_mapping: fav_map,
            ..ButtonRouterConfig::default()
        };
        let mut h = InputHarness::new_live_carplay(
            cfg,
            PathBuf::from("/tmp/gl-crit-warn-fav-unused.sock"),
            false,
        );
        h.engine
            .handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.1);
        h.engine.handle_input(
            KodoInput::BodyLightingWipersUpdated(BodyLightingWipersEvent {
                valid_mask: BODY_VALID_LIGHTS_WIPERS,
                brake_fluid_level: 1,
                ..Default::default()
            }),
            1.12,
        );
        h.in_live_carplay = compute_modal_aware_live(&h.engine);
        assert!(!h.in_live_carplay);

        h.dispatch_event(
            MzdInputEvent::button(1_200, MzdCarKey::Favorites, true, 1),
            1_200,
            1.2,
        );
        assert_eq!(
            h.engine.frame().confirm_active,
            Some(ConfirmKind::CriticalWarning {
                id: WarningId::BrakeFluidLow
            })
        );
        assert_eq!(h.engine.frame().screen, Screen::CarPlay);
        assert_eq!(h.subsys.modes.screen_owner(), Entity::Controller);

        h.dispatch_event(
            MzdInputEvent::button(1_400, MzdCarKey::Favorites, true, 2),
            1_400,
            1.4,
        );
        assert_eq!(h.engine.frame().confirm_active, None);
        assert_eq!(h.engine.frame().screen, Screen::CarPlay);
        assert_eq!(h.subsys.modes.screen_owner(), Entity::Controller);
        assert!(h.in_live_carplay);
    }

    let mut h = InputHarness::new_live_carplay(
        ButtonRouterConfig::default(),
        PathBuf::from("/tmp/gl-crit-warn-home-unused.sock"),
        false,
    );
    h.subsys
        .handle_button(MzdCarKey::Home, true, 1_500, &mut h.engine, 1.5);
    h.engine
        .handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.6);
    assert_eq!(
        h.engine.frame().confirm_active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    h.subsys.outbox_continuity.clear();
    h.subsys.outbox_directives.clear();

    h.subsys.tick(2_300, &mut h.engine, 2.3);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);
    assert_eq!(
        h.engine.frame().confirm_active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    assert!(h.subsys.outbox_directives.is_empty());

    h.subsys
        .handle_button(MzdCarKey::Home, false, 2_350, &mut h.engine, 2.35);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);
    assert_eq!(h.subsys.modes.screen_owner(), Entity::Controller);
    assert_eq!(
        h.engine.frame().confirm_active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
}

#[test]
fn carplay_active_finger_drag_never_fabricates_touch_down_on_critical_warning_modal() {
    let mut h = InputHarness::new_live_carplay(
        ButtonRouterConfig::default(),
        PathBuf::from("/tmp/gl-crit-warn-touch-unused.sock"),
        false,
    );
    assert!(h.in_live_carplay);

    let (ok_x, ok_y) = confirm_action_hit_rect(2, 0).center();
    let (ok_ix, ok_iy) = (ok_x as i16, ok_y as i16);

    for (ts_ms, phase, seq) in [
        (1_100u32, InputPhase::Down, 1u32),
        (1_110, InputPhase::Move, 2),
    ] {
        h.dispatch_event(
            MzdInputEvent::touch(ts_ms, 0, phase, ok_ix, ok_iy, seq),
            u64::from(ts_ms),
            f64::from(ts_ms) * 1e-3,
        );
    }
    assert!(!h.native_touch_down);

    h.engine.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157,
            warning_bits_lo: WARN_OIL_PRESSURE,
            ..Default::default()
        }),
        1.115,
    );
    h.in_live_carplay = compute_modal_aware_live(&h.engine);
    assert!(!h.in_live_carplay);
    assert_eq!(
        h.engine.frame().confirm_active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );

    for (ts_ms, phase, seq) in [
        (1_120u32, InputPhase::Move, 3u32),
        (1_130, InputPhase::Move, 4),
        (1_150, InputPhase::Up, 5),
    ] {
        h.dispatch_event(
            MzdInputEvent::touch(ts_ms, 0, phase, ok_ix, ok_iy, seq),
            u64::from(ts_ms),
            f64::from(ts_ms) * 1e-3,
        );
    }
    assert!(!h.native_touch_down);
    assert_eq!(
        h.engine.frame().confirm_active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );

    for (ts_ms, phase, seq) in [
        (1_200u32, InputPhase::Down, 6u32),
        (1_220, InputPhase::Cancel, 7),
    ] {
        h.dispatch_event(
            MzdInputEvent::touch(ts_ms, 0, phase, ok_ix, ok_iy, seq),
            u64::from(ts_ms),
            f64::from(ts_ms) * 1e-3,
        );
    }
    assert!(!h.native_touch_down);
    assert_eq!(
        h.engine.frame().confirm_active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );

    for (ts_ms, phase, seq) in [
        (1_300u32, InputPhase::Down, 8u32),
        (1_330, InputPhase::Up, 9),
    ] {
        h.dispatch_event(
            MzdInputEvent::touch(ts_ms, 0, phase, ok_ix, ok_iy, seq),
            u64::from(ts_ms),
            f64::from(ts_ms) * 1e-3,
        );
    }
    assert_eq!(h.engine.frame().confirm_active, None);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);
    assert!(h.in_live_carplay);
}
