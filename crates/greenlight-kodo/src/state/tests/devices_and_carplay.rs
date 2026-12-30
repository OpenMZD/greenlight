use super::*;

#[test]
fn non_hijacking_carplay_auto_launch_v1_3() {
    // Case 1: Fresh boot on Home stop 0, user hasn't navigated away -> auto-enters CarPlay!
    let mut eng = wake_engine();
    eng.handle_input(KodoInput::CarPlayConnected(false), 1.5);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, 0);

    eng.handle_input(KodoInput::CarPlayConnected(true), 2.0);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(eng.drain_actions().any(|a| a
        == KodoAction::FocusCarPlay {
            deep_link_maps: false
        }));

    // Case 2: User navigated to FM Radio before CarPlay connects -> NO hijack, triggers cp_wave = -0.18 shimmer!
    let mut eng2 = wake_engine();
    eng2.handle_input(KodoInput::CarPlayConnected(false), 1.5);
    eng2.handle_input(KodoInput::CommanderRotate(1), 1.6); // Stop 1 (FM)
    eng2.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), 1.7); // Enter FM
    assert_eq!(eng2.frame().screen, Screen::Fm);
    let _ = eng2.drain_actions().count();

    eng2.handle_input(KodoInput::CarPlayConnected(true), 2.0);
    assert_eq!(eng2.frame().screen, Screen::Fm); // Did NOT hijack!
    assert!((eng2.frame().cp_wave - (-0.18)).abs() < 1e-5);
    assert!(eng2.drain_actions().next().is_none());

    // Shimmer advances across horizon on subsequent step() ticks
    step_frames(&mut eng2, 30, 1.0 / 60.0, 2.0);
    assert!(eng2.frame().cp_wave > 0.35);

    // Case 3: User rotated away from stop 0 and returned to stop 0 -> STILL no hijack!
    let mut eng3 = wake_engine();
    eng3.handle_input(KodoInput::CarPlayConnected(false), 1.5);
    eng3.handle_input(KodoInput::CommanderRotate(1), 1.6);
    eng3.handle_input(KodoInput::CommanderRotate(-1), 1.7);
    assert_eq!(eng3.frame().screen, Screen::Home);
    assert_eq!(eng3.frame().home_idx, 0);

    eng3.handle_input(KodoInput::CarPlayConnected(true), 2.0);
    assert_eq!(eng3.frame().screen, Screen::Home); // Did NOT hijack!
    assert!((eng3.frame().cp_wave - (-0.18)).abs() < 1e-5);
}

#[test]
fn carplay_disconnect_during_reverse_restores_home_safely() {
    let mut eng = wake_engine();
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), 2.0);
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, 2.05);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().prev_screen, Screen::CarPlay);

    // CarPlay disconnects while reversing
    eng.handle_input(KodoInput::CarPlayConnected(false), 2.10);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().prev_screen, Screen::Home);

    // Exiting reverse lands safely on Home Stop 0 instead of dead CarPlay
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, 2.20);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert_eq!(eng.frame().home_idx, 0);
}

#[test]
fn mid_call_top_center_timer_tap_on_z2_jumps_to_carplay() {
    let mut eng = wake_engine();

    // Without active call: tapping (400, 34) on Settings or FM does NOT jump to CarPlay
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), 2.0);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 34.0,
        },
        2.02,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 34.0,
        },
        2.05,
    );
    assert_eq!(eng.frame().screen, Screen::Settings);

    // Start active Phone call -> active_call_secs becomes Some
    eng.handle_input(
        KodoInput::ActiveAudioStreamChanged(AudioStream::Phone),
        2.10,
    );
    assert_eq!(eng.frame().volume.active_call_secs, Some(0));

    // Tapping inside top-center 140x64 zone (330..=470, 0..=64) on Settings jumps straight to CarPlay
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 330.0,
            y: 64.0,
        },
        2.12,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 330.0,
            y: 64.0,
        },
        2.15,
    );
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    // Same on FM/USB (Z=2)
    eng.handle_input(KodoInput::GoScreen(Screen::Fm), 2.20);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 470.0,
            y: 0.0,
        },
        2.22,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 470.0,
            y: 0.0,
        },
        2.25,
    );
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    // When carplay_live is false, tapping mid-call timer on FM does NOT enter CarPlay
    eng.handle_input(KodoInput::GoScreen(Screen::Fm), 2.30);
    eng.handle_input(KodoInput::CarPlayConnected(false), 2.32);
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 34.0,
        },
        2.34,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 34.0,
        },
        2.36,
    );
    assert_eq!(eng.frame().screen, Screen::Fm);
}

fn assert_issue28_ssp_and_reverse(eng: &mut KodoEngine, mut t: f64) -> f64 {
    // Pushing CarPlay on Home Stop 0 with 0 phones NEVER silently no-ops -> blooms In-Place Pairing Horizon!
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert!(eng.frame().pairing.horizon.is_device_horizon_open());
    assert!(eng.frame().pairing.horizon.is_pairing_open());
    assert!(eng.frame().pairing.session.is_active());
    assert!(eng.drain_actions().any(|a| a == KodoAction::StartBtPairing));

    // Incoming 6-digit SSP numeric comparison opens Zero-Box Confirm with default focus Right ("Pair")
    eng.handle_input(
        KodoInput::SspConfirmRequest {
            device_name: StackStr::from_str_trunc("Sarah's iPhone"),
            passkey: 482_910,
        },
        t + 0.1,
    );
    assert_eq!(
        eng.frame().confirm.active,
        Some(ConfirmKind::SspPasskey {
            passkey: 482_910,
            device_name: StackStr::from_str_trunc("Sarah's iPhone"),
        })
    );
    assert!(
        eng.frame().confirm.focus_right,
        "SSP must default focus to Pair"
    );

    // FMVSS 111: Hardware Reverse preempts SSP overlay in 0 ms!
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.2);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().reverse.w, 1.0);
    assert_eq!(eng.frame().confirm.active, None);
    assert_eq!(eng.frame().confirm.w, 0.0);

    // Exiting Reverse restores Pairing Horizon + SSP cleanly; CommanderPush accepts Pair
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.3);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert!(eng.frame().pairing.horizon.is_pairing_open());
    assert!(eng.frame().confirm.active.is_some());
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.4);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::RespondSspConfirm { accepted: true })
    );
    assert!(eng.frame().confirm.active.is_none());

    // 120 s timed discoverability auto-expires to CancelBtPairing (WL1285Q coex #11!)
    eng.set_pairing_state(true, 0.15, false, "Mazda Greenlight");
    let _ = eng.drain_actions().count();
    t = step_frames(eng, 20, 1.0 / 60.0, t + 0.5);
    assert!(!eng.frame().pairing.session.is_active());
    assert!(eng.frame().pairing.session.is_expired());
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::CancelBtPairing { expired: true })
    );
    t
}

#[test]
fn issue_28_standby_modes_120s_expiry_ssp_confirm_and_0ms_reverse_preemption() {
    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 75, 1.0 / 60.0, 0.0);
    let _ = eng.drain_actions().count();

    // Cold live boot: 0 paired phones, honest NoDevicesPaired, clock_valid=false, no steering/cam lock
    assert_eq!(
        eng.frame().carplay.status,
        CarPlayLinkStatus::NoDevicesPaired
    );
    assert!(!eng.frame().clock.valid);
    assert!(!eng.frame().reverse.has_live_steering);
    assert!(!eng.frame().reverse.camera.is_live());
    assert!(eng.usb_tracks().is_empty());
    assert_eq!(eng.frame().audio.usb_drive_state, UsbDriveState::Unplugged);

    t = assert_issue28_ssp_and_reverse(&mut eng, t);

    // Exit Pairing Horizon -> Home Stop 0 with 2 paired phones transitions Connecting -> WaitingForPhone after 15 s
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t);
    assert!(!eng.frame().pairing.horizon.is_pairing_open());
    assert!(!eng.frame().pairing.horizon.is_device_horizon_open());
    eng.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", false, false),
        PairedDeviceUi::new("Sarah's iPhone", false, false),
    ]);
    assert_eq!(eng.frame().carplay.status, CarPlayLinkStatus::Connecting);
    assert_eq!(eng.frame().carplay.device_name, "Alex's iPhone");
    t = step_frames(&mut eng, 960, 1.0 / 60.0, t);
    assert_eq!(
        eng.frame().carplay.status,
        CarPlayLinkStatus::WaitingForPhone
    );

    // Pushing Home Stop 0 when disconnected IMMEDIATELY connects the primary phone directly
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert!(!eng.frame().pairing.horizon.is_device_horizon_open());
    assert!(eng.paired_devices()[0].connecting);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::ConnectPairedDevice(0))
    );

    // CarPlay connecting arms pending foreground while waiting on first IDR, then sweeps into CarPlay
    eng.handle_input(KodoInput::CarPlayConnected(true), t + 0.1);
    assert!(eng.is_pending_carplay_foreground());
    assert_eq!(eng.frame().screen, Screen::Home);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t + 0.15);
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    // Mode 3: CarPlay fault displays amber Fault status and RetryCarPlay action
    eng.handle_input(KodoInput::CarPlayConnected(false), t + 0.2);
    eng.handle_input(
        KodoInput::CarPlayFault(Some(StackStr::from_str_trunc("MFi Auth Chip Fault"))),
        t + 0.25,
    );
    assert_eq!(eng.frame().carplay.status, CarPlayLinkStatus::Fault);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.3);
    assert_eq!(eng.frame().screen, Screen::CarPlayStandby);
    assert_eq!(eng.frame().pairing.standby_mode, StandbyMode::Fault);
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.35);
    assert!(eng.drain_actions().any(|a| a == KodoAction::RetryCarPlay));
}

fn assert_drive8_spatial_horizon(eng: &mut KodoEngine, t: f64) {
    // 1. Clean collapse for <2 phones:
    assert!(!eng.frame().pairing.can_down_bump_devices);
    assert!(eng.frame().boot_auto_launch_armed);
    eng.set_paired_devices(&[PairedDeviceUi::new("Alex's iPhone", false, false)]);
    assert!(!eng.frame().pairing.can_down_bump_devices);
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t + 0.02);
    assert!(
        !eng.frame().pairing.horizon.is_device_horizon_open(),
        "1 paired phone MUST keep Down-Bump cleanly collapsed!"
    );

    // 2. 2+ paired phones (with Alex's iPhone live on CarPlay): can_down_bump_devices == true!
    eng.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", true, false),
        PairedDeviceUi::new("Sarah's iPhone", false, false),
    ]);
    eng.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("Alex's iPhone")),
        t + 0.025,
    );
    eng.disarm_boot_auto_launch();
    eng.handle_input(KodoInput::CarPlayConnected(true), t + 0.03);
    assert!(eng.frame().pairing.can_down_bump_devices);

    // Down-Bump on Home Stop 0 drops smoothly into Spatial Device Horizon & disarms boot auto-launch latch!
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t + 0.04);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert!(eng.frame().pairing.horizon.is_device_horizon_open());
    assert!(!eng.frame().pairing.horizon.is_pairing_open());
    assert!(!eng.frame().boot_auto_launch_armed);
    assert_eq!(eng.frame().pairing.dev_idx, 0);

    // Rotate across [Phone 0, Phone 1, Pair Phone]
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.06);
    assert_eq!(eng.frame().pairing.dev_idx, 1);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.08);
    assert_eq!(eng.frame().pairing.dev_idx, 2);

    // Pushing "Pair Phone" blooms full Bluetooth Pairing RIGHT IN PLACE on the exact same Horizon!
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.10);
    assert!(eng.frame().pairing.horizon.is_pairing_open());
    assert!(eng.frame().pairing.session.is_active());
    assert!(eng.drain_actions().any(|a| a == KodoAction::StartBtPairing));

    // Pushing "Stop" stops BT pairing and unfolds cleanly back to Spatial Device Horizon!
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.12);
    assert!(!eng.frame().pairing.horizon.is_pairing_open());
    assert!(eng.frame().pairing.horizon.is_device_horizon_open());
    assert!(!eng.frame().pairing.session.is_active());
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::CancelBtPairing { expired: false })
    );

    // 1-step seamless switch & 1-push Cancel while connecting on Spatial Device Horizon!
    eng.handle_input(KodoInput::CommanderRotate(-1), t + 0.14);
    assert_eq!(eng.frame().pairing.dev_idx, 1);
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.16);
    assert!(eng.paired_devices()[1].connecting);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::ConnectPairedDevice(1))
    );
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.18);
    assert!(!eng.paired_devices()[1].connecting);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::CancelBtConnect)
    );

    // Up-Bump & touch parity
    eng.handle_input(KodoInput::KeyPress(HardKey::Up), t + 0.20);
    assert!(!eng.frame().pairing.horizon.is_device_horizon_open());
    tap_at(eng, 400.0, 350.0, t + 0.22, t + 0.24);
    assert!(eng.frame().pairing.horizon.is_device_horizon_open());
    tap_at(eng, 400.0, 36.0, t + 0.26, t + 0.28);
    assert!(!eng.frame().pairing.horizon.is_device_horizon_open());
}

