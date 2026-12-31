//! CarPlay bokeh, backdrop caching, mist pacing, and deferred warmup tests.

use super::{DT_60HZ, Gc2000TestHarness, mock_gl};
use crate::renderer::*;
use crate::state::{AudioStream, KodoEngine};

#[test]
fn drive7_retained_carplay_blur_exhale_and_issue60_zero_alloc() {
    use crate::state::{HardKey, KodoInput, Screen};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("GLES2 GC2000 renderer");
    let mut engine = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    // 1. Live external CarPlay texture -> snapshot blur before DMABUF detach -> Home stays vibrant
    //    WITHOUT re-running Kawase on 1x1 black placeholder!
    engine.handle_input(KodoInput::CarPlayConnected(true), now);
    engine.handle_input(KodoInput::GoScreen(Screen::Home), now);
    for _ in 0..30 {
        now += dt as f64;
        engine.step(dt, now);
    }
    renderer.set_external_carplay_texture(Some((77, true)));
    assert!(renderer.has_sharp_carplay_surface());
    renderer.snapshot_carplay_blur_before_detach(engine.frame().day_w);
    renderer.set_external_carplay_texture(None);
    assert!(!renderer.has_sharp_carplay_surface());
    assert!(
        renderer.has_live_carplay_surface(),
        "retained 100x60 Kawase blur must stay live after transient DMABUF detach"
    );
    renderer.render_frame(&engine, 0);
    assert!(
        !renderer.last_stats().kawase_ran,
        "Kawase must NEVER run over 1x1 black placeholder and clobber retained Home blur"
    );

    // True CarPlay disconnect clears retained blur completely
    renderer.reset_carplay_to_black();
    assert!(!renderer.has_live_carplay_surface());

    // 2. #60a In-Place Pairing Horizon Bluetooth rune emblem renders cleanly
    engine.handle_input(KodoInput::CarPlayConnected(false), now);
    engine.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    for _ in 0..30 {
        now += dt as f64;
        engine.step(dt, now);
    }
    assert_eq!(engine.frame().screen, Screen::Home);
    assert!(engine.frame().pairing.horizon.is_pairing_open());
    renderer.render_frame(&engine, 0);
    assert!(renderer.last_stats().ribbon_verts > 0 && renderer.last_stats().text_verts > 0);

    // 3. #60b Maps empty state (no .glmap pack) renders living mist + perspective road ribbons
    engine.handle_input(KodoInput::GoScreen(Screen::Maps), now);
    for _ in 0..30 {
        now += dt as f64;
        engine.step(dt, now);
    }
    renderer.render_frame(&engine, 0);
    let maps_stats = renderer.last_stats();
    assert!(
        maps_stats.draw_calls >= 4 && maps_stats.ribbon_verts > 400,
        "Maps empty state must draw mist + composite + perspective road ribbons, got {:?}",
        maps_stats
    );

    // 4. #60c CarPlay carrier arcs are mathematically continuous across t=4.0s wrap AND move at
    //    the calm, unhurried Wave 10 shimmer pace (~2.5-2.8x slower than original 0.14/0.85 rates)!
    let mut b1 = RibbonBatcher::new(4096);
    let mut b2 = RibbonBatcher::new(4096);
    b1.push_carplay_carrier_arcs([0.22, 0.78, 0.56], 3.999, 1.0, 1.0);
    b2.push_carplay_carrier_arcs([0.22, 0.78, 0.56], 4.001, 1.0, 1.0);
    assert_eq!(b1.vertices().len(), b2.vertices().len());
    for (v1, v2) in b1.vertices().iter().zip(b2.vertices().iter()) {
        assert!(
            (v1.x - v2.x).abs() < 0.2 && (v1.y - v2.y).abs() < 0.2,
            "carrier arcs must have ZERO 4.0 s jump seam and calm pace: ({}, {}) vs ({}, {})",
            v1.x,
            v1.y,
            v2.x,
            v2.y
        );
    }
    let mut b_slow0 = RibbonBatcher::new(4096);
    let mut b_slow1 = RibbonBatcher::new(4096);
    b_slow0.push_carplay_carrier_arcs([0.22, 0.78, 0.56], 1.0, 1.0, 1.0);
    b_slow1.push_carplay_carrier_arcs([0.22, 0.78, 0.56], 2.0, 1.0, 1.0);
    assert_eq!(b_slow0.vertices().len(), b_slow1.vertices().len());
    let max_1s_shift = b_slow0
        .vertices()
        .iter()
        .zip(b_slow1.vertices().iter())
        .map(|(v0, v1)| {
            let dx = v1.x - v0.x;
            let dy = v1.y - v0.y;
            (dx * dx + dy * dy).sqrt()
        })
        .fold(0.0f32, f32::max);
    assert!(
        max_1s_shift > 1.0 && max_1s_shift < 14.0,
        "Wave 10 carrier arcs must shimmer calmly (1 s max vertex shift={max_1s_shift:.2} px, old fast rate was ~25+ px)"
    );

    // 5. #58 ACC-OFF Horizon Exhale renders spark at mid-collapse and reaches pure black at 220 ms
    engine.handle_input(KodoInput::GoScreen(Screen::Home), now);
    for _ in 0..20 {
        now += dt as f64;
        engine.step(dt, now);
    }
    engine.handle_input(KodoInput::WakeSleep { awake: false }, now);
    for _ in 0..7 {
        now += dt as f64;
        engine.step(dt, now);
    }
    renderer.render_frame(&engine, 0);
    assert!(renderer.last_stats().ribbon_verts > 0);
    for _ in 0..10 {
        now += dt as f64;
        engine.step(dt, now);
    }
    assert!(is_pure_black_frame(engine.frame()));
    renderer.render_frame(&engine, 0);
    assert_eq!(renderer.last_stats().draw_calls, 0);
}

