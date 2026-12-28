//! Core Kodo v1.3 preview scenes (01..12) and Live CarPlay Standby / Overlay scenes (13..20).

use greenlight_kodo::renderer::{fill_demo_carplay_rgba, fill_demo_reverse_rgba};
use greenlight_kodo::state::{
    AudioSource, AudioStream, CAT_DISPLAY, ConfirmKind, HOME_STOP_SETTINGS, HardKey, KodoEngine,
    KodoInput, PairedDeviceUi, Screen, StackStr, TouchEventKind, UsbDriveState,
};
use greenlight_kodo::{SCREEN_H, SCREEN_W};

use super::host::{PreviewHarness, step_settled};

pub fn run_core_v13_scenes(
    h: &mut PreviewHarness,
    engine: &mut KodoEngine,
    t: &mut f64,
) -> Result<(), String> {
    // 1. Home Stop 0: CarPlay blurred smoked glass
    h.shot("01-home-carplay", engine)?;

    // 2. Mid-drag 1:1 morph (CarPlay -> FM Radio, live finger drag!)
    engine.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 520.0,
            y: 240.0,
        },
        *t,
    );
    step_settled(engine, 1, t);
    engine.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 380.0,
            y: 240.0,
        },
        *t,
    );
    step_settled(engine, 2, t);
    h.shot("02-home-mid-drag-morph", engine)?;
    engine.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 380.0,
            y: 240.0,
        },
        *t,
    );

    // 3. Home Stop 1: FM Radio (explicitly target Stop 1 regardless of release inertia)
    step_settled(engine, 25, t);
    engine.handle_input(KodoInput::GoScreen(Screen::Home), *t);
    while engine.frame().home_idx < 1 {
        engine.handle_input(KodoInput::CommanderRotate(1), *t);
    }
    while engine.frame().home_idx > 1 {
        engine.handle_input(KodoInput::CommanderRotate(-1), *t);
    }
    step_settled(engine, 55, t);
    assert_eq!(
        engine.frame().home_idx,
        1,
        "Shot 03 must be on Home Stop 1 (FM Radio)"
    );
    h.shot("03-home-fm", engine)?;

    // 4. Home Stop 3: Settings
    while engine.frame().home_idx < HOME_STOP_SETTINGS {
        engine.handle_input(KodoInput::CommanderRotate(1), *t);
    }
    step_settled(engine, 50, t);
    h.shot("04-home-settings", engine)?;

    // 5. Settings Horizon Ridge (Z=2, Honest 4-Category N=4 Ridge x=130,310,490,670 -> Display)
    engine.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), *t);
    engine.handle_input(KodoInput::CommanderRotate(1), *t); // Audio -> Display (cat 1)
    assert_eq!(engine.frame().set_cat_idx, CAT_DISPLAY);
    step_settled(engine, 50, t);
    h.shot("05-settings-ridge", engine)?;

    // 6. Settings Valley Upright + Inline 3-Strand Living Silk Slider (Display -> Night Trim)
    engine.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), *t); // enter Display pane
    step_settled(engine, 20, t);
    engine.handle_input(KodoInput::CommanderRotate(1), *t); // row 1 = Night Trim slider
    step_settled(engine, 20, t);
    engine.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), *t); // expand Night Trim silk
    engine.handle_input(KodoInput::CommanderRotate(1), *t); // +1 trim
    step_settled(engine, 40, t);
    h.shot("06-settings-inline-slider", engine)?;

    // 7. FM Radio (91.5 KUSC · 7-strand woven silk + 6 starlight preset nodes)
    engine.handle_input(KodoInput::GoScreen(Screen::Fm), *t);
    engine.handle_input(KodoInput::SetAudioSource(AudioSource::Fm), *t);
    step_settled(engine, 55, t);
    h.shot("07-fm-radio", engine)?;

    // 8. USB Lossless Audio (Tycho · Awake · 24-BIT FLAC)
    engine.handle_input(KodoInput::SetAudioSource(AudioSource::Usb), *t);
    step_settled(engine, 55, t);
    h.shot("08-usb-audio", engine)?;

    // 9. CarPlay Primary (Z=0) + Volume Overlay (Nav stream)
    engine.handle_input(KodoInput::GoScreen(Screen::CarPlay), *t);
    step_settled(engine, 55, t);
    engine.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Nav,
            latched_stream: AudioStream::Nav,
            level: 30,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        *t,
    );
    step_settled(engine, 20, t);
    h.shot("09-carplay-volume-nav", engine)?;

    // Let volume overlay auto-dismiss (2.0s timer) before Reverse & Daylight shots
    step_settled(engine, 160, t);

    // 10. Instant 0ms FMVSS 111 Reverse Camera Cut with Dynamic Curved Silk Guides
    engine.handle_input(KodoInput::ReverseChanged { engaged: true }, *t);
    engine.handle_input(KodoInput::SteeringAngleDeg(-14.0), *t);
    step_settled(engine, 1, t); // literally 1 frame — proves 0ms cut!
    h.shot("10-reverse-camera-0ms", engine)?;
    engine.handle_input(KodoInput::ReverseChanged { engaged: false }, *t);

    // 11. Daylight Mode (VIP 0x00e0 glare contrast boost) on Home Stop 0
    let mut day_cp = vec![0u8; (SCREEN_W * SCREEN_H * 4) as usize];
    fill_demo_carplay_rgba(&mut day_cp, true);
    h.renderer.upload_carplay_rgba(&day_cp);
    let mut day_rev = vec![0u8; (SCREEN_W * SCREEN_H * 4) as usize];
    fill_demo_reverse_rgba(&mut day_rev, true);
    h.renderer.upload_reverse_rgba(&day_rev);
    engine.handle_input(KodoInput::GoScreen(Screen::Home), *t);
    while engine.frame().home_idx > 0 {
        engine.handle_input(KodoInput::CommanderRotate(-1), *t);
    }
    engine.handle_input(KodoInput::IlluminationChanged { day_mode: true }, *t);
    step_settled(engine, 65, t);
    h.shot("11-daylight-home", engine)?;

    // 12. Settings (Z=2) with Active Phone Call Advisory Timer centered at (400, 34)
    let mut night_cp = vec![0u8; (SCREEN_W * SCREEN_H * 4) as usize];
    fill_demo_carplay_rgba(&mut night_cp, false);
    h.renderer.upload_carplay_rgba(&night_cp);
    engine.handle_input(KodoInput::IlluminationChanged { day_mode: false }, *t);
    engine.handle_input(KodoInput::GoScreen(Screen::Settings), *t);
    engine.handle_input(KodoInput::ActiveAudioStreamChanged(AudioStream::Phone), *t);
    // Advance call timer to 02:05 (2500 steps * 0.05s = 125s) while springs settle
    for _ in 0..2500 {
        *t += 0.05;
        engine.step(0.05, *t);
    }
    h.shot("12-settings-mid-call-timer", engine)?;
    engine.handle_input(KodoInput::ActiveAudioStreamChanged(AudioStream::Music), *t);
    engine.handle_input(KodoInput::GoScreen(Screen::Home), *t);
    step_settled(engine, 50, t);
    Ok(())
}

