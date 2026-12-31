//! Reverse camera pipeline, cold-boot fast path, and Boot Veil renderer tests.

use super::{DT_60HZ, Gc2000TestHarness, mock_gl};
use crate::renderer::frame_reverse::{ReverseVisualMode, reverse_visual_mode};
use crate::renderer::*;
use crate::state::KodoEngine;

#[test]
fn drive3_reverse_renderer_fade_scrim_and_warmup_suppression() {
    use crate::state::{ReverseCameraReadiness, ReverseFrameState};
    // 1. Warm-up grace (<= 1.5 s): pure obsidian, NO "Camera Signal Unavailable" banner!
    let warmup_f = KodoFrameState {
        reverse: ReverseFrameState {
            w: 1.0,
            camera: ReverseCameraReadiness::WarmingUp { hold_black: false },
            video_alpha: 0.0,
            ..ReverseFrameState::default()
        },
        ..KodoFrameState::default()
    };
    assert_eq!(
        reverse_visual_mode(&warmup_f),
        ReverseVisualMode::WarmingUpBlack
    );

    // 2. Locked but alpha == 0.0 (t = 0 ms frame before first fade step): still pure obsidian (no flash!)
    let lock_t0 = KodoFrameState {
        reverse: ReverseFrameState {
            w: 1.0,
            camera: ReverseCameraReadiness::Live,
            video_alpha: 0.0,
            ..ReverseFrameState::default()
        },
        ..KodoFrameState::default()
    };
    assert_eq!(
        reverse_visual_mode(&lock_t0),
        ReverseVisualMode::WarmingUpBlack
    );

    // 3. Mid-fade (0.0 < alpha < 1.0): live video blended via (1 - alpha) obsidian veil
    let mid_fade = KodoFrameState {
        reverse: ReverseFrameState {
            w: 1.0,
            camera: ReverseCameraReadiness::Live,
            video_alpha: 0.65,
            ..ReverseFrameState::default()
        },
        ..KodoFrameState::default()
    };
    assert_eq!(
        reverse_visual_mode(&mid_fade),
        ReverseVisualMode::LiveVideo { alpha: 0.65 }
    );

    // 4. Settled locked (alpha == 1.0): live video with zero extra veil
    let settled = KodoFrameState {
        reverse: ReverseFrameState {
            w: 1.0,
            camera: ReverseCameraReadiness::Live,
            video_alpha: 1.0,
            ..ReverseFrameState::default()
        },
        ..KodoFrameState::default()
    };
    assert_eq!(
        reverse_visual_mode(&settled),
        ReverseVisualMode::LiveVideo { alpha: 1.0 }
    );

    // 5. Fail-safe unavailable (> 1.5 s timeout or capture absent): pure black + calm direct warning
    let unavail = KodoFrameState {
        reverse: ReverseFrameState {
            w: 1.0,
            camera: ReverseCameraReadiness::Unavailable,
            video_alpha: 0.0,
            ..ReverseFrameState::default()
        },
        ..KodoFrameState::default()
    };
    assert_eq!(
        reverse_visual_mode(&unavail),
        ReverseVisualMode::SignalUnavailable
    );
}

#[test]
fn drive8_reverse_single_pass_entry_settled_exit_and_failsafe() {
    use crate::state::KodoInput;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("GLES2 GC2000 renderer");
    let mut engine = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    // 1. WarmingUp (<= 1.5 s): stays 100% crisp & unblurred on outgoing screen (0 blended veil!)
    engine.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: false,
            warming_up: true,
        },
        now,
    );
    engine.handle_input(KodoInput::ReverseChanged { engaged: true }, now);
    now += dt as f64;
    engine.step(dt, now);
    assert!(engine.frame().reverse.camera.is_warming_up());
    assert_eq!(engine.frame().reverse.video_alpha, 0.0);
    renderer.render_frame(&engine, 0);
    let warmup_stats = renderer.last_stats();
    assert_eq!(warmup_stats.fullscreen_passes, 1);
    assert_eq!(warmup_stats.fullscreen_blended_passes, 0);

    // 2. LiveVideo 200 ms entry crossfade: 1-shot Kawase on frame 0, then 1 single GL_BLEND-OFF pass!
    engine.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        now,
    );
    now += dt as f64;
    engine.step(dt, now);
    renderer.render_frame(&engine, 0);
    let entry_f0 = renderer.last_stats();
    assert!(
        entry_f0.kawase_ran,
        "frame 0 of Reverse entry must snapshot outgoing blur once"
    );
    assert_eq!(entry_f0.fullscreen_passes, 1);
    assert_eq!(entry_f0.fullscreen_blended_passes, 0);

    for _ in 0..4 {
        now += dt as f64;
        engine.step(dt, now);
        renderer.render_frame(&engine, 0);
        let st = renderer.last_stats();
        assert!(
            !st.kawase_ran,
            "frames 1..N of Reverse entry MUST NOT re-run Kawase"
        );
        assert_eq!(st.fullscreen_passes, 1);
        assert_eq!(st.fullscreen_blended_passes, 0);
        assert_eq!(st.draw_calls, 1);
    }

    // 3. Settled LiveVideo (alpha >= 0.999, even with live CAN steering!): pure full-bleed camera feed (0 ribbons, 0 text)!
    engine.handle_input(KodoInput::SteeringAngleDeg(14.0), now);
    for _ in 0..15 {
        now += dt as f64;
        engine.step(dt, now);
    }
    assert!(engine.frame().reverse.video_alpha >= 0.999);
    renderer.render_frame(&engine, 0);
    let settled_stats = renderer.last_stats();
    assert_eq!(settled_stats.ribbon_verts, 0);
    assert_eq!(settled_stats.text_verts, 0);
    assert_eq!(settled_stats.draw_calls, 1);
    assert_eq!(settled_stats.fullscreen_passes, 1);
    assert_eq!(settled_stats.fullscreen_blended_passes, 0);

    // 4. SignalUnavailable (> 1.5 s timeout / signal loss): ZERO ribbons + FMVSS 111 unavailable banner!
    engine.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: false,
            warming_up: false,
        },
        now,
    );
    now += dt as f64;
    engine.step(dt, now);
    assert!(engine.frame().reverse.camera.is_unavailable());
    renderer.render_frame(&engine, 0);
    let unavail_stats = renderer.last_stats();
    assert_eq!(unavail_stats.ribbon_verts, 0);
    assert!(
        unavail_stats.text_verts > 100,
        "SignalUnavailable must render full FMVSS 111 'Camera Signal Unavailable / Check surroundings directly' notice"
    );
}

