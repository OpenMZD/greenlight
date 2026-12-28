//! Zero-allocation procedural vector telltale icons and severity color tokens for Vehicle Warnings.
//!
//! Draws crisp ISO-inspired automotive telltales scaled cleanly around `(cx, cy)` using only
//! `RibbonBatcher` vector primitives (zero raster textures, zero heap allocations).

use core::f32::consts::{PI, TAU};

use super::geometry::{ArcGeom, RibbonBatcher};
use crate::state::{WarningIconKind, WarningSeverity};

/// Crimson `#F87171` (Critical spine / telltale) & warm rose `#FCA5A5` (Critical text).
pub(super) const RGB_WARN_CRIT_SPINE: [f32; 3] = [248.0 / 255.0, 113.0 / 255.0, 113.0 / 255.0];
pub(super) const RGB_WARN_CRIT_TEXT: [f32; 3] = [252.0 / 255.0, 165.0 / 255.0, 165.0 / 255.0];

/// Amber `#F59E0B` (Caution spine / telltale) & warm amber `#FDE68A` (Caution text).
pub(super) const RGB_WARN_CAUT_SPINE: [f32; 3] = [245.0 / 255.0, 158.0 / 255.0, 11.0 / 255.0];
pub(super) const RGB_WARN_CAUT_TEXT: [f32; 3] = [253.0 / 255.0, 230.0 / 255.0, 138.0 / 255.0];

/// Sky-ice `#7DD3FC` (Info spine / telltale) & soft ice `#BAE6FD` (Info text).
pub(super) const RGB_WARN_INFO_SPINE: [f32; 3] = [125.0 / 255.0, 211.0 / 255.0, 252.0 / 255.0];
pub(super) const RGB_WARN_INFO_TEXT: [f32; 3] = [186.0 / 255.0, 230.0 / 255.0, 253.0 / 255.0];

/// Returns `(spine_and_icon_rgb, warm_text_rgb)` for a [`WarningSeverity`].
#[inline]
pub(super) const fn warning_severity_palette(sev: WarningSeverity) -> ([f32; 3], [f32; 3]) {
    match sev {
        WarningSeverity::Critical => (RGB_WARN_CRIT_SPINE, RGB_WARN_CRIT_TEXT),
        WarningSeverity::Caution => (RGB_WARN_CAUT_SPINE, RGB_WARN_CAUT_TEXT),
        WarningSeverity::Info => (RGB_WARN_INFO_SPINE, RGB_WARN_INFO_TEXT),
    }
}

/// Push a 2D feathered left-to-right silk wash that melts organically to `0.0` alpha along the
/// top, bottom, and right edges (zero boxy card borders).
#[inline]
pub(super) fn push_horizontal_wash(
    r: &mut RibbonBatcher,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    left_col: [f32; 4],
    right_col: [f32; 4],
) {
    let ym = 0.5 * (y0 + y1);
    let zero_l = [left_col[0], left_col[1], left_col[2], 0.0];
    let zero_r = [right_col[0], right_col[1], right_col[2], 0.0];
    r.push_quad_4col(
        [(x0, y0), (x1, y0), (x0, ym), (x1, ym)],
        [zero_l, zero_r, left_col, right_col],
    );
    r.push_quad_4col(
        [(x0, ym), (x1, ym), (x0, y1), (x1, y1)],
        [left_col, right_col, zero_l, zero_r],
    );
}

/// Draw a procedural vector automotive telltale centered at `(cx, cy)` with nominal bounding box
/// `size × size` pixels (designed on a `24 × 24` unit grid, scaled cleanly by `size / 24.0`).
pub(super) fn push_telltale_icon(
    r: &mut RibbonBatcher,
    kind: WarningIconKind,
    cx: f32,
    cy: f32,
    size: f32,
    stroke_w: f32,
    color: [f32; 4],
) {
    if size <= 1.0 || color[3] <= 0.002 {
        return;
    }
    let c = TelltaleCanvas {
        cx,
        cy,
        s: size / 24.0,
        lw: stroke_w.max(1.2),
        color,
    };
    match kind {
        WarningIconKind::Oil => c.draw_oil(r),
        WarningIconKind::Coolant => c.draw_coolant(r),
        WarningIconKind::Battery => c.draw_battery(r),
        WarningIconKind::Brake => c.draw_brake(r),
        WarningIconKind::Engine => c.draw_engine(r),
        WarningIconKind::Tpms => c.draw_tpms(r),
        WarningIconKind::Fuel => c.draw_fuel(r),
        WarningIconKind::Adas => c.draw_adas(r),
        WarningIconKind::Snowflake => c.draw_snowflake(r),
        WarningIconKind::Washer => c.draw_washer(r),
        WarningIconKind::WarningTriangle => c.draw_warning_triangle(r),
    }
}