pub fn run_live_standby_scenes(h: &mut PreviewHarness) -> Result<(), String> {
    let mut live_eng = KodoEngine::new_live();
    let mut lt = 0.0f64;
    step_settled(&mut live_eng, 90, &mut lt);

    // 13. Cold First-Boot Home Stop 0: "No iPhone Paired" / "Push to Pair"
    h.shot("13-home-no-iphone-paired", &live_eng)?;

    // Give live_eng a real synced wall clock for the remaining Z=2 Standby & Overlay shots
    live_eng.handle_input(
        KodoInput::ClockSync {
            hour_24: 9,
            minute: 41,
            date_label: StackStr::from_str_trunc("SAT · DEC 5"),
            clock_valid: true,
            outside_temp_f: None,
        },
        lt,
    );

    // 14. CarPlay Standby Mode 1: 120 s Timed BT Discoverability (1:48 remaining whisper)
    live_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), lt);
    live_eng.set_pairing_state(true, 108.0, false, "Mazda Greenlight");
    step_settled(&mut live_eng, 55, &mut lt);
    live_eng.set_pairing_state(true, 108.0, false, "Mazda Greenlight");
    h.shot("14-carplay-pairing-120s", &live_eng)?;

    // 15. Reusable Zero-Box Focus Confirmation Overlay: 6-Digit SSP "482  910" (default Pair!)
    live_eng.handle_input(
        KodoInput::SspConfirmRequest {
            device_name: StackStr::from_str_trunc("Sarah's iPhone"),
            passkey: 482_910,
        },
        lt,
    );
    step_settled(&mut live_eng, 35, &mut lt);
    h.shot("15-ssp-confirm-overlay", &live_eng)?;
    live_eng.handle_input(KodoInput::SspConfirmCleared, lt);
    step_settled(&mut live_eng, 25, &mut lt);

    // 16. CarPlay Standby Mode 2: 1+ Paired Devices List + "Pair New iPhone ›"
    live_eng.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", false, true),
        PairedDeviceUi::new("Sarah's iPhone", false, false),
    ]);
    live_eng.handle_input(KodoInput::GoScreen(Screen::Home), lt);
    step_settled(&mut live_eng, 20, &mut lt);
    live_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), lt);
    step_settled(&mut live_eng, 55, &mut lt);
    h.shot("16-carplay-standby-devices", &live_eng)?;

    // 17. CarPlay Standby Mode 3: Calm Amber Hardware / MFi Fault + "Retry CarPlay"
    live_eng.handle_input(
        KodoInput::CarPlayFault(Some(StackStr::from_str_trunc("Wi-Fi / MFi Auth Fault"))),
        lt,
    );
    step_settled(&mut live_eng, 35, &mut lt);
    h.shot("17-carplay-fault", &live_eng)?;
    live_eng.handle_input(KodoInput::CarPlayFault(None), lt);

    // 18. Reusable Zero-Box Focus Confirmation Overlay: "Reboot to Stock Mazda?" (default Cancel!)
    live_eng.handle_input(KodoInput::GoScreen(Screen::Settings), lt);
    for _ in 0..3 {
        live_eng.handle_input(KodoInput::CommanderRotate(1), lt);
    }
    step_settled(&mut live_eng, 35, &mut lt);
    live_eng.open_confirm(ConfirmKind::RebootToStock);
    step_settled(&mut live_eng, 35, &mut lt);
    h.shot("18-reboot-confirm-overlay", &live_eng)?;
    live_eng.cancel_confirm();
    step_settled(&mut live_eng, 20, &mut lt);

    // 19. USB Audio Empty / Unplugged State ("No USB Drive Connected" + 0.14 sapphire silk)
    live_eng.set_usb_tracks(UsbDriveState::Unplugged, &[]);
    live_eng.handle_input(KodoInput::GoScreen(Screen::Fm), lt);
    live_eng.handle_input(KodoInput::SetAudioSource(AudioSource::Usb), lt);
    step_settled(&mut live_eng, 55, &mut lt);
    h.shot("19-usb-empty-state", &live_eng)?;

    // 20. FMVSS 111 Degraded Reverse No-Signal State (pure black, ZERO guides, quiet "R" only)
    let black_rev = [0u8, 0, 0, 255].repeat((SCREEN_W * SCREEN_H) as usize);
    h.renderer.upload_reverse_rgba(&black_rev);
    live_eng.handle_input(KodoInput::CameraSignalChanged(false), lt);
    live_eng.handle_input(KodoInput::ReverseChanged { engaged: true }, lt);
    step_settled(&mut live_eng, 1, &mut lt);
    h.shot("20-reverse-no-signal", &live_eng)?;
    live_eng.handle_input(KodoInput::ReverseChanged { engaged: false }, lt);
    Ok(())
}