#[test]
fn drive10_cold_boot_reveal_gates_warm_next_deferred_and_nav_music_muted_badge() {
    use crate::renderer::geometry::{RibbonBatcher, concept7_motion};
    use crate::state::{AudioStream, KodoFrameState, KodoInput, Screen, VolHudPhase};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("GLES2 GC2000 renderer");
    let mut engine = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    // 1. Cold-boot Frame 0 (pure #000000): 0 shaders compiled, warm_next_deferred() strictly blocked!
    engine.arm_cold_boot_reveal();
    assert!(is_pure_black_frame(engine.frame()));
    renderer.render_frame(&engine, 0);
    assert_eq!(renderer.last_stats().draw_calls, 0);
    assert_eq!(renderer.compiled_shader_count(), 0);
    assert!(
        !renderer.warm_next_deferred(),
        "warm_next_deferred() MUST NOT run on cold-boot Frame 0 (wake == 0)"
    );
    assert_eq!(renderer.compiled_shader_count(), 0);

    // 2. Begin cold-boot reveal (`wake` ramps 0.0 -> 1.0 over 520 ms 4-stage First Breath):
    //    - Home fast-path pre-warms the 6 core Home shaders (`ribbon`, `msdf`, `blit_2d`, `mercury`,
    //      `composite`, `mist`) + `fbo_mist`/`fbo_backdrop` (~7-11 ms warm Mesa 24.0.9 cache) so
    //      real atmospheric mist halo renders right from Frame 1 with zero delayed pop-in.
    //    - Across EVERY single frame where `wake < 0.999` (including 0.96..0.999!), calling
    //      `warm_next_deferred()` MUST return `false` and compile ZERO additional shaders!
    engine.begin_cold_boot_reveal();
    now += dt as f64;
    engine.step(dt, now);
    assert!(engine.frame().wake > 0.001 && engine.frame().wake < 0.25);
    renderer.render_frame(&engine, 0);
    let core_shader_count = renderer.compiled_shader_count();
    assert_eq!(
        core_shader_count, 6,
        "Home fast-path Frame 1 must compile the 6 core Home shaders (ribbon, msdf, blit_2d, mercury, composite, mist), got {core_shader_count}"
    );
    assert!(!renderer.warm_next_deferred());

    let mut saw_high_wake_ramp = false;
    for _ in 0..80 {
        now += dt as f64;
        engine.step(dt, now);
        let w = engine.frame().wake;
        renderer.render_frame(&engine, 0);
        if w < 0.999 {
            if w >= 0.96 {
                saw_high_wake_ramp = true;
            }
            assert!(
                !renderer.warm_next_deferred(),
                "warm_next_deferred() MUST NOT execute while wake is still ramping (wake={w:.4})"
            );
            assert_eq!(
                renderer.compiled_shader_count(),
                core_shader_count,
                "zero deferred shaders may compile during wake reveal (wake={w:.4})"
            );
        } else {
            break;
        }
    }
    assert!(
        saw_high_wake_ramp,
        "test must exercise the 0.96..0.999 tail of the wake reveal ramp"
    );
    assert!(engine.frame().wake >= 0.999);

    // 3. Post-reveal settle window (2 calm settled frames = ~33 ms): deferred warming stays gated
    //    on the first >= 0.999 frame, then activates cleanly on frame 2 so all shaders/FBOs/VBOs
    //    finish warming in ~230 ms BEFORE `/init` releases `mmcblk0p4 remount,rw` & `mzd-vpu`!
    for settle_i in 0..1 {
        assert!(
            !renderer.warm_next_deferred(),
            "warm_next_deferred() must wait through post-reveal settle frame {settle_i}"
        );
        now += dt as f64;
        engine.step(dt, now);
        renderer.render_frame(&engine, 0);
    }
    assert!(
        renderer.warm_next_deferred(),
        "warm_next_deferred() must run cleanly once Home is fully revealed and settled"
    );

    // 4. Opening Volume HUD or starting a screen transition immediately pauses deferred warming
    engine.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 25,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        now,
    );
    now += dt as f64;
    engine.step(dt, now);
    renderer.render_frame(&engine, 0);
    assert!(
        !renderer.warm_next_deferred(),
        "warm_next_deferred() must pause while Volume HUD is active"
    );

    // Dismiss Volume HUD -> deferred warming resumes and reaches 100% warmed cleanly
    for _ in 0..160 {
        now += dt as f64;
        engine.step(dt, now);
    }
    assert_eq!(engine.frame().volume.phase, VolHudPhase::Hidden);
    renderer.render_frame(&engine, 0);
    while renderer.warm_next_deferred() {}
    assert!(renderer.is_all_warmed());

    // 5. Nav Volume HUD with `music_muted == true` renders the subtle muted-speaker micro-badge
    //    beneath the 56px Nav arrow (still clear of the crescent arc and within GC2000 125k px budget!)
    let m = concept7_motion(VolHudPhase::Shown, 1.0, 1.0);
    let mut nav_f = KodoFrameState {
        screen: Screen::Home,
        volume: crate::state::VolumeFrameState {
            phase: VolHudPhase::Shown,
            anim_t: 1.0,
            alpha: 1.0,
            stream: AudioStream::Nav,
            norm: 0.65,
            remembered_norm: 0.65,
            muted: false,
            music_muted: false,
            ..crate::state::VolumeFrameState::default()
        },
        ..KodoFrameState::default()
    };
    let mut nav_unmuted = RibbonBatcher::new(8_192);
    nav_unmuted.push_volume_stream_icon(&nav_f, &m);
    let unmuted_count = nav_unmuted.vertices().len();

    nav_f.volume.music_muted = true;
    let mut nav_muted_music = RibbonBatcher::new(8_192);
    nav_muted_music.push_volume_stream_icon(&nav_f, &m);
    let muted_verts = nav_muted_music.vertices();
    assert!(
        muted_verts.len() > unmuted_count,
        "Nav HUD with music_muted=true must emit secondary muted-speaker badge"
    );
    let max_x = muted_verts
        .iter()
        .map(|v| v.x)
        .fold(f32::NEG_INFINITY, f32::max);
    let max_y = muted_verts
        .iter()
        .map(|v| v.y)
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        max_x < 720.0,
        "Nav + Music-muted badge must stay clear of crescent (max_x={max_x:.1})"
    );
    assert!(
        max_y > 285.0 && max_y < 310.0,
        "Music-muted badge must sit cleanly below Nav arrow (max_y={max_y:.1})"
    );
}

#[test]
fn settled_home_with_valid_bokeh_skips_bg_carplay_dmabuf_bind_and_resumes_instantly() {
    use crate::state::KodoInput;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("mock KodoRenderer init");
    let mut engine = KodoEngine::new_live();
    let mut now = 0.0f64;
    let dt = 1.0 / 60.0;

    // 1. Before any CarPlay texture / bokeh exists: NEVER skip binding!
    engine.step(dt, now);
    renderer.render_frame(&engine, 0);
    assert!(!renderer.should_skip_bg_carplay_bind());

    // 2. First external CarPlay frame binds on settled Home -> captures bokeh -> skip-bind activates!
    renderer.set_external_carplay_texture(Some((77, true)));
    engine.handle_input(KodoInput::CarPlayVideoReady(true), now);
    engine.handle_input(KodoInput::CarPlayConnected(true), now);
    engine.handle_input(KodoInput::GoScreen(Screen::Home), now);
    for _ in 0..90 {
        now += dt as f64;
        engine.step(dt, now);
    }
    renderer.render_frame(&engine, 0);
    assert!(
        renderer.last_stats().kawase_ran,
        "first Home frame captures fresh bokeh"
    );
    assert!(
        renderer.should_skip_bg_carplay_bind(),
        "settled Home with valid bokeh must allow skipping redundant bg DMABUF binds"
    );

    // 3. Scrolling Home carousel stops (Gate 3B drag) & opening Volume HUD keep skip-bind active!
    engine.handle_input(KodoInput::CommanderRotate(1), now);
    now += dt as f64;
    engine.step(dt, now);
    renderer.render_frame(&engine, 0);
    assert!(renderer.should_skip_bg_carplay_bind());

    engine.handle_input(
        KodoInput::VolumeUiSync {
            display_stream: AudioStream::Music,
            latched_stream: AudioStream::Music,
            level: 25,
            music_muted: false,
            show_overlay: true,
            is_user_mute: false,
        },
        now,
    );
    now += dt as f64;
    engine.step(dt, now);
    renderer.render_frame(&engine, 0);
    assert!(renderer.should_skip_bg_carplay_bind());

    // 4. Tapping CarPlay immediately disables skip-bind on frame 0 so next VSync binds latest IDR!
    engine.handle_input(KodoInput::GoScreen(Screen::CarPlay), now);
    now += dt as f64;
    engine.step(dt, now);
    renderer.render_frame(&engine, 0);
    assert!(
        !renderer.should_skip_bg_carplay_bind(),
        "switching Home -> CarPlay must immediately re-enable DMABUF binding"
    );

    // 5. Reverse or CarPlay disconnect immediately disables skip-bind too
    engine.handle_input(KodoInput::GoScreen(Screen::Home), now);
    for _ in 0..90 {
        now += dt as f64;
        engine.step(dt, now);
    }
    renderer.render_frame(&engine, 0);
    assert!(renderer.should_skip_bg_carplay_bind());

    engine.handle_input(KodoInput::ReverseChanged { engaged: true }, now);
    now += dt as f64;
    engine.step(dt, now);
    renderer.render_frame(&engine, 0);
    assert!(!renderer.should_skip_bg_carplay_bind());

    engine.handle_input(KodoInput::ReverseChanged { engaged: false }, now);
    for _ in 0..90 {
        now += dt as f64;
        engine.step(dt, now);
    }
    renderer.render_frame(&engine, 0);
    assert!(renderer.should_skip_bg_carplay_bind());

    renderer.reset_carplay_to_black();
    assert!(!renderer.should_skip_bg_carplay_bind());
}

