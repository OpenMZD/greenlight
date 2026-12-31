use super::*;

#[test]
fn issue_29_reboot_and_clear_pairings_confirm_default_to_cancel_for_safety() {
    let mut eng = wake_engine();
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), 2.0);
    // Navigate to System category (CAT_SYSTEM = 3)
    for _ in 0..3 {
        eng.handle_input(KodoInput::CommanderRotate(1), 2.05);
    }
    assert_eq!(eng.frame().set_cat_idx, CAT_SYSTEM);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 2.10); // Rail -> Pane (row 0 = Wi-Fi & Updates)

    // Scroll to bottom row (row 4 = "Boot Options…" in installed mode -> hands off directly to `mzd-boot`).
    eng.handle_input(
        KodoInput::CommanderRotate(SYSTEM_ROW_BOOT_OPTIONS as i8),
        2.12,
    );
    assert_eq!(eng.frame().set_row_idx, SYSTEM_ROW_BOOT_OPTIONS);
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 2.15);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RequestEnterBootMenu]
    );

    // In Live-USB Try mode, bottom row ("Return to Mazda Connect") opens ConfirmKind::RebootToStock defaulting to Cancel!
    eng.set_live_usb_try(true);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 2.20); // open confirm

    assert_eq!(eng.frame().confirm.active, Some(ConfirmKind::RebootToStock));
    assert!(
        !eng.frame().confirm.focus_right,
        "Return to Mazda Connect MUST default focus to Cancel!"
    );

    // Immediate Push cancels safely (zero reboot emitted!)
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 2.25);
    assert!(eng.frame().confirm.active.is_none());
    assert!(eng.drain_actions().next().is_none());

    // Re-open, rotate Right to "Restart", push -> emits RequestRebootToStock!
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 2.30);
    eng.handle_input(KodoInput::CommanderRotate(1), 2.35);
    assert!(eng.frame().confirm.focus_right);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 2.40);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::RequestRebootToStock)
    );

    // Wave 14 Item #12: Clear Pairings lives at the bottom of `Phones` (`CAT_CARPLAY`)!
    // Default focus Cancel, drag from Cancel -> Clear All is blocked, and clean touch tap on
    // right-column row 1 (`Clear All`, y=279) confirms ClearPairings!
    eng.handle_input(KodoInput::KeyPress(HardKey::Left), 2.42); // System -> Phones directly from Pane
    assert_eq!(eng.frame().set_cat_idx, CAT_CARPLAY);
    assert_eq!(eng.frame().set_zone, SettingsZone::Pane);
    let last_phones_idx = eng.settings_cats()[CAT_CARPLAY].rows.len() - 1;
    eng.handle_input(KodoInput::CommanderRotate(last_phones_idx as i8), 2.45);
    assert_eq!(eng.frame().set_row_idx, last_phones_idx);
    assert_eq!(
        eng.settings_cats()[CAT_CARPLAY].rows[last_phones_idx].id,
        SettingRowId::CarPlayClearPairings
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 2.50);
    assert_eq!(eng.frame().confirm.active, Some(ConfirmKind::ClearPairings));
    assert!(
        !eng.frame().confirm.focus_right,
        "Clear Pairings MUST default focus to Cancel!"
    );
    // P2-2 same-row drag-across guard: dragging Cancel (y=201) -> Clear All (y=279) MUST NOT fire!
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 580.0,
            y: crate::layout::confirm_action_y(2, 0),
        },
        2.52,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 580.0,
            y: crate::layout::confirm_action_y(2, 1),
        },
        2.54,
    );
    assert_eq!(eng.frame().confirm.active, Some(ConfirmKind::ClearPairings));
    assert!(eng.drain_actions().next().is_none());

    // Clean touch tap on Clear All row (x=580, y=279) confirms ClearPairings!
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 580.0,
            y: crate::layout::confirm_action_y(2, 1),
        },
        2.55,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 580.0,
            y: crate::layout::confirm_action_y(2, 1),
        },
        2.60,
    );
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::RequestClearPairings)
    );
}

#[test]
fn issue_55_first_boot_usb_notice_storage_and_optional_sd_maps() {
    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 40, 1.0 / 60.0, 0.0);

    // 1. Zero-SD Direct-IBC first boot with installer USB still plugged in:
    //    sticky notice visible, Storage == "Internal · Persistent", optional SD absent,
    //    and passive USB Key auto-popup MUST be suppressed while first-boot notice is active!
    let boot1 = SystemLifecycleUiState {
        storage_mode: StorageMode::InternalPersistent,
        sd_card_present: false,
        direct_ibc_installed: true,
        live_usb_try: false,
        first_boot_usb_notice: true,
        usb_key: Some(VerifiedUsbKeyUi::new(UsbKeyKind::Reinstall, "v2.0", true)),
        op_state: LifecycleOpState::Idle,
        safety: VehicleInterlockState {
            parked: true,
            speed_kph_x10: 0,
            block: None,
        },
    };
    eng.handle_input(KodoInput::SystemLifecycleUpdated(boot1), t);
    assert!(eng.frame().confirm.first_boot_notice_visible);
    assert!(!eng.frame().lifecycle.sd_card_present);
    assert!(
        eng.frame().confirm.active.is_none(),
        "UsbKeyPrompt MUST stay silent during Boot #1 first-boot notice"
    );
    assert_eq!(
        eng.find_setting_row(SettingRowId::SystemStorage)
            .map(|r| match r.kind {
                SettingKind::Info { val } => val,
                _ => panic!("Storage row must be Info"),
            }),
        Some(RowText::from_dynamic("Internal · Persistent"))
    );

    // 2. Notice hides cleanly while Volume, Confirm, CarPlay, or Reverse is active
    eng.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 25,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        t + 0.02,
    );
    t = step_frames(&mut eng, 6, 1.0 / 60.0, t + 0.02);
    assert!(eng.frame().volume.alpha >= 0.05);
    assert!(!eng.frame().confirm.first_boot_notice_visible);
    t = step_frames(&mut eng, 160, 1.0 / 60.0, t);
    assert!(eng.frame().volume.alpha < 0.05);
    assert!(eng.frame().confirm.first_boot_notice_visible);

    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    assert!(!eng.frame().confirm.first_boot_notice_visible);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.02);
    assert!(eng.frame().confirm.first_boot_notice_visible);

    // 3. USB unplug clears notice at 0 ms; optional SD hot-plug flips storage + sd_card_present live
    let unplugged_with_sd = SystemLifecycleUiState {
        storage_mode: StorageMode::SdCardGlData,
        sd_card_present: true,
        first_boot_usb_notice: false,
        usb_key: None,
        ..boot1
    };
    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(unplugged_with_sd),
        t + 0.04,
    );
    assert!(!eng.frame().confirm.first_boot_notice_visible);
    assert!(eng.frame().lifecycle.sd_card_present);
    assert_eq!(
        eng.find_setting_row(SettingRowId::SystemStorage)
            .map(|r| match r.kind {
                SettingKind::Info { val } => val,
                _ => panic!("Storage row must be Info"),
            }),
        Some(RowText::from_dynamic("SD Card · GL_DATA"))
    );

    // 4. Explicit dismissal clears sticky flag and emits DismissFirstBootNotice
    eng.handle_input(KodoInput::SystemLifecycleUpdated(boot1), t + 0.06);
    assert!(eng.frame().confirm.first_boot_notice_visible);
    let _ = eng.drain_actions().count();
    eng.dismiss_first_boot_notice();
    assert!(!eng.frame().confirm.first_boot_notice_visible);
    let actions: Vec<KodoAction> = eng.drain_actions().collect();
    assert!(actions.contains(&KodoAction::DismissFirstBootNotice));
}

