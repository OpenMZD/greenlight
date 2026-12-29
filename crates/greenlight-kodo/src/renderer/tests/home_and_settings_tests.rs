//! Home horizon, Bluetooth pairing, Settings layout/scroll, and Volume HUD renderer tests.

use super::{DT_60HZ, Gc2000TestHarness, mock_gl};
use crate::msdf::FontWeight;
use crate::renderer::*;
use crate::state::KodoEngine;

#[test]
fn drive8_device_action_overlay_cancel_and_confirm_renderer_parity() {
    use crate::state::{HardKey, KodoInput, PairedDeviceUi, Screen, SettingCategoryId};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("GLES2 GC2000 renderer");
    let mut engine = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    engine.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", false, false),
        PairedDeviceUi::new("Sarah's iPhone", true, false),
    ]);
    for _ in 0..30 {
        now += dt as f64;
        engine.step(dt, now);
    }

    // 1. Home Stop 0 with 2+ phones renders subtle downward chevron & primary phone status cleanly
    renderer.render_frame(&engine, 0);
    let home_stats = renderer.last_stats();
    assert!(home_stats.ribbon_verts > 0 && home_stats.text_verts > 0);
    assert!(home_stats.fullscreen_passes <= 1 && home_stats.fullscreen_blended_passes == 0);

    // 2. Mazda physical Down-Bump dives smoothly into Spatial Device Horizon (ZERO modals!)
    engine.handle_input(KodoInput::KeyPress(HardKey::Down), now);
    assert!(engine.frame().pairing.horizon.is_device_horizon_open());
    for _ in 0..45 {
        now += dt as f64;
        engine.step(dt, now);
    }
    renderer.render_frame(&engine, 0);
    let horizon_stats = renderer.last_stats();
    assert!(horizon_stats.ribbon_verts > 0 && horizon_stats.text_verts > 100);
    assert!(horizon_stats.fullscreen_passes <= 1 && horizon_stats.fullscreen_blended_passes == 0);

    // Rotate to "Pair Phone" stop -> Push blooms In-Place Pairing right on exact same Horizon!
    engine.handle_input(KodoInput::CommanderRotate(1), now);
    engine.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    assert!(engine.frame().pairing.horizon.is_pairing_open());
    for _ in 0..45 {
        now += dt as f64;
        engine.step(dt, now);
    }
    renderer.render_frame(&engine, 0);
    let pair_stats = renderer.last_stats();
    assert!(pair_stats.ribbon_verts > 0 && pair_stats.text_verts > 120);
    assert!(pair_stats.fullscreen_passes <= 1 && pair_stats.fullscreen_blended_passes == 0);

    // Stop Pairing -> Back to Device Horizon -> Up-Bump back to Home
    engine.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    assert!(!engine.frame().pairing.horizon.is_pairing_open());
    assert!(engine.frame().pairing.horizon.is_device_horizon_open());
    engine.handle_input(KodoInput::KeyPress(HardKey::Up), now);
    assert!(!engine.frame().pairing.horizon.is_device_horizon_open());

    // 3. Settings -> Phones inline expansion (Disconnect left <-> warm-amber Forget right, 0 modals!)
    engine.handle_input(KodoInput::GoScreen(Screen::Settings), now);
    engine.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::CarPlay),
        now,
    );
    engine.handle_input(KodoInput::KeyPress(HardKey::Down), now); // Rail -> Pane row 0 (Pair New Phone)
    engine.handle_input(KodoInput::CommanderRotate(1), now); // row 1 (Alex's iPhone)
    engine.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now); // Expand inline!
    assert_eq!(engine.frame().expanded_phone_idx, Some(0));
    for _ in 0..30 {
        now += dt as f64;
        engine.step(dt, now);
    }
    renderer.render_frame(&engine, 0);
    let exp_left_stats = renderer.last_stats();
    assert!(exp_left_stats.ribbon_verts > 0 && exp_left_stats.text_verts > 100);
    assert!(exp_left_stats.fullscreen_passes <= 1 && exp_left_stats.fullscreen_blended_passes == 0);

    // Rotate to Forget (x=565, warm amber #FDE68A)
    engine.handle_input(KodoInput::CommanderRotate(1), now);
    assert_eq!(engine.frame().phone_inline_action, 1);
    for _ in 0..20 {
        now += dt as f64;
        engine.step(dt, now);
    }
    renderer.render_frame(&engine, 0);
    let exp_right_stats = renderer.last_stats();
    assert!(exp_right_stats.ribbon_verts > 0 && exp_right_stats.text_verts > 100);
    assert!(
        exp_right_stats.fullscreen_passes <= 1 && exp_right_stats.fullscreen_blended_passes == 0
    );
}

#[test]
fn drive8_volume_v2_macro_crescent_geometry_taper_and_zero_dashes() {
    use crate::renderer::geometry::{RibbonBatcher, concept7_motion};
    use crate::state::{
        AudioStream, KodoFrameState, VOL_ARC_CX, VOL_ARC_CY, VOL_ARC_HALF_ANGLE, VOL_ARC_RADIUS,
        VolHudPhase, perceptual_volume_taper,
    };

    let m = concept7_motion(VolHudPhase::Shown, 1.0, 1.0);
    let mut f = KodoFrameState {
        volume: crate::state::VolumeFrameState {
            phase: VolHudPhase::Shown,
            anim_t: 1.0,
            alpha: 1.0,
            stream: AudioStream::Music,
            norm: 0.22, // realistic cruising volume (22% linear -> ~36% tapered)
            remembered_norm: 0.22,
            pearl_w: 1.0, // Daylight Pearl (100% flat, zero halo, zero quarter dashes)
            mute_s: 0.0,
            muted: false,
            ..crate::state::VolumeFrameState::default()
        },
        ..KodoFrameState::default()
    };

    let mut pearl_arc = RibbonBatcher::new(16_384);
    pearl_arc.push_volume_crescent(&f, &m);
    let p_verts = pearl_arc.vertices();
    assert!(!p_verts.is_empty());

    // Macro crescent spans y ≈ 44..436 (±10px half-stroke -> y_min ~ 34, y_max ~ 446)
    let min_y = p_verts.iter().map(|v| v.y).fold(f32::INFINITY, f32::min);
    let max_y = p_verts
        .iter()
        .map(|v| v.y)
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        min_y < 40.0 && max_y > 440.0,
        "Macro 20px right crescent must span full y=44..436 (got y={min_y:.1}..{max_y:.1})"
    );
    // Zero quarter-tick dashes inside the inner crescent curve: minimum x of crescent geometry
    // must be >= inner edge of 20px stroke (1142 - 404 - 11 = 727px), never protruding inward!
    let min_x = p_verts.iter().map(|v| v.x).fold(f32::INFINITY, f32::min);
    assert!(
        min_x >= 726.0,
        "Macro crescent must have ZERO inward quarter-tick dashes (min_x={min_x:.1})"
    );

    // Night Smoked emits outer 36px halo + starlight bloom (more verts than 100% flat Pearl!)
    f.volume.pearl_w = 0.0;
    let mut night_arc = RibbonBatcher::new(16_384);
    night_arc.push_volume_crescent(&f, &m);
    assert!(
        night_arc.vertices().len() > p_verts.len(),
        "Night Smoked must include 36px outer halo & starlight bloom absent in flat Daylight Pearl"
    );

    // Verify tapered active tip height at 22% linear sits at ~36% up the 392px crescent
    let vis_22 = perceptual_volume_taper(0.22);
    let expected_ang =
        (std::f32::consts::PI - VOL_ARC_HALF_ANGLE) + vis_22 * (2.0 * VOL_ARC_HALF_ANGLE);
    let expected_tip_y = VOL_ARC_CY + expected_ang.sin() * VOL_ARC_RADIUS;
    assert!(
        expected_tip_y < 305.0 && expected_tip_y > 280.0,
        "22% linear cruising volume must taper up to y~295 (~36% visual fill), got {expected_tip_y:.1}"
    );
    let _ = VOL_ARC_CX;

    // 56px floating icon centered around (674, 240) cleanly clear of both x<=550 and x>=728 arc
    f.volume.pearl_w = 1.0;
    let mut icon = RibbonBatcher::new(8_192);
    icon.push_volume_stream_icon(&f, &m);
    let i_verts = icon.vertices();
    let ix_min = i_verts.iter().map(|v| v.x).fold(f32::INFINITY, f32::min);
    let ix_max = i_verts
        .iter()
        .map(|v| v.x)
        .fold(f32::NEG_INFINITY, f32::max);
    let iy_min = i_verts.iter().map(|v| v.y).fold(f32::INFINITY, f32::min);
    let iy_max = i_verts
        .iter()
        .map(|v| v.y)
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        ix_min > 635.0 && ix_max < 720.0,
        "56px floating icon at (674, 240) must stay cleanly clear of arc (x={ix_min:.1}..{ix_max:.1})"
    );
    assert!(
        (iy_max - iy_min) > 40.0,
        "56px floating icon must be noticeably larger than legacy 40px icon (h={:.1})",
        iy_max - iy_min
    );
}

