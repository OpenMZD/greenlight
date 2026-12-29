// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-allocation 3D-projected Kodo ribbon overlays anchored to `.glcar` metadata:
//! - Maintenance `Oil Change` inline-4 glowing engine bars around `engine_bay_anchor`
//! - Maintenance `Tire Rotation` ground-plane contact pads and curved flank flow rails
//! - Subtle optical exterior lamp blooms at `lamp_bloom_anchors` (suppressed in Mode B Ghost)
//! - Soft Maintenance obsidian seam scrim protecting the right-hand 4-row column and editor

use core::f32::consts::PI;

use super::Vehicle3dActiveFrame;
use super::math::project_world_to_screen;
use crate::glcar::{
    LAMP_ANCHOR_CHMSL, LAMP_ANCHOR_FOG_L, LAMP_ANCHOR_FOG_R, LAMP_ANCHOR_FRONT_L,
    LAMP_ANCHOR_FRONT_R, LAMP_ANCHOR_REAR_L, LAMP_ANCHOR_REAR_R,
};
use crate::renderer::geometry::RibbonBatcher;
use crate::state::KodoFrameState;
use crate::{SCREEN_H, SCREEN_W};

/// Subtle optical blooms at `.glcar` `lamp_bloom_anchors`, gated strictly by camera facing
/// direction and suppressed to `0.0` during Mode B Horizon Ghost.
pub(in crate::renderer) fn push_3d_lamp_blooms(
    rb: &mut RibbonBatcher,
    active: &Vehicle3dActiveFrame,
    f: &KodoFrameState,
    day_boost: f32,
) {
    let bloom_gate = active.car_alpha * (1.0 - active.ghost);
    if bloom_gate <= 0.05 {
        return;
    }
    let [cdx, _, cdz] = active.cam.cam_dir;
    let pitch = f.vehicle_3d.pitch;
    let top_fade = if pitch > 1.05 {
        (1.0 - (pitch - 1.05) * 1.4).max(0.28)
    } else {
        1.0
    };
    let v3 = &f.vehicle_3d;

    // Front headlamps (low / high beam)
    if v3.headlight > 0.02 && cdz > -0.15 {
        let f_dir = ((cdz + 0.18) / 0.42).clamp(0.0, 1.0);
        let h_pow = v3.headlight.min(1.55);
        let hi_extra = (h_pow - 1.0).max(0.0);
        for (slot, side) in [(LAMP_ANCHOR_FRONT_L, -1.0f32), (LAMP_ANCHOR_FRONT_R, 1.0)] {
            if let Some(pos) = active_lamp_anchor(active, slot)
                && let Some([sx, sy, cw]) = project_world_to_screen(pos, &active.cam.mvp)
            {
                let s_gain = ((side * cdx + 0.85) / 0.65).clamp(0.0, 1.0);
                let sc_dist = 6.8 / cw.max(3.5);
                let r_outer = (15.0 + 18.0 * hi_extra) * sc_dist;
                let base_a = f_dir * s_gain * top_fade * h_pow.min(1.55) * bloom_gate * day_boost;
                rb.push_radial_glow(
                    sx,
                    sy,
                    r_outer,
                    0.095,
                    [
                        186.0 / 255.0,
                        230.0 / 255.0,
                        253.0 / 255.0,
                        ((0.28 + 0.20 * hi_extra) * base_a).min(1.0),
                    ],
                );
                rb.push_radial_glow(
                    sx,
                    sy,
                    r_outer * 0.44,
                    0.18,
                    [
                        245.0 / 255.0,
                        252.0 / 255.0,
                        1.0,
                        ((0.42 + 0.24 * hi_extra) * base_a).min(1.0),
                    ],
                );
            }
        }
    }

    // Front fog lamps
    if v3.fog > 0.02 && cdz > -0.15 && pitch < 0.85 {
        let f_dir = ((cdz + 0.16) / 0.42).clamp(0.0, 1.0);
        for (slot, side) in [(LAMP_ANCHOR_FOG_L, -1.0f32), (LAMP_ANCHOR_FOG_R, 1.0)] {
            if let Some(pos) = active_lamp_anchor(active, slot)
                && let Some([sx, sy, cw]) = project_world_to_screen(pos, &active.cam.mvp)
            {
                let s_gain = ((side * cdx + 0.85) / 0.65).clamp(0.0, 1.0);
                let r = 16.0 * (6.8 / cw.max(3.5));
                let a = (0.44 * f_dir * s_gain * v3.fog * bloom_gate * day_boost).min(1.0);
                rb.push_radial_glow(sx, sy, r, 0.12, [224.0 / 255.0, 244.0 / 255.0, 1.0, a]);
            }
        }
    }

    // Rear taillights + CHMSL brake bar
    let rear_lvl = v3.taillight.max(v3.brake);
    if rear_lvl > 0.02 && cdz < 0.18 {
        let r_dir = ((-cdz + 0.18) / 0.40).clamp(0.0, 1.0);
        let brk_scale = 1.0 + 0.50 * v3.brake;
        let brk_alpha = 1.0 + 0.55 * v3.brake;
        for (slot, side) in [(LAMP_ANCHOR_REAR_L, -1.0f32), (LAMP_ANCHOR_REAR_R, 1.0)] {
            if let Some(pos) = active_lamp_anchor(active, slot)
                && let Some([sx, sy, cw]) = project_world_to_screen(pos, &active.cam.mvp)
            {
                let s_gain = ((side * cdx + 0.88) / 0.64).clamp(0.0, 1.0);
                let sc_dist = 6.8 / cw.max(3.5);
                let a = (0.34
                    * brk_alpha
                    * r_dir
                    * s_gain
                    * top_fade
                    * rear_lvl
                    * bloom_gate
                    * day_boost)
                    .min(1.0);
                rb.push_radial_glow(
                    sx,
                    sy,
                    22.0 * brk_scale * sc_dist,
                    0.10,
                    [235.0 / 255.0, 22.0 / 255.0, 26.0 / 255.0, a],
                );
            }
        }
        if v3.brake > 0.02
            && cdz < 0.15
            && let Some(pos) = active_lamp_anchor(active, LAMP_ANCHOR_CHMSL)
            && let Some([sx, sy, cw]) = project_world_to_screen(pos, &active.cam.mvp)
        {
            let ch_dir = ((-cdz + 0.15) / 0.35).clamp(0.0, 1.0);
            let r = 19.0 * (6.8 / cw.max(3.5));
            let a = (0.50 * v3.brake * ch_dir * bloom_gate * day_boost).min(1.0);
            rb.push_radial_glow(
                sx,
                sy,
                r,
                0.12,
                [245.0 / 255.0, 32.0 / 255.0, 28.0 / 255.0, a],
            );
        }
    }
}

