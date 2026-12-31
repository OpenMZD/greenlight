// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for display power wake/sleep sync, starter-crank ride-through, cancelled-quiesce
//! CarPlay recovery, hardware LVDS PWM backlight choreography, and HAL reconnect handshake.

use super::{make_bt_device, make_clock, settled_demand_eligible};
use crate::mzd_adapter::MzdGuestClient;
use crate::subsystems::unix_ipc::ContinuityIpcBridge;
use crate::subsystems::{CANCELLED_QUIESCE_AP_SETTLE_MS, GuestSubsystems};
use crate::supervisor::boot_waterfall::{
    BootRevealMode, BootWaterfall, ColdBootEngineConfig, classify_boot_reveal_mode,
    prepare_cold_boot_engine,
};
use crate::supervisor::power::{
    BacklightScaleSync, ColdBootBacklightConfig, DisplayPowerSync, PowerWakeInput,
    ShutdownDisconnectOutcome, apply_power_wake_sleep, handle_hal_hello_guest_ready,
    send_shutdown_carplay_disconnect,
};
use crate::supervisor::vehicle_echo::{
    PendingHalAckTracker, send_hal_cmd_tracked, signal_guest_ready_tracked,
};
use crate::supervisor::video::camera::resolve_reverse_camera_signal;
use greenlight_carplay::{
    ButtonRouterConfig, CallDirection, CallStatus, CarPlayCallState, ContinuityCommand,
    ContinuityEvent, ContinuityMessage, ContinuityUnixConn,
};
use greenlight_kodo::state::{
    AudioStream as KodoAudioStream, BootVeilPhase, KodoEngine, KodoInput, PairedDeviceUi, Screen,
    StackStr,
};
use greenlight_recorder::FlightEmitter;
use mzd_protocol::{
    CapabilitySupport, DisplayPowerMode, GUEST_CAP_REVERSE_RENDER, GuestStorageBacking,
    GuestStorageInfo, HAL_SOCK_FILE, HalCommand, HalConn, HalFrame, HalHello, HalServer,
    INPUT_SOCK_FILE, InputServer, MzdFlags, PowerPhase, STATE_SHM_FILE, StateShmWriter,
    StateSnapshot, VehicleRegion,
};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

fn cold_sleep_cfg(initial_should_sleep: bool) -> ColdBootEngineConfig {
    ColdBootEngineConfig {
        init_rev: false,
        init_cam_locked: false,
        init_cam_warming: false,
        initial_should_sleep,
    }
}

fn bl_cfg(
    boot_veil_active: bool,
    init_rev: bool,
    stealth_prewake_boot: bool,
) -> ColdBootBacklightConfig {
    ColdBootBacklightConfig {
        boot_veil_active,
        init_rev,
        stealth_prewake_boot,
    }
}

fn wake_input<'a>(
    dmabuf_live: bool,
    now_ms: u64,
    elapsed_s: f64,
    snap: &'a StateSnapshot,
    day_brightness_pct: u8,
) -> PowerWakeInput<'a> {
    PowerWakeInput {
        awake: true,
        rev_hw: false,
        dmabuf_live,
        clock: make_clock(Instant::now(), now_ms, elapsed_s),
        snap,
        day_brightness_pct,
    }
}

struct CleanupDir(PathBuf);
impl Drop for CleanupDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_test_hello(guest_dir: &Path) -> HalHello {
    HalHello {
        board_id: "mazda-gen1-w22c-test".into(),
        display: [800, 480],
        has_backup_camera: true,
        has_carplay: true,
        has_tuner: true,
        has_hud: false,
        hud_support: CapabilitySupport::Verified,
        hud_live_tx_enabled: false,
        bose_amp: true,
        max_volume: 63,
        region: VehicleRegion::NorthAmerica,
        boot1_bytes: 0,
        verified_eq_mask: 0,
        verified_bcm_mask: 0,
        audio_eq: Vec::new(),
        vehicle_settings: Vec::new(),
        guest_storage: GuestStorageInfo {
            path: guest_dir.to_string_lossy().into_owned(),
            backing: GuestStorageBacking::Memory,
            quota_bytes: 16 * 1024 * 1024,
        },
    }
}

fn drain_server_cmds(conn: &mut HalConn) -> Vec<HalCommand> {
    let mut cmds = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(50);
    loop {
        match conn.try_recv() {
            Ok(Some(HalFrame::Command { cmd, .. })) => cmds.push(cmd),
            Ok(Some(_)) => {}
            Ok(None) => {
                if !cmds.is_empty() || Instant::now() >= deadline {
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }
            Err(_) => break,
        }
    }
    cmds
}

#[test]
fn display_power_sync_wakes_on_acc_on_without_aborting_manual_sleep() {
    let mut snap = StateSnapshot {
        seq: 1,
        flags: MzdFlags::ACC_ON,
        ..Default::default()
    };
    let mut sync = DisplayPowerSync::from_initial_snapshot(&snap);
    assert!(!sync.initial_should_sleep());

    assert!(!sync.on_screen_off_observed(false, &snap));
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Awake, &snap),
        (None, false)
    );

    snap.flags |= MzdFlags::SCREEN_OFF;
    assert!(!sync.on_screen_off_observed(true, &snap));
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Awake, &snap),
        (None, false)
    );

    snap.flags &= !MzdFlags::SCREEN_OFF;
    assert!(sync.on_screen_off_observed(false, &snap));

    snap.flags = MzdFlags::QUIESCING;
    snap.power_phase = PowerPhase::Quiescing as u8;
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Quiescing, &snap),
        (Some(false), false)
    );
    snap.flags |= MzdFlags::SCREEN_OFF;
    assert!(!sync.on_screen_off_observed(true, &snap));

    snap.flags = MzdFlags::ACC_ON;
    snap.power_phase = PowerPhase::Running as u8;
    assert!(sync.on_screen_off_observed(false, &snap));
    assert!(sync.is_power_awake());
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Awake, &snap),
        (None, false)
    );

    snap.flags = MzdFlags::SCREEN_OFF | MzdFlags::QUIESCING;
    snap.power_phase = PowerPhase::Quiescing as u8;
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Quiescing, &snap),
        (Some(false), false)
    );
    assert!(!sync.on_screen_off_observed(true, &snap));
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Awake, &snap),
        (Some(true), true)
    );
    snap.flags = MzdFlags::ACC_ON;
    snap.power_phase = PowerPhase::Running as u8;
    assert!(sync.on_screen_off_observed(false, &snap));

    snap.flags = MzdFlags::QUIESCING;
    snap.power_phase = PowerPhase::Quiescing as u8;
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Quiescing, &snap),
        (Some(false), false)
    );
    snap.flags = MzdFlags::ACC_ON;
    snap.power_phase = PowerPhase::Running as u8;
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Awake, &snap),
        (Some(true), false)
    );

    let sleeping_snap = StateSnapshot {
        seq: 2,
        flags: MzdFlags::ACC_ON | MzdFlags::SCREEN_OFF,
        ..Default::default()
    };
    assert!(DisplayPowerSync::from_initial_snapshot(&sleeping_snap).initial_should_sleep());
}

#[test]
fn wave11_display_power_sync_stealth_prewake_to_acc_on_awake() {
    let mut snap = StateSnapshot {
        seq: 1,
        flags: MzdFlags::STEALTH_DARK,
        ..Default::default()
    };
    let mut sync = DisplayPowerSync::from_initial_snapshot(&snap);
    assert!(sync.initial_should_sleep());
    assert!(!sync.is_power_awake());

    snap.flags = MzdFlags::ACC_ON;
    snap.power_phase = PowerPhase::Running as u8;
    let (wake_opt, _) = sync.on_power_event(DisplayPowerMode::Awake, &snap);
    assert_eq!(wake_opt, Some(true));
    assert!(sync.is_power_awake());

    snap.flags = MzdFlags::QUIESCING;
    snap.power_phase = PowerPhase::Quiescing as u8;
    let (sleep_opt, _) = sync.on_power_event(DisplayPowerMode::Quiescing, &snap);
    assert_eq!(sleep_opt, Some(false));
    assert!(!sync.is_power_awake());
}

