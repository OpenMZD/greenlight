// SPDX-License-Identifier: GPL-3.0-or-later
//! Turn-by-turn navigation maneuver arrow builder (`push_maneuver_arrow`) on [`RibbonBatcher`].

use std::f32::consts::PI;

use greenlight_maps::HudManeuver;

use super::{Pt, RibbonBatcher};

#[derive(Clone, Copy)]
struct ArrowSpec {
    center: Pt,
    radius: f32,
    stroke: f32,
    head: f32,
    color: [f32; 4],
}

impl RibbonBatcher {
    /// Crisp `36 px` Kodo Obsidian vector maneuver arrow centered at `(cx, cy)` for active TBT.
    pub fn push_maneuver_arrow(
        &mut self,
        cx: f32,
        cy: f32,
        size: f32,
        maneuver: HudManeuver,
        color: [f32; 4],
    ) {
        if color[3] <= 0.005 {
            return;
        }
        let spec = ArrowSpec {
            center: (cx, cy),
            radius: size * 0.5, // 18 px radius for 36 px glyph
            stroke: (size * 0.105).max(3.0),
            head: size * 0.24,
            color,
        };

        match maneuver {
            HudManeuver::Straight | HudManeuver::KeepLeft | HudManeuver::KeepRight => {
                self.push_maneuver_straight(spec, maneuver);
            }
            HudManeuver::Left
            | HudManeuver::SlightLeft
            | HudManeuver::SharpLeft
            | HudManeuver::MergeLeft
            | HudManeuver::Right
            | HudManeuver::SlightRight
            | HudManeuver::SharpRight
            | HudManeuver::MergeRight => {
                self.push_maneuver_turn(spec, maneuver);
            }
            HudManeuver::UTurnLeft | HudManeuver::UTurnRight => {
                self.push_maneuver_uturn(spec, matches!(maneuver, HudManeuver::UTurnRight));
            }
            HudManeuver::RoundaboutExit(_) => self.push_maneuver_roundabout(spec),
            HudManeuver::Arrive => self.push_maneuver_arrive(spec),
            HudManeuver::OffRoute => self.push_maneuver_offroute(spec),
        }
    }

    fn push_arrow_head(&mut self, spec: ArrowSpec, tip: Pt, dir: Pt) {
        let len = (dir.0 * dir.0 + dir.1 * dir.1).sqrt().max(1e-4);
        let ux = dir.0 / len;
        let uy = dir.1 / len;
        let px = -uy;
        let py = ux;
        let bx = tip.0 - ux * spec.head;
        let by = tip.1 - uy * spec.head;
        self.push_segment(
            tip,
            (bx + px * spec.head * 0.72, by + py * spec.head * 0.72),
            spec.stroke,
            spec.color,
            true,
        );
        self.push_segment(
            tip,
            (bx - px * spec.head * 0.72, by - py * spec.head * 0.72),
            spec.stroke,
            spec.color,
            true,
        );
    }

    fn push_maneuver_straight(&mut self, spec: ArrowSpec, maneuver: HudManeuver) {
        let (cx, cy) = spec.center;
        let s = spec.radius;
        let tilt = match maneuver {
            HudManeuver::KeepLeft => -s * 0.28,
            HudManeuver::KeepRight => s * 0.28,
            _ => 0.0,
        };
        let tip = (cx + tilt, cy - s * 0.78);
        self.push_segment((cx, cy + s * 0.82), tip, spec.stroke, spec.color, true);
        self.push_arrow_head(spec, tip, (tilt, -s * 1.6));
    }

    fn push_maneuver_turn(&mut self, spec: ArrowSpec, maneuver: HudManeuver) {
        let (cx, cy) = spec.center;
        let s = spec.radius;
        let is_right = matches!(
            maneuver,
            HudManeuver::Right
                | HudManeuver::SlightRight
                | HudManeuver::SharpRight
                | HudManeuver::MergeRight
        );
        let is_sharp = matches!(maneuver, HudManeuver::SharpLeft | HudManeuver::SharpRight);
        let is_slight = matches!(
            maneuver,
            HudManeuver::SlightLeft
                | HudManeuver::MergeLeft
                | HudManeuver::SlightRight
                | HudManeuver::MergeRight
        );
        let sign = if is_right { 1.0f32 } else { -1.0f32 };
        let (dx, dy) = if is_slight {
            (sign * s * 0.68, -s * 0.72)
        } else if is_sharp {
            (sign * s * 0.76, s * 0.25)
        } else {
            (sign * s * 0.80, -s * 0.24)
        };
        let elbow_y = if is_sharp {
            cy - s * 0.40
        } else {
            cy - s * 0.24
        };
        let stem_x = if is_right {
            cx - s * 0.26
        } else {
            cx + s * 0.26
        };
        let dir_x = if is_right {
            dx + s * 0.26
        } else {
            dx - s * 0.26
        };
        self.push_segment(
            (stem_x, cy + s * 0.82),
            (stem_x, elbow_y),
            spec.stroke,
            spec.color,
            true,
        );
        self.push_segment(
            (stem_x, elbow_y),
            (cx + dx, cy + dy),
            spec.stroke,
            spec.color,
            true,
        );
        self.push_arrow_head(spec, (cx + dx, cy + dy), (dir_x, (cy + dy) - elbow_y));
    }

