// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for `MzdGuestClient` (`hal.sock` resilience, unknown-opcode skipping, transient
//! `WouldBlock` preservation, dead-session buffer purge) and Layer-1 -> Kodo state mappings.

use super::*;
use greenlight_kodo::state::{
    AUDIO_EQ_UI_ORDER, AudioStream as KodoAudioStream, KodoInput, KodoVehicleState,
    VEHICLE_BCM_COUNT, VEHICLE_BCM_UI_ORDER, audio_eq_param_slot, vehicle_setting_key_slot,
};
use mzd_protocol::{
    AudioEqDescriptor, AudioStream as MzdAudioStream, CapabilitySupport, GUEST_CAP_REVERSE_RENDER,
    GuestStorageBacking, GuestStorageInfo, HalAck, HalConn, HalEvent, HalFlags, HalServer,
    InputKind, InputServer, InterlockBlock, MzdFlags, MzdHalHdr, RotaryId, StateShmWriter,
    UsbBundleInfo, VehicleRegion, VehicleSettingDescriptor, VehicleSettingKey, VolumeEventOrigin,
    VolumeUiEvent,
};
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

fn tmp_run_dir(tag: &str) -> PathBuf {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let d = PathBuf::from(format!("/tmp/gl-mzd-{tag}-{}-{ns}", std::process::id()));
    fs::create_dir_all(&d).unwrap();
    d
}

fn send_raw_hal_frame(conn: &HalConn, op: u16, payload: &[u8]) {
    let hdr = MzdHalHdr::new(op, HalFlags::EVENT, 0, 0, payload.len() as u32).to_le_bytes();
    let mut frame = Vec::with_capacity(hdr.len() + payload.len());
    frame.extend_from_slice(&hdr);
    frame.extend_from_slice(payload);
    let rc = unsafe { libc::send(conn.raw_fd(), frame.as_ptr().cast(), frame.len(), 0) };
    assert_eq!(rc as usize, frame.len(), "raw hal frame send failed");
}

fn accept_hal_conn(hal_srv: &HalServer, max_wait: Duration) -> HalConn {
    let dl = Instant::now() + max_wait;
    while Instant::now() < dl {
        if let Ok(Some(c)) = hal_srv.accept_nonblocking() {
            return c;
        }
        thread::sleep(Duration::from_millis(2));
    }
    panic!("timed out waiting for HalServer accept");
}