fn step_until_pairing_waves_visible(eng: &mut KodoEngine, now: &mut f64) {
    while {
        let t = eng.frame().time_s;
        let p0 = (t * 0.55).rem_euclid(1.0);
        let p1 = (t * 0.55 + 0.5).rem_euclid(1.0);
        !(p0 > 0.10 && p0 < 0.85 && p1 > 0.10 && p1 < 0.85)
    } {
        *now += DT_60HZ as f64;
        eng.step(DT_60HZ, *now);
    }
}

fn assert_bt_emblem_batcher_wave_verts(expected_wave_verts: usize) {
    let (cx, cy, scale, alpha) = (400.0f32, 142.0f32, 1.26f32, 1.0f32);
    let rgb = [0.745, 0.800, 0.870];

    let mut baseline = RibbonBatcher::new(4_096);
    baseline.push_radial_glow(
        cx,
        cy,
        46.0 * scale,
        0.085,
        [rgb[0], rgb[1], rgb[2], (0.14 + 0.12 * 0.2) * alpha],
    );
    let rune = [
        (cx - 10.0 * scale, cy + 10.0 * scale),
        (cx + 10.0 * scale, cy - 10.0 * scale),
        (cx, cy - 20.0 * scale),
        (cx, cy + 20.0 * scale),
        (cx + 10.0 * scale, cy + 10.0 * scale),
        (cx - 10.0 * scale, cy - 10.0 * scale),
    ];
    baseline.push_map_polyline(
        &rune,
        2.2 * scale,
        None,
        [rgb[0], rgb[1], rgb[2], (0.88 + 0.12 * 0.2) * alpha],
        true,
    );
    let baseline_verts = baseline.vertices().len();
    assert!(baseline_verts > 6, "baseline must contain glow + BT rune");

    for &t_sec in &[0.0f32, 0.5, 1.25, 12.0] {
        let mut expired = RibbonBatcher::new(4_096);
        expired.push_bt_pairing_emblem(crate::renderer::geometry::EmblemStyle {
            center: (cx, cy),
            scale,
            t_sec,
            active: false,
            rgb,
            alpha,
        });
        assert_eq!(
            expired.vertices().len(),
            baseline_verts,
            "expired BT emblem at t={t_sec} must emit zero side radio wave arcs"
        );
    }

    let mut active = RibbonBatcher::new(4_096);
    active.push_bt_pairing_emblem(crate::renderer::geometry::EmblemStyle {
        center: (cx, cy),
        scale,
        t_sec: 0.5,
        active: true,
        rgb: [0.490, 0.827, 0.988],
        alpha,
    });
    assert_eq!(
        active.vertices().len(),
        baseline_verts + expected_wave_verts,
        "active BT emblem at t=0.5 must emit all 4 side radio wave arcs"
    );
}

#[test]
fn bt_pairing_emblem_hides_wireless_waves_when_expired() {
    use crate::state::{HardKey, KodoInput, Screen, StandbyMode};

    let expected_four_wave_arcs_verts = 4 * 12 * 6;
    assert_bt_emblem_batcher_wave_verts(expected_four_wave_arcs_verts);

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("mock KodoRenderer init");

    // 2a. Home Pairing Horizon
    let mut home_eng = KodoEngine::new_live();
    let mut now = 0.0f64;
    for _ in 0..90 {
        now += DT_60HZ as f64;
        home_eng.step(DT_60HZ, now);
    }
    home_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    assert!(home_eng.frame().pairing.horizon.is_pairing_open());
    assert!(home_eng.frame().pairing.session.is_active());
    for _ in 0..90 {
        now += DT_60HZ as f64;
        home_eng.step(DT_60HZ, now);
    }
    step_until_pairing_waves_visible(&mut home_eng, &mut now);

    home_eng.set_pairing_state(true, 0.0, false, "Mazda Greenlight");
    renderer.render_frame(&home_eng, 0);
    let home_active_no_prog = renderer.last_stats();

    home_eng.set_pairing_state(false, 0.0, true, "Mazda Greenlight");
    assert!(
        !home_eng.frame().pairing.session.is_active()
            && home_eng.frame().pairing.session.is_expired()
    );
    renderer.render_frame(&home_eng, 0);
    let home_expired = renderer.last_stats();
    assert_eq!(
        home_active_no_prog.ribbon_verts - home_expired.ribbon_verts,
        expected_four_wave_arcs_verts
    );
    assert!(home_expired.ribbon_verts > 0 && home_expired.text_verts > 0);

    home_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    assert!(
        home_eng.frame().pairing.session.is_active()
            && !home_eng.frame().pairing.session.is_expired()
    );
    renderer.render_frame(&home_eng, 0);
    let home_resumed = renderer.last_stats();
    assert!(home_resumed.ribbon_verts >= home_expired.ribbon_verts + expected_four_wave_arcs_verts);

    // 2b. CarPlayStandby::Pairing
    let mut standby_eng = KodoEngine::new_live();
    let mut s_now = 0.0f64;
    for _ in 0..90 {
        s_now += DT_60HZ as f64;
        standby_eng.step(DT_60HZ, s_now);
    }
    standby_eng.handle_input(KodoInput::GoScreen(Screen::CarPlayStandby), s_now);
    standby_eng.set_pairing_state(true, 120.0, false, "Mazda Greenlight");
    for _ in 0..90 {
        s_now += DT_60HZ as f64;
        standby_eng.step(DT_60HZ, s_now);
    }
    step_until_pairing_waves_visible(&mut standby_eng, &mut s_now);
    assert_eq!(standby_eng.frame().screen, Screen::CarPlayStandby);
    assert_eq!(
        standby_eng.frame().pairing.standby_mode,
        StandbyMode::Pairing
    );

    standby_eng.set_pairing_state(true, 0.0, false, "Mazda Greenlight");
    renderer.render_frame(&standby_eng, 0);
    let standby_active_no_prog = renderer.last_stats();

    standby_eng.set_pairing_state(false, 0.0, true, "Mazda Greenlight");
    assert!(
        !standby_eng.frame().pairing.session.is_active()
            && standby_eng.frame().pairing.session.is_expired()
    );
    renderer.render_frame(&standby_eng, 0);
    let standby_expired = renderer.last_stats();
    assert_eq!(
        standby_active_no_prog.ribbon_verts - standby_expired.ribbon_verts,
        expected_four_wave_arcs_verts
    );
    assert!(standby_expired.ribbon_verts > 0 && standby_expired.text_verts > 0);
}

