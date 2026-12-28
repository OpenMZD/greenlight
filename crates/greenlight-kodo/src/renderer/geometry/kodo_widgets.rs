// SPDX-License-Identifier: GPL-3.0-or-later
//! Kodo Obsidian interactive sculptural widgets on [`RibbonBatcher`]: 48-point twin-contour
//! morphing focal glyph, Settings horizon ridge, 3-strand inline living silk slider, tinted
//! curved horizon progress whisper, and Sculpted Crest Boot Veil spinner.

use std::f32::consts::PI;

use super::{ArcGeom, Pt, RibbonBatcher, smoothstep};
use crate::state::MORPH_N;

/// Style descriptor for the Settings 3-strand inline living silk slider.
#[derive(Debug, Clone, Copy)]
pub struct InlineSliderStyle {
    pub row_y: f32,
    pub takeover_w: f32,
    pub slider_norm: f32,
    pub zero_norm: Option<f32>,
    pub t_sec: f32,
    pub vis: f32,
    pub day_boost: f32,
}

impl RibbonBatcher {
    /// Home 48-point twin-contour morphing focal glyph at `center` with subtle breathing scale & glow.
    ///
    /// During mid-drag morphs (`home_scroll` off an integer stop), crumpled or hairpin-reversing
    /// segments where a closed contour transitions into an open wave softly feather down so
    /// mid-morph strokes stay silky without crossover spikes or bright additive knots.
    pub fn push_morphing_glyph(
        &mut self,
        contours: (&[[f32; 2]; MORPH_N + 1], &[[f32; 2]; MORPH_N + 1]),
        center: Pt,
        home_scroll: f32,
        alpha: f32,
        t_sec: f32,
    ) {
        if alpha <= 0.03 {
            return;
        }
        let (glyph_a, glyph_b) = contours;
        let (cx, cy) = center;
        let scale = 1.37 * (1.0 + (t_sec * 1.4).sin() * 0.025);
        let mid_morph = ((home_scroll - home_scroll.round()).abs() * 2.0).clamp(0.0, 1.0);

        let push_contour = |this: &mut Self,
                            pts: &[[f32; 2]; MORPH_N + 1],
                            base_alpha: f32,
                            half_w: f32,
                            falloff: f32| {
            this.pts_scratch.clear();
            let n = pts.len();
            for i in 0..n {
                let x = cx + pts[i][0] * scale;
                let y = cy + pts[i][1] * scale;
                let mut damp = 1.0f32;
                if mid_morph > 0.01 {
                    let (ax, ay) = if i > 0 {
                        (
                            (pts[i][0] - pts[i - 1][0]) * scale,
                            (pts[i][1] - pts[i - 1][1]) * scale,
                        )
                    } else {
                        (
                            (pts[1][0] - pts[0][0]) * scale,
                            (pts[1][1] - pts[0][1]) * scale,
                        )
                    };
                    let (bx, by) = if i + 1 < n {
                        (
                            (pts[i + 1][0] - pts[i][0]) * scale,
                            (pts[i + 1][1] - pts[i][1]) * scale,
                        )
                    } else {
                        (ax, ay)
                    };
                    let la = (ax * ax + ay * ay).sqrt();
                    let lb = (bx * bx + by * by).sqrt();
                    let seg_len = la.min(lb);
                    let len_w = smoothstep(0.35, 1.55, seg_len);
                    let dot_t = if la > 1e-4 && lb > 1e-4 {
                        (ax * bx + ay * by) / (la * lb)
                    } else {
                        -1.0
                    };
                    let turn_w = smoothstep(-0.25, 0.55, dot_t);
                    let u = i as f32 / (n - 1) as f32;
                    let seam_w = smoothstep(0.0, 0.14, u) * smoothstep(1.0, 0.86, u);
                    let k = (len_w * turn_w * seam_w).clamp(0.0, 1.0);
                    damp = 1.0 + (k - 1.0) * mid_morph;
                }
                this.pts_scratch
                    .push((x, y, [1.0, 1.0, 1.0, base_alpha * damp]));
            }
            this.extrude_scratch(half_w, falloff, false);
        };

        push_contour(self, glyph_a, alpha * 0.24, 7.8, 0.39);
        push_contour(self, glyph_a, alpha * 0.94, 2.35, -0.28);
        push_contour(self, glyph_b, alpha * 0.68, 1.85, -0.30);
    }