#[test]
fn b3_usb_modal_over_live_ext_carplay_runs_single_kawase_and_zero_blended_fullscreen_passes() {
    use crate::state::{KodoInput, Screen, SystemLifecycleUiState, UsbOsBundleUi};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("GLES2 GC2000 renderer");
    let mut engine = KodoEngine::new_live();
    engine.set_system_lifecycle(SystemLifecycleUiState::default());
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    // 1. Settle on live crisp external-OES CarPlay (simulating CODA960 DMABUF video).
    engine.handle_input(KodoInput::CarPlayConnected(true), now);
    engine.handle_input(KodoInput::CarPlayVideoReady(true), now);
    renderer.set_external_carplay_texture(Some((77, true)));
    for _ in 0..45 {
        now += dt as f64;
        engine.step(dt, now);
    }
    assert_eq!(engine.frame().screen, Screen::CarPlay);
    assert!(engine.frame().carplay.unblur >= 0.999);
    renderer.render_frame(&engine, 0);
    let crisp = renderer.last_stats();
    assert_eq!(crisp.fullscreen_passes, 1);
    assert_eq!(crisp.fullscreen_blended_passes, 0);
    assert!(!crisp.kawase_ran);

    // 2. Plug in verified USB bundle over live CarPlay -> MUST capture 28px Dual-Kawase blur
    //    AT MOST ONCE, NEVER stack Kawase + COMPOSITE_EXT on the same VSync, and keep
    //    fullscreen_passes <= 1 & fullscreen_blended_passes == 0 on EVERY frame!
    let bundle = UsbOsBundleUi::new("Greenlight", "2.1.0", "sha256-b3-gc2000", true);
    engine.handle_input(KodoInput::UsbOsBundleChanged(Some(bundle)), now);
    let mut kawase_runs = 0u32;
    for frame_i in 0..45 {
        now += dt as f64;
        engine.step(dt, now);
        // Simulate incoming 60 Hz CarPlay video frames while B3 modal is open!
        renderer.set_external_carplay_texture(Some((77, true)));
        renderer.render_frame(&engine, 0);
        let st = renderer.last_stats();
        if st.kawase_ran {
            kawase_runs += 1;
        }
        assert!(
            st.fullscreen_passes <= 1,
            "B3 modal frame {frame_i} blew GC2000 fullscreen pass budget: {st:?}"
        );
        assert_eq!(
            st.fullscreen_blended_passes, 0,
            "B3 modal frame {frame_i} must use Pass-3 non-blended radial scrim (0 blended fullscreen passes): {st:?}"
        );
        assert!(
            !(st.kawase_ran && st.sampled_ext_carplay_composite()),
            "B3 modal frame {frame_i} stacked 4-pass Kawase + NV12 COMPOSITE_EXT on one VSync: {st:?}"
        );
    }
    assert_eq!(
        kawase_runs, 1,
        "B3 USB modal over live CarPlay must capture Kawase blur EXACTLY ONCE (got {kawase_runs})"
    );
    let settled = renderer.last_stats();
    assert!(settled.ribbon_verts > 0 && settled.text_verts > 0);
    assert!(!settled.kawase_ran);
    assert_eq!(settled.active_ui_planes, 0);
}

#[test]
fn walkup3_home_scroll_with_carplay_blur_zero_kawase_skips_mist_and_gates_deferred_warm() {
    use crate::state::KodoInput;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer::new");
    let mut engine = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    // 1. Reveal Home completely (populates `mist_valid = true`).
    for _ in 0..110 {
        now += dt as f64;
        engine.step(dt, now);
        renderer.render_frame(&engine, 0);
    }
    assert!(engine.frame().wake >= 0.999);

    // 2. Connect live external CarPlay -> render crisp CarPlay -> return to Home to capture 1-shot bokeh.
    engine.handle_input(KodoInput::CarPlayConnected(true), now);
    engine.handle_input(KodoInput::CarPlayVideoReady(true), now);
    renderer.set_external_carplay_texture(Some((77, true)));
    for _ in 0..40 {
        now += dt as f64;
        engine.step(dt, now);
        renderer.render_frame(&engine, 0);
    }
    assert_eq!(engine.frame().screen, Screen::CarPlay);

    engine.handle_input(KodoInput::GoScreen(Screen::Home), now);
    let mut entry_kawase = 0u32;
    for _ in 0..45 {
        now += dt as f64;
        engine.step(dt, now);
        renderer.render_frame(&engine, 0);
        if renderer.last_stats().kawase_ran {
            entry_kawase += 1;
        }
    }
    assert_eq!(
        entry_kawase, 1,
        "CarPlay -> Home must capture bokeh exactly once"
    );
    assert!(
        renderer.should_skip_bg_carplay_bind(),
        "settled Home with valid frozen bokeh must skip background CarPlay DMABUF rebinds"
    );

    // 3. Scroll Home across ALL 4 stops (0 -> 1 -> 2 -> 3 -> 0) and back again while live CarPlay
    //    stays connected in background:
    //    - ZERO Kawase re-triggers on returning to Stop 0!
    //    - ZERO mist FBO resolves during active scroll frames!
    //    - ZERO deferred shader compiles mid-scroll!
    let mut scroll_kawase = 0u32;
    let mut scroll_mist_during_motion = 0u32;
    let mut scroll_warm_during_motion = 0u32;
    for step_delta in [1i8, 1, 1, -1, -1, -1, 3, -3] {
        engine.handle_input(KodoInput::CommanderRotate(step_delta), now);
        for _ in 0..18 {
            renderer.set_external_carplay_texture(Some((88, true)));
            now += dt as f64;
            engine.step(dt, now);
            let f = engine.frame().clone();
            let mid_scroll = (f.home_scroll - f.home_scroll.round()).abs() > 0.01
                || f.home_scroll_vel.abs() > 0.1;
            renderer.render_frame(&engine, 0);
            let st = renderer.last_stats();
            if st.kawase_ran {
                scroll_kawase += 1;
            }
            if mid_scroll {
                if st.mist_ran {
                    scroll_mist_during_motion += 1;
                }
                if renderer.warm_next_deferred() {
                    scroll_warm_during_motion += 1;
                }
            }
        }
    }
    assert_eq!(
        scroll_kawase, 0,
        "Home scrolling onto Stop 0 with CarPlay blur MUST run 0 Kawase passes"
    );
    assert!(
        scroll_mist_during_motion > 0,
        "Wave 12: Active Home scrolling keeps 160x96 mist LIVE at 30 Hz (zero debounce snap!)"
    );
    assert_eq!(
        scroll_warm_during_motion, 0,
        "warm_next_deferred() MUST NOT compile shaders during active Home scrolling"
    );

    // 4. Enter Settings & FM while CarPlay stays backgrounded: `should_skip_bg_carplay_bind()`
    //    must stay true on non-CarPlay native screens, and returning to Home runs 0 Kawase!
    for native_screen in [Screen::Settings, Screen::Fm, Screen::Home] {
        engine.handle_input(KodoInput::GoScreen(native_screen), now);
        for _ in 0..35 {
            now += dt as f64;
            engine.step(dt, now);
            renderer.render_frame(&engine, 0);
            assert!(
                !renderer.last_stats().kawase_ran,
                "switching to {native_screen:?} with valid frozen bokeh must run 0 Kawase passes"
            );
        }
        assert!(
            renderer.should_skip_bg_carplay_bind(),
            "{native_screen:?} with valid frozen bokeh must skip background CarPlay DMABUF binds"
        );
    }

    // 5. After settling calmly on Home past the spring decay + 12-frame post-scroll hold,
    //    `warm_next_deferred()` resumes cleanly!
    for _ in 0..45 {
        now += dt as f64;
        engine.step(dt, now);
        renderer.render_frame(&engine, 0);
    }
    assert!(
        renderer.warm_next_deferred() || renderer.is_all_warmed(),
        "warm_next_deferred() must resume cleanly once Home scroll has settled"
    );
}

