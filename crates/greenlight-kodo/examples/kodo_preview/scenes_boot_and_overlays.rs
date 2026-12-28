//! Dual-Boot Lifecycle (38..48), Spatial-Split Overlays (91..96), and Boot Veil (97..101) scenes.

use greenlight_kodo::state::{
    AudioStream, ConfirmKind, HardKey, InterlockBlockReason, KodoEngine, KodoInput,
    LifecycleOpKind, LifecycleOpState, PairedDeviceUi, Screen, SettingCategoryId, StackStr,
    StorageMode, SystemLifecycleUiState, UsbKeyKind, UsbOsBundleUi, VehicleInterlockState,
    VerifiedUsbKeyUi,
};

use super::host::{PreviewHarness, step_settled};

fn make_p2b_eng(now_t: &mut f64) -> KodoEngine {
    let mut e = KodoEngine::new_live();
    e.set_paired_devices(&[PairedDeviceUi::new("Alex's iPhone", false, false)]);
    e.handle_input(
        KodoInput::ClockSync {
            hour_24: 10,
            minute: 14,
            date_label: StackStr::from_str_trunc("SUN · DEC 6"),
            clock_valid: true,
            outside_temp_f: Some(46),
        },
        *now_t,
    );
    e.set_system_telemetry(
        "Internal · Persistent",
        "v2.0.0 · i.MX6Q",
        "VIP SPI · Online",
        "Standby · MFi Ready",
    );
    step_settled(&mut e, 45, now_t);
    e
}