#[test]
fn v1_silicon_p0_cold_reverse_boot_compiles_only_composite_zero_home_mist_kawase_msdf() {
    use crate::state::KodoInput;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("mock KodoRenderer init");
    assert_eq!(renderer.compiled_shader_count(), 0);

    // 1. Cold respawn directly into Reverse (warming up first) + warm_reverse_path()
    let mut engine = KodoEngine::new_live();
    engine.enter_cold_reverse_boot(false, true);
    renderer.warm_reverse_path();
    assert_eq!(
        renderer.compiled_shader_count(),
        2,
        "warm_reverse_path() must compile ONLY composite + minimal 1-sampler reverse_deint_2d"
    );
    assert!(renderer.programs.composite.is_ready());
    assert!(renderer.programs.reverse_deint_2d.is_ready());
    assert!(renderer.programs.mist.is_uninit());
    assert!(renderer.programs.kawase.is_uninit());
    assert!(renderer.programs.ribbon.is_uninit());
    assert!(renderer.programs.mercury.is_uninit());
    assert!(renderer.programs.msdf.is_uninit());
    assert!(renderer.fbos.mist.is_uninit());
    assert!(renderer.fbos.blur_abc.is_uninit());
    assert!(renderer.textures.msdf.is_uninit());

    // 2. Frame 0 during WarmingUpBlack clears pure black with 0 Home/MSDF shader compiles!
    renderer.render_frame(&engine, 0);
    assert_eq!(renderer.compiled_shader_count(), 2);
    assert_eq!(renderer.last_stats().draw_calls, 0);
    assert!(!renderer.last_stats().kawase_ran);

    // 3. Frame 1 once ADV7182 locks: snaps alpha=1.0 and draws single-pass composite with ZERO
    //    mist/kawase/Home/MSDF compiles and ZERO FBO allocations (eliminates 643 ms GC2000 stall!)
    engine.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        0.016,
    );
    engine.step(1.0 / 60.0, 0.032);
    assert_eq!(engine.frame().reverse.video_alpha, 1.0);
    renderer.render_frame(&engine, 0);
    assert_eq!(
        renderer.compiled_shader_count(),
        2,
        "cold Reverse Frame 1 must compile ZERO extra shaders beyond pre-warmed Reverse shaders"
    );
    assert!(renderer.programs.mist.is_uninit());
    assert!(renderer.programs.kawase.is_uninit());
    assert!(renderer.programs.msdf.is_uninit());
    assert!(renderer.fbos.mist.is_uninit());
    assert!(renderer.fbos.blur_abc.is_uninit());
    assert!(renderer.textures.msdf.is_uninit());
    assert_eq!(renderer.last_stats().fullscreen_passes, 1);
    assert_eq!(renderer.last_stats().fullscreen_blended_passes, 0);
    assert!(!renderer.last_stats().kawase_ran);
}

fn verify_reverse_exit_to_home_no_flash(h: &mut Gc2000TestHarness) {
    use crate::state::{KodoInput, ReverseExitPhase};

    h.renderer.set_external_reverse_texture(Some((88, false)));
    h.engine.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        h.now,
    );
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: true }, h.now);
    h.step_render(1);
    let entry_f0 = h.renderer.last_stats();
    assert!(entry_f0.kawase_ran && !entry_f0.mist_ran);
    h.step_render(16);
    assert!(h.engine.frame().reverse.video_alpha >= 0.999);

    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: false }, h.now);
    let mut saw_dissolve_tail_d_le_001 = false;
    for _ in 0..40 {
        h.step_only(1);
        let phase = h.engine.frame().reverse.exit_phase;
        let prog = h.engine.frame().reverse.exit_progress;
        h.renderer.render_frame(&h.engine, 0);
        let st = h.renderer.last_stats();
        assert!(!st.probe.flashed_reverse_blur_in_composite);
        if phase == ReverseExitPhase::DissolvingToNative {
            assert!(!st.probe.composite_unblur_branch);
            assert!(!st.sampled_ext_carplay_composite());
            if 1.0 - prog <= 0.001 {
                saw_dissolve_tail_d_le_001 = true;
            }
        }
    }
    assert!(saw_dissolve_tail_d_le_001);
    assert_eq!(h.engine.frame().reverse.exit_phase, ReverseExitPhase::Idle);
    assert!(!h.renderer.rev_blur.holds_reverse);
}