#[test]
fn wave17a_shutdown_requested_sends_disconnect_session_preserving_bt_last() {
    let dir = std::env::temp_dir().join(format!(
        "gl-w17a-shutdown-disconnect-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sock_path = dir.join("control.sock");

    let listener = UnixListener::bind(&sock_path).unwrap();
    listener.set_nonblocking(true).unwrap();

    let mut bridge = ContinuityIpcBridge::connect_at(&sock_path);
    assert!(bridge.is_connected());
    let (peer_stream, _) = listener.accept().unwrap();
    peer_stream
        .set_read_timeout(Some(Duration::from_millis(250)))
        .unwrap();
    let mut server = ContinuityUnixConn::new(peer_stream);

    assert_eq!(
        send_shutdown_carplay_disconnect(Some(&mut bridge), 42_000),
        ShutdownDisconnectOutcome {
            sent_disconnect: true,
            unix_dropped: false,
        }
    );
    let env = server.recv().unwrap().expect("expected DisconnectSession");
    assert_eq!(env.ts_ms, 42_000);
    assert_eq!(
        env.body,
        ContinuityMessage::Command(ContinuityCommand::DisconnectSession {
            clear_bt_last: false,
            bt_mac: None,
        })
    );
    let env2 = server
        .recv()
        .unwrap()
        .expect("expected SetAudioOutputReady(false)");
    assert_eq!(env2.ts_ms, 42_000);
    assert_eq!(
        env2.body,
        ContinuityMessage::Command(ContinuityCommand::SetAudioOutputReady { ready: false })
    );

    assert_eq!(
        send_shutdown_carplay_disconnect(None, 42_100),
        ShutdownDisconnectOutcome::default()
    );

    let missing_sock = dir.join("missing.sock");
    let mut disconnected_bridge = ContinuityIpcBridge::connect_at(&missing_sock);
    assert!(!disconnected_bridge.is_connected());
    assert_eq!(
        send_shutdown_carplay_disconnect(Some(&mut disconnected_bridge), 42_200),
        ShutdownDisconnectOutcome::default()
    );

    drop(bridge);
    let _ = std::fs::remove_dir_all(&dir);
}

fn verify_stealth_prewake_backlight_ramps() {
    let mut bl_pw = BacklightScaleSync::new();
    let mut eng_pw = KodoEngine::new_live();
    eng_pw.set_paired_devices(&[PairedDeviceUi::new("Alexander’s iPhone", false, true)]);
    assert!(!prepare_cold_boot_engine(&mut eng_pw, cold_sleep_cfg(true)));
    assert_eq!(
        bl_pw.initial_cold_boot_cmd(bl_cfg(false, false, true)),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 0,
            ramp_ms: 0,
        })
    );
    assert_eq!(bl_pw.sync_for_frame(eng_pw.frame(), false), None);
    assert_eq!(
        bl_pw.on_hal_reconnect(eng_pw.frame(), false),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 0,
            ramp_ms: 0,
        })
    );
    eng_pw.handle_input(KodoInput::WakeSleep { awake: true }, 2.0);
    assert_eq!(
        bl_pw.sync_for_frame(eng_pw.frame(), false),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 50,
            ramp_ms: 380,
        })
    );

    let mut bl_pw_home = BacklightScaleSync::new();
    let mut eng_pw_home = KodoEngine::new_live();
    assert!(!prepare_cold_boot_engine(
        &mut eng_pw_home,
        cold_sleep_cfg(true)
    ));
    assert_eq!(
        bl_pw_home.initial_cold_boot_cmd(bl_cfg(false, false, true)),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 0,
            ramp_ms: 0,
        })
    );
    assert_eq!(bl_pw_home.sync_for_frame(eng_pw_home.frame(), false), None);

    let mut bl_pw_timeout = BacklightScaleSync::new();
    assert_eq!(
        bl_pw_timeout.initial_cold_boot_cmd(bl_cfg(false, false, true)),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 0,
            ramp_ms: 0,
        })
    );
    assert_eq!(
        bl_pw_timeout.on_shutdown_reset(),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 100,
            ramp_ms: 0,
        })
    );

    eng_pw_home.handle_input(KodoInput::WakeSleep { awake: true }, 2.0);
    assert_eq!(
        bl_pw_home.sync_for_frame(eng_pw_home.frame(), false),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 100,
            ramp_ms: 280,
        })
    );

    assert_eq!(
        bl_pw.on_shutdown_reset(),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 100,
            ramp_ms: 0,
        })
    );
    assert_eq!(bl_pw.on_shutdown_reset(), None);
}

#[test]
fn wave22c_backlight_scale_choreography_cold_boot_veil_exit_night_reverse_and_prewake() {
    let mut bl_day = BacklightScaleSync::new();
    assert_eq!(
        bl_day.initial_cold_boot_cmd(bl_cfg(true, false, false)),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 50,
            ramp_ms: 380,
        })
    );
    let mut eng = KodoEngine::new_live();
    eng.set_paired_devices(&[PairedDeviceUi::new("Alexander’s iPhone", false, true)]);
    assert!(eng.try_arm_boot_veil());
    assert_eq!(bl_day.sync_for_frame(eng.frame(), false), None);

    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: KodoAudioStream::Music,
            latched_stream: KodoAudioStream::Music,
            level: 28,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        0.5,
    );
    assert_eq!(bl_day.sync_for_frame(eng.frame(), false), None);

    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, 1.0);
    assert_eq!(
        bl_day.sync_for_frame(eng.frame(), true),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 100,
            ramp_ms: 0,
        })
    );
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, 2.0);
    assert_eq!(
        bl_day.sync_for_frame(eng.frame(), false),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 50,
            ramp_ms: 240,
        })
    );

    eng.handle_input(KodoInput::CarPlayConnected(true), 2.5);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 2.6);
    assert_eq!(eng.boot_veil_phase(), BootVeilPhase::ExitingToCarPlay);
    assert_eq!(
        bl_day.sync_for_frame(eng.frame(), false),
        None,
        "Stage A ExitingToCarPlay must hold 50% steady until crest finishes fading to black"
    );
    for i in 0..10 {
        eng.step(1.0 / 60.0, 2.6 + f64::from(i + 1) / 60.0);
    }
    assert_eq!(eng.boot_veil_phase(), BootVeilPhase::Inactive);
    assert_eq!(
        bl_day.sync_for_frame(eng.frame(), false),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 100,
            ramp_ms: 320,
        })
    );
    assert_eq!(bl_day.sync_for_frame(eng.frame(), false), None);

    let mut bl_home = BacklightScaleSync::new();
    assert_eq!(
        bl_home.initial_cold_boot_cmd(bl_cfg(false, false, false)),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 100,
            ramp_ms: 280,
        })
    );

    let mut bl_rev = BacklightScaleSync::new();
    assert_eq!(
        bl_rev.initial_cold_boot_cmd(bl_cfg(false, true, false)),
        None
    );

    verify_stealth_prewake_backlight_ramps();
}

fn verify_cold_boot_veil_hal_wire(
    dir: &Path,
    guest_dir: &Path,
    inp_srv: &mut InputServer,
    hal_srv: &HalServer,
) {
    let mut mzd = MzdGuestClient::new(dir);
    assert!(mzd.connect_with_wait(Duration::from_millis(50)));
    let _ = inp_srv.accept_ready();
    let mut srv_conn = hal_srv
        .accept_nonblocking()
        .unwrap()
        .expect("server accepts cold-boot hal.sock");
    srv_conn.send_hello(make_test_hello(guest_dir)).unwrap();

    let mut eng = KodoEngine::new_live();
    eng.set_paired_devices(&[PairedDeviceUi::new("Alexander’s iPhone", false, true)]);
    assert!(prepare_cold_boot_engine(&mut eng, cold_sleep_cfg(false)));

    let mut bl = BacklightScaleSync::new();
    let mut tracker = PendingHalAckTracker::default();
    let init_cmd = bl
        .initial_cold_boot_cmd(bl_cfg(eng.is_boot_veil_active(), false, false))
        .expect("cold-boot Veil ramp cmd");
    let init_bl_id = send_hal_cmd_tracked(&mut mzd, &mut tracker, init_cmd)
        .expect("tracked cold-boot SetBacklightScale");
    assert_eq!(tracker.take(init_bl_id), Some("SetBacklightScale"));
    assert!(signal_guest_ready_tracked(
        &mut mzd,
        &mut tracker,
        GUEST_CAP_REVERSE_RENDER
    ));
    assert!(mzd.is_guest_ready_sent());
    assert_eq!(tracker.take(init_bl_id + 1), Some("GuestReady"));

    assert_eq!(
        drain_server_cmds(&mut srv_conn),
        vec![
            HalCommand::SetBacklightScale {
                scale_pct: 50,
                ramp_ms: 380,
            },
            HalCommand::GuestReady {
                caps: GUEST_CAP_REVERSE_RENDER,
            },
        ]
    );

    let mut frames = Vec::new();
    mzd.drain_hal(&mut frames);
    assert!(matches!(frames.as_slice(), [HalFrame::Hello(_)]));
    handle_hal_hello_guest_ready(
        &mut mzd,
        &mut tracker,
        &mut bl,
        eng.frame(),
        false,
        GUEST_CAP_REVERSE_RENDER,
    );
    assert!(
        matches!(srv_conn.try_recv(), Ok(None)),
        "initial HalFrame::Hello MUST NOT stomp active 380 ms cold-boot ramp"
    );

    drop(srv_conn);
    mzd.drain_hal(&mut frames);
    assert!(!mzd.is_connected());
    mzd.maybe_reconnect();
    assert!(mzd.is_connected());
    assert!(!mzd.is_guest_ready_sent());

    let mut srv_conn2 = hal_srv
        .accept_nonblocking()
        .unwrap()
        .expect("server accepts reconnected hal.sock");
    srv_conn2.send_hello(make_test_hello(guest_dir)).unwrap();
    mzd.drain_hal(&mut frames);
    assert!(matches!(frames.as_slice(), [HalFrame::Hello(_)]));
    tracker.clear();
    handle_hal_hello_guest_ready(
        &mut mzd,
        &mut tracker,
        &mut bl,
        eng.frame(),
        false,
        GUEST_CAP_REVERSE_RENDER,
    );
    assert!(mzd.is_guest_ready_sent());
    assert_eq!(tracker.entries.len(), 2);
    assert_eq!(tracker.entries[0].1, "SetBacklightScale");
    assert_eq!(tracker.entries[1].1, "GuestReady");
    assert_eq!(
        drain_server_cmds(&mut srv_conn2),
        vec![
            HalCommand::SetBacklightScale {
                scale_pct: 50,
                ramp_ms: 0,
            },
            HalCommand::GuestReady {
                caps: GUEST_CAP_REVERSE_RENDER,
            },
        ]
    );
}