fn assert_drive8_inline_phones(eng: &mut KodoEngine, t: f64) {
    // 3. Settings -> Phones Zero-CRUD Inline Expansion (ZERO modals, ZERO hold-to-forget!):
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t + 0.30);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::CarPlay),
        t + 0.32,
    );
    let phones_cat = &eng.settings_cats()[eng.frame().set_cat_idx];
    assert_eq!(phones_cat.name, "Phones");
    assert_eq!(
        phones_cat.rows[CARPLAY_ROW_PAIR_NEW].label_str(),
        "Pair New Phone"
    );
    assert_eq!(
        phones_cat.rows[CARPLAY_PAIRED_START].label_str(),
        "Alex's iPhone"
    );

    // Down-Bump enters Pane row 0 -> Rotate to Phone 0 (Connected) -> Push expands INLINE!
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t + 0.34);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.36);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.38);
    assert_eq!(eng.frame().expanded_phone_idx, Some(0));
    assert_eq!(eng.frame().phone_inline_action, 0);
    assert!(eng.frame().confirm.active.is_none());

    // Push Disconnect (action 0) -> emits DisconnectPairedDevice (preserves bond!) & collapses!
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.40);
    assert_eq!(eng.frame().expanded_phone_idx, None);
    assert_eq!(eng.paired_devices().len(), 2);
    assert!(!eng.paired_devices()[0].connected);
    assert!(eng.drain_actions().any(|a| a
        == KodoAction::DisconnectPairedDevice {
            index: 0,
            name: StackStr::from_str_trunc("Alex's iPhone"),
        }));
    eng.handle_input(KodoInput::CarPlayConnected(false), t + 0.405);
    assert_eq!(
        eng.frame().carplay.status,
        CarPlayLinkStatus::WaitingForPhone,
        "explicit Disconnect + same-frame CarPlayConnected(false) must settle calmly to WaitingForPhone/Paired"
    );

    // Async paired-device list reorder keeps BOTH expanded_phone_idx AND set_row_idx aligned!
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.41);
    assert_eq!(eng.frame().expanded_phone_idx, Some(0));
    assert_eq!(eng.frame().set_row_idx, CARPLAY_PAIRED_START);
    eng.set_paired_devices(&[
        PairedDeviceUi::new("Sarah's iPhone", false, false),
        PairedDeviceUi::new("Alex's iPhone", false, false),
    ]);
    assert_eq!(eng.frame().expanded_phone_idx, Some(1));
    assert_eq!(eng.frame().set_row_idx, CARPLAY_PAIRED_START + 1);
    eng.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", false, false),
        PairedDeviceUi::new("Sarah's iPhone", false, false),
    ]);
    assert_eq!(eng.frame().expanded_phone_idx, Some(0));
    assert_eq!(eng.frame().set_row_idx, CARPLAY_PAIRED_START);
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.415);
    assert_eq!(eng.frame().expanded_phone_idx, None);

    // Expand Phone 0 again -> Rotate to Right (1 = Forget) -> Instant 1-push Forget (ZERO modal!)
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.42);
    assert_eq!(eng.frame().expanded_phone_idx, Some(0));
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.44);
    assert_eq!(eng.frame().phone_inline_action, 1);
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.46);
    assert!(
        eng.frame().confirm.active.is_none(),
        "Forget MUST be instant 1-push with ZERO modal!"
    );
    assert_eq!(eng.frame().expanded_phone_idx, None);
    assert_eq!(eng.paired_devices().len(), 1);
    assert_eq!(eng.paired_devices()[0].name.as_str(), "Sarah's iPhone");
    assert!(eng.drain_actions().any(|a| a
        == KodoAction::ForgetPairedDevice {
            index: 0,
            name: StackStr::from_str_trunc("Alex's iPhone"),
        }));
}

fn assert_drive8_pair_reverse_and_boot_latch(eng: &mut KodoEngine, t: f64) {
    // 4. "Pair New Phone" in Settings -> Phones blooms Pairing Horizon & returns cleanly on Back!
    eng.handle_input(KodoInput::CommanderRotate(-1), t + 0.48);
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.50);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert!(eng.frame().pairing.horizon.is_pairing_open());
    assert!(eng.frame().pairing.session.is_active());
    assert!(eng.drain_actions().any(|a| a == KodoAction::StartBtPairing));
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::Back), t + 0.52);
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert!(!eng.frame().pairing.horizon.is_pairing_open());
    assert!(!eng.frame().pairing.session.is_active());
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::CancelBtPairing { expired: false })
    );

    // 5. FMVSS 111 0 ms Reverse preemption collapses expanded inline phone row unconditionally!
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.54);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.56);
    assert_eq!(eng.frame().expanded_phone_idx, Some(0));
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t + 0.58);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert_eq!(eng.frame().expanded_phone_idx, None);
    assert_eq!(eng.frame().phone_expand_s, 0.0);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.60);
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert_eq!(eng.frame().expanded_phone_idx, None);

    // 6. Boot auto-launch latch verification
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t + 0.62);
    eng.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", false, false),
        PairedDeviceUi::new("Sarah's iPhone", false, false),
    ]);
    eng.handle_input(KodoInput::CarPlayConnected(true), t + 0.64);
    assert_eq!(
        eng.frame().screen,
        Screen::Home,
        "Disarmed boot auto-launch latch MUST NOT hijack Home on background connect!"
    );
    eng.handle_input(KodoInput::CarPlayConnected(false), t + 0.66);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.68);
    eng.handle_input(KodoInput::CarPlayConnected(true), t + 0.70);
    assert!(
        eng.is_pending_carplay_foreground(),
        "Explicitly pushing a phone to connect must arm pending foreground until first IDR"
    );
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t + 0.72);
    assert_eq!(
        eng.frame().screen,
        Screen::CarPlay,
        "Explicitly pushing a phone to connect MUST open live CarPlay once first IDR arrives!"
    );
    let _ = step_frames(eng, 2, 1.0 / 60.0, t + 0.70);
}

#[test]
fn drive8_zero_crud_spatial_down_bump_boot_latch_and_settings_inline_phones() {
    let mut eng = KodoEngine::new_live();
    let t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);
    assert_drive8_spatial_horizon(&mut eng, t);
    assert_drive8_inline_phones(&mut eng, t);
    assert_drive8_pair_reverse_and_boot_latch(&mut eng, t);
}

#[test]
fn v1_silicon_p1_active_bt_pairing_never_auto_cancels_on_bouncing_carplay_connect() {
    let mut eng = KodoEngine::new_live();
    eng.set_paired_devices(&[PairedDeviceUi::new("Driver iPhone", false, false)]);
    let t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);

    // Enter Pairing Horizon (triggers StartBtPairing, pairing_active = true)
    eng.start_pairing_horizon(Screen::Home, false);
    eng.step(1.0 / 60.0, t + 1.0 / 60.0);
    assert!(eng.frame().pairing.horizon.is_pairing_open());
    assert!(eng.frame().pairing.session.is_active());
    assert!(eng.drain_actions().any(|a| a == KodoAction::StartBtPairing));

    // Simulate an already-paired phone bouncing back CarPlay while BT pairing is active:
    // MUST NOT cancel pairing, MUST NOT emit CancelBtPairing, MUST NOT hijack to Screen::CarPlay!
    eng.handle_input(KodoInput::CarPlayConnected(true), t + 1.9);
    let actions: Vec<KodoAction> = eng.drain_actions().collect();
    assert!(
        eng.frame().pairing.session.is_active(),
        "bouncing CarPlay reconnect MUST NOT cancel active BT pairing"
    );
    assert!(eng.frame().pairing.horizon.is_pairing_open());
    assert_ne!(eng.frame().screen, Screen::CarPlay);
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, KodoAction::CancelBtPairing { .. })),
        "unexpected CancelBtPairing emitted on CarPlay bounce: {actions:?}"
    );

    // Once a brand-new phone finishes pairing (discoverable -> false while still on Pairing Horizon),
    // its CarPlay connection launches seamlessly into Screen::CarPlay once first IDR binds!
    eng.handle_input(KodoInput::CarPlayConnected(false), t + 2.0);
    eng.set_pairing_state(false, 0.0, false, "Mazda Greenlight");
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::CarPlayConnected(true), t + 2.5);
    assert!(eng.is_pending_carplay_foreground());
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t + 2.55);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(!eng.frame().pairing.horizon.is_pairing_open());
}

#[test]
fn new_bt_device_paired_exits_pairing_ui_and_arms_instant_carplay_launch() {
    // 1. In-Place Home Pairing Horizon: brand-new phone paired closes horizon cleanly (zero
    //    duplicate CancelBtPairing action) and arms instant CarPlay foreground launch!
    let mut eng = KodoEngine::new_live();
    let mut t = 0.0;
    t = step_frames(&mut eng, 60, 1.0 / 60.0, t);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert!(eng.frame().pairing.horizon.is_pairing_open());
    assert!(eng.frame().pairing.session.is_active());
    let _ = eng.drain_actions().count();

    eng.set_paired_devices(&[PairedDeviceUi::new("New iPhone", false, true)]);
    eng.on_new_bt_device_paired();
    assert!(!eng.frame().pairing.session.is_active());
    assert!(!eng.frame().pairing.session.is_expired());
    assert!(!eng.frame().pairing.horizon.is_pairing_open());
    assert!(!eng.frame().pairing.horizon.is_device_horizon_open());
    assert_eq!(eng.frame().screen, Screen::Home);
    assert!(
        eng.drain_actions().next().is_none(),
        "on_new_bt_device_paired must not emit a duplicate CancelBtPairing action"
    );

    // Arriving CarPlay session holds crisp until first IDR, then sweeps into foreground!
    eng.handle_input(KodoInput::CarPlayConnected(true), t + 0.5);
    assert!(eng.is_pending_carplay_foreground());
    assert_eq!(eng.frame().screen, Screen::Home);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t + 0.6);
    assert_eq!(eng.frame().screen, Screen::CarPlay);

    // 2. CarPlayStandby::Pairing: switches cleanly to StandbyMode::DeviceList without interrupting Reverse.
    let mut standby = KodoEngine::new_live();
    standby.handle_input(KodoInput::GoScreen(Screen::CarPlayStandby), 0.1);
    standby.set_pairing_state(true, 110.0, false, "Mazda Greenlight");
    assert_eq!(standby.frame().pairing.standby_mode, StandbyMode::Pairing);
    standby.handle_input(KodoInput::ReverseChanged { engaged: true }, 0.2);
    assert_eq!(standby.frame().screen, Screen::Reverse);
    standby.set_paired_devices(&[PairedDeviceUi::new("Passenger iPhone", false, true)]);
    standby.on_new_bt_device_paired();
    assert_eq!(standby.frame().screen, Screen::Reverse);
    assert!(!standby.frame().pairing.session.is_active());
    standby.handle_input(KodoInput::ReverseChanged { engaged: false }, 0.3);
    assert_eq!(standby.frame().screen, Screen::CarPlayStandby);
    assert_eq!(
        standby.frame().pairing.standby_mode,
        StandbyMode::DeviceList
    );
}

#[test]
fn two_phone_hotswap_shows_connected_phone_a_and_connecting_phone_b_simultaneously() {
    let mut eng = KodoEngine::new_live();
    let t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);

    // Phone A holds live Wireless CarPlay (iOS DISABLE_BLUETOOTH dropped its BT ACL),
    // while driver initiates hot-swap to Phone B (connecting = true).
    eng.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("Phone A")),
        t,
    );
    eng.handle_input(KodoInput::CarPlayConnected(true), t + 0.02);
    eng.set_paired_devices(&[
        PairedDeviceUi::new("Phone A", false, false),
        PairedDeviceUi::new("Phone B", false, true),
    ]);

    assert!(eng.is_device_carplay_connected(0));
    assert!(!eng.is_device_carplay_connecting(0));
    assert!(!eng.is_device_carplay_connected(1));
    assert!(
        eng.is_device_carplay_connecting(1),
        "2-phone hot-swap must keep Phone B in Connecting… state while Phone A is still live"
    );

    let cp_idx = eng.category_index(SettingCategoryId::CarPlay).unwrap();
    let rows = &eng.settings_cats()[cp_idx].rows;
    assert!(matches!(
        rows[CARPLAY_PAIRED_START].kind,
        SettingKind::Action { hint, .. } if hint.as_str() == "Connected  ›"
    ));
    assert!(matches!(
        rows[CARPLAY_PAIRED_START + 1].kind,
        SettingKind::Action { hint, .. } if hint.as_str() == "Connecting…"
    ));

    // A stray raw BlueZ ACL on Phone B (connected=true, connecting=false) while Phone A is live
    // CarPlay MUST NOT falsely label Phone B as Connecting… or Connected!
    eng.set_paired_devices(&[
        PairedDeviceUi::new("Phone A", false, false),
        PairedDeviceUi::new("Phone B", true, false),
    ]);
    assert!(eng.is_device_carplay_connected(0));
    assert!(!eng.is_device_carplay_connected(1));
    assert!(!eng.is_device_carplay_connecting(1));
}