fn assert_system_row_interlock_badges(
    eng: &mut KodoEngine,
    direct_update: SystemLifecycleUiState,
    t: f64,
) {
    // 3. Moving vehicle guard: rows stay visible with "Park Required" and show 3.0 s bottom notice.
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t + 0.05);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        t + 0.06,
    );
    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState {
            safety: VehicleInterlockState {
                parked: false,
                speed_kph_x10: 420,
                ..VehicleInterlockState::default()
            },
            ..direct_update
        }),
        t + 0.07,
    );
    eng.set_camera_mode(Some(CameraModeUi {
        current: "Standard 30i",
        next: Some(CameraMode::Auto),
    }));
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::CameraMode),
        Some("Park Required")
    );
    assert!(
        eng.find_setting_row(SettingRowId::SystemBootOptions)
            .is_some()
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::SystemBootOptions),
        Some("Park Required")
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::SystemUsbKey),
        Some("Park Required")
    );

    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.08);
    let last_idx = (eng.active_settings_rows().len() - 1) as i8;
    eng.handle_input(KodoInput::CommanderRotate(last_idx), t + 0.09);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.10);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(
        eng.frame().status_notice.as_str(),
        "Shift to Park for Boot Options"
    );

    eng.handle_input(KodoInput::CommanderRotate(-last_idx), t + 0.11);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.12);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(
        eng.frame().status_notice.as_str(),
        "Shift to Park to Update"
    );

    // 4. Typed interlock badges
    for (dt_s, block, boot_badge, usb_badge) in [
        (
            0.14,
            InterlockBlockReason::LowBattery,
            None,
            Some("Low Battery"),
        ),
        (0.16, InterlockBlockReason::BackupUnverified, None, None),
        (
            0.18,
            InterlockBlockReason::AccOff,
            Some("Ignition Required"),
            Some("Ignition Required"),
        ),
        (0.19, InterlockBlockReason::Busy, Some("Busy"), Some("Busy")),
    ] {
        eng.handle_input(
            KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState {
                safety: VehicleInterlockState {
                    block: Some(block),
                    ..VehicleInterlockState::default()
                },
                ..direct_update
            }),
            t + dt_s,
        );
        assert_eq!(
            eng.setting_row_disabled_badge(SettingRowId::SystemBootOptions),
            boot_badge,
            "boot badge for {block:?}"
        );
        if matches!(
            block,
            InterlockBlockReason::LowBattery | InterlockBlockReason::BackupUnverified
        ) {
            assert_eq!(
                eng.setting_row_disabled_badge(SettingRowId::SystemUsbKey),
                usb_badge,
                "usb badge for {block:?}"
            );
        }
    }

    // 5. Restores immediately to full interactive state when parked & clear
    eng.handle_input(KodoInput::SystemLifecycleUpdated(direct_update), t + 0.20);
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::SystemBootOptions),
        None
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::SystemUsbKey),
        None
    );
    // An MT car has no Park detent. A stationary, unreported gear can select
    // the next mode. A read-only session must retain only the active mode.
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::CameraMode),
        None
    );
    assert!(eng.find_setting_row(SettingRowId::CameraMode).is_some());
    eng.set_camera_mode(Some(CameraModeUi {
        current: "Standard 30i",
        next: None,
    }));
    assert!(eng.find_setting_row(SettingRowId::CameraMode).is_none());
    assert!(eng.find_setting_row(SettingRowId::CameraActive).is_some());
    eng.set_camera_mode(None);
    assert!(eng.find_setting_row(SettingRowId::CameraActive).is_none());
}

#[test]
fn issue_55_system_row_order_capability_gates_and_moving_park_required_guard() {
    let mut eng = KodoEngine::new_live();
    let t = step_frames(&mut eng, 30, 1.0 / 60.0, 0.0);

    // 1. Installed / SD boot without USB Key: unified order ending with "Boot Options…"
    let sd_only = SystemLifecycleUiState {
        storage_mode: StorageMode::SdCardGlData,
        sd_card_present: true,
        direct_ibc_installed: false,
        ..SystemLifecycleUiState::default()
    };
    eng.handle_input(KodoInput::SystemLifecycleUpdated(sd_only), t);
    let sys_idx = eng.category_index(SettingCategoryId::System).unwrap();
    let sd_ids: Vec<SettingRowId> = eng.settings_cats()[sys_idx]
        .rows
        .iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(
        sd_ids,
        vec![
            SettingRowId::SystemWifiAndUpdates,
            SettingRowId::SystemStorage,
            SettingRowId::SystemOsVersion,
            SettingRowId::SystemVipLink,
            SettingRowId::SystemBootOptions,
        ]
    );
    assert_eq!(
        eng.settings_cats()[sys_idx]
            .rows
            .last()
            .unwrap()
            .label_str(),
        "Boot Options…"
    );

    // 2. Direct-IBC + verified Update USB Key + Bose VBS_AM verified -> exact capability order
    let mut veh = KodoVehicleState {
        bose_amp_present: true,
        ..KodoVehicleState::default()
    };
    veh.eq_verified[0] = true;
    eng.apply_vehicle_capabilities(veh);

    let direct_update = SystemLifecycleUiState {
        storage_mode: StorageMode::InternalPersistent,
        sd_card_present: false,
        direct_ibc_installed: true,
        usb_key: Some(VerifiedUsbKeyUi::new(UsbKeyKind::Update, "v2.1", false)),
        safety: VehicleInterlockState {
            parked: true,
            speed_kph_x10: 0,
            ..VehicleInterlockState::default()
        },
        ..SystemLifecycleUiState::default()
    };
    eng.handle_input(KodoInput::SystemLifecycleUpdated(direct_update), t + 0.02);
    let sys_idx = eng.category_index(SettingCategoryId::System).unwrap();
    let rows = &eng.settings_cats()[sys_idx].rows;
    let ids: Vec<SettingRowId> = rows.iter().map(|r| r.id).collect();
    assert_eq!(
        ids,
        vec![
            SettingRowId::SystemUsbKey,
            SettingRowId::SystemWifiAndUpdates,
            SettingRowId::SystemAmplifier,
            SettingRowId::SystemStorage,
            SettingRowId::SystemOsVersion,
            SettingRowId::SystemVipLink,
            SettingRowId::SystemBootOptions,
        ]
    );
    assert_eq!(rows[0].label_str(), "Update Greenlight");
    assert!(matches!(
        rows[0].kind,
        SettingKind::Action { hint, .. } if hint.as_str() == "v2.1 · USB  ›"
    ));
    assert_eq!(rows.last().unwrap().label_str(), "Boot Options…");
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::SystemBootOptions),
        None
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::SystemUsbKey),
        None
    );

    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState {
            usb_key: Some(VerifiedUsbKeyUi::new(UsbKeyKind::Reinstall, "v2.0", false)),
            ..direct_update
        }),
        t + 0.04,
    );
    let usb_row = eng.find_setting_row(SettingRowId::SystemUsbKey).unwrap();
    assert_eq!(usb_row.label_str(), "Reinstall from USB");

    assert_system_row_interlock_badges(&mut eng, direct_update, t);
}