#[test]
fn walkup3_stop_pairing_never_flashes_discoverability_paused_while_timeout_does() {
    use crate::state::{HardKey, KodoInput};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer::new");
    let dt = 1.0 / 60.0;

    let make_settled_pairing_home = || {
        let mut eng = KodoEngine::new_live();
        let mut now = 0.0f64;
        for _ in 0..90 {
            now += dt as f64;
            eng.step(dt, now);
        }
        eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
        for _ in 0..90 {
            now += dt as f64;
            eng.step(dt, now);
        }
        assert!(eng.frame().pairing.horizon.is_pairing_open());
        assert!(eng.frame().pairing.session.is_active());
        (eng, now)
    };

    // Branch A: real 120 s timeout expiry -> hides the 2 instruction lines (`<= 3` lines total:
    // `"Pair Phone"` + `"Pairing timed out"` + `"Pair Again"`, 37 glyphs = 222-240 verts) and
    // hides the wireless waves!
    let (mut eng_active, _) = make_settled_pairing_home();
    renderer.render_frame(&eng_active, 0);
    let active_stats = renderer.last_stats();

    let (mut eng_expired, _) = make_settled_pairing_home();
    eng_expired.set_pairing_state(false, 0.0, true, "Mazda Greenlight");
    assert!(eng_expired.frame().pairing.session.is_expired());
    renderer.render_frame(&eng_expired, 0);
    let expired_stats = renderer.last_stats();
    assert!(
        expired_stats.text_verts + 120 <= active_stats.text_verts,
        "Expired pairing must hide the 2 instruction lines (<= 3 lines total; expired={} vs active={})",
        expired_stats.text_verts,
        active_stats.text_verts
    );

    // Branch B: user presses Stop -> logical session is immediately Idle (`!is_active()`,
    // `!is_expired()`, 0 ms `CancelBtPairing` emitted for WL1285Q coex), while visual_session
    // stays latched as Active across the entire ~250 ms fade-out (preserving active cyan emblem,
    // instructions, frozen countdown + "Stop" CTA, and morph_s = 1.0 so Layer B never flashes!).
    let (mut eng_stop, mut now) = make_settled_pairing_home();
    let _ = eng_stop.drain_actions().count();
    eng_stop.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    assert!(
        eng_stop
            .drain_actions()
            .any(|a| a == crate::state::KodoAction::CancelBtPairing { expired: false }),
        "Stop must emit CancelBtPairing at 0 ms"
    );
    assert!(!eng_stop.frame().pairing.session.is_active());
    assert!(!eng_stop.frame().pairing.session.is_expired());
    assert!(!eng_stop.frame().pairing.horizon.is_pairing_open());
    assert!(eng_stop.frame().pairing.visual_session.is_active());

    // Frame 0 right after Stop: full active Pairing layout (including countdown + "Stop" + beam)
    // stays visually intact with zero gray/empty-CTA flash or upward breadcrumb chevron pop.
    renderer.render_frame(&eng_stop, 0);
    let stop_f0 = renderer.last_stats();
    assert_eq!(
        stop_f0.text_verts, active_stats.text_verts,
        "Stop Frame 0 must preserve full active Pairing text incl. Stop/countdown (stop_f0={} active={} expired={})",
        stop_f0.text_verts, active_stats.text_verts, expired_stats.text_verts
    );
    assert_eq!(
        stop_f0.ribbon_verts, active_stats.ribbon_verts,
        "Stop Frame 0 must preserve active Pairing emblem/beam ribbons with zero chevron pop (stop_f0={} active={})",
        stop_f0.ribbon_verts, active_stats.ribbon_verts
    );
    // Across the entire dismiss fade-out (including a mid-fade daemon discoverable=false echo):
    // visual_session stays Active until dive_s <= 0.01, morph_s holds 1.0 (zero Layer B carousel_a),
    // and expired copy NEVER flashes.
    for frame_i in 0..60 {
        now += dt as f64;
        if frame_i == 2 {
            eng_stop.set_pairing_state(false, 0.0, false, "Mazda Greenlight");
        }
        eng_stop.step(dt, now);
        let f = eng_stop.frame();
        assert!(
            !f.pairing.session.is_expired() && !f.pairing.visual_session.is_expired(),
            "Stop fade-out must never flip expired=true on frame {frame_i}"
        );
        if f.pairing.dive_s > 0.01 {
            assert!(
                f.pairing.visual_session.is_active(),
                "visual_session must stay latched active while dive_s={} > 0.01 (frame {frame_i})",
                f.pairing.dive_s
            );
            assert!(
                f.pairing.morph_s >= 0.99,
                "morph_s must hold at 1.0 during ToHome dismiss so Layer B carousel_a stays 0 (frame {frame_i}, morph_s={})",
                f.pairing.morph_s
            );
        }
        renderer.render_frame(&eng_stop, 0);
        let st = renderer.last_stats();
        if eng_stop.frame().pairing.dive_s >= 0.75 {
            assert_eq!(
                st.text_verts, active_stats.text_verts,
                "Stop fade-out frame must keep active Pairing text intact (frame {frame_i}: st={} vs active={})",
                st.text_verts, active_stats.text_verts
            );
        }
    }
    assert!(eng_stop.frame().pairing.dive_s <= 0.01);
    assert_eq!(eng_stop.frame().pairing.morph_s, 0.0);
    assert!(!eng_stop.frame().pairing.visual_session.is_active());

    // 2. CarPlayStandby::Pairing: same invariant on Stop vs timeout expiry (<= 3 lines on expiry)!
    let make_settled_standby = || {
        let mut sb = KodoEngine::new_live();
        let mut s_now = 0.0f64;
        for _ in 0..90 {
            s_now += dt as f64;
            sb.step(dt, s_now);
        }
        sb.handle_input(KodoInput::GoScreen(Screen::CarPlayStandby), s_now);
        sb.set_pairing_state(true, 120.0, false, "Mazda Greenlight");
        for _ in 0..90 {
            s_now += dt as f64;
            sb.step(dt, s_now);
        }
        sb
    };
    let sb_active_eng = make_settled_standby();
    renderer.render_frame(&sb_active_eng, 0);
    let sb_active = renderer.last_stats();

    let mut sb = make_settled_standby();
    sb.set_pairing_state(false, 0.0, true, "Mazda Greenlight");
    renderer.render_frame(&sb, 0);
    let sb_expired = renderer.last_stats();

    let mut sb_stop = make_settled_standby();
    sb_stop.set_pairing_state(false, 0.0, false, "Mazda Greenlight");
    renderer.render_frame(&sb_stop, 0);
    let sb_stopped = renderer.last_stats();
    assert!(
        sb_expired.text_verts + 120 <= sb_active.text_verts
            && sb_stopped.text_verts > sb_expired.text_verts + 100
            && sb_stopped.text_verts < sb_active.text_verts,
        "CarPlayStandby expiry must hide instructions (<= 3 lines) while Stop keeps calm fade (active={} stopped={} expired={})",
        sb_active.text_verts,
        sb_stopped.text_verts,
        sb_expired.text_verts
    );
    let _ = &mut eng_active;
}

#[test]
fn walkup3_bt_acl_shows_connecting_with_wifi_hint_and_connected_strictly_on_carplay_live() {
    use crate::state::{
        CARPLAY_PAIRED_START, KodoInput, PairedDeviceUi, SettingCategoryId, SettingKind,
    };

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer::new");
    let mut eng = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;
    for _ in 0..100 {
        now += dt as f64;
        eng.step(dt, now);
    }

    // 1. Raw BlueZ ACL up (`connected=true`) while `!carplay_live` (pre-CarPlay iPhone popup phase):
    //    MUST show Connecting (NOT Connected!), and render the calm Wi-Fi handoff hint!
    eng.set_paired_devices(&[PairedDeviceUi::new("Alex's iPhone", true, false)]);
    assert!(!eng.frame().carplay.live);
    assert!(
        !eng.is_device_carplay_connected(0),
        "raw BT ACL without carplay_live must NEVER report Connected"
    );
    assert!(
        eng.is_device_carplay_connecting(0),
        "raw BT ACL without carplay_live must report Connecting"
    );
    let cp_cat = eng
        .settings_cats()
        .iter()
        .find(|c| c.id == SettingCategoryId::CarPlay)
        .expect("Phones category");
    match cp_cat.rows[CARPLAY_PAIRED_START].kind {
        SettingKind::Action { hint, .. } => assert_eq!(hint.as_str(), "Connecting…"),
        other => panic!("expected Action row, got {other:?}"),
    }
    renderer.render_frame(&eng, 0);
    let bt_acl_connecting_verts = renderer.last_stats().text_verts;

    // 2. BT ACL drops while user taps "Use CarPlay" on iPhone (`connected=false`, `connecting=true`):
    //    Home Stop 0 stays cleanly on "Connecting…" + Wi-Fi handoff hint (zero bounce!).
    eng.set_paired_devices(&[PairedDeviceUi::new("Alex's iPhone", false, true)]);
    assert!(!eng.is_device_carplay_connected(0));
    assert!(eng.is_device_carplay_connecting(0));
    renderer.render_frame(&eng, 0);
    let bt_drop_connecting_verts = renderer.last_stats().text_verts;
    assert_eq!(
        bt_acl_connecting_verts, bt_drop_connecting_verts,
        "BT ACL drop during iPhone popup must NOT bounce Connected <-> Connecting"
    );

    // 3. Live CarPlay comes up (`carplay_live=true`), then Apple sends DISABLE_BLUETOOTH (`connected=false`):
    //    MUST report Connected cleanly AND drop the pre-CarPlay Wi-Fi hint!
    eng.disarm_boot_auto_launch();
    eng.handle_input(
        KodoInput::CarPlayDeviceName(crate::state::StackStr::from_str_trunc("Alex's iPhone")),
        now,
    );
    eng.handle_input(KodoInput::CarPlayConnected(true), now);
    eng.set_paired_devices(&[PairedDeviceUi::new("Alex's iPhone", false, false)]);
    assert!(eng.frame().carplay.live);
    assert!(
        eng.is_device_carplay_connected(0),
        "live CarPlay must remain Connected even after iOS DISABLE_BLUETOOTH drops BT ACL"
    );
    assert!(!eng.is_device_carplay_connecting(0));
    let cp_cat2 = eng
        .settings_cats()
        .iter()
        .find(|c| c.id == SettingCategoryId::CarPlay)
        .expect("Phones category");
    match cp_cat2.rows[CARPLAY_PAIRED_START].kind {
        SettingKind::Action { hint, .. } => assert_eq!(hint.as_str(), "Connected  ›"),
        other => panic!("expected Action row, got {other:?}"),
    }
    renderer.render_frame(&eng, 0);
    let live_connected_verts = renderer.last_stats().text_verts;
    assert!(
        bt_acl_connecting_verts > live_connected_verts
            && bt_acl_connecting_verts < live_connected_verts + 100,
        "Connecting state must show clean 'Starting CarPlay…' without verbose iPhone hint (connecting={} vs connected={})",
        bt_acl_connecting_verts,
        live_connected_verts
    );
}