#[derive(Clone, Copy)]
struct TelltaleCanvas {
    cx: f32,
    cy: f32,
    s: f32,
    lw: f32,
    color: [f32; 4],
}

impl TelltaleCanvas {
    #[inline]
    fn px(self, x: f32) -> f32 {
        self.cx + x * self.s
    }

    #[inline]
    fn py(self, y: f32) -> f32 {
        self.cy + y * self.s
    }

    fn draw_oil(self, r: &mut RibbonBatcher) {
        let Self { s, lw, color, .. } = self;
        // Classic automotive oil can body + angled spout + rear handle + top filler cap + drop
        r.begin_path(self.px(-6.5), self.py(-1.0), color);
        r.path_line_to(self.px(3.2), self.py(-1.0), color);
        r.path_line_to(self.px(6.4), self.py(-3.8), color);
        r.path_line_to(self.px(10.0), self.py(-2.6), color);
        r.path_line_to(self.px(5.2), self.py(4.2), color);
        r.path_line_to(self.px(-6.0), self.py(4.2), color);
        r.stroke_path(lw, true, true);

        // Rear loop handle
        r.begin_path(self.px(-6.5), self.py(-0.8), color);
        r.path_line_to(self.px(-10.2), self.py(-3.6), color);
        r.path_line_to(self.px(-7.4), self.py(-6.0), color);
        r.path_line_to(self.px(-4.6), self.py(-3.2), color);
        r.stroke_path(lw * 0.92, false, true);

        // Filler cap on top
        r.push_segment(
            (self.px(-2.4), self.py(-4.0)),
            (self.px(1.6), self.py(-4.0)),
            lw,
            color,
            true,
        );
        r.push_segment(
            (self.px(-0.4), self.py(-4.0)),
            (self.px(-0.4), self.py(-1.0)),
            lw,
            color,
            true,
        );

        // Falling oil droplet below spout tip
        r.push_disc(self.px(10.2), self.py(2.8), (1.8 * s).max(1.4), color);
    }