#[test]
fn boot_options_direct_handoff_commander_touch_and_interlock_safety() {
    let mut eng = KodoEngine::new_live();
    let parked_ibc = SystemLifecycleUiState {
        storage_mode: StorageMode::InternalPersistent,
        sd_card_present: false,
        direct_ibc_installed: true,
        safety: VehicleInterlockState {
            parked: true,
            speed_kph_x10: 0,
            ..VehicleInterlockState::default()
        },
        ..SystemLifecycleUiState::default()
    };
    let mut t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);
    eng.handle_input(KodoInput::SystemLifecycleUpdated(parked_ibc), t);
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        t,
    );
    t = step_frames(&mut eng, 20, 1.0 / 60.0, t);

    // Enter Pane and scroll to bottom row ("Boot Options…")
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    eng.handle_input(KodoInput::CommanderRotate(4), t + 0.01);
    t = step_frames(&mut eng, 25, 1.0 / 60.0, t + 0.01);
    assert_eq!(eng.frame().set_row_idx, SYSTEM_ROW_BOOT_OPTIONS);

    // 1. Commander Push on Boot Options… hands off directly to standalone `mzd-boot`
    //    (ZERO double-confirm modal in Kodo, ZERO local InProgress wedge!).
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.02);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(eng.frame().lifecycle_op_visible, LifecycleOpState::Idle);
    assert!(
        eng.frame().status_notice.is_empty(),
        "BootOptions happy path must not flash transient Opening notice: {:?}",
        eng.frame().status_notice.as_str()
    );
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RequestEnterBootMenu]
    );

    // 2. Touch tap on Boot Options… row (bottom row -> settled screen Y) also hands off directly!
    let boot_row_y = SET_ROW_TOP + (SYSTEM_ROW_BOOT_OPTIONS as f32) * SET_ROW_PITCH
        - eng.frame().set_scroll_meta[0];
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: boot_row_y,
        },
        t + 0.10,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: boot_row_y,
        },
        t + 0.14,
    );
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RequestEnterBootMenu]
    );

    // 3. Moving vehicle / AccOff / Busy block Boot Options fail-closed!
    for (state, expected_notice) in [
        (
            SystemLifecycleUiState {
                safety: VehicleInterlockState {
                    parked: false,
                    speed_kph_x10: 150,
                    ..VehicleInterlockState::default()
                },
                ..parked_ibc
            },
            "Shift to Park for Boot Options",
        ),
        (
            SystemLifecycleUiState {
                safety: VehicleInterlockState {
                    block: Some(InterlockBlockReason::AccOff),
                    ..VehicleInterlockState::default()
                },
                ..parked_ibc
            },
            "Turn ignition ON to continue",
        ),
        (
            SystemLifecycleUiState {
                safety: VehicleInterlockState {
                    block: Some(InterlockBlockReason::Busy),
                    ..VehicleInterlockState::default()
                },
                ..parked_ibc
            },
            "Operation already in progress",
        ),
    ] {
        eng.handle_input(KodoInput::SystemLifecycleUpdated(state), t + 0.20);
        let _ = eng.drain_actions().count();
        eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.22);
        assert!(eng.frame().confirm.active.is_none());
        assert_eq!(eng.drain_actions().count(), 0);
        assert_eq!(eng.frame().status_notice.as_str(), expected_notice);
    }

    // LowBattery & BackupUnverified still permit entering standalone `mzd-boot` (no eMMC write).
    for reason in [
        InterlockBlockReason::LowBattery,
        InterlockBlockReason::BackupUnverified,
    ] {
        eng.handle_input(
            KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState {
                safety: VehicleInterlockState {
                    block: Some(reason),
                    ..VehicleInterlockState::default()
                },
                ..parked_ibc
            }),
            t + 0.25,
        );
        let _ = eng.drain_actions().count();
        eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.27);
        assert_eq!(
            eng.drain_actions().collect::<Vec<_>>(),
            vec![KodoAction::RequestEnterBootMenu]
        );
    }

    // 4. Reverse gear blocks Settings Boot Options unconditionally at 0 ms!
    eng.handle_input(KodoInput::SystemLifecycleUpdated(parked_ibc), t + 0.30);
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.32);
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.34);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.drain_actions().count(), 0);
    let _ = t;
}

#[test]
fn issue_55_step3_lifecycle_op_gating_and_reverse_preemption() {
    let mut eng = KodoEngine::new_live();
    let t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);

    // 1. InProgress blocks all Commander/HardKey/Touch navigation EXCEPT 0 ms Reverse!
    let in_prog = SystemLifecycleUiState {
        storage_mode: StorageMode::InternalPersistent,
        direct_ibc_installed: true,
        op_state: LifecycleOpState::InProgress {
            op: LifecycleOpKind::Uninstall,
            progress_pct: Some(45),
        },
        ..SystemLifecycleUiState::default()
    };
    eng.handle_input(KodoInput::SystemLifecycleUpdated(in_prog), t);
    assert_eq!(eng.frame().lifecycle_op_visible, in_prog.op_state);
    let _ = eng.drain_actions().count();
    for input in [
        KodoInput::CommanderRotate(1),
        KodoInput::KeyPress(HardKey::CommanderPush),
        KodoInput::KeyPress(HardKey::Back),
        KodoInput::KeyPress(HardKey::Home),
        KodoInput::KeyPress(HardKey::Nav),
        KodoInput::KeyPress(HardKey::Music),
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 388.0,
        },
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 388.0,
        },
    ] {
        eng.handle_input(input, t + 0.02);
    }
    assert_eq!(eng.frame().lifecycle_op_visible, in_prog.op_state);
    assert_eq!(eng.drain_actions().count(), 0);

    // FMVSS 111 Reverse preempts Step-3 at 0 ms and restores it on Reverse release!
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.04);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().reverse.w, 1.0);
    assert_eq!(eng.frame().lifecycle_op_visible, LifecycleOpState::Idle);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.06);
    assert_eq!(eng.frame().lifecycle_op_visible, in_prog.op_state);

    // 2. Failed screen dismisses cleanly via [Done] (Touch or CommanderPush/Back) -> DismissLifecycleFailure!
    let failed = SystemLifecycleUiState {
        op_state: LifecycleOpState::Failed {
            op: LifecycleOpKind::Uninstall,
            reason: Some(InterlockBlockReason::VehicleMoving),
            detail: StackStr::new(),
        },
        ..in_prog
    };
    eng.handle_input(KodoInput::SystemLifecycleUpdated(failed), t + 0.08);
    assert_eq!(eng.frame().lifecycle_op_visible, failed.op_state);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 388.0,
        },
        t + 0.10,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 388.0,
        },
        t + 0.11,
    );
    assert_eq!(eng.frame().lifecycle_op_visible, LifecycleOpState::Idle);
    let actions: Vec<KodoAction> = eng.drain_actions().collect();
    assert!(actions.contains(&KodoAction::DismissLifecycleFailure));
}

fn parked_usb_state(key: VerifiedUsbKeyUi, direct_ibc: bool) -> SystemLifecycleUiState {
    SystemLifecycleUiState {
        direct_ibc_installed: direct_ibc,
        usb_key: Some(key),
        safety: VehicleInterlockState {
            parked: true,
            ..VehicleInterlockState::default()
        },
        ..SystemLifecycleUiState::default()
    }
}

#[test]
fn issue_55_zero_driving_hijack_passive_usb_key_prompt_and_zero_alloc() {
    let mut eng = KodoEngine::new_live();
    let t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);
    let usb_update = VerifiedUsbKeyUi::new(UsbKeyKind::Update, "v2.1", true);
    let usb_reinstall = VerifiedUsbKeyUi::new(UsbKeyKind::Reinstall, "v2.0", true);

    // 1. 100% SILENT while driving (speed > 0 / unparked)
    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState {
            usb_key: Some(usb_update),
            safety: VehicleInterlockState {
                parked: false,
                speed_kph_x10: 500,
                ..VehicleInterlockState::default()
            },
            ..SystemLifecycleUiState::default()
        }),
        t,
    );
    assert!(eng.frame().confirm.active.is_none());
    assert!(eng.find_setting_row(SettingRowId::SystemUsbKey).is_some());
    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState::default()),
        t + 0.02,
    );

    // 2. 100% SILENT inside active CarPlay even while parked!
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t + 0.03);
    eng.handle_input(KodoInput::CarPlayConnected(true), t + 0.04);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(parked_usb_state(usb_update, false)),
        t + 0.06,
    );
    assert!(eng.frame().confirm.active.is_none());

    // Return to Home, unplug, then insert fresh Update USB Key while parked -> opens calm prompt!
    eng.handle_input(KodoInput::KeyPress(HardKey::Home), t + 0.08);
    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState::default()),
        t + 0.10,
    );
    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(parked_usb_state(usb_update, false)),
        t + 0.12,
    );
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::UsbKeyPrompt {
            kind: UsbKeyKind::Update,
            version: StackStr::from_str_trunc("v2.1"),
        })
    );
    assert!(
        !eng.frame().confirm.focus_right,
        "USB prompt MUST default LEFT (Not Now)"
    );

    // Auto-dismiss at 0 ms when vehicle starts moving!
    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState {
            usb_key: Some(usb_update),
            safety: VehicleInterlockState {
                parked: false,
                speed_kph_x10: 80,
                ..VehicleInterlockState::default()
            },
            ..SystemLifecycleUiState::default()
        }),
        t + 0.14,
    );
    assert!(eng.frame().confirm.active.is_none());

    // Unplug & re-insert Reinstall USB Key parked on Home -> [Dismiss] · System -> jumps to System tab!
    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState::default()),
        t + 0.16,
    );
    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(parked_usb_state(usb_reinstall, true)),
        t + 0.18,
    );
    assert!(matches!(
        eng.frame().confirm.active,
        Some(ConfirmKind::UsbKeyPrompt {
            kind: UsbKeyKind::Reinstall,
            ..
        })
    ));
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.20);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.22);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert_eq!(
        eng.settings_cats()[eng.frame().set_cat_idx].id,
        SettingCategoryId::System
    );

    // Auto-dismiss at 0 ms on USB unplug; confirm Update emits RequestUsbUpdate + InProgress!
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t + 0.24);
    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState::default()),
        t + 0.26,
    );
    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(parked_usb_state(usb_update, false)),
        t + 0.28,
    );
    assert!(eng.frame().confirm.active.is_some());
    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState::default()),
        t + 0.30,
    );
    assert!(eng.frame().confirm.active.is_none());

    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(parked_usb_state(usb_update, false)),
        t + 0.32,
    );
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.34);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.36);
    let actions: Vec<KodoAction> = eng.drain_actions().collect();
    assert!(actions.contains(&KodoAction::RequestUsbUpdate));
    let expected_op = LifecycleOpState::InProgress {
        op: LifecycleOpKind::UsbUpdate,
        progress_pct: None,
    };
    assert_eq!(eng.frame().lifecycle_op_visible, expected_op);

    let _ = step_frames(&mut eng, 60, 1.0 / 60.0, t + 0.36);
    assert_eq!(eng.frame().lifecycle_op_visible, expected_op);
}

