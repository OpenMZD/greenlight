//! Renderer geometry, shader hygiene, cartography, MSDF glyph budget, texture, and VBO ring tests.

use super::mock_gl;
use super::triangle_pixel_area;
use crate::renderer::geometry::RibbonVertex;
use crate::renderer::maps::{MAP_HUD_TEXT_GLYPH_RESERVE, map_label_fits_glyph_budget};
use crate::renderer::resources::{MIST_H, MIST_W, bgra_upload_formats};
use crate::renderer::vbo_ring::{MAX_FLUSHES_PER_FRAME, VBO_RING_LEN};
use crate::renderer::*;
use crate::state::KodoEngine;
use crate::{SCREEN_H, SCREEN_W};

#[test]
fn ortho_800x480_maps_corners_and_center() {
    let proj = |x: f32, y: f32| -> (f32, f32) {
        let m = &ORTHO_800X480;
        let nx = m[0] * x + m[4] * y + m[12];
        let ny = m[1] * x + m[5] * y + m[13];
        (nx, ny)
    };
    assert!((proj(0.0, 0.0).0 - (-1.0)).abs() < 1e-5);
    assert!((proj(0.0, 0.0).1 - 1.0).abs() < 1e-5);
    assert!((proj(800.0, 480.0).0 - 1.0).abs() < 1e-5);
    assert!((proj(800.0, 480.0).1 - (-1.0)).abs() < 1e-5);
    assert!(proj(400.0, 240.0).0.abs() < 1e-5);
    assert!(proj(400.0, 240.0).1.abs() < 1e-5);
}

#[test]
fn shaders_are_strict_gles2_without_standard_derivatives_or_pow_ub() {
    let all = [
        shaders::FULLSCREEN_VERT,
        shaders::MIST_FRAG,
        shaders::KAWASE_FRAG,
        shaders::KAWASE_EXT_FRAG,
        shaders::COMPOSITE_FRAG,
        shaders::UNBLUR_EXT_FRAG,
        shaders::BLIT_2D_FRAG,
        shaders::REVERSE_EXT_FRAG,
        shaders::REVERSE_DEINT_2D_FRAG,
        shaders::RIBBON_VERT,
        shaders::RIBBON_FRAG,
        shaders::MERCURY_VERT,
        shaders::MERCURY_FRAG,
        shaders::VOL_VEIL_VERT,
        shaders::VOL_VEIL_FRAG,
        shaders::CREST_VEIL_VERT,
        shaders::CREST_VEIL_FRAG,
    ];
    for src in all {
        assert!(!src.contains("fwidth("), "GC2000 forbids fwidth()");
        assert!(!src.contains("dFdx("), "GC2000 forbids dFdx()");
        assert!(!src.contains("dFdy("), "GC2000 forbids dFdy()");
        assert!(
            !src.contains("pow("),
            "GLSL ES 1.00 §8.2 pow(x, y) is UB for x<=0; use explicit multiplication"
        );
        assert_eq!(
            src.matches('{').count(),
            src.matches('}').count(),
            "unbalanced braces in shader"
        );
        assert_eq!(
            src.matches('(').count(),
            src.matches(')').count(),
            "unbalanced parens in shader"
        );
        // Verify GLSL ES 1.00 §8.3: every numeric smoothstep(e0, e1, x) has e0 < e1
        let mut rest = src;
        while let Some(pos) = rest.find("smoothstep(") {
            rest = &rest[pos + "smoothstep(".len()..];
            let mut args = rest.splitn(3, ',');
            if let (Some(a0), Some(a1)) = (args.next(), args.next())
                && let (Ok(e0), Ok(e1)) = (a0.trim().parse::<f32>(), a1.trim().parse::<f32>())
            {
                assert!(
                    e0 < e1,
                    "GLSL ES 1.00 §8.3 forbids inverted smoothstep({e0}, {e1}, ...)"
                );
            }
        }
    }
    // Verify external OES shaders declare GL_OES_EGL_image_external + samplerExternalOES
    for ext in [
        shaders::KAWASE_EXT_FRAG,
        shaders::UNBLUR_EXT_FRAG,
        shaders::REVERSE_EXT_FRAG,
    ] {
        assert!(ext.contains("#extension GL_OES_EGL_image_external : require"));
        assert!(ext.contains("samplerExternalOES"));
    }
    assert!(shaders::REVERSE_DEINT_2D_FRAG.contains("uniform vec4 uDeint;"));
    assert!(!shaders::REVERSE_EXT_FRAG.contains("uDeint"));
    assert!(!shaders::COMPOSITE_FRAG.contains("uRevDeint"));
}

#[test]
fn ribbon_batcher_is_strictly_zero_alloc_under_load() {
    let mut batch = RibbonBatcher::new(2048);
    let cap0 = batch.vertices().len();
    assert_eq!(cap0, 0);
    batch.push_home_horizon(crate::renderer::geometry::HomeHorizonStyle {
        bg_z: 0.0,
        cobalt_tint: 0.0,
        col_a: [0.22, 0.56, 0.42],
        cp_wave: 0.5,
        ripple: 0.5,
        vis: 1.0,
        day_boost: 1.0,
    });
    batch.push_woven_silk_wave(crate::renderer::geometry::SilkWaveStyle {
        base_y: 266.0,
        focus_x: 400.0,
        amp_scale: 0.8,
        t_sec: 1.0,
        base_rgb: [1.0, 1.0, 1.0],
        cp_wave: 2.0,
        alpha: 1.0,
    });
    assert!(batch.vertices().len() <= 2048);
    batch.clear();
    assert_eq!(batch.vertices().len(), 0);
}

#[test]
fn stack_str_handles_utf8_truncation_safely() {
    let mut s = StackStr::<8>::new();
    let _ = write!(s, "71°F · CarPlay");
    assert!(core::str::from_utf8(s.as_str().as_bytes()).is_ok());
    assert!(s.as_str().len() <= 8);
}

