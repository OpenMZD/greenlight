//! Sculpted Right Crescent Volume HUD preview scenes (74..84 and 88..90).

use greenlight_kodo::state::{
    AudioStream, KodoEngine, KodoInput, PairedDeviceUi, Screen, StackStr,
};

use super::host::{PreviewHarness, step_settled};

fn vol_sync(
    stream: AudioStream,
    level: u8,
    music_muted: bool,
    show_overlay: bool,
    is_user_mute: bool,
) -> KodoInput {
    KodoInput::VolumeUiSync {
        display_stream: stream,
        latched_stream: stream,
        level,
        music_muted,
        show_overlay,
        is_user_mute,
    }
}

pub fn run_volume_hud_scenes(h: &mut PreviewHarness, day_maps_rgba: &[u8]) -> Result<(), String> {
    let mut v_t = 400.0f64;
    let mut vol_eng = KodoEngine::new_live();
    vol_eng.handle_input(KodoInput::CarPlayConnected(true), v_t);
    vol_eng.handle_input(KodoInput::CarPlayVideoReady(true), v_t);
    vol_eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), v_t);
    step_settled(&mut vol_eng, 35, &mut v_t);

    // 74. Concept #7 Daylight Pearl — Music Active
    h.renderer.upload_carplay_rgba(day_maps_rgba);
    vol_eng.handle_input(KodoInput::RightEdgeLuma(Some(236)), v_t);
    vol_eng.handle_input(vol_sync(AudioStream::Music, 32, false, true, false), v_t);
    step_settled(&mut vol_eng, 20, &mut v_t);
    h.shot("74-drive8-vol-pearl-music", &vol_eng)?;

    // 75. Concept #7 Daylight Pearl — Quiescent Neutral Slate Mute
    vol_eng.handle_input(vol_sync(AudioStream::Music, 32, true, true, true), v_t);
    step_settled(&mut vol_eng, 28, &mut v_t);
    h.shot("75-drive8-vol-pearl-muted", &vol_eng)?;

    // 76. Concept #7 Daylight Pearl — Nav Active
    vol_eng.handle_input(vol_sync(AudioStream::Music, 32, false, false, false), v_t);
    step_settled(&mut vol_eng, 160, &mut v_t);
    vol_eng.handle_input(vol_sync(AudioStream::Nav, 29, false, true, false), v_t);
    step_settled(&mut vol_eng, 22, &mut v_t);
    h.shot("76-drive8-vol-pearl-nav", &vol_eng)?;

    // 77. Concept #7 Daylight Pearl — Call Active
    step_settled(&mut vol_eng, 160, &mut v_t);
    vol_eng.handle_input(vol_sync(AudioStream::Phone, 25, false, true, false), v_t);
    step_settled(&mut vol_eng, 22, &mut v_t);
    h.shot("77-drive8-vol-pearl-call", &vol_eng)?;

    // 78. Concept #7 Night Smoked — Music Active
    step_settled(&mut vol_eng, 160, &mut v_t);
    h.renderer.seed_demo_textures(false);
    vol_eng.handle_input(KodoInput::RightEdgeLuma(Some(28)), v_t);
    vol_eng.handle_input(vol_sync(AudioStream::Music, 34, false, true, false), v_t);
    step_settled(&mut vol_eng, 22, &mut v_t);
    h.shot("78-drive8-vol-night-music", &vol_eng)?;

    // 79. Concept #7 Night Smoked — Nav Active
    step_settled(&mut vol_eng, 160, &mut v_t);
    vol_eng.handle_input(vol_sync(AudioStream::Nav, 30, false, true, false), v_t);
    step_settled(&mut vol_eng, 22, &mut v_t);
    h.shot("79-drive8-vol-night-nav", &vol_eng)?;

    // 80. Concept #7 Night Smoked — Call Active
    step_settled(&mut vol_eng, 160, &mut v_t);
    vol_eng.handle_input(vol_sync(AudioStream::Phone, 26, false, true, false), v_t);
    step_settled(&mut vol_eng, 22, &mut v_t);
    h.shot("80-drive8-vol-night-call", &vol_eng)?;

    // 81. Concept #7 Night Smoked — Quiescent Brushed Titanium Mute
    step_settled(&mut vol_eng, 160, &mut v_t);
    vol_eng.handle_input(vol_sync(AudioStream::Music, 34, true, true, true), v_t);
    step_settled(&mut vol_eng, 28, &mut v_t);
    h.shot("81-drive8-vol-night-muted", &vol_eng)?;

    // 82. Concept #7 Mid-Ignition (~48% into 280 ms Kodo Crescent Ignition)
    vol_eng.handle_input(vol_sync(AudioStream::Music, 34, false, false, false), v_t);
    step_settled(&mut vol_eng, 160, &mut v_t);
    vol_eng.handle_input(vol_sync(AudioStream::Music, 35, false, true, false), v_t);
    step_settled(&mut vol_eng, 8, &mut v_t);
    h.shot("82-drive8-vol-night-mid-ignition", &vol_eng)?;

    // 83. Concept #7 Mid-Eclipse-Retract (~47% into 320 ms Retract)
    step_settled(&mut vol_eng, 10, &mut v_t);
    step_settled(&mut vol_eng, 108, &mut v_t);
    step_settled(&mut vol_eng, 9, &mut v_t);
    h.shot("83-drive8-vol-night-mid-retract", &vol_eng)?;

    // 84. Concept #7 Late Eclipse-Retract (~69% into 320 ms)
    step_settled(&mut vol_eng, 4, &mut v_t);
    h.shot("84-drive8-vol-night-late-retract", &vol_eng)?;
    Ok(())
}