#[test]
fn walkup4_bt_handoff_10s_hold_prevents_strobe_and_settings_inline_cancel_vs_disconnect() {
    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 20, 1.0 / 60.0, 0.0);

    // 1. Raw BlueZ ACL up while !carplay_live: Settings -> Phones inline action 0 MUST emit
    //    CancelBtConnect (NEVER DisconnectPairedDevice, which would arm indefinite suppression!).
    eng.set_paired_devices(&[PairedDeviceUi::new("Alex's iPhone", true, false)]);
    assert!(!eng.is_device_carplay_connected(0));
    assert!(eng.is_device_carplay_connecting(0));
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::CarPlay),
        t + 0.01,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t + 0.02); // Rail -> Pane row 0 (Pair New)
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.03); // Phone 0
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.04); // Expand inline
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.05); // Action 0 = Cancel Connection
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::CancelBtConnect],
        "pre-CarPlay BT ACL inline action 0 must cancel connecting, never disconnect!"
    );
    assert!(!eng.is_device_carplay_connecting(0));

    // 2. Explicit Connect -> arms 10 s connecting_hold; subsequent idle BT event (connected=false,
    //    connecting=false) MUST stay Connecting without strobing back to Paired!
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.06); // Re-expand
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.07); // Action 0 = Connect
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::ConnectPairedDevice(0)]
    );
    assert!(eng.is_device_carplay_connecting(0));
    eng.set_paired_devices(&[PairedDeviceUi::new("Alex's iPhone", false, false)]);
    assert!(
        eng.is_device_carplay_connecting(0),
        "10 s handoff hold must survive BT snapshot without strobing back to Paired"
    );

    // Cancel during handoff hold clears hold immediately and emits CancelBtConnect!
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.08);
    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.09);
    assert_eq!(
        eng.drain_actions().collect::<Vec<_>>(),
        vec![KodoAction::CancelBtConnect]
    );
    assert!(!eng.is_device_carplay_connecting(0));

    // 3. Automatic BT ACL connected -> disconnected drop while !carplay_live (iOS Wi-Fi handoff)
    //    arms 10 s handoff hold, stays steady across 9 s, and expires calmly to Paired after 10 s!
    eng.set_paired_devices(&[PairedDeviceUi::new("Alex's iPhone", true, false)]);
    assert!(eng.is_device_carplay_connecting(0));
    eng.set_paired_devices(&[PairedDeviceUi::new("Alex's iPhone", false, false)]);
    assert!(
        eng.is_device_carplay_connecting(0),
        "BT ACL drop during Wi-Fi handoff must arm 10 s hold (0 strobe)"
    );
    t = step_frames(&mut eng, 540, 1.0 / 60.0, t + 0.10); // +9.0 s
    assert!(
        eng.is_device_carplay_connecting(0),
        "handoff hold must remain active at 9.0 s"
    );
    t = step_frames(&mut eng, 70, 1.0 / 60.0, t); // +1.17 s -> past 10.0 s
    assert!(
        !eng.is_device_carplay_connecting(0),
        "handoff hold must settle calmly back to Paired after 10.0 s timeout"
    );

    // 4. CarPlayFault immediately clears an active handoff hold!
    eng.set_paired_devices(&[PairedDeviceUi::new("Alex's iPhone", true, false)]);
    eng.set_paired_devices(&[PairedDeviceUi::new("Alex's iPhone", false, false)]);
    assert!(eng.is_device_carplay_connecting(0));
    eng.handle_input(
        KodoInput::CarPlayFault(Some(StackStr::from_str_trunc("Wi-Fi Fault"))),
        t + 0.02,
    );
    assert!(!eng.is_device_carplay_connecting(0));

    // 5. P1-2 Fail-Loudly: Bluetooth pairing failure (`CarPlayFault(Some(...))`) while on the
    //    in-place Pairing Horizon MUST exit Pairing Horizon cleanly back to Home Stop 0 so the
    //    amber "CarPlay Unavailable" + fault banner surfaces loudly (and never interrupts Reverse!).
    let mut fail_eng = KodoEngine::new_live();
    let mut ft = step_frames(&mut fail_eng, 30, 1.0 / 60.0, 0.0);
    fail_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), ft); // 0 phones -> Pairing Horizon
    assert!(fail_eng.frame().pairing.horizon.is_pairing_open());
    assert!(fail_eng.frame().pairing.session.is_active());

    fail_eng.handle_input(
        KodoInput::CarPlayFault(Some(StackStr::from_str_trunc(
            "Bluetooth adapter unavailable",
        ))),
        ft + 0.1,
    );
    ft = step_frames(&mut fail_eng, 40, 1.0 / 60.0, ft + 0.1);
    assert!(
        !fail_eng.frame().pairing.horizon.is_pairing_open(),
        "BT pairing fault must exit Pairing Horizon loudly instead of stranding blank instructions"
    );
    assert!(!fail_eng.frame().pairing.session.is_active());
    assert!(!fail_eng.frame().pairing.session.is_expired());
    assert_eq!(fail_eng.frame().screen, Screen::Home);
    assert_eq!(fail_eng.frame().home_idx, HOME_STOP_CARPLAY);
    assert_eq!(fail_eng.frame().carplay.status, CarPlayLinkStatus::Fault);
    assert_eq!(
        fail_eng.frame().carplay.fault_reason.as_str(),
        "Bluetooth adapter unavailable"
    );

    // Same fault during active FMVSS 111 Reverse clears pairing state without leaving Screen::Reverse!
    fail_eng.handle_input(KodoInput::CarPlayFault(None), ft + 0.05);
    fail_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), ft + 0.10);
    assert!(fail_eng.frame().pairing.horizon.is_pairing_open());
    fail_eng.handle_input(KodoInput::ReverseChanged { engaged: true }, ft + 0.15);
    assert_eq!(fail_eng.frame().screen, Screen::Reverse);
    fail_eng.handle_input(
        KodoInput::CarPlayFault(Some(StackStr::from_str_trunc("hci0 down"))),
        ft + 0.20,
    );
    assert_eq!(fail_eng.frame().screen, Screen::Reverse);
    assert!(!fail_eng.frame().pairing.horizon.is_pairing_open());
    assert!(!fail_eng.frame().pairing.session.is_active());
}

fn assert_cold_idr_grace_sweep(eng: &mut KodoEngine, mut t: f64) {
    // Cold IDR wait stays crisp at 1.0 alpha, then sweeps ONE unbroken 320 ms easeOutCubic once ready!
    eng.handle_input(KodoInput::CarPlayVideoReady(false), t);
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    t = step_frames(eng, 18, 1.0 / 60.0, t); // 300 ms -> still calm 1.0
    assert!((eng.frame().carplay.enter_plane_alpha - 1.0).abs() < 1e-4);
    assert_eq!(eng.frame().carplay.unblur, 0.0);

    t = step_frames(eng, 36, 1.0 / 60.0, t); // 900 ms -> still crisp 1.0
    assert!(
        (eng.frame().carplay.enter_plane_alpha - 1.0).abs() < 1e-4,
        "cold IDR wait must stay crisp at 1.0 alpha, got {}",
        eng.frame().carplay.enter_plane_alpha
    );
    assert_eq!(eng.frame().carplay.unblur, 0.0);

    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    t = step_frames(eng, 3, 1.0 / 60.0, t);
    assert!(eng.frame().carplay.unblur > 0.30);
    assert!(
        eng.frame().carplay.enter_plane_alpha > 0.05
            && eng.frame().carplay.enter_plane_alpha < 0.95
    );
    let _ = step_frames(eng, 18, 1.0 / 60.0, t);
    assert!((eng.frame().carplay.unblur - 1.0).abs() < 1e-4);
    assert_eq!(eng.frame().carplay.enter_from, None);
}

#[test]
fn wave8_unified_carplay_entry_from_settings_cold_idr_grace_and_stateful_return() {
    let mut eng = wake_engine();
    let mut t = 2.0;
    eng.disarm_boot_auto_launch();
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    t = step_frames(&mut eng, 20, 1.0 / 60.0, t);

    // Navigate deep into Settings -> Display -> Pane -> Row 2 (leaving home_idx at 1 beforehand)
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    assert_eq!(eng.frame().home_idx, 1);
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t + 0.01);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Display),
        t + 0.02,
    );
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t + 0.03);
    eng.handle_input(KodoInput::CommanderRotate(2), t + 0.04);
    t = step_frames(&mut eng, 20, 1.0 / 60.0, t + 0.05);
    assert_eq!(eng.frame().screen, Screen::Settings);
    let saved_cat = eng.frame().set_cat_idx;
    let saved_zone = eng.frame().set_zone;
    let saved_row = eng.frame().set_row_idx;
    assert_eq!(saved_zone, SettingsZone::Pane);
    assert_eq!(saved_row, 2);

    // 1. Hot unified entry from Settings -> CarPlay
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(eng.frame().carplay.enter_from, Some(Screen::Settings));

    t = step_frames(&mut eng, 3, 1.0 / 60.0, t);
    let f_mid = eng.frame();
    assert!(
        (f_mid.carplay.w - f_mid.carplay.unblur).abs() < 1e-4,
        "cp_w ({}) and cp_unblur ({}) must move on one locked unified timeline",
        f_mid.carplay.w,
        f_mid.carplay.unblur
    );
    assert!(f_mid.carplay.unblur > 0.30 && f_mid.carplay.unblur < 0.55);
    assert!(f_mid.carplay.enter_plane_alpha > 0.05 && f_mid.carplay.enter_plane_alpha < 0.95);
    assert!(
        f_mid.pose_set_rail.pos[2] < -20.0 && f_mid.pose_set_pane.pos[2] < -20.0,
        "outgoing Settings rail & pane must recede smoothly into Z"
    );
    assert!(
        f_mid.pose_set_rail.rot[0] > 0.03 && f_mid.pose_set_pane.rot[0] > 0.03,
        "outgoing Settings rail & pane must hinge forward (+0.14 rad * p)"
    );
    assert_eq!(
        f_mid.screen_w[1], 1.0,
        "outgoing plane weight stays pinned while dissolving"
    );

    t = step_frames(&mut eng, 4, 1.0 / 60.0, t);
    assert!(eng.frame().carplay.unblur >= 0.55);
    assert_eq!(eng.frame().carplay.enter_plane_alpha, 0.0);
    assert_eq!(eng.frame().screen_w[1], 0.0);

    t = step_frames(&mut eng, 14, 1.0 / 60.0, t);
    assert!((eng.frame().carplay.unblur - 1.0).abs() < 1e-4);
    assert_eq!(eng.frame().carplay.enter_from, None);

    // 2. Stateful ToggleReturnFromCarPlay restores exact Settings -> Display -> Pane -> Row 2!
    eng.handle_input(KodoInput::ToggleReturnFromCarPlay, t);
    t = step_frames(&mut eng, 22, 1.0 / 60.0, t);
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert_eq!(eng.frame().set_cat_idx, saved_cat);
    assert_eq!(eng.frame().set_zone, saved_zone);
    assert_eq!(eng.frame().set_row_idx, saved_row);
    assert_eq!(eng.frame().home_idx, 1);

    // 3. Cold IDR grace wait + single unbroken sweep
    assert_cold_idr_grace_sweep(&mut eng, t);
}

#[test]
fn wave12_symmetric_320ms_carplay_transitions_3d_pose_all_screens_and_midflight_reversal() {
    let mut eng = wake_engine();
    let dt = 1.0 / 60.0;
    let mut t = 1.0;

    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    t = step_frames(&mut eng, 25, dt, t);

    // 1. Verify symmetric 320 ms easeOutCubic entry AND exit 3D Z/Y/pitch glide across ALL 4 native screens!
    for screen in [Screen::Home, Screen::Settings, Screen::Fm, Screen::Maps] {
        eng.handle_input(KodoInput::GoScreen(screen), t);
        t = step_frames(&mut eng, 25, dt, t);
        assert_eq!(eng.frame().screen, screen);

        // Entry: Native -> CarPlay
        eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
        assert_eq!(eng.frame().carplay.enter_from, Some(screen));
        t = step_frames(&mut eng, 4, dt, t); // 66.7 ms (~0.50 progress)
        let f_in = eng.frame().clone();
        let in_pose = match screen {
            Screen::Home => f_in.pose_home,
            Screen::Settings => f_in.pose_set_pane,
            Screen::Fm => f_in.pose_fm,
            Screen::Maps => f_in.pose_maps,
            _ => unreachable!(),
        };
        assert!(
            in_pose.pos[2] < -40.0 && in_pose.rot[0] > 0.05,
            "{screen:?} -> CarPlay entry must recede Z & pitch forward, got pos={:?} rot={:?}",
            in_pose.pos,
            in_pose.rot
        );
        t = step_frames(&mut eng, 18, dt, t); // settle >= 320 ms
        assert!((eng.frame().carplay.unblur - 1.0).abs() < 1e-4);
        assert_eq!(eng.frame().carplay.enter_from, None);

        // Exit: CarPlay -> Native (exact mirror via `cp_exit_to`!)
        eng.handle_input(KodoInput::GoScreen(screen), t);
        assert_eq!(eng.frame().carplay.exit_to, Some(screen));
        assert!(
            (eng.frame().carplay.w - 1.0).abs() < 1e-4,
            "CarPlay -> {screen:?} exit must start smoothly at cp_w=1.0"
        );
        t = step_frames(&mut eng, 4, dt, t); // 66.7 ms -> cp_w ~ 0.50
        let f_out = eng.frame().clone();
        let out_pose = match screen {
            Screen::Home => f_out.pose_home,
            Screen::Settings => f_out.pose_set_pane,
            Screen::Fm => f_out.pose_fm,
            Screen::Maps => f_out.pose_maps,
            _ => unreachable!(),
        };
        assert!(
            f_out.carplay.w > 0.40 && f_out.carplay.w < 0.65,
            "CarPlay -> {screen:?} exit at 67 ms must follow 320 ms easeOutCubic, got cp_w={}",
            f_out.carplay.w
        );
        assert!(
            out_pose.pos[2] < -40.0 && out_pose.rot[0] > 0.05,
            "CarPlay -> {screen:?} exit must glide symmetrically from -130 px / +0.14 rad, got pos={:?} rot={:?}",
            out_pose.pos,
            out_pose.rot
        );
        t = step_frames(&mut eng, 18, dt, t); // settle >= 320 ms
        assert_eq!(eng.frame().carplay.w, 0.0);
        assert_eq!(eng.frame().carplay.exit_to, None);
        let settled_pose = match screen {
            Screen::Home => eng.frame().pose_home,
            Screen::Settings => eng.frame().pose_set_rail,
            Screen::Fm => eng.frame().pose_fm,
            Screen::Maps => eng.frame().pose_maps,
            _ => unreachable!(),
        };
        assert!(
            settled_pose.pos[2].abs() < 0.5 && settled_pose.rot[0].abs() < 0.005,
            "Settled {screen:?} pose must return to (0,0), got {:?}",
            settled_pose
        );
    }

    // 2. Mid-flight reversal: CarPlay -> Settings reversed at 50% back to CarPlay continues smoothly!
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    t = step_frames(&mut eng, 22, dt, t);
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    t = step_frames(&mut eng, 4, dt, t);
    let mid_cp_w = eng.frame().carplay.w;
    assert!(mid_cp_w > 0.35 && mid_cp_w < 0.70);
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    assert!(
        (eng.frame().carplay.unblur - mid_cp_w).abs() < 0.05,
        "mid-flight reversal must preserve visual continuity (mid_cp_w={mid_cp_w}, cp_unblur={})",
        eng.frame().carplay.unblur
    );
    t = step_frames(&mut eng, 22, dt, t);
    assert!((eng.frame().carplay.unblur - 1.0).abs() < 1e-4);

    // 3. Explicit cold-IDR safety timeout (4.0 s): returns safely to outgoing screen AND emits
    //    `KodoAction::ReturnFromCarPlay` so `GuestSubsystems` restores `Entity::Accessory`!
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    t = step_frames(&mut eng, 22, dt, t);
    eng.handle_input(KodoInput::CarPlayVideoReady(false), t);
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    let _ = eng.drain_actions().count();
    t = step_frames(&mut eng, 180, dt, t); // 3.0 s < 4.0 s -> still crisp at 1.0 alpha
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!((eng.frame().carplay.enter_plane_alpha - 1.0).abs() < 1e-4);
    t = step_frames(&mut eng, 70, dt, t); // > 4.0 s -> aborts back to Settings cleanly
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert_eq!(eng.frame().carplay.enter_from, None);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::ReturnFromCarPlay),
        "4.0 s cold-IDR abort MUST emit KodoAction::ReturnFromCarPlay so daemon yields Entity::Accessory"
    );
    let _ = t;
}