fn verify_reverse_exit_to_carplay_mid_detach_no_flash(h: &mut Gc2000TestHarness) {
    use crate::state::{KodoInput, ReverseExitPhase, Screen};

    h.renderer.set_external_carplay_texture(Some((92, true)));
    h.engine
        .handle_input(KodoInput::CarPlayConnected(true), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    h.step_render(30);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);

    h.renderer.set_external_reverse_texture(Some((88, false)));
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: true }, h.now);
    h.step_render(1);
    let cp_rev_f0 = h.renderer.last_stats();
    assert!(cp_rev_f0.kawase_ran);
    assert_eq!(cp_rev_f0.probe.reverse_single_pass_bm, Some(1.0));
    h.step_render(16);

    h.renderer.set_external_carplay_texture(None);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(false), h.now);
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: false }, h.now);
    h.step_render(12);
    assert_eq!(
        h.engine.frame().reverse.exit_phase,
        ReverseExitPhase::HoldingCarPlay
    );
    assert!(h.renderer.rev_blur.holds_reverse);
    h.renderer.reset_reverse_to_black();

    h.renderer.set_external_carplay_texture(Some((93, true)));
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    h.step_render(8);
    assert_eq!(
        h.engine.frame().reverse.exit_phase,
        ReverseExitPhase::UnblurringCarPlay
    );
    assert!(h.engine.frame().reverse.exit_progress > 0.5);

    h.renderer
        .snapshot_carplay_blur_before_detach(h.engine.frame().day_w);
    h.renderer.set_external_carplay_texture(None);
    assert!(!h.renderer.rev_blur.holds_reverse);
    h.step_render(1);
    assert!(
        !h.renderer
            .last_stats()
            .probe
            .flashed_reverse_blur_in_composite
    );

    h.renderer.rev_blur.holds_reverse = true;
    h.step_render(1);
    assert!(
        !h.renderer
            .last_stats()
            .probe
            .flashed_reverse_blur_in_composite
    );

    h.renderer.set_external_carplay_texture(Some((94, true)));
    for _ in 0..12 {
        h.step_render(1);
        assert!(
            !h.renderer
                .last_stats()
                .probe
                .flashed_reverse_blur_in_composite
        );
    }
    assert_eq!(h.engine.frame().reverse.exit_phase, ReverseExitPhase::Idle);
    assert!(!h.renderer.rev_blur.holds_reverse);
}

#[test]
fn wave19c_reverse_exit_native_and_carplay_never_flash_backup_cam_on_any_frame() {
    use crate::state::{KodoInput, Screen};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    h.step_only(40);
    h.renderer.render_frame(&h.engine, 0);
    h.warm_all();
    h.renderer.render_frame(&h.engine, 0);
    assert!(h.renderer.mist_state.valid);

    verify_reverse_exit_to_home_no_flash(&mut h);
    verify_reverse_exit_to_carplay_mid_detach_no_flash(&mut h);

    // Settings -> Reverse never reuses stale CarPlay bokeh from earlier Home Stop 0
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    h.step_render(24);
    h.renderer
        .snapshot_carplay_blur_before_detach(h.engine.frame().day_w);
    h.renderer.set_external_carplay_texture(None);
    assert!(h.renderer.cp_blur.retained);

    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Settings), h.now);
    h.step_render(24);
    h.renderer.set_external_reverse_texture(Some((88, false)));
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: true }, h.now);
    h.step_render(1);
    assert!(h.renderer.last_stats().kawase_ran);
}

fn assert_single_phase_reverse_exit(
    h: &mut Gc2000TestHarness,
    expected_phase: crate::state::ReverseExitPhase,
) -> u32 {
    use crate::state::{KodoInput, ReverseExitPhase};

    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: false }, h.now);
    assert_eq!(h.engine.frame().reverse.exit_phase, expected_phase);
    let mut kawase_runs = 0u32;
    let mut phase_frames = 0u32;
    for _ in 0..20 {
        h.step_only(1);
        let phase = h.engine.frame().reverse.exit_phase;
        h.renderer.render_frame(&h.engine, 0);
        let st = h.renderer.last_stats();
        assert!(!st.probe.flashed_reverse_blur_in_composite);
        if phase == expected_phase {
            assert!(h.renderer.has_captured_reverse_exit_blur());
            phase_frames += 1;
            kawase_runs += u32::from(st.kawase_ran);
            assert_eq!(st.probe.reverse_exit_zoom, Some(1.0));
            assert!(st.fullscreen_passes <= 1 && st.fullscreen_blended_passes == 0);
        }
    }
    assert_eq!(kawase_runs, 1);
    assert_eq!(h.engine.frame().reverse.exit_phase, ReverseExitPhase::Idle);
    assert!(!h.renderer.has_captured_reverse_exit_blur());
    assert!(!h.renderer.rev_blur.holds_reverse);
    phase_frames
}