fn assert_failed_screen_ignores_preexisting_touch_lift(
    eng: &mut KodoEngine,
    parked_try: SystemLifecycleUiState,
    t: f64,
) {
    // Finger lifted right after a lifecycle op transitions to Failed while pressed MUST NOT
    // accidentally dismiss the fail-closed error screen before the driver reads it!
    eng.handle_input(KodoInput::SystemLifecycleUpdated(parked_try), t + 0.16);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 388.0,
        },
        t + 0.18,
    );
    let failed_state = SystemLifecycleUiState {
        op_state: LifecycleOpState::Failed {
            op: LifecycleOpKind::Uninstall,
            reason: Some(InterlockBlockReason::LowBattery),
            detail: StackStr::new(),
        },
        ..parked_try
    };
    eng.handle_input(KodoInput::SystemLifecycleUpdated(failed_state), t + 0.20);
    let _ = eng.drain_actions().count();
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 388.0,
        },
        t + 0.22,
    );
    assert_eq!(
        eng.frame().lifecycle_op_visible,
        failed_state.op_state,
        "lifting pre-existing touch must NOT dismiss immediate Failed error screen!"
    );
    assert_eq!(eng.drain_actions().count(), 0);

    // A fresh tap on [Done] (y>=330) dismisses Failed cleanly!
    tap_at(eng, 400.0, 388.0, t + 0.20, t + 0.25);
    assert_eq!(eng.frame().lifecycle_op_visible, LifecycleOpState::Idle);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::DismissLifecycleFailure)
    );
}

#[test]
fn issue_55_reboot_to_stock_interlocks_fail_closed_and_hold_lift_on_failed() {
    let mut eng = KodoEngine::new_live();
    let t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);

    // 1. fail_closed() constructor blocks BootOptions, RebootToStock, and UsbUpdate until live Park
    let fc = SystemLifecycleUiState {
        direct_ibc_installed: true,
        usb_key: Some(VerifiedUsbKeyUi::new(UsbKeyKind::Update, "v2.1", false)),
        ..SystemLifecycleUiState::fail_closed()
    };
    eng.handle_input(KodoInput::SystemLifecycleUpdated(fc), t);
    assert!(!eng.system_lifecycle().safety.parked);
    assert_eq!(
        eng.system_lifecycle().safety.block,
        Some(InterlockBlockReason::VipTelemetryStale)
    );
    for row in [
        SettingRowId::SystemBootOptions,
        SettingRowId::SystemRebootStock,
        SettingRowId::SystemUsbKey,
    ] {
        assert_eq!(eng.setting_row_disabled_badge(row), Some("Park Required"));
    }

    // 2. Moving vehicle blocks Exit Try Mode (RebootToStock) across badge, activation, and mid-confirm abort!
    let parked_try = SystemLifecycleUiState {
        storage_mode: StorageMode::LiveUsbPersistent,
        sd_card_present: false,
        direct_ibc_installed: true,
        live_usb_try: true,
        safety: VehicleInterlockState {
            parked: true,
            speed_kph_x10: 0,
            ..VehicleInterlockState::default()
        },
        ..SystemLifecycleUiState::default()
    };
    let moving_try = SystemLifecycleUiState {
        safety: VehicleInterlockState {
            parked: false,
            speed_kph_x10: 420,
            ..VehicleInterlockState::default()
        },
        ..parked_try
    };
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        t,
    );
    eng.handle_input(KodoInput::SystemLifecycleUpdated(moving_try), t);
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::SystemRebootStock),
        Some("Park Required")
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.02);
    eng.handle_input(KodoInput::CommanderRotate(4), t + 0.03);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.04);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(
        eng.frame().status_notice.as_str(),
        "Shift to Park to Reboot"
    );

    // LowBattery & BackupUnverified nuances for RebootToStock & BootOptions
    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState {
            safety: VehicleInterlockState {
                block: Some(InterlockBlockReason::LowBattery),
                ..VehicleInterlockState::default()
            },
            ..parked_try
        }),
        t + 0.06,
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::SystemRebootStock),
        None
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::SystemBootOptions),
        None
    );
    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState {
            safety: VehicleInterlockState {
                block: Some(InterlockBlockReason::BackupUnverified),
                ..VehicleInterlockState::default()
            },
            ..parked_try
        }),
        t + 0.08,
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::SystemRebootStock),
        Some("Backup Missing")
    );
    eng.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState {
            direct_ibc_installed: false,
            safety: VehicleInterlockState {
                block: Some(InterlockBlockReason::BackupUnverified),
                ..VehicleInterlockState::default()
            },
            ..parked_try
        }),
        t + 0.09,
    );
    assert_eq!(
        eng.setting_row_disabled_badge(SettingRowId::SystemRebootStock),
        None
    );

    // Park & open RebootToStock confirm -> vehicle starts moving mid-confirm -> 0 ms auto-dismiss!
    eng.handle_input(KodoInput::SystemLifecycleUpdated(parked_try), t + 0.10);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.12);
    assert_eq!(eng.frame().confirm.active, Some(ConfirmKind::RebootToStock));
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::SystemLifecycleUpdated(moving_try), t + 0.14);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(
        eng.frame().status_notice.as_str(),
        "Shift to Park to Reboot"
    );
    assert_eq!(eng.drain_actions().count(), 0);

    assert_failed_screen_ignores_preexisting_touch_lift(&mut eng, parked_try, t);
}

fn assert_usb_os_bundle_touch_install_and_try_only(
    eng: &mut KodoEngine,
    row_x: f32,
    install_y: f32,
    t: f64,
) {
    use crate::layout::confirm_action_y;

    // 5. Swap to a new installable bundle -> clean same-row touch tap on Install also emits directly!
    let bundle_touch = UsbOsBundleUi::new("Greenlight", "2.1.0", "sha256-touch-install", true);
    eng.handle_input(KodoInput::UsbOsBundleChanged(Some(bundle_touch)), t + 0.20);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::UsbOsBundlePrompt {
            bundle: bundle_touch
        })
    );
    let _ = eng.drain_actions().count();
    tap_at(eng, row_x, install_y, t + 0.25, t + 0.29);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RequestUsbOsUpdate {
            mode: UsbUpdateMode::Install
        }]
    );

    // 6. Unplug + re-insert try-only unnamed bundle (`can_install = false`) -> 2 vertical rows (Cancel · Try).
    eng.handle_input(KodoInput::UsbOsBundleChanged(None), t + 0.40);
    let unnamed = UsbOsBundleUi::new("", "", "fp-unnamed", false);
    assert_eq!(unnamed.label.as_str(), "<unnamed>");
    assert_eq!(unnamed.name.as_str(), "<unnamed>");
    eng.handle_input(KodoInput::UsbOsBundleChanged(Some(unnamed)), t + 0.50);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::UsbOsBundlePrompt { bundle: unnamed })
    );
    assert_eq!(
        ConfirmKind::UsbOsBundlePrompt { bundle: unnamed }.action_count(),
        2
    );
    assert!((eng.frame().confirm.focus_y - confirm_action_y(2, 0)).abs() < 2.0);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.55);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.57);
    assert_eq!(eng.frame().confirm.focus_idx, 1);

    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.60);
    assert!(eng.frame().confirm.active.is_none());
    assert!(
        eng.frame().status_notice.is_empty(),
        "happy-path Try trigger must not flash transient Starting notice: {:?}",
        eng.frame().status_notice.as_str()
    );
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RequestUsbOsUpdate {
            mode: UsbUpdateMode::Try
        }]
    );
}