    /// Settings 3D Curved Horizon Ridge (`y = 126 + ridgeX^2 * 6`) + active category crest & aura.
    pub fn push_settings_ridge(
        &mut self,
        cat_x: f32,
        rail_act: f32,
        col_a: [f32; 3],
        vis: f32,
        day_boost: f32,
    ) {
        if vis <= 0.005 {
            return;
        }
        if rail_act > 0.02 {
            self.push_gaussian_aura(
                cat_x,
                96.0,
                82.0,
                26.0,
                [
                    (col_a[0] + 0.28).min(1.0),
                    (col_a[1] + 0.28).min(1.0),
                    (col_a[2] + 0.28).min(1.0),
                    0.17 * rail_act * vis * day_boost,
                ],
            );
        }

        const STEPS: usize = 44;
        let mut cols = [(0.0f32, 0.0f32, 0.0f32); STEPS + 1];
        for (i, slot) in cols.iter_mut().enumerate() {
            let x = 22.0 + (756.0 * i as f32) / STEPS as f32;
            let rx = (x - 400.0) / 362.0;
            let y = 126.0 + rx * rx * 6.0;
            let taper = (-rx * rx * 1.85).exp();
            *slot = (x, y, taper);
        }
        let mr = (col_a[0] + 0.28).min(1.0);
        let mg = (col_a[1] + 0.28).min(1.0);
        let mb = (col_a[2] + 0.28).min(1.0);
        let mist_gain = 0.10 * day_boost * vis;
        self.pts_scratch.clear();
        for &(x, y, taper) in &cols {
            self.pts_scratch
                .push((x, y, [mr, mg, mb, taper * mist_gain]));
        }
        self.extrude_scratch(17.0, 0.088, false);

        let crest_boost = 0.42 + (1.0 - 0.42) * rail_act;
        let core_taper_gain = 0.36 + 0.16 * rail_act;
        let core_scale = day_boost * vis;
        self.pts_scratch.clear();
        for &(x, y, taper) in &cols {
            let crest = (-((x - cat_x) / 56.0).powi(2)).exp() * crest_boost;
            let a = (taper * core_taper_gain + crest) * core_scale;
            self.pts_scratch.push((x, y, [0.96, 0.98, 1.0, a.min(1.0)]));
        }
        self.extrude_scratch(4.2, 1.25, false);
    }

