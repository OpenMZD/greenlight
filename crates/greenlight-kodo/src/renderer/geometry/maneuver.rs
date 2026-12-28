// SPDX-License-Identifier: GPL-3.0-or-later
//! Turn-by-turn geometry for the map overlay (`push_maneuver_arrow`) on [`RibbonBatcher`].

use core::f32::consts::{FRAC_1_SQRT_2, PI};

use greenlight_maps::HudManeuver;

use super::{ArcGeom, Pt, RibbonBatcher};

#[derive(Clone, Copy)]
struct ManeuverCanvas {
    cx: f32,
    cy: f32,
    s: f32,
    hand: f32,
    stroke: f32,
    color: [f32; 4],
    muted: [f32; 4],
}

impl ManeuverCanvas {
    #[inline]
    fn x(self, v: f32) -> f32 {
        self.cx + self.hand * self.s * v
    }

    #[inline]
    fn y(self, v: f32) -> f32 {
        self.cy + self.s * v
    }

    #[inline]
    fn pt(self, vx: f32, vy: f32) -> Pt {
        (self.x(vx), self.y(vy))
    }
}

impl RibbonBatcher {
    /// Draw on a 38 px grid. A mirrored path keeps either handedness at the same optical weight.
    pub fn push_maneuver_arrow(
        &mut self,
        cx: f32,
        cy: f32,
        size: f32,
        maneuver: HudManeuver,
        color: [f32; 4],
    ) {
        if color[3] <= 0.005 || size <= 0.0 {
            return;
        }
        use HudManeuver::*;
        let s = size / 38.0;
        let hand = if matches!(
            maneuver,
            Left | KeepLeft | SlightLeft | SharpLeft | MergeLeft | UTurnLeft
        ) {
            -1.0
        } else {
            1.0
        };
        let c = ManeuverCanvas {
            cx,
            cy,
            s,
            hand,
            stroke: 4.4 * s,
            color,
            muted: [color[0], color[1], color[2], color[3] * 0.46],
        };
        match maneuver {
            Straight => {
                self.push_segment((cx, c.y(15.0)), (cx, c.y(-10.0)), c.stroke, c.color, true);
                self.push_maneuver_head(c, (0.0, -17.0), (0.0, -1.0));
            }
            KeepLeft | KeepRight => self.push_maneuver_keep(c),
            SlightLeft | SlightRight => self.push_maneuver_slight(c),
            Left | Right => self.push_maneuver_turn(c),
            SharpLeft | SharpRight => self.push_maneuver_sharp(c),
            MergeLeft | MergeRight => self.push_maneuver_merge(c),
            UTurnLeft | UTurnRight => self.push_maneuver_uturn(c),
            RoundaboutExit(exit) => self.push_maneuver_roundabout(c, exit),
            Arrive => self.push_maneuver_arrive(c),
            OffRoute => self.push_maneuver_off_route(c),
        }
    }

    /// Short concave shoulders leave the shaft visible right up to the point.
    fn push_maneuver_head(&mut self, c: ManeuverCanvas, tip: Pt, dir: Pt) {
        let (tx, ty) = tip;
        let (ux, uy) = dir;
        let at = |d: f32, v: f32| c.pt(tx - d * ux - v * uy, ty - d * uy + v * ux);
        let points = [at(0.0, 0.0), at(10.3, 7.3), at(8.7, 0.0), at(10.3, -7.3)];
        self.push_convex_poly(&points, c.color);
        for (p, q) in points.iter().zip(points.iter().cycle().skip(1)) {
            self.push_segment(*p, *q, c.s * 1.35, c.color, true);
        }
    }

    fn push_maneuver_keep(&mut self, c: ManeuverCanvas) {
        // A fork separates a keep instruction from a single gentle turn.
        self.begin_path(c.x(-11.5), c.y(-12.0), c.muted);
        self.path_line_to(c.x(-3.2), c.y(-3.7), c.muted);
        self.path_quad_to((c.cx, c.y(-0.5)), (c.cx, c.y(5.5)), 6, c.muted);
        self.stroke_path(c.stroke * 0.82, false, true);

        self.begin_path(c.cx, c.y(15.0), c.color);
        self.path_line_to(c.cx, c.y(6.0), c.color);
        self.path_quad_to((c.cx, c.y(-0.4)), c.pt(4.0, -4.4), 7, c.color);
        self.path_line_to(c.x(9.0), c.y(-9.4), c.color);
        self.stroke_path(c.stroke, false, true);
        self.push_maneuver_head(c, (14.0, -14.4), (FRAC_1_SQRT_2, -FRAC_1_SQRT_2));
    }

    fn push_maneuver_slight(&mut self, c: ManeuverCanvas) {
        self.begin_path(c.x(-8.8), c.y(15.0), c.color);
        self.path_line_to(c.x(-8.8), c.y(6.8), c.color);
        self.path_quad_to(c.pt(-8.8, 1.8), c.pt(-4.3, -2.7), 7, c.color);
        self.path_line_to(c.x(4.2), c.y(-11.2), c.color);
        self.stroke_path(c.stroke, false, true);
        self.push_maneuver_head(c, (9.0, -16.0), (FRAC_1_SQRT_2, -FRAC_1_SQRT_2));
    }

    fn push_maneuver_turn(&mut self, c: ManeuverCanvas) {
        self.begin_path(c.x(-11.0), c.y(14.5), c.color);
        self.path_line_to(c.x(-11.0), c.y(1.0), c.color);
        self.path_quad_to(c.pt(-11.0, -7.0), c.pt(-3.0, -7.0), 8, c.color);
        self.path_line_to(c.x(9.5), c.y(-7.0), c.color);
        self.stroke_path(c.stroke, false, true);
        self.push_maneuver_head(c, (16.0, -7.0), (1.0, 0.0));
    }