pub fn run_lifecycle_scenes(h: &mut PreviewHarness) -> Result<(), String> {
    let mut pt = 120.0f64;

    // 38. First-Boot Removable-USB Quiet Bottom Notice on Zero-SD Home
    let mut p2b = make_p2b_eng(&mut pt);
    let first_boot_state = SystemLifecycleUiState {
        storage_mode: StorageMode::InternalPersistent,
        sd_card_present: false,
        direct_ibc_installed: true,
        live_usb_try: false,
        first_boot_usb_notice: true,
        usb_key: None,
        op_state: LifecycleOpState::Idle,
        safety: VehicleInterlockState {
            parked: true,
            speed_kph_x10: 0,
            block: None,
        },
    };
    p2b.handle_input(KodoInput::SystemLifecycleUpdated(first_boot_state), pt);
    step_settled(&mut p2b, 20, &mut pt);
    h.shot("38-p2b-first-boot-usb-notice", &p2b)?;

    // 39. Optional-SD Maps Empty State
    p2b.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState {
            first_boot_usb_notice: false,
            ..first_boot_state
        }),
        pt,
    );
    p2b.handle_input(KodoInput::GoScreen(Screen::Maps), pt);
    step_settled(&mut p2b, 55, &mut pt);
    h.shot_map("39-p2b-maps-optional-sd-empty", &p2b, None)?;

    // 40. Settings -> System on Zero-SD Direct-IBC (Parked)
    let direct_usb_parked = SystemLifecycleUiState {
        storage_mode: StorageMode::InternalPersistent,
        sd_card_present: false,
        direct_ibc_installed: true,
        live_usb_try: false,
        first_boot_usb_notice: false,
        usb_key: Some(VerifiedUsbKeyUi::new(UsbKeyKind::Update, "v2.1", false)),
        op_state: LifecycleOpState::Idle,
        safety: VehicleInterlockState {
            parked: true,
            speed_kph_x10: 0,
            block: None,
        },
    };
    p2b.handle_input(KodoInput::GoScreen(Screen::Settings), pt);
    p2b.handle_input(KodoInput::SystemLifecycleUpdated(direct_usb_parked), pt);
    p2b.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::System),
        pt,
    );
    p2b.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), pt);
    for _ in 0..4 {
        p2b.handle_input(KodoInput::CommanderRotate(1), pt);
    }
    step_settled(&mut p2b, 45, &mut pt);
    h.shot("40-p2b-system-direct-ibc-parked", &p2b)?;

    // 41. Settings -> System Moving ("Park Required" @ 0.46 alpha + 3s bottom notice)
    p2b.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState {
            safety: VehicleInterlockState {
                parked: false,
                speed_kph_x10: 450,
                ..VehicleInterlockState::default()
            },
            ..direct_usb_parked
        }),
        pt,
    );
    p2b.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), pt);
    step_settled(&mut p2b, 30, &mut pt);
    h.shot("41-p2b-system-moving-park-required", &p2b)?;

    // Restore Parked for Confirm & Step-3 shots
    p2b.handle_input(KodoInput::SystemLifecycleUpdated(direct_usb_parked), pt);
    p2b.set_status_notice(None);

    // 42. One-Shot Reboot to Stock Mazda Confirm Overlay
    p2b.open_confirm(ConfirmKind::RebootToStock);
    step_settled(&mut p2b, 35, &mut pt);
    h.shot("42-p2b-confirm-reboot-stock", &p2b)?;

    // 43. Single-Screen USB Bundle Popup (Cancel [default] · Try · Install)
    p2b.open_confirm(ConfirmKind::UsbOsBundlePrompt {
        bundle: UsbOsBundleUi::new("Greenlight", "2.1.0", "preview-usb-bundle", true),
    });
    step_settled(&mut p2b, 35, &mut pt);
    h.shot("43-p2b-usb-bundle-prompt", &p2b)?;

    // 45. Restore Factory Step 3: Pure-Obsidian Progress Screen
    p2b.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState {
            op_state: LifecycleOpState::InProgress {
                op: LifecycleOpKind::Uninstall,
                progress_pct: None,
            },
            ..direct_usb_parked
        }),
        pt,
    );
    step_settled(&mut p2b, 20, &mut pt);
    h.shot("45-p2b-uninstall-step3-progress", &p2b)?;

    // 46. Parked Verified Ed25519 USB Key Auto-Prompt on Home ([Not Now] · Update)
    let mut usb_eng = make_p2b_eng(&mut pt);
    usb_eng.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState {
            storage_mode: StorageMode::InternalPersistent,
            sd_card_present: false,
            direct_ibc_installed: true,
            usb_key: Some(VerifiedUsbKeyUi::new(UsbKeyKind::Update, "v2.1", true)),
            op_state: LifecycleOpState::Idle,
            safety: VehicleInterlockState {
                parked: true,
                ..VehicleInterlockState::default()
            },
            ..SystemLifecycleUiState::default()
        }),
        pt,
    );
    step_settled(&mut usb_eng, 35, &mut pt);
    h.shot("46-p2b-usb-key-prompt-parked", &usb_eng)?;

    // 47. Step 3 Fail-Closed Cancel Screen
    p2b.handle_input(
        KodoInput::SystemLifecycleUpdated(SystemLifecycleUiState {
            op_state: LifecycleOpState::Failed {
                op: LifecycleOpKind::Uninstall,
                reason: Some(InterlockBlockReason::VehicleMoving),
                detail: StackStr::new(),
            },
            ..direct_usb_parked
        }),
        pt,
    );
    step_settled(&mut p2b, 20, &mut pt);
    h.shot("47-p2b-uninstall-step3-failed", &p2b)?;

    // 48. Settings -> System Top Rows with Verified Ed25519 USB Key
    p2b.handle_input(KodoInput::SystemLifecycleUpdated(direct_usb_parked), pt);
    for _ in 0..3 {
        p2b.handle_input(KodoInput::CommanderRotate(-1), pt);
    }
    step_settled(&mut p2b, 45, &mut pt);
    h.shot("48-p2b-system-usb-update-row", &p2b)?;
    Ok(())
}