#[test]
fn guest_client_reads_shm_claims_drm_and_sends_fork_c_caps_without_writing_healthy() {
    let dir = tmp_run_dir("loop");
    let init = StateSnapshot {
        flags: MzdFlags::REVERSE_ACTIVE | MzdFlags::DRM_FAILOVER | MzdFlags::HAL_READY,
        backlight_pct: 65,
        volume: 24,
        max_volume: 63,
        ..Default::default()
    };
    let mut shm_w = StateShmWriter::create(&dir.join(STATE_SHM_FILE), &init).unwrap();

    let mut inp_srv = InputServer::bind(&dir.join(INPUT_SOCK_FILE)).unwrap();
    let hal_srv = HalServer::bind(&dir.join(HAL_SOCK_FILE)).unwrap();

    let dir_bg = dir.clone();
    let srv_thread = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut hal_conn = None;
        let mut saw_ready_caps = None;
        while Instant::now() < deadline {
            let _ = inp_srv.accept_ready();
            if hal_conn.is_none()
                && let Ok(Some(c)) = hal_srv.accept_nonblocking()
            {
                hal_conn = Some(c);
            }
            if let Some(ref mut c) = hal_conn {
                match c.try_recv() {
                    Ok(Some(HalFrame::Command { id, cmd, .. })) => match cmd {
                        HalCommand::ClaimDrmMaster => {
                            let mut cleared = init;
                            cleared.flags &= !MzdFlags::DRM_FAILOVER;
                            shm_w.publish(&cleared);
                            let _ = c.send_ack(
                                id,
                                HalAck {
                                    status: AckStatus::Ok,
                                    detail: "yielded".into(),
                                    persisted: false,
                                },
                            );
                            inp_srv.broadcast(&MzdInputEvent::rotary(
                                100,
                                RotaryId::Commander,
                                2,
                                1,
                            ));
                        }
                        HalCommand::GuestReady { caps } => {
                            saw_ready_caps = Some(caps);
                            let _ = fs::write(dir_bg.join(HEALTHY_FILE), b"ready\n");
                            let mut ready = init;
                            ready.flags =
                                (ready.flags & !MzdFlags::DRM_FAILOVER) | MzdFlags::GUEST_READY;
                            shm_w.publish(&ready);
                            let _ = c.send_ack(
                                id,
                                HalAck {
                                    status: AckStatus::Ok,
                                    detail: "ready".into(),
                                    persisted: false,
                                },
                            );
                            let _ = c.send_event(HalEvent::VolumeUi(VolumeUiEvent {
                                display_stream: MzdAudioStream::Media,
                                latched_stream: MzdAudioStream::Nav,
                                level: 20,
                                max_level: 63,
                                music_muted: true,
                                user_initiated: true,
                                event_origin: VolumeEventOrigin::UserMute,
                            }));
                            break;
                        }
                        _ => {}
                    },
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
        saw_ready_caps
    });

    let mut client = MzdGuestClient::new(&dir);
    assert!(client.connect_with_wait(Duration::from_secs(1)));
    assert!(client.read_state().is_drm_failover());
    assert!(client.claim_drm_master_if_failover(Duration::from_secs(1)));
    assert!(!client.read_state().is_drm_failover());
    assert!(client.read_state().is_reverse());

    let mut inputs = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        client.drain_input(&mut inputs);
        if !inputs.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0].kind, InputKind::Rotary as u8);
    assert_eq!(inputs[0].x, 2);

    assert!(!dir.join(HEALTHY_FILE).exists());
    assert!(client.signal_guest_ready(GUEST_CAP_REVERSE_RENDER));

    let mut frames = Vec::new();
    let mut got_vol_ui = None;
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        client.drain_hal(&mut frames);
        for f in frames.drain(..) {
            if let HalFrame::Event(HalEvent::VolumeUi(ui)) = f {
                got_vol_ui = Some(ui);
            }
        }
        if got_vol_ui.is_some() && client.read_state().is_guest_ready() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(client.read_state().is_guest_ready());
    assert!(dir.join(HEALTHY_FILE).is_file());
    let ui = got_vol_ui.expect("EvtVolumeUi received");
    assert_eq!(
        mzd_volume_ui_to_kodo_input(ui),
        KodoInput::VolumeUiSync {
            display_stream: KodoAudioStream::Music,
            latched_stream: KodoAudioStream::Nav,
            level: mzd_vol_to_kodo(20, 63),
            music_muted: true,
            show_overlay: true,
            is_user_mute: true,
        }
    );

    let saw_caps = srv_thread.join().unwrap();
    assert_eq!(saw_caps, Some(GUEST_CAP_REVERSE_RENDER));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unknown_opcode_skips_frame_without_dropping_hal_connection() {
    let dir = tmp_run_dir("unk");
    let _shm =
        StateShmWriter::create(&dir.join(STATE_SHM_FILE), &StateSnapshot::default()).unwrap();
    let _inp = InputServer::bind(&dir.join(INPUT_SOCK_FILE)).unwrap();
    let hal_srv = HalServer::bind(&dir.join(HAL_SOCK_FILE)).unwrap();

    let mut client = MzdGuestClient::new(&dir);
    assert!(client.connect_with_wait(Duration::from_secs(1)));
    let mut conn = accept_hal_conn(&hal_srv, Duration::from_secs(1));

    // Send two distinct unknown additive opcodes + a duplicate, then a known heartbeat event.
    send_raw_hal_frame(&conn, 0x00EE, &[1, 2, 3, 4]);
    send_raw_hal_frame(&conn, 0x00ED, &[]);
    send_raw_hal_frame(&conn, 0x00EE, &[5, 6, 7, 8]);
    conn.send_event(HalEvent::WatchdogHeartbeat {
        seq: 42,
        uptime_ms: 1_000,
    })
    .unwrap();

    let mut frames = Vec::new();
    let mut got_hb = false;
    let dl = Instant::now() + Duration::from_millis(500);
    while Instant::now() < dl && !got_hb {
        client.drain_hal(&mut frames);
        for f in frames.drain(..) {
            if matches!(
                f,
                HalFrame::Event(HalEvent::WatchdogHeartbeat { seq: 42, .. })
            ) {
                got_hb = true;
            }
        }
        if !got_hb {
            thread::sleep(Duration::from_millis(2));
        }
    }
    assert!(
        got_hb,
        "valid frame after unknown opcodes must still arrive"
    );
    assert!(
        client.is_connected(),
        "unknown additive opcode must never drop hal.sock"
    );
    assert_eq!(client.seen_unknown_opcode_len, 2);

    // Also verify `claim_drm_master()` skips an unknown opcode arriving before its Ack.
    let claim_thread = thread::spawn(move || {
        let dl = Instant::now() + Duration::from_secs(1);
        while Instant::now() < dl {
            if let Ok(Some(HalFrame::Command {
                id,
                cmd: HalCommand::ClaimDrmMaster,
                ..
            })) = conn.try_recv()
            {
                send_raw_hal_frame(&conn, 0x00EC, &[9, 9, 9, 9]);
                conn.send_ack(
                    id,
                    HalAck {
                        status: AckStatus::Ok,
                        detail: "ok".into(),
                        persisted: false,
                    },
                )
                .unwrap();
                return;
            }
            thread::sleep(Duration::from_millis(2));
        }
        panic!("server did not receive ClaimDrmMaster");
    });

    assert!(client.claim_drm_master(Duration::from_secs(1)));
    assert!(client.is_connected());
    assert_eq!(client.seen_unknown_opcode_len, 3);
    claim_thread.join().unwrap();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn transient_send_wouldblock_preserves_hal_connection_and_recovers() {
    let dir = tmp_run_dir("wb");
    let _shm =
        StateShmWriter::create(&dir.join(STATE_SHM_FILE), &StateSnapshot::default()).unwrap();
    let _inp = InputServer::bind(&dir.join(INPUT_SOCK_FILE)).unwrap();
    let hal_srv = HalServer::bind(&dir.join(HAL_SOCK_FILE)).unwrap();

    let mut client = MzdGuestClient::new(&dir);
    assert!(client.connect_with_wait(Duration::from_secs(1)));
    let mut conn = accept_hal_conn(&hal_srv, Duration::from_secs(1));

    // Shrink socket buffers so an unread peer reliably triggers `ErrorKind::WouldBlock`.
    let small: libc::c_int = 4096;
    let client_fd = client.hal_raw_fd().expect("connected hal fd");
    unsafe {
        let _ = libc::setsockopt(
            client_fd,
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&raw const small).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
        let _ = libc::setsockopt(
            conn.raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            (&raw const small).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }

    let mut hit_wouldblock = false;
    for seq in 1..=32_768u32 {
        if client
            .send_cmd(HalCommand::GuestHeartbeat { seq })
            .is_none()
        {
            hit_wouldblock = true;
            break;
        }
    }
    assert!(
        hit_wouldblock,
        "expected non-blocking hal.sock to hit WouldBlock"
    );
    assert!(
        client.is_connected(),
        "transient WouldBlock MUST preserve the live hal.sock connection"
    );

    // Drain the unread peer queue, then verify the exact same connection recovers cleanly.
    let mut drained = 0usize;
    while matches!(conn.try_recv(), Ok(Some(_))) {
        drained += 1;
    }
    assert!(drained > 0);

    let sent_id = client
        .send_cmd(HalCommand::GuestHeartbeat { seq: 99_999 })
        .expect("send must succeed once peer drains queue");
    assert!(client.is_connected());

    let mut got_recovery = false;
    let dl = Instant::now() + Duration::from_millis(500);
    while Instant::now() < dl {
        match conn.try_recv() {
            Ok(Some(HalFrame::Command {
                id,
                cmd: HalCommand::GuestHeartbeat { seq: 99_999 },
                ..
            })) => {
                assert_eq!(id, sent_id);
                got_recovery = true;
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) => thread::sleep(Duration::from_millis(2)),
            Err(e) => panic!("unexpected peer recv error: {e}"),
        }
    }
    assert!(
        got_recovery,
        "recovered command must arrive on preserved connection"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn claim_drm_master_eof_discards_dead_session_buffered_frames() {
    let dir = tmp_run_dir("eof");
    let _shm =
        StateShmWriter::create(&dir.join(STATE_SHM_FILE), &StateSnapshot::default()).unwrap();
    let _inp = InputServer::bind(&dir.join(INPUT_SOCK_FILE)).unwrap();
    let hal_srv = HalServer::bind(&dir.join(HAL_SOCK_FILE)).unwrap();

    let mut client = MzdGuestClient::new(&dir);
    assert!(client.connect_with_wait(Duration::from_secs(1)));
    let conn1 = accept_hal_conn(&hal_srv, Duration::from_secs(1));

    // Peer #1 emits an event (which `claim_drm_master` buffers) and then drops the socket (EOF)
    // without acking `ClaimDrmMaster`.
    conn1
        .send_event(HalEvent::WatchdogHeartbeat {
            seq: 777,
            uptime_ms: 100,
        })
        .unwrap();
    drop(conn1);

    assert!(!client.claim_drm_master(Duration::from_millis(500)));
    assert!(!client.is_connected());
    assert!(!client.is_guest_ready_sent());
    assert!(client.hello().is_none());

    // Dead-session buffered frame `seq: 777` must already be purged.
    let mut frames = Vec::new();
    client.drain_hal(&mut frames);
    assert!(
        frames.is_empty(),
        "dead-session buffered frames must never survive hal EOF"
    );

    // Reconnect and verify only fresh session #2 frames arrive.
    assert!(client.connect_with_wait(Duration::from_secs(1)));
    let conn2 = accept_hal_conn(&hal_srv, Duration::from_secs(1));
    conn2
        .send_event(HalEvent::WatchdogHeartbeat {
            seq: 888,
            uptime_ms: 200,
        })
        .unwrap();
    let mut seqs = Vec::new();
    let dl = Instant::now() + Duration::from_millis(500);
    while Instant::now() < dl && seqs.is_empty() {
        client.drain_hal(&mut frames);
        for f in frames.drain(..) {
            if let HalFrame::Event(HalEvent::WatchdogHeartbeat { seq, .. }) = f {
                seqs.push(seq);
            }
        }
        if seqs.is_empty() {
            thread::sleep(Duration::from_millis(2));
        }
    }
    assert_eq!(seqs, vec![888]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn claim_drm_master_caps_buffered_frames_and_respects_deadline() {
    let dir = tmp_run_dir("cap");
    let _shm =
        StateShmWriter::create(&dir.join(STATE_SHM_FILE), &StateSnapshot::default()).unwrap();
    let _inp = InputServer::bind(&dir.join(INPUT_SOCK_FILE)).unwrap();
    let hal_srv = HalServer::bind(&dir.join(HAL_SOCK_FILE)).unwrap();

    let mut client = MzdGuestClient::new(&dir);
    assert!(client.connect_with_wait(Duration::from_secs(1)));
    let mut conn = accept_hal_conn(&hal_srv, Duration::from_secs(1));

    let burst_total = (MAX_BUFFERED_HAL_FRAMES + 44) as u32;
    let srv_thread = thread::spawn(move || {
        let dl = Instant::now() + Duration::from_secs(2);
        while Instant::now() < dl {
            if let Ok(Some(HalFrame::Command {
                id,
                cmd: HalCommand::ClaimDrmMaster,
                ..
            })) = conn.try_recv()
            {
                for seq in 1..=burst_total {
                    // Pace slightly when socket buffer fills on small macOS UNIX stream buffers.
                    let send_dl = Instant::now() + Duration::from_secs(1);
                    while Instant::now() < send_dl {
                        match conn.send_event(HalEvent::WatchdogHeartbeat {
                            seq,
                            uptime_ms: u64::from(seq),
                        }) {
                            Ok(()) => break,
                            Err(_) => thread::sleep(Duration::from_millis(1)),
                        }
                    }
                }
                let ack_dl = Instant::now() + Duration::from_secs(1);
                while Instant::now() < ack_dl {
                    if conn
                        .send_ack(
                            id,
                            HalAck {
                                status: AckStatus::Ok,
                                detail: "claimed".into(),
                                persisted: false,
                            },
                        )
                        .is_ok()
                    {
                        return;
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                panic!("failed to send ClaimDrmMaster ack");
            }
            thread::sleep(Duration::from_millis(2));
        }
        panic!("server never received ClaimDrmMaster");
    });

    assert!(client.claim_drm_master(Duration::from_secs(2)));
    srv_thread.join().unwrap();

    let mut frames = Vec::new();
    client.drain_hal(&mut frames);
    assert_eq!(
        frames.len(),
        MAX_BUFFERED_HAL_FRAMES,
        "claim_drm_master must strictly cap buffered_frames at MAX_BUFFERED_HAL_FRAMES"
    );
    let first_seq = match frames.first() {
        Some(HalFrame::Event(HalEvent::WatchdogHeartbeat { seq, .. })) => *seq,
        other => panic!("unexpected first frame: {other:?}"),
    };
    let last_seq = match frames.last() {
        Some(HalFrame::Event(HalEvent::WatchdogHeartbeat { seq, .. })) => *seq,
        other => panic!("unexpected last frame: {other:?}"),
    };
    assert_eq!(first_seq, burst_total - MAX_BUFFERED_HAL_FRAMES as u32 + 1);
    assert_eq!(last_seq, burst_total);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn typed_vehicle_setting_key_roundtrip_is_complete() {
    for &mzd_k in &VEHICLE_BCM_UI_ORDER {
        assert_ne!(mzd_k, VehicleSettingKey::Custom);
        assert!(vehicle_setting_key_slot(mzd_k).is_some());
        assert_eq!(VehicleSettingKey::from_key_str(mzd_k.as_str()), mzd_k);
    }
}

#[test]
fn usb_bundle_maps_present_unnamed_and_absent() {
    assert_eq!(mzd_usb_bundle_to_kodo_ui(&UsbBundleInfo::absent()), None);

    let named = UsbBundleInfo {
        present: true,
        can_install: true,
        name: "Demo OS".into(),
        version: "1.2.3".into(),
        sha256: "abc123def456".into(),
        bundle_dir: "/run/mzd/usb-bundle/sda1".into(),
        ..Default::default()
    };
    let ui = mzd_usb_bundle_to_kodo_ui(&named).expect("present bundle");
    assert_eq!(ui.label.as_str(), "Demo OS 1.2.3");
    assert_eq!(ui.name.as_str(), "Demo OS");
    assert_eq!(ui.version.as_str(), "1.2.3");
    assert_eq!(ui.fingerprint.as_str(), "abc123def456");
    assert!(ui.can_install);

    let dup_ver = UsbBundleInfo {
        present: true,
        can_install: true,
        name: "Greenlight 2.1.0".into(),
        version: "2.1.0".into(),
        sha256: "fp-gl-210".into(),
        ..Default::default()
    };
    let ui_dup = mzd_usb_bundle_to_kodo_ui(&dup_ver).expect("dup ver bundle");
    assert_eq!(ui_dup.name.as_str(), "Greenlight");
    assert_eq!(ui_dup.version.as_str(), "2.1.0");
    assert_eq!(ui_dup.label.as_str(), "Greenlight 2.1.0");

    let unnamed = UsbBundleInfo {
        present: true,
        can_install: false,
        bundle_dir: "/run/mzd/usb-bundle/sdb1".into(),
        ..Default::default()
    };
    let ui_u = mzd_usb_bundle_to_kodo_ui(&unnamed).expect("unnamed bundle");
    assert_eq!(ui_u.label.as_str(), "<unnamed>");
    assert_eq!(ui_u.name.as_str(), "<unnamed>");
    assert_eq!(ui_u.version.as_str(), "");
    assert!(!ui_u.can_install);
    assert!(
        ui_u.fingerprint
            .as_str()
            .contains("/run/mzd/usb-bundle/sdb1")
    );
}

#[test]
fn lifecycle_ui_maps_live_usb_flag_bit_21() {
    let mut snap = StateSnapshot::default();
    let normal = mzd_lifecycle_to_kodo_ui(
        &snap,
        GuestStorageBacking::Boot1,
        true,
        false,
        InterlockBlock::None,
    );
    assert!(!normal.live_usb_try);
    assert!(!snap.is_live_usb());

    snap.flags |= MzdFlags::LIVE_USB;
    let live_usb = mzd_lifecycle_to_kodo_ui(
        &snap,
        GuestStorageBacking::Memory,
        false,
        false,
        InterlockBlock::None,
    );
    assert!(live_usb.live_usb_try);
    assert!(snap.is_live_usb());
}

#[test]
fn wave29_hello_maps_all_31_bcm_settings_and_mask_bits() {
    let all_mask = VEHICLE_BCM_UI_ORDER
        .iter()
        .fold(0u32, |acc, &k| acc | k.mask_bit());
    let hello = HalHello {
        board_id: "mazda-gen1-imx6q".into(),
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
        verified_eq_mask: 0,
        verified_bcm_mask: all_mask,
        audio_eq: Vec::new(),
        vehicle_settings: VEHICLE_BCM_UI_ORDER
            .iter()
            .map(|&k| k.verified_descriptor(true))
            .collect(),
        guest_storage: GuestStorageInfo {
            path: "/var/lib/mzd/guest/greenlight".into(),
            backing: GuestStorageBacking::Memory,
            quota_bytes: 0,
        },
    };

    let st = mzd_hello_to_kodo_vehicle_state(&hello, &KodoVehicleState::default());
    assert_eq!(st.bcm_verified.len(), VEHICLE_BCM_COUNT);
    for &key in &VEHICLE_BCM_UI_ORDER {
        let slot = vehicle_setting_key_slot(key).expect("slot");
        assert!(
            st.bcm_verified[slot],
            "Wave 29 key {key:?} (slot {slot}) must be verified"
        );
    }
    assert!(
        st.bcm_verified[vehicle_setting_key_slot(VehicleSettingKey::DistanceUnitMiles).unwrap()]
    );
    assert!(
        st.bcm_verified[vehicle_setting_key_slot(VehicleSettingKey::TempUnitFahrenheit).unwrap()]
    );
    assert!(st.bcm_verified[vehicle_setting_key_slot(VehicleSettingKey::HudCalibration).unwrap()]);
    assert!(st.bcm_verified[vehicle_setting_key_slot(VehicleSettingKey::AfsEnabled).unwrap()]);
}

#[test]
fn wave29_hello_respects_live_tx_false_kill_switches_despite_nonzero_masks() {
    let all_eq_mask = AUDIO_EQ_UI_ORDER
        .iter()
        .fold(0u32, |acc, &p| acc | p.mask_bit());
    let all_bcm_mask = VEHICLE_BCM_UI_ORDER
        .iter()
        .fold(0u32, |acc, &k| acc | k.mask_bit());

    let hello_disabled = HalHello {
        board_id: "mazda-gen1-imx6q".into(),
        display: [800, 480],
        has_backup_camera: true,
        has_carplay: true,
        has_tuner: true,
        has_hud: true,
        hud_support: CapabilitySupport::Verified,
        hud_live_tx_enabled: false,
        bose_amp: true,
        max_volume: 63,
        region: VehicleRegion::NorthAmerica,
        boot1_bytes: 0,
        verified_eq_mask: all_eq_mask,
        verified_bcm_mask: all_bcm_mask,
        audio_eq: AUDIO_EQ_UI_ORDER
            .iter()
            .map(|&p| AudioEqDescriptor {
                param: p,
                support: CapabilitySupport::Verified,
                min: -6,
                max: 6,
                default: 0,
                live_tx: false,
            })
            .collect(),
        vehicle_settings: VEHICLE_BCM_UI_ORDER
            .iter()
            .map(|&k| k.verified_descriptor(false))
            .collect(),
        guest_storage: GuestStorageInfo {
            path: "/var/lib/mzd/guest/greenlight".into(),
            backing: GuestStorageBacking::Memory,
            quota_bytes: 0,
        },
    };
    let st_off = mzd_hello_to_kodo_vehicle_state(&hello_disabled, &KodoVehicleState::default());
    assert!(!st_off.hud_verified);
    assert!(
        st_off.eq_verified.iter().all(|&v| !v),
        "MZD_EQ_LIVE_TX=0 must keep all eq_verified=false despite non-zero verified_eq_mask"
    );
    assert!(
        st_off.bcm_verified.iter().all(|&v| !v),
        "MZD_BCM_LIVE_TX=0 must keep all bcm_verified=false despite non-zero verified_bcm_mask"
    );

    let hello_legacy = HalHello {
        audio_eq: Vec::new(),
        vehicle_settings: Vec::new(),
        ..hello_disabled
    };
    let st_legacy = mzd_hello_to_kodo_vehicle_state(&hello_legacy, &KodoVehicleState::default());
    for &p in &AUDIO_EQ_UI_ORDER {
        assert!(st_legacy.eq_verified[audio_eq_param_slot(p)]);
    }
    for &k in &VEHICLE_BCM_UI_ORDER {
        assert_eq!(
            st_legacy.bcm_verified[vehicle_setting_key_slot(k).unwrap()],
            k.mask_bit() != 0,
            "legacy mask-only Hello must verify 1..=31 and fail closed on extended keys 32..=39 ({k:?})"
        );
    }
}

#[test]
fn hello_hydrates_m2_safety_keys_min_max_bounds_and_ldws_region_mode() {
    use greenlight_kodo::state::LdwsSensitivityMode;

    let make_hello = |region: VehicleRegion, descs: Vec<VehicleSettingDescriptor>| HalHello {
        board_id: "mazda-gen1-imx6q".into(),
        display: [800, 480],
        has_backup_camera: true,
        has_carplay: true,
        has_tuner: true,
        has_hud: false,
        hud_support: CapabilitySupport::Unsupported,
        hud_live_tx_enabled: false,
        bose_amp: false,
        max_volume: 63,
        region,
        boot1_bytes: 0,
        verified_eq_mask: 0,
        verified_bcm_mask: 0,
        audio_eq: Vec::new(),
        vehicle_settings: descs,
        guest_storage: GuestStorageInfo {
            path: "/var/lib/mzd/guest/greenlight".into(),
            backing: GuestStorageBacking::Memory,
            quota_bytes: 0,
        },
    };

    let sbs_dist_slot = vehicle_setting_key_slot(VehicleSettingKey::SbsWarningDistance).unwrap();
    let ldws_t_slot = vehicle_setting_key_slot(VehicleSettingKey::LdwsTiming).unwrap();

    // NA GT trim: radar SbsWarningDistance (0..=1), NA LdwsTiming (1..=2) -> TwoStepNoMedium.
    let na_st = mzd_hello_to_kodo_vehicle_state(
        &make_hello(
            VehicleRegion::NorthAmerica,
            vec![
                VehicleSettingKey::SbsEnabled.verified_descriptor(true),
                VehicleSettingKey::SbsWarningDistance.verified_descriptor_with_bounds(true, 0, 1),
                VehicleSettingKey::LdwsTiming.verified_descriptor_with_bounds(true, 1, 2),
                VehicleSettingKey::LdwsWarningSensitivity
                    .verified_descriptor_with_bounds(true, 0, 2),
            ],
        ),
        &KodoVehicleState::default(),
    );
    assert_eq!(
        na_st.bcm_bounds(VehicleSettingKey::SbsWarningDistance),
        (0, 1)
    );
    assert_eq!(na_st.bcm_bounds(VehicleSettingKey::LdwsTiming), (1, 2));
    assert_eq!(na_st.ldws_sens_mode, LdwsSensitivityMode::TwoStepNoMedium);
    assert_eq!(na_st.bcm_min_values[ldws_t_slot], 1);
    assert_eq!(na_st.bcm_max_values[sbs_dist_slot], 1);

    // EU facelift camera SCBS + EU LDWS: camera SbsWarningDistance (0..=2), LdwsTiming (0..=3) -> ThreeStep.
    let eu_st = mzd_hello_to_kodo_vehicle_state(
        &make_hello(
            VehicleRegion::Europe,
            vec![
                VehicleSettingKey::ScbsEnabled.verified_descriptor(true),
                VehicleSettingKey::SbsWarningDistance.verified_descriptor_with_bounds(true, 0, 2),
                VehicleSettingKey::LdwsTiming.verified_descriptor_with_bounds(true, 0, 3),
                VehicleSettingKey::LdwsWarningSensitivity
                    .verified_descriptor_with_bounds(true, 0, 2),
            ],
        ),
        &na_st,
    );
    assert!(!eu_st.bcm_verified[vehicle_setting_key_slot(VehicleSettingKey::SbsEnabled).unwrap()]);
    assert_eq!(
        eu_st.bcm_bounds(VehicleSettingKey::SbsWarningDistance),
        (0, 2)
    );
    assert_eq!(eu_st.bcm_bounds(VehicleSettingKey::LdwsTiming), (0, 3));
    assert_eq!(eu_st.ldws_sens_mode, LdwsSensitivityMode::ThreeStep);

    // Malformed min > max descriptor falls back safely to canonical key defaults AND does NOT
    // poison ldws_sens_mode on an EU vehicle!
    let bad_st = mzd_hello_to_kodo_vehicle_state(
        &make_hello(
            VehicleRegion::Europe,
            vec![VehicleSettingKey::LdwsTiming.verified_descriptor_with_bounds(true, 3, 1)],
        ),
        &KodoVehicleState::default(),
    );
    assert_eq!(bad_st.bcm_bounds(VehicleSettingKey::LdwsTiming), (0, 3));
    assert_eq!(bad_st.ldws_sens_mode, LdwsSensitivityMode::ThreeStep);

    // InvalidValue-learned TwoStepNoMedium survives subsequent HalHello rebroadcasts without
    // LdwsTiming when region is Unknown or unchanged, and resets only on explicit region switch.
    let mut learned = mzd_hello_to_kodo_vehicle_state(
        &make_hello(
            VehicleRegion::Europe,
            vec![VehicleSettingKey::LdwsWarningSensitivity.verified_descriptor(true)],
        ),
        &KodoVehicleState::default(),
    );
    assert_eq!(learned.ldws_sens_mode, LdwsSensitivityMode::ThreeStep);
    learned.ldws_sens_mode = LdwsSensitivityMode::TwoStepNoMedium;

    let same_region = mzd_hello_to_kodo_vehicle_state(
        &make_hello(
            VehicleRegion::Europe,
            vec![
                VehicleSettingKey::LdwsWarningSensitivity.verified_descriptor(true),
                VehicleSettingKey::WalkAwayLock.verified_descriptor(true),
            ],
        ),
        &learned,
    );
    assert_eq!(
        same_region.ldws_sens_mode,
        LdwsSensitivityMode::TwoStepNoMedium
    );

    let unknown_region = mzd_hello_to_kodo_vehicle_state(
        &make_hello(
            VehicleRegion::Unknown,
            vec![VehicleSettingKey::LdwsWarningSensitivity.verified_descriptor(true)],
        ),
        &learned,
    );
    assert_eq!(
        unknown_region.ldws_sens_mode,
        LdwsSensitivityMode::TwoStepNoMedium
    );

    let explicit_jp = mzd_hello_to_kodo_vehicle_state(
        &make_hello(
            VehicleRegion::Japan,
            vec![VehicleSettingKey::LdwsWarningSensitivity.verified_descriptor(true)],
        ),
        &learned,
    );
    assert_eq!(explicit_jp.ldws_sens_mode, LdwsSensitivityMode::ThreeStep);
}

#[test]
fn hello_hydrates_per_trim_door_lock_mode_bounds_from_veh_setting_desc() {
    let dlm_slot = vehicle_setting_key_slot(VehicleSettingKey::DoorLockMode).unwrap();
    let make_hello = |desc: VehicleSettingDescriptor| HalHello {
        board_id: "mazda-gen1-imx6q".into(),
        display: [800, 480],
        has_backup_camera: true,
        has_carplay: true,
        has_tuner: true,
        has_hud: false,
        hud_support: CapabilitySupport::Unsupported,
        hud_live_tx_enabled: false,
        bose_amp: false,
        max_volume: 63,
        region: VehicleRegion::NorthAmerica,
        boot1_bytes: 0,
        verified_eq_mask: 0,
        verified_bcm_mask: VehicleSettingKey::DoorLockMode.mask_bit(),
        audio_eq: Vec::new(),
        vehicle_settings: vec![desc],
        guest_storage: GuestStorageInfo {
            path: "/var/lib/mzd/guest/greenlight".into(),
            backing: GuestStorageBacking::Memory,
            quota_bytes: 0,
        },
    };

    let st_mt = mzd_hello_to_kodo_vehicle_state(
        &make_hello(VehicleSettingKey::DoorLockMode.verified_descriptor_with_bounds(true, 0, 2)),
        &KodoVehicleState::default(),
    );
    assert!(st_mt.bcm_verified[dlm_slot]);
    assert_eq!(st_mt.bcm_max_values[dlm_slot], 2);

    let st_at5 = mzd_hello_to_kodo_vehicle_state(
        &make_hello(VehicleSettingKey::DoorLockMode.verified_descriptor_with_bounds(true, 0, 4)),
        &st_mt,
    );
    assert_eq!(st_at5.bcm_max_values[dlm_slot], 4);

    let st_at6 = mzd_hello_to_kodo_vehicle_state(
        &make_hello(VehicleSettingKey::DoorLockMode.verified_descriptor_with_bounds(true, 0, 5)),
        &st_at5,
    );
    assert_eq!(st_at6.bcm_max_values[dlm_slot], 5);

    // Legacy descriptor without bounds (`None`) preserves prior `bcm_max_values` cleanly.
    let legacy_desc = VehicleSettingDescriptor {
        key_id: VehicleSettingKey::DoorLockMode,
        key: VehicleSettingKey::DoorLockMode.as_str().into(),
        support: CapabilitySupport::Verified,
        value_kind: 1,
        live_tx: true,
        min_value: None,
        max_value: None,
    };
    let st_legacy = mzd_hello_to_kodo_vehicle_state(&make_hello(legacy_desc), &st_at5);
    assert_eq!(st_legacy.bcm_max_values[dlm_slot], 4);
}

#[test]
fn read_state_retains_last_valid_snapshot_across_contended_seqlock_and_corrupt_header() {
    use std::io::{Seek, SeekFrom, Write};

    let dir = tmp_run_dir("shm_seqlock");
    let shm_path = dir.join(STATE_SHM_FILE);
    let init = StateSnapshot {
        flags: MzdFlags::REVERSE_ACTIVE | MzdFlags::NIGHT_MODE | MzdFlags::ACC_ON,
        steering_deg_x10: -125,
        ..Default::default()
    };
    let mut writer = StateShmWriter::create(&shm_path, &init).unwrap();
    writer.publish(&init);

    let mut client = MzdGuestClient::new(&dir);
    assert!(client.connect_with_wait(Duration::from_millis(200)));
    let snap1 = client.read_state();
    assert!(snap1.is_valid_header());
    assert!(snap1.is_reverse());
    assert!(snap1.is_night_mode());
    assert_eq!(snap1.steering_deg_x10, -125);

    // Simulate writer mid-publish contention: odd `seq` at byte offset 8 causes `try_read()` to
    // return `None`. `MzdGuestClient::read_state()` MUST retain `last_snapshot` (never zeroed!).
    let mut raw = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&shm_path)
        .unwrap();
    raw.seek(SeekFrom::Start(8)).unwrap();
    raw.write_all(&3u32.to_ne_bytes()).unwrap();
    raw.sync_data().unwrap();

    let snap_contended = client.read_state();
    assert!(snap_contended.is_valid_header());
    assert!(
        snap_contended.is_reverse(),
        "contended seqlock must NEVER drop REVERSE_ACTIVE for 1 frame"
    );
    assert!(snap_contended.is_night_mode());
    assert_eq!(snap_contended.steering_deg_x10, -125);

    // Simulate zeroed/uninitialized SHM header bytes 0..4 -> must still retain last valid snapshot.
    raw.seek(SeekFrom::Start(0)).unwrap();
    raw.write_all(&[0u8; 4]).unwrap();
    raw.sync_data().unwrap();

    let snap_bad_hdr = client.read_state();
    assert!(snap_bad_hdr.is_valid_header());
    assert!(snap_bad_hdr.is_reverse());

    // Restore valid header and publish Reverse cleared -> client observes fresh committed snapshot.
    raw.seek(SeekFrom::Start(0)).unwrap();
    raw.write_all(b"MZDS").unwrap();
    raw.sync_data().unwrap();
    let mut cleared = init;
    cleared.flags = MzdFlags::ACC_ON;
    writer.publish(&cleared);

    let snap_after = client.read_state();
    assert!(snap_after.is_valid_header());
    assert!(!snap_after.is_reverse());
    assert!(!snap_after.is_night_mode());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn read_state_reports_invalid_header_before_first_committed_shm_publish() {
    use std::io::{Seek, SeekFrom, Write};

    let dir = tmp_run_dir("shm-precommit");
    let shm_path = dir.join(STATE_SHM_FILE);

    // 1. Disconnected fresh client MUST report `!is_valid_header()` so `shm_sync.rs` does not
    //    clobber live `hal.sock` state with synthetic `StateSnapshot::default()` zeros.
    let mut client = MzdGuestClient::new(&dir);
    assert!(
        !client.read_state().is_valid_header(),
        "disconnected MzdGuestClient must report invalid header before first SHM commit"
    );

    // 2. Zeroed 64-byte `state.shm` (before writer publishes) still reports `!is_valid_header()`.
    fs::write(&shm_path, [0u8; 64]).unwrap();
    let _ = client.connect_with_wait(Duration::from_millis(50));
    assert!(client.shm.is_some());
    assert!(
        !client.read_state().is_valid_header(),
        "zeroed state.shm must report invalid header"
    );

    // 3. Initially contended seqlock (valid `MZDS` magic + version/size, odd `seq == 1`) before any
    //    commit MUST still report `!is_valid_header()`.
    let mut raw = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&shm_path)
        .unwrap();
    let mut uncomm = [0u8; 64];
    uncomm[0..4].copy_from_slice(b"MZDS");
    uncomm[4..6].copy_from_slice(&1u16.to_le_bytes());
    uncomm[6..8].copy_from_slice(&64u16.to_le_bytes());
    uncomm[8..12].copy_from_slice(&1u32.to_ne_bytes());
    raw.seek(SeekFrom::Start(0)).unwrap();
    raw.write_all(&uncomm).unwrap();
    raw.sync_data().unwrap();
    assert!(
        !client.read_state().is_valid_header(),
        "initially contended odd-seq state.shm must remain invalid until first committed publish"
    );

    // 4. First valid committed publish flips `is_valid_header()` to `true` and stays retained across
    //    subsequent contention or header corruption.
    let committed = StateSnapshot {
        flags: MzdFlags::ACC_ON | MzdFlags::SCREEN_OFF | MzdFlags::NIGHT_MODE,
        backlight_pct: 42,
        ..Default::default()
    };
    let _writer = StateShmWriter::create(&shm_path, &committed).unwrap();
    let snap = client.read_state();
    assert!(snap.is_valid_header());
    assert!((snap.flags & MzdFlags::SCREEN_OFF) != 0);
    assert!(snap.is_night_mode());
    assert_eq!(snap.backlight_pct, 42);

    raw.seek(SeekFrom::Start(8)).unwrap();
    raw.write_all(&3u32.to_ne_bytes()).unwrap();
    raw.sync_data().unwrap();
    let retained = client.read_state();
    assert!(retained.is_valid_header());
    assert!((retained.flags & MzdFlags::SCREEN_OFF) != 0);
    assert!(retained.is_night_mode());
    assert_eq!(retained.backlight_pct, 42);

    let _ = fs::remove_dir_all(&dir);
}
