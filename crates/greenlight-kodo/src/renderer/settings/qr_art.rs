// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-box inverted Smooth Liquid QR renderer with sculpted squircle finder eyes and
//! exact cubic-Bezier OEM Mazda Flying-M center crest.
//!
//! Renders strictly through `RibbonBatcher` (zero new GLES2 shaders, zero heap allocations,
//! stays well within `INIT_PRIMARY_RIBBON_VBO_VERTS = 8_192` across V1..=V4).

use std::f32::consts::PI;

use crate::qr::{QrEcLevel, QrMatrix};
use crate::renderer::geometry::{Pt, RibbonBatcher};

/// Luminous frost-white ink (`#F2F7FC`) for inverted obsidian glass QR modules & crest.
const QR_INK_RGB: [f32; 3] = [0.949, 0.969, 0.988];
/// Pure dark obsidian quiet-zone cushion (`#020408`) melting into `#000000` with zero box border.
const QR_CUSHION_RGB: [f32; 3] = [0.008, 0.016, 0.031];
/// Elliptical Mazda crest cutout aspect ratio (`rx / ry`, matching `mazda_emblem_sdf.hpp` ~1.24:1).
const CREST_ELLIPSE_ASPECT: f32 = 1.24;
/// Relative horizontal scale of the Flying-M crest inside its elliptical dark cutout.
const CREST_FIT_SCALE: f32 = 0.83;
/// Mazda emblem outer half-width in normalized SDF coordinates (`tools/kodo-atlas-baker/mazda_emblem_sdf.hpp`).
const MAZDA_SDF_HALF_W: f32 = 0.728;

/// Elliptical center cutout width fraction of `dim` for versions with sufficient Reed-Solomon
/// spare capacity (`V2-Q`: 32%, `V3-H`: 34%). Byte-mode EC-M fallback returns `0.0` (no cutout)
/// so 15%-ECC symbols remain 100% scannable without losing margin.
#[inline]
pub(crate) fn crest_oval_frac(matrix: &QrMatrix) -> f32 {
    match (matrix.ec_level, matrix.dim) {
        (QrEcLevel::Q, 25) => 0.32,
        (QrEcLevel::H, 29) => 0.34,
        _ => 0.0,
    }
}