#[test]
fn wave20c_single_phase_reverse_exit_zero_zoom_out_and_frame0_paired_home() {
    use crate::state::{CarPlayLinkStatus, KodoInput, PairedDeviceUi, ReverseExitPhase, Screen};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    h.engine
        .set_paired_devices(&[PairedDeviceUi::new("Navigator's iPhone", false, false)]);
    assert_eq!(
        h.engine.frame().carplay.status,
        CarPlayLinkStatus::Connecting
    );
    h.step_only(40);
    h.renderer.render_frame(&h.engine, 0);
    h.warm_all();
    h.renderer.render_frame(&h.engine, 0);

    // Pillar 2A: Live CarPlay -> Reverse -> CarPlay
    h.renderer.set_external_carplay_texture(Some((92, true)));
    h.engine
        .handle_input(KodoInput::CarPlayConnected(true), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    h.step_render(25);
    h.renderer.set_external_reverse_texture(Some((88, false)));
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
    assert!(h.engine.frame().reverse.video_alpha >= 0.999);
    assert!(!h.renderer.has_captured_reverse_exit_blur());
    let cp_exit_frames =
        assert_single_phase_reverse_exit(&mut h, ReverseExitPhase::UnblurringCarPlay);
    assert!((12..=16).contains(&cp_exit_frames));

    // Pillar 2B: Reverse -> Home
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    h.step_render(25);
    h.engine
        .handle_input(KodoInput::ReverseChanged { engaged: true }, h.now);
    h.step_render(16);
    assert_single_phase_reverse_exit(&mut h, ReverseExitPhase::DissolvingToNative);
}

fn verify_boot_veil_carplay_two_stage_exit(h: &mut Gc2000TestHarness) {
    use crate::state::{BootVeilPhase, KodoInput};

    h.renderer.set_external_carplay_texture(Some((77, true)));
    h.engine
        .handle_input(KodoInput::CarPlayConnected(true), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    let mut saw_stage_a_crest_only = false;
    let mut saw_stage_b_unblur_only = false;
    for _ in 0..32 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_eq!(st.active_ui_planes, 0);
        assert_eq!(st.fullscreen_blended_passes, 0);
        if h.engine.frame().boot_veil.phase == BootVeilPhase::ExitingToCarPlay {
            saw_stage_a_crest_only |= st.probe.boot_veil_drawn;
            assert!(!st.probe.composite_unblur_branch);
        } else if h.engine.frame().carplay.unblur < 0.999 {
            saw_stage_b_unblur_only = true;
            assert!(!st.probe.boot_veil_drawn);
            assert!(st.probe.composite_unblur_branch);
            assert!((st.probe.unblur_fade_from_dark - 1.0).abs() < 1e-4);
        }
    }
    assert!(saw_stage_a_crest_only && saw_stage_b_unblur_only);
}

#[test]
fn wave22b_boot_veil_renderer_fast_path_transitions_volume_and_zero_fullscreen_blend() {
    use crate::state::{AudioStream, KodoInput, PairedDeviceUi};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    h.engine
        .set_paired_devices(&[PairedDeviceUi::new("Navigator’s iPhone", false, true)]);
    assert!(h.engine.try_arm_boot_veil());

    // 1. Frame 1 Boot Veil compiles strictly 3 shaders
    h.renderer.warm_boot_veil_fast_path();
    assert_eq!(h.renderer.compiled_shader_count(), 3);
    h.step_render(1);
    let st0 = h.renderer.last_stats();
    assert!(st0.probe.boot_veil_drawn);
    assert!((st0.probe.boot_veil_alpha_drawn - 1.0).abs() < 1e-4);
    assert_eq!(
        (
            st0.draw_calls,
            st0.active_ui_planes,
            st0.fullscreen_blended_passes
        ),
        (3, 0, 0)
    );
    assert!(!h.renderer.warm_next_deferred());

    // 2. Post-revealFade warms all 13 shaders + FBOs + VBOs
    h.step_render(20);
    h.warm_all();
    assert!(h.renderer.is_all_warmed());
    assert_eq!(h.renderer.compiled_shader_count(), 13);

    // 3. Volume HUD over Boot Veil
    h.engine.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 28,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        h.now,
    );
    h.step_render(10);
    let st_vol = h.renderer.last_stats();
    assert!(st_vol.probe.boot_veil_drawn);
    assert_eq!(
        (st_vol.active_ui_planes, st_vol.fullscreen_blended_passes),
        (0, 0)
    );

    // 4. 2-stage Veil -> CarPlay
    verify_boot_veil_carplay_two_stage_exit(&mut h);

    // 5. Veil -> Home (`ExitingToHome`)
    let mut eng_h = KodoEngine::new_live();
    eng_h.set_paired_devices(&[PairedDeviceUi::new("Navigator’s iPhone", false, true)]);
    assert!(eng_h.try_arm_boot_veil());
    for _ in 0..20 {
        h.now += DT_60HZ as f64;
        eng_h.step(DT_60HZ, h.now);
        h.renderer.render_frame(&eng_h, 0);
    }
    eng_h.handle_input(KodoInput::CommanderRotate(1), h.now);
    let mut saw_veil_exit_home = false;
    for _ in 0..12 {
        h.now += DT_60HZ as f64;
        eng_h.step(DT_60HZ, h.now);
        h.renderer.render_frame(&eng_h, 0);
        let st = h.renderer.last_stats();
        assert_eq!(st.fullscreen_blended_passes, 0);
        saw_veil_exit_home |= st.probe.boot_veil_drawn;
    }
    assert!(saw_veil_exit_home);
    assert!(!h.renderer.last_stats().probe.boot_veil_drawn);
}