fn verify_stealth_prewake_hal_wire(
    dir: &Path,
    guest_dir: &Path,
    inp_srv: &mut InputServer,
    hal_srv: &HalServer,
) {
    let mut mzd_pw = MzdGuestClient::new(dir);
    assert!(mzd_pw.connect_with_wait(Duration::from_millis(50)));
    let _ = inp_srv.accept_ready();
    let mut srv_pw = hal_srv
        .accept_nonblocking()
        .unwrap()
        .expect("server accepts stealth pre-wake hal.sock");
    srv_pw.send_hello(make_test_hello(guest_dir)).unwrap();

    let mut eng_pw = KodoEngine::new_live();
    eng_pw.set_paired_devices(&[PairedDeviceUi::new("Alexander’s iPhone", false, true)]);
    assert!(!prepare_cold_boot_engine(&mut eng_pw, cold_sleep_cfg(true)));

    let mut bl_pw = BacklightScaleSync::new();
    let pw_init = bl_pw
        .initial_cold_boot_cmd(bl_cfg(eng_pw.is_boot_veil_active(), false, true))
        .expect("stealth pre-wake must pin 0% before GuestReady");
    assert!(mzd_pw.send_cmd(pw_init).is_some());
    assert!(mzd_pw.signal_guest_ready(GUEST_CAP_REVERSE_RENDER));

    assert_eq!(
        drain_server_cmds(&mut srv_pw),
        vec![
            HalCommand::SetBacklightScale {
                scale_pct: 0,
                ramp_ms: 0,
            },
            HalCommand::GuestReady {
                caps: GUEST_CAP_REVERSE_RENDER,
            },
        ]
    );

    let mut frames = Vec::new();
    mzd_pw.drain_hal(&mut frames);
    assert!(matches!(frames.as_slice(), [HalFrame::Hello(_)]));
    let mut tracker_pw = PendingHalAckTracker::default();
    handle_hal_hello_guest_ready(
        &mut mzd_pw,
        &mut tracker_pw,
        &mut bl_pw,
        eng_pw.frame(),
        false,
        GUEST_CAP_REVERSE_RENDER,
    );
    assert!(matches!(srv_pw.try_recv(), Ok(None)));
    assert_eq!(bl_pw.sync_for_frame(eng_pw.frame(), false), None);

    eng_pw.handle_input(KodoInput::WakeSleep { awake: true }, 2.0);
    let wake_cmd = bl_pw
        .sync_for_frame(eng_pw.frame(), false)
        .expect("ACC ON from stealth pre-wake ramps UP to 50%");
    assert!(mzd_pw.send_cmd(wake_cmd).is_some());
    assert_eq!(
        drain_server_cmds(&mut srv_pw),
        vec![HalCommand::SetBacklightScale {
            scale_pct: 50,
            ramp_ms: 380,
        }]
    );

    eng_pw.handle_input(KodoInput::CarPlayConnected(true), 4.0);
    eng_pw.handle_input(KodoInput::CarPlayVideoReady(true), 4.1);
    assert_eq!(bl_pw.sync_for_frame(eng_pw.frame(), false), None);
    for i in 0..10 {
        eng_pw.step(1.0 / 60.0, 4.1 + f64::from(i + 1) / 60.0);
    }
    let exit_cmd = bl_pw
        .sync_for_frame(eng_pw.frame(), false)
        .expect("Stage B CarPlay lift ramps Veil exit to 100%");
    assert!(mzd_pw.send_cmd(exit_cmd).is_some());
    assert_eq!(
        drain_server_cmds(&mut srv_pw),
        vec![HalCommand::SetBacklightScale {
            scale_pct: 100,
            ramp_ms: 320,
        }]
    );
}

#[test]
fn wave22c_p1_1_and_p1_2_hal_wire_handshake_preserves_cold_ramp_and_stealth_prewake_zero() {
    static WIRE_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    let seq = WIRE_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("gl-w22c-hal-wire-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp run dir");
    let _guard = CleanupDir(dir.clone());

    let init_snap = StateSnapshot {
        flags: MzdFlags::HAL_READY,
        backlight_pct: 80,
        volume: 20,
        max_volume: 63,
        ..Default::default()
    };
    let _shm_w = StateShmWriter::create(&dir.join(STATE_SHM_FILE), &init_snap).unwrap();
    let mut inp_srv = InputServer::bind(&dir.join(INPUT_SOCK_FILE)).unwrap();
    let hal_srv = HalServer::bind(&dir.join(HAL_SOCK_FILE)).unwrap();
    let guest_dir = dir.join("guest");

    verify_cold_boot_veil_hal_wire(&dir, &guest_dir, &mut inp_srv, &hal_srv);
    verify_stealth_prewake_hal_wire(&dir, &guest_dir, &mut inp_srv, &hal_srv);
}

fn setup_prewake_carplay_session(
    with_video_ready: bool,
) -> (KodoEngine, BacklightScaleSync, GuestSubsystems) {
    let mut eng = KodoEngine::new_live();
    eng.set_paired_devices(&[PairedDeviceUi::new("Alexander’s iPhone", false, true)]);
    assert!(!prepare_cold_boot_engine(&mut eng, cold_sleep_cfg(true)));
    let mut bl = BacklightScaleSync::new();
    assert_eq!(
        bl.initial_cold_boot_cmd(bl_cfg(false, false, true)),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 0,
            ramp_ms: 0,
        })
    );
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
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
    if with_video_ready {
        eng.handle_input(KodoInput::CarPlayVideoReady(true), 6.0);
    }
    (eng, bl, subsys)
}

#[test]
fn wave23b_prewake_direct_carplay_pwm_320ms_and_boot_reveal_classifier() {
    let snap = StateSnapshot {
        backlight_pct: 80,
        ..Default::default()
    };
    let waterfall = BootWaterfall::new(FlightEmitter::new("w23b-test"));

    let (mut eng, mut bl, mut subsys) = setup_prewake_carplay_session(true);
    assert_eq!(bl.sync_for_frame(eng.frame(), false), None);

    let mut acc_emitted = false;
    apply_power_wake_sleep(
        wake_input(true, 24_500, 24.5, &snap, 80),
        &mut acc_emitted,
        &waterfall,
        &mut eng,
        &mut subsys,
    );
    assert!(acc_emitted);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(
        classify_boot_reveal_mode(eng.frame(), false),
        BootRevealMode::PrewakeDirectCarPlay
    );
    assert_eq!(
        bl.sync_for_frame(eng.frame(), false),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 100,
            ramp_ms: 320,
        })
    );
    for i in 0..24 {
        eng.step(1.0 / 60.0, 24.5 + f64::from(i + 1) / 60.0);
    }
    assert!(settled_demand_eligible(eng.frame()));

    let (mut eng_wait, mut bl_wait, mut subsys_wait) = setup_prewake_carplay_session(false);
    let mut acc_wait = false;
    apply_power_wake_sleep(
        wake_input(false, 6_000, 6.0, &snap, 80),
        &mut acc_wait,
        &waterfall,
        &mut eng_wait,
        &mut subsys_wait,
    );
    assert_eq!(
        classify_boot_reveal_mode(eng_wait.frame(), false),
        BootRevealMode::PrewakeDirectCarPlay
    );
    assert_eq!(
        bl_wait.sync_for_frame(eng_wait.frame(), false),
        None,
        "Pre-wake direct CarPlay must hold 0% PWM while first IDR is still arriving"
    );
    assert_eq!(
        bl_wait.on_hal_reconnect(eng_wait.frame(), false),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 0,
            ramp_ms: 0,
        })
    );
    eng_wait.handle_input(KodoInput::CarPlayVideoReady(true), 6.1);
    assert_eq!(eng_wait.frame().screen, Screen::CarPlay);
    assert_eq!(
        bl_wait.sync_for_frame(eng_wait.frame(), false),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 100,
            ramp_ms: 320,
        })
    );

    let eng_home = KodoEngine::new_live();
    assert_eq!(
        classify_boot_reveal_mode(eng_home.frame(), false),
        BootRevealMode::HomeZeroPhone
    );
    assert_eq!(
        classify_boot_reveal_mode(eng_home.frame(), true),
        BootRevealMode::Reverse
    );
    let mut eng_modal = KodoEngine::new_live();
    eng_modal.handle_input(
        KodoInput::SspConfirmRequest {
            device_name: StackStr::from_str_trunc("iPhone"),
            passkey: 123_456,
        },
        1.0,
    );
    assert_eq!(
        classify_boot_reveal_mode(eng_modal.frame(), false),
        BootRevealMode::Modal
    );
}

