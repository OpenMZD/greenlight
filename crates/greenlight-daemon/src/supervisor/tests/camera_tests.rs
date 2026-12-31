// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit tests for `supervisor::camera` (`CameraControls`), display/log labels, MT-safe interlocks,
//! ACK commit/rollback, 5 s timeout expiry, HAL disconnect reset, and `KodoAction::SetCameraMode`.

use crate::supervisor::camera::{
    CameraControls, CameraSelectGate, CameraUiContext, active_camera_mode_display_label,
    camera_capture_is_interlaced, capture_mode_log_label,
};
use greenlight_kodo::state::{
    CAT_DISPLAY, CameraModeUi, HardKey, KodoAction, KodoEngine, KodoInput, Screen, SettingKind,
    SettingRowId,
};
use mzd_display::DisplayBackendKind;
use mzd_protocol::{
    AckStatus, CameraMode, CameraModeAccess, CameraModeStatus, HalAck, HalCommand, MzdFlags,
    StateSnapshot, VehicleGear,
};
use std::time::{Duration, Instant};

fn status(
    boot: CameraMode,
    actual: Option<CameraMode>,
    next: CameraMode,
    access: CameraModeAccess,
) -> CameraModeStatus {
    CameraModeStatus {
        boot,
        actual,
        next,
        access,
    }
}

fn parked_snap(gear: VehicleGear) -> StateSnapshot {
    StateSnapshot {
        flags: MzdFlags::ACC_ON | MzdFlags::HAL_READY,
        speed_kph_x10: 0,
        gear: gear as u8,
        ..StateSnapshot::default()
    }
}

fn awake_parked_engine(gear: VehicleGear) -> KodoEngine {
    let mut eng = KodoEngine::new_live();
    eng.step(0.5, 0.5);
    eng.handle_input(
        KodoInput::VehicleMotionUpdated {
            speed_kph_x10: 0,
            gear,
            parking_brake: true,
        },
        0.6,
    );
    eng
}

fn camera_mode_row_idx(eng: &KodoEngine) -> Option<usize> {
    eng.find_setting_row(SettingRowId::CameraMode)
        .and_then(|row| match row.kind {
            SettingKind::Cycle { idx, .. } => Some(idx),
            _ => None,
        })
}

fn drm_ui() -> CameraUiContext<&'static str> {
    CameraUiContext {
        backend: Some(DisplayBackendKind::DrmKms),
        display_mode_log: "800x480@60Hz",
    }
}

#[test]
fn camera_mode_display_and_capture_log_labels_cover_fallback_sim_and_modes() {
    let fallback = status(
        CameraMode::Progressive,
        Some(CameraMode::Standard),
        CameraMode::Progressive,
        CameraModeAccess::Persistent,
    );
    assert_eq!(
        active_camera_mode_display_label(Some(DisplayBackendKind::DrmKms), fallback),
        "Standard 30i (Fallback)"
    );
    assert_eq!(
        capture_mode_log_label(Some(DisplayBackendKind::DrmKms), Some(fallback)),
        "weave_30i_fallback"
    );

    // SimShm always reports Simulated / sim regardless of reported capture mode.
    assert_eq!(
        active_camera_mode_display_label(Some(DisplayBackendKind::SimShm), fallback),
        "Simulated"
    );
    assert_eq!(
        capture_mode_log_label(Some(DisplayBackendKind::SimShm), Some(fallback)),
        "sim"
    );

    let prog = status(
        CameraMode::Progressive,
        Some(CameraMode::Progressive),
        CameraMode::Progressive,
        CameraModeAccess::Persistent,
    );
    assert_eq!(
        active_camera_mode_display_label(Some(DisplayBackendKind::DrmKms), prog),
        "Progressive 60p"
    );
    assert_eq!(
        capture_mode_log_label(Some(DisplayBackendKind::DrmKms), Some(prog)),
        "vdic_60p"
    );

    let std_mode = status(
        CameraMode::Standard,
        Some(CameraMode::Standard),
        CameraMode::Standard,
        CameraModeAccess::Persistent,
    );
    assert_eq!(
        active_camera_mode_display_label(Some(DisplayBackendKind::DrmKms), std_mode),
        "Standard 30i"
    );
    assert_eq!(
        capture_mode_log_label(Some(DisplayBackendKind::DrmKms), Some(std_mode)),
        "weave_30i"
    );

    let unknown = status(
        CameraMode::Standard,
        None,
        CameraMode::Standard,
        CameraModeAccess::Volatile,
    );
    assert_eq!(
        active_camera_mode_display_label(Some(DisplayBackendKind::DrmKms), unknown),
        "Unknown"
    );
    assert_eq!(
        capture_mode_log_label(Some(DisplayBackendKind::DrmKms), Some(unknown)),
        "unknown"
    );
    assert_eq!(
        capture_mode_log_label(Some(DisplayBackendKind::DrmKms), None),
        "unknown"
    );

    // GLES2 60p deinterlacer fails closed to passthrough unless Standard 30i is active or booted
    // (passthrough on vdic_60p, boot=Progressive/Auto before actual, HAL disconnect None, & SimShm).
    let prog_pending = status(
        CameraMode::Progressive,
        None,
        CameraMode::Progressive,
        CameraModeAccess::Persistent,
    );
    let auto_pending = status(
        CameraMode::Auto,
        None,
        CameraMode::Auto,
        CameraModeAccess::Persistent,
    );
    assert!(camera_capture_is_interlaced(
        Some(DisplayBackendKind::DrmKms),
        Some(std_mode),
    ));
    assert!(camera_capture_is_interlaced(
        Some(DisplayBackendKind::DrmKms),
        Some(fallback),
    ));
    assert!(camera_capture_is_interlaced(
        Some(DisplayBackendKind::DrmKms),
        Some(unknown),
    ));
    assert!(!camera_capture_is_interlaced(
        Some(DisplayBackendKind::DrmKms),
        Some(prog_pending),
    ));
    assert!(!camera_capture_is_interlaced(
        Some(DisplayBackendKind::DrmKms),
        Some(auto_pending),
    ));
    assert!(!camera_capture_is_interlaced(
        Some(DisplayBackendKind::DrmKms),
        None,
    ));
    assert!(!camera_capture_is_interlaced(
        Some(DisplayBackendKind::DrmKms),
        Some(prog),
    ));
    assert!(!camera_capture_is_interlaced(
        Some(DisplayBackendKind::SimShm),
        Some(std_mode),
    ));
    assert!(!camera_capture_is_interlaced(
        Some(DisplayBackendKind::SimShm),
        None,
    ));
}