#[test]
fn wave23b_prewake_direct_carplay_renders_zero_home_frames_and_lifts_from_obsidian() {
    use crate::state::KodoInput;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("GLES2 GC2000 renderer");
    let mut engine = KodoEngine::new_live();
    engine.set_paired_devices(&[crate::state::PairedDeviceUi::new(
        "Navigator’s iPhone",
        false,
        true,
    )]);
    engine.enter_cold_stealth_sleep();
    engine.arm_boot_veil_for_wake();

    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;
    // Pre-warm shaders/FBOs calmly while dark (matching real Door-Open Stealth Pre-Wake!).
    for _ in 0..45 {
        now += dt as f64;
        engine.step(dt, now);
        renderer.render_frame(&engine, 0);
        assert_eq!(renderer.last_stats().active_ui_planes, 0);
    }

    // Wireless CarPlay connects and binds its first NV12 DMABUF IDR in the dark before ACC ON.
    renderer.set_external_carplay_texture(Some((77, true)));
    engine.handle_input(KodoInput::CarPlayConnected(true), now);
    engine.handle_input(KodoInput::CarPlayVideoReady(true), now);
    now += dt as f64;
    engine.step(dt, now);
    renderer.render_frame(&engine, 0);
    assert_eq!(renderer.last_stats().active_ui_planes, 0);

    // ACC ON: wakes directly into CarPlay (`320 ms easeOutCubic` obsidian unblur, ZERO Home planes!).
    engine.handle_input(KodoInput::WakeSleep { awake: true }, now);
    let mut saw_obsidian_unblur = false;
    for _ in 0..24 {
        now += dt as f64;
        engine.step(dt, now);
        renderer.render_frame(&engine, 0);
        let st = renderer.last_stats();
        assert_eq!(
            st.active_ui_planes, 0,
            "Pre-wake direct CarPlay must NEVER render a Home/native UI plane!"
        );
        assert!(
            !st.mist_ran,
            "Pre-wake direct CarPlay must NEVER render mist!"
        );
        assert!(!st.probe.boot_veil_drawn);
        assert_eq!(st.fullscreen_blended_passes, 0);
        if engine.frame().carplay.unblur < 0.999 {
            saw_obsidian_unblur = true;
            assert!(
                (st.probe.unblur_fade_from_dark - 1.0).abs() < 1e-4,
                "Pre-wake direct CarPlay must lift cleanly from pure #000000 obsidian"
            );
        }
    }
    assert!(saw_obsidian_unblur);
    assert!(engine.frame().carplay.unblur >= 0.999);
    assert!(engine.frame().carplay.w >= 0.999);
}

#[test]
fn wave25_cold_reverse_warms_when_settled_stale_blur_gates_dpfg_and_dark_idr_zero_topbar() {
    use crate::state::{KodoInput, ReverseExitPhase, Screen};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("GLES2 GC2000 renderer");
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    // 1. Steady cold-boot Reverse unblocks `deferred_warm_allowed` & `warm_next_deferred()`
    //    so `GREENLIGHT_KODO_WARMED` never stalls 24-28 s while backing out of a garage!
    let mut eng = KodoEngine::new_live();
    eng.enter_cold_reverse_boot(true, false);
    renderer.warm_reverse_path();
    assert_eq!(renderer.compiled_shader_count(), 2);
    for _ in 0..20 {
        now += dt as f64;
        eng.step(dt, now);
        renderer.render_frame(&eng, 0);
    }
    assert!(
        renderer.is_deferred_warm_allowed(),
        "steady live cold-Reverse must allow paced deferred warmup"
    );
    while renderer.warm_next_deferred() {}
    assert!(renderer.is_all_warmed());

    // 2. `Reverse -> CarPlay` exit keeps `has_stale_reverse_blur() == true` through `UnblurringCarPlay`
    //    and clears it on the first `Idle` GLES2 frame (prevents DP-FG from bypassing VRAM clear!).
    renderer.set_external_carplay_texture(Some((77, true)));
    eng.handle_input(KodoInput::CarPlayConnected(true), now);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), now);
    eng.handle_input(KodoInput::ReverseChanged { engaged: false }, now);
    assert_eq!(eng.frame().screen, Screen::CarPlay);
    assert_eq!(
        eng.frame().reverse.exit_phase,
        ReverseExitPhase::UnblurringCarPlay
    );
    now += dt as f64;
    eng.step(dt, now);
    renderer.render_frame(&eng, 0);
    assert!(renderer.has_captured_reverse_exit_blur());
    assert!(renderer.has_stale_reverse_blur());
    // Finish 240 ms UnblurringCarPlay -> Idle, WITHOUT rendering the post-Idle GLES2 frame yet:
    for _ in 0..18 {
        now += dt as f64;
        eng.step(dt, now);
    }
    assert_eq!(eng.frame().reverse.exit_phase, ReverseExitPhase::Idle);
    assert!(
        renderer.has_stale_reverse_blur(),
        "stale Reverse blur flag MUST stay true until 1 GLES2 Idle frame clears fbo_blur_b!"
    );
    renderer.render_frame(&eng, 0);
    assert!(
        !renderer.has_stale_reverse_blur(),
        "first GLES2 Idle frame must clear fbo_blur_b and release DP-FG gate"
    );

    // 3. Mid-Reverse camera lock loss holds pure #000000 (0 draw calls, 0 CarPlay/Home flash!).
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, now);
    eng.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        now,
    );
    for _ in 0..15 {
        now += dt as f64;
        eng.step(dt, now);
        renderer.render_frame(&eng, 0);
    }
    eng.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: false,
            warming_up: true,
        },
        now,
    );
    now += dt as f64;
    eng.step(dt, now);
    renderer.render_frame(&eng, 0);
    assert_eq!(renderer.last_stats().draw_calls, 0);
    assert_eq!(renderer.last_stats().active_ui_planes, 0);

    // 4. Pre-wake direct CarPlay waiting for first IDR (`waiting_dark_cp_idr`): pure #000000,
    //    0 draw calls, 0 Top Bar, 0 Home planes, 0 Boot Veil replay!
    let mut eng_wait = KodoEngine::new_live();
    eng_wait.set_paired_devices(&[crate::state::PairedDeviceUi::new(
        "Navigator’s iPhone",
        false,
        true,
    )]);
    eng_wait.enter_cold_stealth_sleep();
    eng_wait.arm_boot_veil_for_wake();
    eng_wait.handle_input(KodoInput::CarPlayConnected(true), 5.0);
    eng_wait.handle_input(KodoInput::WakeSleep { awake: true }, 6.0);
    eng_wait.step(dt, 6.016);
    renderer.render_frame(&eng_wait, 0);
    assert_eq!(eng_wait.frame().screen, Screen::CarPlay);
    assert_eq!(renderer.last_stats().draw_calls, 0);
    assert_eq!(renderer.last_stats().active_ui_planes, 0);
    assert!(!renderer.last_stats().probe.boot_veil_drawn);
}

