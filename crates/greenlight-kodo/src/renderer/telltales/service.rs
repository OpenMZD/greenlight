// SPDX-License-Identifier: GPL-3.0-or-later
//! Maintenance and diesel preheating telltales for the list and detail views.

use super::{ArcGeom, RibbonBatcher, TelltaleCanvas};
use core::f32::consts::TAU;

impl TelltaleCanvas {
    fn is_list_size(self) -> bool {
        self.s < 34.0 / 24.0
    }

    pub(super) fn draw_oil(self, r: &mut RibbonBatcher) {
        let Self { cy, s, color, .. } = self;
        // Angled handle and shallow spout. Use round joins so the switchbacks stay intact.
        // Make taller negative spaces in the list, where the can is only 26 px across.
        let sy = s * if self.is_list_size() { 1.26 } else { 1.10 };
        let py = |v: f32| cy + v * sy;
        let stroke = (1.21 * s).max(1.48);
        let line = |r: &mut RibbonBatcher, pts: &[(f32, f32)]| {
            for p in pts.windows(2) {
                r.push_segment(
                    (self.px(p[0].0), py(p[0].1)),
                    (self.px(p[1].0), py(p[1].1)),
                    stroke,
                    color,
                    true,
                );
            }
        };
        line(
            r,
            &[
                (-7.0, 1.55),
                (-10.85, -0.36),
                (-9.8, -3.15),
                (-7.0, -2.0),
                (-7.0, 3.98),
                (2.1, 3.98),
                (8.88, -3.15),
                (10.1, -1.6),
            ],
        );
        line(
            r,
            &[(-7.0, -1.20), (-0.88, -1.20), (0.76, 0.0), (8.88, -3.15)],
        );
        r.push_segment(
            (self.px(-3.3), py(-1.2)),
            (self.px(-3.3), py(-3.0)),
            stroke * 1.12,
            color,
            false,
        );
        r.push_rounded_rect_fill(
            self.px(-5.1),
            py(-4.85),
            self.px(-1.5),
            py(-2.75),
            0.58 * s,
            color,
        );
        let dx = if self.is_list_size() {
            self.px(10.28).floor() + 0.5
        } else {
            self.px(10.28).round()
        };
        let base = py(2.42).floor() + 0.5;
        let radius = (1.25 * s).max(1.96);
        let top = py(-0.36);
        for i in 0..=5 {
            let t = i as f32 * 0.2;
            r.push_disc(
                dx,
                top + 0.48 + t * (base - top - 0.48),
                0.50 + t * (radius - 0.50),
                color,
            );
        }
    }

    pub(super) fn draw_glow_plug(self, r: &mut RibbonBatcher) {
        let Self {
            cx, cy, s, color, ..
        } = self;
        // One continuous resistance wire. Both hanging loops cross the top arch.
        let stroke = (0.90 * s).max(1.28);
        r.push_arc_stroke(
            ArcGeom {
                center: (cx, cy),
                radius: 11.0 * s,
                start_ang: 0.0,
                end_ang: TAU,
            },
            stroke,
            color,
            44,
            false,
        );
        r.begin_path(self.px(-7.16), self.py(-3.9), color);
        r.path_cubic_to(
            (self.px(-3.9), self.py(-6.0)),
            (self.px(-0.96), self.py(-2.5)),
            (self.px(-0.96), self.py(1.22)),
            15,
            color,
        );
        r.path_cubic_to(
            (self.px(-0.96), self.py(5.83)),
            (self.px(-4.3), self.py(5.83)),
            (self.px(-4.3), self.py(1.45)),
            13,
            color,
        );
        r.path_cubic_to(
            (self.px(-4.3), self.py(-1.52)),
            (self.px(-2.60), self.py(-4.65)),
            (cx, self.py(-4.65)),
            14,
            color,
        );
        r.path_cubic_to(
            (self.px(2.60), self.py(-4.65)),
            (self.px(4.3), self.py(-1.52)),
            (self.px(4.3), self.py(1.45)),
            14,
            color,
        );
        r.path_cubic_to(
            (self.px(4.3), self.py(5.83)),
            (self.px(0.96), self.py(5.83)),
            (self.px(0.96), self.py(1.22)),
            13,
            color,
        );
        r.path_cubic_to(
            (self.px(0.96), self.py(-2.5)),
            (self.px(3.9), self.py(-6.0)),
            (self.px(7.16), self.py(-3.9)),
            15,
            color,
        );
        r.stroke_path(stroke, false, true);
    }

    pub(super) fn draw_washer(self, r: &mut RibbonBatcher) {
        let Self {
            cx, cy, s, color, ..
        } = self;
        // Fan-shaped glass with a single blade on the lower pivot.
        let stroke = (0.85 * s).max(1.34);
        r.begin_path(self.px(-10.9), cy, color);
        r.path_quad_to((cx, self.py(-7.7)), (self.px(10.9), cy), 20, color);
        r.stroke_path(stroke, false, true);
        for sign in [-1.0, 1.0] {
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
        let small = self.is_list_size();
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
}