#[test]
fn select_camera_mode_enforces_interlocks_mt_gears_and_single_in_flight_guard() {
    let t0 = Instant::now();
    let mut ctrl = CameraControls::default();
    let mut eng = awake_parked_engine(VehicleGear::Park);
    let initial = status(
        CameraMode::Standard,
        Some(CameraMode::Standard),
        CameraMode::Standard,
        CameraModeAccess::Persistent,
    );
    assert!(ctrl.observe(initial, true, drm_ui(), &mut eng));

    // Reject in Reverse, moving, Drive, Live-USB, and non-Persistent access.
    let mut rev_snap = parked_snap(VehicleGear::Park);
    rev_snap.flags |= MzdFlags::REVERSE_ACTIVE;
    let mut moving_snap = parked_snap(VehicleGear::Neutral);
    moving_snap.speed_kph_x10 = 35;
    let drive_snap = parked_snap(VehicleGear::Drive);
    let mut live_snap = parked_snap(VehicleGear::Park);
    live_snap.flags |= MzdFlags::LIVE_USB;

    for (label, snap) in [
        ("reverse", rev_snap),
        ("moving", moving_snap),
        ("drive", drive_snap),
        ("live_usb", live_snap),
    ] {
        let mut sent = false;
        ctrl.select(
            CameraMode::Progressive,
            CameraSelectGate {
                camera_ready: true,
                backend: Some(DisplayBackendKind::DrmKms),
                snap,
            },
            &mut eng,
            t0,
            |_| {
                sent = true;
                Some(1)
            },
        );
        assert!(!sent, "{label} must be rejected before sending HAL cmd");
        assert!(!ctrl.has_pending());
        assert_eq!(
            eng.frame().status_notice.as_str(),
            "Camera mode unavailable"
        );
    }

    // Non-Persistent access (Volatile / Override) must be rejected.
    for access in [CameraModeAccess::Volatile, CameraModeAccess::Override] {
        let mut ro_ctrl = CameraControls::default();
        let ro_st = status(
            CameraMode::Standard,
            Some(CameraMode::Standard),
            CameraMode::Standard,
            access,
        );
        assert!(ro_ctrl.observe(ro_st, true, drm_ui(), &mut eng));
        let mut sent = false;
        ro_ctrl.select(
            CameraMode::Progressive,
            CameraSelectGate {
                camera_ready: true,
                backend: Some(DisplayBackendKind::DrmKms),
                snap: parked_snap(VehicleGear::Park),
            },
            &mut eng,
            t0,
            |_| {
                sent = true;
                Some(2)
            },
        );
        assert!(!sent, "access {access:?} must be rejected");
    }

    // Restore Persistent status and verify Park + MT Neutral/Unknown are all accepted!
    let _ = ctrl.observe(initial, true, drm_ui(), &mut eng);
    for gear in [
        VehicleGear::Park,
        VehicleGear::Neutral,
        VehicleGear::Unknown,
    ] {
        let mut eng_mt = awake_parked_engine(gear);
        let mut mt_ctrl = CameraControls::default();
        assert!(mt_ctrl.observe(initial, true, drm_ui(), &mut eng_mt));
        let mut sent_cmd = None;
        mt_ctrl.select(
            CameraMode::Progressive,
            CameraSelectGate {
                camera_ready: true,
                backend: Some(DisplayBackendKind::DrmKms),
                snap: parked_snap(gear),
            },
            &mut eng_mt,
            t0,
            |cmd| {
                sent_cmd = Some(cmd);
                Some(42)
            },
        );
        assert_eq!(
            sent_cmd,
            Some(HalCommand::SetCameraMode {
                mode: CameraMode::Progressive
            }),
            "stationary gear {gear:?} must be accepted"
        );
        assert!(mt_ctrl.has_pending());

        // Second request while first is in-flight is blocked cleanly without sending a duplicate.
        let mut dup_sent = false;
        mt_ctrl.select(
            CameraMode::Auto,
            CameraSelectGate {
                camera_ready: true,
                backend: Some(DisplayBackendKind::DrmKms),
                snap: parked_snap(gear),
            },
            &mut eng_mt,
            t0 + Duration::from_millis(50),
            |_| {
                dup_sent = true;
                Some(43)
            },
        );
        assert!(!dup_sent, "in-flight guard must block concurrent selection");
        assert_eq!(eng_mt.frame().status_notice.as_str(), "Saving camera mode");
    }
}