    /// Settings in-place 3-strand living silk inline slider + crystal crest node.
    pub fn push_inline_silk_slider(&mut self, style: InlineSliderStyle) {
        if style.takeover_w <= 0.01 || style.vis <= 0.005 {
            return;
        }
        let (sx0, sx1) = crate::layout::slider_track_bounds(style.takeover_w);
        let fill_x = sx0 + (sx1 - sx0) * style.slider_norm;
        let steps = 44usize;
        let silk_rgb = [
            0.95 + (0.70 - 0.95) * 0.42,
            0.98 + (0.96 - 0.98) * 0.42,
            1.00 + (0.84 - 1.00) * 0.42,
        ];

        for s in 0..3 {
            let fi = s as f32 - 1.0;
            self.pts_scratch.clear();
            for i in 0..=steps {
                let x = sx0 + (sx1 - sx0) * (i as f32 / steps as f32);
                let in_span =
                    smoothstep(sx0 - 6.0, sx0 + 8.0, x) * smoothstep(sx1 + 6.0, sx1 - 8.0, x);
                let lit = if let Some(zn) = style.zero_norm {
                    let zx = sx0 + (sx1 - sx0) * zn;
                    let lo = zx.min(fill_x);
                    let hi = zx.max(fill_x);
                    if hi - lo < 2.0 {
                        0.0
                    } else {
                        smoothstep(lo - 4.0, lo + 4.0, x) * smoothstep(hi + 4.0, hi - 4.0, x)
                    }
                } else {
                    smoothstep(fill_x + 6.0, fill_x - 4.0, x) * smoothstep(sx0 - 4.0, sx0 + 6.0, x)
                };
                let crest_env = (-((x - fill_x) / 76.0).powi(2)).exp();
                let wave = (x * 0.032 - style.t_sec * 1.4 + fi * 0.65).sin()
                    * (0.9 + 3.4 * crest_env)
                    * (0.45 + 0.55 * style.slider_norm)
                    * (1.0 - fi.abs() * 0.25);
                let spread_y = fi * (1.2 + 2.4 * crest_env) * (0.35 + 0.65 * lit);
                let ws = (1.0 - fi.abs() * 0.28) * (0.18 + 0.48 * lit);
                let a = ws * in_span * style.takeover_w * style.vis * style.day_boost;
                self.pts_scratch.push((
                    x,
                    style.row_y + wave + spread_y,
                    [silk_rgb[0], silk_rgb[1], silk_rgb[2], a],
                ));
            }
            self.extrude_scratch(3.6, 1.50, false);
        }

        let crest_y = style.row_y + (fill_x * 0.032 - style.t_sec * 1.4).sin() * 1.2;
        self.push_radial_glow(
            fill_x,
            crest_y,
            46.0,
            0.095,
            [
                0.45,
                0.86,
                0.66,
                0.28 * style.takeover_w * style.vis * style.day_boost,
            ],
        );
        self.push_radial_glow(
            fill_x,
            crest_y,
            16.0,
            0.52,
            [
                silk_rgb[0],
                silk_rgb[1],
                silk_rgb[2],
                0.96 * style.takeover_w * style.vis * style.day_boost,
            ],
        );
    }

    /// Tinted 1.57 px FWHM Curved Horizon Line for CarPlay Standby, 120 s BT Pairing Progress
    /// Whisper, and Reusable Zero-Box Focus Confirmation Overlays.
    ///
    /// When `progress_frac` is `Some(0.0..=1.0)`, draws a quiet full-span silver track underneath
    /// a symmetrically draining emerald-silver luminous progress filament around `x = 400`.
    pub fn push_tinted_curved_horizon(
        &mut self,
        base_y: f32,
        curve_drop: f32,
        rgb: [f32; 3],
        progress_frac: Option<f32>,
        vis: f32,
        day_boost: f32,
    ) {
        if vis <= 0.005 {
            return;
        }
        let steps = 44usize;

        self.pts_scratch.clear();
        for i in 0..=steps {
            let x = 20.0 + (760.0 * i as f32) / steps as f32;
            let hnx = (x - 400.0) / 350.0;
            let y = base_y + hnx * hnx * curve_drop;
            let taper = (-hnx * hnx * 1.85).exp();
            let prog_m = match progress_frac {
                Some(frac) => {
                    let half = (355.0 * frac.clamp(0.0, 1.0)).max(2.0);
                    0.28 + 0.72 * smoothstep(half + 18.0, half - 18.0, (x - 400.0).abs())
                }
                None => 1.0,
            };
            let a = taper * 0.13 * prog_m * day_boost * vis;
            self.pts_scratch.push((x, y, [rgb[0], rgb[1], rgb[2], a]));
        }
        self.extrude_scratch(19.0, 0.085, false);

        if let Some(frac) = progress_frac {
            let clamped = frac.clamp(0.0, 1.0);
            self.pts_scratch.clear();
            for i in 0..=steps {
                let x = 20.0 + (760.0 * i as f32) / steps as f32;
                let hnx = (x - 400.0) / 350.0;
                let y = base_y + hnx * hnx * curve_drop;
                let taper = (-hnx * hnx * 1.85).exp();
                let a = taper * 0.24 * day_boost * vis;
                self.pts_scratch.push((x, y, [0.92, 0.95, 1.0, a]));
            }
            self.extrude_scratch(4.8, 0.92, false);

            if clamped > 0.005 {
                let half = 355.0 * clamped;
                self.pts_scratch.clear();
                for i in 0..=steps {
                    let u = i as f32 / steps as f32;
                    let x = (400.0 - half) + (2.0 * half) * u;
                    let hnx = (x - 400.0) / 350.0;
                    let y = base_y + hnx * hnx * curve_drop;
                    let edge_taper = smoothstep(0.0, 0.10, u) * smoothstep(1.0, 0.90, u);
                    let a = (0.86 * edge_taper * day_boost * vis).min(1.0);
                    self.pts_scratch.push((x, y, [rgb[0], rgb[1], rgb[2], a]));
                }
                self.extrude_scratch(5.0, 0.88, false);
            }
        } else {
            self.pts_scratch.clear();
            for i in 0..=steps {
                let x = 20.0 + (760.0 * i as f32) / steps as f32;
                let hnx = (x - 400.0) / 350.0;
                let y = base_y + hnx * hnx * curve_drop;
                let taper = (-hnx * hnx * 1.85).exp();
                let a = (taper * 0.66 * day_boost * vis).min(1.0);
                self.pts_scratch.push((x, y, [rgb[0], rgb[1], rgb[2], a]));
            }
            self.extrude_scratch(5.0, 0.88, false);
        }
    }