/// 3D-tracked recessed sub-surface inline-4 engine bars anchored at `engine_bay_anchor` for
/// `Maintenance -> Oil Change`.
pub(in crate::renderer) fn push_3d_oil_engine_bars(
    rb: &mut RibbonBatcher,
    active: &Vehicle3dActiveFrame,
    f: &KodoFrameState,
    day_boost: f32,
) {
    let oil_w = f.vehicle_3d.oil_glow * active.car_alpha * (1.0 - active.ghost);
    if oil_w <= 0.02 {
        return;
    }
    let top_gate = ((active.cam.cam_dir[1] + 0.05) / 0.45).clamp(0.0, 1.0);
    let pulse = (0.78 + 0.22 * (f.time_s * 2.8).sin()) * oil_w * top_gate;
    if pulse <= 0.01 {
        return;
    }

    let anchor = active.engine_bay_anchor;
    if let Some([bx, by, _]) = project_world_to_screen(anchor, &active.cam.mvp) {
        rb.push_radial_glow(
            bx,
            by,
            46.0,
            0.05,
            [
                56.0 / 255.0,
                189.0 / 255.0,
                248.0 / 255.0,
                (0.24 * pulse * day_boost).min(1.0),
            ],
        );
    }

    let glow_col = [
        56.0 / 255.0,
        189.0 / 255.0,
        248.0 / 255.0,
        (0.34 * pulse * day_boost).min(1.0),
    ];
    let core_col = [
        186.0 / 255.0,
        230.0 / 255.0,
        253.0 / 255.0,
        (0.92 * pulse * day_boost).min(1.0),
    ];
    for x_off in [-0.19f32, -0.064, 0.064, 0.19] {
        let p_front = [anchor[0] + x_off, anchor[1] - 0.025, anchor[2] + 0.20];
        let p_rear = [anchor[0] + x_off, anchor[1] + 0.040, anchor[2] - 0.18];
        if let (Some([fx, fy, _]), Some([rx, ry, _])) = (
            project_world_to_screen(p_front, &active.cam.mvp),
            project_world_to_screen(p_rear, &active.cam.mvp),
        ) {
            rb.push_segment((fx, fy), (rx, ry), 5.6, glow_col, true);
            rb.push_segment((fx, fy), (rx, ry), 2.0, core_col, true);
        }
    }
}

