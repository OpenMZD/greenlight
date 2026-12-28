//! i-ELOOP interior energy conduits, bypass arc stream, cold-soak snowflake, and DFCO lemniscate.

use std::f32::consts::{PI, TAU};

use super::{RGB_ICE_FROST, RGB_ICE_LIGHT, RGB_SKY_BRIGHT, RGB_SKY_CYAN, eval_quad};
use crate::renderer::geometry::{ArcGeom, Pt, RibbonBatcher};
use crate::tokens::{RGB_WHITE, rgba};

/// Straight interior energy conduit parameters (`spacing=48 px`).
pub(super) struct EnergyStreamSpec {
    pub(super) start: Pt,
    pub(super) end: Pt,
    pub(super) rgb: [f32; 3],
    pub(super) intensity: f32,
    pub(super) flow_px: f32,
    pub(super) rest_alpha: f32,
}

/// Overhead Direct-Connect Bypass Relay quadratic Bézier arc parameters (`ALT -> Cabin 12V`).
pub(super) struct BypassArcSpec {
    pub(super) start: Pt,
    pub(super) ctrl: Pt,
    pub(super) end: Pt,
    pub(super) rgb: [f32; 3],
    pub(super) intensity: f32,
    pub(super) flow_px: f32,
}

/// Draw crisp 6-arm crystalline Kodo vector snowflake inside the capacitor ring on cold soak.
pub(super) fn push_kodo_snowflake(
    r: &mut RibbonBatcher,
    center: Pt,
    rad: f32,
    vis: f32,
    day_boost: f32,
) {
    let (cx, cy) = center;
    r.push_radial_glow(
        cx,
        cy,
        rad + 14.0,
        0.065,
        [
            RGB_ICE_FROST[0],
            RGB_ICE_FROST[1],
            RGB_ICE_FROST[2],
            (0.32 * vis * day_boost).min(1.0),
        ],
    );
    let col = rgba(RGB_ICE_LIGHT, (0.94 * vis).min(1.0));
    let b_len = rad * 0.34;
    for k in 0..6 {
        let a = -PI * 0.5 + (k as f32) * (PI / 3.0);
        let (sa, ca) = a.sin_cos();
        r.push_segment(
            (cx + ca * 4.0, cy + sa * 4.0),
            (cx + ca * rad, cy + sa * rad),
            2.6,
            col,
            true,
        );
        let bx = cx + ca * (rad * 0.58);
        let by = cy + sa * (rad * 0.58);
        for side in [-1.0f32, 1.0] {
            let ba = a + side * 0.72;
            let (bs, bc) = ba.sin_cos();
            r.push_segment((bx, by), (bx + bc * b_len, by + bs * b_len), 2.1, col, true);
        }
    }
    r.push_arc_stroke(
        ArcGeom {
            center: (cx, cy),
            radius: 4.2,
            start_ang: 0.0,
            end_ang: TAU,
        },
        2.0,
        col,
        14,
        false,
    );
    r.push_disc(cx, cy, 1.8, rgba(RGB_WHITE, vis));
}

/// Draw one whisper-subtle straight energy conduit (`spacing=48 px`, `halo r=7.5@0.38a`, `core r=1.8@0.52a`).
pub(super) fn push_energy_stream(
    r: &mut RibbonBatcher,
    spec: &EnergyStreamSpec,
    vis: f32,
    day_boost: f32,
) {
    let (x0, y0) = spec.start;
    let (x1, y1) = spec.end;
    let rgb = spec.rgb;
    r.push_segment(
        (x0, y0),
        (x1, y1),
        2.0,
        [
            168.0 / 255.0,
            186.0 / 255.0,
            208.0 / 255.0,
            (spec.rest_alpha * vis).min(1.0),
        ],
        true,
    );
    if spec.intensity <= 0.04 {
        return;
    }
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len = (dx * dx + dy * dy).sqrt().max(1.0);
    let ux = dx / len;
    let uy = dy / len;
    let act = spec.intensity.clamp(0.0, 1.0) * vis * day_boost;

    r.begin_path(x0, y0, [rgb[0], rgb[1], rgb[2], (0.20 * act).min(1.0)]);
    r.path_line_to(x1, y1, [rgb[0], rgb[1], rgb[2], (0.20 * act).min(1.0)]);
    r.stroke_path_glow(8.5, 0.25, false);

    r.push_segment(
        (x0, y0),
        (x1, y1),
        2.6,
        [rgb[0], rgb[1], rgb[2], (0.82 * act).min(1.0)],
        true,
    );

    let spacing = 48.0f32;
    let off = spec.flow_px.rem_euclid(spacing);
    let mut d = off;
    while d < len {
        let raw = d / len;
        let px = x0 + dx * raw;
        let py = y0 + dy * raw;
        let edge_fade = (raw * PI).sin().max(0.0).powf(1.2);
        let tail_len = d.min(16.0);
        if tail_len > 2.0 {
            let tx = px - ux * tail_len;
            let ty = py - uy * tail_len;
            r.push_segment_grad(
                (tx, ty),
                (px, py),
                2.6,
                [rgb[0], rgb[1], rgb[2], 0.0],
                [1.0, 1.0, 1.0, (0.36 * act * edge_fade).min(1.0)],
            );
        }
        r.push_radial_glow(
            px,
            py,
            7.5,
            0.28,
            [rgb[0], rgb[1], rgb[2], (0.38 * act * edge_fade).min(1.0)],
        );
        r.push_disc(
            px,
            py,
            1.8,
            [1.0, 1.0, 1.0, (0.52 * act * edge_fade).min(1.0)],
        );
        d += spacing;
    }
}