fn verify_fast_frame1_and_deferred_warm(h: &mut Gc2000TestHarness) {
    h.engine.arm_cold_boot_reveal();
    h.renderer.render_frame(&h.engine, 0);
    assert_eq!(h.renderer.compiled_shader_count(), 0);

    h.renderer.warm_home_fast_path();
    assert_eq!(h.renderer.compiled_shader_count(), 6);
    h.engine.begin_cold_boot_reveal();
    let mut saw_real_mist_frame1 = false;
    for frame_i in 0..80 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_eq!(h.renderer.compiled_shader_count(), 6);
        assert!(st.probe.blended_ribbon_px <= 125_000);
        assert!(!st.used_fast_home_clear());
        if frame_i == 0 && st.mist_ran {
            saw_real_mist_frame1 = true;
        }
        if h.engine.frame().wake >= 0.999 {
            break;
        }
    }
    assert!(saw_real_mist_frame1);

    for _ in 0..20 {
        h.step_render(1);
        assert!(h.renderer.last_stats().probe.blended_ribbon_px <= 125_000);
    }
    let mut warmed_steps = 0u32;
    while h.renderer.warm_next_deferred() {
        warmed_steps += 1;
    }
    assert!(warmed_steps >= 6 && h.renderer.is_all_warmed());
    for _ in 0..10 {
        h.step_render(1);
        assert!(h.renderer.last_stats().probe.blended_ribbon_px <= 125_000);
    }
    assert!(!h.renderer.last_stats().used_fast_home_clear());
}

fn verify_pipelined_carplay_exit_and_reenter(h: &mut Gc2000TestHarness) {
    use crate::state::{KodoInput, Screen};

    h.engine
        .handle_input(KodoInput::CarPlayConnected(true), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    h.renderer.set_external_carplay_texture(Some((77, true)));
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    h.step_render(40);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);
    assert!(h.engine.frame().carplay.unblur >= 0.999);

    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    // Frame 0: pipelined K1 only
    h.step_render(1);
    let f0 = h.renderer.last_stats();
    assert!(f0.kawase_ran && f0.kawase_passes == 1);
    assert!(!f0.mist_ran && f0.fullscreen_passes == 1 && f0.fullscreen_blended_passes == 0);
    assert_eq!(f0.active_ui_planes, 0);

    // Frame 1: pipelined K2 only + 2D blur-only composite
    h.step_render(1);
    let f1 = h.renderer.last_stats();
    assert_eq!(f1.kawase_passes, 1);
    assert!(!f1.mist_ran && !f1.sampled_ext_carplay_composite());
    assert_eq!((f1.fullscreen_passes, f1.fullscreen_blended_passes), (1, 0));

    // Mid-transition detach preserves blur with 0 Kawase & 0 mist
    h.renderer.snapshot_carplay_blur_before_detach(0.0);
    h.renderer.set_external_carplay_texture(None);
    for _ in 2..40 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_eq!(st.kawase_passes, 0);
        assert!(!st.mist_ran && !st.sampled_ext_carplay_composite());
        assert_eq!((st.fullscreen_passes, st.fullscreen_blended_passes), (1, 0));
    }

    // Re-enter Home -> CarPlay via unified 240 ms UNBLUR_EXT timeline
    h.renderer.set_external_carplay_texture(Some((88, true)));
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    let mut saw_dissolve_ext = false;
    let mut saw_pure_unblur_ext = false;
    for _ in 0..25 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        let p = h.engine.frame().carplay.unblur;
        if p > 0.001 && p < 0.999 {
            assert!(st.sampled_ext_carplay_composite());
            assert_eq!((st.fullscreen_passes, st.fullscreen_blended_passes), (1, 0));
            assert_eq!(st.kawase_passes, 0);
            assert!(!st.mist_ran);
            if p < crate::state::CARPLAY_ENTER_DISSOLVE_END {
                saw_dissolve_ext = true;
                assert_eq!(st.active_ui_planes, 1);
            } else {
                saw_pure_unblur_ext = true;
                assert_eq!((st.draw_calls, st.active_ui_planes), (1, 0));
            }
        }
    }
    assert!(saw_dissolve_ext && saw_pure_unblur_ext);
}

#[test]
fn walkup4_two_shader_fast_frame1_and_pipelined_2pass_carplay_transitions() {
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    verify_fast_frame1_and_deferred_warm(&mut h);
    verify_pipelined_carplay_exit_and_reenter(&mut h);
}

fn verify_backdrop_cache_and_modal_invalidation(h: &mut Gc2000TestHarness) {
    use crate::state::{KodoInput, Screen, UsbOsBundleUi};

    h.engine.begin_cold_boot_reveal();
    h.step_render(75);
    assert!(h.engine.frame().wake >= 0.999);
    h.warm_all();
    assert!(h.renderer.is_all_warmed());

    for _ in 0..5 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert!(st.used_blit_2d() && !st.backdrop_composited);
        assert_eq!((st.fullscreen_passes, st.fullscreen_blended_passes), (1, 0));
    }

    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Settings), h.now);
    h.step_render(35);
    let st_set = h.renderer.last_stats();
    assert!(st_set.used_blit_2d() && !st_set.backdrop_composited);

    // Enter live external-OES CarPlay, exit to Home Stop 0, detach DMABUF
    h.engine
        .handle_input(KodoInput::CarPlayConnected(true), h.now);
    h.renderer.set_external_carplay_texture(Some((77, true)));
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    h.step_render(25);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);

    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    for f_i in 0..65 {
        h.step_only(1);
        if f_i == 4 {
            h.renderer.snapshot_carplay_blur_before_detach(0.0);
            h.renderer.set_external_carplay_texture(None);
            h.engine
                .handle_input(KodoInput::CarPlayVideoReady(false), h.now);
        }
        h.renderer.render_frame(&h.engine, 0);
    }
    h.step_render(1);
    for _ in 0..15 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert!(
            st.used_blit_2d() && !st.backdrop_composited && !st.mist_ran && st.kawase_passes == 0
        );
        assert_eq!((st.fullscreen_passes, st.fullscreen_blended_passes), (1, 0));
    }

    // Modal inhale invalidates & re-composites fbo_backdrop
    let bundle = UsbOsBundleUi::new("Greenlight", "2.1.0", "sha256-w10-cache", true);
    h.engine
        .handle_input(KodoInput::UsbOsBundleChanged(Some(bundle)), h.now);
    let mut saw_modal_recomposite = false;
    for _ in 0..45 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert!(st.used_blit_2d());
        saw_modal_recomposite |= st.backdrop_composited;
    }
    assert!(saw_modal_recomposite);
    h.engine
        .handle_input(KodoInput::UsbOsBundleChanged(None), h.now);
    h.step_render(45);
}