#[test]
fn wave25_cam_sig1_warmup_and_prewake_dark_idr_timeout_ramps_to_100pct() {
    assert_eq!(
        resolve_reverse_camera_signal(Some(1), 1, true, false, false),
        (false, true)
    );
    assert_eq!(
        resolve_reverse_camera_signal(Some(1), 1, false, false, false),
        (false, true)
    );
    assert_eq!(
        resolve_reverse_camera_signal(Some(2), 2, true, true, false),
        (true, false)
    );

    let mut eng = KodoEngine::new_live();
    eng.set_paired_devices(&[PairedDeviceUi::new("Alexander’s iPhone", false, true)]);
    assert!(!prepare_cold_boot_engine(&mut eng, cold_sleep_cfg(true)));
    let mut bl = BacklightScaleSync::new();
    assert_eq!(
        bl.initial_cold_boot_cmd(bl_cfg(false, false, true)),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 0,
            ramp_ms: 0,
        })
    );
    eng.handle_input(KodoInput::CarPlayConnected(true), 5.0);
    eng.handle_input(KodoInput::WakeSleep { awake: true }, 6.0);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(bl.sync_for_frame(eng.frame(), false), None);

    let mut t = 6.0;
    for _ in 0..250 {
        t += 1.0 / 60.0;
        eng.step(1.0 / 60.0, t);
    }
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(
        bl.sync_for_frame(eng.frame(), false),
        Some(HalCommand::SetBacklightScale {
            scale_pct: 100,
            ramp_ms: 280,
        })
    );
}

#[test]
fn wave25b_display_power_sync_ignores_redundant_prewake_dark_and_preserves_boot_veil() {
    let mut snap = StateSnapshot {
        seq: 1,
        flags: MzdFlags::STEALTH_DARK,
        backlight_pct: 80,
        ..Default::default()
    };
    let mut sync = DisplayPowerSync::from_initial_snapshot(&snap);
    assert!(sync.initial_should_sleep());
    assert!(!sync.is_power_awake());

    assert_eq!(
        sync.on_power_event(DisplayPowerMode::StealthDark, &snap),
        (None, false)
    );
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Quiescing, &snap),
        (None, false)
    );
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::StealthDark, &snap),
        (None, false)
    );
    assert!(!sync.is_power_awake());

    let mut eng = KodoEngine::new_live();
    eng.set_paired_devices(&[PairedDeviceUi::new("Alexander’s iPhone", false, true)]);
    assert!(!prepare_cold_boot_engine(
        &mut eng,
        cold_sleep_cfg(sync.initial_should_sleep())
    ));
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let waterfall = BootWaterfall::new(FlightEmitter::new("w25b-test"));
    let mut acc_emitted = false;

    for mode in [
        DisplayPowerMode::StealthDark,
        DisplayPowerMode::Quiescing,
        DisplayPowerMode::StealthDark,
    ] {
        let (wake_opt, clear_off) = sync.on_power_event(mode, &snap);
        assert_eq!((wake_opt, clear_off), (None, false));
    }

    snap.flags = MzdFlags::ACC_ON | MzdFlags::HAS_DISPLAY_POWER_MODE;
    snap.power_phase = PowerPhase::Running as u8;
    snap.display_power_mode = DisplayPowerMode::Awake as u8;
    let (wake_opt, clear_off) = sync.on_power_event(DisplayPowerMode::Awake, &snap);
    assert_eq!((wake_opt, clear_off), (Some(true), false));
    apply_power_wake_sleep(
        wake_input(false, 5_420, 5.42, &snap, 80),
        &mut acc_emitted,
        &waterfall,
        &mut eng,
        &mut subsys,
    );
    assert!(acc_emitted);
    assert!(eng.is_boot_veil_active());
    assert_eq!(
        classify_boot_reveal_mode(eng.frame(), false),
        BootRevealMode::BootVeil
    );

    snap.flags = MzdFlags::SCREEN_OFF | MzdFlags::QUIESCING | MzdFlags::HAS_DISPLAY_POWER_MODE;
    snap.power_phase = PowerPhase::Quiescing as u8;
    snap.display_power_mode = DisplayPowerMode::Quiescing as u8;
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Quiescing, &snap),
        (Some(false), false)
    );
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Quiescing, &snap),
        (None, false)
    );
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Awake, &snap),
        (Some(true), true)
    );
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Awake, &snap),
        (None, false)
    );
}

#[test]
fn display_power_sync_screen_off_wake_recovers_audio_output_ready() {
    let mut snap = StateSnapshot {
        seq: 1,
        flags: MzdFlags::STEALTH_DARK | MzdFlags::SCREEN_OFF,
        ..Default::default()
    };
    let mut sync = DisplayPowerSync::from_initial_snapshot(&snap);
    assert!(!sync.is_power_awake());
    assert!(sync.initial_should_sleep());

    let mut engine = KodoEngine::new_live();
    engine.handle_input(KodoInput::WakeSleep { awake: false }, 0.0);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.set_audio_output_ready(sync.is_power_awake());
    subsys.on_continuity_connected();
    subsys.outbox_continuity.clear();

    snap.seq = 2;
    snap.flags = MzdFlags::ACC_ON;
    assert!(sync.on_screen_off_observed(false, &snap));
    assert!(sync.is_power_awake());

    let wf = BootWaterfall::new(FlightEmitter::new("screen-off-wake-test"));
    let mut acc_emitted = false;
    apply_power_wake_sleep(
        wake_input(false, 2_500, 2.5, &snap, 70),
        &mut acc_emitted,
        &wf,
        &mut engine,
        &mut subsys,
    );
    // Supervisor reconciles audio_output_ready once per tick after HAL dispatch.
    subsys.set_audio_output_ready(crate::supervisor::power::resolve_audio_output_ready(
        &snap,
        sync.is_power_awake(),
        None,
    ));
    assert!(subsys.is_audio_output_ready());
    assert!(
        subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::SetAudioOutputReady { ready: true }))
    );

    let mut snap2 = StateSnapshot {
        seq: 1,
        flags: MzdFlags::STEALTH_DARK | MzdFlags::SCREEN_OFF,
        ..Default::default()
    };
    let mut sync2 = DisplayPowerSync::from_initial_snapshot(&snap2);
    let mut subsys2 = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys2.set_audio_output_ready(sync2.is_power_awake());
    subsys2.on_continuity_connected();
    subsys2.outbox_continuity.clear();
    snap2.seq = 2;
    snap2.flags = MzdFlags::ACC_ON;
    assert!(sync2.on_screen_off_observed(false, &snap2));
    assert!(sync2.is_power_awake());
    subsys2.set_audio_output_ready(sync2.is_power_awake());
    assert!(subsys2.is_audio_output_ready());
    assert!(
        subsys2
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::SetAudioOutputReady { ready: true }))
    );
}

fn verify_cold_start_and_power_hold(sync: &mut DisplayPowerSync, snap: &mut StateSnapshot) {
    snap.seq = 9;
    snap.flags = MzdFlags::POWER_HOLD_ACTIVE | MzdFlags::HAS_DISPLAY_POWER_MODE;
    snap.power_phase = PowerPhase::PowerHold as u8;
    snap.display_power_mode = DisplayPowerMode::Quiescing as u8;
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Quiescing, snap),
        (Some(false), false)
    );
    assert!(!sync.is_power_awake());

    // Authoritative `HAS_DISPLAY_POWER_MODE` StealthDark snapshot (e.g. Reverse pausing PreWake).
    let cold_stealth_debounce = StateSnapshot {
        seq: 1,
        flags: MzdFlags::STEALTH_DARK | MzdFlags::HAS_DISPLAY_POWER_MODE,
        power_phase: PowerPhase::AccOffDebounce as u8,
        display_power_mode: DisplayPowerMode::StealthDark as u8,
        ..Default::default()
    };
    let mut sync_cold = DisplayPowerSync::from_initial_snapshot(&cold_stealth_debounce);
    assert!(!sync_cold.is_power_awake());
    assert!(sync_cold.initial_should_sleep());
    assert_eq!(
        sync_cold.on_power_event(DisplayPowerMode::StealthDark, &cold_stealth_debounce),
        (None, false)
    );
    assert!(!sync_cold.is_power_awake());

    // Legacy snapshot without `HAS_DISPLAY_POWER_MODE` falls back via `derive_from_power_fields`.
    let cold_quiesce = StateSnapshot {
        seq: 1,
        flags: MzdFlags::ACC_ON | MzdFlags::QUIESCING,
        power_phase: PowerPhase::Quiescing as u8,
        ..Default::default()
    };
    assert!(!DisplayPowerSync::from_initial_snapshot(&cold_quiesce).is_power_awake());
}

