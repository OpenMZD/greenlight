//! Spatial Device Horizon (49..54), Drive #7 polish (55..66), Drive #8 transitions (67..73),
//! and Settings -> Phones inline expansion (85..87) preview scenes.

use greenlight_kodo::state::{
    HardKey, KodoEngine, KodoInput, PairedDeviceUi, Screen, SettingCategoryId, StackStr,
};

use super::host::{PreviewHarness, step_settled};

fn clock_dec7() -> KodoInput {
    KodoInput::ClockSync {
        hour_24: 10,
        minute: 14,
        date_label: StackStr::from_str_trunc("SUN · DEC 7"),
        clock_valid: true,
        outside_temp_f: Some(46),
    }
}

pub fn run_spatial_horizon_scenes(h: &mut PreviewHarness) -> Result<(), String> {
    let mut bt_t = 100.0f64;
    let mut bt_eng = KodoEngine::new_live();
    bt_eng.handle_input(clock_dec7(), bt_t);
    h.renderer.reset_carplay_to_black();
    step_settled(&mut bt_eng, 40, &mut bt_t);

    // 49. Home Stop 0 with 0 phones paired
    h.shot("49-spatial-home-0-phones", &bt_eng)?;

    // 50. Home Stop 0 with 1 phone paired (clean collapse — NO downward chevron!)
    bt_eng.set_paired_devices(&[PairedDeviceUi::new("Alex's iPhone", true, false)]);
    bt_eng.handle_input(KodoInput::CarPlayConnected(true), bt_t);
    bt_eng.handle_input(KodoInput::GoScreen(Screen::Home), bt_t);
    h.renderer.seed_demo_textures(false);
    step_settled(&mut bt_eng, 55, &mut bt_t);
    h.shot("50-spatial-home-1-phone-collapse", &bt_eng)?;

    // 51. Home Stop 0 with 2+ phones paired
    bt_eng.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", true, false),
        PairedDeviceUi::new("Sarah's iPhone", false, false),
    ]);
    step_settled(&mut bt_eng, 20, &mut bt_t);
    h.shot("51-spatial-home-2-phones-chevron", &bt_eng)?;

    // 52. Spatial Device Horizon via Mazda Down-Bump — Connected phone hero
    bt_eng.handle_input(KodoInput::KeyPress(HardKey::Down), bt_t);
    step_settled(&mut bt_eng, 55, &mut bt_t);
    h.shot("52-spatial-device-horizon-connected", &bt_eng)?;

    // 53. Spatial Device Horizon rotated to idle phone
    bt_eng.handle_input(KodoInput::CommanderRotate(1), bt_t);
    step_settled(&mut bt_eng, 50, &mut bt_t);
    h.shot("53-spatial-device-horizon-idle-phone", &bt_eng)?;

    // 54. Spatial Device Horizon rotated to "Pair Phone" stop
    bt_eng.handle_input(KodoInput::CommanderRotate(1), bt_t);
    step_settled(&mut bt_eng, 50, &mut bt_t);
    h.shot("54-spatial-device-horizon-pair-stop", &bt_eng)?;
    Ok(())
}