    fn draw_coolant(self, r: &mut RibbonBatcher) {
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

    fn draw_battery(self, r: &mut RibbonBatcher) {
        let Self { s, lw, color, .. } = self;
        // Battery casing + top +/- terminals + minus & plus signs
        r.push_rounded_rect_stroke(
            (self.px(-9.4), self.py(-4.8)),
            (self.px(9.4), self.py(6.8)),
            2.0 * s,
            lw,
            color,
        );
        r.push_segment(
            (self.px(-6.4), self.py(-7.2)),
            (self.px(-3.2), self.py(-7.2)),
            lw,
            color,
            true,
        );
        r.push_segment(
            (self.px(3.2), self.py(-7.2)),
            (self.px(6.4), self.py(-7.2)),
            lw,
            color,
            true,
        );
        r.push_segment(
            (self.px(-4.8), self.py(-7.2)),
            (self.px(-4.8), self.py(-4.8)),
            lw * 0.9,
            color,
            true,
        );
        r.push_segment(
            (self.px(4.8), self.py(-7.2)),
            (self.px(4.8), self.py(-4.8)),
            lw * 0.9,
            color,
            true,
        );
        r.push_segment(
            (self.px(-6.6), self.py(1.0)),
            (self.px(-2.6), self.py(1.0)),
            lw * 0.9,
            color,
            true,
        );
        r.push_segment(
            (self.px(2.6), self.py(1.0)),
            (self.px(6.6), self.py(1.0)),
            lw * 0.9,
            color,
            true,
        );
        r.push_segment(
            (self.px(4.6), self.py(-1.0)),
            (self.px(4.6), self.py(3.0)),
            lw * 0.9,
            color,
            true,
        );
    }

    fn draw_brake(self, r: &mut RibbonBatcher) {
        let Self {
            cx,
            cy,
            s,
            lw,
            color,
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

    fn draw_engine(self, r: &mut RibbonBatcher) {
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
        r.path_line_to(self.px(4.2), self.py(-5.2), color);
        r.path_line_to(self.px(6.2), self.py(-2.6), color);
        r.path_line_to(self.px(9.2), self.py(-2.6), color);
        r.path_line_to(self.px(9.2), self.py(4.0), color);
        r.path_line_to(self.px(6.2), self.py(4.0), color);
        r.path_line_to(self.px(4.4), self.py(6.4), color);
        r.path_line_to(self.px(-4.4), self.py(6.4), color);
        r.path_line_to(self.px(-6.6), self.py(3.4), color);
        r.path_line_to(self.px(-9.2), self.py(3.4), color);
        r.path_line_to(self.px(-9.2), self.py(-2.4), color);
        r.path_line_to(self.px(-6.6), self.py(-2.4), color);
        r.stroke_path(lw, true, true);
    }

    fn draw_tpms(self, r: &mut RibbonBatcher) {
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

    fn draw_fuel(self, r: &mut RibbonBatcher) {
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

    fn draw_adas(self, r: &mut RibbonBatcher) {
        let Self {
            cx, s, lw, color, ..
        } = self;
        // Forward radar wave arcs + vehicle silhouette below
        r.push_arc_stroke(
            ArcGeom {
                center: (cx, self.py(1.0)),
                radius: 5.4 * s,
                start_ang: -PI * 0.78,
                end_ang: -PI * 0.22,
            },
            lw * 0.9,
            color,
            8,
            true,
        );
        r.push_arc_stroke(
            ArcGeom {
                center: (cx, self.py(1.0)),
                radius: 9.4 * s,
                start_ang: -PI * 0.78,
                end_ang: -PI * 0.22,
            },
            lw * 0.9,
            color,
            10,
            true,
        );
        r.push_rounded_rect_stroke(
            (self.px(-7.4), self.py(2.0)),
            (self.px(7.4), self.py(7.6)),
            1.8 * s,
            lw,
            color,
        );
        r.push_segment(
            (self.px(-5.2), self.py(2.0)),
            (self.px(-3.6), self.py(-1.2)),
            lw * 0.9,
            color,
            true,
        );
        r.push_segment(
            (self.px(-3.6), self.py(-1.2)),
            (self.px(3.6), self.py(-1.2)),
            lw * 0.9,
            color,
            true,
        );
        r.push_segment(
            (self.px(3.6), self.py(-1.2)),
            (self.px(5.2), self.py(2.0)),
            lw * 0.9,
            color,
            true,
        );
        r.push_segment(
            (self.px(-5.6), self.py(7.6)),
            (self.px(-5.6), self.py(9.6)),
            lw,
            color,
            true,
        );
        r.push_segment(
            (self.px(5.6), self.py(7.6)),
            (self.px(5.6), self.py(9.6)),
            lw,
            color,
            true,
        );
    }

    fn draw_snowflake(self, r: &mut RibbonBatcher) {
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

    fn draw_washer(self, r: &mut RibbonBatcher) {
        let Self { s, lw, color, .. } = self;
        // Curved windshield glass + twin spray arcs + droplets
        r.begin_path(self.px(-9.4), self.py(-3.8), color);
        r.path_quad_to(
            (self.px(0.0), self.py(-8.2)),
            (self.px(9.4), self.py(-3.8)),
            8,
            color,
        );
        r.path_line_to(self.px(6.4), self.py(5.6), color);
        r.path_quad_to(
            (self.px(0.0), self.py(3.0)),
            (self.px(-6.4), self.py(5.6)),
            8,
            color,
        );
        r.stroke_path(lw, true, true);

        r.begin_path(self.px(0.0), self.py(5.4), color);
        r.path_quad_to(
            (self.px(-3.6), self.py(0.4)),
            (self.px(-4.8), self.py(-2.0)),
            5,
            color,
        );
        r.stroke_path(lw * 0.82, false, true);
        r.begin_path(self.px(0.0), self.py(5.4), color);
        r.path_quad_to(
            (self.px(3.6), self.py(0.4)),
            (self.px(4.8), self.py(-2.0)),
            5,
            color,
        );
        r.stroke_path(lw * 0.82, false, true);
        r.push_disc(self.px(0.0), self.py(-2.2), (1.3 * s).max(1.1), color);
    }

    fn draw_warning_triangle(self, r: &mut RibbonBatcher) {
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