#[test]
fn display_power_sync_rides_through_crank_sag_acc_off_debounce_and_sleeps_on_quiesce() {
    let mut snap = StateSnapshot {
        seq: 1,
        flags: MzdFlags::ACC_ON | MzdFlags::HAS_DISPLAY_POWER_MODE,
        power_phase: PowerPhase::Running as u8,
        display_power_mode: DisplayPowerMode::Awake as u8,
        ..Default::default()
    };
    let mut sync = DisplayPowerSync::from_initial_snapshot(&snap);
    assert!(sync.is_power_awake());
    assert!(!sync.initial_should_sleep());

    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.set_audio_output_ready(sync.is_power_awake());
    subsys.on_continuity_connected();
    subsys.outbox_continuity.clear();

    // Starter-crank `AccOffDebounce` is normalized by Layer 1 as `DisplayPowerMode::Awake`.
    snap.seq = 2;
    snap.flags = MzdFlags::HAS_DISPLAY_POWER_MODE;
    snap.power_phase = PowerPhase::AccOffDebounce as u8;
    snap.display_power_mode = DisplayPowerMode::Awake as u8;
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Awake, &snap),
        (None, false),
        "transient starter-crank AccOffDebounce (DisplayPowerMode::Awake) must ride through"
    );
    assert!(sync.is_power_awake());
    subsys.set_audio_output_ready(sync.is_power_awake());
    assert!(subsys.is_audio_output_ready());
    assert!(subsys.outbox_continuity.is_empty());

    snap.seq = 3;
    snap.flags = MzdFlags::ACC_ON | MzdFlags::HAS_DISPLAY_POWER_MODE;
    snap.power_phase = PowerPhase::Running as u8;
    snap.display_power_mode = DisplayPowerMode::Awake as u8;
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Awake, &snap),
        (None, false)
    );
    assert!(sync.is_power_awake());

    snap.seq = 4;
    snap.flags = MzdFlags::SCREEN_OFF | MzdFlags::HAS_DISPLAY_POWER_MODE;
    snap.power_phase = PowerPhase::AccOffDebounce as u8;
    snap.display_power_mode = DisplayPowerMode::Awake as u8;
    assert!(!sync.on_screen_off_observed(true, &snap));
    snap.seq = 5;
    snap.flags = MzdFlags::HAS_DISPLAY_POWER_MODE;
    assert!(sync.on_screen_off_observed(false, &snap));
    assert!(sync.is_power_awake());

    snap.seq = 6;
    snap.flags = MzdFlags::HAS_DISPLAY_POWER_MODE;
    snap.power_phase = PowerPhase::AccOffDebounce as u8;
    snap.display_power_mode = DisplayPowerMode::Awake as u8;
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Awake, &snap),
        (None, false)
    );
    snap.seq = 7;
    snap.flags = MzdFlags::QUIESCING | MzdFlags::HAS_DISPLAY_POWER_MODE;
    snap.power_phase = PowerPhase::Quiescing as u8;
    snap.display_power_mode = DisplayPowerMode::Quiescing as u8;
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Quiescing, &snap),
        (Some(false), false)
    );
    assert!(!sync.is_power_awake());
    snap.flags = MzdFlags::QUIESCING | MzdFlags::SCREEN_OFF | MzdFlags::HAS_DISPLAY_POWER_MODE;
    assert!(!sync.on_screen_off_observed(true, &snap));
    snap.flags = MzdFlags::QUIESCING | MzdFlags::HAS_DISPLAY_POWER_MODE;
    assert!(!sync.on_screen_off_observed(false, &snap));
    assert!(!sync.is_power_awake());
    snap.seq = 8;
    snap.flags = MzdFlags::ACC_ON | MzdFlags::HAS_DISPLAY_POWER_MODE;
    snap.power_phase = PowerPhase::Running as u8;
    snap.display_power_mode = DisplayPowerMode::Awake as u8;
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Awake, &snap),
        (Some(true), false)
    );
    assert!(sync.is_power_awake());

    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Awake, &snap),
        (None, false)
    );
    sync.on_shutdown_requested();
    assert!(!sync.is_power_awake());
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Quiescing, &snap),
        (None, false)
    );
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Awake, &snap),
        (Some(true), false)
    );
    assert!(sync.is_power_awake());

    verify_cold_start_and_power_hold(&mut sync, &mut snap);
    assert!(
        !subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::SetAudioOutputReady { ready: false }))
    );
}

fn verify_reverse_shutdown_cancelled_quiesce(snap: &StateSnapshot) {
    let mut rev_engine = KodoEngine::new_live();
    let mut rev_subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    rev_subsys.on_continuity_connected();
    let mut rev_sync = DisplayPowerSync::from_initial_snapshot(snap);
    rev_subsys.sync_reverse_state(true, 10_000, &mut rev_engine, 10.0);
    assert_eq!(rev_engine.frame().screen, Screen::Reverse);
    assert!(rev_engine.hw_reverse_engaged());
    rev_subsys.outbox_continuity.clear();

    rev_sync.on_shutdown_requested();
    rev_subsys.set_audio_output_ready(false);
    rev_engine.handle_input(KodoInput::WakeSleep { awake: false }, 10.1);
    assert!(rev_engine.frame().awake);
    assert!(!rev_subsys.is_audio_output_ready());
    rev_subsys.on_shutdown_carplay_disconnect_sent(true);
    rev_subsys.outbox_continuity.clear();

    // In-flight SessionState(true) during Reverse quiesce (!audio_output_ready) must NOT disarm.
    rev_subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        10_110,
        &mut rev_engine,
        10.11,
    );
    rev_subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: None,
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        10_150,
        &mut rev_engine,
        10.15,
    );
    rev_subsys.outbox_continuity.clear();

    // ACC wakes while Reverse is still engaged: settles for 1_000 ms AND defers until Reverse ends.
    let (rev_wake_opt, _) = rev_sync.on_power_event(DisplayPowerMode::Awake, snap);
    assert_eq!(rev_wake_opt, Some(true));
    rev_subsys.set_audio_output_ready(rev_sync.is_power_awake());
    assert!(!rev_subsys.tick_cancelled_quiesce_recovery(
        10_200,
        rev_sync.is_power_awake(),
        &rev_engine,
        None,
    ));
    assert!(!rev_subsys.tick_cancelled_quiesce_recovery(
        10_200 + CANCELLED_QUIESCE_AP_SETTLE_MS,
        rev_sync.is_power_awake(),
        &rev_engine,
        None,
    ));
    assert!(
        !rev_subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::ConnectSession { .. }))
    );

    // Shifting out of Reverse fires recovery immediately on the next tick.
    rev_subsys.sync_reverse_state(false, 11_300, &mut rev_engine, 11.3);
    assert!(rev_subsys.tick_cancelled_quiesce_recovery(
        11_300,
        rev_sync.is_power_awake(),
        &rev_engine,
        None,
    ));
    assert!(
        rev_subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::ConnectSession { bt_mac: None }))
    );
}

#[test]
fn cancelled_quiesce_carplay_recovery_emits_connect_session_and_respects_user_disconnect() {
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let wf = BootWaterfall::new(FlightEmitter::new("cancelled-quiesce-test"));
    let mut acc_emitted = true;

    subsys.on_continuity_connected();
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
    subsys.outbox_continuity.clear();

    let mut snap = StateSnapshot {
        seq: 1,
        flags: MzdFlags::ACC_ON,
        power_phase: PowerPhase::Running as u8,
        ..Default::default()
    };
    let mut power_sync = DisplayPowerSync::from_initial_snapshot(&snap);

    power_sync.on_shutdown_requested();
    subsys.set_audio_output_ready(false);
    engine.handle_input(KodoInput::WakeSleep { awake: false }, 2.0);
    subsys.on_shutdown_carplay_disconnect_sent(true);
    subsys.outbox_continuity.clear();

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        2_010,
        &mut engine,
        2.01,
    );
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: None,
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        2_050,
        &mut engine,
        2.05,
    );
    subsys.outbox_continuity.clear();

    // ACC wakes: post-batch reconciliation emits SetAudioOutputReady(true); ConnectSession waits AP_SETTLE_MS.
    snap.seq = 2;
    let (wake_opt, _) = power_sync.on_power_event(DisplayPowerMode::Awake, &snap);
    assert_eq!(wake_opt, Some(true));
    apply_power_wake_sleep(
        wake_input(false, 3_000, 3.0, &snap, 80),
        &mut acc_emitted,
        &wf,
        &mut engine,
        &mut subsys,
    );
    subsys.set_audio_output_ready(crate::supervisor::power::resolve_audio_output_ready(
        &snap,
        power_sync.is_power_awake(),
        None,
    ));
    assert!(!subsys.tick_cancelled_quiesce_recovery(
        3_000,
        power_sync.is_power_awake(),
        &engine,
        None,
    ));
    assert!(!subsys.tick_cancelled_quiesce_recovery(
        3_000 + CANCELLED_QUIESCE_AP_SETTLE_MS - 1,
        power_sync.is_power_awake(),
        &engine,
        None,
    ));
    assert!(subsys.tick_cancelled_quiesce_recovery(
        3_000 + CANCELLED_QUIESCE_AP_SETTLE_MS,
        power_sync.is_power_awake(),
        &engine,
        None,
    ));
    let ready_pos = subsys
        .outbox_continuity
        .iter()
        .position(|c| matches!(c, ContinuityCommand::SetAudioOutputReady { ready: true }))
        .expect("expected SetAudioOutputReady(true) on wake");
    let connect_pos = subsys
        .outbox_continuity
        .iter()
        .position(|c| matches!(c, ContinuityCommand::ConnectSession { bt_mac: None }))
        .expect("expected ConnectSession(bt_mac=None) after AP settle");
    assert!(ready_pos < connect_pos);
    assert_eq!(
        subsys
            .outbox_continuity
            .iter()
            .filter(|c| matches!(c, ContinuityCommand::ConnectSession { .. }))
            .count(),
        1
    );

    // One-shot: subsequent ticks emit nothing.
    subsys.outbox_continuity.clear();
    assert!(!subsys.tick_cancelled_quiesce_recovery(
        5_000,
        power_sync.is_power_awake(),
        &engine,
        None,
    ));
    assert!(subsys.outbox_continuity.is_empty());

    verify_user_disconnect_and_prewake_quiesce(
        &snap,
        &wf,
        &mut acc_emitted,
        &mut power_sync,
        &mut engine,
        &mut subsys,
    );
    verify_reverse_shutdown_cancelled_quiesce(&snap);
}