pub fn run_drive7_polish_scenes(h: &mut PreviewHarness) -> Result<(), String> {
    let mut d7_t = 200.0f64;
    let mut d7 = KodoEngine::new_live();
    d7.handle_input(clock_dec7(), d7_t);
    d7.handle_input(KodoInput::CarPlayConnected(true), d7_t);
    d7.handle_input(KodoInput::GoScreen(Screen::Home), d7_t);
    h.renderer.seed_demo_textures(false);
    step_settled(&mut d7, 60, &mut d7_t);

    // 55. Lush Home blurred CarPlay (Night)
    h.shot("55-drive7-home-blur-night", &d7)?;

    // 56. Lush Home blurred CarPlay (Day)
    h.renderer.seed_demo_textures(true);
    d7.handle_input(KodoInput::IlluminationChanged { day_mode: true }, d7_t);
    step_settled(&mut d7, 60, &mut d7_t);
    h.shot("56-drive7-home-blur-day", &d7)?;

    // 57. Retained Home CarPlay blur across transient DMABUF detach (Night)
    h.renderer.seed_demo_textures(false);
    d7.handle_input(KodoInput::IlluminationChanged { day_mode: false }, d7_t);
    step_settled(&mut d7, 60, &mut d7_t);
    h.renderer
        .snapshot_carplay_blur_before_detach(d7.frame().day_w);
    h.renderer.set_external_carplay_texture(None);
    h.shot("57-drive7-home-blur-retained", &d7)?;

    // 58..59. StandbyMode::Pairing active & paused Bluetooth rune emblem
    let mut d7_pair = KodoEngine::new_live();
    d7_pair.handle_input(clock_dec7(), d7_t);
    step_settled(&mut d7_pair, 20, &mut d7_t);
    d7_pair.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), d7_t);
    step_settled(&mut d7_pair, 60, &mut d7_t);
    h.shot("58-drive7-standby-bt-pairing-rune", &d7_pair)?;

    d7_pair.set_pairing_state(false, 0.0, true, "Mazda Greenlight");
    step_settled(&mut d7_pair, 20, &mut d7_t);
    h.shot("59-drive7-standby-bt-paused", &d7_pair)?;

    // 60..61. Maps optional-SD empty state (Night & Day)
    h.renderer.reset_carplay_to_black();
    let mut d7_maps = KodoEngine::new_live();
    d7_maps.handle_input(clock_dec7(), d7_t);
    d7_maps.handle_input(KodoInput::GoScreen(Screen::Maps), d7_t);
    step_settled(&mut d7_maps, 65, &mut d7_t);
    h.shot_map("60-drive7-maps-empty-roads-night", &d7_maps, None)?;

    d7_maps.handle_input(KodoInput::IlluminationChanged { day_mode: true }, d7_t);
    step_settled(&mut d7_maps, 65, &mut d7_t);
    h.shot_map("61-drive7-maps-empty-roads-day", &d7_maps, None)?;

    // 62..64. Reverse entry dimming veil -> fade-in -> exit crossfade
    h.renderer.seed_demo_textures(false);
    d7.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: false,
            warming_up: true,
        },
        d7_t,
    );
    d7.handle_input(KodoInput::ReverseChanged { engaged: true }, d7_t);
    step_settled(&mut d7, 5, &mut d7_t);
    h.shot("62-drive7-reverse-entry-veil", &d7)?;

    d7.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        d7_t,
    );
    step_settled(&mut d7, 3, &mut d7_t);
    h.shot("63-drive7-reverse-fadein-50ms", &d7)?;

    step_settled(&mut d7, 15, &mut d7_t);
    d7.handle_input(KodoInput::ReverseChanged { engaged: false }, d7_t);
    step_settled(&mut d7, 5, &mut d7_t);
    h.shot("64-drive7-reverse-exit-crossfade", &d7)?;

    // 65..66. ACC-OFF Horizon Exhale
    step_settled(&mut d7, 20, &mut d7_t);
    d7.handle_input(KodoInput::WakeSleep { awake: false }, d7_t);
    step_settled(&mut d7, 5, &mut d7_t);
    h.shot("65-drive7-acc-off-exhale-83ms", &d7)?;
    step_settled(&mut d7, 5, &mut d7_t);
    h.shot("66-drive7-acc-off-exhale-166ms", &d7)?;
    Ok(())
}