/// 3D-projected ground-plane tire contact pads and animated curved flank rotation flow rails on
/// `y = 0.0` (drawn immediately before the opaque 3D car so the chassis occludes the far rail).
pub(super) fn push_3d_tire_floor_rails(
    rb: &mut RibbonBatcher,
    active: &Vehicle3dActiveFrame,
    time_s: f32,
    vis: f32,
    day_boost: f32,
) {
    let mut track_half_w = 0.78f32;
    let mut front_z = 1.30f32;
    let mut rear_z = -1.40f32;
    let mut has_bounds = false;

    for wc in active.wheel_centers {
        let ax = wc[0].abs();
        if !has_bounds {
            track_half_w = ax;
            front_z = wc[2];
            rear_z = wc[2];
            has_bounds = true;
        } else {
            track_half_w = track_half_w.max(ax);
            front_z = front_z.max(wc[2]);
            rear_z = rear_z.min(wc[2]);
        }
        if let Some([sx, sy, cw]) = project_world_to_screen([wc[0], 0.0, wc[2]], &active.cam.mvp) {
            let rx = 24.0 * (8.5 / cw.max(3.5));
            let ry = (rx * 0.42).max(6.0);
            rb.push_gaussian_aura(
                sx,
                sy,
                rx,
                ry,
                [
                    56.0 / 255.0,
                    189.0 / 255.0,
                    248.0 / 255.0,
                    (0.34 * vis * day_boost).min(1.0),
                ],
            );
        }
    }

    let z_hi = (front_z - 0.16).max(rear_z + 0.40);
    let z_lo = (rear_z + 0.16).min(z_hi - 0.40);
    let base_x = track_half_w + 0.24;
    const SEGS: usize = 14;

    for side in [-1.0f32, 1.0] {
        for i in 0..SEGS {
            let u0 = i as f32 / SEGS as f32;
            let u1 = (i + 1) as f32 / SEGS as f32;
            let um = 0.5 * (u0 + u1);
            let dash = ((um * 30.0 - time_s * 5.8).sin() * 0.5 + 0.5).clamp(0.0, 1.0);
            let edge_fade = (um * PI).sin().clamp(0.0, 1.0);
            let seg_a = (0.14 + 0.62 * dash * dash) * edge_fade * vis * day_boost;
            if seg_a <= 0.015 {
                continue;
            }
            let z0 = z_hi + (z_lo - z_hi) * u0;
            let z1 = z_hi + (z_lo - z_hi) * u1;
            let x0 = side * (base_x + (u0 * PI).sin() * 0.22);
            let x1 = side * (base_x + (u1 * PI).sin() * 0.22);
            if let (Some([sx0, sy0, _]), Some([sx1, sy1, _])) = (
                project_world_to_screen([x0, 0.0, z0], &active.cam.mvp),
                project_world_to_screen([x1, 0.0, z1], &active.cam.mvp),
            ) {
                rb.push_segment(
                    (sx0, sy0),
                    (sx1, sy1),
                    2.2,
                    [56.0 / 255.0, 204.0 / 255.0, 1.0, seg_a.min(1.0)],
                    true,
                );
            }
        }
    }
}

/// Soft obsidian gradient scrim (`x = 308..354 -> solid 354..800`, feathered at top `y = 54..72`
/// and extending cleanly to `y = 480.0`) protecting the Maintenance right-hand 4-row column and
/// inline editor from any 3D car bleed.
pub(in crate::renderer) fn push_maint_3d_seam_scrim(rb: &mut RibbonBatcher, vis: f32) {
    let v = vis.clamp(0.0, 1.0);
    if v <= 0.005 {
        return;
    }
    let y_top = 54.0f32;
    let y_mid = 74.0f32;
    let y_bot = SCREEN_H as f32;
    let x_right = SCREEN_W as f32;
    let clear = [0.0, 0.0, 0.0, 0.0];
    let solid = [0.0, 0.0, 0.0, 0.96 * v];
    // Top feathered transition band below the top bar so no hard horizontal step appears at y=64.
    rb.push_quad_4col(
        [
            (308.0, y_top),
            (354.0, y_top),
            (308.0, y_mid),
            (354.0, y_mid),
        ],
        [clear, clear, clear, solid],
    );
    rb.push_gradient_rect(354.0, y_top, x_right, y_mid, clear, solid);
    // Main vertical obsidian seam & solid backing cleanly all the way down to y = 480.0.
    rb.push_quad_4col(
        [
            (308.0, y_mid),
            (354.0, y_mid),
            (308.0, y_bot),
            (354.0, y_bot),
        ],
        [clear, solid, clear, solid],
    );
    rb.push_gradient_rect(354.0, y_mid, x_right, y_bot, solid, solid);
}

#[inline]
fn active_lamp_anchor(active: &Vehicle3dActiveFrame, slot: usize) -> Option<[f32; 3]> {
    if slot < 7 && (active.lamp_bloom_valid_mask & (1u32 << slot)) != 0 {
        Some(active.lamp_bloom_anchors[slot])
    } else {
        None
    }
}