/// Local test helper mirroring the exact `REVERSE_DEINT_2D_FRAG` snapped-center luma comb formula
/// (including `GL_LINEAR` evaluation on `480p` textures and optional RGB565 quantization).
fn eval_luma_deint_2d(
    width: usize,
    height: usize,
    pixels_top_down: &[[f32; 3]],
    x: usize,
    row_top_down: usize,
    deint: [f32; 4],
) -> [f32; 3] {
    let luma = |c: [f32; 3]| -> f32 { 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2] };
    // Exact GL_LINEAR vertical sample at normalized V on a `height`-row texture (`CLAMP_TO_EDGE`).
    let sample_linear_v = |v: f32| -> [f32; 3] {
        let f = v.clamp(0.0, 1.0) * height as f32 - 0.5;
        let r0 = (f.floor().clamp(0.0, (height - 1) as f32)) as usize;
        let r1 = (r0 + 1).min(height - 1);
        let frac = (f - r0 as f32).clamp(0.0, 1.0);
        let a = pixels_top_down[r0 * width + x];
        let b = pixels_top_down[r1 * width + x];
        [
            a[0] + (b[0] - a[0]) * frac,
            a[1] + (b[1] - a[1]) * frac,
            a[2] + (b[2] - a[2]) * frac,
        ]
    };
    if deint[0] <= 0.5 {
        return pixels_top_down[row_top_down * width + x];
    }
    let dy = deint[2];
    let h = deint[3];
    let row = (row_top_down as f32).clamp(0.0, h - 1.0);
    let y_curr = (row + 0.5) * dy;
    let mut curr = sample_linear_v(y_curr);
    if (row.rem_euclid(2.0) - deint[1]).abs() > 0.5 {
        let y_above = if row < 1.0 { y_curr + dy } else { y_curr - dy };
        let y_below = if row > h - 2.0 {
            y_curr - dy
        } else {
            y_curr + dy
        };
        let above = sample_linear_v(y_above);
        let below = sample_linear_v(y_below);
        let yc = luma(curr);
        let ya = luma(above);
        let yb = luma(below);
        let comb_peak = (yc - ya.max(yb)).max(ya.min(yb) - yc).max(0.0);
        if comb_peak > 0.055 {
            let dy2 = dy + dy;
            let y_above2 = if row < 2.0 {
                y_curr + dy2
            } else {
                y_curr - dy2
            };
            let y_below2 = if row > h - 3.0 {
                y_curr - dy2
            } else {
                y_curr + dy2
            };
            let ya2 = luma(sample_linear_v(y_above2));
            let yb2 = luma(sample_linear_v(y_below2));
            let same_diff = (yc - ya2).abs().min((yc - yb2).abs());
            let comb = (comb_peak - same_diff).max(0.0);
            let t = ((comb - 0.055) / (0.16 - 0.055)).clamp(0.0, 1.0);
            let w = t * t * (3.0 - 2.0 * t);
            let interp = [
                0.5 * (above[0] + below[0]),
                0.5 * (above[1] + below[1]),
                0.5 * (above[2] + below[2]),
            ];
            curr = [
                curr[0] + (interp[0] - curr[0]) * w,
                curr[1] + (interp[1] - curr[1]) * w,
                curr[2] + (interp[2] - curr[2]) * w,
            ];
        }
    }
    curr
}

