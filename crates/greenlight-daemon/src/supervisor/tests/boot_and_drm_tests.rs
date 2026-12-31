// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for cold-boot waterfall, DRM master yield/reclaim, demand-driven CarPlay flips,
//! direct overlay eligibility, Reverse camera signal arbitration, and GNSS-to-Maps routing.

use super::settled_demand_eligible;
use crate::maps::MapRuntime;
use crate::mzd_adapter::MzdGuestClient;
use crate::subsystems::GnssMapsAction;
use crate::supervisor::boot_waterfall::{
    BootWaterfall, ColdBootEngineConfig, emit_guest_warmed_once_with, prepare_cold_boot_engine,
    should_start_deferred_boot_subsystems, should_start_deferred_boot_subsystems_for_frame,
    stamp_guest_warmed_marker,
};
use crate::supervisor::display_backend::{
    DrmYieldTracker, guest_ready_caps_for_display, reclaim_or_reopen_host_slot,
    reconnect_dmabuf_ipc_slots_after_reopen, reopen_with_retries,
};
use crate::supervisor::drm_flip::{
    DemandFlipState, DemandHostReadiness, DemandSceneState, FlipPacing, classify_gles_missed_vsync,
    frame_in_transition, is_demand_carplay_eligible, is_demand_flip_missed_vsync,
    is_direct_overlay_carplay_eligible, wait_for_demand_events,
};
use crate::supervisor::hal_dispatch::apply_gnss_maps_action;
use crate::supervisor::shm_sync::{
    apply_continuity_poll_batch, resolve_tick_snapshot_after_reclaim,
};
use crate::supervisor::video::camera::resolve_reverse_camera_signal;
use greenlight_kodo::state::{
    KodoEngine, KodoFrameState, KodoInput, LifecycleOpKind, LifecycleOpState, PairedDeviceUi,
    ReverseExitPhase, Screen, VolHudPhase,
};
use greenlight_recorder::FlightEmitter;
use mzd_protocol::{
    AckStatus, DrmYieldReason, GUEST_CAP_BOOT_UI, GUEST_CAP_BT_PAIRING_EVENTS,
    GUEST_CAP_EXTENDED_TELEMETRY, GUEST_CAP_REVERSE_RENDER, HAL_SOCK_FILE, HalAck, HalCommand,
    HalFrame, HalServer, MzdFlags, STATE_SHM_FILE, StateShmWriter, StateSnapshot,
};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn cold_cfg(
    init_rev: bool,
    init_cam_locked: bool,
    initial_should_sleep: bool,
) -> ColdBootEngineConfig {
    ColdBootEngineConfig {
        init_rev,
        init_cam_locked,
        init_cam_warming: false,
        initial_should_sleep,
    }
}

