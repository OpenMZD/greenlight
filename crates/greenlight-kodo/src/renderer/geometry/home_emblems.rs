// SPDX-License-Identifier: GPL-3.0-or-later
//! Home emblems drawn from the scroll position, including reversible transitions on drag.

use core::f32::consts::PI;

use super::{ArcGeom, Pt, RibbonBatcher, smoothstep};
use crate::state::{HOME_STOP_FM, HOME_STOP_MAPS, HOME_STOP_VEHICLE, MORPH_N};

#[derive(Clone, Copy)]
struct MorphContourSpec {
    center: Pt,
    scale: f32,
    mid_morph: f32,
    damp_kinks: bool,
    base_alpha: f32,
    half_w: f32,
    falloff: f32,
}

#[derive(Clone, Copy)]
struct RadioArcFrame {
    cx: f32,
    center_y: f32,
    scale: f32,
    from_play: bool,
    travel: f32,
    u: f32,
    alpha: f32,
}

impl RibbonBatcher {
    fn push_play_mark(&mut self, vertices: [Pt; 3], ink: [f32; 4]) {
        self.push_convex_poly(&vertices, ink);
        for i in 0..3 {
            self.push_segment(vertices[i], vertices[(i + 1) % 3], 1.42, ink, true);
        }
    }

    /// A shared two-tone pointer for the compass and the last part of the radio transition.
    fn push_home_pointer(&mut self, pts: [Pt; 4], alpha: f32) {
        let [top, right, notch, left] = pts;
        let light = [1.0, 1.0, 1.0, alpha];
        let shade = [1.0, 1.0, 1.0, 0.82 * alpha];
        self.push_flat_tri(top, right, notch, shade);
        self.push_flat_tri(top, notch, left, light);
        for (u, v, col) in [
            (top, right, shade),
            (right, notch, shade),
            (top, left, light),
            (left, notch, light),
        ] {
            self.push_segment(u, v, 1.08, col, true);
        }
    }

    /// One reversible geometry for CarPlay <-> FM <-> Maps. The USB wave is a separate source.
    pub(in crate::renderer) fn push_radio_transition(
        &mut self,
        center: Pt,
        pos: f32,
        t_sec: f32,
        alpha: f32,
    ) {
        if alpha <= 0.015 {
            return;
        }
        let (cx, cy) = center;
        let scale = 1.0 + (1.4 * t_sec).sin() * 0.025;
        let from_play = pos <= HOME_STOP_FM as f32;
        let travel = if from_play {
            pos
        } else {
            HOME_STOP_MAPS as f32 - pos
        }
        .clamp(0.0, 1.0);
        let u = smoothstep(0.0, 1.0, travel);
        let frame = RadioArcFrame {
            cx,
            center_y: cy - 4.65 * u * scale,
            scale,
            from_play,
            travel,
            u,
            alpha,
        };
        self.push_radio_arcs(frame);
        self.push_radio_core_and_tower(frame);
    }

    fn push_radio_arcs(&mut self, f: RadioArcFrame) {
        let white = |a: f32| [1.0, 1.0, 1.0, f.alpha * a];
        let mix = |a: f32, b: f32| a + (b - a) * f.u;
        let outer_radius = f.scale * mix(if f.from_play { 20.0 } else { 19.6 }, 20.2);
        // Match `push_morphing_glyph` optical half-width at `u = 0` (`1.73` CarPlay -> `width = 1.76`,
        // `1.78` Maps -> `width = 1.86`) and halo `(7.8, 0.39, 0.24)` so crossing Stop 2 or toggling
        // FM <-> USB on Stop 0 has zero stroke-thickness snap.
        let line = mix(if f.from_play { 1.76 } else { 1.86 }, 2.52);
        let halo_w = mix(7.8, 6.6);
        let halo_falloff = mix(0.39, 0.44);
        let halo_alpha = mix(0.24, 0.21);
        let round_caps = f.from_play || f.travel > 0.01;
        let inner = smoothstep(0.27, 0.86, f.travel);

        for side in [0.0_f32, PI] {
            let half = if !f.from_play {
                mix(0.5 * PI, 0.81)
            } else if side == 0.0 {
                0.81 * smoothstep(0.05, 0.87, f.travel)
            } else {
                mix(PI * 0.8, 0.81)
            };
            let vis = if f.from_play && side == 0.0 {
                smoothstep(0.17, 0.39, f.travel)
            } else {
                1.0
            };
            if half > 0.01 && vis > 0.005 {
                // At a 21 px radius a 10° segment deviates from the arc by < 0.1 px.
                // As the carrier splits, draw fewer segments in each shorter arc.
                let steps = ((half * 36.0 / PI).ceil() as usize).max(3);
                let arc = ArcGeom {
                    center: (f.cx, f.center_y),
                    radius: outer_radius,
                    start_ang: side - half,
                    end_ang: side + half,
                };
                self.push_arc_glow(arc, halo_w, halo_falloff, white(halo_alpha * vis), steps);
                self.push_arc_stroke(arc, line, white(vis * mix(1.0, 0.82)), steps, round_caps);
            }
            if inner > 0.005 {
                let r = f.scale * (17.0 - 4.95 * inner);
                let h = 0.775 * inner;
                self.push_arc_stroke(
                    ArcGeom {
                        center: (f.cx, f.center_y),
                        radius: r,
                        start_ang: side - h,
                        end_ang: side + h,
                    },
                    2.65,
                    white(inner),
                    9,
                    true,
                );
            }
        }
    }

