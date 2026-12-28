//! Permanent 60.0 FPS Vivante GC2000 fill-rate and pass-budget hard gate across all views and transitions.

use std::sync::atomic::Ordering;

use super::{DT_60HZ, Gc2000TestHarness, assert_gc2000_frame_budget, mock_gl};
use crate::state::{
    AudioSource, AudioStream, HardKey, KodoInput, PairedDeviceUi, ReverseExitPhase, Screen,
    SettingCategoryId, StackStr, VolHudPhase,
};

#[test]
fn gc2000_fillrate_pass_budget_hard_gate_all_views_and_transitions() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();

    verify_settled_views_and_horizons(&mut h);
    verify_carplay_reverse_roundtrip(&mut h);
    verify_carplay_home_and_settings_transitions(&mut h);
    verify_rapid_and_packed_maps_transitions(&mut h);
    verify_home_carplay_reverse_and_sleep(&mut h);
    verify_volume_hud_video_and_native_budgets(&mut h);
    verify_settings_inline_and_volume_budgets(&mut h);
    verify_hotscreen_frozen_bokeh_and_daylight_volume(&mut h);
}

fn verify_settled_views_and_horizons(h: &mut Gc2000TestHarness) {
    // A. All settled views
    h.step_only(30);
    h.renderer.render_frame(&h.engine, 0);
    assert_gc2000_frame_budget("settled:Home_disconnected", h.renderer.last_stats());

    for (label, screen) in [
        ("settled:Settings", Screen::Settings),
        ("settled:Fm", Screen::Fm),
        ("settled:Maps_empty", Screen::Maps),
        ("settled:Standby_Pairing", Screen::CarPlayStandby),
    ] {
        h.engine.handle_input(KodoInput::GoScreen(screen), h.now);
        h.step_only(40);
        h.renderer.render_frame(&h.engine, 0);
        assert_gc2000_frame_budget(label, h.renderer.last_stats());
    }

    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Fm), h.now);
    h.engine
        .handle_input(KodoInput::SetAudioSource(AudioSource::Usb), h.now);
    h.step_only(25);
    h.renderer.render_frame(&h.engine, 0);
    assert_gc2000_frame_budget("settled:Usb", h.renderer.last_stats());

    // Spatial Device Horizon, In-Place Pairing, and Settings -> Phones inline expansion
    h.engine.set_paired_devices(&[
        PairedDeviceUi::new("Driver iPhone", true, false),
        PairedDeviceUi::new("Passenger iPhone", false, false),
    ]);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Down), h.now);
    h.step_render_budget(35, "transition:Home_to_SpatialDeviceHorizon");

    h.engine.handle_input(KodoInput::CommanderRotate(2), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    h.step_render_budget(35, "transition:DeviceHorizon_to_InPlacePairing");

    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Up), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Up), h.now);
    h.step_render_budget(25, "transition:SpatialDeviceHorizon_to_Home");

    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Settings), h.now);
    h.engine.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::CarPlay),
        h.now,
    );
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Down), h.now);
    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    h.step_render_budget(25, "transition:SettingsPhones_InlineExpand");
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Back), h.now);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
}

