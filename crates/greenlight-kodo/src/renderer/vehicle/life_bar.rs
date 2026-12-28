// SPDX-License-Identifier: GPL-3.0-or-later
//! Maintenance silk life bar with 10-tick graduations, glow, orb, and overdue pulse.

use super::maint_palette;
use crate::renderer::geometry::RibbonBatcher;
use crate::state::{MaintenanceHealth, MaintenanceServiceEval};
use crate::tokens::{RGB_WHITE, rgba};

/// Silk life-bar placement and animation state for Maintenance rows and inline editor.
pub(super) struct MaintLifeBarSpec {
    pub(super) x0: f32,
    pub(super) x1: f32,
    pub(super) y: f32,
    pub(super) focused: bool,
    pub(super) time_s: f32,
    pub(super) reset_wave: f32,
}

/// Draw the silk life bar with 10-tick graduations, glow, orb, and overdue pulse.
pub(super) fn push_maint_life_bar(
    r: &mut RibbonBatcher,
    eval: &MaintenanceServiceEval,
    spec: &MaintLifeBarSpec,
    vis: f32,
    day_boost: f32,
) {
    let (x0, x1, y) = (spec.x0, spec.x1, spec.y);
    let focused = spec.focused;
    let reset_wave = spec.reset_wave;
    let pal = maint_palette(eval.health);
    let pulse = if eval.health == MaintenanceHealth::Overdue {
        0.5 + 0.5 * (spec.time_s * 4.6).sin()
    } else {
        0.0
    };
    // 10 graduations below track
    for i in 0..=10 {
        let tx = x0 + (i as f32 / 10.0) * (x1 - x0);
        let major = i == 0 || i == 5 || i == 10;
        r.push_segment(
            (tx, y + 5.0),
            (tx, y + if major { 10.0 } else { 8.0 }),
            if major { 1.4 } else { 1.1 },
            [1.0, 1.0, 1.0, (if major { 0.30 } else { 0.19 }) * vis],
            false,
        );
    }
    // Base silk rail
    r.push_segment(
        (x0, y),
        (x1, y),
        if focused { 3.0 } else { 2.2 },
        [1.0, 1.0, 1.0, 0.14 * vis],
        true,
    );
    if !eval.enabled {
        return;
    }
    if eval.health == MaintenanceHealth::Overdue {
        let g_col = rgba(pal.main, ((0.14 + 0.14 * pulse) * vis * day_boost).min(1.0));
        r.begin_path(x0, y, g_col);
        r.path_line_to(x1, y, g_col);
        r.stroke_path_glow(7.5, 0.28, false);
        r.push_segment(
            (x0, y),
            (x1, y),
            if focused { 3.2 } else { 2.4 },
            rgba(pal.main, ((0.78 + 0.22 * pulse) * vis).min(1.0)),
            true,
        );
    } else if eval.life_frac > 0.005 {
        let fx = x0 + eval.life_frac.max(0.02) * (x1 - x0);
        let glow_a = (if focused { 0.22 } else { 0.12 }) * vis * day_boost;
        let g_col = rgba(pal.main, glow_a.min(1.0));
        r.begin_path(x0, y, g_col);
        r.path_line_to(fx, y, g_col);
        r.stroke_path_glow(8.5 + reset_wave * 5.0, 0.26, false);

        let core_a = (if focused { 1.0 } else { 0.80 }) * vis;
        r.push_segment_grad(
            (x0, y),
            (fx, y),
            if focused { 3.4 } else { 2.5 },
            rgba(pal.main, (0.42 * core_a).min(1.0)),
            rgba(pal.main, core_a.min(1.0)),
        );
        r.push_disc(
            x0,
            y,
            if focused { 1.7 } else { 1.25 },
            rgba(pal.main, (0.42 * core_a).min(1.0)),
        );
        r.push_radial_glow(
            fx,
            y,
            12.0 + reset_wave * 8.0,
            0.22,
            rgba(pal.main, (0.60 * vis * day_boost).min(1.0)),
        );
        r.push_disc(fx, y, if focused { 4.2 } else { 3.2 }, rgba(RGB_WHITE, vis));
    }
}