#[test]
fn wave12_just_paired_hint_is_strictly_one_shot_and_clears_on_connect_expiry_cancel_or_fault() {
    let mut eng = wake_engine();
    let dt = 1.0 / 60.0;
    let mut t = 1.0;

    // 1. Normal manual connect on an already-paired phone NEVER sets `just_paired_hint`!
    eng.set_paired_devices(&[PairedDeviceUi::new("Existing iPhone", false, false)]);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert!(!eng.frame().pairing.just_paired_hint);

    // 2. Brand-new phone paired via `on_new_bt_device_paired_named()` sets `just_paired_hint = true`
    //    AND clears immediately on `CarPlayConnected(true)`!
    eng.set_paired_devices(&[
        PairedDeviceUi::new("Existing iPhone", false, false),
        PairedDeviceUi::new("iPhone SE", false, true),
    ]);
    eng.on_new_bt_device_paired_named(Some("iPhone SE"));
    assert!(eng.frame().pairing.just_paired_hint);
    eng.handle_input(KodoInput::CarPlayConnected(true), t + 0.5);
    assert!(!eng.frame().pairing.just_paired_hint);

    // 3. Fresh-pair hold stays active past 10 s (for iOS "Use CarPlay?" consent) and clears
    //    cleanly on 30 s FRESH_PAIR_HANDOFF_HOLD_SECS expiry if CarPlay never arrives!
    eng.handle_input(KodoInput::CarPlayConnected(false), t + 1.0);
    eng.on_new_bt_device_paired_named(Some("iPhone SE"));
    assert!(eng.frame().pairing.just_paired_hint);
    t = step_frames(&mut eng, 900, dt, t + 1.1); // 15.0 s (> 10 s, < 30 s)
    assert!(
        eng.frame().pairing.just_paired_hint,
        "fresh-pair hold must survive past 10 s across iOS consent sheets"
    );
    t = step_frames(&mut eng, 960, dt, t); // 31.0 s (> 30.0 s)
    assert!(
        !eng.frame().pairing.just_paired_hint,
        "just_paired_hint must clear when 30 s fresh-pair connecting_hold expires"
    );

    // 4. Also clears on CarPlayFault(Some(_))!
    eng.on_new_bt_device_paired_named(Some("iPhone SE"));
    assert!(eng.frame().pairing.just_paired_hint);
    eng.handle_input(
        KodoInput::CarPlayFault(Some(StackStr::from_str_trunc("Wi-Fi Error"))),
        t + 0.1,
    );
    assert!(!eng.frame().pairing.just_paired_hint);

    // 5. P1-3: Tapping shifted "Cancel" at (400, 392) inside Device Horizon while `just_paired_hint`
    //    is active MUST cancel the BT connect cleanly (zero dead zone below y=375!).
    eng.handle_input(KodoInput::CarPlayFault(None), t + 0.2);
    eng.set_paired_devices(&[
        PairedDeviceUi::new("Existing iPhone", false, false),
        PairedDeviceUi::new("iPhone SE", false, true),
    ]);
    eng.on_new_bt_device_paired_named(Some("iPhone SE"));
    assert!(eng.frame().pairing.just_paired_hint);
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), t + 0.25);
    assert!(eng.frame().pairing.horizon.is_device_horizon_open());
    let _ = eng.drain_actions().count();
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 392.0,
        },
        t + 0.30,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 392.0,
        },
        t + 0.34,
    );
    assert!(
        eng.drain_actions()
            .any(|a| matches!(a, KodoAction::CancelBtConnect)),
        "tapping Cancel at (400, 392) while just_paired_hint is active must emit CancelBtConnect"
    );
    assert!(!eng.frame().pairing.just_paired_hint);

    // 6. Also clears on start_pairing_horizon!
    eng.on_new_bt_device_paired_named(Some("iPhone SE"));
    assert!(eng.frame().pairing.just_paired_hint);
    eng.start_pairing_horizon(Screen::Home, false);
    assert!(!eng.frame().pairing.just_paired_hint);
}

#[test]
fn wave14_carplay_exit_to_settings_snaps_mist_cam_z_focus_and_palette_zero_replay() {
    let mut eng = wake_engine();
    let dt = 1.0 / 60.0;
    let mut t = 2.0;

    // 1. Navigate to Settings -> Display -> Pane row 2 so Settings focus/palette is fully settled.
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.02); // Display
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.04); // Rail -> Pane
    eng.handle_input(KodoInput::CommanderRotate(2), t + 0.06);
    t = step_frames(&mut eng, 90, dt, t + 0.08);
    let set_fx = eng.springs.focus_x.v;
    let set_fy = eng.springs.focus_y.v;
    let set_col_a = eng.frame().col_a;
    assert!((eng.springs.cam_z.v - 2.0).abs() < 0.02);

    // 2. Enter live CarPlay and settle 45 frames (`cam_z -> 0.0`):
    //    `focus_x/y` MUST NOT drift to FM (`y = 396`) while in CarPlay!
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    t = step_frames(&mut eng, 45, dt, t);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(eng.springs.cam_z.v.abs() < 0.02);
    assert!(
        (eng.springs.focus_y.v - set_fy).abs() < 2.0,
        "CarPlay must not pull focus_y toward FM (expected ~{set_fy}, got {})",
        eng.springs.focus_y.v
    );

    // 3. Long-Press Home (`ToggleReturnFromCarPlay`) back to Settings:
    //    `cam_z`, `cam_z.vel`, `focus_x/y`, and `col_a/b` MUST snap immediately to Settings values
    //    so zero `cam_z: 0 -> 2` zoom/gradient replay happens behind the CarPlay fade!
    eng.handle_input(KodoInput::ToggleReturnFromCarPlay, t);
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert_eq!(eng.springs.cam_z.v, 2.0);
    assert_eq!(eng.springs.cam_z.vel, 0.0);
    assert!((eng.springs.focus_x.v - set_fx).abs() < 1.0);
    assert!((eng.springs.focus_y.v - set_fy).abs() < 1.0);
    for (got, expected) in eng.frame().col_a.iter().zip(set_col_a.iter()) {
        assert!((got - expected).abs() < 0.02);
    }

    // Across the entire 320 ms exit glide, `cam_z` stays locked at 2.0 with zero velocity spike!
    for _ in 0..24 {
        t += dt as f64;
        eng.step(dt, t);
        assert!(
            (eng.springs.cam_z.v - 2.0).abs() < 1e-4 && eng.springs.cam_z.vel.abs() < 1e-3,
            "Settings exit must hold cam_z=2.0 with zero replay velocity (v={}, vel={})",
            eng.springs.cam_z.v,
            eng.springs.cam_z.vel
        );
    }
}

#[test]
fn wave14_pairing_screen_commander_rotate_zero_bg_ripple() {
    let mut eng = wake_engine();
    let dt = 1.0 / 60.0;
    let mut t = 2.0;

    // 1. In-place Pairing Horizon: rotary scroll is a no-op -> strictly zero `ripple_energy`!
    eng.start_pairing_horizon(Screen::Home, false);
    t = step_frames(&mut eng, 20, dt, t);
    assert_eq!(eng.ripple_energy, 0.0);
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    eng.handle_input(KodoInput::CommanderRotate(-2), t + 0.02);
    assert_eq!(
        eng.ripple_energy, 0.0,
        "Commander rotate on Pairing Horizon must produce zero BG ripple"
    );

    // 2. CarPlayStandby Pairing & Fault modes: rotary scroll is a no-op -> strictly zero ripple!
    eng.exit_pairing_horizon();
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlayStandby), t + 0.04);
    eng.bt.standby_mode = StandbyMode::Pairing;
    t = step_frames(&mut eng, 20, dt, t + 0.06);
    eng.handle_input(KodoInput::CommanderRotate(1), t);
    assert_eq!(eng.ripple_energy, 0.0);
    eng.bt.standby_mode = StandbyMode::Fault;
    eng.handle_input(KodoInput::CommanderRotate(-1), t + 0.02);
    assert_eq!(eng.ripple_energy, 0.0);

    // 3. Active Home screen still produces normal ripple energy on Commander rotate!
    eng.handle_input(KodoInput::GoScreen(Screen::Home), t + 0.04);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.06);
    assert_eq!(eng.ripple_energy, 1.0);
}

#[test]
fn wave14_clear_pairings_lives_at_bottom_of_phones_tab_not_system() {
    let mut eng = KodoEngine::new_live();
    let check_layout = |eng: &KodoEngine, expected_phones_len: usize| {
        let phones = &eng.settings_cats()[CAT_CARPLAY].rows;
        let system = &eng.settings_cats()[CAT_SYSTEM].rows;
        assert_eq!(phones.len(), expected_phones_len);
        assert_eq!(
            phones.last().unwrap().id,
            SettingRowId::CarPlayClearPairings
        );
        assert_eq!(phones.last().unwrap().label_str(), "Clear Pairings");
        assert!(
            !system
                .iter()
                .any(|r| r.id == SettingRowId::CarPlayClearPairings
                    || r.label_str() == "Clear Pairings"),
            "Clear Pairings must NOT appear under System tab"
        );
    };

    // 0 paired phones -> Pair New Phone, Commander Home, Status, Clear Pairings (4 rows)
    check_layout(&eng, 4);

    // 3 paired phones -> Clear Pairings stays cleanly at bottom (7 rows)
    eng.set_paired_devices(&[
        PairedDeviceUi::new("Phone 1", true, false),
        PairedDeviceUi::new("Phone 2", false, false),
        PairedDeviceUi::new("Phone 3", false, false),
    ]);
    check_layout(&eng, 7);
}