fn verify_carplay_reverse_roundtrip(h: &mut Gc2000TestHarness) {
    // Settled live external-OES CarPlay
    h.engine
        .handle_input(KodoInput::CarPlayConnected(true), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    h.renderer.set_external_carplay_texture(Some((91, true)));
    h.step_only(30);
    h.renderer.render_frame(&h.engine, 0);
    let cp_settled = h.renderer.last_stats();
    assert_gc2000_frame_budget("settled:CarPlay_live", cp_settled);
    assert!(!cp_settled.kawase_ran);
    assert_eq!(cp_settled.draw_calls, 1);

    // B. CarPlay -> Reverse warmup (~1.2 s)
    h.engine.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: false,
            warming_up: true,
        },
        h.now,
    );
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: true }, h.now);
    let mut warmup_kawase = 0u32;
    for _ in 0..72 {
        h.step_only(1);
        h.renderer.set_external_carplay_texture(Some((91, true)));
        h.renderer.render_frame(&h.engine, 0);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("transition:CarPlay_to_Reverse_Warmup", st);
        warmup_kawase += u32::from(st.kawase_ran);
    }
    assert_eq!(warmup_kawase, 0, "Reverse warmup MUST run 0 Kawase passes");

    // C. Reverse locked entry crossfade (200 ms) + mid-fade DMABUF stop
    h.engine.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        h.now,
    );
    let mut entry_kawase = 0u32;
    for frame_i in 0..16 {
        h.step_only(1);
        if frame_i == 7 {
            h.renderer
                .snapshot_carplay_blur_before_detach(h.engine.frame().day_w);
            h.renderer.set_external_carplay_texture(None);
            h.engine
                .handle_input(KodoInput::CarPlayVideoReady(false), h.now);
        }
        h.renderer.render_frame(&h.engine, 0);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("transition:Reverse_Entry_200ms", st);
        entry_kawase += u32::from(st.kawase_ran);
    }
    assert!(
        entry_kawase <= 1,
        "Reverse 200 ms entry crossfade MUST run <= 1 Kawase snapshot total, ran {entry_kawase}"
    );
    assert!(h.engine.frame().reverse.video_alpha >= 0.999);
    h.renderer.render_frame(&h.engine, 0);
    assert_gc2000_frame_budget("settled:Reverse_LiveVideo", h.renderer.last_stats());

    // D. Reverse -> CarPlay (hold on paused video + single 240 ms unblur)
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: false }, h.now);
    let mut rev_exit_cp_kawase = 0u32;
    assert_eq!(
        h.engine.frame().reverse.exit_phase,
        ReverseExitPhase::HoldingCarPlay
    );
    for frame_i in 0..24 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("transition:Reverse_Exit_HoldingCarPlay", st);
        rev_exit_cp_kawase += u32::from(st.kawase_ran);
        if frame_i > 0 {
            assert!(
                !st.kawase_ran,
                "HoldingCarPlay frame {frame_i} MUST run 0 Kawase passes"
            );
        }
    }
    h.renderer.set_external_carplay_texture(Some((92, true)));
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    for _ in 0..18 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("transition:Reverse_Exit_UnblurringCarPlay", st);
        assert!(!st.kawase_ran, "UnblurringCarPlay MUST run 0 Kawase passes");
    }
    assert_eq!(
        rev_exit_cp_kawase, 1,
        "Reverse->CarPlay MUST run exactly 1 Kawase snapshot"
    );
    assert_eq!(h.engine.frame().reverse.exit_phase, ReverseExitPhase::Idle);
}

fn verify_carplay_home_and_settings_transitions(h: &mut Gc2000TestHarness) {
    // E. CarPlay -> Home (+ live NV12 frames + mid-transition detach)
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    let mut cp_to_home_kawase = 0u32;
    for frame_i in 0..36 {
        h.step_only(1);
        if frame_i < 6 {
            h.renderer.set_external_carplay_texture(Some((92, true)));
        } else if frame_i == 6 {
            h.renderer
                .snapshot_carplay_blur_before_detach(h.engine.frame().day_w);
            h.renderer.set_external_carplay_texture(None);
            h.engine
                .handle_input(KodoInput::CarPlayVideoReady(false), h.now);
        }
        h.renderer.render_frame(&h.engine, 0);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("transition:CarPlay_to_Home", st);
        if st.kawase_ran {
            cp_to_home_kawase += 1;
            assert!(!st.mist_ran, "CarPlay->Home Frame 0 capture must skip MIST");
            assert!(
                !st.sampled_ext_carplay_composite(),
                "CarPlay->Home Frame 0 capture must use direct blit, not COMPOSITE_EXT"
            );
        }
    }
    assert!(
        cp_to_home_kawase <= 1,
        "CarPlay->Home MUST run <= 1 Kawase snapshot, ran {cp_to_home_kawase}"
    );
    assert!(h.renderer.has_live_carplay_surface());
    h.renderer.render_frame(&h.engine, 0);
    assert_gc2000_frame_budget("settled:Home_RetainedCarPlayBlur", h.renderer.last_stats());

    // E2. Home -> Settings & Settings -> CarPlay (0 glBufferData stalls, <= 8 draws, <= 2400 verts)
    h.step_render(40);
    h.warm_all();
    assert!(h.renderer.is_all_warmed());
    mock_gl::reset_counters();
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Settings), h.now);
    for _ in 0..42 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("transition:Home_to_Settings_BenchGate3", st);
        assert!(st.draw_calls <= 8, "Home->Settings draw_calls > 8: {st:?}");
        assert!(
            st.ribbon_verts <= 2_400,
            "Home->Settings ribbon_verts > 2400: {st:?}"
        );
    }
    assert_eq!(mock_gl::BUFFER_DATA_CALLS.load(Ordering::SeqCst), 0);

    // Settings -> CarPlay with DMABUF attaching at +150 ms
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    let mut set_to_cp_kawase = 0u32;
    for frame_i in 0..42 {
        h.step_only(1);
        if frame_i == 9 {
            h.renderer.set_external_carplay_texture(Some((94, true)));
            h.engine
                .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
        }
        h.renderer.render_frame(&h.engine, 0);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("transition:Settings_to_CarPlay_BenchGate3", st);
        set_to_cp_kawase += u32::from(st.kawase_ran);
        if frame_i < 9 {
            assert!(st.probe.effective_cp_bg_vis <= 0.001);
            assert!(st.used_blit_2d() && !st.backdrop_composited);
        } else if frame_i >= 10
            && h.engine.frame().carplay.unblur >= crate::state::CARPLAY_ENTER_DISSOLVE_END
        {
            assert!(!st.mist_ran && st.active_ui_planes == 0 && st.draw_calls <= 1);
            if h.engine.frame().carplay.unblur < 0.999 {
                assert!(st.probe.unblur_fade_from_dark >= 0.99);
            }
        } else if frame_i >= 10 && h.engine.frame().carplay.unblur > 0.001 {
            assert!(
                !st.mist_ran
                    && st.kawase_passes == 0
                    && st.fullscreen_passes == 1
                    && st.fullscreen_blended_passes == 0
                    && st.active_ui_planes == 1
                    && st.probe.unblur_fade_from_dark >= 0.99
            );
        }
    }
    assert_eq!(set_to_cp_kawase, 0);
}

