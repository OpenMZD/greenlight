// SPDX-License-Identifier: GPL-3.0-or-later
//! Powertrain & electrical warning telltale icons (Oil, Glow Plug, Coolant, Battery, Engine, Fuel).

use core::f32::consts::TAU;

use super::TelltaleCanvas;
use crate::renderer::geometry::{ArcGeom, RibbonBatcher};

impl TelltaleCanvas {
    pub(super) fn draw_oil(self, r: &mut RibbonBatcher) {
        let Self {
            cy, size, s, color, ..
        } = self;
        // Angled handle and shallow spout. Use round joins so the switchbacks stay intact.
        // Make taller negative spaces in the list, where the can is only 26 px across.
        let sy = s * if size < 34.0 { 1.26 } else { 1.10 };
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
        let dx = if size < 34.0 {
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

    pub(super) fn draw_coolant(self, r: &mut RibbonBatcher) {
        let Self { s, lw, color, .. } = self;
        // Thermometer stem + bulb + 3 graduated marks + wavy coolant horizon
        r.push_segment(
            (self.px(0.0), self.py(-9.0)),
            (self.px(0.0), self.py(3.2)),
            lw,
            color,
            true,
        );
        r.push_disc(self.px(0.0), self.py(4.6), (2.4 * s).max(1.8), color);
        for &ty in &[-6.2f32, -3.2, -0.2] {
            r.push_segment(
                (self.px(2.4), self.py(ty)),
                (self.px(5.8), self.py(ty)),
                lw * 0.85,
                color,
                true,
            );
        }
        // Twin coolant waves underneath
        for &(wy, hw) in &[(7.2f32, 9.5f32), (10.0f32, 7.2f32)] {
            r.begin_path(self.px(-hw), self.py(wy), color);
            r.path_quad_to(
                (self.px(-hw * 0.5), self.py(wy - 1.8)),
                (self.px(0.0), self.py(wy)),
                4,
                color,
            );
            r.path_quad_to(
                (self.px(hw * 0.5), self.py(wy + 1.8)),
                (self.px(hw), self.py(wy)),
                4,
                color,
            );
            r.stroke_path(lw * 0.85, false, true);
        }
    }

    pub(super) fn draw_battery(self, r: &mut RibbonBatcher) {
        let Self { s, lw, color, .. } = self;
        // Battery casing + top +/- terminals + minus & plus signs
        r.push_rounded_rect_stroke(
            (self.px(-9.4), self.py(-4.8)),
            (self.px(9.4), self.py(6.8)),
            2.0 * s,
            lw,
            color,
        );
        for (p0, p1, w) in [
            ((-6.4, -7.2), (-3.2, -7.2), lw),
            ((3.2, -7.2), (6.4, -7.2), lw),
            ((-4.8, -7.2), (-4.8, -4.8), lw * 0.9),
            ((4.8, -7.2), (4.8, -4.8), lw * 0.9),
            ((-6.6, 1.0), (-2.6, 1.0), lw * 0.9),
            ((2.6, 1.0), (6.6, 1.0), lw * 0.9),
            ((4.6, -1.0), (4.6, 3.0), lw * 0.9),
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

    pub(super) fn draw_engine(self, r: &mut RibbonBatcher) {
        let Self { lw, color, .. } = self;
        // Classic MIL engine block outline + top air cleaner cap
        r.push_segment(
            (self.px(-3.6), self.py(-8.2)),
            (self.px(3.6), self.py(-8.2)),
            lw,
            color,
            true,
        );
        r.push_segment(
            (self.px(0.0), self.py(-8.2)),
            (self.px(0.0), self.py(-5.2)),
            lw,
            color,
            true,
        );
        r.begin_path(self.px(-6.2), self.py(-5.2), color);
        for &(x, y) in &[
            (4.2, -5.2),
            (6.2, -2.6),
            (9.2, -2.6),
            (9.2, 4.0),
            (6.2, 4.0),
            (4.4, 6.4),
            (-4.4, 6.4),
            (-6.6, 3.4),
            (-9.2, 3.4),
            (-9.2, -2.4),
            (-6.6, -2.4),
        ] {
            r.path_line_to(self.px(x), self.py(y), color);
        }
        r.stroke_path(lw, true, true);
    }

    pub(super) fn draw_fuel(self, r: &mut RibbonBatcher) {
        let Self { s, lw, color, .. } = self;
        // Fuel dispenser body + window + base + nozzle hose
        r.push_rounded_rect_stroke(
            (self.px(-6.8), self.py(-8.2)),
            (self.px(3.2), self.py(8.4)),
            1.8 * s,
            lw,
            color,
        );
        r.push_rounded_rect_stroke(
            (self.px(-4.4), self.py(-5.6)),
            (self.px(0.8), self.py(-1.4)),
            0.8 * s,
            lw * 0.8,
            color,
        );
        r.push_segment(
            (self.px(-8.4), self.py(8.4)),
            (self.px(4.8), self.py(8.4)),
            lw,
            color,
            true,
        );
        r.begin_path(self.px(3.2), self.py(-2.2), color);
        r.path_line_to(self.px(6.4), self.py(-2.2), color);
        r.path_line_to(self.px(6.4), self.py(4.8), color);
        r.path_quad_to(
            (self.px(9.2), self.py(4.8)),
            (self.px(9.2), self.py(1.6)),
            4,
            color,
        );
        r.path_line_to(self.px(9.2), self.py(-4.6), color);
        r.path_line_to(self.px(6.6), self.py(-7.4), color);
        r.stroke_path(lw * 0.9, false, true);
    }
}