#[test]
fn wave8_home_live_state_only_subtitles_and_clean_connecting_copy() {
    use crate::state::{AudioSource, KodoInput, PairedDeviceUi, Screen, UsbDriveState, UsbTrack};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer::new");
    let mut eng = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    let step_settle = |eng: &mut KodoEngine, now: &mut f64| {
        for _ in 0..45 {
            *now += dt as f64;
            eng.step(dt, *now);
        }
    };

    // 1. Settings Stop 4: visible arc titles (`|i - 4| <= 2.2`) are Stop 2 ("Maps", 4) +
    //    Stop 3 ("Vehicle", 7) + Stop 4 ("Settings", 8) = 19 non-space glyphs (114 verts), with
    //    ZERO below-horizon subtitle ("Display · Audio · Vehicle" removed!).
    step_settle(&mut eng, &mut now);
    eng.handle_input(KodoInput::CommanderRotate(4), now); // Settings Stop 4
    step_settle(&mut eng, &mut now);
    renderer.render_frame(&eng, 0);
    let settings_verts = renderer.last_stats().text_verts;
    assert_eq!(
        settings_verts,
        19 * 6,
        "Settings Stop 4 must emit 0 below-horizon subtitle glyphs (got {settings_verts})"
    );

    // 2. Maps Stop 2 when idle / no pack: all 5 titles visible (`CarPlay` 7 + `FM Radio` 7 +
    //    `Maps` 4 + `Vehicle` 7 + `Settings` 8 = 33 glyphs = 198 verts), ZERO below-horizon subtitle!
    eng.handle_input(KodoInput::CommanderRotate(-2), now); // Maps Stop 2
    step_settle(&mut eng, &mut now);
    renderer.render_frame(&eng, 0);
    let maps_idle_verts = renderer.last_stats().text_verts;
    assert_eq!(
        maps_idle_verts,
        33 * 6,
        "idle Maps Stop 2 must emit 0 below-horizon subtitle glyphs (got {maps_idle_verts})"
    );

    // 3. USB Audio Stop 1 when empty (no tracks): stops 0..=3 visible (`CarPlay` 7 +
    //    `USB Audio` 8 + `Maps` 4 + `Vehicle` 7 = 26 glyphs = 156 verts), ZERO subtitle!
    eng.handle_input(KodoInput::CommanderRotate(-1), now); // Audio Stop 1
    eng.handle_input(KodoInput::SetAudioSource(AudioSource::Usb), now);
    step_settle(&mut eng, &mut now);
    renderer.render_frame(&eng, 0);
    let usb_empty_verts = renderer.last_stats().text_verts;
    assert_eq!(
        usb_empty_verts,
        26 * 6,
        "empty USB Audio Stop 1 must emit 0 below-horizon subtitle glyphs (got {usb_empty_verts})"
    );

    // Adding a live USB track DOES render a live subtitle cleanly!
    let track = UsbTrack::new(
        "Midnight Run",
        "Kodo",
        "Drive",
        "FLAC",
        210.0,
        42.0,
        0.7,
        118.0,
    );
    eng.set_usb_tracks(UsbDriveState::Ready, &[track]);
    step_settle(&mut eng, &mut now);
    renderer.render_frame(&eng, 0);
    let usb_live_verts = renderer.last_stats().text_verts;
    assert!(
        usb_live_verts > usb_empty_verts + 60,
        "active USB track must show live track subtitle (live={usb_live_verts}, empty={usb_empty_verts})"
    );

    // 4. FM Radio without RDS: stops 0..=3 titles (25 glyphs) + live frequency "89.9 MHz" (7 non-space)
    //    = 32 glyphs (192 verts) — ZERO static "FM Stereo" / "Live RDS" 2nd line!
    eng.handle_input(KodoInput::SetAudioSource(AudioSource::Fm), now);
    eng.set_tuned_freq_silent(89_900);
    eng.clear_live_rds();
    step_settle(&mut eng, &mut now);
    renderer.render_frame(&eng, 0);
    let fm_no_rds_verts = renderer.last_stats().text_verts;
    assert_eq!(
        fm_no_rds_verts,
        32 * 6,
        "FM Radio without RDS must emit only live frequency with zero static 'FM Stereo' filler (fm={fm_no_rds_verts})"
    );
    // Live RDS PS + RT adds live station text cleanly!
    eng.set_live_rds(89_900, Some("KODO FM"), None, Some("Night Drive"), true);
    step_settle(&mut eng, &mut now);
    renderer.render_frame(&eng, 0);
    let fm_rds_verts = renderer.last_stats().text_verts;
    assert!(
        fm_rds_verts > fm_no_rds_verts + 60,
        "live RDS must render station + radio text cleanly (rds={fm_rds_verts}, no_rds={fm_no_rds_verts})"
    );

    // 5. Device Horizon connecting view (2 paired phones) omits "Tap Use CarPlay on iPhone" cleanly!
    eng.handle_input(KodoInput::CommanderRotate(-1), now); // CarPlay Stop 0
    eng.set_paired_devices(&[
        PairedDeviceUi::new("Alex", true, true),
        PairedDeviceUi::new("Jordan", false, false),
    ]);
    step_settle(&mut eng, &mut now);
    assert_eq!(eng.frame().screen, Screen::Home);
    eng.handle_input(KodoInput::KeyPress(crate::state::HardKey::Down), now); // Open Device Horizon
    step_settle(&mut eng, &mut now);
    assert!(eng.frame().pairing.horizon.is_device_horizon_open());
    renderer.render_frame(&eng, 0);
    let dh_conn_verts = renderer.last_stats().text_verts;
    // "CarPlay"(7) + "Alex"(4) + "Jordan"(6) + "Starting CarPlay…"(16) + "Cancel"(6) + "Pair New"(7)
    // = ~46 non-space glyphs (~276 verts); old "Tap Use CarPlay on iPhone" added +126 verts (~402)!
    assert!(
        dh_conn_verts < 330,
        "Device Horizon connecting must omit 'Tap Use CarPlay on iPhone' (got {dh_conn_verts} verts)"
    );
}

fn populate_heavy_settings_and_usb_state(eng: &mut KodoEngine, now: f64) {
    use crate::state::{
        KodoInput, KodoVehicleState, PairedDeviceUi, StackStr, UsbDriveState, UsbTrack,
    };

    let veh = KodoVehicleState {
        bose_amp_present: true,
        eq_verified: [true; 7],
        eq_values: [2, -1, 0, 1, 1, 1, 1],
        hud_verified: true,
        hud_brightness_percent: 65,
        bcm_verified: [true; crate::state::VEHICLE_BCM_COUNT],
        ..KodoVehicleState::default()
    };
    eng.handle_input(KodoInput::VehicleCapabilitiesUpdated(veh), now);
    eng.set_paired_devices(&[
        PairedDeviceUi {
            name: StackStr::from_str_trunc("Navigator\u{2019}s iPhone 17 Pro"),
            connected: true,
            connecting: false,
        },
        PairedDeviceUi {
            name: StackStr::from_str_trunc("Work Bench iPhone SE (3rd Gen)"),
            connected: false,
            connecting: false,
        },
    ]);
    eng.set_usb_tracks(
        UsbDriveState::Ready,
        &[
            UsbTrack::new(
                "01 - Midnight Express (Extended Remaster)",
                "The Midnight & FM-84",
                "Endless Summer",
                "FLAC 24-bit / 96 kHz",
                312.0,
                42.0,
                0.7,
                118.0,
            ),
            UsbTrack::new(
                "02 - Sunset Boulevard Drive (FLAC 24-bit)",
                "Timecop1983 feat. Josh Dally",
                "Night Drive",
                "FLAC 16-bit / 44.1 kHz",
                268.0,
                0.0,
                0.6,
                104.0,
            ),
            UsbTrack::new(
                "03 - Neon Highway Overdrive",
                "Kalax & Sunglasses Kid",
                "III",
                "MP3 320 kbps",
                245.0,
                0.0,
                0.8,
                122.0,
            ),
            UsbTrack::new(
                "04 - Pacific Coast Horizon",
                "NINA & LAU",
                "Synthian",
                "WAV 16-bit",
                289.0,
                0.0,
                0.65,
                110.0,
            ),
        ],
    );
    eng.set_system_telemetry(
        "4.0 GiB eMMC (Persist OK)",
        "Greenlight 2.0.0",
        "VIP 115200bps OK",
        "Wireless Ready",
    );
    eng.set_status_notice_for("Shift to Park to Update", 3.0);
}