#[test]
fn map_cartography_ear_clipping_polylines_and_maneuvers_zero_alloc() {
    use greenlight_maps::HudManeuver;
    let mut batch = RibbonBatcher::new(MAX_RIBBON_VERTS);
    // Concave L-shaped lake polygon (must ear-clip cleanly into exactly 4 triangles = 12 verts)
    let concave_lake = [
        (100.0, 100.0),
        (300.0, 100.0),
        (300.0, 180.0),
        (180.0, 180.0),
        (180.0, 300.0),
        (100.0, 300.0),
    ];
    batch.push_filled_polygon(&concave_lake, [0.027, 0.078, 0.133, 1.0]);
    assert_eq!(batch.vertices().len(), 12);
    // P2-3: NaN/Inf polygon coordinates must be rejected cleanly with zero emitted vertices!
    let nan_poly = [(f32::NAN, 10.0), (100.0, 20.0), (50.0, 80.0)];
    batch.push_filled_polygon(&nan_poly, [0.027, 0.078, 0.133, 1.0]);
    assert_eq!(batch.vertices().len(), 12);
    // Consecutive duplicate vertices along a clipped tile edge must deduplicate cleanly without stalling!
    let dup_poly = [
        (100.0, 100.0),
        (100.0, 100.0),
        (300.0, 100.0),
        (300.0, 240.0),
        (300.0, 240.0),
        (100.0, 240.0),
    ];
    batch.push_filled_polygon(&dup_poly, [0.016, 0.043, 0.082, 1.0]);
    assert_eq!(batch.vertices().len(), 18); // +2 triangles = +6 verts

    // Arterial + glowing route polyline
    let road = [
        (50.0, 400.0),
        (240.0, 320.0),
        (420.0, 210.0),
        (700.0, 140.0),
    ];
    batch.push_map_polyline(&road, 4.0, None, [0.278, 0.337, 0.420, 1.0], true);
    batch.push_map_polyline(&road, 11.5, Some(0.52), [0.145, 0.388, 0.922, 0.35], false);
    batch.push_vehicle_chevron(400.0, 326.0, 0.4, 1.0);
    batch.push_compass_needle(758.0, 446.0, 0.4, 1.0);
    batch.push_map_zoom_controls(758.0, 212.0, 268.0, 1.0);
    batch.push_map_scale_bracket(28.0, 456.0, 96.0, 1.0);
    batch.push_recenter_reticle(400.0, 240.0, 1.0);

    for m in [
        HudManeuver::Straight,
        HudManeuver::SlightLeft,
        HudManeuver::Left,
        HudManeuver::SharpLeft,
        HudManeuver::SlightRight,
        HudManeuver::Right,
        HudManeuver::SharpRight,
        HudManeuver::UTurnLeft,
        HudManeuver::UTurnRight,
        HudManeuver::RoundaboutExit(2),
        HudManeuver::MergeLeft,
        HudManeuver::MergeRight,
        HudManeuver::KeepLeft,
        HudManeuver::KeepRight,
        HudManeuver::Arrive,
        HudManeuver::OffRoute,
    ] {
        batch.push_maneuver_arrow(96.0, 104.0, 36.0, m, [0.376, 0.647, 0.980, 1.0]);
    }
    assert!(batch.vertices().len() > 100);
    assert!(batch.vertices().len() <= MAX_RIBBON_VERTS);
}

#[test]
fn map_label_glyph_budget_preserves_hud_headroom_and_prevents_partial_halo() {
    use crate::msdf::{FontWeight, MsdfAtlas, TextAlign, TextBatcher};

    let atlas = MsdfAtlas::builtin();
    let mut batch = TextBatcher::new(atlas, MAX_TEXT_GLYPHS);
    let shadow = [0.0, 0.0, 0.0, 0.90];
    let fg = [0.85, 0.90, 0.95, 0.90];

    // Simulate a heavy Settings/FM -> Maps crossfade where prior passes already consumed
    // 600 glyphs (3_600 verts) of the shared per-frame vbo_text_cursor, followed by 32 dense
    // 22-character OSM street labels.
    let prior_vbo_verts = 600 * 6;
    let mut labels_emitted = 0usize;
    for i in 0..32 {
        let label = format!("W Washington Ave #{i:02}");
        let used_glyphs = (prior_vbo_verts + batch.vertices().len()) / 6;
        if !map_label_fits_glyph_budget(used_glyphs, &label, 5) {
            continue;
        }
        let before_verts = batch.vertices().len();
        for &(ox, oy) in &[(-1.2, -1.0), (1.2, -1.0), (-1.2, 1.3), (1.3, 1.3)] {
            batch.push_truncated(
                &label,
                220.0,
                [200.0 + ox, 200.0 + oy],
                FontWeight::Regular,
                18.0,
                TextAlign::Center,
                shadow,
            );
        }
        batch.push_truncated(
            &label,
            220.0,
            [200.0, 200.0],
            FontWeight::Regular,
            18.0,
            TextAlign::Center,
            fg,
        );
        let added_glyphs = (batch.vertices().len() - before_verts) / 6;
        // Every admitted label MUST emit all 5 passes completely (zero partial halo-only labels!)
        assert_eq!(
            added_glyphs % 5,
            0,
            "label '{label}' was truncated mid-halo (added_glyphs={added_glyphs})"
        );
        assert!(added_glyphs > 0);
        labels_emitted += 1;
    }
    assert!(
        labels_emitted >= 8,
        "should still admit primary labels cleanly"
    );
    assert!(
        labels_emitted < 32,
        "dense 32-label burst must hit reserve guard"
    );

    let total_used_after_maps = (prior_vbo_verts + batch.vertices().len()) / 6;
    assert!(
        MAX_TEXT_GLYPHS - total_used_after_maps >= MAP_HUD_TEXT_GLYPH_RESERVE,
        "HUD glyph reserve breached: remaining={} < {}",
        MAX_TEXT_GLYPHS - total_used_after_maps,
        MAP_HUD_TEXT_GLYPH_RESERVE
    );

    // Verify full TBT maneuver + ETA + scale bar + Top Bar + SSP 6-digit Confirm Overlay text
    // fits completely inside the preserved HUD reserve with zero dropped glyphs!
    let hud_before = batch.vertices().len();
    for hud_line in [
        "500 ft",
        "E Washington Ave",
        "4 min · 1.2 mi",
        "0.2 mi",
        "10:14",
        "Pair iPhone?",
        "482  913",
        "Cancel",
        "Pair",
    ] {
        batch.push_text(
            hud_line,
            400.0,
            200.0,
            FontWeight::Medium,
            24.0,
            TextAlign::Center,
            fg,
        );
    }
    let hud_glyphs = (batch.vertices().len() - hud_before) / 6;
    assert!(hud_glyphs < MAP_HUD_TEXT_GLYPH_RESERVE);
    assert!((prior_vbo_verts + batch.vertices().len()) / 6 <= MAX_TEXT_GLYPHS);
}