fn verify_rapid_and_packed_maps_transitions(h: &mut Gc2000TestHarness) {
    // E3. Rapid <200 ms Settings -> Home -> CarPlay
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Settings), h.now);
    h.step_only(35);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    h.step_only(3);
    assert!(h.engine.frame().screen_w[1] > 0.50);
    h.renderer.set_external_carplay_texture(Some((95, true)));
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    for _ in 0..20 {
        h.step_only(1);
        assert!(h.engine.frame().pose_home.pos[2] <= 0.001);
        h.renderer.render_frame(&h.engine, 0);
        assert_gc2000_frame_budget(
            "transition:Rapid_Settings_Home_CarPlay",
            h.renderer.last_stats(),
        );
    }

    // Packed Maps -> CarPlay excludes 384k-px map canvas during direct_cp_unblur
    h.engine.handle_input(
        KodoInput::MapPackChanged {
            loaded: true,
            region: StackStr::from_str_trunc("Madison"),
            center_lat: 43.0731,
            center_lon: -89.4012,
        },
        h.now,
    );
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Maps), h.now);
    h.step_only(35);
    h.renderer.set_external_carplay_texture(Some((96, true)));
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    h.step_render_budget(22, "transition:PackedMaps_to_CarPlay");
    h.engine.handle_input(
        KodoInput::MapPackChanged {
            loaded: false,
            region: StackStr::from_str_trunc(""),
            center_lat: 0.0,
            center_lon: 0.0,
        },
        h.now,
    );

    // Settled CarPlay NV12 shader-variant pre-warm across 3 separate frames
    h.step_render_budget(22, "settled:CarPlay_pre_nv12_warm");
    assert!(h.renderer.is_deferred_warm_allowed());
    assert!(!h.renderer.are_external_nv12_variants_warmed());
    assert!(h.renderer.warm_next_external_nv12_variant());
    assert!(!h.renderer.are_external_nv12_variants_warmed());
    assert!(h.renderer.warm_next_external_nv12_variant());
    assert!(!h.renderer.are_external_nv12_variants_warmed());
    assert!(h.renderer.warm_next_external_nv12_variant());
    assert!(h.renderer.are_external_nv12_variants_warmed());
    assert!(!h.renderer.warm_next_external_nv12_variant());

    // Return cleanly to Home with retained CarPlay blur
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    for frame_i in 0..30 {
        h.step_only(1);
        if frame_i == 4 {
            h.renderer
                .snapshot_carplay_blur_before_detach(h.engine.frame().day_w);
            h.renderer.set_external_carplay_texture(None);
            h.engine
                .handle_input(KodoInput::CarPlayVideoReady(false), h.now);
        }
        h.renderer.render_frame(&h.engine, 0);
        assert_gc2000_frame_budget("transition:CarPlay_to_Home_preF", h.renderer.last_stats());
    }
}

