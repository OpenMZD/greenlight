use super::*;

const ALL_WEIGHTS: [FontWeight; 3] = [
    FontWeight::Regular,
    FontWeight::Medium,
    FontWeight::Semibold,
];

const KODO_REQUIRED_SYMBOLS: [char; 11] = ['‹', '›', '—', '…', '↱', '⏮', '⏸', '⏭', '◎', '⌂', '⏻'];

#[test]
fn atlas_dimensions_rgb_buffer_and_multichannel_signal() {
    let atlas = MsdfAtlas::builtin();
    assert!(atlas.width.is_power_of_two());
    assert!(atlas.height.is_power_of_two());
    let expected_len = (atlas.width as usize) * (atlas.height as usize) * 3;
    assert_eq!(atlas.rgb_pixels.len(), expected_len);
    assert!(
        atlas.rgb_pixels.len() <= 1_600_000,
        "atlas must stay <= ~1.5 MB for Vivante GC2000 (got {} bytes)",
        atlas.rgb_pixels.len()
    );
    assert!(atlas.px_range >= 2.0);
    assert!(atlas.glyph_px >= 24.0);
    assert!(atlas.cap_height > 0.5 && atlas.cap_height < 1.0);
    assert!(atlas.ascender > atlas.cap_height);
    assert!(atlas.descender < 0.0);

    // Verify genuine 3-channel MSDF (R, G, B diverge around sharp corners!)
    let mut diverged_texels = 0usize;
    let (rgb_chunks, rem) = atlas.rgb_pixels.as_chunks::<3>();
    assert!(rem.is_empty());
    for px in rgb_chunks {
        if px[0] != px[1] || px[1] != px[2] {
            diverged_texels += 1;
        }
    }
    assert!(
        diverged_texels > 10_000,
        "expected substantial multi-channel RGB divergence across MSDF corners (got {diverged_texels})"
    );
}

#[test]
fn glyph_table_strictly_sorted_and_uvs_valid() {
    let atlas = MsdfAtlas::builtin();
    assert!(!atlas.glyphs.is_empty());

    for win in atlas.glyphs.windows(2) {
        let k0 = (win[0].weight, win[0].codepoint);
        let k1 = (win[1].weight, win[1].codepoint);
        assert!(
            k0 < k1,
            "glyph table not strictly sorted at {k0:?} vs {k1:?}"
        );
    }

    for g in atlas.glyphs {
        assert!(g.weight <= FontWeight::Semibold as u8);
        assert!(g.advance >= 0.0 && g.advance.is_finite());
        assert!(g.uv_left >= 0.0 && g.uv_left <= 1.0);
        assert!(g.uv_right >= 0.0 && g.uv_right <= 1.0);
        assert!(g.uv_top >= 0.0 && g.uv_top <= 1.0);
        assert!(g.uv_bottom >= 0.0 && g.uv_bottom <= 1.0);
        assert!(g.uv_right >= g.uv_left);
        assert!(g.uv_bottom >= g.uv_top);
    }
}

#[test]
fn ascii_latin1_and_kodo_symbols_present_across_all_weights() {
    let atlas = MsdfAtlas::builtin();

    for weight in ALL_WEIGHTS {
        // Printable ASCII (0x20..=0x7E)
        for cp in 0x20u32..=0x7Eu32 {
            let ch = char::from_u32(cp).unwrap();
            let g = atlas
                .lookup_exact(weight, ch)
                .unwrap_or_else(|| panic!("missing ASCII U+{cp:04X} for {weight:?}"));
            assert!(g.advance > 0.0);
            if cp != 0x20 {
                assert!(
                    g.uv_right > g.uv_left && g.uv_bottom > g.uv_top,
                    "ASCII U+{cp:04X} ({weight:?}) has empty UV box"
                );
            }
        }

        // Latin-1 Supplement (0xA0..=0xFF, incl. deg °, middot ·, plus-minus ±)
        for cp in 0xA0u32..=0xFFu32 {
            let ch = char::from_u32(cp).unwrap();
            let g = atlas
                .lookup_exact(weight, ch)
                .unwrap_or_else(|| panic!("missing Latin-1 U+{cp:04X} for {weight:?}"));
            if cp != 0xA0 && cp != 0xAD {
                assert!(
                    g.uv_right > g.uv_left && g.uv_bottom > g.uv_top,
                    "Latin-1 U+{cp:04X} ({weight:?}) has empty UV box"
                );
            }
        }

        // Required Kodo UI symbols
        for ch in KODO_REQUIRED_SYMBOLS {
            let g = atlas.lookup_exact(weight, ch).unwrap_or_else(|| {
                panic!(
                    "missing Kodo symbol '{ch}' (U+{:04X}) for {weight:?}",
                    ch as u32
                )
            });
            assert!(g.advance > 0.0);
            assert!(
                g.uv_right > g.uv_left && g.uv_bottom > g.uv_top,
                "Kodo symbol '{ch}' ({weight:?}) has empty UV box"
            );
        }

        // Clean fallback glyph U+FFFD
        let fb = atlas
            .lookup_exact(weight, '\u{FFFD}')
            .expect("missing U+FFFD fallback glyph");
        assert!(fb.advance > 0.0);
        assert!(fb.uv_right > fb.uv_left && fb.uv_bottom > fb.uv_top);
    }
}