/// Draw the locked Zero-Box Inverted Obsidian Glass Smooth Liquid QR centered at `(cx, cy)`.
pub(crate) fn draw_inverted_smooth_liquid_qr(
    ribbons: &mut RibbonBatcher,
    matrix: &QrMatrix,
    cx: f32,
    cy: f32,
    target_px: usize,
    alpha: f32,
) {
    let dim = matrix.dim as usize;
    if dim == 0 || alpha <= 0.002 {
        return;
    }
    let pitch = (target_px / dim).max(3) as f32;
    let qr_size = pitch * (dim as f32);
    let ox = (cx - qr_size * 0.5).round();
    let oy = (cy - qr_size * 0.5).round();
    let ink_col = [QR_INK_RGB[0], QR_INK_RGB[1], QR_INK_RGB[2], alpha];

    // 1. Soft dark obsidian quiet-zone halo melting into #000 (ZERO white box!)
    ribbons.push_gaussian_aura(
        cx,
        cy,
        qr_size * 0.62,
        qr_size * 0.62,
        [
            QR_CUSHION_RGB[0],
            QR_CUSHION_RGB[1],
            QR_CUSHION_RGB[2],
            0.94 * alpha,
        ],
    );

    let oval_frac = crest_oval_frac(matrix);
    let has_crest = oval_frac > 0.0;
    let clear_rx_mod = (dim as f32) * oval_frac * 0.5;
    let clear_ry_mod = clear_rx_mod / CREST_ELLIPSE_ASPECT;
    let mid = (dim as f32 - 1.0) * 0.5;

    let is_finder = |r: usize, c: usize| -> bool {
        (r < 7 && c < 7) || (r < 7 && c + 7 >= dim) || (r + 7 >= dim && c < 7)
    };
    let in_crest_clear = |r: usize, c: usize| -> bool {
        if !has_crest {
            return false;
        }
        let dx = (c as f32 - mid) / clear_rx_mod;
        let dy = (r as f32 - mid) / clear_ry_mod;
        (dx * dx + dy * dy) <= 1.0
    };
    let dark_at = |r: isize, c: isize| -> bool {
        if r < 0 || c < 0 {
            return false;
        }
        let (ru, cu) = (r as usize, c as usize);
        if ru >= dim || cu >= dim || is_finder(ru, cu) || in_crest_clear(ru, cu) {
            return false;
        }
        matrix.module(ru, cu)
    };

    // 2. Three sculpted squircle 7x7 corner finder eyes (hollow ring + pupil, true alpha)
    for (fr, fc) in [(0usize, 0usize), (0, dim - 7), (dim - 7, 0)] {
        let ex = ox + (fc as f32) * pitch;
        let ey = oy + (fr as f32) * pitch;
        push_squircle_finder_eye(ribbons, ex, ey, pitch, ink_col);
    }

    // 3. Neighbor-welded Smooth Liquid data modules + concave inner fillets
    // Adaptive corner tessellation stays strictly inside INIT_PRIMARY_RIBBON_VBO_VERTS (8,192)
    // across V2-Q (25x25), V3-H (29x29), and dense V4-M (33x33) byte-mode fallbacks.
    let corner_segs: usize = if dim <= 25 {
        3
    } else if dim <= 29 {
        2
    } else {
        1
    };
    let outer_r = if corner_segs == 1 {
        pitch * 0.34
    } else {
        pitch * 0.47
    };
    let fillet_r = pitch * 0.28;

    for r in 0..dim {
        let ri = r as isize;
        let y = oy + (r as f32) * pitch;
        for c in 0..dim {
            if is_finder(r, c) || in_crest_clear(r, c) {
                continue;
            }
            let ci = c as isize;
            let x = ox + (c as f32) * pitch;
            let up = dark_at(ri - 1, ci);
            let dn = dark_at(ri + 1, ci);
            let lt = dark_at(ri, ci - 1);
            let rt = dark_at(ri, ci + 1);
            if dark_at(ri, ci) {
                let r_tl = if !up && !lt { outer_r } else { 0.0 };
                let r_tr = if !up && !rt { outer_r } else { 0.0 };
                let r_br = if !dn && !rt { outer_r } else { 0.0 };
                let r_bl = if !dn && !lt { outer_r } else { 0.0 };
                push_selective_round_rect(
                    ribbons,
                    SelectiveRect {
                        x: x - 0.12,
                        y: y - 0.12,
                        w: pitch + 0.24,
                        h: pitch + 0.24,
                        radii: [r_tl, r_tr, r_br, r_bl],
                        segs: corner_segs,
                    },
                    ink_col,
                );
            } else {
                if up && lt && dark_at(ri - 1, ci - 1) {
                    push_inner_fillet(ribbons, x, y, 1.0, 1.0, fillet_r, ink_col);
                }
                if up && rt && dark_at(ri - 1, ci + 1) {
                    push_inner_fillet(ribbons, x + pitch, y, -1.0, 1.0, fillet_r, ink_col);
                }
                if dn && rt && dark_at(ri + 1, ci + 1) {
                    push_inner_fillet(ribbons, x + pitch, y + pitch, -1.0, -1.0, fillet_r, ink_col);
                }
                if dn && lt && dark_at(ri + 1, ci - 1) {
                    push_inner_fillet(ribbons, x, y + pitch, 1.0, -1.0, fillet_r, ink_col);
                }
            }
        }
    }

    // 4. Sculpted OEM Mazda Flying-M center crest inside elliptical dark cushion
    if has_crest {
        push_mazda_flying_m_crest(
            ribbons,
            cx,
            cy,
            clear_rx_mod * pitch * CREST_FIT_SCALE,
            ink_col,
        );
    }
}