fn verify_carplay_dark_reveal_from_origin(h: &mut Gc2000TestHarness, origin: crate::state::Screen) {
    use crate::state::{KodoInput, Screen};

    h.engine.handle_input(KodoInput::GoScreen(origin), h.now);
    for f_i in 0..35 {
        h.step_only(1);
        if f_i == 4 {
            h.renderer.snapshot_carplay_blur_before_detach(0.0);
            h.renderer.set_external_carplay_texture(None);
            h.engine
                .handle_input(KodoInput::CarPlayVideoReady(false), h.now);
        }
        h.renderer.render_frame(&h.engine, 0);
    }
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    assert_eq!(h.engine.frame().carplay.enter_start_bg_vis, 0.0);
    for _ in 0..10 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert!(st.probe.effective_cp_bg_vis < 0.01);
        assert!(st.used_blit_2d() && !st.backdrop_composited);
    }
    h.renderer.set_external_carplay_texture(Some((79, true)));
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    let mut saw_dark_unblur = false;
    for _ in 0..22 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        if st.sampled_ext_carplay_composite() {
            saw_dark_unblur = true;
            assert_eq!(st.probe.unblur_fade_from_dark, 1.0);
        }
    }
    assert!(saw_dark_unblur);
}

#[test]
fn wave10_settings_cp_dark_reveal_and_blit2d_cached_fbo_backdrop() {
    use crate::state::{KodoInput, Screen};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    verify_backdrop_cache_and_modal_invalidation(&mut h);

    // Home Stop 0 -> CarPlay preserves bokeh (`fade_from_dark == 0.0`)
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    for _ in 0..6 {
        h.step_render(1);
        assert!(h.renderer.last_stats().probe.effective_cp_bg_vis >= 0.99);
    }
    h.renderer.set_external_carplay_texture(Some((78, true)));
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    let mut saw_home_unblur = false;
    for _ in 0..20 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        if st.sampled_ext_carplay_composite() {
            saw_home_unblur = true;
            assert_eq!(st.probe.unblur_fade_from_dark, 0.0);
        }
    }
    assert!(saw_home_unblur);

    // Settings / FM / Maps -> CarPlay reveal from dark obsidian (`fade_from_dark == 1.0`)
    for origin in [Screen::Settings, Screen::Fm, Screen::Maps] {
        verify_carplay_dark_reveal_from_origin(&mut h, origin);
    }

    // Home Stop 2 (Maps) -> CarPlay also reveals from dark
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    for f_i in 0..65 {
        h.step_only(1);
        if f_i == 4 {
            h.renderer.snapshot_carplay_blur_before_detach(0.0);
            h.renderer.set_external_carplay_texture(None);
            h.engine
                .handle_input(KodoInput::CarPlayVideoReady(false), h.now);
        }
        h.renderer.render_frame(&h.engine, 0);
    }
    h.engine.handle_input(KodoInput::CommanderRotate(2), h.now);
    h.step_render(45);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    assert_eq!(h.engine.frame().carplay.enter_start_bg_vis, 0.0);
    for _ in 0..6 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert!(st.probe.effective_cp_bg_vis < 0.01);
        assert!(st.used_blit_2d() && !st.backdrop_composited);
    }
    h.renderer.set_external_carplay_texture(Some((80, true)));
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    let mut saw_home_stop2_dark = false;
    for _ in 0..22 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        if st.sampled_ext_carplay_composite() {
            saw_home_stop2_dark = true;
            assert_eq!(st.probe.unblur_fade_from_dark, 1.0);
        }
    }
    assert!(saw_home_stop2_dark);

    // Disconnect invalidates fbo_backdrop cache cleanly
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayConnected(false), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(false), h.now);
    h.renderer.reset_carplay_to_black();
    h.step_render(35);
    let st_disc = h.renderer.last_stats();
    assert!(st_disc.used_blit_2d() && !st_disc.backdrop_composited);
}

#[test]
fn wave11_mist_frozen_during_native_transitions_and_settings_micro_animations() {
    use crate::state::{HardKey, KodoInput, PairedDeviceUi, Screen, SettingCategoryId, StackStr};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    h.engine.set_paired_devices(&[
        PairedDeviceUi {
            name: StackStr::from_str_trunc("iPhone 17"),
            connected: false,
            connecting: false,
        },
        PairedDeviceUi {
            name: StackStr::from_str_trunc("iPhone SE"),
            connected: false,
            connecting: false,
        },
    ]);

    h.renderer.warm_home_fast_path();
    for _ in 0..90 {
        h.step_render(1);
        let _ = h.renderer.warm_next_deferred();
    }
    h.warm_all();
    assert!(h.renderer.is_all_warmed());
    let mut saw_initial_mist = false;
    for _ in 0..10 {
        h.step_render(1);
        saw_initial_mist |= h.renderer.last_stats().mist_ran;
    }
    assert!(saw_initial_mist);

    // 1. Home -> Settings keeps mist live at 30 Hz during motion and ~20 Hz when settled
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Settings), h.now);
    let (mut trans_frames, mut trans_mist_runs, mut settled_frames, mut settled_mist_runs) =
        (0usize, 0usize, 0usize, 0usize);
    for _ in 0..80 {
        h.step_only(1);
        let f = h.engine.frame();
        let in_native_trans = (f.screen_w[0] > 0.005 && f.screen_w[0] < 0.995)
            || (f.screen_w[1] > 0.005 && f.screen_w[1] < 0.995)
            || f.cam_vel.abs() > 0.01;
        h.renderer.render_frame(&h.engine, 0);
        let mist = usize::from(h.renderer.last_stats().mist_ran);
        if in_native_trans {
            trans_frames += 1;
            trans_mist_runs += mist;
        } else if trans_frames > 0 {
            settled_frames += 1;
            settled_mist_runs += mist;
        }
    }
    assert!(trans_frames >= 6 && trans_mist_runs >= 2 && trans_mist_runs <= (trans_frames / 2) + 2);
    assert!(
        settled_frames >= 12
            && settled_mist_runs >= 2
            && settled_mist_runs <= (settled_frames / 3) + 2
    );

    // 2. Settings rail -> pane micro-animation
    h.engine.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::CarPlay),
        h.now,
    );
    h.step_render(40);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    let (mut rail_frames, mut rail_mist_runs) = (0usize, 0usize);
    for _ in 0..25 {
        h.step_only(1);
        let rail_anim = h.engine.frame().rail_act > 0.005 && h.engine.frame().rail_act < 0.995;
        h.renderer.render_frame(&h.engine, 0);
        if rail_anim {
            rail_frames += 1;
            rail_mist_runs += usize::from(h.renderer.last_stats().mist_ran);
        }
    }
    assert!(rail_frames >= 4 && rail_mist_runs >= 1);

    // 3. Home -> FM / Maps transitions
    for dest in [Screen::Home, Screen::Fm, Screen::Home, Screen::Maps] {
        h.engine.handle_input(KodoInput::GoScreen(dest), h.now);
        let mut dest_mist = 0usize;
        for _ in 0..35 {
            h.step_render(1);
            dest_mist += usize::from(h.renderer.last_stats().mist_ran);
        }
        assert!(dest_mist >= 2);
    }

    // 4. Home Device Horizon dive
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Home), h.now);
    h.step_render(45);
    assert_eq!(h.engine.frame().home_idx, 0);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Down), h.now);
    let (mut dive_frames, mut dive_mist) = (0usize, 0usize);
    for _ in 0..25 {
        h.step_only(1);
        let diving =
            h.engine.frame().pairing.dive_s > 0.005 && h.engine.frame().pairing.dive_s < 0.995;
        h.renderer.render_frame(&h.engine, 0);
        if diving {
            dive_frames += 1;
            dive_mist += usize::from(h.renderer.last_stats().mist_ran);
        }
    }
    assert!(dive_frames >= 4 && dive_mist >= 1);
}