#[test]
fn wave11_settings_all_tabs_usb_and_volume_zero_vbo_grow_after_warmup() {
    use std::sync::atomic::Ordering;

    use crate::state::{AudioSource, AudioStream, HardKey, KodoInput, Screen};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();

    h.renderer.warm_home_fast_path();
    for _ in 0..90 {
        h.step_render(1);
        let _ = h.renderer.warm_next_deferred();
    }
    h.warm_all();
    assert!(h.renderer.is_all_warmed());
    assert!(h.renderer.is_predraw_warmed());

    populate_heavy_settings_and_usb_state(&mut h.engine, h.now);
    mock_gl::reset_counters();

    // 2a. Home -> Settings across all 5 tabs
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Settings), h.now);
    h.step_assert_zero_vbo_grow("Home->Settings(Audio)", 35);

    let cat_count = h.engine.settings_cats().len();
    assert!(cat_count >= 5, "expected all 5 Settings categories");
    for cat_i in 0..cat_count {
        if cat_i > 0 {
            h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
            h.step_assert_zero_vbo_grow(&format!("Settings rail tab {cat_i}"), 12);
        }
        h.engine
            .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
        h.step_assert_zero_vbo_grow(&format!("Settings pane enter tab {cat_i}"), 10);
        for r in 0..5 {
            h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
            h.step_assert_zero_vbo_grow(&format!("Settings tab {cat_i} row {r}"), 6);
        }
        h.engine
            .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
        h.step_assert_zero_vbo_grow(&format!("Settings tab {cat_i} activate"), 10);
        h.engine
            .handle_input(KodoInput::KeyPress(HardKey::Back), h.now);
        h.step_assert_zero_vbo_grow(&format!("Settings tab {cat_i} back1"), 8);
        h.engine
            .handle_input(KodoInput::KeyPress(HardKey::Back), h.now);
        h.step_assert_zero_vbo_grow(&format!("Settings tab {cat_i} back2"), 8);
    }

    // 2b. Stack Volume HUD + bottom status notice + Night Scrim over Settings
    h.engine
        .set_status_notice_for("Shift to Park to Update", 3.0);
    h.engine.handle_input(KodoInput::SetNightScrim(0.35), h.now);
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
    h.step_assert_zero_vbo_grow("Settings+Notice+VolumeHUD+Scrim", 20);

    // 2c. USB Audio screen with 4 long tracks + scrolling
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Fm), h.now);
    h.engine.set_audio_source_silent(AudioSource::Usb);
    h.step_assert_zero_vbo_grow("USB Audio", 25);
    for _ in 0..3 {
        h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
        h.step_assert_zero_vbo_grow("USB Audio scroll", 8);
    }

    assert_eq!(mock_gl::BUFFER_DATA_CALLS.load(Ordering::SeqCst), 0);
}

#[test]
fn just_paired_allow_carplay_hint_renders_fits_iso15008_and_clears_on_home_stop0() {
    use crate::layout::{HOME_BEAD_Y, SCREEN_W_F};
    use crate::state::{KodoInput, PairedDeviceUi, Screen};
    use crate::tokens::{FONT_MICRO, SCREEN_CENTER_X};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer::new");
    let mut eng = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    let step_settle = |eng: &mut KodoEngine, now: &mut f64, frames: usize| {
        for _ in 0..frames {
            *now += dt as f64;
            eng.step(dt, *now);
        }
    };

    // 0. Exact copy, glyph count, and ISO 15008 / 800x480 layout bounds check:
    assert_eq!(home::JUST_PAIRED_HINT_COPY, "Allow CarPlay on your iPhone");
    let expected_glyphs = home::JUST_PAIRED_HINT_COPY
        .chars()
        .filter(|c| !c.is_whitespace())
        .count();
    assert_eq!(expected_glyphs, 24);
    const {
        assert!(FONT_MICRO >= 22.0, "ISO 15008 requires >= 22 px legibility");
        assert!(
            384.0 + FONT_MICRO * 0.5 < HOME_BEAD_Y - 12.0,
            "Home Stop 0 hint at y=384 must keep clear air above Mercury beads"
        );
    }
    let hint_w =
        renderer
            .text
            .measure_width(home::JUST_PAIRED_HINT_COPY, FontWeight::Regular, FONT_MICRO);
    let left_x = SCREEN_CENTER_X - hint_w * 0.5;
    let right_x = SCREEN_CENTER_X + hint_w * 0.5;
    assert!(
        hint_w > 150.0 && left_x >= 80.0 && right_x <= SCREEN_W_F - 80.0,
        "hint '{}' ({hint_w:.1} px, x={left_x:.1}..{right_x:.1}) must fit cleanly inside 800x480",
        home::JUST_PAIRED_HINT_COPY
    );

    // 1. Two paired phones, normal connecting state (`just_paired_hint == false`):
    //    Home Stop 0 renders down-chevron and ZERO "Allow CarPlay on your iPhone" hint.
    let two_phones_connecting = [
        PairedDeviceUi::new("Alex's iPhone", false, false),
        PairedDeviceUi::new("iPhone SE", false, true),
    ];
    eng.set_paired_devices(&two_phones_connecting);
    step_settle(&mut eng, &mut now, 45);
    renderer.render_frame(&eng, 0);
    let normal_text_verts = renderer.last_stats().text_verts;
    let normal_ribbon_verts = renderer.last_stats().ribbon_verts;
    assert!(!eng.frame().pairing.just_paired_hint);

    // 2. Brand-new paired phone (`on_new_bt_device_paired_named`):
    //    "Allow CarPlay on your iPhone" (24 non-space glyphs = 144 verts) appears AND down-chevron
    //    is suppressed (`ribbon_verts < normal_ribbon_verts`) to guarantee zero overlap at y=384.
    eng.on_new_bt_device_paired_named(Some("iPhone SE"));
    step_settle(&mut eng, &mut now, 45);
    assert!(eng.frame().pairing.just_paired_hint);
    renderer.render_frame(&eng, 0);
    let hint_text_verts = renderer.last_stats().text_verts;
    let hint_ribbon_verts = renderer.last_stats().ribbon_verts;
    assert_eq!(
        hint_text_verts.saturating_sub(normal_text_verts),
        expected_glyphs * 6,
        "Home Stop 0 must add exact 24-glyph 'Allow CarPlay on your iPhone' hint (normal={normal_text_verts}, hint={hint_text_verts})"
    );
    assert!(
        hint_ribbon_verts < normal_ribbon_verts,
        "down-chevron must be suppressed while just_paired_hint is active (normal={normal_ribbon_verts}, hint={hint_ribbon_verts})"
    );

    // 3. Live CarPlay clears `just_paired_hint`; returning to Home connecting omits the hint
    //    and restores the down-chevron.
    eng.handle_input(KodoInput::CarPlayConnected(true), now);
    assert!(!eng.frame().pairing.just_paired_hint);
    eng.handle_input(KodoInput::CarPlayConnected(false), now + 0.05);
    eng.handle_input(KodoInput::GoScreen(Screen::Home), now + 0.06);
    eng.set_paired_devices(&two_phones_connecting);
    step_settle(&mut eng, &mut now, 60);
    assert!(!eng.frame().pairing.just_paired_hint);
    renderer.render_frame(&eng, 0);
    assert_eq!(
        renderer.last_stats().text_verts,
        normal_text_verts,
        "live CarPlay must clear the fresh-pair hint on Home Stop 0"
    );
    assert_eq!(
        renderer.last_stats().ribbon_verts,
        normal_ribbon_verts,
        "down-chevron must return once live CarPlay clears just_paired_hint"
    );

    // 4. Fresh-pair hold expiry (> 30 s) clears the hint, settles status from "Starting CarPlay…"
    //    (16 glyphs) to "Paired" (6 glyphs), and restores the down-chevron; a subsequent normal
    //    reconnect without fresh pair stays hint-free.
    eng.on_new_bt_device_paired_named(Some("iPhone SE"));
    step_settle(&mut eng, &mut now, 45);
    assert!(eng.frame().pairing.just_paired_hint);
    step_settle(&mut eng, &mut now, 1860); // 31.0 s > FRESH_PAIR_HANDOFF_HOLD_SECS (30 s)
    assert!(
        !eng.frame().pairing.just_paired_hint,
        "30 s fresh-pair hold expiry must clear just_paired_hint"
    );
    renderer.render_frame(&eng, 0);
    assert_eq!(
        renderer.last_stats().text_verts,
        normal_text_verts - 10 * 6,
        "hold expiry must settle Home Stop 0 to 'Paired' with zero hint"
    );
    assert_eq!(
        renderer.last_stats().ribbon_verts,
        normal_ribbon_verts,
        "down-chevron must return once fresh-pair hold expires"
    );
    eng.set_paired_devices(&two_phones_connecting);
    step_settle(&mut eng, &mut now, 30);
    renderer.render_frame(&eng, 0);
    assert_eq!(
        renderer.last_stats().text_verts,
        normal_text_verts,
        "subsequent reconnect after hold expiry must remain hint-free"
    );
}