#[test]
fn camera_mode_ack_commits_rolls_back_and_preserves_subsequent_event_logging() {
    let t0 = Instant::now();
    let mut ctrl = CameraControls::default();
    let mut eng = awake_parked_engine(VehicleGear::Park);
    let initial = status(
        CameraMode::Standard,
        Some(CameraMode::Standard),
        CameraMode::Standard,
        CameraModeAccess::Persistent,
    );
    assert!(ctrl.observe(initial, true, drm_ui(), &mut eng));

    // 1. NACK rolls back UI selection and surfaces failure notice.
    ctrl.select(
        CameraMode::Progressive,
        CameraSelectGate {
            camera_ready: true,
            backend: Some(DisplayBackendKind::DrmKms),
            snap: parked_snap(VehicleGear::Park),
        },
        &mut eng,
        t0,
        |_| Some(10),
    );
    ctrl.handle_ack(
        10,
        &HalAck {
            status: AckStatus::BlockedByInterlock,
            detail: "moving".into(),
            persisted: false,
        },
        drm_ui(),
        &mut eng,
    );
    assert!(!ctrl.has_pending());
    assert_eq!(ctrl.status().unwrap().next, CameraMode::Standard);
    assert_eq!(
        camera_mode_row_idx(&eng),
        Some(CameraModeUi::index(CameraMode::Standard))
    );
    assert_eq!(eng.frame().status_notice.as_str(), "Camera mode not saved");

    // 2. Unpersisted Ok ACK (persisted = false) ALSO rolls back safely.
    ctrl.select(
        CameraMode::Auto,
        CameraSelectGate {
            camera_ready: true,
            backend: Some(DisplayBackendKind::DrmKms),
            snap: parked_snap(VehicleGear::Park),
        },
        &mut eng,
        t0,
        |_| Some(11),
    );
    ctrl.handle_ack(
        11,
        &HalAck {
            status: AckStatus::Ok,
            detail: "queued".into(),
            persisted: false,
        },
        drm_ui(),
        &mut eng,
    );
    assert!(!ctrl.has_pending());
    assert_eq!(ctrl.status().unwrap().next, CameraMode::Standard);
    assert_eq!(eng.frame().status_notice.as_str(), "Camera mode not saved");

    // 3. Persisted Ok ACK commits status.next, updates UI, AND subsequent EvtCameraMode still logs!
    ctrl.select(
        CameraMode::Progressive,
        CameraSelectGate {
            camera_ready: true,
            backend: Some(DisplayBackendKind::DrmKms),
            snap: parked_snap(VehicleGear::Park),
        },
        &mut eng,
        t0,
        |_| Some(12),
    );
    ctrl.handle_ack(
        12,
        &HalAck {
            status: AckStatus::Ok,
            detail: "saved".into(),
            persisted: true,
        },
        drm_ui(),
        &mut eng,
    );
    assert!(!ctrl.has_pending());
    assert_eq!(ctrl.status().unwrap().next, CameraMode::Progressive);
    assert_eq!(
        camera_mode_row_idx(&eng),
        Some(CameraModeUi::index(CameraMode::Progressive))
    );
    assert_eq!(
        eng.frame().status_notice.as_str(),
        "Camera mode saved for next boot"
    );

    let committed_ev = status(
        CameraMode::Standard,
        Some(CameraMode::Standard),
        CameraMode::Progressive,
        CameraModeAccess::Persistent,
    );
    assert!(
        ctrl.observe(committed_ev, true, drm_ui(), &mut eng),
        "subsequent HalEvent::CameraMode after persisted ACK must still log cleanly"
    );
    // Duplicate identical event is deduplicated.
    assert!(!ctrl.observe(committed_ev, true, drm_ui(), &mut eng));
}