    /// Smooth-rotating `24x24 px` Kodo mint-to-white (`#a7f3d0 -> #f8fafc`) luminous arc spinner
    /// with subtle `rgba(226, 232, 240, 0.12)` track (`1.25 s/rev`) for the Sculpted Crest Boot Veil.
    pub fn push_kodo_spinner(&mut self, cx: f32, cy: f32, radius: f32, elapsed_s: f32, alpha: f32) {
        let a = alpha.clamp(0.0, 1.0);
        if a <= 0.005 || radius <= 1.0 {
            return;
        }
        let tau = 2.0 * PI;
        let track_steps = 32usize;
        let track_w = (radius * (2.2 / 10.5)).max(1.2);
        let aa_px = 0.75_f32;
        let track_hw = (track_w * 0.5 + aa_px * 0.5).max(0.8);
        let track_aa = -(aa_px / (2.0 * track_hw)).clamp(0.04, 0.28);
        let track_col = [226.0 / 255.0, 232.0 / 255.0, 240.0 / 255.0, 0.12 * a];
        self.pts_scratch.clear();
        for i in 0..track_steps {
            let ang = (i as f32 / track_steps as f32) * tau;
            let (sa, ca) = ang.sin_cos();
            self.pts_scratch
                .push((cx + ca * radius, cy + sa * radius, track_col));
        }
        self.extrude_scratch(track_hw, track_aa, true);

        let spin_phase = (elapsed_s / 1.25).rem_euclid(1.0);
        let arc_span = 4.463_f32;
        let a_start = spin_phase * tau - 0.5 * PI;
        let a_end = a_start + arc_span;

        let mint_r = 167.0 / 255.0;
        let mint_g = 243.0 / 255.0;
        let mint_b = 208.0 / 255.0;
        let white_r = 248.0 / 255.0;
        let white_g = 250.0 / 255.0;
        let white_b = 252.0 / 255.0;
        let arc = ArcGeom {
            center: (cx, cy),
            radius,
            start_ang: a_start,
            end_ang: a_end,
        };

        let glow_w = (radius * (4.6 / 10.5)).max(2.6);
        self.push_arc_stroke_grad(arc, glow_w, 28, |ang, _, _| {
            let u = ((ang - a_start) / arc_span).clamp(0.0, 1.0);
            [mint_r, mint_g, mint_b, (u * u) * 0.14 * a]
        });

        let arc_w = (radius * (2.4 / 10.5)).max(1.4);
        self.push_arc_stroke_grad(arc, arc_w, 32, |ang, _, _| {
            let u = ((ang - a_start) / arc_span).clamp(0.0, 1.0);
            if u <= 0.55 {
                let k = u / 0.55;
                [mint_r, mint_g, mint_b, (0.52 * k) * a]
            } else {
                let k = (u - 0.55) / 0.45;
                [
                    mint_r + (white_r - mint_r) * k,
                    mint_g + (white_g - mint_g) * k,
                    mint_b + (white_b - mint_b) * k,
                    (0.52 + (0.96 - 0.52) * k) * a,
                ]
            }
        });
    }
}