/// Hollow rounded squircle 7x7 finder eye (`outer r = 1.85m`, `mid hole r = 1.15m`, `3x3 pupil r = 0.85m`).
/// Emits a closed hollow quad ring + convex inner pupil so mid-fade alpha stays 100% transparent.
fn push_squircle_finder_eye(
    ribbons: &mut RibbonBatcher,
    ex: f32,
    ey: f32,
    m: f32,
    color: [f32; 4],
) {
    const RING_SEGS: usize = 4;
    const RING_PTS: usize = 4 * (RING_SEGS + 1);
    let ro = m * 1.85;
    let ri = m * 1.15;
    let outer_corners = [
        (ex + 7.0 * m - ro, ey + ro, -PI * 0.5, 0.0),
        (ex + 7.0 * m - ro, ey + 7.0 * m - ro, 0.0, PI * 0.5),
        (ex + ro, ey + 7.0 * m - ro, PI * 0.5, PI),
        (ex + ro, ey + ro, PI, PI * 1.5),
    ];
    let inner_corners = [
        (ex + 6.0 * m - ri, ey + m + ri, -PI * 0.5, 0.0),
        (ex + 6.0 * m - ri, ey + 6.0 * m - ri, 0.0, PI * 0.5),
        (ex + m + ri, ey + 6.0 * m - ri, PI * 0.5, PI),
        (ex + m + ri, ey + m + ri, PI, PI * 1.5),
    ];
    let mut outer_pts: [Pt; RING_PTS] = [(0.0, 0.0); RING_PTS];
    let mut inner_pts: [Pt; RING_PTS] = [(0.0, 0.0); RING_PTS];
    let mut idx = 0usize;
    for c in 0..4 {
        let (ocx, ocy, a0, a1) = outer_corners[c];
        let (icx, icy, _, _) = inner_corners[c];
        for s in 0..=RING_SEGS {
            let ang = a0 + (a1 - a0) * (s as f32 / RING_SEGS as f32);
            let (sa, ca) = ang.sin_cos();
            outer_pts[idx] = (ocx + ca * ro, ocy + sa * ro);
            inner_pts[idx] = (icx + ca * ri, icy + sa * ri);
            idx += 1;
        }
    }
    for i in 0..RING_PTS {
        let next = (i + 1) % RING_PTS;
        ribbons.push_convex_poly(
            &[outer_pts[i], outer_pts[next], inner_pts[next], inner_pts[i]],
            color,
        );
    }

    // Inner 3x3 sculpted squircle pupil
    const PUPIL_SEGS: usize = 3;
    const PUPIL_PTS: usize = 4 * (PUPIL_SEGS + 1);
    let rp = m * 0.85;
    let px0 = ex + 2.0 * m;
    let py0 = ey + 2.0 * m;
    let px1 = ex + 5.0 * m;
    let py1 = ey + 5.0 * m;
    let pupil_corners = [
        (px1 - rp, py0 + rp, -PI * 0.5, 0.0),
        (px1 - rp, py1 - rp, 0.0, PI * 0.5),
        (px0 + rp, py1 - rp, PI * 0.5, PI),
        (px0 + rp, py0 + rp, PI, PI * 1.5),
    ];
    let mut pupil_pts: [Pt; PUPIL_PTS] = [(0.0, 0.0); PUPIL_PTS];
    let mut pidx = 0usize;
    for (pcx, pcy, a0, a1) in pupil_corners {
        for s in 0..=PUPIL_SEGS {
            let ang = a0 + (a1 - a0) * (s as f32 / PUPIL_SEGS as f32);
            let (sa, ca) = ang.sin_cos();
            pupil_pts[pidx] = (pcx + ca * rp, pcy + sa * rp);
            pidx += 1;
        }
    }
    ribbons.push_convex_poly(&pupil_pts, color);
}

#[derive(Clone, Copy)]
struct SelectiveRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radii: [f32; 4],
    segs: usize,
}

/// Selective per-corner quadratic-Bezier rounded module (`[r_tl, r_tr, r_br, r_bl]`, zero alloc).
fn push_selective_round_rect(ribbons: &mut RibbonBatcher, rect: SelectiveRect, color: [f32; 4]) {
    let SelectiveRect {
        x,
        y,
        w,
        h,
        radii: [r_tl, r_tr, r_br, r_bl],
        segs,
    } = rect;
    if r_tl <= 0.0 && r_tr <= 0.0 && r_br <= 0.0 && r_bl <= 0.0 {
        ribbons.push_gradient_rect(x, y, x + w, y + h, color, color);
        return;
    }
    let mut pts: [Pt; 20] = [(0.0, 0.0); 20];
    let mut len = 0usize;
    let mut push_corner = |p_in: Pt, ctrl: Pt, p_out: Pt, r: f32| {
        if r <= 0.0 {
            pts[len] = ctrl;
            len += 1;
            return;
        }
        pts[len] = p_in;
        len += 1;
        for s in 1..segs {
            let t = s as f32 / segs as f32;
            let u = 1.0 - t;
            let px = u * u * p_in.0 + 2.0 * u * t * ctrl.0 + t * t * p_out.0;
            let py = u * u * p_in.1 + 2.0 * u * t * ctrl.1 + t * t * p_out.1;
            pts[len] = (px, py);
            len += 1;
        }
        pts[len] = p_out;
        len += 1;
    };

    let (x1, y1) = (x + w, y + h);
    push_corner((x, y + r_tl), (x, y), (x + r_tl, y), r_tl);
    push_corner((x1 - r_tr, y), (x1, y), (x1, y + r_tr), r_tr);
    push_corner((x1, y1 - r_br), (x1, y1), (x1 - r_br, y1), r_br);
    push_corner((x + r_bl, y1), (x, y1), (x, y1 - r_bl), r_bl);
    ribbons.push_convex_poly(&pts[..len], color);
}

/// Concave inner corner fillet connecting orthogonally adjacent dark modules (2 flat tris).
#[inline]
fn push_inner_fillet(
    ribbons: &mut RibbonBatcher,
    cx: f32,
    cy: f32,
    sx: f32,
    sy: f32,
    r: f32,
    color: [f32; 4],
) {
    // Star-shaped from apex (cx, cy): fans cleanly into 2 disjoint flat triangles matching the
    // quadratic Bezier from (cx + sx*r, cy) through control (cx, cy) to (cx, cy + sy*r).
    let pts = [
        (cx, cy),
        (cx + sx * r, cy),
        (cx + sx * (0.25 * r), cy + sy * (0.25 * r)),
        (cx, cy + sy * r),
    ];
    ribbons.push_convex_poly(&pts, color);
}