#[test]
fn tabular_digits_have_uniform_advance_per_weight() {
    let atlas = MsdfAtlas::builtin();
    let batcher = TextBatcher::new(atlas, 64);

    for weight in ALL_WEIGHTS {
        let adv0 = atlas.lookup_exact(weight, '0').unwrap().advance;
        assert!(adv0 > 0.4 && adv0 < 0.9);
        for d in '1'..='9' {
            let adv = atlas.lookup_exact(weight, d).unwrap().advance;
            assert!(
                (adv - adv0).abs() < 1e-6,
                "digit '{d}' ({weight:?}) advance {adv} != '0' advance {adv0}"
            );
        }

        // Real automotive telemetry strings must have zero horizontal jitter
        let w_a = batcher.measure_width("91.5 MHz", weight, 68.0);
        let w_b = batcher.measure_width("11.1 MHz", weight, 68.0);
        let w_c = batcher.measure_width("88.7 MHz", weight, 68.0);
        assert!((w_a - w_b).abs() < 1e-3);
        assert!((w_a - w_c).abs() < 1e-3);
    }

    // Verify distinct optical progression across weights (Regular < Medium < Semibold)
    let r0 = atlas
        .lookup_exact(FontWeight::Regular, '0')
        .unwrap()
        .advance;
    let m0 = atlas.lookup_exact(FontWeight::Medium, '0').unwrap().advance;
    let s0 = atlas
        .lookup_exact(FontWeight::Semibold, '0')
        .unwrap()
        .advance;
    assert!(r0 < m0 && m0 < s0);
}

#[test]
fn fallback_glyph_handles_unknown_codepoints_safely() {
    let atlas = MsdfAtlas::builtin();
    let mut batcher = TextBatcher::new(atlas, 32);

    // Missing visible codepoints fall back cleanly to U+FFFD (never crash or vanish silently)
    for unknown in ['🚗', 'Ж', '中', '∑'] {
        let g = atlas
            .lookup(FontWeight::Medium, unknown)
            .expect("unknown visible char must resolve to fallback glyph");
        assert_eq!(g.codepoint, FALLBACK_CODEPOINT);
        assert_eq!(g.weight, FontWeight::Medium as u8);
        assert!(g.uv_right > g.uv_left && g.uv_bottom > g.uv_top);
    }

    // Control chars do not produce tofu boxes
    assert!(atlas.lookup(FontWeight::Regular, '\n').is_none());
    assert!(atlas.lookup(FontWeight::Regular, '\0').is_none());

    batcher.push_text(
        "A🚗B",
        0.0,
        100.0,
        FontWeight::Medium,
        24.0,
        TextAlign::Left,
        [1.0, 1.0, 1.0, 1.0],
    );
    // 3 visible glyphs ('A', fallback, 'B') => 18 vertices
    assert_eq!(batcher.vertices().len(), 18);
}