#[test]
fn just_paired_allow_carplay_hint_renders_and_clears_on_device_horizon_cancel() {
    use crate::state::{HardKey, KodoAction, KodoInput, PairedDeviceUi, TouchEventKind};
    use crate::tokens::{DEVICE_DOT_Y, FONT_MICRO, SUB_HORIZON_Y};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer::new");
    let mut eng = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    let step_settle = |eng: &mut KodoEngine, now: &mut f64| {
        for _ in 0..45 {
            *now += dt as f64;
            eng.step(dt, *now);
        }
    };

    // Vertical clearance inside Device Horizon: status (326) -> hint (358) -> Cancel (392) -> dots.
    const {
        assert!(SUB_HORIZON_Y + 24.0 < 358.0);
        assert!(358.0 + FONT_MICRO < 392.0);
        assert!(392.0 + FONT_MICRO * 0.5 < DEVICE_DOT_Y - 12.0);
    }

    let two_phones_connecting = [
        PairedDeviceUi::new("Alex's iPhone", false, false),
        PairedDeviceUi::new("iPhone SE", false, true),
    ];
    eng.set_paired_devices(&two_phones_connecting);
    eng.on_new_bt_device_paired_named(Some("iPhone SE"));
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), now);
    step_settle(&mut eng, &mut now);
    assert!(eng.frame().pairing.horizon.is_device_horizon_open());
    assert!(eng.frame().pairing.just_paired_hint);
    renderer.render_frame(&eng, 0);
    let dev_hint_verts = renderer.last_stats().text_verts;

    // Tapping shifted "Cancel" at (400, 392) emits CancelBtConnect and clears `just_paired_hint`.
    let _ = eng.drain_actions().count();
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 400.0,
            y: 392.0,
        },
        now + 0.02,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 400.0,
            y: 392.0,
        },
        now + 0.06,
    );
    assert!(
        eng.drain_actions()
            .any(|a| matches!(a, KodoAction::CancelBtConnect)),
        "tapping shifted Cancel at (400, 392) must emit CancelBtConnect"
    );
    assert!(!eng.frame().pairing.just_paired_hint);

    // Re-enter normal connecting state inside Device Horizon without `just_paired_hint`:
    eng.set_paired_devices(&two_phones_connecting);
    step_settle(&mut eng, &mut now);
    assert!(!eng.frame().pairing.just_paired_hint);
    renderer.render_frame(&eng, 0);
    let dev_plain_verts = renderer.last_stats().text_verts;
    assert_eq!(
        dev_hint_verts.saturating_sub(dev_plain_verts),
        24 * 6,
        "Device Horizon connecting state must add exact 24-glyph 'Allow CarPlay on your iPhone' hint (plain={dev_plain_verts}, hint={dev_hint_verts})"
    );
}

#[test]
fn wave14_device_horizon_long_name_zero_overlap_and_settings_offscreen_focus_cull() {
    use crate::state::{HardKey, KodoInput, PairedDeviceUi, TouchEventKind};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer::new");
    let mut eng = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    // 1. Item #8: `"Navigator’s iPhone"` next to `"Pair Phone"` has >= +32 px clearance across ALL
    //    fractional swipe positions (`dev_pos_s = 0.0..=1.0`) and renders untruncated at 44 px Med!
    let long_name = "Navigator\u{2019}s iPhone";
    let w_focused = renderer
        .text
        .measure_width(long_name, FontWeight::Medium, 44.0);
    assert!(
        w_focused <= 420.0,
        "focused 44 px '{long_name}' ({w_focused:.1} px) must fit untruncated inside 420 px max_w"
    );
    for step in 0..=10 {
        let u = step as f32 / 10.0;
        let foc0 = 1.0 - u;
        let foc1 = u;
        let x0 = 400.0 - u * 320.0;
        let x1 = 400.0 + (1.0 - u) * 320.0;
        let max_w0 = 156.0 + 264.0 * foc0;
        let max_w1 = 156.0 + 264.0 * foc1;
        let right0 = x0 + max_w0 * 0.5;
        let left1 = x1 - max_w1 * 0.5;
        assert!(
            left1 - right0 >= 31.9,
            "u={u:.1}: adjacent Device Horizon titles must keep >= 32 px clearance (gap={:.1} px)",
            left1 - right0
        );
    }

    eng.set_paired_devices(&[
        PairedDeviceUi::new(long_name, true, false),
        PairedDeviceUi::new("Work iPhone", false, false),
    ]);
    eng.handle_input(KodoInput::KeyPress(HardKey::Down), now);
    for _ in 0..45 {
        now += dt as f64;
        eng.step(dt, now);
    }
    renderer.render_frame(&eng, 0);
    assert!(renderer.last_stats().text_verts > 0);

    // 2. Item #10: Scrolling Settings highlighted row off-screen MUST cull its focus aura & beam
    //    (fewer ribbon vertices emitted when `row_screen_y < 112.0` than when on-screen!).
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), now);
    eng.handle_input(KodoInput::CommanderRotate(1), now + 0.02); // Display (7 rows)
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now + 0.04); // Rail -> Pane row 0
    for _ in 0..45 {
        now += dt as f64;
        eng.step(dt, now);
    }
    renderer.render_frame(&eng, 0);
    assert!((112.0..=494.0).contains(&eng.frame().row_screen_y));
    let on_screen_ribbon_v = renderer.last_stats().ribbon_verts;

    // Touch-scroll Display down by 180 px so row 0 (`row_screen_y`) moves off the top (`< 112.0`)
    // while `set_row_idx` stays 0 and `set_zone` stays `Pane`.
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Down,
            x: 320.0,
            y: 380.0,
        },
        now,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Move,
            x: 320.0,
            y: 200.0,
        },
        now + 0.06,
    );
    eng.handle_input(
        KodoInput::Touch {
            kind: TouchEventKind::Up,
            x: 320.0,
            y: 200.0,
        },
        now + 0.14,
    );
    now += dt as f64;
    eng.step(dt, now);
    assert_eq!(eng.frame().set_row_idx, 0);
    assert!(eng.frame().row_screen_y < 112.0);
    renderer.render_frame(&eng, 0);
    let off_screen_ribbon_v = renderer.last_stats().ribbon_verts;
    assert!(
        off_screen_ribbon_v < on_screen_ribbon_v,
        "off-screen highlighted row must cull focus aura & beam (on={on_screen_ribbon_v}, off={off_screen_ribbon_v})"
    );

    // 3. Item #2: `Home -> CarPlay -> Settings` updates `last_mist_screen` to `Some(Screen::Settings)`
    //    immediately on the very first non-K1/K2 frame (even while `cp_w >= 0.85`!) so Settings never
    //    crossfades through stale Home mist!
    eng.handle_input(KodoInput::GoScreen(Screen::Home), now);
    eng.handle_input(KodoInput::CarPlayConnected(true), now);
    eng.handle_input(KodoInput::CarPlayVideoReady(true), now);
    for _ in 0..40 {
        now += dt as f64;
        eng.step(dt, now);
        renderer.render_frame(&eng, 0);
    }
    assert_eq!(renderer.mist_state.last_screen, Some(Screen::Home));
    eng.handle_input(KodoInput::GoScreen(Screen::CarPlay), now);
    for _ in 0..30 {
        now += dt as f64;
        eng.step(dt, now);
        renderer.render_frame(&eng, 0);
    }
    // Exit CarPlay directly to Settings (no external_carplay_tex -> no K1/K2 stage):
    // Frame 0 has `cp_w > 0.85` yet MUST still run mist immediately because `last_mist_screen == Home != Settings`!
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), now);
    now += dt as f64;
    eng.step(dt, now);
    assert!(eng.frame().carplay.w >= 0.85);
    renderer.render_frame(&eng, 0);
    assert!(
        renderer.last_stats().mist_ran,
        "cross-screen CarPlay -> Settings exit must refresh fbo_mist immediately on first non-K1/K2 frame"
    );
    assert_eq!(renderer.mist_state.last_screen, Some(Screen::Settings));
}