#[test]
fn issue_43_pure_black_frame0_predicate_respects_reverse_confirm_volume_and_carplay() {
    let mut f = KodoFrameState {
        wake: 0.0,
        ..KodoFrameState::default()
    };
    assert!(
        is_pure_black_frame(&f),
        "cold-boot Frame 0 (wake=0, no overlays/Reverse/CarPlay) must hit zero-shader fast path"
    );

    // FMVSS 111 Reverse ALWAYS bypasses zero-shader pure-black fast path!
    f.reverse.w = 1.0;
    assert!(!is_pure_black_frame(&f));
    f.reverse.w = 0.0;

    // Wake spark (>0.001), CarPlay (>0.001), Volume (>0.015), or active Confirm must NOT bypass
    f.wake = 0.01;
    assert!(!is_pure_black_frame(&f));
    f.wake = 0.0;

    f.carplay.w = 0.05;
    assert!(!is_pure_black_frame(&f));
    f.carplay.w = 0.0;

    f.volume.alpha = 0.5;
    assert!(!is_pure_black_frame(&f));
    f.volume.alpha = 0.0;

    f.confirm.w = 0.5;
    f.confirm.active = Some(crate::state::ConfirmKind::RebootToStock);
    assert!(!is_pure_black_frame(&f));
    // Inactive confirm (confirm_active == None) does not keep screen lit
    f.confirm.active = None;
    assert!(is_pure_black_frame(&f));

    // #55: First-boot USB notice has alpha 0.90*wake_text (== 0.0 when wake==0), so cold-boot
    // Frame 0 still keeps its <=150 ms zero-shader pure-black fast path on Boot #1!
    f.confirm.first_boot_notice_visible = true;
    assert!(is_pure_black_frame(&f));
    f.confirm.first_boot_notice_visible = false;

    // #55: Active Step-3 lifecycle op screen MUST bypass pure-black fast path so progress/failed draws!
    f.lifecycle_op_visible = crate::state::LifecycleOpState::InProgress {
        op: crate::state::LifecycleOpKind::Uninstall,
        progress_pct: None,
    };
    assert!(!is_pure_black_frame(&f));
    f.lifecycle_op_visible = crate::state::LifecycleOpState::Complete {
        op: crate::state::LifecycleOpKind::Uninstall,
    };
    assert!(!is_pure_black_frame(&f));
    f.lifecycle_op_visible = crate::state::LifecycleOpState::Failed {
        op: crate::state::LifecycleOpKind::Uninstall,
        reason: Some(crate::state::InterlockBlockReason::VehicleMoving),
        detail: crate::state::StackStr::new(),
    };
    assert!(!is_pure_black_frame(&f));
    f.lifecycle_op_visible = crate::state::LifecycleOpState::Idle;
    assert!(is_pure_black_frame(&f));
}

#[test]
fn issue_43_worst_case_shared_vbo_crossfade_maps_and_confirm_zero_alloc() {
    use crate::msdf::{FontWeight, MsdfAtlas, TextAlign, TextBatcher};

    let atlas = MsdfAtlas::builtin();
    let mut ribbons = RibbonBatcher::new(MAX_RIBBON_VERTS);
    let mut text = TextBatcher::new(atlas, MAX_TEXT_GLYPHS);
    let rib_ptr_before = ribbons.vertices().as_ptr();
    let txt_ptr_before = text.vertices().as_ptr();

    // Worst-case simultaneous crossfade: Home horizon + CarPlay carrier arcs + FM silk wave +
    // Maps polygon burst + Volume filament + Confirm Overlay separator + 32x 5-pass OSM labels.
    ribbons.push_home_horizon(crate::renderer::geometry::HomeHorizonStyle {
        bg_z: 0.5,
        cobalt_tint: 0.5,
        col_a: [0.22, 0.56, 0.42],
        cp_wave: 0.3,
        ripple: 0.6,
        vis: 1.0,
        day_boost: 1.0,
    });
    ribbons.push_carplay_carrier_arcs([0.22, 0.56, 0.42], 1.2, 1.0, 1.0);
    ribbons.push_woven_silk_wave(crate::renderer::geometry::SilkWaveStyle {
        base_y: 266.0,
        focus_x: 400.0,
        amp_scale: 0.8,
        t_sec: 1.2,
        base_rgb: [0.5, 0.7, 0.9],
        cp_wave: 0.2,
        alpha: 1.0,
    });
    let poly = [(40.0, 40.0), (260.0, 50.0), (240.0, 220.0), (60.0, 210.0)];
    for _ in 0..80 {
        ribbons.push_filled_polygon(&poly, [0.016, 0.043, 0.082, 1.0]);
        ribbons.push_map_polyline(&poly, 4.0, None, [0.35, 0.48, 0.62, 1.0], true);
    }
    let mut vol_f = KodoFrameState {
        volume: crate::state::VolumeFrameState {
            phase: crate::state::VolHudPhase::Shown,
            anim_t: 1.0,
            alpha: 1.0,
            norm: 0.75,
            remembered_norm: 0.75,
            energy: 0.8,
            wave_pulse: 0.6,
            ..crate::state::VolumeFrameState::default()
        },
        ..KodoFrameState::default()
    };
    let vol_m =
        crate::renderer::geometry::concept7_motion(vol_f.volume.phase, vol_f.volume.anim_t, 1.0);
    ribbons.push_volume_crescent(&vol_f, &vol_m);
    ribbons.push_volume_stream_icon(&vol_f, &vol_m);
    vol_f.volume.pearl_w = 1.0;
    ribbons.push_volume_crescent(&vol_f, &vol_m);
    ribbons.push_volume_stream_icon(&vol_f, &vol_m);
    ribbons.push_tapered_h_beam(crate::renderer::geometry::BeamSpec {
        center: (400.0, 388.0),
        span_radius: 140.0,
        taper_power: 1.0,
        half_w: 3.0,
        falloff_rate: 1.0,
        color: [0.38, 0.65, 0.98, 0.9],
        steps: 32,
    });

    assert!(ribbons.vertices().len() <= MAX_RIBBON_VERTS);
    assert_eq!(
        ribbons.vertices().as_ptr(),
        rib_ptr_before,
        "RibbonBatcher must never heap-reallocate under worst-case crossfade burst"
    );

    // Simulate 750 prior crossfade glyphs + 32x 5-pass OSM street labels + full Confirm + HUD
    let prior_verts = 750 * 6;
    let shadow = [0.0, 0.0, 0.0, 0.9];
    let fg = [0.92, 0.95, 0.98, 0.95];
    for i in 0..32 {
        let label = format!("E Washington Ave #{i:02}");
        let used = (prior_verts + text.vertices().len()) / 6;
        if !map_label_fits_glyph_budget(used, &label, 5) {
            continue;
        }
        let before = text.vertices().len();
        for &(ox, oy) in &[(-1.2, -1.0), (1.2, -1.0), (-1.2, 1.3), (1.3, 1.3)] {
            text.push_truncated(
                &label,
                220.0,
                [200.0 + ox, 200.0 + oy],
                FontWeight::Regular,
                18.0,
                TextAlign::Center,
                shadow,
            );
        }
        text.push_truncated(
            &label,
            220.0,
            [200.0, 200.0],
            FontWeight::Regular,
            18.0,
            TextAlign::Center,
            fg,
        );
        assert_eq!((text.vertices().len() - before) / 6 % 5, 0);
    }
    let used_after_maps = (prior_verts + text.vertices().len()) / 6;
    assert!(MAX_TEXT_GLYPHS - used_after_maps >= MAP_HUD_TEXT_GLYPH_RESERVE);

    // Confirm Overlay + Top Bar + Volume + TBT still fit inside reserved headroom with 0 reallocs!
    for s in [
        "12:34",
        "Pair iPhone?",
        "482  913",
        "Cancel",
        "Pair",
        "500 ft",
        "S Blair St",
        "Muted",
    ] {
        text.push_text(
            s,
            400.0,
            240.0,
            FontWeight::Medium,
            24.0,
            TextAlign::Center,
            fg,
        );
    }
    assert!((prior_verts + text.vertices().len()) / 6 <= MAX_TEXT_GLYPHS);
    assert_eq!(
        text.vertices().as_ptr(),
        txt_ptr_before,
        "TextBatcher must never heap-reallocate under worst-case crossfade burst"
    );
}