#[test]
fn shaders_are_strict_glsl_es_100_without_derivatives() {
    for (name, src) in [("vert", MSDF_VERT_SRC), ("frag", MSDF_FRAG_SRC)] {
        assert!(
            !src.contains("OES_standard_derivatives"),
            "{name} shader must not require OES_standard_derivatives"
        );
        assert!(
            !src.contains("fwidth"),
            "{name} shader must not call fwidth()"
        );
        assert!(!src.contains("dFdx"), "{name} shader must not call dFdx()");
        assert!(!src.contains("dFdy"), "{name} shader must not call dFdy()");
        assert!(
            !src.contains("#version 300"),
            "{name} shader must be GLSL ES 1.00"
        );
    }
    assert!(MSDF_VERT_SRC.contains("uMVP"));
    assert!(MSDF_FRAG_SRC.contains("median3"));
    assert!(MSDF_FRAG_SRC.contains("texture2D"));
}

#[test]
fn zero_alloc_batcher_never_reallocates_even_on_overflow() {
    let atlas = MsdfAtlas::builtin();
    let max_glyphs = 16;
    let mut batcher = TextBatcher::new(atlas, max_glyphs);
    let init_ptr = batcher.verts.as_ptr();
    let init_cap = batcher.verts.capacity();
    assert_eq!(init_cap, max_glyphs * 6);

    // Push a long string exceeding capacity (> 16 visible glyphs)
    batcher.push_text(
        "Debussy — Clair de Lune · Los Angeles Philharmonic",
        20.0,
        240.0,
        FontWeight::Regular,
        24.0,
        TextAlign::Left,
        [1.0, 1.0, 1.0, 1.0],
    );
    assert_eq!(batcher.vertices().len(), max_glyphs * 6);
    assert_eq!(batcher.verts.as_ptr(), init_ptr);
    assert_eq!(batcher.verts.capacity(), init_cap);

    // Clear and reuse without reallocating
    batcher.clear();
    assert_eq!(batcher.vertices().len(), 0);
    batcher.push_text(
        "91.5 MHz",
        400.0,
        200.0,
        FontWeight::Medium,
        68.0,
        TextAlign::Center,
        [1.0, 1.0, 1.0, 1.0],
    );
    assert_eq!(batcher.vertices().len(), 7 * 6); // space emits 0 quads
    assert_eq!(batcher.verts.as_ptr(), init_ptr);
    assert_eq!(batcher.verts.capacity(), init_cap);
}

#[test]
fn alignment_scaling_and_screen_px_range() {
    let atlas = MsdfAtlas::builtin();
    let mut batcher = TextBatcher::new(atlas, 64);

    let text = "CarPlay";
    let size = 52.0;
    let w = batcher.measure_width(text, FontWeight::Medium, size);
    assert!(w > 120.0 && w < 260.0);

    // Left vs Center vs Right X-shift exactness
    batcher.push_text(
        text,
        400.0,
        240.0,
        FontWeight::Medium,
        size,
        TextAlign::Left,
        [1.0; 4],
    );
    let left_x0 = batcher.vertices()[0].x;
    let expected_px_range = (atlas.px_range * (size / atlas.glyph_px)).max(1.0);
    assert!((batcher.vertices()[0].screen_px_range - expected_px_range).abs() < 1e-5);

    batcher.clear();
    batcher.push_text(
        text,
        400.0,
        240.0,
        FontWeight::Medium,
        size,
        TextAlign::Center,
        [1.0; 4],
    );
    let center_x0 = batcher.vertices()[0].x;
    assert!(((left_x0 - center_x0) - w * 0.5).abs() < 1e-3);

    batcher.clear();
    batcher.push_text(
        text,
        400.0,
        240.0,
        FontWeight::Medium,
        size,
        TextAlign::Right,
        [1.0; 4],
    );
    let right_x0 = batcher.vertices()[0].x;
    assert!(((left_x0 - right_x0) - w).abs() < 1e-3);

    // Non-uniform scale respects min(sx, sy) for crisp AA
    batcher.clear();
    batcher.push_text_scaled(
        "FM",
        [100.0, 100.0],
        FontWeight::Semibold,
        32.0,
        TextAlign::Left,
        [1.0; 4],
        [0.75, 0.50],
    );
    let scaled_range = (atlas.px_range * (32.0 / atlas.glyph_px) * 0.50).max(1.0);
    assert!((batcher.vertices()[0].screen_px_range - scaled_range).abs() < 1e-5);
}