#[test]
fn auto_screen_off_confirm_modal_typography_bounds_gc2000_and_wake_for_nav_badge() {
    use super::assert_gc2000_frame_budget;
    use crate::msdf::{TextAlign, TextBatcher, TextWrap};
    use crate::renderer::overlays::{AUTO_SCREEN_OFF_INFO_LINES, AUTO_SCREEN_OFF_INFO_TITLE};
    use crate::state::{
        CAT_DISPLAY, ConfirmKind, DISPLAY_ROW_AUTO_SCREEN_OFF, HardKey, KodoInput, Screen,
        SettingCategoryId,
    };
    use crate::tokens::{
        CONFIRM_B3_DIVIDER_X, CONFIRM_B3_LEFT_MAX_W, CONFIRM_B3_LEFT_X, FONT_ACTION, FONT_HEADING,
        FONT_MICRO,
    };

    // 1. Exact MSDF measurement on real builtin atlas: zero truncation, zero em-dashes,
    //    zero divider collision, and balanced vertical bounds on 800x480.
    let atlas = MsdfAtlas::builtin();
    let mut batcher = TextBatcher::new(atlas, 1024);
    let left_max_w = CONFIRM_B3_LEFT_MAX_W + 16.0;
    assert!(!AUTO_SCREEN_OFF_INFO_TITLE.contains('\u{2014}'));
    let title_w =
        batcher.measure_width(AUTO_SCREEN_OFF_INFO_TITLE, FontWeight::Medium, FONT_HEADING);
    let title_px = if title_w <= left_max_w {
        FONT_HEADING
    } else {
        (FONT_HEADING * (left_max_w / title_w))
            .floor()
            .clamp(FONT_ACTION, FONT_HEADING)
    };
    assert!(
        batcher.measure_width(AUTO_SCREEN_OFF_INFO_TITLE, FontWeight::Medium, title_px)
            <= left_max_w,
        "AutoScreenOffInfo title must fit left_max_w={left_max_w} without ellipsis at {title_px}px"
    );

    let ell = atlas.lookup_exact(FontWeight::Regular, '…').unwrap();
    let line_h = 27.0;
    let para_gap = 12.0;
    let mut cur_y = 172.0;
    for para in AUTO_SCREEN_OFF_INFO_LINES {
        assert!(
            !para.contains('\u{2014}'),
            "copy must contain zero em-dashes"
        );
        batcher.clear();
        let drawn = batcher.push_wrapped(
            para,
            TextWrap {
                max_w: left_max_w,
                max_lines: 3,
                line_height: line_h,
            },
            [CONFIRM_B3_LEFT_X, cur_y],
            FontWeight::Regular,
            FONT_MICRO,
            TextAlign::Left,
            [1.0; 4],
        );
        assert!((1..=3).contains(&drawn));
        let verts = batcher.vertices();
        assert!(!verts.is_empty());
        let last_tl = verts[verts.len() - 6];
        assert!(
            (last_tl.u - ell.uv_left).abs() > 1e-6 || (last_tl.v - ell.uv_top).abs() > 1e-6,
            "AutoScreenOffInfo paragraph truncated with ellipsis: {para:?} (drawn={drawn})"
        );
        let max_x = verts.iter().map(|v| v.x).fold(f32::NEG_INFINITY, f32::max);
        assert!(
            max_x < CONFIRM_B3_DIVIDER_X - 10.0,
            "AutoScreenOffInfo paragraph crossed divider clearance (max_x={max_x})"
        );
        cur_y += (drawn as f32) * line_h + para_gap;
    }
    let last_line_bottom = cur_y - para_gap - line_h + FONT_MICRO * 0.5;
    assert!(
        last_line_bottom <= 410.0,
        "AutoScreenOffInfo body ran too close to bottom edge: bottom={last_line_bottom}"
    );

    // 2. Render Settings -> Display with Auto Screen-Off Off ("Auto Off" badge on Wake for Nav)
    //    vs enabled (toggle track + knob restored), plus full modal open/dismiss under GC2000 budget.
    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Gc2000TestHarness::new();
    h.warm_all();
    h.step_render(5);
    h.engine
        .handle_input(KodoInput::GoScreen(Screen::Settings), h.now);
    h.engine.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::Display),
        h.now,
    );
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    h.engine.handle_input(KodoInput::CommanderRotate(2), h.now);
    h.step_assert_zero_vbo_grow("DisplaySettingsAutoOff", 60);

    // Open AutoScreenOffInfo modal via Commander Adjust +1 and animate open + dismiss to Enable.
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    assert_eq!(
        h.engine.frame().confirm.active,
        Some(ConfirmKind::AutoScreenOffInfo { pending_idx: 1 })
    );
    for _ in 0..35 {
        h.step_render(1);
        assert_gc2000_frame_budget("AutoScreenOffInfo:open", h.renderer.last_stats());
    }
    assert!(h.renderer.last_stats().text_verts > 0);

    // Rotate to Enable and push -> dissolves smoothly and unlocks Wake for Nav toggle track + knob.
    h.engine.handle_input(KodoInput::CommanderRotate(1), h.now);
    h.engine
        .handle_input(KodoInput::KeyPress(HardKey::CommanderPush), h.now);
    assert_eq!(h.engine.frame().confirm.active, None);
    for _ in 0..60 {
        h.step_render(1);
        assert_gc2000_frame_budget("AutoScreenOffInfo:dismiss", h.renderer.last_stats());
    }
    let enabled_ribbon_verts = h.renderer.last_stats().ribbon_verts;
    // Compare identical settled Pane state with Auto Screen-Off Off vs 15 sec:
    // disabling removes Wake for Nav's toggle track + knob ribbons ("Auto Off" badge only).
    h.engine
        .set_setting_cycle_silent(CAT_DISPLAY, DISPLAY_ROW_AUTO_SCREEN_OFF, 0);
    h.step_assert_zero_vbo_grow("DisplaySettingsBackToOff", 4);
    let disabled_ribbon_verts = h.renderer.last_stats().ribbon_verts;
    assert!(
        enabled_ribbon_verts > disabled_ribbon_verts,
        "enabling Auto Screen-Off must unlock Wake for Nav toggle track+knob (disabled={disabled_ribbon_verts}, enabled={enabled_ribbon_verts})"
    );
    h.engine
        .set_setting_cycle_silent(CAT_DISPLAY, DISPLAY_ROW_AUTO_SCREEN_OFF, 1);
    h.step_assert_zero_vbo_grow("DisplaySettingsBackToOn", 4);
    assert_eq!(h.renderer.last_stats().ribbon_verts, enabled_ribbon_verts);

    // Verify fast-tap committed dismiss on row 1 (Enable) renders cleanly with center-shift
    // within GC2000 budget and zero VBO grow across both the 85 ms hold and dissolve.
    h.engine
        .set_setting_cycle_silent(CAT_DISPLAY, DISPLAY_ROW_AUTO_SCREEN_OFF, 0);
    h.engine
        .open_confirm(ConfirmKind::AutoScreenOffInfo { pending_idx: 1 });
    h.step_assert_zero_vbo_grow("AutoScreenOffInfo:reopen", 30);
    let tap_y = crate::layout::confirm_action_y(2, 1)
        + crate::layout::confirm_list_shift_y(h.engine.frame().confirm.focus_y);
    h.engine.handle_input(
        KodoInput::Touch {
            kind: crate::state::TouchEventKind::Down,
            x: 580.0,
            y: tap_y,
        },
        h.now,
    );
    h.engine.handle_input(
        KodoInput::Touch {
            kind: crate::state::TouchEventKind::Up,
            x: 580.0,
            y: tap_y,
        },
        h.now,
    );
    assert_eq!(h.engine.frame().confirm.committed_idx, Some(1));
    h.step_assert_zero_vbo_grow("AutoScreenOffInfo:committed_tap_dismiss", 55);
    assert_eq!(h.engine.frame().confirm.w, 0.0);
    assert_eq!(h.engine.frame().confirm.committed_idx, None);
}