pub fn run_cruising_volume_scenes(
    h: &mut PreviewHarness,
    day_maps_rgba: &[u8],
) -> Result<(), String> {
    let mut cv_t = 600.0f64;
    let mut cvol = KodoEngine::new_live();
    cvol.handle_input(KodoInput::CarPlayConnected(true), cv_t);
    cvol.handle_input(KodoInput::CarPlayVideoReady(true), cv_t);
    cvol.handle_input(KodoInput::GoScreen(Screen::CarPlay), cv_t);
    step_settled(&mut cvol, 35, &mut cv_t);
    h.renderer.upload_carplay_rgba(day_maps_rgba);
    cvol.handle_input(KodoInput::RightEdgeLuma(Some(236)), cv_t);
    cvol.handle_input(vol_sync(AudioStream::Music, 9, false, true, false), cv_t);
    step_settled(&mut cvol, 22, &mut cv_t);
    h.shot("88-vol-v2-pearl-cruising-22pct", &cvol)?;

    step_settled(&mut cvol, 160, &mut cv_t);
    h.renderer.seed_demo_textures(false);
    cvol.handle_input(KodoInput::RightEdgeLuma(Some(28)), cv_t);
    cvol.handle_input(vol_sync(AudioStream::Music, 9, false, true, false), cv_t);
    step_settled(&mut cvol, 22, &mut cv_t);
    h.shot("89-vol-v2-night-cruising-22pct", &cvol)?;

    // 90. Home Stop 0 + Volume HUD v2
    step_settled(&mut cvol, 160, &mut cv_t);
    cvol.handle_input(
        KodoInput::ClockSync {
            hour_24: 10,
            minute: 14,
            date_label: StackStr::from_str_trunc("SUN · DEC 7"),
            clock_valid: true,
            outside_temp_f: Some(46),
        },
        cv_t,
    );
    cvol.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", true, false),
        PairedDeviceUi::new("Sarah's iPhone", false, false),
    ]);
    cvol.handle_input(KodoInput::GoScreen(Screen::Home), cv_t);
    step_settled(&mut cvol, 45, &mut cv_t);
    cvol.handle_input(vol_sync(AudioStream::Music, 10, false, true, false), cv_t);
    step_settled(&mut cvol, 22, &mut cv_t);
    h.shot("90-home-with-vol-v2-night", &cvol)?;
    Ok(())
}
