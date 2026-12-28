// SPDX-License-Identifier: GPL-3.0-or-later
//! In-process Fork A/B/C mock loopback verifying `mzdd` HAL/SHM/input and `cprxd` control/HID IPC.

use super::harness::TempDirGuard;
use greenlight_carplay::{
    ButtonRouterConfig, ContinuityCommand, ContinuityEnvelope, ContinuityEvent, ContinuityMessage,
    ContinuityUnixConn,
};
use greenlight_daemon::carplay_hid::CarPlayHidSender;
use greenlight_daemon::mzd_adapter::{
    MzdGuestClient, mzd_hello_to_kodo_vehicle_state, mzd_volume_ui_to_kodo_input,
};
use greenlight_daemon::subsystems::GuestSubsystems;
use greenlight_daemon::subsystems::unix_ipc::ContinuityIpcBridge;
use greenlight_kodo::state::{
    AudioStream as KodoAudioStream, KodoEngine, KodoVehicleState, VolHudPhase,
};
use mzd_protocol::{
    AckStatus, AudioEqDescriptor, AudioEqParam, AudioStream as MzdAudioStream, CapabilitySupport,
    GUEST_CAP_REVERSE_RENDER, GuestStorageBacking, GuestStorageInfo, HAL_SOCK_FILE, HEALTHY_FILE,
    HalAck, HalCommand, HalEvent, HalFrame, HalHello, HalServer, INPUT_SOCK_FILE, InputServer,
    MzdFlags, MzdInputEvent, RotaryId, STATE_SHM_FILE, StateShmWriter, StateSnapshot,
    VehicleRegion, VehicleSettingDescriptor, VehicleSettingKey, VehicleSettingValue,
    VolumeEventOrigin, VolumeUiEvent,
};
use std::fs;
use std::os::unix::net::{UnixDatagram, UnixListener};
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

fn build_mock_hello(mzd_dir: &Path) -> HalHello {
    HalHello {
        board_id: "mazda-gen1-loopback".into(),
        display: [800, 480],
        has_backup_camera: true,
        has_carplay: true,
        has_tuner: true,
        has_hud: true,
        hud_support: CapabilitySupport::Verified,
        hud_live_tx_enabled: true,
        bose_amp: true,
        max_volume: 63,
        region: VehicleRegion::NorthAmerica,
        boot1_bytes: 0,
        verified_eq_mask: AudioEqParam::Bass.mask_bit() | AudioEqParam::Centerpoint.mask_bit(),
        verified_bcm_mask: VehicleSettingKey::WalkAwayLock.mask_bit(),
        audio_eq: vec![AudioEqDescriptor {
            param: AudioEqParam::Bass,
            support: CapabilitySupport::Verified,
            min: -6,
            max: 6,
            default: 0,
            live_tx: true,
        }],
        vehicle_settings: vec![VehicleSettingDescriptor {
            key_id: VehicleSettingKey::WalkAwayLock,
            key: "walk_away_lock".into(),
            support: CapabilitySupport::Verified,
            value_kind: 0,
            live_tx: true,
        }],
        guest_storage: GuestStorageInfo {
            path: mzd_dir.join("guest").to_string_lossy().into_owned(),
            backing: GuestStorageBacking::Memory,
            quota_bytes: 64 * 1024 * 1024,
        },
    }
}

fn emit_boot_volume_and_rotary(
    c: &mut mzd_protocol::HalConn,
    inp_srv: &mut InputServer,
    shm_w: &mut StateShmWriter,
    init_snap: StateSnapshot,
    mzd_dir: &Path,
) {
    let _ = fs::write(mzd_dir.join(HEALTHY_FILE), b"ready\n");
    let mut s = init_snap;
    s.flags |= MzdFlags::GUEST_READY;
    shm_w.publish(&s);
    // Emit silent boot sync + Nav volume + UserMute while Nav-latched
    let _ = c.send_event(HalEvent::VolumeUi(VolumeUiEvent {
        display_stream: MzdAudioStream::Media,
        latched_stream: MzdAudioStream::Media,
        level: 18,
        max_level: 63,
        music_muted: true,
        user_initiated: false,
        event_origin: VolumeEventOrigin::HardwareSync,
    }));
    let _ = c.send_event(HalEvent::VolumeUi(VolumeUiEvent {
        display_stream: MzdAudioStream::Nav,
        latched_stream: MzdAudioStream::Nav,
        level: 32,
        max_level: 63,
        music_muted: true,
        user_initiated: true,
        event_origin: VolumeEventOrigin::UserKnob,
    }));
    let _ = c.send_event(HalEvent::VolumeUi(VolumeUiEvent {
        display_stream: MzdAudioStream::Media,
        latched_stream: MzdAudioStream::Nav,
        level: 18,
        max_level: 63,
        music_muted: false,
        user_initiated: true,
        event_origin: VolumeEventOrigin::UserMute,
    }));
    let ev = MzdInputEvent::rotary(50, RotaryId::Commander, 1, 0);
    inp_srv.broadcast(&ev);
}