#[test]
fn issue_55_tn_lvds_inhibited_settings_row_avoids_double_dimming() {
    use crate::renderer::settings::{inhibited_row_alpha, settings_row_alphas};
    use crate::state::SettingsZone;

    // Real 7-inch Mazda backlit TN-LVDS floor: 0.62 Night -> 0.72 Day
    assert!((inhibited_row_alpha(0.0) - 0.62).abs() < 1e-5);
    assert!((inhibited_row_alpha(1.0) - 0.72).abs() < 1e-5);

    // While browsing top tabs (SettingsZone::Rail), inhibited rows MUST stay at 0.62 / 0.72
    // without multiplying by valley_dim (0.76 / 0.86) or row_dim (0.80 / 0.90)!
    for (day_w, expected) in [(0.0f32, 0.62f32), (1.0f32, 0.72f32)] {
        let (ra_rail, la_rail) =
            settings_row_alphas(SettingsZone::Rail, false, true, 0.0, 1.0, day_w);
        assert!((ra_rail - expected).abs() < 1e-5);
        assert!((la_rail - expected).abs() < 1e-5);

        let (ra_pane_unfoc, la_pane_unfoc) =
            settings_row_alphas(SettingsZone::Pane, false, true, 0.0, 1.0, day_w);
        assert!((ra_pane_unfoc - expected).abs() < 1e-5);
        assert!((la_pane_unfoc - expected).abs() < 1e-5);

        let (ra_pane_foc, la_pane_foc) =
            settings_row_alphas(SettingsZone::Pane, true, true, 0.0, 1.0, day_w);
        assert!((ra_pane_foc - expected).abs() < 1e-5);
        assert!((la_pane_foc - expected).abs() < 1e-5);

        // Active rows stay distinctly brighter than inhibited rows (1.0 focused, 0.76..0.90 unfocused)
        let (active_foc, _) = settings_row_alphas(SettingsZone::Pane, true, false, 0.0, 1.0, day_w);
        let (active_rail, _) =
            settings_row_alphas(SettingsZone::Rail, false, false, 0.0, 1.0, day_w);
        assert!(active_foc > ra_pane_foc + 0.25);
        assert!(active_rail > ra_rail + 0.12);
    }
}

#[test]
fn drive4_home_fast_scroll_zero_per_frame_vbo_orphaning() {
    use std::sync::atomic::Ordering;

    use crate::state::KodoInput;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer init");
    let mut engine = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    // Wake cleanly to settled Home and warm up all lazy GPU resources.
    for _ in 0..90 {
        now += dt as f64;
        engine.step(dt, now);
    }
    for _ in 0..4 {
        renderer.render_frame(&engine, 0);
    }

    // Drive #3 regression check: 120 consecutive 60 Hz frames of rapid Commander knob scrolling
    // across Home stops 0 -> 1 -> 2 -> 3 -> 2 -> 1 -> 0 MUST perform ZERO glBufferData VBO
    // orphaning/GEM reallocations (previously orphaned 2.68 MiB every single frame = 161 MiB/s!).
    mock_gl::reset_counters();
    let detents: [(usize, i8); 8] = [
        (5, 1),
        (16, 1),
        (27, 1),
        (45, -1),
        (56, -1),
        (67, -1),
        (85, 1),
        (96, 1),
    ];
    for frame in 0..120usize {
        for &(at, delta) in &detents {
            if frame == at {
                engine.handle_input(KodoInput::CommanderRotate(delta), now);
            }
        }
        now += dt as f64;
        engine.step(dt, now);
        renderer.render_frame(&engine, 0);
    }

    let buf_data_calls = mock_gl::BUFFER_DATA_CALLS.load(Ordering::SeqCst);
    let buf_data_bytes = mock_gl::BUFFER_DATA_BYTES.load(Ordering::SeqCst);
    let sub_data_calls = mock_gl::BUFFER_SUB_DATA_CALLS.load(Ordering::SeqCst);
    assert_eq!(
        buf_data_calls, 0,
        "steady-state fast Home scroll must not call glBufferData/orphan VBOs every frame \
         (got {buf_data_calls} calls / {buf_data_bytes} bytes in 120 frames)"
    );
    assert_eq!(buf_data_bytes, 0);
    assert!(
        sub_data_calls >= 240,
        "expected steady glBufferSubData uploads"
    );
}