    fn push_maneuver_uturn(&mut self, spec: ArrowSpec, right: bool) {
        let (cx, cy) = spec.center;
        let s = spec.radius;
        let dir = if right { -1.0f32 } else { 1.0f32 };
        let rx = s * 0.42;
        let top_y = cy - s * 0.36;
        self.push_segment(
            (cx + dir * rx, cy + s * 0.82),
            (cx + dir * rx, top_y),
            spec.stroke,
            spec.color,
            true,
        );
        self.pts_scratch.clear();
        for i in 0..=12 {
            let a = -(i as f32 / 12.0) * PI;
            self.pts_scratch
                .push((cx + dir * a.cos() * rx, top_y + a.sin() * rx, spec.color));
        }
        let half_w = (spec.stroke * 0.5 + 0.75).max(1.0);
        let aa = -(0.75 / half_w).clamp(0.08, 0.35);
        self.extrude_scratch(half_w, aa, false);
        self.push_segment(
            (cx - dir * rx, top_y),
            (cx - dir * rx, cy + s * 0.48),
            spec.stroke,
            spec.color,
            true,
        );
        self.push_arrow_head(spec, (cx - dir * rx, cy + s * 0.48), (0.0, 1.0));
    }

    fn push_maneuver_roundabout(&mut self, spec: ArrowSpec) {
        let (cx, cy) = spec.center;
        let s = spec.radius;
        let r = s * 0.46;
        self.pts_scratch.clear();
        for i in 0..20 {
            let a = (i as f32 / 20.0) * PI * 2.0;
            self.pts_scratch
                .push((cx + a.cos() * r, cy + a.sin() * r, spec.color));
        }
        let half_w = (spec.stroke * 0.5 + 0.75).max(1.0);
        let aa = -(0.75 / half_w).clamp(0.08, 0.35);
        self.extrude_scratch(half_w, aa, true);
        self.push_segment(
            (cx, cy + s * 0.90),
            (cx, cy + r),
            spec.stroke,
            spec.color,
            true,
        );
        self.push_segment(
            (cx + r * 0.70, cy - r * 0.70),
            (cx + s * 0.80, cy - s * 0.80),
            spec.stroke,
            spec.color,
            true,
        );
        self.push_arrow_head(spec, (cx + s * 0.80, cy - s * 0.80), (1.0, -1.0));
    }

    fn push_maneuver_arrive(&mut self, spec: ArrowSpec) {
        let (cx, cy) = spec.center;
        let s = spec.radius;
        // Sculpted destination pin beacon (ring + filled inner jewel)
        let r = s * 0.55;
        self.pts_scratch.clear();
        for i in 0..24 {
            let a = (i as f32 / 24.0) * PI * 2.0;
            self.pts_scratch
                .push((cx + a.cos() * r, cy - s * 0.14 + a.sin() * r, spec.color));
        }
        let half_w = (spec.stroke * 0.5 + 0.75).max(1.0);
        let aa = -(0.75 / half_w).clamp(0.08, 0.35);
        self.extrude_scratch(half_w, aa, true);
        self.push_disc(cx, cy - s * 0.14, r * 0.38, spec.color);
        self.push_segment(
            (cx, cy + s * 0.42),
            (cx, cy + s * 0.82),
            spec.stroke * 0.9,
            spec.color,
            true,
        );
    }

    fn push_maneuver_offroute(&mut self, spec: ArrowSpec) {
        let (cx, cy) = spec.center;
        let s = spec.radius;
        // Circular reroute arc with arrowhead
        let r = s * 0.56;
        self.pts_scratch.clear();
        for i in 0..=18 {
            let a = -PI * 0.20 + (i as f32 / 18.0) * PI * 1.45;
            self.pts_scratch
                .push((cx + a.cos() * r, cy + a.sin() * r, spec.color));
        }
        let half_w = (spec.stroke * 0.5 + 0.75).max(1.0);
        let aa = -(0.75 / half_w).clamp(0.08, 0.35);
        self.extrude_scratch(half_w, aa, false);
        let end_a = -PI * 0.20 + PI * 1.45;
        self.push_arrow_head(
            spec,
            (cx + end_a.cos() * r, cy + end_a.sin() * r),
            (-end_a.sin(), end_a.cos()),
        );
    }
}
