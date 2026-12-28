// SPDX-License-Identifier: GPL-3.0-or-later
//! Clean single-pass silk life bar for full-width Maintenance rows and focused editor.

use super::{RGB_EMERALD_BRIGHT, maint_palette};
use crate::renderer::geometry::RibbonBatcher;
use crate::state::{MaintenanceHealth, MaintenanceServiceEval};
use crate::tokens::{RGB_WHITE, rgba};

/// Silk life-bar placement and animation state for Maintenance rows and focused editor.
pub(super) struct MaintLifeBarSpec {
    pub(super) x0: f32,
    pub(super) x1: f32,
    pub(super) y: f32,
    pub(super) focused: bool,
    pub(super) time_s: f32,
    pub(super) reset_wave: f32,
}

/// Draw a clean, calm, single-pass silk life bar with zero stacked glow overdraw.
pub(super) fn push_maint_life_bar(
    r: &mut RibbonBatcher,
    eval: &MaintenanceServiceEval,
    spec: &MaintLifeBarSpec,
    vis: f32,
    day_boost: f32,
) {
    if !eval.enabled {
        return;
    }
    let (x0, x1, y) = (spec.x0, spec.x1, spec.y);
    let focused = spec.focused;
    let reset_wave = spec.reset_wave.clamp(0.0, 1.0);
    let pal = maint_palette(eval.health);
    let track_w = if focused { 3.4 } else { 2.6 };

    // Base silk rail
    r.push_segment((x0, y), (x1, y), track_w, [1.0, 1.0, 1.0, 0.14 * vis], true);

    if eval.health == MaintenanceHealth::Overdue {
        let pulse = 0.5 + 0.5 * (spec.time_s * 4.2).sin();
        r.push_segment(
            (x0, y),
            (x1, y),
            track_w + 0.4,
            rgba(pal.main, ((0.76 + 0.24 * pulse) * vis * day_boost).min(1.0)),
            true,
        );
        return;
    }

    if eval.life_frac > 0.005 {
        let fx = x0 + eval.life_frac.clamp(0.02, 1.0) * (x1 - x0);
        let fill_rgb = if reset_wave > 0.05 {
            [
                pal.main[0] + (RGB_EMERALD_BRIGHT[0] - pal.main[0]) * reset_wave,
                pal.main[1] + (RGB_EMERALD_BRIGHT[1] - pal.main[1]) * reset_wave,
                pal.main[2] + (RGB_EMERALD_BRIGHT[2] - pal.main[2]) * reset_wave,
            ]
        } else {
            pal.main
        };
        let core_a = ((if focused { 0.96 } else { 0.78 }) * vis * day_boost).min(1.0);
        r.push_segment_grad(
            (x0, y),
            (fx, y),
            track_w + 0.4,
            rgba(fill_rgb, (0.48 * core_a).min(1.0)),
            rgba(fill_rgb, core_a),
        );
        r.push_disc(
            fx,
            y,
            if focused { 4.0 } else { 3.0 },
            rgba(RGB_WHITE, (0.94 * vis).min(1.0)),
        );
    }
}