#[test]
fn usb_os_bundle_modal_commander_touch_single_screen_install_and_try() {
    use crate::layout::confirm_action_y;
    use crate::tokens::CONFIRM_B3_ACTION_TEXT_X;

    let mut eng = KodoEngine::new_live();
    eng.set_system_lifecycle(SystemLifecycleUiState::default());
    let mut t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);

    // 1. Insert installable USB bundle -> opens single-screen B3 prompt with Cancel (idx 0) focused.
    let bundle = UsbOsBundleUi::new("Demo OS", "1.2.3", "sha256-demo-123", true);
    assert_eq!(bundle.name.as_str(), "Demo OS");
    assert_eq!(bundle.version.as_str(), "1.2.3");
    assert_eq!(bundle.label.as_str(), "Demo OS 1.2.3");
    for (raw_name, raw_ver, exp_name, exp_ver) in [
        ("Greenlight 2.1.0", "2.1.0", "Greenlight", "2.1.0"),
        ("Greenlight 2.1.0", "", "Greenlight", "2.1.0"),
        ("MyOS v0.5.0", "", "MyOS", "v0.5.0"),
        ("Mazda Connect vNext", "", "Mazda Connect vNext", ""),
        ("", "0.5.0", "<unnamed>", "0.5.0"),
        ("", "", "<unnamed>", ""),
    ] {
        assert_eq!(
            split_os_name_version(raw_name, raw_ver),
            (exp_name, exp_ver)
        );
    }
    eng.handle_input(KodoInput::UsbOsBundleChanged(Some(bundle)), t);
    t = step_frames(&mut eng, 15, 1.0 / 60.0, t);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::UsbOsBundlePrompt { bundle })
    );
    assert_eq!(eng.frame().confirm.focus_idx, 0);
    assert!(!eng.frame().confirm.focus_right);
    assert!((eng.frame().confirm.focus_y - confirm_action_y(3, 0)).abs() < 2.0);

    // 2. Commander rotate steps Cancel(0) -> Try(1) -> Install(2) vertically, clamping cleanly.
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    assert_eq!(eng.frame().confirm.focus_idx, 1);
    t = step_frames(&mut eng, 45, 1.0 / 60.0, t);
    assert!((eng.frame().confirm.focus_y - confirm_action_y(3, 1)).abs() < 2.0);

    eng.handle_input(KodoInput::CommanderRotate(1), t);
    assert_eq!(eng.frame().confirm.focus_idx, 2);
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    assert_eq!(eng.frame().confirm.focus_idx, 2);
    t = step_frames(&mut eng, 45, 1.0 / 60.0, t);
    assert!((eng.frame().confirm.focus_y - confirm_action_y(3, 2)).abs() < 2.0);

    // 3. Touch drag guards: swipe from left title column OR drag from Cancel -> Install MUST NOT fire!
    let _ = eng.drain_actions().count();
    let row_x = CONFIRM_B3_ACTION_TEXT_X + 60.0;
    let cancel_y = confirm_action_y(3, 0);
    let install_y = confirm_action_y(3, 2);
    for (x0, y0, x1, y1) in [
        (200.0, install_y, row_x, install_y),
        (row_x, 60.0, row_x, install_y),
        (row_x, cancel_y, row_x, install_y),
    ] {
        eng.handle_input(
            KodoInput::Touch {
                kind: TouchEventKind::Down,
                x: x0,
                y: y0,
            },
            t,
        );
        eng.handle_input(
            KodoInput::Touch {
                kind: TouchEventKind::Up,
                x: x1,
                y: y1,
            },
            t + 0.05,
        );
        assert_eq!(
            eng.frame().confirm.active,
            Some(ConfirmKind::UsbOsBundlePrompt { bundle })
        );
        assert!(eng.drain_actions().next().is_none());
    }

    // 4. Push Install on single-screen modal -> IMMEDIATELY emits RequestUsbOsUpdate { Install }
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.10);
    assert!(eng.frame().confirm.active.is_none());
    assert!(
        eng.frame().status_notice.is_empty(),
        "happy-path Install trigger must not flash transient Restarting notice: {:?}",
        eng.frame().status_notice.as_str()
    );
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RequestUsbOsUpdate {
            mode: UsbUpdateMode::Install
        }]
    );

    eng.handle_input(KodoInput::UsbOsBundleChanged(Some(bundle)), t + 0.15);
    assert!(eng.frame().confirm.active.is_none());

    assert_usb_os_bundle_touch_install_and_try_only(&mut eng, row_x, install_y, t);
}

#[test]
fn usb_os_bundle_modal_safety_reverse_motion_unplug_sleep_and_low_battery() {
    let mut eng = KodoEngine::new_live();
    eng.set_system_lifecycle(SystemLifecycleUiState::default()); // parked, speed = 0
    let t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);
    let bundle = UsbOsBundleUi::new("Greenlight", "2.1.0", "fp-gl-210", true);

    // 1. Active Reverse: inserting bundle MUST NOT interrupt Reverse; exiting Reverse opens prompt.
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    eng.handle_input(KodoInput::UsbOsBundleChanged(Some(bundle)), t + 0.05);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert!(eng.frame().confirm.active.is_none());
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.10);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::UsbOsBundlePrompt { bundle })
    );

    // Focus Install, then engage Reverse -> 0 ms clear; exiting Reverse resets focus to Cancel (0).
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.15);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.16);
    assert_eq!(eng.frame().confirm.focus_idx, 2);
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.20);
    assert!(eng.frame().confirm.active.is_none());
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.25);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::UsbOsBundlePrompt { bundle })
    );
    assert_eq!(eng.frame().confirm.focus_idx, 0);

    // 2. Vehicle moving (speed > 0) hides modal at 0 ms; coming to stop restores prompt.
    eng.handle_input(KodoInput::VehicleSpeedChanged(250), t + 0.30);
    assert!(eng.frame().confirm.active.is_none());
    eng.handle_input(KodoInput::VehicleSpeedChanged(0), t + 0.35);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::UsbOsBundlePrompt { bundle })
    );

    // 3. Sleep hides modal; waking restores prompt.
    eng.handle_input(KodoInput::WakeSleep { awake: false }, t + 0.40);
    assert!(eng.frame().confirm.active.is_none());
    eng.handle_input(KodoInput::WakeSleep { awake: true }, t + 0.45);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::UsbOsBundlePrompt { bundle })
    );

    // 4. LowBattery blocks Install fail-closed while still permitting RAM-only Try!
    eng.set_system_lifecycle(SystemLifecycleUiState {
        safety: VehicleInterlockState {
            block: Some(InterlockBlockReason::LowBattery),
            ..VehicleInterlockState::default()
        },
        ..SystemLifecycleUiState::default()
    });
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::UsbOsBundlePrompt { bundle })
    );
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.50);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.51);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.52);
    assert!(eng.frame().confirm.active.is_none());
    assert!(eng.drain_actions().next().is_none());
    assert_eq!(
        eng.frame().status_notice.as_str(),
        "Start engine to continue"
    );

    // Re-open (same stick was NOT marked dismissed when Install was interlock-blocked) and pick Try -> succeeds!
    eng.handle_input(KodoInput::UsbOsBundleChanged(Some(bundle)), t + 0.55);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::UsbOsBundlePrompt { bundle })
    );
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.56);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.57);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RequestUsbOsUpdate {
            mode: UsbUpdateMode::Try
        }]
    );

    // 5. Unplug (`None`) auto-dismisses cleanly and clears dismissed latch.
    eng.set_system_lifecycle(SystemLifecycleUiState::default());
    let bundle2 = UsbOsBundleUi::new("Other", "2.0", "fp-other-20", true);
    eng.handle_input(KodoInput::UsbOsBundleChanged(Some(bundle2)), t + 0.60);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::UsbOsBundlePrompt { bundle: bundle2 })
    );
    eng.handle_input(KodoInput::UsbOsBundleChanged(None), t + 0.65);
    assert!(eng.frame().confirm.active.is_none());

    // 6. Explicit Cancel (and Back) stays dismissed across motion/Reverse/lifecycle refreshes until unplug!
    eng.handle_input(KodoInput::UsbOsBundleChanged(Some(bundle2)), t + 0.70);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::UsbOsBundlePrompt { bundle: bundle2 })
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.72);
    assert!(eng.frame().confirm.active.is_none());
    eng.handle_input(KodoInput::VehicleSpeedChanged(150), t + 0.75);
    eng.handle_input(KodoInput::VehicleSpeedChanged(0), t + 0.78);
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.80);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.82);
    eng.set_system_lifecycle(SystemLifecycleUiState::default());
    assert!(eng.frame().confirm.active.is_none());
}