#[test]
fn touch_down_on_carplay_return_pills_preserves_pending_carplay_foreground_while_other_touches_cancel()
 {
    use crate::layout::{
        HIT_HOME_CARPLAY_STATUS, HIT_MAPS_CARPLAY_STATUS, HIT_MID_CALL_TIMER,
        HIT_SUB_CARPLAY_STATUS,
    };

    let mut eng = KodoEngine::new_live();
    eng.handle_input(KodoInput::CarPlayConnected(true), 0.1);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), 0.15);
    eng.handle_input(KodoInput::CallTimerSync(Some(42)), 0.18);

    let cases = [
        (
            Screen::Settings,
            HIT_SUB_CARPLAY_STATUS.center(),
            (400.0, 240.0),
        ),
        (
            Screen::Settings,
            HIT_MID_CALL_TIMER.center(),
            (400.0, 240.0),
        ),
        (Screen::Fm, HIT_SUB_CARPLAY_STATUS.center(), (400.0, 240.0)),
        (Screen::Fm, HIT_MID_CALL_TIMER.center(), (400.0, 240.0)),
        (
            Screen::Maps,
            HIT_MAPS_CARPLAY_STATUS.center(),
            (400.0, 240.0),
        ),
        (Screen::Maps, HIT_MID_CALL_TIMER.center(), (400.0, 240.0)),
        (
            Screen::Vehicle,
            HIT_SUB_CARPLAY_STATUS.center(),
            (400.0, 240.0),
        ),
    ];

    for (idx, &(scr, pill_pt, other_pt)) in cases.iter().enumerate() {
        let t = 1.0 + (idx as f64) * 0.5;
        eng.handle_input(KodoInput::GoScreen(scr), t);
        eng.arm_pending_carplay_foreground();
        assert!(eng.is_pending_carplay_foreground());

        // Touch::Down directly on CarPlay return / mid-call pill MUST preserve pending foreground.
        eng.handle_input(
            KodoInput::Touch {
                kind: TouchEventKind::Down,
                x: pill_pt.0,
                y: pill_pt.1,
            },
            t + 0.05,
        );
        assert!(
            eng.is_pending_carplay_foreground(),
            "Touch::Down on CarPlay return pill on {scr:?} must preserve pending_carplay_foreground"
        );
        eng.handle_input(
            KodoInput::Touch {
                kind: TouchEventKind::Cancel,
                x: pill_pt.0,
                y: pill_pt.1,
            },
            t + 0.08,
        );

        // Touch::Down elsewhere on the same screen MUST still cancel pending foreground immediately.
        eng.arm_pending_carplay_foreground();
        eng.handle_input(
            KodoInput::Touch {
                kind: TouchEventKind::Down,
                x: other_pt.0,
                y: other_pt.1,
            },
            t + 0.12,
        );
        assert!(
            !eng.is_pending_carplay_foreground(),
            "Touch::Down outside CarPlay pill on {scr:?} must cancel pending_carplay_foreground"
        );
    }

    // Home stops 1..3: Touch::Down on top-left CarPlay pill preserves pending foreground,
    // while Touch::Down elsewhere on Home stop 2 cancels immediately.
    eng.handle_input(KodoInput::GoScreen(Screen::Home), 10.0);
    eng.handle_input(KodoInput::CommanderRotate(-4), 10.02);
    eng.handle_input(KodoInput::CommanderRotate(2), 10.05);
    assert_eq!(eng.frame().home_idx, 2);
    eng.arm_pending_carplay_foreground();
    let (hx, hy) = HIT_HOME_CARPLAY_STATUS.center();
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: hx,
            y: hy,
        },
        10.1,
    );
    assert!(eng.is_pending_carplay_foreground());
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Cancel,
            x: hx,
            y: hy,
        },
        10.12,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 240.0,
        },
        10.15,
    );
    assert!(!eng.is_pending_carplay_foreground());
}

#[test]
fn carplay_oem_return_touch_corner_restores_stateful_target_and_emits_return_action() {
    use crate::layout::HIT_CARPLAY_OEM_RETURN;

    let mut eng = wake_engine();
    let mut t = 1.0;
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    eng.handle_input(KodoInput::GoScreen(Screen::Vehicle), t);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.02);
    eng.handle_input(KodoInput::CommanderRotate(2), t + 0.04);
    assert_eq!(eng.frame().screen, Screen::Vehicle);
    assert_eq!(eng.frame().vehicle.maint_focus_row, 2);

    t += 0.1;
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), t);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    let _ = eng.drain_actions().count();

    let (cx, cy) = HIT_CARPLAY_OEM_RETURN.center();
    tap_at(&mut eng, cx, cy, t + 0.1, t + 0.15);
    assert_eq!(eng.frame().screen, Screen::Vehicle);
    assert_eq!(eng.frame().vehicle.maint_focus_row, 2);
    assert_eq!(eng.frame().home_idx, HOME_STOP_VEHICLE);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::ReturnFromCarPlay),
        "direct HIT_CARPLAY_OEM_RETURN touch must emit KodoAction::ReturnFromCarPlay"
    );
}

#[test]
fn forget_unrelated_phone_preserves_live_carplay_and_wired_usb() {
    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    let t = step_frames(&mut eng, 60, 1.0 / 60.0, 0.0) + 1.0;

    // 1. Phone A active wireless CarPlay (curly apostrophe name in SessionState, BT ACL off)
    //    while unrelated Phone B has a lingering BT ACL (connected = true).
    eng.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", false, false),
        PairedDeviceUi::new("Sarah's iPhone", true, false),
    ]);
    eng.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("Alex\u{2019}s iPhone")),
        t,
    );
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    assert!(eng.frame().carplay.live);
    assert!(eng.is_device_carplay_connected(0));
    assert!(!eng.is_device_carplay_connected(1));

    // Forgetting unrelated Phone B MUST leave Phone A live and video_ready intact!
    let _ = eng.drain_actions().count();
    eng.forget_paired_device_immediate(1, StackStr::from_str_trunc("Sarah's iPhone"));
    assert!(eng.frame().carplay.live);
    assert!(eng.frame().carplay.video_ready);
    assert_eq!(
        eng.frame().carplay.device_name.as_str(),
        "Alex\u{2019}s iPhone"
    );
    assert_eq!(eng.paired_devices().len(), 1);
    assert!(eng.is_device_carplay_connected(0));
    assert!(eng.drain_actions().any(|a| a
        == KodoAction::ForgetPairedDevice {
            index: 1,
            name: StackStr::from_str_trunc("Sarah's iPhone"),
        }));

    // 2. Forgetting active Phone A clears carplay_live and video_ready immediately.
    eng.forget_paired_device_immediate(0, StackStr::from_str_trunc("Alex's iPhone"));
    assert!(!eng.frame().carplay.live);
    assert!(!eng.frame().carplay.video_ready);
    assert!(eng.paired_devices().is_empty());

    // 3. Wired USB CarPlay active with a single BT phone sharing the EXACT SAME display name:
    //    forgetting the sole BT phone MUST NOT kill live wired USB CarPlay or clear its name!
    eng.set_paired_devices_with_macs(
        &[PairedDeviceUi::new("Home iPhone", false, false)],
        &[StackStr::from_str_trunc("02:00:00:00:00:BB")],
    );
    eng.set_carplay_session_identity(CarPlaySessionIdentity::WiredUsb);
    eng.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("Home iPhone")),
        t + 1.0,
    );
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t + 1.0);
    eng.handle_input(KodoInput::CarPlayConnected(true), t + 1.0);
    assert!(!eng.is_device_carplay_connected(0));
    eng.forget_paired_device_immediate(0, StackStr::from_str_trunc("Home iPhone"));
    assert!(eng.paired_devices().is_empty());
    assert!(eng.frame().carplay.live);
    assert!(eng.frame().carplay.video_ready);
    assert_eq!(eng.frame().carplay.device_name.as_str(), "Home iPhone");
}

#[test]
fn renamed_wireless_duplicate_mac_and_silent_restore_preserve_ui_state() {
    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    let t = step_frames(&mut eng, 60, 1.0 / 60.0, 0.0) + 1.0;

    // 1. Renamed sole wireless iPhone (without bt_mac) stays Connected with Disconnect action.
    eng.set_paired_devices_with_macs(
        &[PairedDeviceUi::new("Alex's iPhone", false, false)],
        &[StackStr::from_str_trunc("02:00:00:00:00:AA")],
    );
    eng.set_carplay_session_identity(CarPlaySessionIdentity::Wireless { bt_mac: None });
    eng.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("Alex's Renamed iPhone")),
        t,
    );
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t);
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    assert!(eng.is_device_carplay_connected(0));
    assert_eq!(
        eng.frame().carplay.device_name.as_str(),
        "Alex's Renamed iPhone"
    );

    // 2. Duplicate display names ("iPhone" x2) resolve by authoritative bt_mac without optimistic
    //    false-clear, and silent restoration never fabricates video_ready or arrival side effects.
    eng.handle_input(KodoInput::CarPlayConnected(false), t + 0.5);
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t + 0.6);
    eng.set_paired_devices_with_macs(
        &[
            PairedDeviceUi::new("iPhone", false, false),
            PairedDeviceUi::new("iPhone", false, false),
        ],
        &[
            StackStr::from_str_trunc("02:00:00:00:00:BB"),
            StackStr::from_str_trunc("02:00:00:00:00:AA"),
        ],
    );
    eng.set_carplay_session_identity(CarPlaySessionIdentity::Wireless {
        bt_mac: Some(StackStr::from_str_trunc("02:00:00:00:00:AA")),
    });
    eng.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("iPhone")),
        t + 1.0,
    );
    eng.handle_input(KodoInput::CarPlayVideoReady(false), t + 1.0);
    eng.handle_input(KodoInput::CarPlayConnected(true), t + 1.0);
    assert!(!eng.is_device_carplay_connected(0));
    assert!(eng.is_device_carplay_connected(1));
    assert!(!eng.frame().carplay.video_ready);
    eng.forget_paired_device_immediate(0, StackStr::from_str_trunc("iPhone"));
    assert!(eng.frame().carplay.live);
    assert!(!eng.frame().carplay.video_ready);
    assert_eq!(eng.paired_devices().len(), 1);
    assert!(eng.is_device_carplay_connected(0));

    // 3. Verify restore_live_carplay_state_silent preserves video_ready=false, cp_wave, and screen.
    eng.handle_input(
        KodoInput::SspConfirmRequest {
            device_name: StackStr::from_str_trunc("Guest"),
            passkey: 123_456,
        },
        t + 1.5,
    );
    eng.step(1.0, t + 2.5);
    let wave_before = eng.frame().cp_wave;
    eng.restore_live_carplay_state_silent(false, Some("iPhone"));
    assert!(eng.frame().carplay.live);
    assert!(!eng.frame().carplay.video_ready);
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert!((eng.frame().cp_wave - wave_before).abs() < 1e-6);
    assert!(matches!(
        eng.frame().confirm.active,
        Some(ConfirmKind::SspPasskey {
            passkey: 123_456,
            ..
        })
    ));
}

#[test]
fn forget_unrelated_phone_preserves_mid_connect_phone_a_state() {
    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    let _ = step_frames(&mut eng, 60, 1.0 / 60.0, 0.0);
    eng.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", false, false),
        PairedDeviceUi::new("Sarah's iPhone", false, false),
    ]);
    eng.initiate_connect_device(0, true);
    eng.arm_pending_carplay_foreground();
    assert!(eng.is_device_carplay_connecting(0));
    assert!(eng.is_pending_carplay_foreground());

    // Forgetting unrelated Phone B preserves Phone A's connecting hold and pending foreground!
    eng.forget_paired_device_immediate(1, StackStr::from_str_trunc("Sarah's iPhone"));
    assert_eq!(eng.paired_devices().len(), 1);
    assert!(eng.is_device_carplay_connecting(0));
    assert!(eng.is_pending_carplay_foreground());
    assert_eq!(eng.frame().carplay.device_name.as_str(), "Alex's iPhone");

    // Forgetting connecting Phone A itself clears connecting hold and pending foreground.
    eng.forget_paired_device_immediate(0, StackStr::from_str_trunc("Alex's iPhone"));
    assert!(eng.paired_devices().is_empty());
    assert!(!eng.is_pending_carplay_foreground());
}

#[test]
fn pairing_stop_smooth_dismiss_home_and_expired_latch() {
    let dt = 1.0 / 60.0;

    // 1. 0-phone Home: open -> Stop emits 0 ms CancelBtPairing, freezes visual countdown across
    //    daemon echoes (even a late expired=true echo), holds morph_s == 1.0 until dive_s <= 0.01,
    //    then clears latch & morph_s cleanly.
    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 60, dt, 0.0);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    for _ in 0..45 {
        t += dt as f64;
        eng.step(dt, t);
        assert!(eng.frame().pairing.morph_s >= 0.99);
    }
    let frozen_rem = eng.frame().pairing.session.remaining_s();
    assert!(frozen_rem < 119.5 && frozen_rem > 110.0);
    let _ = eng.drain_actions().count();

    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::CancelBtPairing { expired: false })
    );
    assert!(!eng.frame().pairing.session.is_active());
    assert!(eng.frame().pairing.visual_session.is_active());
    assert!((eng.frame().pairing.visual_session.remaining_s() - frozen_rem).abs() < 1e-4);

    for i in 0..60 {
        t += dt as f64;
        if i == 2 {
            eng.set_pairing_state(false, 0.0, false, "Mazda Greenlight");
        } else if i == 4 {
            eng.set_pairing_state(false, 0.0, true, "Mazda Greenlight");
        }
        eng.step(dt, t);
        let f = eng.frame();
        if f.pairing.dive_s > 0.01 {
            assert!(f.pairing.visual_session.is_active());
            assert!((f.pairing.visual_session.remaining_s() - frozen_rem).abs() < 1e-4);
            assert!(f.pairing.morph_s >= 0.99);
        }
    }
    assert!(eng.frame().pairing.dive_s <= 0.01);
    assert_eq!(eng.frame().pairing.morph_s, 0.0);
    assert!(!eng.frame().pairing.visual_session.is_active());

    // 2. Back from Expired Pairing keeps Expired visuals latched during fade-out (never flashes
    //    active "On phone: Settings > Bluetooth" instructions mid-dismiss).
    let mut exp_eng = KodoEngine::new_live();
    let mut et = step_frames(&mut exp_eng, 60, dt, 0.0);
    exp_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), et);
    et = step_frames(&mut exp_eng, 50, dt, et);
    exp_eng.set_pairing_state(false, 0.0, true, "Mazda Greenlight");
    assert!(exp_eng.frame().pairing.session.is_expired());
    exp_eng.handle_input(KodoInput::KeyPress(HardKey::Back), et);
    assert!(!exp_eng.frame().pairing.session.is_expired());
    assert!(exp_eng.frame().pairing.visual_session.is_expired());
    for _ in 0..60 {
        et += dt as f64;
        exp_eng.step(dt, et);
        let f = exp_eng.frame();
        if f.pairing.dive_s > 0.01 {
            assert!(f.pairing.visual_session.is_expired());
            assert!(f.pairing.morph_s >= 0.99);
        }
    }
    assert!(!exp_eng.frame().pairing.visual_session.is_expired());
    assert_eq!(exp_eng.frame().pairing.morph_s, 0.0);
}