fn verify_home_carplay_reverse_and_sleep(h: &mut Gc2000TestHarness) {
    // F. Home -> CarPlay (180 ms exhale + blur hold + 240 ms unblur)
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    let mut home_to_cp_kawase = 0u32;
    for frame_i in 0..42 {
        h.step_only(1);
        if frame_i == 18 {
            h.renderer.set_external_carplay_texture(Some((93, true)));
            h.engine
                .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
        }
        h.renderer.render_frame(&h.engine, 0);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("transition:Home_to_CarPlay", st);
        home_to_cp_kawase += u32::from(st.kawase_ran);
    }
    assert_eq!(home_to_cp_kawase, 0);

    // G. Reverse -> Home (single seamless 240 ms dissolve to native)
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    h.renderer.set_external_carplay_texture(None);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(false), h.now);
    h.step_only(25);
    h.engine.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        h.now,
    );
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: true }, h.now);
    h.step_render_budget(16, "transition:Home_to_Reverse");

    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: false }, h.now);
    let mut rev_exit_home_kawase = 0u32;
    for frame_i in 0..24 {
        h.step_only(1);
        let phase = h.engine.frame().reverse.exit_phase;
        h.renderer.render_frame(&h.engine, 0);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("transition:Reverse_Exit_to_Home", st);
        if phase == ReverseExitPhase::DissolvingToNative && frame_i > 0 {
            assert!(!st.kawase_ran);
        }
        if phase != ReverseExitPhase::Idle && st.kawase_ran {
            rev_exit_home_kawase += 1;
        }
    }
    assert_eq!(rev_exit_home_kawase, 1);
    assert_eq!(h.engine.frame().reverse.exit_phase, ReverseExitPhase::Idle);

    // H. ACC-OFF horizon exhale (220 ms)
    h.engine
        .handle_input(KodoInput::WakeSleep { awake: false }, h.now);
    for _ in 0..16 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("transition:ACC_OFF_Exhale", st);
        assert!(!st.kawase_ran);
    }
}

fn verify_volume_hud_video_and_native_budgets(h: &mut Gc2000TestHarness) {
    // I. Sculpted right-crescent Volume HUD (Pearl + Night + Reverse)
    h.engine
        .handle_input(KodoInput::WakeSleep { awake: true }, h.now);
    h.engine
        .handle_input(KodoInput::CarPlayConnected(true), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    h.renderer.set_external_carplay_texture(Some((77, true)));
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    h.step_only(30);

    h.engine
        .handle_input(KodoInput::RightEdgeLuma(Some(236)), h.now);
    h.engine.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 26,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        h.now,
    );
    mock_gl::SCISSOR_CALLS.store(0, Ordering::SeqCst);
    for _ in 0..24 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("concept7:CarPlay_Daylight_Pearl", st);
        assert!(!st.kawase_ran);
        assert_eq!(st.text_verts, 0);
    }
    assert!(mock_gl::SCISSOR_CALLS.load(Ordering::SeqCst) > 0);
    assert_eq!(mock_gl::LAST_SCISSOR_X.load(Ordering::SeqCst), 528);
    assert_eq!(mock_gl::LAST_SCISSOR_W.load(Ordering::SeqCst), 272);

    h.engine.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        h.now,
    );
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: true }, h.now);
    h.step_render(16);
    h.engine
        .handle_input(KodoInput::RightEdgeLuma(Some(42)), h.now);
    h.engine.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 25,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        h.now,
    );
    for _ in 0..20 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("concept7:Reverse_Night_Smoked", st);
        assert!(!st.kawase_ran);
        assert_eq!(st.text_verts, 0);
    }

    // J. Home + Volume HUD (skips VOL_VEIL_FRAG, <= 125k px)
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: false }, h.now);
    h.step_render(35);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    h.step_render(35);
    h.engine.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 26,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        h.now,
    );
    for _ in 0..24 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("vol_v2:Home_With_VolumeHUD", st);
        assert!(!st.vol_veil_ran());
        assert!(!st.kawase_ran);
        assert!(st.probe.blended_ribbon_px <= 125_000);
    }
    h.step_only(160);
    assert_eq!(h.engine.frame().volume.phase, VolHudPhase::Hidden);
}