/// Draw the overhead Direct-Connect Bypass Relay quadratic Bézier arc (`ALT -> Cabin 12V`).
pub(super) fn push_bypass_arc_stream(
    r: &mut RibbonBatcher,
    spec: &BypassArcSpec,
    vis: f32,
    day_boost: f32,
) {
    if spec.intensity <= 0.04 {
        return;
    }
    let (x0, y0) = spec.start;
    let (cx, cy) = spec.ctrl;
    let (x1, y1) = spec.end;
    let rgb = spec.rgb;
    let act = spec.intensity.clamp(0.0, 1.0) * vis * day_boost;
    let glow_col = [rgb[0], rgb[1], rgb[2], (0.18 * act).min(1.0)];
    r.begin_path(x0, y0, glow_col);
    r.path_quad_to((cx, cy), (x1, y1), 22, glow_col);
    r.stroke_path_glow(9.5, 0.24, false);

    let core_col = [rgb[0], rgb[1], rgb[2], (0.82 * act).min(1.0)];
    r.begin_path(x0, y0, core_col);
    r.path_quad_to((cx, cy), (x1, y1), 22, core_col);
    r.stroke_path(2.8, false, true);

    let phase = (spec.flow_px * 0.0039).rem_euclid(1.0);
    for i in 0..3 {
        let t = ((i as f32) / 3.0 + phase).rem_euclid(1.0);
        let (px, py) = eval_quad(x0, y0, cx, cy, x1, y1, t);
        let edge_fade = (t * PI).sin().max(0.0).powf(1.2);
        let t0 = (t - 0.065).max(0.0);
        let (tx, ty) = eval_quad(x0, y0, cx, cy, x1, y1, t0);
        r.push_segment_grad(
            (tx, ty),
            (px, py),
            2.6,
            [rgb[0], rgb[1], rgb[2], 0.0],
            [1.0, 1.0, 1.0, (0.36 * act * edge_fade).min(1.0)],
        );
        r.push_radial_glow(
            px,
            py,
            7.5,
            0.28,
            [rgb[0], rgb[1], rgb[2], (0.38 * act * edge_fade).min(1.0)],
        );
        r.push_disc(
            px,
            py,
            1.8,
            [1.0, 1.0, 1.0, (0.52 * act * edge_fade).min(1.0)],
        );
    }
}

/// Draw sculpted electric-cyan vector lemniscate (`∞`) for DFCO coast.
pub(super) fn push_dfco_infinity(r: &mut RibbonBatcher, center: Pt, vis: f32, day_boost: f32) {
    let (icx, icy) = center;
    let glow_col = [
        RGB_SKY_CYAN[0],
        RGB_SKY_CYAN[1],
        RGB_SKY_CYAN[2],
        (0.28 * vis * day_boost).min(1.0),
    ];
    let core_col = rgba(RGB_SKY_BRIGHT, (0.98 * vis).min(1.0));
    for (is_glow, col) in [(true, glow_col), (false, core_col)] {
        r.begin_path(icx, icy, col);
        r.path_cubic_to(
            (icx + 6.0, icy - 10.5),
            (icx + 18.0, icy - 10.5),
            (icx + 18.0, icy),
            8,
            col,
        );
        r.path_cubic_to(
            (icx + 18.0, icy + 10.5),
            (icx + 6.0, icy + 10.5),
            (icx, icy),
            8,
            col,
        );
        r.path_cubic_to(
            (icx - 6.0, icy - 10.5),
            (icx - 18.0, icy - 10.5),
            (icx - 18.0, icy),
            8,
            col,
        );
        r.path_cubic_to(
            (icx - 18.0, icy + 10.5),
            (icx - 6.0, icy + 10.5),
            (icx, icy),
            8,
            col,
        );
        if is_glow {
            r.stroke_path_glow(7.5, 0.28, false);
        } else {
            r.stroke_path(2.6, false, true);
        }
    }
}