fn verify_user_disconnect_and_prewake_quiesce(
    snap: &StateSnapshot,
    wf: &BootWaterfall,
    acc_emitted: &mut bool,
    power_sync: &mut DisplayPowerSync,
    engine: &mut KodoEngine,
    subsys: &mut GuestSubsystems,
) {
    // Explicit user disconnect before ShutdownRequested suppresses cancelled-quiesce recovery.
    subsys.on_disconnect_carplay_session(None, false, false, 5_100, engine, 5.1);
    subsys.outbox_continuity.clear();
    power_sync.on_shutdown_requested();
    subsys.set_audio_output_ready(false);
    engine.handle_input(KodoInput::WakeSleep { awake: false }, 5.5);
    subsys.on_shutdown_carplay_disconnect_sent(true);
    subsys.outbox_continuity.clear();

    assert_eq!(
        power_sync.on_power_event(DisplayPowerMode::Awake, snap),
        (Some(true), false)
    );
    apply_power_wake_sleep(
        wake_input(false, 6_000, 6.0, snap, 80),
        acc_emitted,
        wf,
        engine,
        subsys,
    );
    assert!(!subsys.tick_cancelled_quiesce_recovery(
        6_000,
        power_sync.is_power_awake(),
        engine,
        None,
    ));
    assert!(!subsys.tick_cancelled_quiesce_recovery(
        7_500,
        power_sync.is_power_awake(),
        engine,
        None,
    ));
    assert!(
        !subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::ConnectSession { .. }))
    );

    // Door-open stealth pre-wake never emits spurious ConnectSession on ACC ON.
    let mut prewake_subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let mut prewake_engine = KodoEngine::new_live();
    prewake_engine.handle_input(KodoInput::WakeSleep { awake: false }, 0.0);
    prewake_subsys.on_continuity_connected();
    prewake_subsys.outbox_continuity.clear();
    apply_power_wake_sleep(
        wake_input(false, 1_500, 1.5, snap, 80),
        acc_emitted,
        wf,
        &mut prewake_engine,
        &mut prewake_subsys,
    );
    assert!(!prewake_subsys.tick_cancelled_quiesce_recovery(3_000, true, &prewake_engine, None));
    assert!(
        !prewake_subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::ConnectSession { .. }))
    );
}

#[test]
fn cancelled_quiesce_targets_paired_bt_mac_suppresses_forgotten_and_defers_call_or_pairing() {
    let mac = "AA:BB:CC:DD:EE:FF";
    let paired = [make_bt_device(mac, "Driver iPhone", false, false)];
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.on_continuity_connected();

    // 1. Live wireless session carries bt_mac -> ShutdownRequested captures it -> wake waits
    //    AP_SETTLE_MS + live non-cached BT snapshot -> emits targeted ConnectSession(Some(mac)).
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some(mac.into()),
            session_id: 1,
        },
        1_000,
        &mut engine,
        1.0,
    );
    subsys.set_audio_output_ready(false);
    subsys.on_shutdown_carplay_disconnect_sent(true);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: None,
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        1_050,
        &mut engine,
        1.05,
    );
    subsys.outbox_continuity.clear();

    // Active call and Kodo pairing both defer recovery without disarming.
    subsys.set_audio_output_ready(true);
    subsys.on_continuity_event(
        ContinuityEvent::CallState {
            call: CarPlayCallState {
                status: CallStatus::Active,
                call_uuid: None,
                direction: Some(CallDirection::Incoming),
                display_name: Some("Caller".into()),
                started_mono_ms: Some(1_100),
                muted: false,
            },
        },
        1_100,
        &mut engine,
        1.1,
    );
    assert!(!subsys.tick_cancelled_quiesce_recovery(2_000, true, &engine, Some(&paired)));
    assert!(!subsys.tick_cancelled_quiesce_recovery(3_100, true, &engine, Some(&paired)));
    // End active call, start Kodo pairing screen -> still deferred.
    subsys.on_continuity_event(
        ContinuityEvent::CallState {
            call: CarPlayCallState {
                status: CallStatus::Idle,
                call_uuid: None,
                display_name: None,
                started_mono_ms: None,
                direction: None,
                muted: false,
            },
        },
        3_200,
        &mut engine,
        3.2,
    );
    engine.set_pairing_state(true, 120.0, false, "Mazda");
    assert!(!subsys.tick_cancelled_quiesce_recovery(3_300, true, &engine, Some(&paired)));
    engine.set_pairing_state(false, 0.0, false, "Mazda");

    // Still hydrating from cache (`None`) waits without disarming; live snapshot emits target MAC.
    assert!(!subsys.tick_cancelled_quiesce_recovery(3_400, true, &engine, None));
    assert!(subsys.tick_cancelled_quiesce_recovery(3_500, true, &engine, Some(&paired)));
    assert!(subsys.outbox_continuity.iter().any(|c| matches!(
        c,
        ContinuityCommand::ConnectSession { bt_mac: Some(m) } if m == mac
    )));

    // 2. Forgotten device: live BT list no longer contains captured bt_mac -> suppressed cleanly.
    subsys.outbox_continuity.clear();
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some(mac.into()),
            session_id: 2,
        },
        4_000,
        &mut engine,
        4.0,
    );
    subsys.set_audio_output_ready(false);
    subsys.on_shutdown_carplay_disconnect_sent(true);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: None,
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        4_050,
        &mut engine,
        4.05,
    );
    subsys.outbox_continuity.clear();
    subsys.set_audio_output_ready(true);
    assert!(!subsys.tick_cancelled_quiesce_recovery(5_000, true, &engine, Some(&[])));
    assert!(!subsys.tick_cancelled_quiesce_recovery(6_100, true, &engine, Some(&[])));
    assert!(
        !subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::ConnectSession { .. }))
    );

    // 3. LowVoltage / idle shutdown without wireless bt_mac falls back to ConnectSession(None).
    subsys.set_audio_output_ready(false);
    subsys.on_shutdown_carplay_disconnect_sent(true);
    subsys.outbox_continuity.clear();
    subsys.set_audio_output_ready(true);
    assert!(!subsys.tick_cancelled_quiesce_recovery(7_000, true, &engine, None));
    assert!(subsys.tick_cancelled_quiesce_recovery(8_000, true, &engine, None));
    assert!(
        subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::ConnectSession { bt_mac: None }))
    );
}

#[test]
fn cancelled_quiesce_survives_wake_before_session_false_and_disarms_on_screen_off_reconnect() {
    let mac = "AA:BB:CC:DD:EE:FF";
    let paired = [make_bt_device(mac, "Driver iPhone", false, false)];
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.on_continuity_connected();

    // 1. CarPlay is live when ShutdownRequested transmits DisconnectSession; ACC wakes BEFORE
    //    `cprxd`'s asynchronous `SessionState { connected: false }` arrives.
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some(mac.into()),
            session_id: 1,
        },
        1_000,
        &mut engine,
        1.0,
    );
    assert!(subsys.modes.carplay_connected());
    subsys.set_audio_output_ready(false);
    subsys.on_shutdown_carplay_disconnect_sent(true);
    subsys.outbox_continuity.clear();

    // ACC wakes while local `carplay_connected` is still `true` (pre-teardown): must stay armed
    // across awake ticks both before and after AP_SETTLE_MS without prematurely disarming.
    subsys.set_audio_output_ready(true);
    assert!(!subsys.tick_cancelled_quiesce_recovery(1_020, true, &engine, Some(&paired)));
    assert!(!subsys.tick_cancelled_quiesce_recovery(
        1_020 + CANCELLED_QUIESCE_AP_SETTLE_MS,
        true,
        &engine,
        Some(&paired),
    ));
    assert!(
        subsys
            .outbox_continuity
            .iter()
            .all(|c| !matches!(c, ContinuityCommand::ConnectSession { .. }))
    );

    // Now `cprxd` finishes RTSP teardown and emits `SessionState(false)`: next tick emits targeted
    // `ConnectSession { bt_mac: Some(mac) }` cleanly (cprxd is never stranded in UserDisconnected).
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: None,
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        2_050,
        &mut engine,
        2.05,
    );
    assert!(subsys.tick_cancelled_quiesce_recovery(2_060, true, &engine, Some(&paired)));
    assert!(subsys.outbox_continuity.iter().any(|c| matches!(
        c,
        ContinuityCommand::ConnectSession { bt_mac: Some(m) } if m == mac
    )));

    // 2. Manual Screen Off after ACC wake (`audio_output_ready == true`, `engine.frame().awake == false`):
    //    a fresh `SessionState(true)` MUST disarm PendingCancelledQuiesceRecovery -> Auto so a
    //    later natural disconnect during Screen Off never fires a stale ConnectSession.
    subsys.outbox_continuity.clear();
    subsys.set_audio_output_ready(false);
    subsys.on_shutdown_carplay_disconnect_sent(true);
    subsys.set_audio_output_ready(true);
    engine.handle_input(KodoInput::WakeSleep { awake: false }, 3.0);
    assert!(!engine.frame().awake);
    assert!(subsys.is_audio_output_ready());

    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: Some(mac.into()),
            session_id: 2,
        },
        3_100,
        &mut engine,
        3.1,
    );
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: None,
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 2,
        },
        3_500,
        &mut engine,
        3.5,
    );
    subsys.outbox_continuity.clear();
    assert!(!subsys.tick_cancelled_quiesce_recovery(5_000, true, &engine, Some(&paired)));
    assert!(subsys.outbox_continuity.is_empty());
}