fn verify_settings_inline_and_volume_budgets(h: &mut Gc2000TestHarness) {
    // K. Settings + Phones inline expansion + Settings Volume HUD
    h.engine.set_paired_devices(&[
        PairedDeviceUi::new("Driver iPhone", true, false),
        PairedDeviceUi::new("Passenger iPhone", false, false),
    ]);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Settings), h.now);
    h.engine.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::CarPlay),
        h.now,
    );
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Down), h.now);
    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    h.step_render_budget(35, "settings:Phones_Pane");

    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    for _ in 0..30 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("settings:Phones_Inline_Expanded", st);
        assert!(st.probe.blended_ribbon_px <= 95_000);
    }

    h.engine.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 23,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        h.now,
    );
    for _ in 0..20 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("vol_v2:Settings_With_VolumeHUD", st);
        assert!(!st.vol_veil_ran());
        assert!(st.probe.blended_ribbon_px <= 155_000);
    }
    h.step_only(160);
    assert_eq!(h.engine.frame().volume.phase, VolHudPhase::Hidden);
}

fn verify_hotscreen_frozen_bokeh_and_daylight_volume(h: &mut Gc2000TestHarness) {
    // L. Hot-screen settled Home frozen bokeh hard gate (zero Kawase, zero mist)
    h.engine
        .handle_input(KodoInput::CarPlayConnected(true), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    h.renderer.set_external_carplay_texture(Some((99, true)));
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    h.step_render(35);

    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    let mut entry_kawase_runs = 0u32;
    for _ in 0..45 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("hotscreen:carplay_to_home_entry_capture", st);
        entry_kawase_runs += u32::from(st.kawase_ran);
    }
    assert_eq!(entry_kawase_runs, 1);

    let mut settled_mist_runs = 0u32;
    for k in 0..60u32 {
        h.renderer
            .set_external_carplay_texture(Some((100 + k, true)));
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("hotscreen:settled_home_frozen_bokeh", st);
        assert!(!st.kawase_ran);
        assert!(st.fullscreen_passes <= 1);
        settled_mist_runs += u32::from(st.mist_ran);
        assert!(st.draw_calls <= 10);
    }
    assert_eq!(settled_mist_runs, 0);

    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    for k in 0..35u32 {
        h.renderer
            .set_external_carplay_texture(Some((200 + k, true)));
        h.step_render(1);
    }
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    let mut revisit_kawase_runs = 0u32;
    for _ in 0..45 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("hotscreen:carplay_revisit_to_home_capture", st);
        revisit_kawase_runs += u32::from(st.kawase_ran);
    }
    assert_eq!(revisit_kawase_runs, 1);

    // M. Daylight Home + Volume HUD (zero VOL_VEIL_FRAG)
    h.engine
        .handle_input(KodoInput::IlluminationChanged { day_mode: true }, h.now);
    h.engine
        .handle_input(KodoInput::RightEdgeLuma(Some(220)), h.now);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    h.step_render(35);
    h.engine.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 27,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        h.now,
    );
    h.step_render(5);
    assert!(h.engine.frame().volume.pearl_w > 0.90);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    for _ in 0..45 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("daylight:carplay_pearl_to_home_vol_hud", st);
        if h.engine.frame().carplay.w <= 0.5 {
            assert!(!st.vol_veil_ran());
            assert!(!st.kawase_ran);
            assert!(st.probe.blended_ribbon_px <= 125_000);
        }
    }

    h.step_only(160);
    h.engine.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 26,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        h.now,
    );
    for _ in 0..24 {
        h.now += DT_60HZ as f64;
        h.engine.step(DT_60HZ, h.now);
        h.renderer.render_frame(&h.engine, 0);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("daylight:settled_home_vol_hud", st);
        assert!(!st.vol_veil_ran());
        assert!(!st.kawase_ran);
        assert!(st.probe.blended_ribbon_px <= 125_000);
    }
}