#[test]
fn pairing_stop_smooth_dismiss_settings_and_mid_flight_navigation() {
    let dt = 1.0 / 60.0;

    let open_from_settings = |eng: &mut KodoEngine, mut t: f64| -> f64 {
        eng.handle_input(KodoInput::GoScreen(Screen::Settings), t);
        eng.handle_input(
            KodoInput::FocusSettingsCategory(SettingCategoryId::CarPlay),
            t,
        );
        t = step_frames(eng, 50, dt, t);
        eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
        eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
        step_frames(eng, 50, dt, t)
    };

    // 1. Settings -> Phones -> Pair Phone -> Stop holds dive_s == 1.0 & morph_s == 1.0 until
    //    screen_w[0] <= 0.01 so Home Stop 0 never flashes, then snaps both back to 0.0 cleanly.
    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 60, dt, 0.0);
    t = open_from_settings(&mut eng, t);
    assert!(eng.frame().pairing.horizon.is_pairing_open());
    let _ = eng.drain_actions().count();

    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::CancelBtPairing { expired: false })
    );
    assert_eq!(eng.frame().screen, Screen::Settings);
    for _ in 0..70 {
        t += dt as f64;
        eng.step(dt, t);
        let f = eng.frame();
        if f.screen_w[0] > 0.01 {
            assert!(f.pairing.dive_s >= 0.99 && f.pairing.morph_s >= 0.99);
            assert!(f.pairing.visual_session.is_active());
        }
    }
    assert!(eng.frame().screen_w[0] <= 0.01);
    assert_eq!(eng.frame().pairing.dive_s, 0.0);
    assert_eq!(eng.frame().pairing.morph_s, 0.0);
    assert!(!eng.frame().pairing.visual_session.is_active());

    // 2. Re-opening Pair Phone mid-Settings dismiss clears latch cleanly and re-enters Pairing
    //    without ever flashing Home Stop 0; pressing HardKey::Home mid-Settings dismiss clears
    //    the CrossScreen latch immediately so Home never revives dismissed Pairing.
    t = open_from_settings(&mut eng, t);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    t = step_frames(&mut eng, 4, dt, t);
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert!(eng.frame().pairing.dive_s >= 0.99);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert!(eng.frame().pairing.horizon.is_pairing_open());
    assert!(eng.frame().pairing.session.is_active());
    assert!(eng.frame().pairing.dive_s >= 0.99 && eng.frame().pairing.morph_s >= 0.99);

    t = step_frames(&mut eng, 20, dt, t);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    t = step_frames(&mut eng, 4, dt, t);
    assert_eq!(eng.frame().screen, Screen::Settings);
    eng.handle_input(KodoInput::KeyPress(HardKey::Home), t);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert!(!eng.frame().pairing.visual_session.is_active());
    assert_eq!(eng.frame().pairing.dive_s, 0.0);
    assert_eq!(eng.frame().pairing.morph_s, 0.0);
}

#[test]
fn pairing_dismiss_reopen_mid_flight_and_reverse_to_home_and_standby() {
    let dt = 1.0 / 60.0;

    // 1. Re-opening Pairing mid-ToHome dismiss clears latch cleanly, keeps morph_s == 1.0
    //    (zero Layer B flash), emits StartBtPairing, and resumes live countdown.
    let mut eng = KodoEngine::new_live();
    let mut t = step_frames(&mut eng, 60, dt, 0.0);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    t = step_frames(&mut eng, 45, dt, t);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    t = step_frames(&mut eng, 6, dt, t);
    assert!(eng.frame().pairing.dive_s > 0.25 && eng.frame().pairing.dive_s < 0.95);
    assert!(eng.frame().pairing.morph_s >= 0.99);
    assert!(eng.frame().pairing.visual_session.is_active());
    let _ = eng.drain_actions().count();

    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert!(eng.drain_actions().any(|a| a == KodoAction::StartBtPairing));
    assert!(eng.frame().pairing.horizon.is_pairing_open());
    assert!(eng.frame().pairing.session.is_active());
    for _ in 0..45 {
        t += dt as f64;
        eng.step(dt, t);
        assert!(eng.frame().pairing.morph_s >= 0.99);
    }
    assert!(eng.frame().pairing.dive_s >= 0.99);
    assert!(eng.frame().pairing.session.remaining_s() < 119.5);

    // 2. FMVSS-111 Reverse mid-ToHome dismiss clears latch & springs at 0 ms.
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    t = step_frames(&mut eng, 5, dt, t);
    assert!(eng.frame().pairing.visual_session.is_active());
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, t);
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert!(!eng.frame().pairing.visual_session.is_active());
    assert_eq!(eng.frame().pairing.dive_s, 0.0);
    assert_eq!(eng.frame().pairing.morph_s, 0.0);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, t + 0.1);
    let _ = step_frames(&mut eng, 3, dt, t + 0.1);
    assert_eq!(eng.frame().screen, Screen::Home);
    assert!(!eng.frame().pairing.visual_session.is_active());
    assert_eq!(eng.frame().pairing.dive_s, 0.0);
    assert_eq!(eng.frame().pairing.morph_s, 0.0);

    // 3. FMVSS-111 Reverse mid-FromStandby dismiss clears latch at 0 ms.
    let mut sb = KodoEngine::new_live();
    let mut st = step_frames(&mut sb, 60, dt, 0.0);
    sb.handle_input(KodoInput::GoScreen(Screen::CarPlayStandby), st);
    sb.set_pairing_state(true, 110.0, false, "Mazda Greenlight");
    st = step_frames(&mut sb, 60, dt, st);
    sb.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), st);
    st = step_frames(&mut sb, 4, dt, st);
    assert!(sb.frame().pairing.visual_session.is_active());
    sb.handle_input(KodoInput::ReverseChanged { engaged: true }, st);
    assert!(!sb.frame().pairing.visual_session.is_active());
    sb.handle_input(KodoInput::ReverseChanged { engaged: false }, st + 0.1);
    let _ = step_frames(&mut sb, 3, dt, st + 0.1);
    assert_eq!(sb.frame().screen, Screen::Home);
    assert!(!sb.frame().pairing.visual_session.is_active());
}

#[test]
fn pairing_dismiss_reverse_mid_settings_and_device_horizon() {
    let dt = 1.0 / 60.0;

    // 1. FMVSS-111 Reverse mid-Settings (CrossScreen) dismiss clears latch & held dive/morph at
    //    0 ms so Reverse exit lands cleanly on Settings without reviving Home Pairing.
    let mut set_eng = KodoEngine::new_live();
    let mut st = step_frames(&mut set_eng, 60, dt, 0.0);
    set_eng.handle_input(KodoInput::GoScreen(Screen::Settings), st);
    set_eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::CarPlay),
        st,
    );
    st = step_frames(&mut set_eng, 50, dt, st);
    set_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), st);
    set_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), st);
    st = step_frames(&mut set_eng, 50, dt, st);
    set_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), st);
    st = step_frames(&mut set_eng, 4, dt, st);
    assert_eq!(set_eng.frame().screen, Screen::Settings);
    assert!(set_eng.frame().pairing.visual_session.is_active());
    assert!(set_eng.frame().pairing.dive_s >= 0.99);

    set_eng.handle_input(KodoInput::ReverseChanged { engaged: true }, st);
    assert!(!set_eng.frame().pairing.visual_session.is_active());
    assert_eq!(set_eng.frame().pairing.dive_s, 0.0);
    assert_eq!(set_eng.frame().pairing.morph_s, 0.0);
    set_eng.handle_input(KodoInput::ReverseChanged { engaged: false }, st + 0.1);
    let _ = step_frames(&mut set_eng, 3, dt, st + 0.1);
    assert_eq!(set_eng.frame().screen, Screen::Settings);
    assert!(!set_eng.frame().pairing.visual_session.is_active());
    assert_eq!(set_eng.frame().pairing.dive_s, 0.0);
    assert_eq!(set_eng.frame().pairing.morph_s, 0.0);

    // 2. Reverse mid-ToDeviceHorizon dismiss clears morph_s & latch at 0 ms while preserving
    //    DeviceHorizon open underneath on Reverse exit.
    let mut dev_eng = KodoEngine::new_live();
    dev_eng.set_paired_devices(&[
        PairedDeviceUi::new("Phone 1", false, false),
        PairedDeviceUi::new("Phone 2", false, false),
    ]);
    let mut dt_now = step_frames(&mut dev_eng, 60, dt, 0.0);
    dev_eng.handle_input(KodoInput::KeyPress(HardKey::Down), dt_now);
    dt_now = step_frames(&mut dev_eng, 40, dt, dt_now);
    dev_eng.handle_input(KodoInput::CommanderRotate(2), dt_now);
    dev_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), dt_now);
    dt_now = step_frames(&mut dev_eng, 50, dt, dt_now);
    dev_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), dt_now);
    dt_now = step_frames(&mut dev_eng, 4, dt, dt_now);
    assert!(dev_eng.frame().pairing.visual_session.is_active());
    dev_eng.handle_input(KodoInput::ReverseChanged { engaged: true }, dt_now);
    assert!(!dev_eng.frame().pairing.visual_session.is_active());
    assert_eq!(dev_eng.frame().pairing.morph_s, 0.0);
    dev_eng.handle_input(KodoInput::ReverseChanged { engaged: false }, dt_now + 0.1);
    let _ = step_frames(&mut dev_eng, 3, dt, dt_now + 0.1);
    assert!(dev_eng.frame().pairing.horizon.is_device_horizon_open());
    assert!(!dev_eng.frame().pairing.horizon.is_pairing_open());
    assert!(!dev_eng.frame().pairing.visual_session.is_active());
    assert_eq!(dev_eng.frame().pairing.morph_s, 0.0);
}

#[test]
fn pairing_from_standby_dismiss_to_settings_and_home_departure_preserves_latch() {
    let dt = 1.0 / 60.0;

    // 1. CarPlayStandby::Pairing with origin=Settings -> Stop -> Settings: prepare_screen_departure's
    //    close_device_horizon(true) must NOT wipe FromStandby while standby_w > 0.01.
    let mut sb = KodoEngine::new_live();
    let mut t = step_frames(&mut sb, 60, dt, 0.0);
    sb.handle_input(KodoInput::GoScreen(Screen::CarPlayStandby), t);
    sb.bt.pairing_origin_screen = Screen::Settings;
    sb.set_pairing_state(true, 114.0, false, "Mazda Greenlight");
    t = step_frames(&mut sb, 60, dt, t);
    assert_eq!(sb.frame().pairing.standby_mode, StandbyMode::Pairing);
    assert!(sb.frame().standby_w >= 0.99);

    sb.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t);
    assert_eq!(sb.frame().screen, Screen::Settings);
    assert!(!sb.frame().pairing.session.is_active());
    assert!(sb.frame().pairing.visual_session.is_active());
    let mut saw_dissolve = false;
    for _ in 0..70 {
        t += dt as f64;
        sb.step(dt, t);
        if sb.frame().standby_w > 0.01 {
            saw_dissolve = true;
            assert!(sb.frame().pairing.visual_session.is_active());
        }
    }
    assert!(saw_dissolve);
    assert!(sb.frame().standby_w <= 0.01);
    assert!(!sb.frame().pairing.visual_session.is_active());

    // 2. CarPlayStandby::Pairing -> Stop -> Home, then mid-fade open_device_horizon() and Home -> FM
    //    must preserve FromStandby until standby_w <= 0.01.
    let mut sb2 = KodoEngine::new_live();
    sb2.set_paired_devices(&[
        PairedDeviceUi::new("Phone 1", false, false),
        PairedDeviceUi::new("Phone 2", false, false),
    ]);
    let mut t2 = step_frames(&mut sb2, 60, dt, 0.0);
    sb2.handle_input(KodoInput::GoScreen(Screen::CarPlayStandby), t2);
    sb2.set_pairing_state(true, 112.0, false, "Mazda Greenlight");
    t2 = step_frames(&mut sb2, 60, dt, t2);
    sb2.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t2);
    t2 = step_frames(&mut sb2, 3, dt, t2);
    assert!(sb2.frame().standby_w > 0.50);
    sb2.open_device_horizon();
    assert!(sb2.frame().pairing.visual_session.is_active());
    sb2.handle_input(KodoInput::KeyPress(HardKey::Music), t2);
    assert_eq!(sb2.frame().screen, Screen::Fm);
    assert!(sb2.frame().pairing.visual_session.is_active());
    for _ in 0..70 {
        t2 += dt as f64;
        sb2.step(dt, t2);
        if sb2.frame().standby_w > 0.01 {
            assert!(sb2.frame().pairing.visual_session.is_active());
        }
    }
    assert!(sb2.frame().standby_w <= 0.01);
    assert!(!sb2.frame().pairing.visual_session.is_active());
}