#[test]
fn typed_power_display_state_tracks_prewake_awake_crank_quiescing_and_screen_off() {
    let mut snap = StateSnapshot {
        seq: 1,
        flags: MzdFlags::STEALTH_DARK | MzdFlags::HAS_DISPLAY_POWER_MODE,
        power_phase: PowerPhase::PreWake as u8,
        display_power_mode: DisplayPowerMode::StealthDark as u8,
        ..Default::default()
    };
    let mut sync = DisplayPowerSync::from_initial_snapshot(&snap);
    assert_eq!(sync.mode(), DisplayPowerMode::StealthDark);
    assert!(!sync.is_screen_blanked());
    assert!(sync.initial_should_sleep());

    // ACC-ON wake moves StealthDark -> Awake.
    snap.flags = MzdFlags::ACC_ON | MzdFlags::HAS_DISPLAY_POWER_MODE;
    snap.power_phase = PowerPhase::Running as u8;
    snap.display_power_mode = DisplayPowerMode::Awake as u8;
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Awake, &snap),
        (Some(true), false)
    );
    assert_eq!(sync.mode(), DisplayPowerMode::Awake);
    assert!(!sync.is_screen_blanked());

    // Transient starter-crank AccOffDebounce arrives as `DisplayPowerMode::Awake` (zero churn).
    snap.flags = MzdFlags::HAS_DISPLAY_POWER_MODE;
    snap.power_phase = PowerPhase::AccOffDebounce as u8;
    snap.display_power_mode = DisplayPowerMode::Awake as u8;
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Awake, &snap),
        (None, false)
    );
    assert_eq!(sync.mode(), DisplayPowerMode::Awake);
    assert!(!sync.is_screen_blanked());

    // Manual SCREEN_OFF flips screen_blanked inside Awake without dropping power-awake.
    snap.flags = MzdFlags::ACC_ON | MzdFlags::SCREEN_OFF | MzdFlags::HAS_DISPLAY_POWER_MODE;
    snap.power_phase = PowerPhase::Running as u8;
    assert!(!sync.on_screen_off_observed(true, &snap));
    assert_eq!(sync.mode(), DisplayPowerMode::Awake);
    assert!(sync.is_screen_blanked());
    assert!(sync.is_power_awake());

    // ShutdownRequested moves directly into Quiescing while preserving screen_blanked.
    sync.on_shutdown_requested();
    assert_eq!(sync.mode(), DisplayPowerMode::Quiescing);
    assert!(sync.is_screen_blanked());
    assert!(!sync.is_power_awake());

    // Deep sleep stays Quiescing; clearing SCREEN_OFF while Quiescing does NOT wake.
    snap.flags = MzdFlags::SCREEN_OFF | MzdFlags::HAS_DISPLAY_POWER_MODE;
    snap.power_phase = PowerPhase::PoweringDown as u8;
    snap.display_power_mode = DisplayPowerMode::Quiescing as u8;
    assert_eq!(
        sync.on_power_event(DisplayPowerMode::Quiescing, &snap),
        (None, false)
    );
    assert_eq!(sync.mode(), DisplayPowerMode::Quiescing);
    assert!(sync.is_screen_blanked());
    snap.flags = MzdFlags::HAS_DISPLAY_POWER_MODE;
    assert!(!sync.on_screen_off_observed(false, &snap));
    assert_eq!(sync.mode(), DisplayPowerMode::Quiescing);
    assert!(!sync.is_screen_blanked());
}

#[test]
fn resolve_audio_output_ready_honors_layer1_shm_flag_and_power_gate() {
    use crate::supervisor::power::resolve_audio_output_ready;

    // 1. Authoritative Layer-1 bit 23 set with bit 24 cleared (bare bench / TAU booting):
    //    stays false even when Awake AND beats stale last_hal_audio_ready=Some(true).
    let unready = StateSnapshot {
        seq: 1,
        flags: MzdFlags::ACC_ON
            | MzdFlags::HAS_DISPLAY_POWER_MODE
            | MzdFlags::HAS_AUDIO_OUTPUT_READY,
        display_power_mode: DisplayPowerMode::Awake as u8,
        ..Default::default()
    };
    assert!(!resolve_audio_output_ready(&unready, true, None));
    assert!(!resolve_audio_output_ready(&unready, true, Some(true)));
    assert!(!resolve_audio_output_ready(&unready, false, Some(true)));

    // 2. Authoritative Layer-1 bit 23 + bit 24 set (TAU online):
    //    true when awake (even over stale last_hal=Some(false)), false when power quiescing.
    let ready = StateSnapshot {
        seq: 2,
        flags: MzdFlags::ACC_ON
            | MzdFlags::HAS_DISPLAY_POWER_MODE
            | MzdFlags::HAS_AUDIO_OUTPUT_READY
            | MzdFlags::AUDIO_OUTPUT_READY,
        display_power_mode: DisplayPowerMode::Awake as u8,
        ..Default::default()
    };
    assert!(resolve_audio_output_ready(&ready, true, None));
    assert!(resolve_audio_output_ready(&ready, true, Some(false)));
    assert!(!resolve_audio_output_ready(&ready, false, Some(true)));

    // 3. Legacy pre-0.4.9 snapshot (bit 23 unset) falls back to last_hal_audio_ready -> true.
    let legacy = StateSnapshot {
        seq: 3,
        flags: MzdFlags::ACC_ON,
        ..Default::default()
    };
    assert!(resolve_audio_output_ready(&legacy, true, None));
    assert!(resolve_audio_output_ready(&legacy, true, Some(true)));
    assert!(!resolve_audio_output_ready(&legacy, true, Some(false)));
    assert!(!resolve_audio_output_ready(&legacy, false, Some(true)));
}

#[test]
fn single_post_batch_audio_output_ready_reconciliation_avoids_wire_oscillation() {
    use crate::supervisor::power::resolve_audio_output_ready;

    // Race 1: stale queued HalEvent::Audio(ready=true) followed by HalEvent::Power(Quiescing)
    // while state.shm already cleared AUDIO_OUTPUT_READY -> strictly 1 false edge (zero bounce).
    let awake_ready = StateSnapshot {
        seq: 1,
        flags: MzdFlags::ACC_ON
            | MzdFlags::HAS_DISPLAY_POWER_MODE
            | MzdFlags::HAS_AUDIO_OUTPUT_READY
            | MzdFlags::AUDIO_OUTPUT_READY,
        display_power_mode: DisplayPowerMode::Awake as u8,
        ..Default::default()
    };
    let mut sync = DisplayPowerSync::from_initial_snapshot(&awake_ready);
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.set_audio_output_ready(resolve_audio_output_ready(
        &awake_ready,
        sync.is_power_awake(),
        None,
    ));
    subsys.on_continuity_connected();
    subsys.outbox_continuity.clear();

    let fresh_quiescing = StateSnapshot {
        seq: 2,
        flags: MzdFlags::QUIESCING
            | MzdFlags::HAS_DISPLAY_POWER_MODE
            | MzdFlags::HAS_AUDIO_OUTPUT_READY,
        power_phase: PowerPhase::Quiescing as u8,
        display_power_mode: DisplayPowerMode::Quiescing as u8,
        ..Default::default()
    };
    let last_hal_audio_ready = Some(true);
    let _ = sync.on_power_event(DisplayPowerMode::Quiescing, &awake_ready);
    assert!(
        subsys.outbox_continuity.is_empty(),
        "mid-batch HAL updates must not emit SetAudioOutputReady directly"
    );
    subsys.set_audio_output_ready(resolve_audio_output_ready(
        &fresh_quiescing,
        sync.is_power_awake(),
        last_hal_audio_ready,
    ));
    assert_eq!(
        subsys.outbox_continuity.drain(..).collect::<Vec<_>>(),
        vec![ContinuityCommand::SetAudioOutputReady { ready: false }]
    );

    // Race 2: pre-drain snap had AUDIO_OUTPUT_READY=1; before Step 5c, TAU dropped (fresh_snap
    // has AUDIO_OUTPUT_READY=0) and hal.sock queued Audio(false) then Power(Awake).
    let mut sync2 = DisplayPowerSync::from_initial_snapshot(&awake_ready);
    let mut subsys2 = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys2.set_audio_output_ready(resolve_audio_output_ready(
        &awake_ready,
        sync2.is_power_awake(),
        None,
    ));
    subsys2.on_continuity_connected();
    subsys2.outbox_continuity.clear();

    let fresh_tau_lost = StateSnapshot {
        seq: 3,
        flags: MzdFlags::ACC_ON
            | MzdFlags::HAS_DISPLAY_POWER_MODE
            | MzdFlags::HAS_AUDIO_OUTPUT_READY,
        display_power_mode: DisplayPowerMode::Awake as u8,
        ..Default::default()
    };
    let last_hal_audio_ready2 = Some(false);
    let _ = sync2.on_power_event(DisplayPowerMode::Awake, &awake_ready);
    subsys2.set_audio_output_ready(resolve_audio_output_ready(
        &fresh_tau_lost,
        sync2.is_power_awake(),
        last_hal_audio_ready2,
    ));
    assert_eq!(
        subsys2.outbox_continuity.drain(..).collect::<Vec<_>>(),
        vec![ContinuityCommand::SetAudioOutputReady { ready: false }]
    );
}