#[test]
fn reverse_deinterlace_static_1px_lines_rgb565_noise_and_red_comb_behavior() {
    use crate::renderer::ReverseDeinterlaceState;

    const W: usize = 32;
    const H: usize = 480;
    let mut img = vec![[0.10_f32, 0.12, 0.14]; W * H];
    // 1 px white horizontal lines on even row (10), odd row (15), top edge (0), bottom edge (H-1).
    for row in [0usize, 10, 15, H - 1] {
        for x in 0..W {
            img[row * W + x] = [0.95, 0.95, 0.95];
        }
    }
    // 1 px dark line inside a bright static band (row 40).
    for row in 36..=44 {
        for x in 0..W {
            img[row * W + x] = if row == 40 {
                [0.05, 0.05, 0.05]
            } else {
                [0.85, 0.85, 0.85]
            };
        }
    }
    // Sharp static horizontal step edge (dark rows 80..99, bright rows 100..119).
    for row in 100..120 {
        for x in 0..W {
            img[row * W + x] = [0.90, 0.88, 0.84];
        }
    }
    // Static 1-LSB RGB565 red/blue quantization flicker (1/31 = 0.03226) on rows 160..176:
    // must NOT trigger deinterlace blending (`luma` delta <= 0.023 < 0.055 threshold).
    for row in 160..176 {
        let delta_rb = if row % 2 == 0 { 1.0 / 31.0 } else { 0.0 };
        for x in 0..W {
            img[row * W + x] = [0.40 + delta_rb, 0.40, 0.40 + delta_rb];
        }
    }

    let phase0 = ReverseDeinterlaceState {
        enabled: true,
        field_phase: 0,
        source_height: H as u16,
    }
    .to_uniform_vec4();
    let phase1 = ReverseDeinterlaceState {
        enabled: true,
        field_phase: 1,
        source_height: H as u16,
    }
    .to_uniform_vec4();

    for row in 0..H {
        let p0 = eval_luma_deint_2d(W, H, &img, 16, row, phase0);
        let p1 = eval_luma_deint_2d(W, H, &img, 16, row, phase1);
        let orig = img[row * W + 16];
        for c in 0..3 {
            assert!(
                (p0[c] - orig[c]).abs() < 1e-4,
                "row {row} phase0 drifted from static original: {p0:?} vs {orig:?}"
            );
            assert!(
                (p1[c] - orig[c]).abs() < 1e-4,
                "row {row} phase1 drifted from static original: {p1:?} vs {orig:?}"
            );
            assert!(
                (p0[c] - p1[c]).abs() < 1e-4,
                "row {row} exhibited vertical bob between phase0 and phase1: {p0:?} vs {p1:?}"
            );
        }
    }

    // Pure-red moving comb (high R in odd rows, dark in even rows) with uncorrelated G/B variation
    // at y±2 must NOT cancel out (luma comb avoids cross-channel cancellation).
    let mut red_img = vec![[0.05_f32, 0.05, 0.05]; W * H];
    for row in 200..220 {
        for x in 0..W {
            red_img[row * W + x] = if row % 2 == 1 {
                [0.95, 0.05, 0.05]
            } else {
                [0.05, 0.05, 0.05]
            };
        }
    }
    let out_even = eval_luma_deint_2d(W, H, &red_img, 8, 208, phase0);
    assert!(
        out_even[0] > 0.85,
        "pure-red combed bar must deinterlace on inactive even row, got {out_even:?}"
    );
}

#[test]
fn reverse_deinterlace_combed_moving_vertical_edge_eliminates_combing_and_advances_phase0_to_phase1()
 {
    use crate::renderer::ReverseDeinterlaceState;

    const W: usize = 64;
    const H: usize = 480;
    let bg = [0.08_f32, 0.10, 0.12];
    let fg = [0.92_f32, 0.90, 0.86];
    let mut img = vec![bg; W * H];
    // V4L2_FIELD_INTERLACED_BT layout:
    // - Odd rows (1,3,5...) = Bottom Field (t = 0 ms): bright vertical bar at x in [16, 32).
    // - Even rows (0,2,4...) = Top Field (t = 16.67 ms): same bar moved +4 px to x in [20, 36).
    for row in 0..H {
        let (x0, x1) = if row % 2 == 1 { (16, 32) } else { (20, 36) };
        for x in x0..x1 {
            img[row * W + x] = fg;
        }
    }

    let phase0 = ReverseDeinterlaceState {
        enabled: true,
        field_phase: 0, // Bottom Field (odd rows, t=0)
        source_height: H as u16,
    }
    .to_uniform_vec4();
    let phase1 = ReverseDeinterlaceState {
        enabled: true,
        field_phase: 1, // Top Field (even rows, t=16.67 ms)
        source_height: H as u16,
    }
    .to_uniform_vec4();
    let passthrough = ReverseDeinterlaceState {
        enabled: false,
        field_phase: 0,
        source_height: H as u16,
    }
    .to_uniform_vec4();
    // Non-480p height must fail closed to passthrough to prevent GL_LINEAR cross-field bleed.
    let non_480p = ReverseDeinterlaceState {
        enabled: true,
        field_phase: 0,
        source_height: 576,
    }
    .to_uniform_vec4();
    assert_eq!(non_480p, [0.0, 0.0, 0.0, 0.0]);

    for row in [0usize, 1, 2, 100, 101, 239, 240, H - 2, H - 1] {
        for x in 0..W {
            let exp0 = if (16..32).contains(&x) { fg } else { bg };
            let got0 = eval_luma_deint_2d(W, H, &img, x, row, phase0);
            let exp1 = if (20..36).contains(&x) { fg } else { bg };
            let got1 = eval_luma_deint_2d(W, H, &img, x, row, phase1);
            let got_raw = eval_luma_deint_2d(W, H, &img, x, row, passthrough);
            for c in 0..3 {
                assert!(
                    (got0[c] - exp0[c]).abs() < 1e-4,
                    "phase0 combing at ({x},{row}): got={got0:?} exp={exp0:?}"
                );
                assert!(
                    (got1[c] - exp1[c]).abs() < 1e-4,
                    "phase1 combing at ({x},{row}): got={got1:?} exp={exp1:?}"
                );
                assert_eq!(got_raw[c], img[row * W + x][c]);
            }
        }
    }
}