pub fn run_b3_overlay_scenes(h: &mut PreviewHarness, day_maps_rgba: &[u8]) -> Result<(), String> {
    let mut b3_t = 700.0f64;
    let b3_bundle = UsbOsBundleUi::new("Greenlight", "2.1.0", "preview-b3-bundle", true);

    // 91. B3 USB Popup over bright Light CarPlay Maps
    let mut b3_cp = KodoEngine::new_live();
    b3_cp.handle_input(KodoInput::IlluminationChanged { day_mode: true }, b3_t);
    b3_cp.handle_input(KodoInput::CarPlayConnected(true), b3_t);
    b3_cp.handle_input(KodoInput::CarPlayVideoReady(true), b3_t);
    b3_cp.handle_input(KodoInput::GoScreen(Screen::CarPlay), b3_t);
    step_settled(&mut b3_cp, 40, &mut b3_t);
    h.renderer.upload_carplay_rgba(day_maps_rgba);
    h.render(&b3_cp);
    b3_cp.open_confirm(ConfirmKind::UsbOsBundlePrompt { bundle: b3_bundle });
    for _ in 0..40 {
        b3_t += 1.0 / 60.0;
        b3_cp.step(1.0 / 60.0, b3_t);
        h.render(&b3_cp);
    }
    h.shot("91-b3-usb-modal-carplay-day", &b3_cp)?;

    // 92. B3 USB Popup over Dark Home
    let mut b3_home = KodoEngine::new_live();
    b3_home.handle_input(
        KodoInput::ClockSync {
            hour_24: 10,
            minute: 14,
            date_label: StackStr::from_str_trunc("SUN · DEC 7"),
            clock_valid: true,
            outside_temp_f: Some(46),
        },
        b3_t,
    );
    h.renderer.reset_carplay_to_black();
    step_settled(&mut b3_home, 40, &mut b3_t);
    b3_home.open_confirm(ConfirmKind::UsbOsBundlePrompt { bundle: b3_bundle });
    step_settled(&mut b3_home, 40, &mut b3_t);
    h.shot("92-b3-usb-modal-home", &b3_home)?;

    // 93. B3 USB Popup (Try focused) over FM Radio atmosphere
    let mut b3_fm = KodoEngine::new_live();
    b3_fm.handle_input(KodoInput::GoScreen(Screen::Fm), b3_t);
    step_settled(&mut b3_fm, 40, &mut b3_t);
    b3_fm.open_confirm(ConfirmKind::UsbOsBundlePrompt { bundle: b3_bundle });
    b3_fm.handle_input(KodoInput::CommanderRotate(1), b3_t); // focus "Try"
    step_settled(&mut b3_fm, 40, &mut b3_t);
    h.shot("93-b3-usb-modal-fm-try", &b3_fm)?;

    // 94. B3 Destructive Confirm ("Clear Pairings?" -> "Clear All" focused)
    b3_cp.cancel_confirm();
    step_settled(&mut b3_cp, 30, &mut b3_t);
    h.renderer.upload_carplay_rgba(day_maps_rgba);
    h.render(&b3_cp);
    b3_cp.open_confirm(ConfirmKind::ClearPairings);
    b3_cp.handle_input(KodoInput::CommanderRotate(1), b3_t);
    for _ in 0..40 {
        b3_t += 1.0 / 60.0;
        b3_cp.step(1.0 / 60.0, b3_t);
        h.render(&b3_cp);
    }
    h.shot("94-b3-confirm-clear-pairings-danger", &b3_cp)?;

    // 95. B3 6-Digit SSP Pairing Confirm over Light CarPlay
    b3_cp.cancel_confirm();
    step_settled(&mut b3_cp, 30, &mut b3_t);
    h.renderer.upload_carplay_rgba(day_maps_rgba);
    h.render(&b3_cp);
    b3_cp.handle_input(
        KodoInput::SspConfirmRequest {
            passkey: 482_910,
            device_name: StackStr::from_str_trunc("Alex's iPhone"),
        },
        b3_t,
    );
    for _ in 0..40 {
        b3_t += 1.0 / 60.0;
        b3_cp.step(1.0 / 60.0, b3_t);
        h.render(&b3_cp);
    }
    h.shot("95-b3-ssp-confirm-carplay-day", &b3_cp)?;

    // 96. B3 Return to Mazda Connect Confirm
    let mut b3_try = KodoEngine::new_live();
    b3_try.set_live_usb_try(true);
    step_settled(&mut b3_try, 25, &mut b3_t);
    b3_try.open_confirm(ConfirmKind::RebootToStock);
    b3_try.handle_input(KodoInput::CommanderRotate(1), b3_t);
    step_settled(&mut b3_try, 40, &mut b3_t);
    h.shot("96-b3-confirm-return-mazda-connect", &b3_try)?;
    Ok(())
}