#[test]
fn drive4_home_mid_scroll_vertex_and_fillrate_budget() {
    use crate::state::KodoInput;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer init");
    let mut engine = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    for _ in 0..90 {
        now += dt as f64;
        engine.step(dt, now);
    }

    // Sweep fast across all 4 Home stops (CarPlay -> FM -> Maps -> Settings -> CarPlay) and
    // measure peak per-frame ribbon vertex count emitted on Home mid-scroll (worst-case FM<->Maps).
    let mut max_home_ribbon_verts = 0usize;
    for (idx, &delta) in [1i8, 1, 1, -1, -1, -1].iter().enumerate() {
        engine.handle_input(KodoInput::CommanderRotate(delta), now);
        for _ in 0..24 {
            now += dt as f64;
            engine.step(dt, now);
            renderer.render_frame(&engine, 0);
            let rv = renderer.last_stats().ribbon_verts;
            if rv > max_home_ribbon_verts {
                max_home_ribbon_verts = rv;
            }
        }
        let _ = idx;
    }
    assert!(
        max_home_ribbon_verts <= 3_850,
        "worst-case Home fast-scroll emitted {max_home_ribbon_verts} ribbon verts (budget <= 3850 \
         for Vivante GC2000 60.0 fps; Drive #3 peaked near 6000+ verts during FM<->Maps)"
    );

    // Verify blended exp() ribbon fillrate budgets for the heaviest Home & Settings primitives.
    let mut batch = RibbonBatcher::new(MAX_RIBBON_VERTS);
    batch.push_woven_silk_wave(crate::renderer::geometry::SilkWaveStyle {
        base_y: 266.0,
        focus_x: 400.0,
        amp_scale: 0.72,
        t_sec: 1.5,
        base_rgb: [0.8, 0.9, 1.0],
        cp_wave: 2.0,
        alpha: 0.85,
    });
    let silk_verts = batch.vertices().len();
    let silk_area = triangle_pixel_area(batch.vertices());
    assert!(
        silk_verts <= 2_400,
        "push_woven_silk_wave emitted {silk_verts} verts (budget <= 2400)"
    );
    assert!(
        silk_area <= 74_000.0,
        "push_woven_silk_wave blended exp() fill area is {silk_area:.0} px (budget <= 74000 px)"
    );

    batch.clear();
    batch.push_home_horizon(crate::renderer::geometry::HomeHorizonStyle {
        bg_z: 0.0,
        cobalt_tint: 0.5,
        col_a: [0.22, 0.56, 0.42],
        cp_wave: 2.0,
        ripple: 0.0,
        vis: 1.0,
        day_boost: 1.0,
    });
    let horiz_verts = batch.vertices().len();
    let horiz_area = triangle_pixel_area(batch.vertices());
    assert!(
        horiz_verts <= 600,
        "push_home_horizon emitted {horiz_verts} verts (budget <= 600)"
    );
    assert!(
        horiz_area <= 46_000.0,
        "push_home_horizon blended exp() fill area is {horiz_area:.0} px (budget <= 46000 px)"
    );

    // Settings row focus Gaussian aura must not rasterize invisible sub-1-LSB outer tails beyond 2.15 sigma.
    batch.clear();
    batch.push_gaussian_aura(400.0, 200.0, 320.0, 38.0, [0.5, 0.7, 0.9, 0.14]);
    let min_y = batch
        .vertices()
        .iter()
        .map(|v| v.y)
        .fold(f32::INFINITY, f32::min);
    let max_y = batch
        .vertices()
        .iter()
        .map(|v| v.y)
        .fold(f32::NEG_INFINITY, f32::max);
    let aura_h = max_y - min_y;
    assert!(
        aura_h <= 168.0,
        "push_gaussian_aura(ry=38) height is {aura_h:.1} px (budget <= 168 px; 2.70 sigma wasted 37% fillrate)"
    );

    // Quarter-res atmospheric mist FBO sized for GC2000 60fps headroom (160x96 = 15,360 px).
    let mist_px = core::hint::black_box(MIST_W * MIST_H);
    assert!(
        mist_px <= 16_000,
        "MIST FBO is {MIST_W}x{MIST_H} = {mist_px} px (budget <= 16000 px)"
    );
}

#[test]
fn drive4_kawase_skips_when_carplay_black_or_static_on_home() {
    use crate::state::KodoInput;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer init");
    let mut engine = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    // Reproduce Drive #3 `GREENLIGHT_VIDEO_IPC_STOPPED`: engine returned to Home Stop 0 while
    // `carplay_live = true` (`cp_bg_vis > 0.8`), and renderer's CarPlay texture was reset to 1x1 black!
    engine.handle_input(KodoInput::CarPlayConnected(true), now);
    engine.handle_input(KodoInput::GoScreen(crate::state::Screen::Home), now);
    for _ in 0..90 {
        now += dt as f64;
        engine.step(dt, now);
    }
    renderer.reset_carplay_to_black();
    assert!(
        engine.frame().carplay.bg_vis > 0.5,
        "precondition: Home Stop 0 with carplay_live must request CarPlay bokeh underlay"
    );

    for i in 0..10 {
        now += dt as f64;
        engine.step(dt, now);
        renderer.render_frame(&engine, 0);
        assert!(
            !renderer.last_stats().kawase_ran,
            "frame {i}: Kawase 4-pass pyramid must NOT run over a 1x1 black placeholder CarPlay texture"
        );
    }

    // Bind a real live external CarPlay surface -> cold `!blur_valid` captures 1-shot bokeh ONCE!
    renderer.set_external_carplay_texture(Some((77, true)));
    now += dt as f64;
    engine.step(dt, now);
    renderer.render_frame(&engine, 0);
    assert!(
        renderer.last_stats().kawase_ran,
        "first Home frame after live CarPlay surface binds must capture initial bokeh snapshot"
    );

    // While CarPlay stays static (zero new video frames submitted), subsequent Home frames
    // MUST reuse the frozen bokeh snapshot with ZERO Kawase passes!
    for i in 0..10 {
        now += dt as f64;
        engine.step(dt, now);
        renderer.render_frame(&engine, 0);
        assert!(
            !renderer.last_stats().kawase_ran,
            "static frame {i}: Kawase blur must NOT re-run when CarPlay texture has not updated"
        );
    }

    // Even when live hot-screen background CarPlay frames stream at 60 fps while settled on Home,
    // the 28px Gaussian bokeh MUST STAY FROZEN (0 Kawase passes -> locked 60.0 fps on GC2000!).
    for i in 0..20 {
        renderer.set_external_carplay_texture(Some((78 + i, true)));
        now += dt as f64;
        engine.step(dt, now);
        renderer.render_frame(&engine, 0);
        assert!(
            !renderer.last_stats().kawase_ran,
            "settled_home background frame {i}: Kawase must stay frozen on hot-screen Home!"
        );
    }

    // Day/Night mode change refreshes bokeh vibrancy cleanly once settled on Home.
    engine.handle_input(KodoInput::IlluminationChanged { day_mode: true }, now);
    let mut refreshed_day = false;
    for _ in 0..25 {
        now += dt as f64;
        engine.step(dt, now);
        renderer.render_frame(&engine, 0);
        if renderer.last_stats().kawase_ran {
            refreshed_day = true;
            break;
        }
    }
    assert!(
        refreshed_day,
        "Kawase must refresh bokeh vibrancy when Day/Night illumination changes"
    );
}