    fn push_radio_core_and_tower(&mut self, f: RadioArcFrame) {
        let white = |a: f32| [1.0, 1.0, 1.0, f.alpha * a];
        let core = smoothstep(0.0, 0.62, f.travel);
        let extent = f.scale * (1.0 - core);
        let p = |x: f32, y: f32| (f.cx + x * extent, f.center_y + y * extent);
        let bright = white(1.0);
        if core < 0.99 {
            if f.from_play {
                self.push_play_mark([p(-4.41, -8.41), p(10.12, 0.0), p(-4.41, 8.41)], bright);
            } else {
                self.push_home_pointer(
                    [p(0.0, -11.2), p(9.0, 9.2), p(0.0, 4.7), p(-9.0, 9.2)],
                    f.alpha * (1.0 - core * core),
                );
            }
        }
        let tower = smoothstep(0.34, 0.98, f.travel);
        if tower > 0.005 {
            let foot = f.scale * tower;
            for sign in [-1.0_f32, 1.0] {
                self.begin_path(f.cx, f.center_y, white(tower));
                self.path_quad_to(
                    (f.cx + 2.55 * foot * sign, f.center_y + 13.2 * foot),
                    (f.cx + 8.9 * foot * sign, f.center_y + 23.4 * foot),
                    6,
                    white(tower),
                );
                self.stroke_path(2.72, false, true);
            }
            let bridge = smoothstep(0.67, 1.0, f.travel);
            if bridge > 0.01 {
                self.begin_path(
                    f.cx - 4.95 * foot,
                    f.center_y + 17.6 * foot,
                    white(0.80 * bridge),
                );
                self.path_quad_to(
                    (f.cx, f.center_y + 15.2 * foot),
                    (f.cx + 4.95 * foot, f.center_y + 17.6 * foot),
                    8,
                    white(0.80 * bridge),
                );
                self.stroke_path(2.25, false, false);
            }
        }
        if core > 0.005 {
            self.push_radial_glow(f.cx, f.center_y, 13.0, 0.23, white(0.29 * core));
            self.push_disc(f.cx, f.center_y, 4.1 * f.scale * core, bright);
        }
    }

    fn push_morph_contour(&mut self, pts: &[[f32; 2]; MORPH_N + 1], spec: MorphContourSpec) {
        let (cx, cy) = spec.center;
        let scale = spec.scale;
        self.pts_scratch.clear();
        let n = pts.len();
        for i in 0..n {
            let x = cx + pts[i][0] * scale;
            let y = cy + pts[i][1] * scale;
            let mut damp = 1.0f32;
            if spec.mid_morph > 0.01 && spec.damp_kinks {
                // Measure local segment length & turn cosine to softly dissolve hairpin/knot kinks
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
                let len_w = smoothstep(0.35, 1.55, la.min(lb));
                let dot_t = if la > 1e-4 && lb > 1e-4 {
                    (ax * bx + ay * by) / (la * lb)
                } else {
                    -1.0
                };
                let turn_w = smoothstep(-0.25, 0.55, dot_t);
                // Feather the open/closing seam near u=0 and u=1 during mid-morph
                let u = i as f32 / (n - 1) as f32;
                let seam_w = smoothstep(0.0, 0.14, u) * smoothstep(1.0, 0.86, u);
                let k = (len_w * turn_w * seam_w).clamp(0.0, 1.0);
                damp = 1.0 + (k - 1.0) * spec.mid_morph;
            }
            self.pts_scratch
                .push((x, y, [1.0, 1.0, 1.0, spec.base_alpha * damp]));
        }
        self.extrude_scratch(spec.half_w, spec.falloff, false);
    }