#[test]
fn b3_z_depth_inhale_exhale_velocity_danger_and_reverse_preempt_springs() {
    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);

    // 1. Inhale uses k=210/d=28 and ramps confirm_w -> 1.0 with confirm_visual set
    eng.open_confirm(ConfirmKind::ClearPairings);
    assert_eq!(eng.frame().confirm.active, Some(ConfirmKind::ClearPairings));
    assert_eq!(eng.frame().confirm.visual, Some(ConfirmKind::ClearPairings));
    t = step_frames(&mut eng, 2, 1.0 / 60.0, t);
    assert!((eng.springs.confirm_w.k - 210.0).abs() < 1e-4);
    assert!((eng.springs.confirm_w.d - 28.0).abs() < 1e-4);
    assert!(eng.frame().confirm.w > 0.01 && eng.frame().confirm.w < 0.99);
    t = step_frames(&mut eng, 40, 1.0 / 60.0, t);
    assert!(eng.frame().confirm.w > 0.99);
    assert_eq!(eng.frame().confirm.danger, 0.0);

    // 2. Commander CW onto destructive "Clear All" glides row_y (k=210, d=28.2) with live velocity
    //    and smoothly crossfades confirm_danger (k=180, d=25) from 0 -> 1.
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    t = step_frames(&mut eng, 3, 1.0 / 60.0, t);
    assert!(eng.frame().confirm.focus_vel.abs() > 20.0);
    assert!(eng.frame().confirm.danger > 0.01 && eng.frame().confirm.danger < 0.99);
    t = step_frames(&mut eng, 40, 1.0 / 60.0, t);
    assert!((eng.frame().confirm.focus_y - 279.0).abs() < 0.5);
    assert!(eng.frame().confirm.danger > 0.99);

    // 3. Cancel switches to snappier exhale (k=260, d=31), keeps confirm_visual alive during smooth
    //    Z-recede while confirm_active is immediately None, and clears confirm_visual once settled.
    eng.cancel_confirm();
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(eng.frame().confirm.visual, Some(ConfirmKind::ClearPairings));
    t = step_frames(&mut eng, 3, 1.0 / 60.0, t);
    assert!((eng.springs.confirm_w.k - 260.0).abs() < 1e-4);
    assert!((eng.springs.confirm_w.d - 31.0).abs() < 1e-4);
    assert!(eng.frame().confirm.w > 0.05 && eng.frame().confirm.w < 0.99);
    assert_eq!(eng.frame().confirm.visual, Some(ConfirmKind::ClearPairings));
    t = step_frames(&mut eng, 45, 1.0 / 60.0, t);
    assert_eq!(eng.frame().confirm.w, 0.0);
    assert!(eng.frame().confirm.visual.is_none());

    // 4. FMVSS 111 Reverse snaps confirm_w, confirm_danger, confirm_active, and confirm_visual to 0 at 0 ms!
    eng.open_confirm(ConfirmKind::ClearPairings);
    t = step_frames(&mut eng, 30, 1.0 / 60.0, t);
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    eng.step(1.0 / 60.0, t + 1.0 / 60.0);
    assert_eq!(eng.frame().confirm.w, 0.0);
    assert_eq!(eng.frame().confirm.danger, 0.0);
    assert!(eng.frame().confirm.active.is_none());
    assert!(eng.frame().confirm.visual.is_none());
}

#[test]
fn walkup_bug1_and_bug4_live_usb_try_mode_suppresses_usb_popup_and_uses_exit_try_mode() {
    let mut eng = KodoEngine::new_live();
    let t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);

    // 1. Default installed/normal mode shows unified "Boot Options…" at the bottom of System!
    let sys_idx = eng.category_index(SettingCategoryId::System).unwrap();
    let bottom_sys_row = |e: &KodoEngine| -> (SettingRowId, String) {
        let r = e.settings[sys_idx].rows.last().unwrap();
        (r.id, r.label_str().to_owned())
    };
    assert_eq!(
        bottom_sys_row(&eng),
        (SettingRowId::SystemBootOptions, "Boot Options…".to_owned())
    );
    assert!(
        eng.find_setting_row(SettingRowId::SystemRebootStock)
            .is_none()
    );

    // 2. Enabling live-USB Try mode switches Settings -> System bottom row to "Return to Mazda Connect"
    //    AND suppresses UsbOsBundlePrompt (Bug #1 defense-in-depth)!
    let bundle = UsbOsBundleUi::new("Greenlight", "2.1.0", "fp-try-stick", true);
    eng.set_system_lifecycle(SystemLifecycleUiState {
        live_usb_try: true,
        safety: VehicleInterlockState {
            parked: true,
            ..VehicleInterlockState::default()
        },
        ..SystemLifecycleUiState::default()
    });
    assert_eq!(
        bottom_sys_row(&eng),
        (
            SettingRowId::SystemRebootStock,
            "Return to Mazda Connect".to_owned()
        )
    );
    assert!(
        eng.find_setting_row(SettingRowId::SystemBootOptions)
            .is_none()
    );
    eng.handle_input(KodoInput::UsbOsBundleChanged(Some(bundle)), t);
    assert!(
        eng.frame().confirm.active.is_none(),
        "live_usb_try must suppress UsbOsBundlePrompt"
    );

    // 3. Activating Return to Mazda Connect opens ConfirmKind::RebootToStock and emits RequestRebootToStock
    //    with ZERO transient half-second "Returning to Mazda Connect…" flash!
    let _ = eng.drain_actions().count();
    eng.activate_settings_action(SettingsRowAction::RebootToStock);
    assert_eq!(eng.frame().confirm.active, Some(ConfirmKind::RebootToStock));
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.02);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.04);
    assert!(eng.frame().confirm.active.is_none());
    assert!(
        eng.frame().status_notice.is_empty(),
        "happy-path Return to Mazda Connect must not flash transient Restarting notice: {:?}",
        eng.frame().status_notice.as_str()
    );
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RequestRebootToStock]
    );

    // 4. Turning live_usb_try off restores "Boot Options…" and allows UsbOsBundlePrompt;
    //    flipping set_live_usb_try(true) while UsbOsBundlePrompt is open auto-dismisses it!
    eng.set_live_usb_try(false);
    assert_eq!(
        bottom_sys_row(&eng),
        (SettingRowId::SystemBootOptions, "Boot Options…".to_owned())
    );
    eng.handle_input(KodoInput::UsbOsBundleChanged(Some(bundle)), t + 0.10);
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::UsbOsBundlePrompt { bundle })
    );
    eng.set_live_usb_try(true);
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(
        bottom_sys_row(&eng),
        (
            SettingRowId::SystemRebootStock,
            "Return to Mazda Connect".to_owned()
        )
    );
    let _ = t;
}