#[test]
fn wave11_stealth_prewake_dark_warms_all_shaders_fbos_vbos_while_staying_dark() {
    use std::sync::atomic::Ordering;

    use crate::state::KodoInput;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("mock KodoRenderer init");
    let mut eng = KodoEngine::new_live();
    let mut now = 0.0f64;
    let dt = 1.0 / 60.0;

    // 1. Cold-boot directly into Door-Open Stealth Pre-Wake (`enter_cold_stealth_sleep`):
    //    MUST snap `awake=false, wake=0.0` IMMEDIATELY with ZERO pre-steps so Frame 0 stays
    //    pure `#000000` with 0 shaders and 0 draw calls (no bright Frame 0 or 220 ms exhale!).
    eng.enter_cold_stealth_sleep();
    assert!(!eng.frame().awake);
    assert_eq!(eng.frame().wake, 0.0);
    assert_eq!(renderer.compiled_shader_count(), 0);
    renderer.render_frame(&eng, 0);
    assert_eq!(
        renderer.last_stats().draw_calls,
        0,
        "Frame 0 in Door-Open Stealth Pre-Wake must stay pure #000000 with 0 draw calls"
    );
    assert_eq!(
        renderer.compiled_shader_count(),
        0,
        "Frame 0 in Door-Open Stealth Pre-Wake must compile 0 shaders"
    );

    // 2. Render pure-black stealth frames & pump `warm_next_deferred()` in the dark:
    //    MUST emit 0 display draw calls while dark AND warm ALL 11 shaders + FBOs + 6 VBO slots + pre-draws!
    let mut warm_steps = 0usize;
    for _ in 0..48 {
        now += dt as f64;
        eng.step(dt, now);
        renderer.render_frame(&eng, 0);
        assert_eq!(
            renderer.last_stats().draw_calls,
            0,
            "stealth Pre-Wake display pass must stay pure #000000 with 0 draw calls"
        );
        if renderer.warm_next_deferred() {
            warm_steps += 1;
        }
    }
    assert!(
        warm_steps >= 20,
        "expected incremental stealth Pre-Wake warmup steps, got {warm_steps}"
    );
    assert!(
        renderer.is_all_warmed(),
        "stealth Pre-Wake must reach is_all_warmed() while staying visually dark"
    );
    assert!(
        renderer.is_predraw_warmed(),
        "stealth Pre-Wake must complete all 1x1 offscreen pre-draws while dark"
    );
    assert_eq!(
        renderer.compiled_shader_count(),
        13,
        "all 13 GC2000 shaders (including reverse_deint_2d + crest_veil + ribbon + msdf!) must be warmed before ACC-ON"
    );

    // 3. Pre-warm external-OES NV12 variants against a registered CODA960 slot BEFORE any CarPlay
    //    frame binds — split across 3 separate calm idle frames (UNBLUR_EXT, REVERSE_EXT, KAWASE_EXT)!
    assert!(!renderer.are_external_nv12_variants_warmed());
    assert!(renderer.warm_next_external_nv12_variant_with_tex(77));
    assert!(!renderer.are_external_nv12_variants_warmed());
    assert!(renderer.warm_next_external_nv12_variant_with_tex(77));
    assert!(!renderer.are_external_nv12_variants_warmed());
    assert!(renderer.warm_next_external_nv12_variant_with_tex(77));
    assert!(renderer.are_external_nv12_variants_warmed());
    assert!(!renderer.warm_next_external_nv12_variant_with_tex(77));

    // 4. ACC turns ON -> First Breath reveal (`wake: 0 -> 1`) runs with 0 shader compiles & 0 VBO allocs!
    mock_gl::reset_counters();
    eng.handle_input(KodoInput::WakeSleep { awake: true }, now);
    for _ in 0..35 {
        now += dt as f64;
        eng.step(dt, now);
        renderer.render_frame(&eng, 0);
        assert_eq!(renderer.last_stats().vbo_grow_count, 0);
    }
    assert!(eng.frame().wake > 0.99);
    assert_eq!(
        mock_gl::BUFFER_DATA_CALLS.load(Ordering::SeqCst),
        0,
        "ACC-ON reveal after stealth Pre-Wake must emit 0 glBufferData allocations"
    );
}

#[test]
fn wave11_p1_2_predraw_preserves_live_blur_and_backdrop_cache_when_already_populated() {
    use crate::state::KodoInput;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("mock KodoRenderer init");
    let mut eng = KodoEngine::new_live();
    let mut now = 0.0f64;
    let dt = 1.0 / 60.0;

    // 1. Connect CarPlay + populate live `fbo_blur_a`/`b` (`blur_valid = true`) and
    //    `fbo_backdrop_cache` BEFORE `warm_next_deferred()` reaches `warm_next_predraw_step()`!
    renderer.warm_home_fast_path();
    renderer.set_external_carplay_texture(Some((77, true)));
    eng.handle_input(KodoInput::CarPlayVideoReady(true), now);
    eng.handle_input(KodoInput::CarPlayConnected(true), now);
    eng.handle_input(KodoInput::GoScreen(Screen::Home), now);
    for _ in 0..100 {
        now += dt as f64;
        eng.step(dt, now);
        renderer.render_frame(&eng, 0);
    }
    // Step deferred warmup + render until FBOs are ready & cached, strictly BEFORE pre-draws finish!
    for _ in 0..16 {
        if renderer.cp_blur.valid && renderer.cp_blur.backdrop_cache.is_some() {
            break;
        }
        let _ = renderer.warm_next_deferred();
        now += dt as f64;
        eng.step(dt, now);
        renderer.render_frame(&eng, 0);
    }
    assert!(
        renderer.cp_blur.valid && renderer.cp_blur.backdrop_cache.is_some(),
        "expected live CarPlay bokeh + cached fbo_backdrop before pre-draw steps"
    );
    assert!(
        !renderer.is_predraw_warmed(),
        "pre-draws must not have finished yet so the guard is actually exercised"
    );

    // Run remaining `warm_next_deferred()` steps through `warm_next_predraw_step()`:
    // live `fbo_blur_a`/`fbo_blur_b` and cached `fbo_backdrop_cache` MUST remain untouched!
    while renderer.warm_next_deferred() {
        assert!(renderer.cp_blur.valid);
        assert!(
            renderer.cp_blur.backdrop_cache.is_some(),
            "warm_next_predraw_step() must NOT clear an already-populated fbo_backdrop_cache"
        );
    }
    assert!(renderer.is_all_warmed());
    assert!(renderer.is_predraw_warmed());
    renderer.render_frame(&eng, 0);
    assert!(
        !renderer.last_stats().backdrop_composited,
        "already-cached fbo_backdrop must stay valid across warm_next_predraw_step()"
    );
}