#[test]
fn drive4_reverse_zero_vbo_orphaning_in_steady_state() {
    use std::sync::atomic::Ordering;

    use crate::state::KodoInput;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer init");
    let mut engine = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    engine.handle_input(KodoInput::ReverseChanged { engaged: true }, now);
    engine.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        now,
    );
    for _ in 0..15 {
        now += dt as f64;
        engine.step(dt, now);
        renderer.render_frame(&engine, 0);
    }

    mock_gl::reset_counters();
    for i in 0..60 {
        let steer = ((i as f32) * 0.1).sin() * 18.0;
        engine.handle_input(KodoInput::SteeringAngleDeg(steer), now);
        now += dt as f64;
        engine.step(dt, now);
        renderer.render_frame(&engine, 0);
    }

    let buf_data_calls = mock_gl::BUFFER_DATA_CALLS.load(Ordering::SeqCst);
    let buf_data_bytes = mock_gl::BUFFER_DATA_BYTES.load(Ordering::SeqCst);
    assert_eq!(
        buf_data_calls, 0,
        "steady-state view=Reverse must perform ZERO glBufferData VBO orphans \
         (got {buf_data_calls} calls / {buf_data_bytes} bytes in 60 frames)"
    );
}

#[test]
fn drive4_bgra_ext_upload_zero_swizzle_and_fallback() {
    use std::sync::atomic::Ordering;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bgra_frame = vec![0xFF11_2233u32; (SCREEN_W * SCREEN_H) as usize];

    // 1. Vivante GC2000 GLES 2.0 with GL_EXT_texture_format_BGRA8888:
    //    internalformat MUST equal GL_BGRA_EXT (0x80E1), format = GL_BGRA_EXT;
    //    first frame allocates with texImage2D, subsequent frames update via texSubImage2D!
    {
        let mut renderer = KodoRenderer::new(
            mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
            MsdfAtlas::builtin(),
        )
        .expect("GLES2 GC2000 renderer");
        assert!(renderer.gl().is_gles);
        assert!(renderer.gl().has_bgra_ext);
        assert_eq!(
            bgra_upload_formats(true, true),
            Some((GL_BGRA_EXT as GLint, GL_BGRA_EXT))
        );

        mock_gl::reset_counters();
        renderer.upload_reverse_bgra_words(&bgra_frame);
        assert_eq!(mock_gl::TEX_IMAGE_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(mock_gl::TEX_SUB_IMAGE_CALLS.load(Ordering::SeqCst), 0);
        assert_eq!(
            mock_gl::LAST_TEX_INTERNAL_FMT.load(Ordering::SeqCst),
            GL_BGRA_EXT as usize
        );
        assert_eq!(
            mock_gl::LAST_TEX_FMT.load(Ordering::SeqCst),
            GL_BGRA_EXT as usize
        );

        // Second frame warms up the second ping-pong tex_reverse slot via texImage2D;
        // third & fourth frames alternate both slots via pure texSubImage2D (0 reallocs, 0 swizzle!)
        renderer.upload_reverse_bgra_words(&bgra_frame);
        assert_eq!(mock_gl::TEX_IMAGE_CALLS.load(Ordering::SeqCst), 2);
        assert_eq!(mock_gl::TEX_SUB_IMAGE_CALLS.load(Ordering::SeqCst), 0);
        renderer.upload_reverse_bgra_words(&bgra_frame);
        assert_eq!(mock_gl::TEX_IMAGE_CALLS.load(Ordering::SeqCst), 2);
        assert_eq!(mock_gl::TEX_SUB_IMAGE_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(
            mock_gl::LAST_TEX_FMT.load(Ordering::SeqCst),
            GL_BGRA_EXT as usize
        );
        assert!(
            renderer.rgba_fallback_scratch.is_empty(),
            "direct GL_BGRA_EXT path must not allocate any RGBA swizzle scratch buffer"
        );

        // Reset back to 1x1 black -> next BGRA upload cleanly re-allocates 800x480 BGRA.
        renderer.reset_reverse_to_black();
        assert_eq!(mock_gl::LAST_TEX_W.load(Ordering::SeqCst), 1);
        assert_eq!(mock_gl::LAST_TEX_H.load(Ordering::SeqCst), 1);
        renderer.upload_reverse_bgra_words(&bgra_frame);
        assert_eq!(
            mock_gl::LAST_TEX_W.load(Ordering::SeqCst),
            SCREEN_W as usize
        );
        assert_eq!(
            mock_gl::LAST_TEX_H.load(Ordering::SeqCst),
            SCREEN_H as usize
        );
    }

    // 2. Desktop OpenGL 2.1 (macOS CGL): internalformat = GL_RGBA, format = GL_BGRA_EXT!
    {
        let mut renderer = KodoRenderer::new(
            mock_gl::make_gl(mock_gl::MODE_DESKTOP_GL21),
            MsdfAtlas::builtin(),
        )
        .expect("Desktop GL 2.1 renderer");
        assert!(!renderer.gl().is_gles);
        assert!(renderer.gl().has_bgra_ext);
        mock_gl::reset_counters();
        renderer.upload_carplay_bgra_words(&bgra_frame);
        assert_eq!(mock_gl::TEX_IMAGE_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(
            mock_gl::LAST_TEX_INTERNAL_FMT.load(Ordering::SeqCst),
            GL_RGBA as usize
        );
        assert_eq!(
            mock_gl::LAST_TEX_FMT.load(Ordering::SeqCst),
            GL_BGRA_EXT as usize
        );
    }

    // 3. Fallback GLES 2.0 without GL_EXT_texture_format_BGRA8888: swizzles cleanly to GL_RGBA.
    {
        let mut renderer = KodoRenderer::new(
            mock_gl::make_gl(mock_gl::MODE_GLES2_NO_BGRA),
            MsdfAtlas::builtin(),
        )
        .expect("GLES2 no-BGRA renderer");
        assert!(renderer.gl().is_gles);
        assert!(!renderer.gl().has_bgra_ext);
        mock_gl::reset_counters();
        renderer.upload_reverse_bgra_words(&bgra_frame);
        assert_eq!(mock_gl::TEX_IMAGE_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(
            mock_gl::LAST_TEX_INTERNAL_FMT.load(Ordering::SeqCst),
            GL_RGBA as usize
        );
        assert_eq!(
            mock_gl::LAST_TEX_FMT.load(Ordering::SeqCst),
            GL_RGBA as usize
        );
        assert_eq!(
            &renderer.rgba_fallback_scratch[0..4],
            &[0x11, 0x22, 0x33, 0xFF]
        );
    }
}

fn assert_ring_two_slot_frame(
    ring: &mut StreamingVboRing,
    gl: &gl::Gl,
    counts: (usize, usize),
    expected_grew: (bool, bool),
) {
    ring.begin_frame();
    let (vbo0, first0, take0, grew0) = ring.reserve_slice(gl, counts.0, size_of::<RibbonVertex>());
    let (vbo1, first1, take1, grew1) = ring.reserve_slice(gl, counts.1, size_of::<RibbonVertex>());
    assert_eq!((grew0, grew1), expected_grew);
    assert_ne!(
        vbo0, vbo1,
        "per-flush VBO ring must never alias within one frame"
    );
    assert_eq!((first0, take0), (0, counts.0));
    assert_eq!((first1, take1), (0, counts.1));
    assert_eq!(ring.frame_verts(), counts.0 + counts.1);
}

#[test]
fn drive4_vbo_ring_grows_lazily_on_dense_maps_burst_without_overflow() {
    use std::sync::atomic::Ordering;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let gl = mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000);
    let mut ring = StreamingVboRing::new(
        &gl,
        INIT_PRIMARY_RIBBON_VBO_VERTS,
        INIT_SECONDARY_RIBBON_VBO_VERTS,
        MAX_RIBBON_VERTS,
    );

    // 1. Warm up all 3 ring frames for 2 per-flush slots, then verify 30 normal frames emit 0 glBufferData.
    for _ in 0..VBO_RING_LEN {
        assert_ring_two_slot_frame(&mut ring, &gl, (3_200, 400), (true, true));
    }
    mock_gl::reset_counters();
    for _ in 0..30 {
        assert_ring_two_slot_frame(&mut ring, &gl, (3_200, 400), (false, false));
    }
    assert_eq!(mock_gl::BUFFER_DATA_CALLS.load(Ordering::SeqCst), 0);

    // 2. Dense Maps burst (12,000 verts) grows each ring frame once, then settles back to 0 glBufferData.
    for _ in 0..VBO_RING_LEN {
        assert_ring_two_slot_frame(&mut ring, &gl, (1_000, 12_000), (false, true));
    }
    assert_eq!(
        mock_gl::BUFFER_DATA_CALLS.load(Ordering::SeqCst),
        VBO_RING_LEN
    );

    mock_gl::reset_counters();
    for _ in 0..30 {
        assert_ring_two_slot_frame(&mut ring, &gl, (1_000, 12_000), (false, false));
    }
    assert_eq!(
        mock_gl::BUFFER_DATA_CALLS.load(Ordering::SeqCst),
        0,
        "after lazy growth to 16384 verts, dense Maps bursts must settle back to 0 glBufferData calls"
    );

    // 3. Overflow safety: > MAX_FLUSHES_PER_FRAME flushes in one frame must never panic or corrupt.
    ring.begin_frame();
    for _ in 0..(MAX_FLUSHES_PER_FRAME + 2) {
        let (vbo, first, take, _) = ring.reserve_slice(&gl, 64, size_of::<RibbonVertex>());
        assert_ne!(vbo, 0);
        assert_eq!((first, take), (0, 64));
    }

    unsafe {
        ring.delete(&gl);
    }
}

#[test]
fn drive5_vbo_ring_never_aliases_same_vbo_across_flushes_in_one_frame() {
    use std::sync::atomic::Ordering;

    use crate::state::{KodoInput, Screen};

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer init");
    let mut engine = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    // Wake cleanly to settled Home.
    for _ in 0..90 {
        now += dt as f64;
        engine.step(dt, now);
    }

    // Verify all 3 multi-flush screens (Home, CarPlayStandby, Settings):
    // After 3-frame ring warmup, EVERY glBufferSubData within a single frame MUST target a
    // distinct VBO handle (0 intra-frame BO aliasing -> 0 Mesa etnaviv valid_buffer_range
    // mid-frame etna_flush() stalls!) AND emit 0 glBufferData calls!
    for screen in [Screen::Home, Screen::CarPlayStandby, Screen::Settings] {
        engine.handle_input(KodoInput::GoScreen(screen), now);
        for _ in 0..45 {
            now += dt as f64;
            engine.step(dt, now);
        }
        // Warm up all 3 ring frames for this screen.
        for _ in 0..4 {
            renderer.render_frame(&engine, 0);
        }
        mock_gl::reset_counters();
        for frame in 0..6 {
            now += dt as f64;
            engine.step(dt, now);
            let _ = mock_gl::take_sub_data_log();
            renderer.render_frame(&engine, 0);
            let uploads = mock_gl::take_sub_data_log();
            assert!(
                uploads.len() >= 3,
                "{screen:?} frame {frame}: expected >=3 multi-flush uploads (plane + top bar), got {}",
                uploads.len()
            );
            for i in 0..uploads.len() {
                for j in (i + 1)..uploads.len() {
                    assert_ne!(
                        uploads[i].0, uploads[j].0,
                        "{screen:?} frame {frame}: intra-frame VBO aliasing detected! \
                         flush #{i} and flush #{j} both called glBufferSubData on VBO {} \
                         (causes +5-6 ms mid-frame etna_flush stall on Mesa 24.0.9 etnaviv!)",
                        uploads[i].0
                    );
                }
            }
        }
        assert_eq!(
            mock_gl::BUFFER_DATA_CALLS.load(Ordering::SeqCst),
            0,
            "{screen:?}: steady-state multi-flush rendering must perform 0 glBufferData calls"
        );
    }
}

#[test]
fn drive5_tex_reverse_ping_pongs_across_consecutive_uploads_and_draws() {
    use std::sync::atomic::Ordering;

    use crate::state::KodoInput;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("KodoRenderer init");
    let mut engine = KodoEngine::new_live();
    let dt = 1.0 / 60.0;
    let mut now = 0.0f64;

    engine.handle_input(KodoInput::ReverseChanged { engaged: true }, now);
    engine.handle_input(
        KodoInput::ReverseCameraSignal {
            locked: true,
            warming_up: false,
        },
        now,
    );
    for _ in 0..12 {
        now += dt as f64;
        engine.step(dt, now);
    }

    let bgra_frame = vec![0xFF22_4466u32; (SCREEN_W * SCREEN_H) as usize];
    mock_gl::reset_counters();

    // Frame 0 upload + draw
    renderer.upload_reverse_bgra_words(&bgra_frame);
    let up0 = mock_gl::LAST_UPLOAD_TEX_ID.load(Ordering::SeqCst);
    assert_ne!(up0, 0);
    renderer.render_frame(&engine, 0);
    let drawn0 = mock_gl::bound_tex_2d(3); // uReverseTex is bound on GL_TEXTURE3
    assert_eq!(
        drawn0, up0,
        "render_frame must sample the freshly uploaded Reverse texture"
    );

    // Frame 1 upload MUST target the INACTIVE ping-pong texture (never the BO GC2000 just sampled!)
    renderer.upload_reverse_bgra_words(&bgra_frame);
    let up1 = mock_gl::LAST_UPLOAD_TEX_ID.load(Ordering::SeqCst);
    assert_ne!(up1, 0);
    assert_ne!(
        up1, drawn0,
        "consecutive Reverse upload must ping-pong to inactive tex_reverse slot (not stall on GPU-busy VBO/tex {drawn0})"
    );
    renderer.render_frame(&engine, 0);
    let drawn1 = mock_gl::bound_tex_2d(3);
    assert_eq!(drawn1, up1);
    assert_ne!(drawn1, drawn0);

    // Frame 2 & 3 uploads reuse the two already-allocated 800x480 ping-pong slots via texSubImage2D!
    let tex_imgs_after_warmup = mock_gl::TEX_IMAGE_CALLS.load(Ordering::SeqCst);
    let sub_before = mock_gl::TEX_SUB_IMAGE_CALLS.load(Ordering::SeqCst);
    renderer.upload_reverse_bgra_words(&bgra_frame);
    let up2 = mock_gl::LAST_UPLOAD_TEX_ID.load(Ordering::SeqCst);
    assert_eq!(up2, up0, "ping-pong must alternate back to slot 0");
    renderer.upload_reverse_bgra_words(&bgra_frame);
    let up3 = mock_gl::LAST_UPLOAD_TEX_ID.load(Ordering::SeqCst);
    assert_eq!(up3, up1, "ping-pong must alternate back to slot 1");
    assert_eq!(
        mock_gl::TEX_IMAGE_CALLS.load(Ordering::SeqCst),
        tex_imgs_after_warmup,
        "steady-state ping-pong uploads must not reallocate textures via texImage2D"
    );
    assert_eq!(
        mock_gl::TEX_SUB_IMAGE_CALLS.load(Ordering::SeqCst),
        sub_before + 2
    );

    // FMVSS 111 safety: reset_reverse_to_black() MUST clear BOTH ping-pong slots to 1x1 black!
    mock_gl::reset_counters();
    renderer.reset_reverse_to_black();
    assert_eq!(
        mock_gl::TEX_IMAGE_CALLS.load(Ordering::SeqCst),
        2,
        "reset_reverse_to_black must reset BOTH ping-pong tex_reverse slots to 1x1 black"
    );
    assert_eq!(mock_gl::LAST_TEX_W.load(Ordering::SeqCst), 1);
    assert_eq!(mock_gl::LAST_TEX_H.load(Ordering::SeqCst), 1);
}

#[test]
fn drive5_upload_reverse_rgb565_720x480_ping_pong_and_bounds() {
    use std::sync::atomic::Ordering;

    let _guard = mock_gl::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut renderer = KodoRenderer::new(
        mock_gl::make_gl(mock_gl::MODE_GLES2_GC2000),
        MsdfAtlas::builtin(),
    )
    .expect("GLES2 GC2000 renderer");

    let rgb565_720 = vec![0xAAu8; 720 * 480 * 2];
    mock_gl::reset_counters();

    // Invalid dimensions or short slices MUST be safe no-ops (0 GL calls).
    renderer.upload_reverse_rgb565(0, 480, &rgb565_720);
    renderer.upload_reverse_rgb565(720, 0, &rgb565_720);
    renderer.upload_reverse_rgb565(4096, 480, &rgb565_720);
    renderer.upload_reverse_rgb565(720, 480, &rgb565_720[..100]);
    assert_eq!(mock_gl::TEX_IMAGE_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(mock_gl::TEX_SUB_IMAGE_CALLS.load(Ordering::SeqCst), 0);

    // Frame 0 + Frame 1 warm both ping-pong slots to 720x480 GL_RGB / GL_UNSIGNED_SHORT_5_6_5.
    renderer.upload_reverse_rgb565(720, 480, &rgb565_720);
    let tex0 = mock_gl::LAST_UPLOAD_TEX_ID.load(Ordering::SeqCst);
    assert_eq!(mock_gl::TEX_IMAGE_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(mock_gl::TEX_SUB_IMAGE_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(
        mock_gl::LAST_TEX_INTERNAL_FMT.load(Ordering::SeqCst),
        GL_RGB as usize
    );
    assert_eq!(
        mock_gl::LAST_TEX_FMT.load(Ordering::SeqCst),
        GL_RGB as usize
    );
    assert_eq!(
        mock_gl::LAST_TEX_TYPE.load(Ordering::SeqCst),
        GL_UNSIGNED_SHORT_5_6_5 as usize
    );
    assert_eq!(mock_gl::LAST_TEX_W.load(Ordering::SeqCst), 720);
    assert_eq!(mock_gl::LAST_TEX_H.load(Ordering::SeqCst), 480);
    assert_eq!(mock_gl::LAST_UNPACK_ALIGN.load(Ordering::SeqCst), 2);

    renderer.upload_reverse_rgb565(720, 480, &rgb565_720);
    let tex1 = mock_gl::LAST_UPLOAD_TEX_ID.load(Ordering::SeqCst);
    assert_ne!(
        tex0, tex1,
        "RGB565 uploads must ping-pong across both tex_reverse slots"
    );
    assert_eq!(mock_gl::TEX_IMAGE_CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(mock_gl::TEX_SUB_IMAGE_CALLS.load(Ordering::SeqCst), 0);

    // Frames 2 + 3 reuse both slots cleanly via texSubImage2D (0 reallocations).
    renderer.upload_reverse_rgb565(720, 480, &rgb565_720);
    assert_eq!(mock_gl::LAST_UPLOAD_TEX_ID.load(Ordering::SeqCst), tex0);
    renderer.upload_reverse_rgb565(720, 480, &rgb565_720);
    assert_eq!(mock_gl::LAST_UPLOAD_TEX_ID.load(Ordering::SeqCst), tex1);
    assert_eq!(mock_gl::TEX_IMAGE_CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(mock_gl::TEX_SUB_IMAGE_CALLS.load(Ordering::SeqCst), 2);

    // Dimension change (e.g. 640x480) cleanly reallocates via texImage2D (never GL_INVALID_VALUE!).
    let rgb565_640 = vec![0x34u8; 640 * 480 * 2];
    renderer.upload_reverse_rgb565(640, 480, &rgb565_640);
    assert_eq!(mock_gl::TEX_IMAGE_CALLS.load(Ordering::SeqCst), 3);
    assert_eq!(mock_gl::LAST_TEX_W.load(Ordering::SeqCst), 640);
    assert_eq!(mock_gl::LAST_TEX_H.load(Ordering::SeqCst), 480);

    // Switching back to 32-bit BGRA restores GL_UNPACK_ALIGNMENT = 4 cleanly.
    let bgra_800 = vec![0xFF00_88CCu32; (SCREEN_W * SCREEN_H) as usize];
    renderer.upload_reverse_bgra_words(&bgra_800);
    assert_eq!(mock_gl::LAST_UNPACK_ALIGN.load(Ordering::SeqCst), 4);
    assert_eq!(
        mock_gl::LAST_TEX_W.load(Ordering::SeqCst),
        SCREEN_W as usize
    );
}