#[test]
fn wave25c_usb_bundle_install_action_label_uses_upgrade_only_for_installed_greenlight() {
    use crate::renderer::usb_bundle_install_action_label;

    let gl_bundle = UsbOsBundleUi::new("Greenlight", "2.5.0", "fp-gl", true);
    let gl_lower = UsbOsBundleUi::new("greenlight", "2.5.0", "fp-gl-lc", true);
    let gl_upper = UsbOsBundleUi::new("GREENLIGHT", "2.5.0", "fp-gl-uc", true);
    let other_os = UsbOsBundleUi::new("Hello CMU", "1.0.0", "fp-hello", true);
    let empty_name = UsbOsBundleUi::new("", "1.0.0", "fp-empty", true);

    // 1. Installed Greenlight + Greenlight USB bundle -> "Upgrade" (case-insensitive)
    assert_eq!(
        usb_bundle_install_action_label(&gl_bundle, false),
        "Upgrade"
    );
    assert_eq!(usb_bundle_install_action_label(&gl_lower, false), "Upgrade");
    assert_eq!(usb_bundle_install_action_label(&gl_upper, false), "Upgrade");

    // 2. Live-USB Try + Greenlight USB bundle -> "Install" (first-time install, NOT Upgrade)
    assert_eq!(usb_bundle_install_action_label(&gl_bundle, true), "Install");

    // 3. Installed Greenlight (or Live-USB Try) + different OS USB bundle -> "Install"
    assert_eq!(usb_bundle_install_action_label(&other_os, false), "Install");
    assert_eq!(usb_bundle_install_action_label(&other_os, true), "Install");
    assert_eq!(
        usb_bundle_install_action_label(&empty_name, false),
        "Install"
    );
}

#[test]
fn confirm_touch_down_selects_immediately_slide_off_restores_and_stationary_glide_never_self_cancels()
 {
    use crate::layout::{confirm_action_y, confirm_list_shift_y};

    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);

    // 1. Open 2-row ClearPairings (settled on Cancel idx=0, focus_y=201.0, shift_y=+12.48).
    eng.open_confirm(ConfirmKind::ClearPairings);
    t = step_frames(&mut eng, 35, 1.0 / 60.0, t);
    assert_eq!(eng.frame().confirm.focus_idx, 0);
    let initial_shift = confirm_list_shift_y(eng.frame().confirm.focus_y);
    assert!((initial_shift - 12.48).abs() < 0.1);

    // Touch-Down on unselected row 1 (Clear All) at live shifted center immediately selects it
    // and starts gliding focus_y + center-pull shift toward row 1.
    let row1_visual_y = confirm_action_y(2, 1) + initial_shift;
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 580.0,
            y: row1_visual_y,
        },
        t,
    );
    assert_eq!(eng.frame().confirm.active, Some(ConfirmKind::ClearPairings));
    assert_eq!(eng.frame().confirm.focus_idx, 1);
    assert!((eng.springs.confirm_focus_y.target - confirm_action_y(2, 1)).abs() < 1e-4);
    assert!(eng.drain_actions().next().is_none());

    t = step_frames(&mut eng, 4, 1.0 / 60.0, t);
    assert!(
        eng.frame().confirm.focus_y > confirm_action_y(2, 0) + 10.0,
        "focus_y should already glide toward row 1 on touch-down"
    );
    assert!(confirm_list_shift_y(eng.frame().confirm.focus_y) < initial_shift - 3.0);

    // Slide off left of divider -> restores original focus 0; slide back onto row 1 -> re-selects 1.
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 300.0,
            y: row1_visual_y,
        },
        t + 0.01,
    );
    assert_eq!(eng.frame().confirm.focus_idx, 0);
    assert!((eng.springs.confirm_focus_y.target - confirm_action_y(2, 0)).abs() < 1e-4);

    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 580.0,
            y: row1_visual_y,
        },
        t + 0.02,
    );
    assert_eq!(eng.frame().confirm.focus_idx, 1);

    // Slide up onto row 0 and release -> cancels tap cleanly, restores focus 0, keeps modal open.
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 580.0,
            y: 170.0,
        },
        t + 0.03,
    );
    assert_eq!(eng.frame().confirm.focus_idx, 0);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 580.0,
            y: 170.0,
        },
        t + 0.04,
    );
    assert_eq!(eng.frame().confirm.active, Some(ConfirmKind::ClearPairings));
    assert_eq!(eng.frame().confirm.focus_idx, 0);
    assert!(eng.drain_actions().next().is_none());

    // Touch-Down on row 1 followed by TouchEventKind::Cancel restores focus 0 cleanly.
    t = step_frames(&mut eng, 35, 1.0 / 60.0, t + 0.04);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 580.0,
            y: row1_visual_y,
        },
        t,
    );
    assert_eq!(eng.frame().confirm.focus_idx, 1);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Cancel,
            x: 580.0,
            y: row1_visual_y,
        },
        t + 0.01,
    );
    assert_eq!(eng.frame().confirm.active, Some(ConfirmKind::ClearPairings));
    assert_eq!(eng.frame().confirm.focus_idx, 0);
    assert!(eng.drain_actions().next().is_none());

    // 2. 3-row UsbOsBundlePrompt: holding stationary near outer edge of row 2 (y=365) while row 2
    //    glides ~50 px upward toward center must NEVER self-cancel.
    eng.cancel_confirm();
    t = step_frames(&mut eng, 50, 1.0 / 60.0, t + 0.02);
    eng.set_system_lifecycle(SystemLifecycleUiState::default());
    let bundle = UsbOsBundleUi::new("Greenlight", "2.1.0", "fp-stationary-3row", true);
    eng.handle_input(KodoInput::UsbOsBundleChanged(Some(bundle)), t);
    t = step_frames(&mut eng, 35, 1.0 / 60.0, t);
    assert_eq!(eng.frame().confirm.focus_idx, 0);
    let _ = eng.drain_actions().count();

    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 580.0,
            y: 365.0,
        },
        t,
    );
    assert_eq!(eng.frame().confirm.focus_idx, 2);
    // Hold stationary for 750 ms (45 frames) so focus_y finishes gliding from 162 -> 318 (shift +24.96 -> -24.96).
    t = step_frames(&mut eng, 45, 1.0 / 60.0, t);
    assert!((eng.frame().confirm.focus_y - confirm_action_y(3, 2)).abs() < 1.5);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 580.0,
            y: 365.0,
        },
        t,
    );
    assert_eq!(
        eng.frame().confirm.focus_idx,
        2,
        "stationary finger must never self-cancel across 3-row center-pull glide"
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 580.0,
            y: 365.0,
        },
        t + 0.01,
    );
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RequestUsbOsUpdate {
            mode: UsbUpdateMode::Install
        }]
    );
}