fn spawn_mock_mzdd_server(
    mzd_dir: PathBuf,
    init_snap: StateSnapshot,
    mut shm_w: StateShmWriter,
    mut inp_srv: InputServer,
    hal_srv: HalServer,
) -> JoinHandle<Vec<HalCommand>> {
    thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut hal_conn = None;
        let mut cmds = Vec::new();
        while Instant::now() < deadline {
            let _ = inp_srv.accept_ready();
            if hal_conn.is_none()
                && let Ok(Some(c)) = hal_srv.accept_nonblocking()
            {
                let _ = c.send_hello(build_mock_hello(&mzd_dir));
                hal_conn = Some(c);
            }
            if let Some(ref mut c) = hal_conn {
                match c.try_recv() {
                    Ok(Some(HalFrame::Command { id, want_ack, cmd })) => {
                        let done = match &cmd {
                            HalCommand::GuestReady { caps } => {
                                assert_eq!(*caps, GUEST_CAP_REVERSE_RENDER);
                                emit_boot_volume_and_rotary(
                                    c,
                                    &mut inp_srv,
                                    &mut shm_w,
                                    init_snap,
                                    &mzd_dir,
                                );
                                false
                            }
                            HalCommand::SetVehicleSetting { .. } => true,
                            _ => false,
                        };
                        if want_ack {
                            let detail = if done { "setting" } else { "ok" };
                            let _ = c.send_ack(
                                id,
                                HalAck {
                                    status: AckStatus::Ok,
                                    detail: detail.into(),
                                    persisted: false,
                                },
                            );
                        }
                        cmds.push(cmd);
                        if done {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
        cmds
    })
}

fn verify_hello_volume_and_rotary(
    mzd: &mut MzdGuestClient,
    mzd_dir: &Path,
    engine: &mut KodoEngine,
) {
    let mut frames = Vec::new();
    let mut saw_hello = false;
    let mut vol_events = 0usize;
    let mut veh_state = KodoVehicleState::default();
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline && (!saw_hello || vol_events < 3) {
        mzd.drain_hal(&mut frames);
        for f in frames.drain(..) {
            match f {
                HalFrame::Hello(h) => {
                    saw_hello = true;
                    veh_state = mzd_hello_to_kodo_vehicle_state(&h, &veh_state);
                }
                HalFrame::Event(HalEvent::VolumeUi(ui)) => {
                    vol_events += 1;
                    engine.handle_input(mzd_volume_ui_to_kodo_input(ui), 1.0 + vol_events as f64);
                    if vol_events == 1 {
                        assert_eq!(engine.frame().volume.phase, VolHudPhase::Hidden);
                        assert!(engine.frame().volume.music_muted);
                    }
                }
                _ => {}
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(saw_hello);
    assert_eq!(vol_events, 3);
    assert!(veh_state.bose_amp_present);
    assert!(veh_state.hud_verified);
    assert!(mzd.read_state().is_guest_ready());
    assert!(mzd_dir.join(HEALTHY_FILE).is_file());
    assert_eq!(engine.frame().volume.stream, KodoAudioStream::Nav);
    assert_eq!(engine.latched_vol_stream(), Some(KodoAudioStream::Nav));
    assert!(!engine.frame().volume.music_muted);

    let mut inputs = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < deadline && inputs.is_empty() {
        mzd.drain_input(&mut inputs);
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0].code, RotaryId::Commander as u8);
}

fn verify_continuity_and_hid_bridge(
    bridge: &mut ContinuityIpcBridge,
    mut cprxd_srv: ContinuityUnixConn,
    hid_sock: PathBuf,
    hid_rx: &UnixDatagram,
    subsys: &mut GuestSubsystems,
    engine: &mut KodoEngine,
) {
    // Fork B: `cprxd` emits RadioPriority(true) -> Guest forwards SetRadioCoex(true) to `mzdd`
    cprxd_srv
        .send(&ContinuityEnvelope::event(
            100,
            ContinuityEvent::RadioPriority {
                wifi_priority: true,
            },
        ))
        .unwrap();
    let mut cevs = Vec::new();
    let _ = bridge.poll_events(&mut cevs, 8);
    assert_eq!(cevs.len(), 1);
    for ev in cevs.drain(..) {
        subsys.on_continuity_event(ev, 100, engine, 2.0);
    }

    // Fork B: Pairing management -> `cprxd`
    subsys.on_set_pairing_mode(true);
    subsys.on_forget_carplay_device(
        Some("02:00:00:00:00:01".into()),
        None,
        false,
        101,
        engine,
        2.1,
    );
    subsys.on_clear_carplay_pairings(false, 102, engine, 2.2);
    while let Some(cmd) = subsys.outbox_continuity.pop_front() {
        assert!(!bridge.send_command(105, cmd));
    }
    assert_eq!(
        cprxd_srv.recv().unwrap().unwrap().body,
        ContinuityMessage::Command(ContinuityCommand::SetPairingMode { active: true })
    );
    assert_eq!(
        cprxd_srv.recv().unwrap().unwrap().body,
        ContinuityMessage::Command(ContinuityCommand::ForgetDevice {
            bt_mac: Some("02:00:00:00:00:01".into()),
            controller_id: None,
        })
    );
    assert_eq!(
        cprxd_srv.recv().unwrap().unwrap().body,
        ContinuityMessage::Command(ContinuityCommand::ClearPairings)
    );

    // Fork B: HID DGRAM to `/run/cprxd/hid.sock`
    let hid_tx = CarPlayHidSender::open_at(hid_sock);
    hid_tx.send("K 1 0 0 0 0 1");
    let mut hid_buf = [0u8; 64];
    let n = hid_rx.recv(&mut hid_buf).unwrap();
    assert_eq!(&hid_buf[..n], b"K 1 0 0 0 0 1");

    // Fork B: `cprxd` disconnect restores balanced coex (`SetRadioCoex { wifi_priority: false }`)
    drop(cprxd_srv);
    let poll = bridge.poll_events(&mut cevs, 8);
    assert!(poll.unix_disconnected);
    subsys.on_continuity_disconnected(110, engine, 2.3);
}

pub fn run() {
    let tmp = TempDirGuard::new("abc");
    let mzd_dir = tmp.path().join("mzd");
    let cprxd_dir = tmp.path().join("cprxd");
    fs::create_dir_all(&mzd_dir).unwrap();
    fs::create_dir_all(&cprxd_dir).unwrap();

    let init_snap = StateSnapshot {
        flags: MzdFlags::HAL_READY,
        backlight_pct: 60,
        volume: 18,
        max_volume: 63,
        ..Default::default()
    };
    let shm_w = StateShmWriter::create(&mzd_dir.join(STATE_SHM_FILE), &init_snap).unwrap();
    let inp_srv = InputServer::bind(&mzd_dir.join(INPUT_SOCK_FILE)).unwrap();
    let hal_srv = HalServer::bind(&mzd_dir.join(HAL_SOCK_FILE)).unwrap();

    let ctl_sock = cprxd_dir.join("control.sock");
    let hid_sock = cprxd_dir.join("hid.sock");
    let ctl_listener = UnixListener::bind(&ctl_sock).unwrap();
    ctl_listener.set_nonblocking(true).unwrap();
    let hid_rx = UnixDatagram::bind(&hid_sock).unwrap();
    hid_rx
        .set_read_timeout(Some(Duration::from_millis(250)))
        .unwrap();

    let mzd_thread = spawn_mock_mzdd_server(mzd_dir.clone(), init_snap, shm_w, inp_srv, hal_srv);

    let mut mzd = MzdGuestClient::new(&mzd_dir);
    assert!(mzd.connect_with_wait(Duration::from_secs(1)));
    assert!(!mzd_dir.join(HEALTHY_FILE).exists());
    assert!(mzd.signal_guest_ready(GUEST_CAP_REVERSE_RENDER));

    let mut bridge = ContinuityIpcBridge::connect_at(&ctl_sock);
    assert!(bridge.is_connected());
    let (ctl_stream, _) = ctl_listener.accept().unwrap();
    ctl_stream
        .set_read_timeout(Some(Duration::from_millis(250)))
        .unwrap();
    let cprxd_srv = ContinuityUnixConn::new(ctl_stream);

    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);

    verify_hello_volume_and_rotary(&mut mzd, &mzd_dir, &mut engine);
    verify_continuity_and_hid_bridge(
        &mut bridge,
        cprxd_srv,
        hid_sock,
        &hid_rx,
        &mut subsys,
        &mut engine,
    );

    // Flush HAL outbox (`SetRadioCoex(true)`, `SetRadioCoex(false)`) + Fork C commands
    while let Some(cmd) = subsys.outbox_hal.pop_front() {
        assert!(mzd.send_cmd_ack(cmd).is_some());
    }
    assert!(
        mzd.send_cmd_ack(HalCommand::SetNightTrimStep { step: -3 })
            .is_some()
    );
    let key_id = VehicleSettingKey::WalkAwayLock;
    assert!(
        mzd.send_cmd_ack(HalCommand::SetVehicleSetting {
            key_id,
            key: key_id.as_str().into(),
            value: VehicleSettingValue::Bool(true),
        })
        .is_some()
    );

    let received = mzd_thread.join().unwrap();
    assert!(received.contains(&HalCommand::GuestReady {
        caps: GUEST_CAP_REVERSE_RENDER
    }));
    assert!(received.contains(&HalCommand::SetRadioCoex {
        wifi_priority: true
    }));
    assert!(received.contains(&HalCommand::SetRadioCoex {
        wifi_priority: false
    }));
    assert!(received.contains(&HalCommand::SetNightTrimStep { step: -3 }));
    assert!(received.contains(&HalCommand::SetVehicleSetting {
        key_id: VehicleSettingKey::WalkAwayLock,
        key: "walk_away_lock".into(),
        value: VehicleSettingValue::Bool(true),
    }));
}
