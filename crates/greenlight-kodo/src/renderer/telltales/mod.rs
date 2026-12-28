// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-allocation procedural vector telltale icons and severity color tokens for Vehicle Warnings.
//!
//! Draws crisp ISO-inspired automotive telltales scaled cleanly around `(cx, cy)` using only
//! `RibbonBatcher` vector primitives (zero raster textures, zero heap allocations).

mod chassis;
mod powertrain;

use super::geometry::RibbonBatcher;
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
        size,
        s: size / 24.0,
        lw: stroke_w.max(1.2),
        color,
    };
    match kind {
        WarningIconKind::Oil => c.draw_oil(r),
        WarningIconKind::GlowPlug => c.draw_glow_plug(r),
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
pub(super) struct TelltaleCanvas {
    pub(super) cx: f32,
    pub(super) cy: f32,
    pub(super) size: f32,
    pub(super) s: f32,
    pub(super) lw: f32,
    pub(super) color: [f32; 4],
}

impl TelltaleCanvas {
    #[inline]
    pub(super) fn px(self, x: f32) -> f32 {
        self.cx + x * self.s
    }

    #[inline]
    pub(super) fn py(self, y: f32) -> f32 {
        self.cy + y * self.s
    }
}