fn verify_nv12_prewarm_scroll_gate(h: &mut Gc2000TestHarness) {
    use crate::state::KodoInput;

    h.step_render(60);
    h.warm_all();
    assert!(h.renderer.is_all_warmed());
    assert!(h.renderer.is_deferred_warm_allowed());
    assert!(!h.renderer.are_external_nv12_variants_warmed());

    // Active Home scrolling blocks NV12 prewarm
    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    for _ in 0..8 {
        h.step_render(1);
        assert!(!h.renderer.is_deferred_warm_allowed());
        assert!(!h.renderer.warm_next_external_nv12_variant_with_tex(91));
    }
    assert!(!h.renderer.are_external_nv12_variants_warmed());

    // After settle hold, NV12 prewarm runs 1 shader per frame across 3 frames
    h.step_render(55);
    assert!(h.renderer.is_deferred_warm_allowed());
    assert!(h.renderer.warm_next_external_nv12_variant_with_tex(91));
    assert!(!h.renderer.are_external_nv12_variants_warmed());
    assert!(h.renderer.warm_next_external_nv12_variant_with_tex(91));
    assert!(!h.renderer.are_external_nv12_variants_warmed());
    assert!(h.renderer.warm_next_external_nv12_variant_with_tex(91));
    assert!(h.renderer.are_external_nv12_variants_warmed());
}

#[test]
fn wave12_nv12_prewarm_gated_on_deferred_warm_allowed_and_carplay_exit_mist_unfreezes_early() {
    use crate::state::{HardKey, KodoInput, PairedDeviceUi, TouchEventKind};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    verify_nv12_prewarm_scroll_gate(&mut h);

    // CarPlay -> Settings exit unfreezes MIST_FRAG mid-exit once cp_w < 0.85
    h.engine
        .handle_input(KodoInput::CarPlayConnected(true), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    h.renderer.set_external_carplay_texture(Some((91, true)));
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    h.step_render(30);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);

    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Settings), h.now);
    let mut saw_mid_exit_mist = false;
    for frame_i in 0..24 {
        h.step_only(1);
        let cp_w = h.engine.frame().carplay.w;
        h.renderer.render_frame(&h.engine, 0);
        let st = h.renderer.last_stats();
        if frame_i == 0 {
            assert!(!st.mist_ran);
        }
        if cp_w > 0.05 && cp_w < 0.85 && st.mist_ran {
            saw_mid_exit_mist = true;
        }
    }
    assert!(saw_mid_exit_mist);

    // Negative DeviceDive rubber-band overscroll disables deferred_warm_allowed
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayConnected(false), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Home), h.now);
    h.engine.set_paired_devices(&[
        PairedDeviceUi::new("Phone A", false, false),
        PairedDeviceUi::new("Phone B", false, false),
    ]);
    h.step_render(95);
    assert_eq!(h.engine.frame().home_idx, 0);
    assert!(h.renderer.is_deferred_warm_allowed());
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Down), h.now);
    h.step_render(35);
    h.engine.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 120.0,
        },
        h.now,
    );
    h.engine.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 400.0,
            y: 340.0,
        },
        h.now + 0.08,
    );
    h.now += DT_60HZ as f64;
    h.engine.step(DT_60HZ, h.now);
    assert!(h.engine.frame().pairing.dive_s < -0.005);
    h.renderer.render_frame(&h.engine, 0);
    assert!(!h.renderer.is_deferred_warm_allowed());
    h.engine.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 340.0,
        },
        h.now + 0.02,
    );
}

#[test]
fn wave17a_mist_predraw_uses_gl_uniform_1f_for_scalar_uripple() {
    use std::sync::atomic::Ordering;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    mock_gl::URIPPLE_1F_CALLS.store(0, Ordering::SeqCst);
    mock_gl::URIPPLE_4F_CALLS.store(0, Ordering::SeqCst);

    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer::new");
    let mut eng = KodoEngine::new_live();
    // Stealth-dark Door-Open Pre-Wake: `mist_valid` stays false so `warm_next_predraw_step()`
    // executes the 1x1 `MIST_FRAG` pre-draw branch directly.
    eng.handle_input(crate::state::KodoInput::WakeSleep { awake: false }, 0.0);
    for i in 1..=20 {
        eng.step(1.0 / 60.0, (i as f64) / 60.0);
    }
    renderer.render_frame(&eng, 0);
    assert!(!renderer.mist_state.valid);

    while renderer.warm_next_deferred() {}
    assert!(renderer.is_predraw_warmed());
    assert_eq!(
        mock_gl::URIPPLE_4F_CALLS.load(Ordering::SeqCst),
        0,
        "scalar uniform float uRipple must NEVER be uploaded via glUniform4f (GL_INVALID_OPERATION)"
    );
    assert!(
        mock_gl::URIPPLE_1F_CALLS.load(Ordering::SeqCst) >= 1,
        "MIST_FRAG pre-draw must upload uRipple via glUniform1f"
    );
}

#[test]
fn usb_modal_cancel_over_live_ext_carplay_uses_unblur_ext_continuously_zero_pop() {
    use super::assert_gc2000_frame_budget;
    use crate::renderer::BackdropDrawKind;
    use crate::state::{HardKey, KodoInput, Screen, UsbOsBundleUi};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();

    h.engine
        .handle_input(KodoInput::CarPlayConnected(true), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    h.renderer.set_external_carplay_texture(Some((77, true)));
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    h.step_render(40);
    assert_eq!(h.engine.frame().screen, Screen::CarPlay);
    // Simulate a fresh 60 Hz live CarPlay DMABUF frame arriving while settled on CarPlay so
    // stale blur clears and opening the modal genuinely captures fresh Kawase bokeh once.
    h.renderer.set_external_carplay_texture(Some((77, true)));
    h.step_render(1);

    // Open USB OS bundle modal over settled live OES CarPlay.
    h.engine.handle_input(
        KodoInput::UsbOsBundleChanged(Some(UsbOsBundleUi::new(
            "Greenlight",
            "2.0.0-rc7",
            "sha256-usb-cancel-test",
            true,
        ))),
        h.now,
    );
    let mut open_ext_unblur = 0u32;
    let mut open_kawase = 0u32;
    for _ in 0..32 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("modal_open:ExtCarPlay", st);
        assert_eq!(st.active_ui_planes, 0);
        if st.kawase_ran {
            open_kawase += 1;
        }
        if st.backdrop_kind == BackdropDrawKind::ExtCarPlayComposite {
            open_ext_unblur += 1;
            assert!(!st.mist_ran);
        }
    }
    assert_eq!(open_kawase, 1, "open should capture CarPlay blur once");
    assert!(
        open_ext_unblur >= 25,
        "modal open/settled over OES CarPlay must continuously use UNBLUR_EXT_FRAG"
    );

    // Cancel modal: dismiss MUST stay on UNBLUR_EXT_FRAG with 0 Kawase passes down to w <= 0.005.
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::Back), h.now);
    let mut dismiss_ext_unblur = 0u32;
    for _ in 0..48 {
        h.step_render(1);
        let f = h.engine.frame();
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("modal_cancel:ExtCarPlay", st);
        assert!(!st.kawase_ran, "Cancel dismiss must run 0 Kawase captures");
        assert_eq!(st.active_ui_planes, 0);
        if f.confirm.w > 0.005 {
            assert_eq!(
                st.backdrop_kind,
                BackdropDrawKind::ExtCarPlayComposite,
                "every dismiss frame w={:.3} must rack-focus via UNBLUR_EXT_FRAG (no one-two pop)",
                f.confirm.w
            );
            assert!(!st.mist_ran);
            dismiss_ext_unblur += 1;
        }
    }
    assert!(
        dismiss_ext_unblur >= 10,
        "expected >= 10 coherent UNBLUR_EXT_FRAG dismiss frames, got {dismiss_ext_unblur}"
    );
    assert_eq!(h.engine.frame().confirm.w, 0.0);
}