#[test]
fn confirm_fast_zero_ms_tap_animates_focus_shift_through_hold_and_dissolve() {
    use crate::layout::{confirm_action_y, confirm_list_shift_y};

    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);

    eng.open_confirm(ConfirmKind::ClearPairings);
    t = step_frames(&mut eng, 45, 1.0 / 60.0, t);
    assert!(eng.frame().confirm.w > 0.99);
    assert_eq!(eng.frame().confirm.focus_idx, 0);
    assert_eq!(eng.frame().confirm.committed_idx, None);
    let start_shift = confirm_list_shift_y(eng.frame().confirm.focus_y);
    let tap_y = confirm_action_y(2, 1) + start_shift;

    // 0 ms fast tap (Down + Up at exact same timestamp, 0 frames stepped in between).
    let _ = eng.drain_actions().count();
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 580.0,
            y: tap_y,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 580.0,
            y: tap_y,
        },
        t,
    );

    // Zero action latency: ClearPairings emits immediately while visual overlay arms 85 ms hold.
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::RequestClearPairings]
    );
    assert!(eng.frame().confirm.active.is_none());
    assert_eq!(eng.frame().confirm.visual, Some(ConfirmKind::ClearPairings));
    assert_eq!(eng.frame().confirm.committed_idx, Some(1));
    assert!((eng.springs.confirm_focus_y.target - confirm_action_y(2, 1)).abs() < 1e-4);
    assert!((eng.springs.confirm_danger.target - 1.0).abs() < 1e-4);

    // During the 85 ms confirm beat (~67 ms = 4 frames): confirm_w holds high while focus_y
    // actively springs toward row 1 and pulls the list toward vertical center.
    t = step_frames(&mut eng, 4, 1.0 / 60.0, t);
    assert!(
        eng.frame().confirm.w > 0.98,
        "expected confirm_w held during 85 ms beat, got {}",
        eng.frame().confirm.w
    );
    assert_eq!(eng.frame().confirm.committed_idx, Some(1));
    let mid_hold_y = eng.frame().confirm.focus_y;
    assert!(
        mid_hold_y > confirm_action_y(2, 0) + 12.0,
        "focus_y must glide toward row 1 during hold, got {mid_hold_y}"
    );
    assert!(confirm_list_shift_y(mid_hold_y) < start_shift - 3.5);
    assert!(eng.frame().confirm.danger > 0.10);

    // Past 85 ms hold (next 8 frames): cohesive dissolve runs while focus_y keeps gliding.
    t = step_frames(&mut eng, 8, 1.0 / 60.0, t);
    assert!((eng.springs.confirm_w.k - 260.0).abs() < 1e-4);
    assert!((eng.springs.confirm_w.d - 31.0).abs() < 1e-4);
    assert!(eng.frame().confirm.w > 0.05 && eng.frame().confirm.w < 0.85);
    assert!(eng.frame().confirm.focus_y > mid_hold_y + 15.0);
    assert_eq!(eng.frame().confirm.committed_idx, Some(1));

    // Settles cleanly to 0.0 with visual and committed_idx cleared.
    t = step_frames(&mut eng, 50, 1.0 / 60.0, t);
    assert_eq!(eng.frame().confirm.w, 0.0);
    assert!(eng.frame().confirm.visual.is_none());
    assert_eq!(eng.frame().confirm.committed_idx, None);

    // Tapping row 0 (Cancel) while focused on row 1 also commits idx=0 cleanly without firing Clear.
    eng.open_confirm(ConfirmKind::ClearPairings);
    t = step_frames(&mut eng, 35, 1.0 / 60.0, t);
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    t = step_frames(&mut eng, 35, 1.0 / 60.0, t);
    assert_eq!(eng.frame().confirm.focus_idx, 1);
    let cancel_visual_y =
        confirm_action_y(2, 0) + confirm_list_shift_y(eng.frame().confirm.focus_y);
    let _ = eng.drain_actions().count();
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 580.0,
            y: cancel_visual_y,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 580.0,
            y: cancel_visual_y,
        },
        t,
    );
    assert!(eng.drain_actions().next().is_none());
    assert_eq!(eng.frame().confirm.committed_idx, Some(0));
    assert!((eng.springs.confirm_focus_y.target - confirm_action_y(2, 0)).abs() < 1e-4);
    assert!((eng.springs.confirm_danger.target - 0.0).abs() < 1e-4);
}

#[test]
fn confirm_dismiss_hold_preempted_at_0ms_by_reverse_and_reset_by_next_modal_or_unplug() {
    use crate::layout::{confirm_action_y, confirm_list_shift_y};

    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);

    // 1. FMVSS 111 Reverse mid-dismiss-hold zeroes everything in 0 ms (before even stepping!).
    eng.open_confirm(ConfirmKind::ClearPairings);
    t = step_frames(&mut eng, 45, 1.0 / 60.0, t);
    let tap_y = confirm_action_y(2, 1) + confirm_list_shift_y(eng.frame().confirm.focus_y);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 580.0,
            y: tap_y,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 580.0,
            y: tap_y,
        },
        t,
    );
    t = step_frames(&mut eng, 2, 1.0 / 60.0, t);
    assert!(eng.modals.is_dismiss_holding());
    assert!(eng.frame().confirm.w > 0.98);
    assert_eq!(eng.frame().confirm.committed_idx, Some(1));

    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    assert_eq!(eng.frame().confirm.w, 0.0);
    assert_eq!(eng.frame().confirm.danger, 0.0);
    assert!(eng.frame().confirm.active.is_none());
    assert!(eng.frame().confirm.visual.is_none());
    assert_eq!(eng.frame().confirm.committed_idx, None);
    assert!(!eng.modals.is_dismiss_holding());
    t = step_frames(&mut eng, 2, 1.0 / 60.0, t);
    assert_eq!(eng.frame().confirm.w, 0.0);
    assert!(eng.frame().confirm.visual.is_none());
    assert_eq!(eng.frame().confirm.committed_idx, None);

    // 2. Opening a second modal (CriticalWarning) mid-dismiss-hold resets hold & committed_idx,
    //    and snaps focus_y + danger cleanly to the incoming modal's default targets.
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t);
    t = step_frames(&mut eng, 20, 1.0 / 60.0, t);
    eng.open_confirm(ConfirmKind::ClearPairings);
    t = step_frames(&mut eng, 45, 1.0 / 60.0, t);
    let tap_y2 = confirm_action_y(2, 1) + confirm_list_shift_y(eng.frame().confirm.focus_y);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 580.0,
            y: tap_y2,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 580.0,
            y: tap_y2,
        },
        t,
    );
    t = step_frames(&mut eng, 2, 1.0 / 60.0, t);
    assert!(eng.modals.is_dismiss_holding());
    assert_eq!(eng.frame().confirm.committed_idx, Some(1));

    let crit = ConfirmKind::CriticalWarning {
        id: WarningId::OilPressure,
    };
    eng.open_confirm(crit);
    assert_eq!(eng.frame().confirm.active, Some(crit));
    assert_eq!(eng.frame().confirm.committed_idx, None);
    assert!(!eng.modals.is_dismiss_holding());
    assert!((eng.frame().confirm.focus_y - confirm_action_y(2, 0)).abs() < 1e-4);
    assert_eq!(eng.frame().confirm.danger, crit.beam_danger_target(0));

    // Also verify opening a non-danger modal mid-hold resets danger cleanly to 0.0.
    eng.cancel_confirm();
    t = step_frames(&mut eng, 45, 1.0 / 60.0, t);
    eng.open_confirm(ConfirmKind::ClearPairings);
    t = step_frames(&mut eng, 45, 1.0 / 60.0, t);
    let tap_y3 = confirm_action_y(2, 1) + confirm_list_shift_y(eng.frame().confirm.focus_y);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 580.0,
            y: tap_y3,
        },
        t,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 580.0,
            y: tap_y3,
        },
        t,
    );
    t = step_frames(&mut eng, 3, 1.0 / 60.0, t);
    assert!(eng.frame().confirm.danger > 0.05);
    eng.open_confirm(ConfirmKind::RebootToStock);
    assert_eq!(eng.frame().confirm.active, Some(ConfirmKind::RebootToStock));
    assert_eq!(eng.frame().confirm.committed_idx, None);
    assert!(!eng.modals.is_dismiss_holding());
    assert_eq!(eng.frame().confirm.danger, 0.0);

    // 3. Programmatic modal close while a finger is held on a row consumes release cleanly
    //    without leaking a click into the background screen.
    eng.cancel_confirm();
    t = step_frames(&mut eng, 45, 1.0 / 60.0, t);
    eng.set_system_lifecycle(SystemLifecycleUiState::default());
    let bundle = UsbOsBundleUi::new("Greenlight", "2.2.0", "fp-unplug-mid-touch", true);
    eng.handle_input(KodoInput::UsbOsBundleChanged(Some(bundle)), t);
    t = step_frames(&mut eng, 25, 1.0 / 60.0, t);
    let screen_before = eng.frame().screen;
    let home_idx_before = eng.frame().home_idx;
    let _ = eng.drain_actions().count();
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 580.0,
            y: confirm_action_y(3, 2) + confirm_list_shift_y(eng.frame().confirm.focus_y),
        },
        t,
    );
    eng.handle_input(KodoInput::UsbOsBundleChanged(None), t + 0.01);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 680.0,
            y: 340.0,
        },
        t + 0.02,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 680.0,
            y: 340.0,
        },
        t + 0.03,
    );
    assert_eq!(eng.frame().screen, screen_before);
    assert_eq!(eng.frame().home_idx, home_idx_before);
    assert!(eng.drain_actions().next().is_none());
}