/// Sample one cubic Bezier into `out[len..]` (skipping `p0`, pushing `steps` endpoints),
/// scaling by `(cx, cy, s, x_sign)` from normalized Mazda SDF coordinates (+Y up) to screen (+Y down).
#[inline]
fn append_cubic_emblem(
    out: &mut [Pt; 64],
    len: &mut usize,
    ctrl: [Pt; 4],
    steps: usize,
    xform: (f32, f32, f32, f32),
) {
    let (cx, cy, s, x_sign) = xform;
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let u = 1.0 - t;
        let u2 = u * u;
        let t2 = t * t;
        let bx = u2 * u * ctrl[0].0
            + 3.0 * u2 * t * ctrl[1].0
            + 3.0 * u * t2 * ctrl[2].0
            + t2 * t * ctrl[3].0;
        let by = u2 * u * ctrl[0].1
            + 3.0 * u2 * t * ctrl[1].1
            + 3.0 * u * t2 * ctrl[2].1
            + t2 * t * ctrl[3].1;
        out[*len] = (cx + bx * x_sign * s, cy - by * s);
        *len += 1;
    }
}

/// Exact OEM cubic-Bezier Mazda Flying-M crest (`tools/kodo-atlas-baker/mazda_emblem_sdf.hpp`).
/// Splits along the `x = 0` symmetry axis into two simple, hole-free halves so `push_filled_polygon`
/// renders the crest with true alpha transparency, zero overdraw, and zero seam gaps.
pub(crate) fn push_mazda_flying_m_crest(
    ribbons: &mut RibbonBatcher,
    cx: f32,
    cy: f32,
    rx: f32,
    color: [f32; 4],
) {
    if rx <= 1.0 || color[3] <= 0.002 {
        return;
    }
    let s = rx / MAZDA_SDF_HALF_W;
    for x_sign in [1.0f32, -1.0f32] {
        let xf = (cx, cy, s, x_sign);
        let mut pts: [Pt; 64] = [(0.0, 0.0); 64];
        let mut len = 0usize;
        let map = |(x, y): Pt| -> Pt { (cx + x * x_sign * s, cy - y * s) };

        // Outer shield-oval right/left half: top (0, 0.575) -> side -> bottom (0, -0.575)
        pts[len] = map((0.000, 0.575));
        len += 1;
        append_cubic_emblem(
            &mut pts,
            &mut len,
            [
                (0.000, 0.575),
                (0.375, 0.575),
                (0.688, 0.472),
                (0.728, 0.125),
            ],
            8,
            xf,
        );
        append_cubic_emblem(
            &mut pts,
            &mut len,
            [
                (0.728, 0.125),
                (0.748, -0.228),
                (0.460, -0.575),
                (0.000, -0.575),
            ],
            8,
            xf,
        );

        // Bottom rim bridge along x = 0: (0, -0.575) -> (0, -0.476), then lower cutout reversed
        pts[len] = map((0.000, -0.476));
        len += 1;
        append_cubic_emblem(
            &mut pts,
            &mut len,
            [
                (0.000, -0.476),
                (0.365, -0.476),
                (0.592, -0.268),
                (0.618, -0.025),
            ],
            7,
            xf,
        );
        append_cubic_emblem(
            &mut pts,
            &mut len,
            [
                (0.618, -0.025),
                (0.630, 0.065),
                (0.625, 0.178),
                (0.572, 0.188),
            ],
            5,
            xf,
        );
        append_cubic_emblem(
            &mut pts,
            &mut len,
            [
                (0.572, 0.188),
                (0.365, 0.220),
                (0.155, 0.030),
                (0.000, -0.285),
            ],
            7,
            xf,
        );

        // Center V bridge along x = 0: (0, -0.285) -> (0, -0.078), then upper V-bowl reversed
        pts[len] = map((0.000, -0.078));
        len += 1;
        append_cubic_emblem(
            &mut pts,
            &mut len,
            [
                (0.000, -0.078),
                (0.145, 0.195),
                (0.380, 0.345),
                (0.588, 0.308),
            ],
            7,
            xf,
        );
        append_cubic_emblem(
            &mut pts,
            &mut len,
            [
                (0.588, 0.308),
                (0.525, 0.422),
                (0.305, 0.482),
                (0.000, 0.482),
            ],
            7,
            xf,
        );

        ribbons.push_filled_polygon(&pts[..len], color);
    }
}