pub fn run_drive8_transition_scenes(h: &mut PreviewHarness) -> Result<(), String> {
    let mut d8_t = 300.0f64;
    let mut d8 = KodoEngine::new_live();
    d8.handle_input(clock_dec7(), d8_t);
    d8.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", true, false),
        PairedDeviceUi::new("Sarah's iPhone", false, false),
    ]);
    h.renderer.reset_carplay_to_black();
    step_settled(&mut d8, 25, &mut d8_t);

    // 67. Bloomed In-Place Pairing View on the exact same Curved Horizon
    d8.handle_input(KodoInput::KeyPress(HardKey::Down), d8_t);
    d8.handle_input(KodoInput::CommanderRotate(2), d8_t);
    d8.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), d8_t);
    step_settled(&mut d8, 55, &mut d8_t);
    h.shot("67-spatial-inplace-pairing-bloom", &d8)?;

    // 68. Settings -> Phones resting clean rows
    d8.handle_input(KodoInput::KeyPress(HardKey::Home), d8_t);
    d8.handle_input(KodoInput::CarPlayConnected(true), d8_t);
    d8.set_system_telemetry(
        "Live USB · Persistent",
        "v1.0.0 · i.MX6Q",
        "Online",
        "Connected · 60 FPS",
    );
    d8.handle_input(KodoInput::GoScreen(Screen::Settings), d8_t);
    d8.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::CarPlay),
        d8_t,
    );
    d8.handle_input(KodoInput::KeyPress(HardKey::Down), d8_t);
    d8.handle_input(KodoInput::CommanderRotate(1), d8_t);
    step_settled(&mut d8, 45, &mut d8_t);
    h.shot("68-settings-phones-clean-rows", &d8)?;

    // 69. CarPlay -> Reverse 200 ms single-pass optical crossfade
    h.renderer.seed_demo_textures(false);
    d8.handle_input(KodoInput::KeyPress(HardKey::Back), d8_t);
    d8.handle_input(KodoInput::CarPlayConnected(true), d8_t);
    d8.handle_input(KodoInput::CarPlayVideoReady(true), d8_t);
    d8.handle_input(KodoInput::GoScreen(Screen::CarPlay), d8_t);
    step_settled(&mut d8, 30, &mut d8_t);
    h.render(&d8);
    d8.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: false,
            warming_up: true,
        },
        d8_t,
    );
    d8.handle_input(KodoInput::ReverseChanged { engaged: true }, d8_t);
    step_settled(&mut d8, 10, &mut d8_t);
    d8.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        d8_t,
    );
    for _ in 0..3 {
        d8_t += 1.0 / 60.0;
        d8.step(1.0 / 60.0, d8_t);
        h.render(&d8);
    }
    h.shot("69-drive8-reverse-entry-singlepass-50ms", &d8)?;

    // 70. Reverse Exit Phase 2 HoldingCarPlay
    step_settled(&mut d8, 16, &mut d8_t);
    h.render(&d8);
    d8.handle_input(KodoInput::CarPlayVideoReady(false), d8_t);
    d8.handle_input(KodoInput::ReverseChanged { engaged: false }, d8_t);
    for _ in 0..12 {
        d8_t += 1.0 / 60.0;
        d8.step(1.0 / 60.0, d8_t);
        h.render(&d8);
    }
    h.shot("70-drive8-reverse-exit-blur-hold", &d8)?;

    // 71. Reverse Exit Phase 3 UnblurringCarPlay
    d8.handle_input(KodoInput::CarPlayVideoReady(true), d8_t);
    for _ in 0..5 {
        d8_t += 1.0 / 60.0;
        d8.step(1.0 / 60.0, d8_t);
        h.render(&d8);
    }
    h.shot("71-drive8-reverse-exit-unblur-carplay", &d8)?;

    // 72..73. Home -> CarPlay mid-exhale & blurred CarPlay hold awaiting fresh IDR
    step_settled(&mut d8, 16, &mut d8_t);
    d8.handle_input(KodoInput::GoScreen(Screen::Home), d8_t);
    step_settled(&mut d8, 35, &mut d8_t);
    h.render(&d8);
    h.renderer
        .snapshot_carplay_blur_before_detach(d8.frame().day_w);
    h.renderer.set_external_carplay_texture(None);
    d8.handle_input(KodoInput::CarPlayVideoReady(false), d8_t);
    d8.handle_input(KodoInput::GoScreen(Screen::CarPlay), d8_t);
    for _ in 0..5 {
        d8_t += 1.0 / 60.0;
        d8.step(1.0 / 60.0, d8_t);
        h.render(&d8);
    }
    h.shot("72-drive8-home-to-carplay-exhale-83ms", &d8)?;
    for _ in 0..10 {
        d8_t += 1.0 / 60.0;
        d8.step(1.0 / 60.0, d8_t);
        h.render(&d8);
    }
    h.shot("73-drive8-home-to-carplay-blur-hold", &d8)?;
    Ok(())
}

pub fn run_phones_inline_scenes(h: &mut PreviewHarness) -> Result<(), String> {
    let mut sp_t = 500.0f64;
    let mut sp = KodoEngine::new_live();
    sp.handle_input(clock_dec7(), sp_t);
    sp.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", true, false),
        PairedDeviceUi::new("Sarah's iPhone", false, false),
    ]);
    sp.handle_input(KodoInput::CarPlayConnected(true), sp_t);
    sp.set_system_telemetry(
        "Live USB · Persistent",
        "v1.0.0 · i.MX6Q",
        "Online",
        "Connected · 60 FPS",
    );
    h.renderer.reset_carplay_to_black();
    sp.handle_input(KodoInput::GoScreen(Screen::Settings), sp_t);
    sp.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::CarPlay),
        sp_t,
    );
    sp.handle_input(KodoInput::KeyPress(HardKey::Down), sp_t);
    sp.handle_input(KodoInput::CommanderRotate(1), sp_t);
    sp.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), sp_t);
    step_settled(&mut sp, 45, &mut sp_t);

    // 85. Settings -> Phones Inline Expanded — Left ("Disconnect") focused
    h.shot("85-settings-phones-inline-disconnect", &sp)?;

    // 86. Settings -> Phones Inline Expanded — Right (instant 1-push "Forget") focused
    sp.handle_input(KodoInput::CommanderRotate(1), sp_t);
    step_settled(&mut sp, 35, &mut sp_t);
    h.shot("86-settings-phones-inline-forget-amber", &sp)?;

    // 87. Spatial Device Horizon mid-connect
    let mut sp_conn = KodoEngine::new_live();
    sp_conn.handle_input(clock_dec7(), sp_t);
    sp_conn.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", false, false),
        PairedDeviceUi::new("Sarah's iPhone", false, false),
    ]);
    step_settled(&mut sp_conn, 25, &mut sp_t);
    sp_conn.handle_input(KodoInput::KeyPress(HardKey::Down), sp_t);
    sp_conn.handle_input(KodoInput::CommanderRotate(1), sp_t);
    sp_conn.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), sp_t);
    step_settled(&mut sp_conn, 42, &mut sp_t);
    h.shot("87-spatial-device-horizon-connecting", &sp_conn)?;
    Ok(())
}