#[test]
fn boot_init_and_media_muted_ignore_shm_stealth_and_nav_focus_mute_flag() {
    use super::tmp_storage;
    use crate::supervisor::boot_init::init_engine_from_snapshot;

    // 1. Stealth Pre-Wake sets MzdFlags::MUTED in state.shm (stealth_muted=true, music_muted=false).
    //    boot_init MUST NOT seed media_muted=true from state.shm!
    let stealth_snap = StateSnapshot {
        seq: 1,
        flags: MzdFlags::STEALTH_DARK | MzdFlags::MUTED | MzdFlags::HAS_DISPLAY_POWER_MODE,
        power_phase: PowerPhase::PreWake as u8,
        display_power_mode: DisplayPowerMode::StealthDark as u8,
        max_volume: 63,
        ..Default::default()
    };
    let storage = tmp_storage("stealth-mute");
    let (mut engine, mut subsys, _, _) = init_engine_from_snapshot(&stealth_snap, &storage);
    assert!(!subsys.is_media_muted());
    subsys.on_continuity_connected();
    assert!(
        subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::SetMediaMuted { muted: false })),
        "Stealth Pre-Wake connect must sync SetMediaMuted(false), got {:?}",
        subsys.outbox_continuity
    );
    subsys.outbox_continuity.clear();

    // 2. Driver mutes music -> authoritative HalEvent::Audio / VolumeUi sets SetMediaMuted(true).
    //    CarPlay spoken Nav prompt activates Nav focus (which clears state.shm MzdFlags::MUTED in
    //    mzdd), yet SetMediaMuted MUST stay true with zero unmute oscillation!
    subsys.set_media_muted(true);
    assert_eq!(
        subsys.outbox_continuity.drain(..).collect::<Vec<_>>(),
        vec![ContinuityCommand::SetMediaMuted { muted: true }]
    );
    subsys.on_continuity_event(
        ContinuityEvent::AltAudioState { active: true },
        2_000,
        &mut engine,
        2.0,
    );
    assert!(subsys.is_media_muted());
    assert!(subsys.outbox_continuity.is_empty());

    // 3. Explicit driver unmute emits SetMediaMuted(false).
    subsys.set_media_muted(false);
    assert_eq!(
        subsys.outbox_continuity.drain(..).collect::<Vec<_>>(),
        vec![ContinuityCommand::SetMediaMuted { muted: false }]
    );
    let _ = std::fs::remove_dir_all(storage.dir());
}

#[test]
fn continuity_poll_drains_trailing_events_before_eof_teardown_resets_session_id() {
    use crate::subsystems::unix_ipc::ContinuityPollResult;
    use crate::supervisor::FrameClock;
    use crate::supervisor::shm_sync::dispatch_continuity_poll;

    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let clock = FrameClock {
        now: Instant::now(),
        now_ms: 2_000,
        elapsed_s: 2.0,
    };

    // Establish live session_id = 4.
    let mut batch = vec![ContinuityEvent::SessionState {
        connected: true,
        device_name: Some("Driver iPhone".into()),
        wireless: true,
        peer_ip: None,
        bt_mac: None,
        session_id: 4,
    }];
    let mut tore_down_video = false;
    dispatch_continuity_poll(
        ContinuityPollResult {
            connected: true,
            unix_disconnected: false,
        },
        &mut batch,
        clock,
        &mut subsys,
        &mut engine,
        |_| tore_down_video = true,
    );
    assert!(subsys.modes.carplay_connected());
    assert_eq!(subsys.latest_session_id(), 4);
    assert!(!tore_down_video);

    // Same tick delivers trailing SessionState(false, id=4) + EOF: event drains FIRST, then EOF
    // resets latest_session_id to 0 so a restarted cprxd's session_id=1 is accepted cleanly!
    let mut eof_batch = vec![ContinuityEvent::SessionState {
        connected: false,
        device_name: None,
        wireless: true,
        peer_ip: None,
        bt_mac: None,
        session_id: 4,
    }];
    dispatch_continuity_poll(
        ContinuityPollResult {
            connected: false,
            unix_disconnected: true,
        },
        &mut eof_batch,
        clock,
        &mut subsys,
        &mut engine,
        |_| tore_down_video = true,
    );
    assert!(tore_down_video);
    assert!(!subsys.modes.carplay_connected());
    assert_eq!(subsys.latest_session_id(), 0);
}

#[test]
fn supervisor_wifi_sta_evict_gate_blocks_active_carplay_reverse_pairing_power_hold_and_sta_sync() {
    use crate::mzd_adapter::hal_command_label;
    use crate::supervisor::kodo_actions::{
        WifiStaEvictGate, can_evict_wifi_sta, is_evict_pairing_active,
    };
    use mzd_protocol::{HalCommand, PowerPhase};

    assert_eq!(
        hal_command_label(&HalCommand::EvictWifiSta { ipv4: [0, 0, 0, 0] }),
        "EvictWifiSta"
    );

    let ok = WifiStaEvictGate {
        reverse_engaged: false,
        carplay_active: false,
        pairing_active: false,
        sta_sync_or_power_hold_active: false,
        power_phase: PowerPhase::Running,
    };
    assert!(can_evict_wifi_sta(ok));
    assert!(!can_evict_wifi_sta(WifiStaEvictGate {
        reverse_engaged: true,
        ..ok
    }));
    assert!(!can_evict_wifi_sta(WifiStaEvictGate {
        carplay_active: true,
        ..ok
    }));
    assert!(!can_evict_wifi_sta(WifiStaEvictGate {
        pairing_active: true,
        ..ok
    }));
    assert!(!can_evict_wifi_sta(WifiStaEvictGate {
        sta_sync_or_power_hold_active: true,
        ..ok
    }));
    for phase in [
        PowerPhase::PowerHold,
        PowerPhase::Quiescing,
        PowerPhase::PoweringDown,
    ] {
        assert!(!can_evict_wifi_sta(WifiStaEvictGate {
            power_phase: phase,
            ..ok
        }));
    }

    // (a) Same-frame SessionState(false) -> StartBtPairing race: abnormal teardown queues
    //     EvictWifiSta earlier in the frame, then StartBtPairing activates pairing before
    //     flush_post_step_outboxes -> supervisor gate suppresses the queued EvictWifiSta.
    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    subsys.on_continuity_connected();
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: Some("192.168.100.103".into()),
            bt_mac: Some("02:00:00:00:00:AA".into()),
            session_id: 1,
        },
        1_000,
        &mut engine,
        1.0,
    );
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: false,
            device_name: None,
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        20_000,
        &mut engine,
        20.0,
    );
    assert!(subsys.outbox_hal.iter().any(|c| matches!(
        c,
        HalCommand::EvictWifiSta {
            ipv4: [192, 168, 100, 103]
        }
    )));
    subsys.on_set_pairing_mode(true);
    engine.set_pairing_state(true, 120.0, false, "Mazda Greenlight");
    let gate_after_start_pairing = WifiStaEvictGate {
        pairing_active: is_evict_pairing_active(
            subsys.is_bt_pairing_active(),
            engine.frame().pairing.session.is_active(),
            false,
        ),
        ..ok
    };
    assert!(!can_evict_wifi_sta(gate_after_start_pairing));

    // (b) Inbound unsolicited BtSspRequest (`pending_ssp_addr.is_some()`): even with pairing
    //     window closed, supervisor gate blocks EvictWifiSta while SSP confirmation is active.
    subsys.on_set_pairing_mode(false);
    engine.set_pairing_state(false, 0.0, false, "Mazda Greenlight");
    assert!(!subsys.is_bt_pairing_active());
    assert!(!engine.frame().pairing.session.is_active());
    let pending_ssp_addr = Some("02:00:00:00:00:CC".to_string());
    let gate_unsolicited_ssp = WifiStaEvictGate {
        pairing_active: is_evict_pairing_active(
            subsys.is_bt_pairing_active(),
            engine.frame().pairing.session.is_active(),
            pending_ssp_addr.is_some(),
        ),
        ..ok
    };
    assert!(!can_evict_wifi_sta(gate_unsolicited_ssp));
}