#[test]
fn reverse_deinterlace_2d_shader_dispatch_and_direct_carplay_isolation() {
    use crate::renderer::ReverseDeinterlaceState;
    use crate::state::KodoInput;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("mock KodoRenderer init");
    let mut eng = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0;
    eng.handle_input(KodoInput::ReverseChanged { engaged: true }, now);
    eng.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        now,
    );
    for _ in 0..16 {
        now += dt as f64;
        eng.step(dt, now);
    }
    assert_eq!(eng.frame().screen, Screen::Reverse);
    assert!(eng.frame().reverse.video_alpha >= 0.999);

    // 1. Settled 2D DMABUF Reverse (`RG16` -> `is_external_oes == false`) with active 480p deint
    //    routes through dedicated 1-sampler `REVERSE_DEINT_2D_FRAG` (Phase 0: Bottom/odd rows = 1.0).
    renderer.set_external_reverse_texture(Some((77, false)));
    renderer.set_reverse_deinterlace(ReverseDeinterlaceState {
        enabled: true,
        field_phase: 0,
        source_height: 480,
    });
    mock_gl::reset_last_deint_4f();
    renderer.render_frame(&eng, 0);
    assert_eq!(mock_gl::deint_4f_calls(), 1);
    assert_eq!(
        mock_gl::last_deint_4f(),
        [1.0, 1.0, 1.0 / 480.0, 480.0],
        "2D Reverse phase 0 must select Bottom Field (odd rows)"
    );
    assert!(renderer.programs.reverse_deint_2d.is_ready());
    assert_eq!(renderer.last_stats().fullscreen_passes, 1);
    assert_eq!(renderer.last_stats().fullscreen_blended_passes, 0);

    // 2. Next VSync Phase 1 (Top Field -> even rows = 0.0).
    renderer.set_reverse_deinterlace(ReverseDeinterlaceState {
        enabled: true,
        field_phase: 1,
        source_height: 480,
    });
    mock_gl::reset_last_deint_4f();
    renderer.render_frame(&eng, 0);
    assert_eq!(mock_gl::deint_4f_calls(), 1);
    assert_eq!(
        mock_gl::last_deint_4f(),
        [1.0, 0.0, 1.0 / 480.0, 480.0],
        "2D Reverse phase 1 must select Top Field (even rows)"
    );

    // 3. 2D SHM fallback path also routes through `REVERSE_DEINT_2D_FRAG` when active at 480p.
    renderer.set_external_reverse_texture(None);
    mock_gl::reset_last_deint_4f();
    renderer.render_frame(&eng, 0);
    assert_eq!(mock_gl::deint_4f_calls(), 1);
    assert_eq!(mock_gl::last_deint_4f(), [1.0, 0.0, 1.0 / 480.0, 480.0]);

    // 4. Progressive capture (`enabled = false`) and non-480p height bypass `REVERSE_DEINT_2D_FRAG`
    //    completely (`deint_4f_calls == 0`).
    renderer.set_external_reverse_texture(Some((77, false)));
    renderer.set_reverse_deinterlace(ReverseDeinterlaceState {
        enabled: false,
        field_phase: 1,
        source_height: 480,
    });
    mock_gl::reset_last_deint_4f();
    renderer.render_frame(&eng, 0);
    assert_eq!(
        mock_gl::deint_4f_calls(),
        0,
        "progressive Reverse must bypass deinterlace shader"
    );

    renderer.set_reverse_deinterlace(ReverseDeinterlaceState {
        enabled: true,
        field_phase: 0,
        source_height: 576,
    });
    mock_gl::reset_last_deint_4f();
    renderer.render_frame(&eng, 0);
    assert_eq!(
        mock_gl::deint_4f_calls(),
        0,
        "non-480p Reverse must fail closed and bypass deinterlace shader"
    );

    // 5. Direct external-OES CarPlay (`REVERSE_EXT_FRAG`) NEVER touches `uDeint` even when
    //    `reverse_deint` is active.
    renderer.set_reverse_deinterlace(ReverseDeinterlaceState {
        enabled: true,
        field_phase: 0,
        source_height: 480,
    });
    renderer.set_external_carplay_texture(Some((99, true)));
    let mut cp_eng = KodoEngine::new_live();
    cp_eng.handle_input(KodoInput::CarPlayConnected(true), 0.0);
    cp_eng.handle_input(KodoInput::CarPlayVideoReady(true), 0.0);
    cp_eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), 0.0);
    for i in 1..=30 {
        cp_eng.step(dt, f64::from(i) * f64::from(dt));
    }
    assert_eq!(cp_eng.frame().screen, Screen::CarPlay);
    mock_gl::reset_last_deint_4f();
    renderer.render_frame(&cp_eng, 0);
    assert_eq!(
        mock_gl::deint_4f_calls(),
        0,
        "Direct external-OES CarPlay must never invoke Reverse deinterlacing"
    );
}