#[test]
fn pairing_stop_smooth_dismiss_settings_zero_home_stop0_flash() {
    use crate::state::{HardKey, KodoAction, KodoInput, SettingCategoryId};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer::new");
    let dt = 1.0 / 60.0;

    // Settings -> Phones -> Pair Phone -> Stop: outgoing Home plane stays frozen on the
    // exact Pairing view (dive_s == 1.0, morph_s == 1.0, active cyan + "Stop", zero Home Stop 0
    // flash) across every frame while screen_w[0] > 0.50, then resets once screen_w[0] <= 0.01.
    let mut eng = KodoEngine::new_live();
    let mut now = 0.0f64;
    for _ in 0..90 {
        now += dt as f64;
        eng.step(dt, now);
    }
    eng.handle_input(KodoInput::GoScreen(Screen::Settings), now);
    eng.handle_input(
        KodoInput::FocusSettingsCategory(SettingCategoryId::CarPlay),
        now,
    );
    for _ in 0..60 {
        now += dt as f64;
        eng.step(dt, now);
    }
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    for _ in 0..60 {
        now += dt as f64;
        eng.step(dt, now);
    }
    assert_eq!(eng.frame().screen, Screen::Home);
    assert!(eng.frame().pairing.horizon.is_pairing_open());
    renderer.render_frame(&eng, 0);
    let pairing_settled_verts = renderer.last_stats().text_verts;

    let _ = eng.drain_actions().count();
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    assert!(
        eng.drain_actions()
            .any(|a| a == KodoAction::CancelBtPairing { expired: false })
    );
    assert_eq!(eng.frame().screen, Screen::Settings);
    assert!(!eng.frame().pairing.session.is_active());
    assert!(eng.frame().pairing.visual_session.is_active());

    let mut saw_outgoing_home_frame = false;
    for frame_i in 0..70 {
        now += dt as f64;
        if frame_i == 2 {
            eng.set_pairing_state(false, 0.0, false, "Mazda Greenlight");
        }
        eng.step(dt, now);
        let f = eng.frame();
        renderer.render_frame(&eng, 0);
        let st = renderer.last_stats();
        if f.screen_w[0] > 0.50 {
            saw_outgoing_home_frame = true;
            assert!(
                f.pairing.dive_s >= 0.99 && f.pairing.morph_s >= 0.99,
                "Settings dismiss must hold dive_s & morph_s at 1.0 while Home dissolves (frame {frame_i}: dive={} morph={})",
                f.pairing.dive_s,
                f.pairing.morph_s
            );
            assert!(f.pairing.visual_session.is_active());
            assert_eq!(
                st.text_verts, pairing_settled_verts,
                "Outgoing Home plane during Settings dissolve must keep exact Pairing text, never Home Stop 0 (frame {frame_i}: got {} vs {})",
                st.text_verts, pairing_settled_verts
            );
        }
    }
    assert!(saw_outgoing_home_frame);
    assert!(eng.frame().screen_w[0] <= 0.01);
    assert_eq!(eng.frame().pairing.dive_s, 0.0);
    assert_eq!(eng.frame().pairing.morph_s, 0.0);
    assert!(!eng.frame().pairing.visual_session.is_active());
}

#[test]
fn pairing_stop_smooth_dismiss_standby_keeps_active_cta_across_fade() {
    use crate::state::{HardKey, KodoAction, KodoInput, StandbyMode};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer::new");
    let dt = 1.0 / 60.0;

    // CarPlayStandby::Pairing -> Stop: emits 0 ms CancelBtPairing and keeps active cyan +
    // "Stop" intact across every frame while standby_w > 0.50, then clears cleanly.
    let mut sb = KodoEngine::new_live();
    let mut s_now = 0.0f64;
    for _ in 0..90 {
        s_now += dt as f64;
        sb.step(dt, s_now);
    }
    sb.handle_input(KodoInput::GoScreen(Screen::CarPlayStandby), s_now);
    sb.set_pairing_state(true, 118.0, false, "Mazda Greenlight");
    for _ in 0..90 {
        s_now += dt as f64;
        sb.step(dt, s_now);
    }
    assert_eq!(sb.frame().pairing.standby_mode, StandbyMode::Pairing);
    renderer.render_frame(&sb, 0);
    let sb_active_verts = renderer.last_stats().text_verts;

    let _ = sb.drain_actions().count();
    sb.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), s_now);
    assert!(
        sb.drain_actions()
            .any(|a| a == KodoAction::CancelBtPairing { expired: false })
    );
    assert_eq!(sb.frame().screen, Screen::Home);
    assert!(!sb.frame().pairing.session.is_active());
    assert!(sb.frame().pairing.visual_session.is_active());

    let mut saw_outgoing_standby = false;
    for frame_i in 0..70 {
        s_now += dt as f64;
        if frame_i == 2 {
            sb.set_pairing_state(false, 0.0, false, "Mazda Greenlight");
        }
        sb.step(dt, s_now);
        let f = sb.frame();
        renderer.render_frame(&sb, 0);
        let st = renderer.last_stats();
        if f.standby_w > 0.50 {
            saw_outgoing_standby = true;
            assert!(f.pairing.visual_session.is_active());
            assert_eq!(
                st.text_verts, sb_active_verts,
                "Outgoing Standby Pairing plane must keep active Stop/countdown text intact (frame {frame_i}: got {} vs {})",
                st.text_verts, sb_active_verts
            );
        }
    }
    assert!(saw_outgoing_standby);
    assert!(sb.frame().standby_w <= 0.01);
    assert!(!sb.frame().pairing.visual_session.is_active());
}

#[test]
fn pairing_open_from_zero_phone_home_and_device_horizon_stop_render_zero_flash() {
    use crate::renderer::geometry::smoothstep;
    use crate::state::{HardKey, KodoAction, KodoInput, PairedDeviceUi};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer::new");
    let dt = 1.0 / 60.0;

    // 1. Opening Pairing directly from 0-phone Home: Layer B carousel_a stays strictly 0.0 on
    //    every frame of open AND every frame of Stop dismiss.
    let mut eng = KodoEngine::new_live();
    let mut now = 0.0f64;
    for _ in 0..90 {
        now += dt as f64;
        eng.step(dt, now);
    }
    eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), now);
    for frame_i in 0..60 {
        now += dt as f64;
        eng.step(dt, now);
        let f = eng.frame();
        let dive = f.pairing.dive_s.clamp(0.0, 1.0);
        let pair_m = f.pairing.morph_s.clamp(0.0, 1.0);
        let carousel_a = smoothstep(0.18, 0.96, dive) * (1.0 - smoothstep(0.0, 0.48, pair_m));
        assert!(
            carousel_a <= 0.01,
            "0-phone Home open must never flash Layer B carousel (frame {frame_i}: dive={dive} pair_m={pair_m} carousel_a={carousel_a})"
        );
        renderer.render_frame(&eng, 0);
    }

    // 2. Device Horizon (2 paired phones) -> Pair Phone -> Stop: keeps active cyan + "Stop"
    //    visual_session latched across the entire morph_s 1.0 -> 0.0 cross-fade into Layer B,
    //    with zero upward chevron pop on Frame 0, then clears cleanly once morph_s <= 0.01.
    let mut dev_eng = KodoEngine::new_live();
    dev_eng.set_paired_devices(&[
        PairedDeviceUi::new("Alex's iPhone", false, false),
        PairedDeviceUi::new("Sarah's iPhone", false, false),
    ]);
    let mut d_now = 0.0f64;
    for _ in 0..90 {
        d_now += dt as f64;
        dev_eng.step(dt, d_now);
    }
    dev_eng.handle_input(KodoInput::KeyPress(HardKey::Down), d_now);
    for _ in 0..40 {
        d_now += dt as f64;
        dev_eng.step(dt, d_now);
    }
    dev_eng.handle_input(KodoInput::CommanderRotate(2), d_now);
    dev_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), d_now);
    for _ in 0..60 {
        d_now += dt as f64;
        dev_eng.step(dt, d_now);
    }
    assert!(dev_eng.frame().pairing.horizon.is_pairing_open());
    renderer.render_frame(&dev_eng, 0);
    let dev_pair_active = renderer.last_stats();

    let _ = dev_eng.drain_actions().count();
    dev_eng.handle_input(KodoInput::KeyPress(HardKey::CommanderPush), d_now);
    assert!(
        dev_eng
            .drain_actions()
            .any(|a| a == KodoAction::CancelBtPairing { expired: false })
    );
    assert!(dev_eng.frame().pairing.horizon.is_device_horizon_open());
    assert!(!dev_eng.frame().pairing.horizon.is_pairing_open());
    assert!(!dev_eng.frame().pairing.session.is_active());
    assert!(dev_eng.frame().pairing.visual_session.is_active());
    renderer.render_frame(&dev_eng, 0);
    let dev_stop_f0 = renderer.last_stats();
    assert_eq!(dev_stop_f0.text_verts, dev_pair_active.text_verts);
    assert_eq!(dev_stop_f0.ribbon_verts, dev_pair_active.ribbon_verts);

    for frame_i in 0..70 {
        d_now += dt as f64;
        if frame_i == 2 {
            dev_eng.set_pairing_state(false, 0.0, false, "Mazda Greenlight");
        }
        dev_eng.step(dt, d_now);
        let f = dev_eng.frame();
        if f.pairing.morph_s > 0.01 {
            assert!(
                f.pairing.visual_session.is_active(),
                "DeviceHorizon dismiss must keep visual_session latched while morph_s={} > 0.01 (frame {frame_i})",
                f.pairing.morph_s
            );
        }
        renderer.render_frame(&dev_eng, 0);
    }
    assert!(dev_eng.frame().pairing.dive_s >= 0.99);
    assert_eq!(dev_eng.frame().pairing.morph_s, 0.0);
    assert!(!dev_eng.frame().pairing.visual_session.is_active());
}