    /// Home 48-point twin-contour morphing focal glyph at `center` with subtle breathing scale & glow.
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
        let glyph_a = contours.0;
        let compass_to_car =
            (HOME_STOP_MAPS as f32..HOME_STOP_VEHICLE as f32).contains(&home_scroll);
        let phase = smoothstep(HOME_STOP_MAPS as f32, HOME_STOP_VEHICLE as f32, home_scroll);
        let vehicle = if compass_to_car {
            smoothstep(0.32, 0.96, phase)
        } else {
            1.0 - smoothstep(0.0, 0.47, (home_scroll - HOME_STOP_VEHICLE as f32).abs())
        };
        let maps = 1.0 - smoothstep(0.0, 0.43, (home_scroll - HOME_STOP_MAPS as f32).abs());
        let carplay = 1.0 - smoothstep(0.0, 0.34, home_scroll.abs());
        let scale = 1.37 * (1.0 + (t_sec * 1.4).sin() * 0.025);
        let mid_morph = ((home_scroll - home_scroll.round()).abs() * 2.0).clamp(0.0, 1.0);
        let base_spec = MorphContourSpec {
            center,
            scale,
            mid_morph,
            damp_kinks: !compass_to_car,
            base_alpha: alpha * 0.24,
            half_w: 7.8 - 3.9 * vehicle,
            falloff: 0.39,
        };
        // Soft halo behind primary contour A
        self.push_morph_contour(glyph_a, base_spec);
        let carrier_width = if compass_to_car {
            1.78 + 0.21 * phase
        } else {
            2.35 - 0.62 * carplay - 0.57 * maps - 0.36 * vehicle
        };
        self.push_morph_contour(
            glyph_a,
            MorphContourSpec {
                base_alpha: alpha * (0.94 + 0.06 * (carplay + maps + vehicle)),
                half_w: carrier_width,
                falloff: -0.28,
                ..base_spec
            },
        );
        self.push_morph_stop_accents(
            contours,
            base_spec,
            [carplay, maps, vehicle, phase],
            compass_to_car,
            alpha,
        );
    }

    fn push_morph_stop_accents(
        &mut self,
        contours: (&[[f32; 2]; MORPH_N + 1], &[[f32; 2]; MORPH_N + 1]),
        base_spec: MorphContourSpec,
        weights: [f32; 4],
        compass_to_car: bool,
        alpha: f32,
    ) {
        let (glyph_a, glyph_b) = contours;
        let (cx, cy) = base_spec.center;
        let scale = base_spec.scale;
        let [carplay, maps, vehicle, phase] = weights;

        if carplay > 0.01 {
            let at = |v: [f32; 2]| (cx + scale * v[0], cy + scale * v[1]);
            let ink = [1.0, 1.0, 1.0, alpha * carplay];
            for v in [glyph_a[0], glyph_a[MORPH_N]] {
                let (x, y) = at(v);
                self.push_disc(x, y, 1.25, ink);
            }
            self.push_play_mark(
                [
                    at(glyph_b[0]),
                    at(glyph_b[MORPH_N / 3]),
                    at(glyph_b[MORPH_N * 2 / 3]),
                ],
                ink,
            );
        }
        if compass_to_car {
            let at = |x: f32, y: f32| {
                (
                    cx + scale * x,
                    cy + scale * (5.3 * phase + y * (1.0 - phase)),
                )
            };
            let span = 6.57 + 1.13 * phase;
            self.push_home_pointer(
                [
                    at(0.0, -8.18),
                    at(span, 6.72),
                    at(0.0, 3.4),
                    at(-span, 6.72),
                ],
                alpha * (1.0 - smoothstep(0.65, 0.99, phase)),
            );
            let sill = alpha * 0.83 * smoothstep(0.6, 0.96, phase);
            self.push_segment(
                (cx - 7.7 * scale, cy + 5.25 * scale),
                (cx + 7.7 * scale, cy + 5.25 * scale),
                2.4,
                [1.0, 1.0, 1.0, sill],
                false,
            );
        } else {
            self.push_morph_contour(
                glyph_b,
                MorphContourSpec {
                    base_alpha: alpha * (0.68 + 0.15 * vehicle) * (1.0 - carplay) * (1.0 - maps),
                    half_w: 1.85,
                    falloff: -0.30,
                    ..base_spec
                },
            );
            if maps > 0.005 {
                let at = |i: usize| (cx + scale * glyph_b[i][0], cy + scale * glyph_b[i][1]);
                let quarter = MORPH_N / 4;
                self.push_home_pointer(
                    [at(0), at(quarter), at(2 * quarter), at(3 * quarter)],
                    alpha * maps,
                );
            }
        }
        if vehicle > 0.01 {
            let ink = [1.0, 1.0, 1.0, alpha * 0.86 * vehicle];
            for x in [-11.55_f32, 11.55] {
                self.push_arc_stroke(
                    ArcGeom {
                        center: (cx + scale * x, cy + 5.3 * scale),
                        radius: 3.85 * scale * (0.50 + 0.50 * vehicle),
                        start_ang: 0.0,
                        end_ang: 2.0 * PI,
                    },
                    2.20,
                    ink,
                    24,
                    false,
                );
            }
        }
    }
}
