// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for Layer-1 `/run/mzd/input.sock` HID forwarding via `InputPipeline`
//! (`RealtimeInputBridge`), 100 Hz LVDS touch timestamping, Reverse handoff, and
//! CriticalWarning modal input/touch interception over live CarPlay.

use super::make_clock;
use crate::carplay_hid::CarPlayHidSender;
use crate::media::UsbAudioPlayer;
use crate::subsystems::{DaemonDirective, GuestSubsystems};
use crate::supervisor::input_dispatch::{InputPipeline, InputTargets};
use greenlight_carplay::{ButtonRouterConfig, ContinuityEvent, Entity, FavoritesMapping};
use greenlight_kodo::layout::confirm_action_hit_rect;
use greenlight_kodo::state::{
    AudioSource, ConfirmKind, KodoAction, KodoEngine, KodoInput, LifecycleOpState, NavRoute,
    Screen, WarningId,
};
use greenlight_media::PcmSourceFactory;
use greenlight_media::metadata::{AudioFormat, TrackMetadata};
use greenlight_media::pcm::{PcmSource, StaticPcmSource};
use greenlight_media::player::PlaybackController;
use greenlight_media::rms::RmsConfig;
use greenlight_media::sink::MockAudioSink;
use greenlight_recorder::FlightEmitter;
use mzd_protocol::{
    AudioStream as MzdAudioStream, BODY_VALID_LIGHTS_WIPERS, BodyLightingWipersEvent,
    CarKey as MzdCarKey, HalCommand, INPUT_SOCK_FILE, InputClient, InputPhase, InputServer,
    MzdInputEvent, RotaryId, VehicleWarningsEvent, WARN_OIL_PRESSURE, WARN_SRC_0157,
};
use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn short_tmp_dir(tag: &str) -> PathBuf {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = PathBuf::from(format!("/tmp/gl-inp-{tag}-{}-{ns}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct InputHarness {
    engine: KodoEngine,
    subsys: GuestSubsystems,
    hid_sender: Arc<CarPlayHidSender>,
    input: InputPipeline,
    ui_rec: FlightEmitter,
    audio_player: Option<UsbAudioPlayer>,
    in_live_carplay: bool,
    now: Instant,
}

impl InputHarness {
    fn new_live_carplay(
        cfg: ButtonRouterConfig,
        run_dir: PathBuf,
        sock_path: PathBuf,
        with_audio: bool,
    ) -> Self {
        let mut engine = KodoEngine::new_live();
        let mut subsys = GuestSubsystems::new(cfg, None);
        subsys.on_continuity_connected(0, &mut engine, 0.0);
        engine.handle_input(KodoInput::CarPlayVideoReady(true), 0.9);
        subsys.on_continuity_event(
            ContinuityEvent::SessionState {
                connected: true,
                device_name: Some("Test iPhone".into()),
                wireless: true,
                peer_ip: None,
                bt_mac: None,
                session_id: 1,
            },
            1_000,
            &mut engine,
            1.0,
        );
        engine.handle_input(KodoInput::GoScreen(Screen::CarPlay), 1.0);
        engine.step(1.0 / 60.0, 1.016);
        let _ = engine.drain_actions().count();
        let in_live_carplay = compute_modal_aware_live(&engine);
        let hid_sender = Arc::new(CarPlayHidSender::open_at(sock_path));
        let input = InputPipeline::spawn_with_hid(run_dir, None, Arc::clone(&hid_sender))
            .expect("spawn InputPipeline");
        let ui_rec = FlightEmitter::new("test-input");
        input.sync_carplay_hid_live(in_live_carplay, &ui_rec);
        Self {
            engine,
            subsys,
            hid_sender,
            input,
            ui_rec,
            audio_player: with_audio.then(UsbAudioPlayer::new),
            in_live_carplay,
            now: Instant::now(),
        }
    }

    fn dispatch_event(&mut self, ev: MzdInputEvent, now_ms: u64, elapsed_s: f64) {
        let mut targets = InputTargets {
            ui_rec: &self.ui_rec,
            subsys: &mut self.subsys,
            audio_player: self.audio_player.as_mut(),
            engine: &mut self.engine,
        };
        self.input.dispatch_l1_event(
            ev,
            make_clock(self.now, now_ms, elapsed_s),
            &mut self.in_live_carplay,
            &mut targets,
            &compute_modal_aware_live,
        );
    }

    fn sync_hid(&mut self, live: bool) {
        self.in_live_carplay = live;
        self.input.sync_carplay_hid_live(live, &self.ui_rec);
    }
}

fn compute_modal_aware_live(eng: &KodoEngine) -> bool {
    let modal = eng.frame().confirm.active.is_some()
        || !matches!(eng.frame().lifecycle_op_visible, LifecycleOpState::Idle);
    !modal && eng.frame().screen == Screen::CarPlay && eng.frame().carplay.live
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
    let dir = short_tmp_dir("hid");
    let sock_path = dir.join("hid.sock");
    let rx = UnixDatagram::bind(&sock_path).unwrap();
    rx.set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();

    let mut h =
        InputHarness::new_live_carplay(ButtonRouterConfig::default(), dir.clone(), sock_path, true);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);
    assert!(h.in_live_carplay);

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
    assert_eq!(drain_hid_dgrams(&rx), vec!["T 1 310 220"]);

    h.dispatch_event(
        MzdInputEvent::button(1_210, MzdCarKey::Music, true, 20),
        5_050,
        5.05,
    );
    assert!(!h.in_live_carplay);
    assert_eq!(drain_hid_dgrams(&rx), vec!["T 0 310 220"]);

    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), 5.1);
    let live = compute_modal_aware_live(&h.engine);
    h.sync_hid(live);
    for ev in [
        MzdInputEvent::touch(1_300, 0, InputPhase::Down, 240, 240, 21),
        MzdInputEvent::touch(1_310, 1, InputPhase::Down, 560, 240, 22),
    ] {
        h.dispatch_event(ev, 5_100, 5.1);
    }
    assert_eq!(
        drain_hid_dgrams(&rx),
        vec!["T 1 240 240", "MT 2 0 1 240 240 1 1 560 240"]
    );
    h.sync_hid(false);
    assert_eq!(drain_hid_dgrams(&rx), vec!["MT 2 0 0 240 240 1 0 560 240"]);
    assert_eq!(h.hid_sender.send_err_count(), 0);

    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wave14_native_touch_preserves_100hz_hardware_evdev_timestamps_within_single_frame() {
    let dir = short_tmp_dir("w14");
    let hid_sender = Arc::new(CarPlayHidSender::open_at(dir.join("hid.sock")));
    let mut input =
        InputPipeline::spawn_with_hid(dir.clone(), None, hid_sender).expect("spawn InputPipeline");
    let ui_rec = FlightEmitter::new("w14-test");
    let mut engine = KodoEngine::new_live();
    engine.step(0.6, 1.0);
    engine.handle_input(KodoInput::GoScreen(Screen::Settings), 1.0);
    engine.handle_input(KodoInput::CommanderRotate(1), 1.02);
    engine.step(0.016, 1.04);

    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let mut in_live_carplay = false;
    let compute_live = |e: &KodoEngine| e.frame().screen == Screen::CarPlay;

    let events = [
        MzdInputEvent::touch(5_000, 0, InputPhase::Down, 320, 380, 1),
        MzdInputEvent::touch(5_010, 0, InputPhase::Move, 320, 368, 2),
        MzdInputEvent::touch(5_020, 0, InputPhase::Move, 320, 356, 3),
        MzdInputEvent::touch(5_030, 0, InputPhase::Move, 320, 344, 4),
        MzdInputEvent::touch(5_040, 0, InputPhase::Up, 320, 344, 5),
    ];
    let mut targets = InputTargets {
        ui_rec: &ui_rec,
        subsys: &mut subsys,
        audio_player: None,
        engine: &mut engine,
    };
    input.dispatch_l1_batch(
        &events,
        make_clock(Instant::now(), 5_040, 5.0),
        &mut in_live_carplay,
        &mut targets,
        &compute_live,
    );
    let y_at_release = engine.frame().set_scroll_y;
    assert!(y_at_release > 25.0);
    for i in 1..=30 {
        engine.step(1.0 / 60.0, 5.0 + (i as f64) / 60.0);
    }
    assert!(engine.frame().set_scroll_y > y_at_release + 100.0);
    drop(input);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wave16b_sync_carplay_hid_live_bridge_handoff_zero_double_release_on_reverse() {
    let dir = short_tmp_dir("w16b");
    let input_sock = dir.join(INPUT_SOCK_FILE);
    let hid_sock = dir.join("hid.sock");

    let mut server = InputServer::bind(&input_sock).unwrap();
    let hid_rx = UnixDatagram::bind(&hid_sock).unwrap();
    hid_rx.set_nonblocking(true).unwrap();

    let hid_sender = Arc::new(CarPlayHidSender::open_at(hid_sock));
    let client = InputClient::connect(&input_sock).unwrap();
    let input = InputPipeline::spawn_with_hid(dir.clone(), Some(client), hid_sender)
        .expect("spawn InputPipeline");
    let wait_dl = Instant::now() + Duration::from_secs(1);
    while server.client_count() == 0 && Instant::now() < wait_dl {
        server.accept_ready();
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(server.client_count(), 1);

    let ui_rec = FlightEmitter::new("w16b-test");
    input.sync_carplay_hid_live(true, &ui_rec);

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

    input.sync_carplay_hid_live(false, &ui_rec);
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

    drop(input);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn critical_warning_modal_over_live_carplay_intercepts_input_ok_and_details_cleanly() {
    let dir = short_tmp_dir("crit1");
    let mut h = InputHarness::new_live_carplay(
        ButtonRouterConfig::default(),
        dir.clone(),
        dir.join("unused.sock"),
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
        h.engine.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    let live = compute_modal_aware_live(&h.engine);
    h.sync_hid(live);
    assert!(!h.in_live_carplay);

    h.dispatch_event(
        MzdInputEvent::button(1_200, MzdCarKey::CommanderPush, true, 1),
        1_200,
        1.2,
    );
    assert_eq!(h.engine.frame().confirm.active, None);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);
    assert!(h.in_live_carplay);

    h.engine.handle_input(KodoInput::ClearVehicleWarnings, 1.3);
    h.engine
        .handle_input(KodoInput::VehicleWarningsUpdated(oil_ev), 1.4);
    let live = compute_modal_aware_live(&h.engine);
    h.sync_hid(live);
    assert!(!h.in_live_carplay);

    h.dispatch_event(
        MzdInputEvent::rotary(1_500, RotaryId::Commander, 1, 2),
        1_500,
        1.5,
    );
    assert_eq!(h.engine.frame().confirm.focus_idx, 1);

    h.dispatch_event(
        MzdInputEvent::button(1_600, MzdCarKey::CommanderPush, true, 3),
        1_600,
        1.6,
    );
    assert_eq!(h.engine.frame().confirm.active, None);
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
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn critical_warning_modal_intercepts_favorites_and_cancels_inflight_home_hold() {
    let dir = short_tmp_dir("crit2");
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
        let mut h =
            InputHarness::new_live_carplay(cfg, dir.clone(), dir.join("fav-unused.sock"), false);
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
        let live = compute_modal_aware_live(&h.engine);
        h.sync_hid(live);
        assert!(!h.in_live_carplay);

        h.dispatch_event(
            MzdInputEvent::button(1_200, MzdCarKey::Favorites, true, 1),
            1_200,
            1.2,
        );
        assert_eq!(
            h.engine.frame().confirm.active,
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
        assert_eq!(h.engine.frame().confirm.active, None);
        assert_eq!(h.engine.frame().screen, Screen::CarPlay);
        assert_eq!(h.subsys.modes.screen_owner(), Entity::Controller);
        assert!(h.in_live_carplay);
    }

    let mut h = InputHarness::new_live_carplay(
        ButtonRouterConfig::default(),
        dir.clone(),
        dir.join("home-unused.sock"),
        false,
    );
    h.subsys
        .handle_button(MzdCarKey::Home, true, 1_500, &mut h.engine, 1.5);
    h.engine
        .handle_input(KodoInput::VehicleWarningsUpdated(crit_oil), 1.6);
    assert_eq!(
        h.engine.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    h.subsys.outbox_continuity.clear();
    h.subsys.outbox_directives.clear();

    h.subsys.tick(2_300, &mut h.engine, 2.3);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);
    assert_eq!(
        h.engine.frame().confirm.active,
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
        h.engine.frame().confirm.active,
        Some(ConfirmKind::CriticalWarning {
            id: WarningId::OilPressure
        })
    );
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn carplay_active_finger_drag_never_fabricates_touch_down_on_critical_warning_modal() {
    let dir = short_tmp_dir("crit3");
    let mut h = InputHarness::new_live_carplay(
        ButtonRouterConfig::default(),
        dir.clone(),
        dir.join("touch-unused.sock"),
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
    assert!(!h.input.native_touch_down());

    h.engine.handle_input(
        KodoInput::VehicleWarningsUpdated(VehicleWarningsEvent {
            valid_mask: WARN_SRC_0157,
            warning_bits_lo: WARN_OIL_PRESSURE,
            ..Default::default()
        }),
        1.115,
    );
    let live = compute_modal_aware_live(&h.engine);
    h.sync_hid(live);
    assert!(!h.in_live_carplay);
    assert_eq!(
        h.engine.frame().confirm.active,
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
    assert!(!h.input.native_touch_down());
    assert_eq!(
        h.engine.frame().confirm.active,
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
    assert!(!h.input.native_touch_down());
    assert_eq!(
        h.engine.frame().confirm.active,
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
    assert_eq!(h.engine.frame().confirm.active, None);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);
    assert!(h.in_live_carplay);
    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}

struct TestSineFactory;

impl PcmSourceFactory for TestSineFactory {
    fn open(&self, track: &TrackMetadata) -> std::io::Result<Box<dyn PcmSource>> {
        Ok(Box::new(StaticPcmSource::sine(
            48_000,
            track.duration_ms.max(2_000),
            440.0,
            0.75,
        )))
    }
}

fn wait_until_cond(timeout_ms: u64, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        thread::sleep(Duration::from_millis(2));
    }
    cond()
}

#[test]
fn resume_native_usb_audio_directive_only_resumes_when_source_is_usb() {
    let dir = short_tmp_dir("usbres");
    let mut h = InputHarness::new_live_carplay(
        ButtonRouterConfig::default(),
        dir.clone(),
        dir.join("usb-unused.sock"),
        false,
    );
    let ctrl = PlaybackController::new(
        MockAudioSink::default(),
        TestSineFactory,
        RmsConfig::default(),
    );
    let player = UsbAudioPlayer::with_controller(ctrl, Duration::from_millis(2));
    player.load_tracks(vec![TrackMetadata {
        path: PathBuf::from("/mnt/usb/01_test.wav"),
        file_name: "01_test.wav".into(),
        format: AudioFormat::Wav,
        title: "Test Track".into(),
        artist: "Artist".into(),
        album: "Album".into(),
        track_number: Some(1),
        year: Some(2026),
        sample_rate_hz: 48_000,
        channels: 2,
        bits_per_sample: 16,
        bitrate_kbps: Some(1536),
        duration_ms: 20_000,
        format_badge: "16-BIT · WAV".into(),
    }]);
    player.play_index(0);
    assert!(wait_until_cond(500, || player.is_playing()));
    let _ = player.drain_hal_commands();
    h.audio_player = Some(player);

    // Pause USB via transient focus loss (e.g., incoming call / Siri).
    h.subsys
        .push_directive(DaemonDirective::PauseNativeUsbAudio);
    {
        let mut targets = InputTargets {
            ui_rec: &h.ui_rec,
            subsys: &mut h.subsys,
            audio_player: h.audio_player.as_mut(),
            engine: &mut h.engine,
        };
        h.input.drain_directives(&mut targets, 2.0);
    }
    assert!(wait_until_cond(500, || {
        h.audio_player
            .as_ref()
            .unwrap()
            .drain_hal_commands()
            .contains(&HalCommand::SetAudioFocus {
                stream: MzdAudioStream::Media,
                active: false,
            })
    }));
    assert!(!h.audio_player.as_ref().unwrap().is_playing());

    // When active source is FM, ResumeNativeUsbAudio MUST be a no-op (never steal FM focus).
    h.engine
        .handle_input(KodoInput::SetAudioSource(AudioSource::Fm), 2.1);
    assert_eq!(h.engine.frame().audio.source, AudioSource::Fm);
    h.subsys
        .push_directive(DaemonDirective::ResumeNativeUsbAudio);
    {
        let mut targets = InputTargets {
            ui_rec: &h.ui_rec,
            subsys: &mut h.subsys,
            audio_player: h.audio_player.as_mut(),
            engine: &mut h.engine,
        };
        h.input.drain_directives(&mut targets, 2.2);
    }
    thread::sleep(Duration::from_millis(30));
    assert!(!h.audio_player.as_ref().unwrap().is_playing());
    assert!(
        h.audio_player
            .as_ref()
            .unwrap()
            .drain_hal_commands()
            .is_empty()
    );

    // When active source is USB, ResumeNativeUsbAudio resumes playback & re-requests Media focus.
    h.engine
        .handle_input(KodoInput::SetAudioSource(AudioSource::Usb), 2.3);
    assert_eq!(h.engine.frame().audio.source, AudioSource::Usb);
    h.subsys
        .push_directive(DaemonDirective::ResumeNativeUsbAudio);
    {
        let mut targets = InputTargets {
            ui_rec: &h.ui_rec,
            subsys: &mut h.subsys,
            audio_player: h.audio_player.as_mut(),
            engine: &mut h.engine,
        };
        h.input.drain_directives(&mut targets, 2.4);
    }
    assert!(wait_until_cond(500, || h
        .audio_player
        .as_ref()
        .unwrap()
        .is_playing()));
    let resumed_cmds = h.audio_player.as_ref().unwrap().drain_hal_commands();
    assert!(resumed_cmds.contains(&HalCommand::SetAudioFocus {
        stream: MzdAudioStream::Media,
        active: true,
    }));

    drop(h);
    let _ = std::fs::remove_dir_all(&dir);
}
