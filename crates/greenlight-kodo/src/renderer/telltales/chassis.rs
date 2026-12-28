// SPDX-License-Identifier: GPL-3.0-or-later
//! Chassis, visibility & driver-assistance warning telltale icons (Brake, TPMS, ADAS, Snowflake,
//! Washer, Warning Triangle).

use core::f32::consts::{PI, TAU};

use super::TelltaleCanvas;
use crate::renderer::geometry::{ArcGeom, RibbonBatcher};

impl TelltaleCanvas {
    pub(super) fn draw_brake(self, r: &mut RibbonBatcher) {
        let Self {
            cx,
            cy,
            s,
            lw,
            color,
            ..
        } = self;
        // Inner ring + flanking brake-shoe arcs + exclamation mark
        r.push_arc_stroke(
            ArcGeom {
                center: (cx, cy),
                radius: 7.2 * s,
                start_ang: 0.0,
                end_ang: TAU,
            },
            lw,
            color,
            20,
            false,
        );
        r.push_arc_stroke(
            ArcGeom {
                center: (cx, cy),
                radius: 10.6 * s,
                start_ang: PI - 0.72,
                end_ang: PI + 0.72,
            },
            lw,
            color,
            10,
            true,
        );
        r.push_arc_stroke(
            ArcGeom {
                center: (cx, cy),
                radius: 10.6 * s,
                start_ang: -0.72,
                end_ang: 0.72,
            },
            lw,
            color,
            10,
            true,
        );
        r.push_segment(
            (self.px(0.0), self.py(-3.8)),
            (self.px(0.0), self.py(0.9)),
            lw,
            color,
            true,
        );
        r.push_disc(self.px(0.0), self.py(3.7), (1.35 * s).max(1.2), color);
    }

    pub(super) fn draw_tpms(self, r: &mut RibbonBatcher) {
        let Self { s, lw, color, .. } = self;
        // Tire cross-section U-bowl + bottom tread ticks + exclamation mark
        r.begin_path(self.px(-6.8), self.py(-6.6), color);
        r.path_quad_to(
            (self.px(-10.8), self.py(0.6)),
            (self.px(-6.4), self.py(7.2)),
            6,
            color,
        );
        r.path_line_to(self.px(6.4), self.py(7.2), color);
        r.path_quad_to(
            (self.px(10.8), self.py(0.6)),
            (self.px(6.8), self.py(-6.6)),
            6,
            color,
        );
        r.stroke_path(lw, false, true);
        for &tx in &[-4.4f32, 0.0, 4.4] {
            r.push_segment(
                (self.px(tx), self.py(7.2)),
                (self.px(tx), self.py(9.6)),
                lw * 0.85,
                color,
                true,
            );
        }
        r.push_segment(
            (self.px(0.0), self.py(-4.2)),
            (self.px(0.0), self.py(0.8)),
            lw,
            color,
            true,
        );
        r.push_disc(self.px(0.0), self.py(3.8), (1.35 * s).max(1.2), color);
    }

    pub(super) fn draw_adas(self, r: &mut RibbonBatcher) {
        let Self {
            cx, s, lw, color, ..
        } = self;
        // Forward radar wave arcs + vehicle silhouette below
        for &(rad, steps) in &[(5.4f32, 8usize), (9.4, 10)] {
            r.push_arc_stroke(
                ArcGeom {
                    center: (cx, self.py(1.0)),
                    radius: rad * s,
                    start_ang: -PI * 0.78,
                    end_ang: -PI * 0.22,
                },
                lw * 0.9,
                color,
                steps,
                true,
            );
        }
        r.push_rounded_rect_stroke(
            (self.px(-7.4), self.py(2.0)),
            (self.px(7.4), self.py(7.6)),
            1.8 * s,
            lw,
            color,
        );
        for (p0, p1, w) in [
            ((-5.2, 2.0), (-3.6, -1.2), lw * 0.9),
            ((-3.6, -1.2), (3.6, -1.2), lw * 0.9),
            ((3.6, -1.2), (5.2, 2.0), lw * 0.9),
            ((-5.6, 7.6), (-5.6, 9.6), lw),
            ((5.6, 7.6), (5.6, 9.6), lw),
        ] {
            r.push_segment(
                (self.px(p0.0), self.py(p0.1)),
                (self.px(p1.0), self.py(p1.1)),
                w,
                color,
                true,
            );
        }
    }