#[test]
fn pairing_mid_to_home_interrupted_by_device_horizon_or_dive_drag_preserves_latch() {
    use crate::state::TouchEventKind;

    let dt = 1.0 / 60.0;
    let make_mid_to_home = || {
        let mut eng = KodoEngine::new_live();
        eng.set_paired_devices(&[
            PairedDeviceUi::new("Phone 1", false, false),
            PairedDeviceUi::new("Phone 2", false, false),
        ]);
        let mut t = step_frames(&mut eng, 60, dt, 0.0);
        eng.start_pairing_horizon(Screen::Home, false);
        t = step_frames(&mut eng, 50, dt, t);
        eng.handle_input(KodoInput::KeyPress(HardKey::Home), t);
        t = step_frames(&mut eng, 3, dt, t);
        assert!(eng.frame().pairing.dive_s > 0.50);
        assert!(eng.frame().pairing.morph_s >= 0.99);
        assert!(eng.frame().pairing.visual_session.is_active());
        (eng, t)
    };

    // 1. Interrupting ToHome via Down (open_device_horizon) while dive_s > 0.18 transitions the
    //    hold to ToDeviceHorizon so visual_session stays active while morph_s fades 1.0 -> 0.0.
    let (mut eng1, mut t1) = make_mid_to_home();
    eng1.handle_input(KodoInput::KeyPress(HardKey::Down), t1);
    assert!(eng1.frame().pairing.horizon.is_device_horizon_open());
    assert!(eng1.frame().pairing.visual_session.is_active());
    for _ in 0..70 {
        t1 += dt as f64;
        eng1.step(dt, t1);
        if eng1.frame().pairing.morph_s > 0.01 {
            assert!(eng1.frame().pairing.visual_session.is_active());
        }
    }
    assert_eq!(eng1.frame().pairing.morph_s, 0.0);
    assert!(!eng1.frame().pairing.visual_session.is_active());

    // 2. Interrupting ToHome via upward DeviceDive touch drag while dive_s > 0.18 also preserves
    //    visual_session active until morph_s <= 0.01.
    let (mut eng2, mut t2) = make_mid_to_home();
    eng2.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 340.0,
        },
        t2,
    );
    eng2.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 400.0,
            y: 260.0,
        },
        t2 + 0.01,
    );
    assert!(eng2.frame().pairing.visual_session.is_active());
    eng2.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 200.0,
        },
        t2 + 0.02,
    );
    t2 += 0.02;
    for _ in 0..70 {
        t2 += dt as f64;
        eng2.step(dt, t2);
        if eng2.frame().pairing.morph_s > 0.01 {
            assert!(eng2.frame().pairing.visual_session.is_active());
        }
    }
    assert_eq!(eng2.frame().pairing.morph_s, 0.0);
    assert!(!eng2.frame().pairing.visual_session.is_active());
}

#[test]
fn pairing_expired_home_carplay_auto_foreground_holds_cross_screen() {
    let dt = 1.0 / 60.0;

    // 1. Expired Home Pairing -> CarPlay auto-foreground (live IDR path):
    //    clears logical bt.pairing out of Expired immediately, holds CrossScreen (dive=1, morph=1,
    //    visual_session=Expired) while Home dissolves, and settles cleanly on the dissolve-end frame.
    let mut live_eng = KodoEngine::new_live();
    let mut lt = step_frames(&mut live_eng, 60, dt, 0.0);
    live_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), lt);
    lt = step_frames(&mut live_eng, 50, dt, lt);
    live_eng.set_pairing_state(false, 0.0, true, "Mazda Greenlight");
    assert!(live_eng.frame().pairing.session.is_expired());
    live_eng.handle_input(KodoInput::CarPlayConnected(true), lt);
    assert!(live_eng.is_pending_carplay_foreground());
    live_eng.handle_input(KodoInput::CarPlayVideoReady(true), lt + 0.02);
    lt += 0.02;
    assert_eq!(live_eng.frame().screen, Screen::CarPlay);
    assert!(!live_eng.frame().pairing.horizon.is_pairing_open());
    assert!(!live_eng.frame().pairing.session.is_expired());
    assert!(live_eng.frame().pairing.visual_session.is_expired());
    assert!(live_eng.frame().pairing.dive_s >= 0.99 && live_eng.frame().pairing.morph_s >= 0.99);

    let mut saw_dissolve = false;
    let mut settled_on_zero_home_w = false;
    for _ in 0..40 {
        lt += dt as f64;
        live_eng.step(dt, lt);
        let f = live_eng.frame();
        if f.screen_w[0] > 0.01 {
            saw_dissolve = true;
            assert!(f.pairing.dive_s >= 0.99 && f.pairing.morph_s >= 0.99);
            assert!(f.pairing.visual_session.is_expired());
        } else {
            settled_on_zero_home_w = true;
            assert_eq!(f.pairing.dive_s, 0.0);
            assert_eq!(f.pairing.morph_s, 0.0);
            assert!(!f.pairing.visual_session.is_expired());
            break;
        }
    }
    assert!(saw_dissolve && settled_on_zero_home_w);

    // 2. Non-live immediate CarPlayConnected(true) path (handle_carplay_connected) also clears
    //    Expired and holds CrossScreen until dissolve completes.
    let mut sim_eng = KodoEngine::new();
    let mut st = step_frames(&mut sim_eng, 60, dt, 0.0);
    sim_eng.handle_input(KodoInput::CarPlayConnected(false), st);
    sim_eng.start_pairing_horizon(Screen::Home, false);
    st = step_frames(&mut sim_eng, 50, dt, st);
    sim_eng.set_pairing_state(false, 0.0, true, "Mazda Greenlight");
    sim_eng.handle_input(KodoInput::CarPlayConnected(true), st);
    assert_eq!(sim_eng.frame().screen, Screen::CarPlay);
    assert!(!sim_eng.frame().pairing.horizon.is_pairing_open());
    assert!(!sim_eng.frame().pairing.session.is_expired());
    assert!(sim_eng.frame().pairing.visual_session.is_expired());
    assert!(sim_eng.frame().pairing.dive_s >= 0.99 && sim_eng.frame().pairing.morph_s >= 0.99);
    let _ = step_frames(&mut sim_eng, 40, dt, st);
    assert_eq!(sim_eng.frame().pairing.dive_s, 0.0);
    assert_eq!(sim_eng.frame().pairing.morph_s, 0.0);
    assert!(!sim_eng.frame().pairing.visual_session.is_expired());
}

#[test]
fn pairing_idle_latched_dismiss_blocks_late_expired_echo() {
    let dt = 1.0 / 60.0;

    // Idle-latched dismiss blocks a late expired=true daemon echo from flashing "Pairing timed out".
    let mut idle_eng = KodoEngine::new_live();
    let mut it = step_frames(&mut idle_eng, 60, dt, 0.0);
    idle_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), it);
    it = step_frames(&mut idle_eng, 50, dt, it);
    idle_eng.set_pairing_state(false, 0.0, false, "Mazda Greenlight");
    assert!(!idle_eng.frame().pairing.session.is_active());
    idle_eng.handle_input(KodoInput::KeyPress(HardKey::Back), it);
    assert!(!idle_eng.frame().pairing.horizon.is_pairing_open());
    for i in 0..60 {
        it += dt as f64;
        if i == 2 {
            idle_eng.set_pairing_state(false, 0.0, true, "Mazda Greenlight");
        }
        idle_eng.step(dt, it);
        if idle_eng.frame().pairing.dive_s > 0.01 {
            assert!(
                !idle_eng.frame().pairing.visual_session.is_expired(),
                "Idle-latched dismiss must block late expired=true echo on frame {i}"
            );
        }
    }
    assert_eq!(idle_eng.frame().pairing.morph_s, 0.0);
}

#[test]
fn sticky_primary_fresh_pair_holds_30s_and_stays_primary_over_earlier_mac() {
    let dt = 1.0 / 60.0;
    let mac_se = StackStr::from_str_trunc("58:E2:00:00:00:01");
    let mac_17 = StackStr::from_str_trunc("E4:53:00:00:00:17");

    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    let mut t = step_frames(&mut eng, 60, dt, 0.0);

    // Existing phone at alphabetically earlier MAC (slot 0).
    eng.set_paired_devices_with_macs(&[PairedDeviceUi::new("iPhone SE", false, false)], &[mac_se]);
    assert_eq!(eng.primary_display_device_index(), Some(0));

    // Fresh pair on iPhone 17 arrives BEFORE BlueZ adds it to paired_devices (out-of-order edge).
    eng.on_new_bt_device_paired_with_mac(Some("E4:53:00:00:00:17"), Some("Alexander's iPhone"));
    assert!(eng.frame().pairing.just_paired_hint);
    assert_eq!(
        eng.frame().carplay.device_name.as_str(),
        "Alexander's iPhone"
    );

    // Stale BlueZ snapshot (still only iPhone SE) must NOT wipe the unseen 30 s hold or primary.
    eng.set_paired_devices_with_macs(&[PairedDeviceUi::new("iPhone SE", true, false)], &[mac_se]);
    assert!(eng.frame().pairing.just_paired_hint);
    assert_eq!(
        eng.frame().carplay.device_name.as_str(),
        "Alexander's iPhone"
    );

    // Authoritative BlueZ list sorted alphabetically by MAC places iPhone 17 at slot 1.
    eng.set_paired_devices_with_macs(
        &[
            PairedDeviceUi::new("iPhone SE", true, false),
            PairedDeviceUi::new("Alexander's iPhone", true, false),
        ],
        &[mac_se, mac_17],
    );
    assert_eq!(eng.primary_display_device_index(), Some(1));
    assert!(eng.is_device_carplay_connecting(1));

    // At t + 4 s, both phones drop BT ACL: iPhone SE must NOT hijack connecting_hold, and
    // iPhone 17's 30 s fresh-pair hold must NOT shrink down to 10 s!
    t = step_frames(&mut eng, 240, dt, t); // 4.0 s
    eng.set_paired_devices_with_macs(
        &[
            PairedDeviceUi::new("iPhone SE", false, false),
            PairedDeviceUi::new("Alexander's iPhone", false, false),
        ],
        &[mac_se, mac_17],
    );
    t = step_frames(&mut eng, 840, dt, t); // 18.0 s total (> 10 s, < 30 s)
    assert_eq!(eng.primary_display_device_index(), Some(1));
    assert!(eng.is_device_carplay_connecting(1));
    assert!(!eng.is_device_carplay_connecting(0));
    assert!(eng.frame().pairing.just_paired_hint);

    // After 30 s FRESH_PAIR_HANDOFF_HOLD_SECS expires, status settles to Paired while Home Stop 0
    // STAYS sticky on slot 1 (Alexander's iPhone), never snapping back to iPhone SE (slot 0)!
    let _ = step_frames(&mut eng, 780, dt, t); // 31.0 s total (> 30.0 s)
    assert!(!eng.is_device_carplay_connecting(1));
    assert!(!eng.frame().pairing.just_paired_hint);
    assert_eq!(eng.primary_display_device_index(), Some(1));
    assert_eq!(
        eng.frame().carplay.device_name.as_str(),
        "Alexander's iPhone"
    );
}

#[test]
fn sticky_primary_explicit_connect_wireless_session_and_wired_usb_isolation() {
    let dt = 1.0 / 60.0;
    let mac_se = StackStr::from_str_trunc("58:E2:00:00:00:01");
    let mac_17 = StackStr::from_str_trunc("E4:53:00:00:00:17");

    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    let mut t = step_frames(&mut eng, 60, dt, 0.0);
    eng.set_paired_devices_with_macs(
        &[
            PairedDeviceUi::new("iPhone SE", false, false),
            PairedDeviceUi::new("Alexander's iPhone", false, false),
        ],
        &[mac_se, mac_17],
    );
    assert_eq!(eng.primary_display_device_index(), Some(0));

    // 1. Explicit Connect on slot 1 uses normal 10 s hold (NOT 30 s) and stays sticky afterward.
    eng.initiate_connect_device(1, true);
    assert_eq!(eng.primary_display_device_index(), Some(1));
    assert!(eng.is_device_carplay_connecting(1));
    t = step_frames(&mut eng, 630, dt, t); // 10.5 s (> 10 s)
    assert!(!eng.is_device_carplay_connecting(1));
    assert_eq!(eng.primary_display_device_index(), Some(1));

    // 2. Wireless CarPlay session on slot 0 updates sticky primary to slot 0 across disconnect.
    eng.set_carplay_session_identity(CarPlaySessionIdentity::Wireless {
        bt_mac: Some(mac_se),
    });
    eng.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("iPhone SE")),
        t,
    );
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    assert_eq!(eng.primary_display_device_index(), Some(0));
    eng.handle_input(KodoInput::CarPlayConnected(false), t + 1.0);
    assert_eq!(eng.primary_display_device_index(), Some(0));

    // 3. Wireless CarPlay session on slot 1 moves sticky primary to slot 1; subsequent Wired USB
    //    session MUST NOT overwrite wireless preferred primary!
    eng.set_carplay_session_identity(CarPlaySessionIdentity::Wireless {
        bt_mac: Some(mac_17),
    });
    eng.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("Alexander's iPhone")),
        t + 2.0,
    );
    eng.handle_input(KodoInput::CarPlayConnected(true), t + 2.0);
    eng.handle_input(KodoInput::CarPlayConnected(false), t + 3.0);
    assert_eq!(eng.primary_display_device_index(), Some(1));

    // Wired USB connect AND exact daemon disconnect sequence (session_identity -> Unknown before
    // CarPlayDeviceName + CarPlayConnected(false), even sharing paired slot 0's name "iPhone SE")
    // MUST NOT clobber wireless preferred primary (slot 1)!
    eng.set_carplay_session_identity(CarPlaySessionIdentity::WiredUsb);
    eng.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("iPhone SE")),
        t + 4.0,
    );
    eng.handle_input(KodoInput::CarPlayConnected(true), t + 4.0);
    assert!(!eng.is_device_carplay_connected(0));
    assert!(!eng.is_device_carplay_connected(1));
    eng.set_carplay_session_identity(CarPlaySessionIdentity::Unknown);
    eng.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("iPhone SE")),
        t + 5.0,
    );
    eng.handle_input(KodoInput::CarPlayConnected(false), t + 5.0);
    assert_eq!(eng.primary_display_device_index(), Some(1));
    assert_eq!(
        eng.frame().carplay.device_name.as_str(),
        "Alexander's iPhone"
    );
}