#[test]
fn expire_camera_request_rolls_back_at_5s_and_reset_clears_on_hal_disconnect() {
    let t0 = Instant::now();
    let mut ctrl = CameraControls::default();
    let mut eng = awake_parked_engine(VehicleGear::Park);
    let initial = status(
        CameraMode::Standard,
        Some(CameraMode::Standard),
        CameraMode::Standard,
        CameraModeAccess::Persistent,
    );
    assert!(ctrl.observe(initial, true, drm_ui(), &mut eng));

    ctrl.select(
        CameraMode::Auto,
        CameraSelectGate {
            camera_ready: true,
            backend: Some(DisplayBackendKind::DrmKms),
            snap: parked_snap(VehicleGear::Park),
        },
        &mut eng,
        t0,
        |_| Some(55),
    );
    assert!(ctrl.has_pending());

    // Just before 5 s: request stays pending.
    ctrl.expire_pending(
        t0 + Duration::from_millis(4_999),
        Some(DisplayBackendKind::DrmKms),
        &mut eng,
    );
    assert!(ctrl.has_pending());

    // At 5 s: rolls back cleanly and displays unconfirmed notice.
    ctrl.expire_pending(
        t0 + Duration::from_secs(5),
        Some(DisplayBackendKind::DrmKms),
        &mut eng,
    );
    assert!(!ctrl.has_pending());
    assert_eq!(
        camera_mode_row_idx(&eng),
        Some(CameraModeUi::index(CameraMode::Standard))
    );
    assert_eq!(
        eng.frame().status_notice.as_str(),
        "Camera mode unconfirmed"
    );

    // HAL disconnect while an in-flight request exists clears status, UI rows, and warns user.
    ctrl.select(
        CameraMode::Progressive,
        CameraSelectGate {
            camera_ready: true,
            backend: Some(DisplayBackendKind::DrmKms),
            snap: parked_snap(VehicleGear::Park),
        },
        &mut eng,
        t0 + Duration::from_secs(6),
        |_| Some(56),
    );
    assert!(ctrl.has_pending());
    ctrl.reset(&mut eng);
    assert!(!ctrl.has_pending());
    assert!(ctrl.status().is_none());
    assert!(eng.find_setting_row(SettingRowId::CameraMode).is_none());
    assert!(eng.find_setting_row(SettingRowId::CameraActive).is_none());
    assert_eq!(
        eng.frame().status_notice.as_str(),
        "Camera mode unconfirmed"
    );
}

#[test]
fn cycling_display_camera_mode_row_emits_kodo_action_in_park_and_mt_neutral() {
    for gear in [VehicleGear::Park, VehicleGear::Neutral] {
        let mut eng = awake_parked_engine(gear);
        eng.set_camera_mode(Some(CameraModeUi {
            current: "Standard 30i",
            next: Some(CameraMode::Standard),
        }));
        eng.handle_input(KodoInput::GoScreen(Screen::Settings), 1.0);
        // Move category rail to Display (CAT_DISPLAY = 1).
        eng.handle_input(KodoInput::CommanderRotate(CAT_DISPLAY as i8), 1.05);
        eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.10); // Rail -> Pane

        let row_pos = eng.settings_cats()[CAT_DISPLAY]
            .rows
            .iter()
            .position(|r| r.id == SettingRowId::CameraMode)
            .expect("CameraMode row present in Display");
        eng.handle_input(KodoInput::CommanderRotate(row_pos as i8), 1.15);
        let _ = eng.drain_actions().count();

        // Push enters Adjust mode on the Cycle row; rotating by +1 cycles Standard -> next mode.
        eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.20);
        eng.handle_input(KodoInput::CommanderRotate(1), 1.25);
        let actions: Vec<_> = eng.drain_actions().collect();
        assert_eq!(
            actions,
            vec![KodoAction::SetCameraMode(CameraModeUi::MODES[1])],
            "cycling CameraMode row in {gear:?} must emit KodoAction::SetCameraMode"
        );
    }
}