    fn push_maneuver_sharp(&mut self, c: ManeuverCanvas) {
        self.begin_path(c.x(-11.5), c.y(14.0), c.color);
        self.path_line_to(c.x(-11.5), c.y(-5.0), c.color);
        self.path_cubic_to(
            c.pt(-11.5, -14.0),
            c.pt(-4.8, -16.8),
            c.pt(1.4, -10.6),
            13,
            c.color,
        );
        self.path_line_to(c.x(10.0), c.y(-2.0), c.color);
        self.stroke_path(c.stroke, false, true);
        self.push_maneuver_head(c, (15.0, 3.0), (FRAC_1_SQRT_2, FRAC_1_SQRT_2));
    }

    fn push_maneuver_merge(&mut self, c: ManeuverCanvas) {
        // The existing lane stays subdued. The entering lane curves into it.
        self.push_segment(
            c.pt(6.0, 15.0),
            c.pt(6.0, -4.0),
            c.stroke * 0.84,
            c.muted,
            true,
        );
        self.begin_path(c.x(-11.0), c.y(15.0), c.color);
        self.path_cubic_to(
            c.pt(-11.0, 3.0),
            c.pt(6.0, 3.0),
            c.pt(6.0, -8.4),
            14,
            c.color,
        );
        self.path_line_to(c.x(6.0), c.y(-10.0), c.color);
        self.stroke_path(c.stroke, false, true);
        self.push_maneuver_head(c, (6.0, -17.0), (0.0, -1.0));
    }

    fn push_maneuver_uturn(&mut self, c: ManeuverCanvas) {
        self.begin_path(c.x(-11.0), c.y(15.0), c.color);
        self.path_line_to(c.x(-11.0), c.y(-5.5), c.color);
        self.path_cubic_to(
            c.pt(-11.0, -18.5),
            c.pt(7.5, -18.5),
            c.pt(7.5, -5.5),
            20,
            c.color,
        );
        self.path_line_to(c.x(7.5), c.y(6.4), c.color);
        self.stroke_path(c.stroke, false, true);
        self.push_maneuver_head(c, (7.5, 13.4), (0.0, 1.0));
    }

    fn push_maneuver_roundabout(&mut self, c: ManeuverCanvas, exit: u8) {
        // Three circulating arrows enclose the exit number without assigning an exit bearing.
        let radius = if (1..=9).contains(&exit) { 16.4 } else { 18.0 };
        for i in 0..3 {
            let end = -PI * 0.5 + (i as f32) * PI * 2.0 / 3.0;
            let begin = end + PI * 2.0 / 3.0 - 0.245;
            self.push_arc_stroke(
                ArcGeom {
                    center: (c.cx, c.cy),
                    radius: radius * c.s,
                    start_ang: begin,
                    end_ang: end + 0.29,
                },
                3.0 * c.s,
                c.color,
                15,
                true,
            );
            let pt = |a: f32, r: f32| c.pt(r * a.cos(), r * a.sin());
            let p = pt(end, radius);
            let l = pt(end + 0.455, radius - 3.8);
            let r = pt(end + 0.39, radius + 4.2);
            self.push_convex_poly(&[p, l, r], c.color);
            self.push_segment(p, l, c.s, c.color, true);
            self.push_segment(p, r, c.s, c.color, true);
        }
    }

    fn push_maneuver_arrive(&mut self, c: ManeuverCanvas) {
        self.begin_path(c.cx, c.y(16.0), c.color);
        self.path_cubic_to(
            c.pt(-4.0, 11.0),
            c.pt(-12.3, 3.0),
            c.pt(-12.3, -4.3),
            12,
            c.color,
        );
        self.path_cubic_to(
            c.pt(-12.3, -20.1),
            c.pt(12.3, -20.1),
            c.pt(12.3, -4.3),
            18,
            c.color,
        );
        self.path_cubic_to(
            c.pt(12.3, 3.0),
            c.pt(4.0, 11.0),
            (c.cx, c.y(16.0)),
            12,
            c.color,
        );
        self.stroke_path(3.7 * c.s, false, true);
        self.push_disc(c.cx, c.y(-4.3), c.s * 4.4, c.color);
    }

    fn push_maneuver_off_route(&mut self, c: ManeuverCanvas) {
        // A broken course and a warning mark, without a false turn instruction.
        self.push_arc_stroke(
            ArcGeom {
                center: c.pt(-12.0, 11.8),
                radius: 4.4 * c.s,
                start_ang: 0.0,
                end_ang: 2.0 * PI,
            },
            c.s * 3.1,
            c.color,
            20,
            false,
        );
        self.begin_path(c.x(-12.0), c.y(7.4), c.color);
        self.path_line_to(c.x(-12.0), c.y(5.6), c.color);
        self.path_cubic_to(
            c.pt(-12.0, -4.3),
            c.pt(1.0, -3.0),
            c.pt(1.0, -14.6),
            14,
            c.color,
        );
        self.stroke_path(c.s * 3.7, false, true);
        for i in 0..3 {
            let h = -1.5 - 7.0 * i as f32;
            self.push_segment(
                c.pt(-12.0, h),
                c.pt(-12.0, h - 2.0),
                3.0 * c.s,
                c.muted,
                true,
            );
        }
        self.push_segment(c.pt(12.0, -8.0), c.pt(12.0, 4.0), 4.35 * c.s, c.color, true);
        self.push_disc(c.x(12.0), c.y(12.2), 2.65 * c.s, c.color);
    }
}