#[test]
fn sticky_primary_duplicate_names_forget_clear_and_immediate_hold_cancel() {
    let dt = 1.0 / 60.0;
    let mac_a = StackStr::from_str_trunc("02:00:00:00:00:AA");
    let mac_b = StackStr::from_str_trunc("02:00:00:00:00:BB");

    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    let t = step_frames(&mut eng, 60, dt, 0.0);
    eng.set_paired_devices_with_macs(
        &[
            PairedDeviceUi::new("iPhone", false, false),
            PairedDeviceUi::new("iPhone", false, false),
        ],
        &[mac_a, mac_b],
    );

    // 1. Fresh-pair duplicate-named phone B (..:BB) targets ONLY slot 1 via MAC.
    eng.on_new_bt_device_paired_with_mac(Some("02:00:00:00:00:BB"), Some("iPhone"));
    assert!(!eng.is_device_carplay_connecting(0));
    assert!(eng.is_device_carplay_connecting(1));
    assert_eq!(eng.primary_display_device_index(), Some(1));

    // 2. Forgetting unrelated duplicate-named phone A (..:AA) preserves phone B's 30 s hold.
    eng.forget_paired_device_immediate(0, StackStr::from_str_trunc("iPhone"));
    assert_eq!(eng.paired_devices().len(), 1);
    assert!(eng.is_device_carplay_connecting(0));
    assert!(eng.frame().pairing.just_paired_hint);

    // 3. Re-add both; cancel_connecting_device clears 30 s hold immediately while keeping sticky B.
    eng.set_paired_devices_with_macs(
        &[
            PairedDeviceUi::new("iPhone", false, false),
            PairedDeviceUi::new("iPhone", false, false),
        ],
        &[mac_a, mac_b],
    );
    eng.on_new_bt_device_paired_with_mac(Some("02:00:00:00:00:BB"), Some("iPhone"));
    assert!(eng.cancel_connecting_device());
    assert!(!eng.is_device_carplay_connecting(1));
    assert!(!eng.frame().pairing.just_paired_hint);
    assert_eq!(eng.primary_display_device_index(), Some(1));

    // 4. Forgetting preferred phone B clears preference and falls back cleanly to phone A.
    eng.forget_paired_device_immediate(1, StackStr::from_str_trunc("iPhone"));
    assert_eq!(eng.primary_display_device_index(), Some(0));

    // 5. Remote removal of preferred phone via set_paired_devices_with_macs clears preference,
    //    and ClearPairings confirm clears both fresh-pair hold and preference cleanly.
    eng.set_paired_devices_with_macs(
        &[
            PairedDeviceUi::new("iPhone", false, false),
            PairedDeviceUi::new("iPhone", false, false),
        ],
        &[mac_a, mac_b],
    );
    eng.initiate_connect_device(1, true);
    eng.set_paired_devices_with_macs(&[PairedDeviceUi::new("iPhone", false, false)], &[mac_a]);
    assert!(!eng.is_device_carplay_connecting(0));
    assert_eq!(eng.primary_display_device_index(), Some(0));

    eng.set_paired_devices_with_macs(
        &[
            PairedDeviceUi::new("iPhone", false, false),
            PairedDeviceUi::new("iPhone", false, false),
        ],
        &[mac_a, mac_b],
    );
    assert_eq!(eng.primary_display_device_index(), Some(0));
    eng.on_new_bt_device_paired_with_mac(Some("02:00:00:00:00:BB"), Some("iPhone"));
    eng.open_confirm(ConfirmKind::ClearPairings);
    eng.handle_input(KodoInput::CommanderRotate(1), t + 0.1);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), t + 0.2);
    assert!(!eng.is_device_carplay_connecting(1));
    assert!(!eng.frame().pairing.just_paired_hint);
    assert_eq!(eng.primary_display_device_index(), Some(0));
}

#[test]
fn sticky_primary_two_phone_hotswap_and_out_of_order_live_wireless_snapshot() {
    let dt = 1.0 / 60.0;
    let mac_a = StackStr::from_str_trunc("58:E2:00:00:00:01");
    let mac_b = StackStr::from_str_trunc("E4:53:00:00:00:17");

    // 1. Two-phone hot-swap: Phone A is live on Wireless CarPlay -> driver explicitly connects
    //    Phone B -> Phone A disconnects -> after Phone B's 10 s hold expires OR is cancelled,
    //    primary MUST stay sticky on Phone B (slot 1), never snapping back to Phone A!
    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    let mut t = step_frames(&mut eng, 60, dt, 0.0);
    eng.set_paired_devices_with_macs(
        &[
            PairedDeviceUi::new("iPhone SE", false, false),
            PairedDeviceUi::new("Alexander's iPhone", false, false),
        ],
        &[mac_a, mac_b],
    );
    eng.set_carplay_session_identity(CarPlaySessionIdentity::Wireless {
        bt_mac: Some(mac_a),
    });
    eng.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("iPhone SE")),
        t,
    );
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    assert_eq!(eng.preferred_primary_mac(), Some("58:E2:00:00:00:01"));

    eng.initiate_connect_device(1, true);
    assert_eq!(eng.preferred_primary_mac(), Some("E4:53:00:00:00:17"));
    assert_eq!(eng.preferred_primary_name(), Some("Alexander's iPhone"));
    eng.handle_input(KodoInput::CarPlayConnected(false), t + 0.2);
    t = step_frames(&mut eng, 630, dt, t + 0.2); // > 10 s hold expiry
    assert!(!eng.is_device_carplay_connecting(1));
    assert_eq!(eng.primary_display_device_index(), Some(1));
    assert_eq!(
        eng.frame().carplay.device_name.as_str(),
        "Alexander's iPhone"
    );

    // Same hot-swap cancelled immediately also keeps Phone B sticky.
    eng.set_carplay_session_identity(CarPlaySessionIdentity::Wireless {
        bt_mac: Some(mac_a),
    });
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    eng.initiate_connect_device(1, true);
    eng.handle_input(KodoInput::CarPlayConnected(false), t + 0.1);
    assert!(eng.cancel_connecting_device());
    assert_eq!(eng.primary_display_device_index(), Some(1));

    // 2. Out-of-order stale BlueZ snapshot while newly bonded Phone B is already live on Wireless
    //    CarPlay MUST NOT wipe preferred_primary; once [Phone A, Phone B] arrives and disconnects,
    //    Home Stop 0 stays sticky on Phone B (slot 1)!
    let mut ooo = KodoEngine::new_live();
    ooo.begin_cold_boot_reveal();
    let t2 = step_frames(&mut ooo, 60, dt, 0.0);
    ooo.set_paired_devices_with_macs(&[PairedDeviceUi::new("iPhone SE", false, false)], &[mac_a]);
    ooo.on_new_bt_device_paired_with_mac(Some("E4:53:00:00:00:17"), Some("Alexander's iPhone"));
    ooo.set_carplay_session_identity(CarPlaySessionIdentity::Wireless {
        bt_mac: Some(mac_b),
    });
    ooo.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("Alexander's iPhone")),
        t2,
    );
    ooo.handle_input(KodoInput::CarPlayConnected(true), t2);
    // Stale BlueZ snapshot arrives before Phone B appears in BlueZ's list:
    ooo.set_paired_devices_with_macs(&[PairedDeviceUi::new("iPhone SE", false, false)], &[mac_a]);
    assert_eq!(ooo.preferred_primary_mac(), Some("E4:53:00:00:00:17"));
    // Updated BlueZ snapshot arrives while wireless CarPlay is still live:
    ooo.set_paired_devices_with_macs(
        &[
            PairedDeviceUi::new("iPhone SE", false, false),
            PairedDeviceUi::new("Alexander's iPhone", false, false),
        ],
        &[mac_a, mac_b],
    );
    assert!(ooo.is_device_carplay_connected(1));
    ooo.handle_input(KodoInput::CarPlayConnected(false), t2 + 1.0);
    assert_eq!(ooo.primary_display_device_index(), Some(1));
    assert_eq!(
        ooo.frame().carplay.device_name.as_str(),
        "Alexander's iPhone"
    );
}

#[test]
fn redundant_carplay_connected_identity_refresh_preserves_pending_foreground() {
    let dt = 1.0 / 60.0;
    let mac = StackStr::from_str_trunc("E4:53:41:B8:C2:05");

    let mut eng = KodoEngine::new_live();
    eng.begin_cold_boot_reveal();
    let t = step_frames(&mut eng, 60, dt, 0.0);
    eng.set_paired_devices_with_macs(
        &[PairedDeviceUi::new("Alexander's iPhone", true, false)],
        &[mac],
    );

    // 1. Fresh first-time pairing arms explicit_launch_pending and dismisses pairing to Home.
    eng.on_new_bt_device_paired_with_mac(
        Some("E4:53:41:B8:C2:05"),
        Some("Alexander\u{2019}s iPhone"),
    );

    // 2. SessionState #1 (bt_mac=None) consumes explicit_launch_pending and arms pending_foreground
    //    waiting for first H.264 IDR (`CarPlayVideoReady(true)`).
    eng.set_carplay_session_identity(CarPlaySessionIdentity::Wireless { bt_mac: None });
    eng.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("Alexander\u{2019}s iPhone")),
        t,
    );
    eng.handle_input(KodoInput::CarPlayConnected(true), t);
    assert!(eng.frame().carplay.live);
    assert!(eng.is_pending_carplay_foreground());
    assert_eq!(eng.frame().screen, Screen::Home);

    // 3. SessionState #2 (+201 ms later, BEFORE first IDR) enriches bt_mac and replays
    //    CarPlayConnected(true): MUST keep pending_foreground armed and promote preferred MAC.
    eng.set_carplay_session_identity(CarPlaySessionIdentity::Wireless { bt_mac: Some(mac) });
    eng.handle_input(
        KodoInput::CarPlayDeviceName(StackStr::from_str_trunc("Alexander\u{2019}s iPhone")),
        t + 0.201,
    );
    eng.handle_input(KodoInput::CarPlayConnected(true), t + 0.201);
    assert!(
        eng.is_pending_carplay_foreground(),
        "in-session CarPlayConnected(true) refresh must not clear pending_foreground"
    );
    assert_eq!(eng.preferred_primary_mac(), Some("E4:53:41:B8:C2:05"));
    assert!(eng.is_device_carplay_connected(0));
    assert_eq!(eng.frame().screen, Screen::Home);

    // 4. First IDR arrives -> sweeps cleanly into Screen::CarPlay!
    eng.handle_input(KodoInput::CarPlayVideoReady(true), t + 0.292);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert!(!eng.is_pending_carplay_foreground());

    // 5. While backgrounded on Settings, a redundant CarPlayConnected(true) must neither hijack
    //    focus nor trigger a duplicate emerald arrival wave.
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), t + 1.0);
    let settled_t = step_frames(&mut eng, 120, dt, t + 1.0);
    let wave_before = eng.cp_wave;
    eng.handle_input(KodoInput::CarPlayConnected(true), settled_t);
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert!(!eng.is_pending_carplay_foreground());
    assert!((eng.cp_wave - wave_before).abs() < 1e-6);

    // 6. Genuine user cancel (CommanderRotate) and CarPlayConnected(false) still clear pending_fg.
    eng.handle_input(KodoInput::CarPlayVideoReady(false), settled_t + 0.1);
    eng.handle_input(KodoInput::CarPlayConnected(false), settled_t + 0.1);
    eng.handle_input(KodoInput::GoScreen(Screen::Home), settled_t + 0.2);
    eng.on_new_bt_device_paired_with_mac(Some("E4:53:41:B8:C2:05"), Some("Alexander's iPhone"));
    eng.handle_input(KodoInput::CarPlayConnected(true), settled_t + 0.3);
    assert!(eng.is_pending_carplay_foreground());
    eng.handle_input(KodoInput::CommanderRotate(1), settled_t + 0.4);
    assert!(!eng.is_pending_carplay_foreground());

    eng.handle_input(KodoInput::CarPlayConnected(false), settled_t + 0.5);
    eng.on_new_bt_device_paired_with_mac(Some("E4:53:41:B8:C2:05"), Some("Alexander's iPhone"));
    eng.handle_input(KodoInput::CarPlayConnected(true), settled_t + 0.6);
    assert!(eng.is_pending_carplay_foreground());
    eng.handle_input(KodoInput::CarPlayConnected(false), settled_t + 0.7);
    assert!(!eng.is_pending_carplay_foreground());
}