pub fn run_boot_veil_scenes(h: &mut PreviewHarness, day_maps_rgba: &[u8]) -> Result<(), String> {
    let mut bv_t = 800.0f64;
    let mut bv = KodoEngine::new_live();
    bv.handle_input(
        KodoInput::ClockSync {
            hour_24: 9,
            minute: 41,
            date_label: StackStr::from_str_trunc("SAT · DEC 19"),
            clock_valid: true,
            outside_temp_f: Some(68),
        },
        bv_t,
    );
    bv.set_paired_devices(&[PairedDeviceUi::new("Alexander’s iPhone", false, true)]);
    assert!(
        bv.try_arm_boot_veil(),
        "Boot Veil must arm with paired phone"
    );

    // 97. Boot Veil at t = 0.30 s
    for _ in 0..18 {
        bv_t += 1.0 / 60.0;
        bv.step(1.0 / 60.0, bv_t);
        h.render(&bv);
    }
    h.shot("97-boot-veil-t03", &bv)?;

    // 98. Boot Veil at t = 2.00 s
    for _ in 0..102 {
        bv_t += 1.0 / 60.0;
        bv.step(1.0 / 60.0, bv_t);
        h.render(&bv);
    }
    h.shot("98-boot-veil-t20", &bv)?;

    // 99. Volume HUD rendered directly over Boot Veil without disarming auto-launch
    let mut bv_vol = KodoEngine::new_live();
    bv_vol.set_paired_devices(&[PairedDeviceUi::new("Alexander’s iPhone", false, true)]);
    assert!(bv_vol.try_arm_boot_veil());
    for _ in 0..120 {
        bv_t += 1.0 / 60.0;
        bv_vol.step(1.0 / 60.0, bv_t);
        h.render(&bv_vol);
    }
    bv_vol.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 28,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        bv_t,
    );
    for _ in 0..24 {
        bv_t += 1.0 / 60.0;
        bv_vol.step(1.0 / 60.0, bv_t);
        h.render(&bv_vol);
    }
    h.shot("99-boot-veil-volume", &bv_vol)?;

    // 100. Boot Veil -> CarPlay mid-transition
    let mut bv_cp = KodoEngine::new_live();
    bv_cp.set_paired_devices(&[PairedDeviceUi::new("Alexander’s iPhone", false, true)]);
    assert!(bv_cp.try_arm_boot_veil());
    for _ in 0..120 {
        bv_t += 1.0 / 60.0;
        bv_cp.step(1.0 / 60.0, bv_t);
        h.render(&bv_cp);
    }
    h.renderer.upload_carplay_rgba(day_maps_rgba);
    bv_cp.handle_input(KodoInput::CarPlayConnected(true), bv_t);
    bv_cp.handle_input(KodoInput::CarPlayVideoReady(true), bv_t);
    for _ in 0..3 {
        bv_t += 1.0 / 60.0;
        bv_cp.step(1.0 / 60.0, bv_t);
        h.render(&bv_cp);
    }
    h.shot("100-boot-veil-to-carplay", &bv_cp)?;

    // 101. Boot Veil -> Home mid-bloom
    let mut bv_home = KodoEngine::new_live();
    bv_home.handle_input(
        KodoInput::ClockSync {
            hour_24: 9,
            minute: 41,
            date_label: StackStr::from_str_trunc("SAT · DEC 19"),
            clock_valid: true,
            outside_temp_f: Some(68),
        },
        bv_t,
    );
    bv_home.set_paired_devices(&[PairedDeviceUi::new("Alexander’s iPhone", false, true)]);
    assert!(bv_home.try_arm_boot_veil());
    h.renderer.reset_carplay_to_black();
    for _ in 0..120 {
        bv_t += 1.0 / 60.0;
        bv_home.step(1.0 / 60.0, bv_t);
        h.render(&bv_home);
    }
    bv_home.handle_input(KodoInput::CommanderRotate(1), bv_t);
    for _ in 0..3 {
        bv_t += 1.0 / 60.0;
        bv_home.step(1.0 / 60.0, bv_t);
        h.render(&bv_home);
    }
    h.shot("101-boot-veil-to-home", &bv_home)?;
    Ok(())
}