fn verify_drm_yield_wire_sequence(
    snap_rev_no_fo: &StateSnapshot,
    snap_rev_fo: &StateSnapshot,
    snap_clear: &StateSnapshot,
) {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = PathBuf::from(format!("/tmp/gl-yield-seq-{}-{ns}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut shm_w = StateShmWriter::create(&dir.join(STATE_SHM_FILE), snap_rev_no_fo).unwrap();
    let hal_srv = HalServer::bind(&dir.join(HAL_SOCK_FILE)).unwrap();
    let snap_rev_fo_copy = *snap_rev_fo;
    let snap_clear_copy = *snap_clear;

    let srv = thread::spawn(move || {
        let mut order = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut conn = None;
        while Instant::now() < deadline && order.len() < 3 {
            if conn.is_none()
                && let Ok(Some(c)) = hal_srv.accept_nonblocking()
            {
                conn = Some(c);
            }
            if let Some(ref mut c) = conn
                && let Ok(Some(HalFrame::Command { id, cmd, .. })) = c.try_recv()
            {
                match cmd {
                    HalCommand::DrmYielded => {
                        order.push("drm_yielded");
                        shm_w.publish(&snap_rev_fo_copy);
                        let _ = c.send_ack(
                            id,
                            HalAck {
                                status: AckStatus::Ok,
                                detail: "yielded".into(),
                                persisted: false,
                            },
                        );
                    }
                    HalCommand::ClaimDrmMaster => {
                        order.push("claim_drm_master");
                        shm_w.publish(&snap_clear_copy);
                        let _ = c.send_ack(
                            id,
                            HalAck {
                                status: AckStatus::Ok,
                                detail: "claimed".into(),
                                persisted: false,
                            },
                        );
                    }
                    HalCommand::GuestReady { caps } => {
                        assert_eq!(
                            caps,
                            GUEST_CAP_REVERSE_RENDER
                                | GUEST_CAP_BOOT_UI
                                | GUEST_CAP_EXTENDED_TELEMETRY
                                | GUEST_CAP_BT_PAIRING_EVENTS
                        );
                        order.push("guest_ready");
                        let _ = c.send_ack(
                            id,
                            HalAck {
                                status: AckStatus::Ok,
                                detail: "ready".into(),
                                persisted: false,
                            },
                        );
                    }
                    _ => {}
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
        order
    });

    let mut client = MzdGuestClient::new(&dir);
    assert!(client.connect_with_wait(Duration::from_secs(1)));
    let yid = client.send_cmd_ack(HalCommand::DrmYielded).unwrap();
    let mut ytrack = DrmYieldTracker::default();
    ytrack.begin_yield(DrmYieldReason::Reverse, Some(yid), Instant::now());

    let mut frames = Vec::new();
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        client.drain_hal(&mut frames);
        let s = client.read_state();
        for f in frames.drain(..) {
            if let HalFrame::Ack { id, .. } = f {
                ytrack.on_hal_ack(id, &s, Instant::now());
            }
        }
        if matches!(
            ytrack,
            DrmYieldTracker::YieldedToLayer1 {
                saw_failover: true,
                ..
            }
        ) {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(!ytrack.poll_ready_to_reclaim(&client.read_state(), Instant::now()));
    assert!(ytrack.poll_ready_to_reclaim(snap_clear, Instant::now()));
    assert!(client.claim_drm_master(Duration::from_millis(500)));
    assert!(!client.read_state().is_drm_failover());
    assert!(
        client
            .send_cmd_ack(HalCommand::GuestReady {
                caps: guest_ready_caps_for_display(true),
            })
            .is_some()
    );

    let order = srv.join().unwrap();
    assert_eq!(
        order,
        vec!["drm_yielded", "claim_drm_master", "guest_ready"]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn p1_1_yield_drm_master_waits_for_ack_and_failover_then_claims_drm_master() {
    let t0 = Instant::now();
    let mut tracker = DrmYieldTracker::default();
    let snap_rev_no_fo = StateSnapshot {
        flags: MzdFlags::REVERSE_ACTIVE,
        ..Default::default()
    };
    let snap_rev_fo = StateSnapshot {
        flags: MzdFlags::REVERSE_ACTIVE | MzdFlags::DRM_FAILOVER,
        ..Default::default()
    };
    let snap_clear = StateSnapshot::default();

    tracker.begin_yield(DrmYieldReason::Reverse, Some(7), t0);
    assert!(
        !tracker.poll_ready_to_reclaim(&snap_rev_no_fo, t0 + Duration::from_millis(16)),
        "must wait for DrmYielded Ack / DRM_FAILOVER transition instead of racing at +16 ms"
    );
    assert!(
        !tracker.poll_ready_to_reclaim(&snap_clear, t0 + Duration::from_millis(16)),
        "must wait for DrmYielded Ack even if Reverse dropped before Ack arrived"
    );

    tracker.on_hal_ack(7, &snap_rev_fo, t0 + Duration::from_millis(20));
    assert!(!tracker.poll_ready_to_reclaim(&snap_rev_fo, t0 + Duration::from_millis(100)));
    assert!(!tracker.poll_ready_to_reclaim(&snap_rev_no_fo, t0 + Duration::from_millis(120)));

    assert!(tracker.poll_ready_to_reclaim(&snap_clear, t0 + Duration::from_millis(150)));
    tracker.mark_reclaimed();
    assert!(!tracker.poll_ready_to_reclaim(&snap_clear, t0 + Duration::from_millis(160)));

    tracker.begin_yield(DrmYieldReason::Recovery, Some(9), t0);
    tracker.on_hal_ack(9, &snap_clear, t0 + Duration::from_millis(10));
    assert!(!tracker.poll_ready_to_reclaim(&snap_clear, t0 + Duration::from_millis(50)));
    assert!(!tracker.poll_ready_to_reclaim(&snap_rev_fo, t0 + Duration::from_millis(80)));
    assert!(tracker.poll_ready_to_reclaim(&snap_clear, t0 + Duration::from_millis(120)));

    verify_drm_yield_wire_sequence(&snap_rev_no_fo, &snap_rev_fo, &snap_clear);
}

#[test]
fn p1_3_guest_ready_caps_fails_safe_without_display() {
    assert_eq!(
        guest_ready_caps_for_display(true),
        GUEST_CAP_REVERSE_RENDER
            | GUEST_CAP_BOOT_UI
            | GUEST_CAP_EXTENDED_TELEMETRY
            | GUEST_CAP_BT_PAIRING_EVENTS
    );
    assert_eq!(guest_ready_caps_for_display(false), 0);
}

#[test]
fn walkup4_p1_3_prepare_cold_boot_engine_arms_fast_280ms_reveal_and_guards_rev_and_sleep() {
    let mut eng = KodoEngine::new_live();
    assert!(prepare_cold_boot_engine(
        &mut eng,
        cold_cfg(false, false, false)
    ));
    assert!(eng.is_cold_boot_reveal_armed());
    assert_eq!(eng.frame().wake, 0.0);

    eng.begin_cold_boot_reveal();
    eng.step(1.0 / 60.0, 0.016);
    assert!(
        eng.frame().wake > 0.025 && eng.frame().wake_reveal_u > 0.025,
        "cohesive 520 ms First Breath reveal must advance cleanly on Frame 1 (got wake={:.4}, u={:.4})",
        eng.frame().wake,
        eng.frame().wake_reveal_u
    );
    for i in 2..=32 {
        eng.step(1.0 / 60.0, i as f64 / 60.0);
    }
    assert!(
        eng.frame().wake >= 0.999,
        "cohesive 520 ms First Breath reveal must settle by 533 ms (got {:.4})",
        eng.frame().wake
    );

    let mut rev_eng = KodoEngine::new_live();
    assert!(!prepare_cold_boot_engine(
        &mut rev_eng,
        cold_cfg(true, true, false)
    ));
    assert!(!rev_eng.is_cold_boot_reveal_armed());
    assert_eq!(rev_eng.frame().screen, Screen::Reverse);

    let mut sleep_eng = KodoEngine::new_live();
    assert!(!prepare_cold_boot_engine(
        &mut sleep_eng,
        cold_cfg(false, false, true)
    ));
    assert!(!sleep_eng.is_cold_boot_reveal_armed());
    assert!(!sleep_eng.frame().awake);
}

#[test]
fn wave8_cold_boot_deferred_subsystems_waits_for_first_breath_settle() {
    assert!(!should_start_deferred_boot_subsystems(
        0.0,
        true,
        false,
        Duration::from_millis(0),
    ));
    assert!(!should_start_deferred_boot_subsystems(
        0.75,
        true,
        false,
        Duration::from_millis(450),
    ));
    assert!(!should_start_deferred_boot_subsystems(
        0.994,
        true,
        false,
        Duration::from_millis(649),
    ));

    assert!(should_start_deferred_boot_subsystems(
        0.995,
        true,
        false,
        Duration::from_millis(520),
    ));
    assert!(should_start_deferred_boot_subsystems(
        0.50,
        true,
        false,
        Duration::from_millis(650),
    ));
    assert!(should_start_deferred_boot_subsystems(
        0.0,
        true,
        true,
        Duration::from_millis(0),
    ));
    assert!(should_start_deferred_boot_subsystems(
        0.0,
        false,
        false,
        Duration::from_millis(0),
    ));
}

#[test]
fn wave10_stamp_guest_warmed_marker_atomic_and_nonexistent_dir_noop() {
    let base =
        std::env::temp_dir().join(format!("greenlight-w10-warmed-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);

    let missing = base.join("does-not-exist");
    assert!(!stamp_guest_warmed_marker(&missing).unwrap());
    assert!(!missing.exists());

    std::fs::create_dir_all(&base).unwrap();
    assert!(stamp_guest_warmed_marker(&base).unwrap());
    let marker = base.join("guest-warmed");
    let meta = std::fs::symlink_metadata(&marker).unwrap();
    assert!(meta.file_type().is_file() && !meta.file_type().is_symlink());
    let body = std::fs::read_to_string(&marker).unwrap();
    assert_eq!(body, format!("pid={}\n", std::process::id()));
    let entries: Vec<_> = std::fs::read_dir(&base)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(
        entries.len(),
        1,
        "atomic rename must leave zero .tmp files behind"
    );

    #[cfg(unix)]
    {
        let target = base.join("untouched-target");
        std::fs::write(&target, "SAFE\n").unwrap();
        std::fs::remove_file(&marker).unwrap();
        std::os::unix::fs::symlink(&target, &marker).unwrap();
        assert!(stamp_guest_warmed_marker(&base).unwrap());
        let meta2 = std::fs::symlink_metadata(&marker).unwrap();
        assert!(meta2.file_type().is_file() && !meta2.file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "SAFE\n");
    }

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn wave10b_emit_guest_warmed_runs_waterfall_strictly_before_stamping_marker() {
    let base = std::env::temp_dir().join(format!(
        "greenlight-w10b-warmed-order-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    let waterfall = BootWaterfall::new(FlightEmitter::new("test"));
    let marker = base.join("guest-warmed");
    let mut stamp_called = false;
    let mut saw_stage_before_stamp = false;

    emit_guest_warmed_once_with(&waterfall, &base, "kodo_gles2", 3_349, |dir| {
        stamp_called = true;
        assert!(
            !marker.exists(),
            "guest-warmed marker must NOT exist before stamp_fn executes"
        );
        saw_stage_before_stamp = waterfall
            .seen
            .lock()
            .map(|s| s.contains("kodo_warmed"))
            .unwrap_or(false);
        stamp_guest_warmed_marker(dir)
    });

    assert!(stamp_called, "stamp_fn must be invoked");
    assert!(
        saw_stage_before_stamp,
        "BOOT_STAGE stage=kodo_warmed must emit strictly BEFORE stamping guest-warmed"
    );
    assert!(
        marker.is_file(),
        "guest-warmed marker must exist atomically after emit_guest_warmed_once_with"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn wave11_frame_in_transition_covers_native_transitions_and_scroll() {
    let mut f = KodoFrameState {
        screen: Screen::Home,
        awake: true,
        wake: 1.0,
        screen_w: [1.0, 0.0, 0.0],
        ..KodoFrameState::default()
    };
    let idle_scroll = (f.set_scroll_y, f.cat_x, f.row_screen_y);
    assert!(
        !frame_in_transition(&f, idle_scroll),
        "settled Home must not report in_transition"
    );

    f.screen_w = [0.6, 0.0, 0.4];
    assert!(frame_in_transition(&f, idle_scroll));
    f.screen_w = [1.0, 0.0, 0.0];

    f.cam_vel = 120.0;
    assert!(frame_in_transition(&f, idle_scroll));
    f.cam_vel = 0.0;

    f.screen = Screen::Settings;
    f.set_scroll_y = idle_scroll.0 + 14.0;
    assert!(frame_in_transition(&f, idle_scroll));
    assert!(!frame_in_transition(
        &f,
        (f.set_scroll_y, f.cat_x, f.row_screen_y)
    ));
}

#[test]
fn wave11_p1_3_prepare_cold_boot_engine_stealth_sleep_snaps_wake_zero_immediately() {
    let mut eng = KodoEngine::new_live();
    let paint_frame1 = prepare_cold_boot_engine(&mut eng, cold_cfg(false, false, true));
    assert!(!paint_frame1);
    assert!(!eng.frame().awake);
    assert_eq!(eng.frame().wake, 0.0);
    eng.step(1.0 / 60.0, 0.016);
    assert_eq!(
        eng.frame().wake,
        0.0,
        "stealth Pre-Wake must remain pinned at wake == 0.0 across Frame 0/1"
    );
    assert_eq!(
        eng.drain_actions().count(),
        0,
        "cold stealth sleep must not emit spurious RequestDeepSleep / SetScreenOff"
    );

    let mut awake_eng = KodoEngine::new_live();
    for i in 0..90 {
        awake_eng.step(1.0 / 60.0, (i as f64) / 60.0);
    }
    assert!(awake_eng.frame().wake > 0.99);
    assert!(!prepare_cold_boot_engine(
        &mut awake_eng,
        cold_cfg(false, false, true)
    ));
    assert!(!awake_eng.frame().awake);
    assert_eq!(awake_eng.frame().wake, 0.0);
}

#[test]
fn wave11b_apply_gnss_maps_action_updates_kodo_gps_lock_and_loss() {
    let mut eng = KodoEngine::new_live();
    let mut map_rt: Option<MapRuntime> = None;
    assert!(!eng.frame().map.gps_valid);

    apply_gnss_maps_action(
        GnssMapsAction::Fix {
            lat_deg: 43.073_051,
            lon_deg: -89.401_230,
            heading_deg: 180.25,
            speed_mps: 12.5,
            horizontal_accuracy_m: 4.75,
            timestamp_ms: 42_500,
        },
        &mut map_rt,
        &mut eng,
        1.0,
    );
    eng.step(1.0 / 60.0, 1.016);
    assert!(eng.frame().map.gps_valid);
    assert!((eng.frame().map.camera_lat - 43.073_051).abs() < 1e-6);
    assert!((eng.frame().map.camera_lon + 89.401_230).abs() < 1e-6);

    apply_gnss_maps_action(GnssMapsAction::Lost, &mut map_rt, &mut eng, 2.0);
    eng.step(1.0 / 60.0, 2.016);
    assert!(!eng.frame().map.gps_valid);
}

#[test]
fn wave16b_demand_carplay_eligibility_exits_on_every_overlay_transition_reverse_and_unbound() {
    let mut eng = KodoEngine::new_live();
    eng.step(0.8, 1.0);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 1.0);
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), 1.0);
    for i in 1..=60 {
        eng.step(1.0 / 60.0, 1.0 + (i as f64) / 60.0);
    }
    let base = eng.frame().clone();
    assert_eq!(base.screen, Screen::CarPlay);
    assert!(base.carplay.unblur >= 0.999);
    assert!(base.carplay.w >= 0.999);

    let host_ok = DemandHostReadiness {
        host_ready: true,
        video_ipc_connected: true,
        guest_warmed_emitted: true,
    };
    let scene_ok = DemandSceneState {
        rev_hw: false,
        in_live_carplay: true,
        in_transition: false,
    };
    assert!(is_demand_carplay_eligible(host_ok, scene_ok, &base));

    assert!(!is_demand_carplay_eligible(
        DemandHostReadiness {
            host_ready: false,
            ..host_ok
        },
        scene_ok,
        &base
    ));
    assert!(!is_demand_carplay_eligible(
        host_ok,
        DemandSceneState {
            rev_hw: true,
            ..scene_ok
        },
        &base
    ));
    assert!(!is_demand_carplay_eligible(
        host_ok,
        DemandSceneState {
            in_live_carplay: false,
            ..scene_ok
        },
        &base
    ));
    assert!(!is_demand_carplay_eligible(
        DemandHostReadiness {
            video_ipc_connected: false,
            ..host_ok
        },
        scene_ok,
        &base
    ));
    assert!(!is_demand_carplay_eligible(
        DemandHostReadiness {
            guest_warmed_emitted: false,
            ..host_ok
        },
        scene_ok,
        &base
    ));
    assert!(!is_demand_carplay_eligible(
        host_ok,
        DemandSceneState {
            in_transition: true,
            ..scene_ok
        },
        &base
    ));

    for scr in [
        Screen::Home,
        Screen::Settings,
        Screen::Fm,
        Screen::Maps,
        Screen::Reverse,
    ] {
        let mut f = base.clone();
        f.screen = scr;
        assert!(
            !settled_demand_eligible(&f),
            "screen {scr:?} must not use demand CarPlay mode"
        );
    }

    for f in [
        {
            let mut x = base.clone();
            x.carplay.unblur = 0.75;
            x
        },
        {
            let mut x = base.clone();
            x.carplay.w = 0.80;
            x
        },
        {
            let mut x = base.clone();
            x.carplay.enter_from = Some(Screen::Settings);
            x
        },
        {
            let mut x = base.clone();
            x.awake = false;
            x
        },
        {
            let mut x = base.clone();
            x.wake = 0.5;
            x
        },
        {
            let mut x = base.clone();
            x.reverse.exit_phase = ReverseExitPhase::UnblurringCarPlay;
            x
        },
        {
            let mut x = base.clone();
            x.reverse.w = 0.05;
            x
        },
        {
            let mut x = base.clone();
            x.volume.phase = VolHudPhase::Shown;
            x
        },
        {
            let mut x = base.clone();
            x.volume.alpha = 0.1;
            x
        },
        {
            let mut x = base.clone();
            x.confirm.w = 0.2;
            x
        },
        {
            let mut x = base.clone();
            x.lifecycle_op_visible = LifecycleOpState::InProgress {
                op: LifecycleOpKind::RebootToStock,
                progress_pct: None,
            };
            x
        },
    ] {
        assert!(!settled_demand_eligible(&f));
    }
}

#[test]
fn wave16b_demand_flip_missed_vsync_distinguishes_vfr_idle_from_real_stalls() {
    assert!(!is_demand_flip_missed_vsync(1_300, 8_000, false, false));
    assert!(is_demand_flip_missed_vsync(1_300, 19_000, true, false));
    assert!(!is_demand_flip_missed_vsync(1_300, 9_500, true, true));
    assert!(!is_demand_flip_missed_vsync(1_500, 21_000, true, true));
    assert!(is_demand_flip_missed_vsync(18_000, 20_000, true, true));
    assert!(is_demand_flip_missed_vsync(1_400, 40_000, true, true));
}

#[test]
fn wave16b_idle_park_to_sync_exit_suppresses_stale_vsync_false_alarm_and_catches_real_stalls() {
    assert!(!classify_gles_missed_vsync(
        true,
        1_400,
        12_500,
        true,
        FlipPacing::PostIdlePark
    ));
    assert!(classify_gles_missed_vsync(
        true,
        18_500,
        12_500,
        true,
        FlipPacing::PostIdlePark
    ));
    assert!(classify_gles_missed_vsync(
        true,
        1_400,
        38_000,
        true,
        FlipPacing::PostIdlePark
    ));

    assert!(classify_gles_missed_vsync(
        true,
        1_400,
        12_500,
        true,
        FlipPacing::Sync
    ));
    assert!(!classify_gles_missed_vsync(
        true,
        1_400,
        12_500,
        false,
        FlipPacing::Sync
    ));
    assert!(!classify_gles_missed_vsync(
        false,
        25_000,
        50_000,
        true,
        FlipPacing::Sync
    ));

    let mut st = DemandFlipState::new(0.0);
    assert!(!st.on_demand_flip_completed(0.0));
    assert!(st.is_settled_rendered());
    st.mark_parked_idle();
    assert!(st.on_sync_swap_completed(0.25));
    assert!(!st.is_settled_rendered());
    assert!(
        !st.on_sync_swap_completed(0.25),
        "second sync swap must not inherit stale idle-park exemption"
    );
    assert!(!st.scrim_dirty(0.25));
    assert!(st.scrim_dirty(0.5));

    assert!(!st.on_demand_flip_completed(0.25));
    st.note_present_rx(0, 123_456);
    st.mark_parked_idle();
    st.on_video_reset();
    assert!(!st.is_settled_rendered());
    assert_eq!(st.take_present_rx_for_slot(0), None);
    assert!(
        st.on_sync_swap_completed(0.25),
        "first post-teardown sync swap after idle park must suppress stale pre-park delta"
    );
    assert!(!st.on_sync_swap_completed(0.25));

    assert!(!st.on_demand_flip_completed(0.25));
    st.mark_parked_idle();
    st.on_leave_demand_mode();
    assert!(!st.is_settled_rendered());
    assert!(st.on_sync_swap_completed(0.25));
    assert!(!st.on_sync_swap_completed(0.25));
}

#[test]
fn wave16b_wait_for_demand_events_wakes_in_sub_ms_on_pipe_activity() {
    let mut pipe_fds = [-1 as libc::c_int; 2];
    assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
    let rd = pipe_fds[0];
    let wr = pipe_fds[1];

    let writer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(12));
        let b = [1u8; 1];
        unsafe {
            let _ = libc::write(wr, b.as_ptr() as *const libc::c_void, 1);
        }
        wr
    });

    let t0 = Instant::now();
    wait_for_demand_events(&[-1, rd, -1], 250);
    let elapsed = t0.elapsed();
    let wr_back = writer.join().unwrap();
    unsafe {
        libc::close(rd);
        libc::close(wr_back);
    }
    assert!(
        elapsed < Duration::from_millis(120),
        "wait_for_demand_events must wake promptly on FD POLLIN (took {elapsed:?})"
    );
}

#[test]
fn wave19c_resolve_reverse_camera_signal_gates_lock_on_bound_dmabuf_and_preserves_fmvss_fault() {
    assert_eq!(
        resolve_reverse_camera_signal(None, 2, true, false, false),
        (false, true)
    );
    assert_eq!(
        resolve_reverse_camera_signal(Some(2), 2, true, false, false),
        (false, true)
    );
    assert_eq!(
        resolve_reverse_camera_signal(Some(2), 2, true, true, false),
        (true, false)
    );
    assert_eq!(
        resolve_reverse_camera_signal(None, 0, true, true, false),
        (true, false)
    );
    assert_eq!(
        resolve_reverse_camera_signal(Some(1), 2, true, true, true),
        (false, true)
    );
    assert_eq!(
        resolve_reverse_camera_signal(None, 1, true, true, true),
        (false, true)
    );
    assert_eq!(
        resolve_reverse_camera_signal(None, 2, false, false, false),
        (true, false)
    );
    assert_eq!(
        resolve_reverse_camera_signal(None, 0, false, false, true),
        (true, false)
    );
    assert_eq!(
        resolve_reverse_camera_signal(None, 0, false, false, false),
        (false, true)
    );
}

#[test]
fn wave19c_direct_overlay_eligibility_gates_scrim_overlays_reverse_and_host_ready() {
    let mut ef = KodoFrameState {
        screen: Screen::CarPlay,
        awake: true,
        wake: 1.0,
        carplay: greenlight_kodo::state::CarPlayFrameState {
            w: 1.0,
            unblur: 1.0,
            ..Default::default()
        },
        night_scrim_alpha: 0.0,
        ..Default::default()
    };

    let demand_ok = settled_demand_eligible(&ef);
    assert!(demand_ok);
    assert!(is_direct_overlay_carplay_eligible(demand_ok, true, &ef));
    assert!(!is_direct_overlay_carplay_eligible(demand_ok, false, &ef));
    assert!(!is_direct_overlay_carplay_eligible(false, true, &ef));

    ef.night_scrim_alpha = 0.25;
    assert!(!is_direct_overlay_carplay_eligible(demand_ok, true, &ef));

    ef.night_scrim_alpha = 0.0;
    ef.screen_curtain = 0.4;
    assert!(frame_in_transition(&ef, (0.0, 0.0, 0.0)));
    assert!(!settled_demand_eligible(&ef));
    assert!(!is_direct_overlay_carplay_eligible(
        settled_demand_eligible(&ef),
        true,
        &ef
    ));

    ef.screen_curtain = 0.0;
    ef.volume.phase = VolHudPhase::Shown;
    let demand_vol = settled_demand_eligible(&ef);
    assert!(!demand_vol);
    assert!(!is_direct_overlay_carplay_eligible(demand_vol, true, &ef));
}

#[test]
fn wave22b_prepare_cold_boot_engine_deferred_timing_and_demand_cp_gate() {
    let mut eng_empty = KodoEngine::new_live();
    assert!(prepare_cold_boot_engine(
        &mut eng_empty,
        cold_cfg(false, false, false)
    ));
    assert!(!eng_empty.is_boot_veil_active());
    assert!(eng_empty.is_cold_boot_reveal_armed());

    let mut eng = KodoEngine::new_live();
    eng.set_paired_devices(&[PairedDeviceUi::new("Alexander’s iPhone", false, true)]);
    assert!(prepare_cold_boot_engine(
        &mut eng,
        cold_cfg(false, false, false)
    ));
    assert!(eng.is_boot_veil_active());
    assert!(!eng.is_cold_boot_reveal_armed());

    eng.step(0.016, 0.016);
    assert!(!should_start_deferred_boot_subsystems_for_frame(
        eng.frame(),
        false,
        Duration::from_millis(16),
    ));
    for i in 0..16 {
        eng.step(1.0 / 60.0, 0.032 + f64::from(i) / 60.0);
    }
    assert!(should_start_deferred_boot_subsystems_for_frame(
        eng.frame(),
        false,
        Duration::from_millis(260),
    ));

    let mut eng_pw = KodoEngine::new_live();
    eng_pw.set_paired_devices(&[PairedDeviceUi::new("Alexander’s iPhone", false, true)]);
    assert!(!prepare_cold_boot_engine(
        &mut eng_pw,
        cold_cfg(false, false, true)
    ));
    assert!(!eng_pw.frame().awake);
    assert!(!eng_pw.is_boot_veil_active());
    eng_pw.handle_input(KodoInput::WakeSleep { awake: true }, 1.5);
    assert!(eng_pw.is_boot_veil_active());

    eng.handle_input(KodoInput::CarPlayConnected(true), 2.0);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 2.1);
    eng.step(0.05, 2.15);
    assert!(eng.frame().boot_veil_visible());
    assert!(!settled_demand_eligible(eng.frame()));
    for i in 0..32 {
        eng.step(1.0 / 60.0, 2.20 + f64::from(i) / 60.0);
    }
    assert!(!eng.frame().boot_veil_visible());
    assert!(settled_demand_eligible(eng.frame()));
}

#[test]
fn demand_flip_state_slot_keyed_present_rx_stays_exact_across_overwrites_and_reset() {
    let mut df = DemandFlipState::new(0.0);
    assert_eq!(df.take_present_rx_for_slot(0), None);

    // Distinct slots track their own timestamps with zero FIFO drift even if slot 1 is dropped
    // in the bounded DMABUF ring before binding.
    df.note_present_rx(1, 10_000);
    df.note_present_rx(2, 12_500);
    assert_eq!(df.take_present_rx_for_slot(2), Some(12_500));
    assert_eq!(df.take_present_rx_for_slot(2), None);

    // Reusing slot 1 later overwrites any unconsumed stale timestamp cleanly.
    df.note_present_rx(1, 24_000);
    assert_eq!(df.take_present_rx_for_slot(1), Some(24_000));
    assert_eq!(df.take_present_rx_for_slot(1), None);

    // Out-of-range slot indices fail closed with None instead of panicking.
    df.note_present_rx(99, 30_000);
    assert_eq!(df.take_present_rx_for_slot(99), None);

    df.note_present_rx(3, 30_000);
    df.note_present_rx(4, 31_000);
    df.on_video_reset();
    assert_eq!(df.take_present_rx_for_slot(3), None);
    assert_eq!(df.take_present_rx_for_slot(4), None);
}

#[test]
fn demand_flip_clear_pending_present_rx_drains_all_slot_timestamps() {
    let mut df = DemandFlipState::new(0.0);
    df.note_present_rx(0, 100_000);
    df.note_present_rx(7, 116_667);
    df.clear_pending_present_rx();
    assert_eq!(df.take_present_rx_for_slot(0), None);
    assert_eq!(df.take_present_rx_for_slot(7), None);

    df.note_present_rx(5, 500_000);
    assert_eq!(df.take_present_rx_for_slot(5), Some(500_000));
    assert_eq!(df.take_present_rx_for_slot(5), None);
}

#[test]
fn post_yield_reopen_retries_transient_errors_and_fails_loud_when_exhausted() {
    // Recovers cleanly when DRM/GLES2 succeeds after transient post-yield busy errors.
    let mut tries = 0usize;
    let recovered = reopen_with_retries(3, Duration::ZERO, || {
        tries += 1;
        if tries < 3 {
            Err(format!("busy #{tries}"))
        } else {
            Ok(42usize)
        }
    });
    assert_eq!(recovered, Ok(42));
    assert_eq!(tries, 3);

    // Exhausted retries fail loudly (`Err`) so `greenlightd` exits non-zero rather than staying
    // alive as a headless black-screen zombie with `GuestReady { caps: 0 }`.
    let mut failed_tries = 0usize;
    let fatal: Result<usize, String> = reopen_with_retries(3, Duration::ZERO, || {
        failed_tries += 1;
        Err(format!("egl error #{failed_tries}"))
    });
    assert_eq!(failed_tries, 3);
    let err = fatal.expect_err("exhausted reopen retries must return Err");
    assert!(err.contains("3 attempts"));
    assert!(err.contains("egl error #3"));
}

#[test]
fn reclaim_or_reopen_host_slot_drops_old_context_strictly_before_opening_replacement() {
    use std::cell::RefCell;
    use std::rc::Rc;

    struct TrackedHost {
        id: &'static str,
        events: Rc<RefCell<Vec<String>>>,
    }

    impl Drop for TrackedHost {
        fn drop(&mut self) {
            self.events.borrow_mut().push(format!("drop:{}", self.id));
        }
    }

    let events = Rc::new(RefCell::new(Vec::new()));
    let mut slot = Some(TrackedHost {
        id: "old",
        events: Rc::clone(&events),
    });

    // When `reclaim_master` fails, `old` MUST be dropped strictly BEFORE `open_fn` runs so the
    // old EGL/CGL `Drop` impl can never execute against the newly bound replacement context.
    let reopen_events = Rc::clone(&events);
    let in_place = reclaim_or_reopen_host_slot(
        &mut slot,
        2,
        Duration::ZERO,
        |h| {
            h.events.borrow_mut().push(format!("reclaim_fail:{}", h.id));
            false
        },
        || {
            reopen_events.borrow_mut().push("open:new".into());
            Ok(TrackedHost {
                id: "new",
                events: Rc::clone(&reopen_events),
            })
        },
    )
    .expect("reopen should succeed");

    assert!(!in_place);
    assert_eq!(slot.as_ref().map(|h| h.id), Some("new"));
    assert_eq!(
        *events.borrow(),
        vec!["reclaim_fail:old", "drop:old", "open:new"],
        "old EGL/DRM host must drop strictly BEFORE opening replacement host"
    );

    // When `reclaim_master` succeeds in place, `new` stays alive and `open_fn` is never called.
    let in_place2 = reclaim_or_reopen_host_slot(
        &mut slot,
        2,
        Duration::ZERO,
        |h| {
            h.events.borrow_mut().push(format!("reclaim_ok:{}", h.id));
            true
        },
        || panic!("open_fn must not run when reclaim succeeds in place"),
    )
    .expect("in-place reclaim should succeed");
    assert!(in_place2);
    assert_eq!(slot.as_ref().map(|h| h.id), Some("new"));
    assert_eq!(
        *events.borrow(),
        vec!["reclaim_fail:old", "drop:old", "open:new", "reclaim_ok:new"]
    );
}

#[test]
fn reconnect_dmabuf_ipc_slots_drops_old_fds_before_reconnecting_and_preserves_deferred_video() {
    use std::cell::RefCell;
    use std::rc::Rc;

    struct TrackedIpc {
        label: &'static str,
        events: Rc<RefCell<Vec<String>>>,
    }

    impl Drop for TrackedIpc {
        fn drop(&mut self) {
            self.events
                .borrow_mut()
                .push(format!("drop:{}", self.label));
        }
    }

    // 1. Post-deferred reopen: BOTH existing `video_ipc` and `camera_ipc` FDs MUST drop strictly
    //    before their replacement clients connect so `mzd-vpu` / `mzd-cam` see peer EOF and
    //    re-send `DMABUF_CMD_REGISTER`.
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut video_slot = Some(TrackedIpc {
        label: "old_video",
        events: Rc::clone(&events),
    });
    let mut camera_slot = Some(TrackedIpc {
        label: "old_camera",
        events: Rc::clone(&events),
    });
    let ev_v = Rc::clone(&events);
    let ev_c = Rc::clone(&events);
    reconnect_dmabuf_ipc_slots_after_reopen(
        &mut video_slot,
        &mut camera_slot,
        || {
            ev_v.borrow_mut().push("connect:new_video".into());
            TrackedIpc {
                label: "new_video",
                events: Rc::clone(&ev_v),
            }
        },
        || {
            ev_c.borrow_mut().push("connect:new_camera".into());
            TrackedIpc {
                label: "new_camera",
                events: Rc::clone(&ev_c),
            }
        },
    );
    assert_eq!(video_slot.as_ref().map(|v| v.label), Some("new_video"));
    assert_eq!(camera_slot.as_ref().map(|c| c.label), Some("new_camera"));
    assert_eq!(
        *events.borrow(),
        vec![
            "drop:old_video",
            "connect:new_video",
            "drop:old_camera",
            "connect:new_camera",
        ]
    );

    // 2. Pre-deferred cold-boot yield: `video_slot == None` MUST stay `None` (never prematurely
    //    connecting `video.sock`), while `camera_slot` still connects cleanly.
    let events2 = Rc::new(RefCell::new(Vec::new()));
    let mut deferred_video: Option<TrackedIpc> = None;
    let mut cold_camera: Option<TrackedIpc> = None;
    let ev_c2 = Rc::clone(&events2);
    reconnect_dmabuf_ipc_slots_after_reopen(
        &mut deferred_video,
        &mut cold_camera,
        || panic!("deferred video.sock must stay None prior to start_deferred_ipc()"),
        || {
            ev_c2.borrow_mut().push("connect:cold_camera".into());
            TrackedIpc {
                label: "cold_camera",
                events: Rc::clone(&ev_c2),
            }
        },
    );
    assert!(deferred_video.is_none());
    assert_eq!(cold_camera.as_ref().map(|c| c.label), Some("cold_camera"));
    assert_eq!(*events2.borrow(), vec!["connect:cold_camera"]);
}

#[test]
fn post_drm_reclaim_refreshes_snapshot_so_reverse_toggle_during_claim_is_never_reverted() {
    use crate::subsystems::GuestSubsystems;
    use greenlight_carplay::{ButtonRouterConfig, ContinuityCommand, ContinuityEvent, Entity};

    let make_snap = |rev: bool, max_vol: u8| -> StateSnapshot {
        StateSnapshot {
            flags: if rev { MzdFlags::REVERSE_ACTIVE } else { 0 },
            max_volume: max_vol,
            ..Default::default()
        }
    };

    // 1. Reverse engages while `claim_drm_master()` blocks: reclaim reconciles `rev=true`, then
    //    `resolve_tick_snapshot_after_reclaim` MUST return the fresh `rev=true` snapshot so the
    //    subsequent `sync_reverse_from_snapshot` does not invert Reverse or emit spurious Unborrow.
    let mut eng = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 0.1);
    subsys.on_continuity_event(
        ContinuityEvent::SessionState {
            connected: true,
            device_name: Some("Driver iPhone".into()),
            wireless: true,
            peer_ip: None,
            bt_mac: None,
            session_id: 1,
        },
        100,
        &mut eng,
        0.1,
    );
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    subsys.outbox_continuity.clear();

    let pre_reclaim = make_snap(false, 40);
    let post_reclaim = make_snap(true, 63);
    let mut state_pair = (&mut subsys, &mut eng);
    let resolved = resolve_tick_snapshot_after_reclaim(
        &mut state_pair,
        pre_reclaim,
        |(subsys, eng), _| {
            // Simulate reclaim reconciling Reverse against `post_reclaim`.
            subsys.sync_reverse_state(post_reclaim.is_reverse(), 300, eng, 0.3);
            Ok(true)
        },
        |_| post_reclaim,
    )
    .expect("reclaim should succeed");
    assert!(resolved.is_reverse());
    assert_eq!(resolved.max_volume, 63);
    assert!(eng.hw_reverse_engaged());
    assert_eq!(eng.frame().screen, Screen::Reverse);
    subsys.outbox_continuity.clear();

    // Post-reclaim tick sync using `resolved` sees no edge and keeps Reverse + CarPlay borrow.
    if resolved.is_reverse() != eng.hw_reverse_engaged() {
        subsys.sync_reverse_state(resolved.is_reverse(), 300, &mut eng, 0.3);
    }
    assert!(eng.hw_reverse_engaged());
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert!(
        !subsys
            .outbox_continuity
            .iter()
            .any(|c| matches!(c, ContinuityCommand::ChangeModes { .. })),
        "fresh post-reclaim snapshot must not emit spurious Unborrow"
    );

    // 2. Opposite edge: Reverse disengages during `claim_drm_master()` -> fresh `rev=false`
    //    snapshot prevents re-entering Reverse or emitting a duplicate CarPlay Borrow.
    let pre_rev = make_snap(true, 63);
    let post_clear = make_snap(false, 63);
    let mut state_pair = (&mut subsys, &mut eng);
    let resolved_clear = resolve_tick_snapshot_after_reclaim(
        &mut state_pair,
        pre_rev,
        |(subsys, eng), _| {
            subsys.sync_reverse_state(post_clear.is_reverse(), 600, eng, 0.6);
            Ok(true)
        },
        |_| post_clear,
    )
    .expect("reclaim clear should succeed");
    assert!(!resolved_clear.is_reverse());
    assert!(!eng.hw_reverse_engaged());
    subsys.outbox_continuity.clear();
    if resolved_clear.is_reverse() != eng.hw_reverse_engaged() {
        subsys.sync_reverse_state(resolved_clear.is_reverse(), 600, &mut eng, 0.6);
    }
    assert!(!eng.hw_reverse_engaged());
    assert!(
        !subsys.outbox_continuity.iter().any(|c| matches!(
            c,
            ContinuityCommand::ChangeModes { request }
                if request.screen.is_some_and(|s| s.entity == Entity::Accessory)
        )),
        "fresh post-reclaim clear snapshot must not spuriously re-borrow CarPlay"
    );

    // 3. Normal tick (`Ok(false)`) skips `read_fresh` and returns `initial`; `Err` propagates.
    let mut dummy = ();
    let unchanged = resolve_tick_snapshot_after_reclaim(
        &mut dummy,
        pre_reclaim,
        |_, _| Ok(false),
        |_| panic!("read_fresh must not run when reclaim did not occur"),
    )
    .expect("no-reclaim tick should succeed");
    assert_eq!(unchanged.max_volume, 40);
    assert!(!unchanged.is_reverse());

    let err = resolve_tick_snapshot_after_reclaim(
        &mut dummy,
        pre_reclaim,
        |_, _| Err("reopen failed".into()),
        |_| panic!("read_fresh must not run when reclaim returned Err"),
    )
    .expect_err("reclaim Err must propagate");
    assert_eq!(err, "reopen failed");
}

#[test]
fn gl_config_depth16_initializes_cleanly_and_falls_back_to_depth0_when_rejected() {
    use crate::kodo_host::linux_gles::{
        KODO_3D_GL_CONFIG, is_depth_fallback_display_error, open_display_with_depth_fallback_with,
    };
    use mzd_display::{DisplayError, GlConfig, GlDisplay};

    assert_eq!(
        KODO_3D_GL_CONFIG,
        GlConfig {
            depth_bits: 16,
            stencil_bits: 0,
        }
    );

    // 1. Unit contract: depth16 success -> has_depth_buffer=true; DisplayError::Gl -> depth0
    //    fallback; non-GL errors (DRM master race, IO, LibraryLoad, etc.) propagate without
    //    retrying depth0 so transient DRM contention never permanently disables 3D.
    assert!(is_depth_fallback_display_error(&DisplayError::Gl(
        "eglChooseConfig failed".into()
    )));
    assert!(!is_depth_fallback_display_error(&DisplayError::Drm(
        "drmSetMaster EACCES".into()
    )));
    assert!(!is_depth_fallback_display_error(
        &DisplayError::MasterDropped
    ));
    assert!(!is_depth_fallback_display_error(
        &DisplayError::LibraryLoad("libEGL.so.1 missing".into())
    ));
    assert!(!is_depth_fallback_display_error(&DisplayError::NoBackend(
        "no card".into()
    )));
    assert!(!is_depth_fallback_display_error(
        &DisplayError::InvalidInput("bad cfg".into())
    ));
    assert!(!is_depth_fallback_display_error(&DisplayError::Io(
        std::io::Error::from(std::io::ErrorKind::PermissionDenied)
    )));

    let mut seen = Vec::new();
    let (val, has_depth) = open_display_with_depth_fallback_with(
        |cfg| -> Result<u8, DisplayError> {
            seen.push(cfg);
            Ok(16)
        },
        is_depth_fallback_display_error,
    )
    .expect("depth16 path succeeds");
    assert_eq!(val, 16);
    assert!(has_depth);
    assert_eq!(seen, vec![KODO_3D_GL_CONFIG]);

    let mut seen_fb = Vec::new();
    let (val_fb, has_depth_fb) = open_display_with_depth_fallback_with(
        |cfg| -> Result<u8, DisplayError> {
            seen_fb.push(cfg);
            if cfg.depth_bits > 0 {
                Err(DisplayError::Gl("no depth16 config".into()))
            } else {
                Ok(0)
            }
        },
        is_depth_fallback_display_error,
    )
    .expect("DisplayError::Gl triggers depth0 fallback");
    assert_eq!(val_fb, 0);
    assert!(!has_depth_fb);
    assert_eq!(
        seen_fb,
        vec![
            GlConfig {
                depth_bits: 16,
                stencil_bits: 0,
            },
            GlConfig {
                depth_bits: 0,
                stencil_bits: 0,
            },
        ]
    );

    // Non-GL error (e.g., transient DRM master release race) MUST NOT retry depth=0!
    let mut seen_drm = Vec::new();
    let drm_err = open_display_with_depth_fallback_with(
        |cfg| -> Result<u8, DisplayError> {
            seen_drm.push(cfg);
            if cfg.depth_bits > 0 {
                Err(DisplayError::Drm("drmSetMaster EBUSY".into()))
            } else {
                Ok(0)
            }
        },
        is_depth_fallback_display_error,
    )
    .expect_err("non-GL DisplayError::Drm must propagate without depth0 downgrade");
    assert_eq!(seen_drm, vec![KODO_3D_GL_CONFIG]);
    assert!(drm_err.contains("depth16 open failed") && !drm_err.contains("depth0 fallback"));

    let err = open_display_with_depth_fallback_with(
        |_| -> Result<(), DisplayError> { Err(DisplayError::Gl("egl broken".into())) },
        is_depth_fallback_display_error,
    )
    .expect_err("double GL failure must propagate");
    assert!(err.contains("depth16 open failed") && err.contains("depth0 fallback failed"));

    // 2. Real platform GL/GLES2 surface verification: GlDisplay::open_sim_shm with depth_bits=16
    //    (CGL on macOS, Mesa GLES2 surfaceless EGL on Linux when libEGL is installed).
    let dir = std::env::temp_dir().join(format!("greenlight-depth16-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let shm_path = dir.join("display.shm");
    let _shm_host = mzd_protocol::DisplayShmHost::create(&shm_path)
        .expect("DisplayShmHost::create must succeed");
    match GlDisplay::open_sim_shm(&shm_path, KODO_3D_GL_CONFIG) {
        Ok(mut display) => {
            assert_eq!((display.width(), display.height()), (800, 480));
            display
                .swap_buffers()
                .expect("depth_bits=16 surface swap_buffers must succeed");
            drop(display);
        }
        #[cfg(target_os = "linux")]
        Err(DisplayError::LibraryLoad(msg))
            if std::env::var("MZD_REQUIRE_REAL_3PROC_TEST").ok().as_deref() != Some("1") =>
        {
            // Minimal Linux cross-build containers and CI unit steps before libegl1 install
            // lack libEGL.so.1; verify fail-closed LibraryLoad cleanly rather than panicking.
            assert!(!msg.is_empty());
        }
        Err(err) => panic!("GlDisplay::open_sim_shm(depth_bits=16) must initialize cleanly: {err}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn test_cprxd_hello() -> greenlight_carplay::ContinuityEvent {
    greenlight_carplay::ContinuityEvent::Hello {
        rx_version: "cprxd-0.4.9".into(),
        capabilities: vec!["modes".into(), "pairing_control".into()],
    }
}

fn test_cprxd_session(
    connected: bool,
    name: Option<&str>,
    mac: Option<&str>,
    session_id: u64,
) -> greenlight_carplay::ContinuityEvent {
    greenlight_carplay::ContinuityEvent::SessionState {
        connected,
        device_name: name.map(str::to_string),
        wireless: connected || mac.is_some(),
        peer_ip: None,
        bt_mac: mac.map(str::to_string),
        session_id,
    }
}

#[test]
fn cprxd_crash_trailing_session_state_and_eof_same_tick_resets_epoch_for_respawn() {
    use super::make_clock;
    use crate::subsystems::GuestSubsystems;
    use crate::subsystems::unix_ipc::{ContinuityIpcBridge, ContinuityPollResult};
    use greenlight_carplay::{ButtonRouterConfig, ContinuityEnvelope, ContinuityUnixConn};
    use std::os::unix::net::UnixListener;

    struct CleanupDir(PathBuf);
    impl Drop for CleanupDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        % 1_000_000_000;
    let dir = PathBuf::from(format!("/tmp/gl-cp-rs-{}-{ns}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let _cleanup = CleanupDir(dir.clone());
    let sock_path = dir.join("ctl.sock");

    let mut engine = KodoEngine::new_live();
    let mut subsys = GuestSubsystems::new(ButtonRouterConfig::default(), None);
    let mut batch = Vec::new();
    let t0 = Instant::now();

    // 1. cprxd #1 connects and establishes session_id=1.
    let listener1 = UnixListener::bind(&sock_path).unwrap();
    let mut bridge = ContinuityIpcBridge::connect_at(&sock_path);
    assert!(bridge.is_connected());
    subsys.on_continuity_connected(0, &mut engine, 0.0);
    let (stream1, _) = listener1.accept().unwrap();
    let mut srv1 = ContinuityUnixConn::new(stream1);
    srv1.send(&ContinuityEnvelope::event(100, test_cprxd_hello()))
        .unwrap();
    srv1.send(&ContinuityEnvelope::event(
        110,
        test_cprxd_session(true, Some("Phone A"), Some("AA:BB:CC:DD:EE:01"), 1),
    ))
    .unwrap();

    let poll1 = bridge.poll_events(&mut batch, 32);
    assert!(!poll1.unix_disconnected);
    apply_continuity_poll_batch(
        poll1,
        &mut batch,
        make_clock(t0, 1_000, 1.0),
        &mut subsys,
        &mut engine,
        |_| panic!("must not teardown video while connected"),
    );
    assert_eq!(subsys.active_session_id(), Some(1));
    assert_eq!(subsys.latest_seen_session_id(), Some(1));

    // 2. cprxd #1 emits final SessionState(false, 1) and immediately closes control.sock in the
    //    same 60 Hz tick -> `poll_events` returns BOTH the trailing event AND `unix_disconnected`.
    //    `apply_continuity_poll_batch` MUST drain `batch` before `on_continuity_disconnected`.
    srv1.send(&ContinuityEnvelope::event(
        200,
        test_cprxd_session(false, Some("Phone A"), Some("AA:BB:CC:DD:EE:01"), 1),
    ))
    .unwrap();
    drop(srv1);
    drop(listener1);
    let _ = std::fs::remove_file(&sock_path);

    let poll2 = bridge.poll_events(&mut batch, 32);
    assert!(poll2.unix_disconnected);
    assert_eq!(batch.len(), 1);
    let mut video_torn_down = false;
    apply_continuity_poll_batch(
        poll2,
        &mut batch,
        make_clock(t0, 2_000, 2.0),
        &mut subsys,
        &mut engine,
        |_| video_torn_down = true,
    );
    assert!(video_torn_down);
    assert!(!subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), None);
    assert_eq!(subsys.latest_seen_session_id(), None);
    assert_eq!(subsys.tearing_down_session_id(), None);

    // 3. Respawned cprxd #2 restarts its counter at 1 -> connects cleanly without stale drops.
    let listener2 = UnixListener::bind(&sock_path).unwrap();
    assert!(bridge.try_connect());
    let (stream2, _) = listener2.accept().unwrap();
    let mut srv2 = ContinuityUnixConn::new(stream2);
    srv2.send(&ContinuityEnvelope::event(300, test_cprxd_hello()))
        .unwrap();
    srv2.send(&ContinuityEnvelope::event(
        305,
        test_cprxd_session(false, None, None, 0),
    ))
    .unwrap();
    srv2.send(&ContinuityEnvelope::event(
        310,
        test_cprxd_session(true, Some("Phone A"), Some("AA:BB:CC:DD:EE:01"), 1),
    ))
    .unwrap();

    let mut poll3 = bridge.poll_events(&mut batch, 32);
    poll3.connected = true;
    apply_continuity_poll_batch(
        poll3,
        &mut batch,
        make_clock(t0, 3_000, 3.0),
        &mut subsys,
        &mut engine,
        |_| panic!("must not teardown video on healthy reconnect"),
    );
    assert!(subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), Some(1));
    assert_eq!(subsys.latest_seen_session_id(), Some(1));

    // 4. Crash right after SessionState(true, 2) + EOF in same poll batch: disconnect still runs
    //    LAST so neither live session state nor `latest_seen=2` survives into respawn #3.
    srv2.send(&ContinuityEnvelope::event(
        400,
        test_cprxd_session(true, Some("Phone B"), Some("AA:BB:CC:DD:EE:02"), 2),
    ))
    .unwrap();
    drop(srv2);
    drop(listener2);

    let poll4 = bridge.poll_events(&mut batch, 32);
    assert!(poll4.unix_disconnected);
    assert_eq!(batch.len(), 1);
    let mut video_torn_down_2 = false;
    apply_continuity_poll_batch(
        poll4,
        &mut batch,
        make_clock(t0, 4_000, 4.0),
        &mut subsys,
        &mut engine,
        |_| video_torn_down_2 = true,
    );
    assert!(video_torn_down_2);
    assert!(!subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), None);
    assert_eq!(subsys.latest_seen_session_id(), None);

    batch.push(test_cprxd_hello());
    batch.push(test_cprxd_session(
        true,
        Some("Phone B"),
        Some("AA:BB:CC:DD:EE:02"),
        1,
    ));
    apply_continuity_poll_batch(
        ContinuityPollResult {
            connected: true,
            unix_disconnected: false,
        },
        &mut batch,
        make_clock(t0, 5_000, 5.0),
        &mut subsys,
        &mut engine,
        |_| panic!("must not teardown video on respawn #3"),
    );
    assert!(subsys.modes.carplay_connected());
    assert_eq!(subsys.active_session_id(), Some(1));
    assert_eq!(subsys.latest_seen_session_id(), Some(1));
}