#[test]
fn push_truncated_fits_within_budget_with_ellipsis() {
    let atlas = MsdfAtlas::builtin();
    let mut batcher = TextBatcher::new(atlas, 128);
    let init_ptr = batcher.verts.as_ptr();

    let long_text = "Debussy — Clair de Lune · Los Angeles Philharmonic";
    let max_w = 240.0;
    let size = 22.0;

    batcher.push_truncated(
        long_text,
        max_w,
        [40.0, 300.0],
        FontWeight::Regular,
        size,
        TextAlign::Left,
        [1.0; 4],
    );

    let verts = batcher.vertices();
    assert!(!verts.is_empty());
    assert_eq!(batcher.verts.as_ptr(), init_ptr); // zero alloc

    // Last emitted quad must be the ellipsis '…' UV rect
    let ell = atlas.lookup_exact(FontWeight::Regular, '…').unwrap();
    let last_tl = verts[verts.len() - 6];
    assert!((last_tl.u - ell.uv_left).abs() < 1e-6);
    assert!((last_tl.v - ell.uv_top).abs() < 1e-6);

    // Rightmost vertex should fit within start_x + max_w (+ tiny MSDF pad)
    let pad_px = (3.5 / atlas.glyph_px) * size;
    let max_x = verts.iter().map(|v| v.x).fold(f32::NEG_INFINITY, f32::max);
    assert!(
        max_x <= 40.0 + max_w + pad_px,
        "truncated text overflowed max_w: max_x={max_x}, budget={}",
        40.0 + max_w + pad_px
    );
}

#[test]
fn push_wrapped_handles_zero_single_and_multi_line() {
    let atlas = MsdfAtlas::builtin();
    let mut batcher = TextBatcher::new(atlas, 256);
    let init_ptr = batcher.verts.as_ptr();

    let prose = "Khruangbin — Time (You and I) · Morning Becomes Eclectic";
    let size = 22.0;
    let line_h = 28.0;

    // max_lines == 0 emits nothing
    let lines_0 = batcher.push_wrapped(
        prose,
        TextWrap {
            max_w: 220.0,
            max_lines: 0,
            line_height: line_h,
        },
        [40.0, 100.0],
        FontWeight::Regular,
        size,
        TextAlign::Left,
        [1.0; 4],
    );
    assert_eq!(lines_0, 0);
    assert!(batcher.vertices().is_empty());

    // max_lines == 1 strictly stays on 1 line and truncates with ellipsis
    let lines_1 = batcher.push_wrapped(
        prose,
        TextWrap {
            max_w: 220.0,
            max_lines: 1,
            line_height: line_h,
        },
        [40.0, 100.0],
        FontWeight::Regular,
        size,
        TextAlign::Left,
        [1.0; 4],
    );
    assert_eq!(lines_1, 1);
    assert!(!batcher.vertices().is_empty());
    let max_y_1 = batcher
        .vertices()
        .iter()
        .map(|v| v.y)
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        max_y_1 < 100.0 + line_h,
        "max_lines=1 spilled onto a second line (max_y={max_y_1})"
    );
    let ell = atlas.lookup_exact(FontWeight::Regular, '…').unwrap();
    let last_tl_1 = batcher.vertices()[batcher.vertices().len() - 6];
    assert!((last_tl_1.u - ell.uv_left).abs() < 1e-6);

    // max_lines == 2 emits 2 distinct rows and truncates overflow on line 2
    batcher.clear();
    let lines_2 = batcher.push_wrapped(
        prose,
        TextWrap {
            max_w: 220.0,
            max_lines: 2,
            line_height: line_h,
        },
        [40.0, 100.0],
        FontWeight::Regular,
        size,
        TextAlign::Left,
        [1.0; 4],
    );
    assert_eq!(lines_2, 2);
    let verts = batcher.vertices();
    assert!(!verts.is_empty());
    let min_y_2 = verts.iter().map(|v| v.y).fold(f32::INFINITY, f32::min);
    let max_y_2 = verts.iter().map(|v| v.y).fold(f32::NEG_INFINITY, f32::max);
    assert!(
        max_y_2 - min_y_2 > line_h * 0.9,
        "expected 2 wrapped lines (span = {})",
        max_y_2 - min_y_2
    );
    let last_tl_2 = verts[verts.len() - 6];
    assert!((last_tl_2.u - ell.uv_left).abs() < 1e-6);
    assert_eq!(batcher.verts.as_ptr(), init_ptr); // zero alloc throughout
}