#[test]
fn home_fm_scroll_and_maps_roundabout_maneuvers_stay_within_gc2000_budget() {
    use crate::state::{AudioSource, MapGuidanceUiState, StackStr};
    use greenlight_maps::HudManeuver;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    h.warm_all();
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    h.step_render(20);

    // 1. Sweep Home stops 0..=4 across both AudioSource::Fm (push_radio_transition on 0.0..2.0)
    //    and AudioSource::Usb (standard morphing glyph) verifying zero VBO grow & full GC2000 budget.
    for (src, tag) in [(AudioSource::Fm, "home_fm"), (AudioSource::Usb, "home_usb")] {
        h.engine.handle_input(KodoInput::SetAudioSource(src), h.now);
        for _ in 0..4 {
            h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
            for _ in 0..16 {
                h.step_render(1);
                let st = h.renderer.last_stats();
                assert_gc2000_frame_budget(tag, st);
                assert_eq!(st.vbo_grow_count, 0, "[{tag}] unexpected VBO grow");
            }
        }
        for _ in 0..4 {
            h.engine.handle_input(KodoInput::CommanderRotate(-1), h.now);
            for _ in 0..16 {
                h.step_render(1);
                let st = h.renderer.last_stats();
                assert_gc2000_frame_budget(tag, st);
                assert_eq!(st.vbo_grow_count, 0, "[{tag}] unexpected VBO grow");
            }
        }
    }

    // 2. Render every refreshed Maps maneuver including RoundaboutExit(0|1|12|255) and OffRoute.
    h.engine.handle_input(
        KodoInput::MapPackChanged {
            loaded: true,
            region: StackStr::from_str_trunc("Great Lakes"),
            center_lat: 43.0747,
            center_lon: -89.3841,
        },
        h.now,
    );
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Maps), h.now);
    h.step_render(20);
    let maneuvers = [
        HudManeuver::Straight,
        HudManeuver::KeepLeft,
        HudManeuver::KeepRight,
        HudManeuver::SlightLeft,
        HudManeuver::SlightRight,
        HudManeuver::Left,
        HudManeuver::Right,
        HudManeuver::SharpLeft,
        HudManeuver::SharpRight,
        HudManeuver::MergeLeft,
        HudManeuver::MergeRight,
        HudManeuver::UTurnLeft,
        HudManeuver::UTurnRight,
        HudManeuver::RoundaboutExit(0),
        HudManeuver::RoundaboutExit(1),
        HudManeuver::RoundaboutExit(12),
        HudManeuver::RoundaboutExit(255),
        HudManeuver::Arrive,
        HudManeuver::OffRoute,
    ];
    let mut roundabout_0_text_verts = 0usize;
    let mut roundabout_1_text_verts = 0usize;
    let mut roundabout_12_text_verts = 0usize;
    let mut roundabout_255_text_verts = 0usize;
    for maneuver in maneuvers {
        let state = if matches!(maneuver, HudManeuver::OffRoute) {
            MapGuidanceUiState::OffRoute
        } else {
            MapGuidanceUiState::Navigating
        };
        h.engine.handle_input(
            KodoInput::MapGuidanceUpdated {
                state,
                maneuver,
                distance_to_maneuver_m: 240,
                remaining_distance_m: 1_800,
                eta_seconds: 180,
                road_name: StackStr::from_str_trunc("Main St"),
                destination_name: StackStr::from_str_trunc("Destination"),
            },
            h.now,
        );
        h.step_render(4);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("maps:refreshed_maneuver", st);
        assert_eq!(st.vbo_grow_count, 0);
        assert!(st.ribbon_verts > 0);
        match maneuver {
            HudManeuver::RoundaboutExit(0) => roundabout_0_text_verts = st.text_verts,
            HudManeuver::RoundaboutExit(1) => roundabout_1_text_verts = st.text_verts,
            HudManeuver::RoundaboutExit(12) => roundabout_12_text_verts = st.text_verts,
            HudManeuver::RoundaboutExit(255) => roundabout_255_text_verts = st.text_verts,
            _ => {}
        }
    }
    // RoundaboutExit(exit > 0) draws both obsidian drop shadow + foreground exit digits.
    assert!(roundabout_1_text_verts > roundabout_0_text_verts);
    assert!(roundabout_12_text_verts > roundabout_1_text_verts);
    assert!(roundabout_255_text_verts > roundabout_12_text_verts);
}