    pub(super) fn draw_snowflake(self, r: &mut RibbonBatcher) {
        let Self { lw, color, .. } = self;
        // 6-spoke ice crystal with clean angled barbs
        const ANGLES: [f32; 3] = [0.0, PI / 3.0, 2.0 * PI / 3.0];
        for &ang in &ANGLES {
            let (sa, ca) = ang.sin_cos();
            r.push_segment(
                (self.px(-ca * 9.4), self.py(-sa * 9.4)),
                (self.px(ca * 9.4), self.py(sa * 9.4)),
                lw * 0.9,
                color,
                true,
            );
            for &sign in &[-1.0f32, 1.0] {
                let bx = sign * ca * 6.2;
                let by = sign * sa * 6.2;
                for &off in &[-0.65f32, 0.65] {
                    let (sb, cb) = (ang + off).sin_cos();
                    r.push_segment(
                        (self.px(bx), self.py(by)),
                        (self.px(bx + sign * cb * 3.0), self.py(by + sign * sb * 3.0)),
                        lw * 0.78,
                        color,
                        true,
                    );
                }
            }
        }
    }

    pub(super) fn draw_washer(self, r: &mut RibbonBatcher) {
        let Self {
            cx,
            cy,
            size,
            s,
            color,
            ..
        } = self;
        // Fan-shaped glass with a single blade on the lower pivot.
        let stroke = (0.85 * s).max(1.34);
        r.begin_path(self.px(-10.9), cy, color);
        r.path_quad_to((cx, self.py(-7.7)), (self.px(10.9), cy), 20, color);
        r.stroke_path(stroke, false, true);
        for sign in [-1.0_f32, 1.0] {
            r.push_segment(
                (self.px(10.9 * sign), cy),
                (self.px(4.25 * sign), self.py(6.42)),
                stroke,
                color,
                true,
            );
        }
        r.begin_path(self.px(-4.25), self.py(6.42), color);
        r.path_quad_to(
            (cx, self.py(3.93)),
            (self.px(4.25), self.py(6.42)),
            12,
            color,
        );
        r.stroke_path(stroke, false, true);
        r.push_segment(
            (cx, self.py(8.15)),
            (self.px(-5.55), self.py(-1.25)),
            stroke * 1.09,
            color,
            true,
        );
        r.push_disc(cx, self.py(8.15), s * 1.12, color);

        // Thin out the spray at list size so the jets stay dotted.
        let small = size < 34.0;
        let dot = if small { 1.05 } else { 1.10 };
        // Snap the spray to pairs of pixels, keeping both arcs even at 28 px.
        let spray = |r: &mut RibbonBatcher, dx: f32, dy: f32| {
            r.push_disc(self.px(dx).round(), self.py(dy).round(), dot, color);
        };
        spray(r, 0.0, -5.95);
        let jets: &[(f32, f32)] = if small {
            &[(1.80, -8.60), (4.26, -9.60), (6.75, -8.60), (7.44, -6.0)]
        } else {
            &[
                (1.12, -7.95),
                (2.65, -9.1),
                (4.45, -9.1),
                (6.0, -7.95),
                (6.7, -5.95),
            ]
        };
        for &(dx, dy) in jets {
            spray(r, dx, dy);
            spray(r, -dx, dy);
        }
        let count = if small { 3 } else { 4 };
        for i in 0..count {
            spray(r, 0.0, -1.80 + 4.86 * i as f32 / (count - 1) as f32);
        }
    }

    pub(super) fn draw_warning_triangle(self, r: &mut RibbonBatcher) {
        let Self { s, lw, color, .. } = self;
        // Automotive warning triangle + exclamation mark
        r.begin_path(self.px(0.0), self.py(-9.2), color);
        r.path_line_to(self.px(10.0), self.py(8.0), color);
        r.path_line_to(self.px(-10.0), self.py(8.0), color);
        r.stroke_path(lw, true, true);
        r.push_segment(
            (self.px(0.0), self.py(-3.2)),
            (self.px(0.0), self.py(2.0)),
            lw,
            color,
            true,
        );
        r.push_disc(self.px(0.0), self.py(5.0), (1.35 * s).max(1.15), color);
    }
}