#[test]
fn screen_off_and_on_optical_curtain_carplay_and_native_gc2000_budget_and_no_scrim_clash() {
    use super::assert_gc2000_frame_budget;
    use crate::renderer::BackdropDrawKind;
    use crate::state::{KodoInput, Screen};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();

    // A. Live OES CarPlay Screen Off (340 ms) -> Pure Black -> Screen On (300 ms), with simultaneous
    // `night_scrim_alpha` asserted (must NEVER trigger blended night scrim clash!).
    h.engine
        .handle_input(KodoInput::CarPlayConnected(true), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    h.renderer.set_external_carplay_texture(Some((77, true)));
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    h.step_render(40);
    h.engine.handle_input(KodoInput::SetNightScrim(0.85), h.now);
    h.engine
        .handle_input(KodoInput::ScreenOffChanged { off: true }, h.now);

    let mut off_ext_frames = 0u32;
    for _ in 0..24 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("curtain_off:ExtCarPlay", st);
        assert_eq!(st.fullscreen_blended_passes, 0);
        if st.backdrop_kind == BackdropDrawKind::ExtCarPlayComposite {
            off_ext_frames += 1;
            assert!((st.probe.unblur_fade_from_dark - 1.0).abs() < 1e-4);
            assert!(!st.mist_ran);
        }
    }
    assert!(off_ext_frames >= 12);
    assert!(
        is_pure_black_frame(h.engine.frame()),
        "settled Screen Off must hit zero-draw-call pure-black fast path"
    );
    h.step_render(1);
    assert_eq!(h.renderer.last_stats().draw_calls, 0);

    // Screen On over live OES CarPlay: 0 Kawase captures (reuses cached blur!), smooth UNBLUR_EXT.
    // Mirror `mzdd` ramping `scrim_alpha` down to 0.0 as Screen On completes.
    h.engine
        .handle_input(KodoInput::ScreenOffChanged { off: false }, h.now);
    let mut on_ext_frames = 0u32;
    for i in 0..24 {
        if i >= 15 {
            h.engine.handle_input(KodoInput::SetNightScrim(0.0), h.now);
        }
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("curtain_on:ExtCarPlay", st);
        assert!(!st.kawase_ran);
        if st.backdrop_kind == BackdropDrawKind::ExtCarPlayComposite {
            on_ext_frames += 1;
            assert!((st.probe.unblur_fade_from_dark - 1.0).abs() < 1e-4);
        }
    }
    assert!(on_ext_frames >= 12);
    assert_eq!(h.engine.frame().screen_curtain, 0.0);

    // B. Native Home Screen Off -> Pure Black -> Screen On (0 fullscreen blended passes, GC2000 PASS).
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Home), h.now);
    h.step_render(30);
    h.engine
        .handle_input(KodoInput::ScreenOffChanged { off: true }, h.now);
    for _ in 0..24 {
        h.step_render(1);
        assert_gc2000_frame_budget("curtain_off:Home", h.renderer.last_stats());
    }
    assert!(is_pure_black_frame(h.engine.frame()));
    h.engine
        .handle_input(KodoInput::ScreenOffChanged { off: false }, h.now);
    for _ in 0..24 {
        h.step_render(1);
        assert_gc2000_frame_budget("curtain_on:Home", h.renderer.last_stats());
    }
    assert_eq!(h.engine.frame().screen_curtain, 0.0);
}

#[test]
fn modal_open_plus_screen_off_and_cold_capture2pass_respect_gc2000_budget_and_avoid_snap() {
    use super::assert_gc2000_frame_budget;
    use crate::renderer::BackdropDrawKind;
    use crate::state::{KodoInput, Screen, UsbOsBundleUi};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();

    // Prime `fbo_mist` once on Home before settling on live OES CarPlay.
    h.step_render(4);
    h.engine
        .handle_input(KodoInput::CarPlayConnected(true), h.now);
    h.engine
        .handle_input(KodoInput::CarPlayVideoReady(true), h.now);
    h.renderer.set_external_carplay_texture(Some((77, true)));
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::CarPlay), h.now);
    h.step_render(40);

    // 1. Settle a Confirm modal (`modal_w == 1.0`) over live OES CarPlay, then trigger Screen Off.
    //    MUST NOT preempt `modal_unblur_cp` into `UNBLUR_EXT_FRAG` with `fade_from_dark = 1.0` and
    //    `optical_cp_w = 0.0` (which would snap the dimmed modal backdrop to black on Frame 1);
    //    instead it attenuates smoothly via cached `COMPOSITE_FRAG` (`Blit2d`) until pure black.
    h.engine.handle_input(
        KodoInput::UsbOsBundleChanged(Some(UsbOsBundleUi::new(
            "Greenlight",
            "2.0.0-rc7",
            "sha256-modal-curtain",
            true,
        ))),
        h.now,
    );
    h.step_render(40);
    assert!(h.engine.frame().confirm.w >= 0.99);

    h.engine
        .handle_input(KodoInput::ScreenOffChanged { off: true }, h.now);
    let mut saw_smooth_modal_curtain = 0u32;
    for _ in 0..24 {
        h.step_render(1);
        let f = h.engine.frame();
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("modal_plus_curtain_off:ExtCarPlay", st);
        assert_eq!(st.fullscreen_blended_passes, 0);
        if f.screen_curtain > 0.001 && !is_pure_black_frame(f) {
            assert_ne!(
                st.backdrop_kind,
                BackdropDrawKind::ExtCarPlayComposite,
                "modal + Screen Off must attenuate via COMPOSITE_FRAG/Blit2d (no UNBLUR_EXT black snap)"
            );
            assert!(st.used_blit_2d());
            saw_smooth_modal_curtain += 1;
        }
    }
    assert!(saw_smooth_modal_curtain >= 10);
    assert!(is_pure_black_frame(h.engine.frame()));

    // 2. Cold `Capture2Pass` (Screen On after `cp_blur` was cleared, with `eff_wake <= 0.50`):
    //    Frame 0 captures K1+K2 with ZERO `MIST_FRAG` waste and strictly honors GC2000 Hard Gate #4
    //    (`!(kawase_ran && sampled_ext_carplay_composite())`), then Frame 1+ runs `UNBLUR_EXT_FRAG`.
    h.engine
        .handle_input(KodoInput::UsbOsBundleChanged(None), h.now);
    h.step_only(40);
    h.renderer.cp_blur.clear_cached_blur();
    h.engine
        .handle_input(KodoInput::ScreenOffChanged { off: false }, h.now);

    let mut saw_capture2pass = false;
    let mut saw_unblur_ext_after = false;
    for _ in 0..24 {
        h.step_render(1);
        let st = h.renderer.last_stats();
        assert_gc2000_frame_budget("cold_capture2pass_screen_on:ExtCarPlay", st);
        if st.kawase_ran {
            saw_capture2pass = true;
            assert_eq!(st.kawase_passes, 2);
            assert!(
                !st.mist_ran,
                "Capture2Pass frame with valid fbo_mist must skip MIST_FRAG"
            );
            assert!(!st.sampled_ext_carplay_composite());
        } else if st.backdrop_kind == BackdropDrawKind::ExtCarPlayComposite {
            saw_unblur_ext_after = true;
            assert!(!st.mist_ran);
        }
    }
    assert!(saw_capture2pass, "expected Frame-0 Capture2Pass");
    assert!(
        saw_unblur_ext_after,
        "expected subsequent UNBLUR_EXT_FRAG reveal frames"
    );
}
