// SPDX-License-Identifier: GPL-3.0-or-later
//! Volume HUD v2 (Concept #7 Sculpted Right Crescent) arc and cushion builders on
//! [`RibbonBatcher`]: native dark obsidian cushion, macro 20 px curved blade, and leading anchor
//! starlight bloom.

use std::f32::consts::PI;

use super::{
    ArcGeom, Concept7Motion, Pt, RibbonBatcher, concept7_night_accent, concept7_night_hex,
    concept7_pearl_hex, concept7_pearl_rgb, lerp_f32, lerp_rgb, lerp_rgba, smoothstep,
};
use crate::state::{
    KodoFrameState, VOL_ARC_CX, VOL_ARC_CY, VOL_ARC_HALF_ANGLE, VOL_ARC_RADIUS, VOL_ARC_STROKE_W,
    VOL_ICON_X, VOL_ICON_Y, perceptual_volume_taper,
};
use crate::tokens::{
    COLOR_SLATE_MUTE_DAY, COLOR_SLATE_MUTE_NIGHT, RGB_OBSIDIAN_CUSHION, RGB_PEARL_INK, RGB_WHITE,
    rgba,
};

struct CrescentContext {
    center: Pt,
    radius: f32,
    a_bot: f32,
    a_top: f32,
    sweep: f32,
    thick: f32,
    pearl_w: f32,
    night_w: f32,
    m_prog: f32,
    live_vis: f32,
    vis_norm: f32,
    vis_mem_norm: f32,
    surge: f32,
    a_cur: f32,
    a_mem: f32,
    a_anchor: f32,
    n_hex: [f32; 3],
    n_acc: [f32; 3],
    p_hex: [f32; 3],
    p_rgb: [f32; 3],
}

impl CrescentContext {
    fn from_frame(f: &KodoFrameState, m: &Concept7Motion, pearl_w: f32) -> Self {
        let a_bot = PI - VOL_ARC_HALF_ANGLE;
        let a_top = PI + VOL_ARC_HALF_ANGLE;
        let sweep = a_top - a_bot;
        let pearl_w = pearl_w.clamp(0.0, 1.0);
        let m_prog = f.volume.mute_s.clamp(0.0, 1.0);
        let vis_norm = perceptual_volume_taper(f.volume.norm);
        let vis_mem_norm = perceptual_volume_taper(f.volume.remembered_norm);
        let a_cur = a_bot + vis_norm * sweep;
        let a_mem = a_bot + vis_mem_norm * sweep;
        let a_anchor = if f.volume.muted && vis_mem_norm > 0.005 {
            a_mem
        } else {
            a_cur
        };
        Self {
            center: (VOL_ARC_CX + m.arc_x, VOL_ARC_CY),
            radius: VOL_ARC_RADIUS,
            a_bot,
            a_top,
            sweep,
            thick: VOL_ARC_STROKE_W,
            pearl_w,
            night_w: 1.0 - pearl_w,
            m_prog,
            live_vis: 1.0 - m_prog,
            vis_norm,
            vis_mem_norm,
            surge: f.volume.energy.clamp(0.0, 1.0),
            a_cur,
            a_mem,
            a_anchor,
            n_hex: concept7_night_hex(f.volume.stream),
            n_acc: concept7_night_accent(f.volume.stream),
            p_hex: concept7_pearl_hex(f.volume.stream),
            p_rgb: concept7_pearl_rgb(f.volume.stream),
        }
    }
}

impl RibbonBatcher {
    /// Lightweight zero-texture curved obsidian cushion for Volume HUD v2 on native dark Kodo
    /// screens (Home, Settings, FM, Maps, Standby). Replaces the 130,560-px `VOL_VEIL_FRAG` pass
    /// with ~38k silhouette-hugging ribbon pixels batched into the exact same ribbon draw call.
    pub fn push_volume_native_cushion(&mut self, f: &KodoFrameState, m: &Concept7Motion) {
        if m.veil_a <= 0.005 || m.veil_reach <= 0.01 {
            return;
        }
        let acx = VOL_ARC_CX + m.arc_x;
        let acy = VOL_ARC_CY;
        let r = VOL_ARC_RADIUS;
        let a_bot = PI - VOL_ARC_HALF_ANGLE;
        let a_top = PI + VOL_ARC_HALF_ANGLE;
        let sweep = a_top - a_bot;

        let vis_norm = perceptual_volume_taper(f.volume.norm);
        let vis_mem_norm = perceptual_volume_taper(f.volume.remembered_norm);
        let a_anchor = if f.volume.muted && vis_mem_norm > 0.005 {
            a_bot + vis_mem_norm * sweep
        } else {
            a_bot + vis_norm * sweep
        };
        let pad = 0.04 * m.arc_unfurl;
        let start_a = lerp_f32(a_anchor, a_bot, m.arc_unfurl) - pad;
        let end_a = lerp_f32(a_anchor, a_top, m.arc_unfurl) + pad;

        let dark = RGB_OBSIDIAN_CUSHION;
        if (end_a - start_a) > 0.01 {
            const STEPS: usize = 20;
            self.pts_scratch.clear();
            for i in 0..=STEPS {
                let u = i as f32 / STEPS as f32;
                let ang = start_a + (end_a - start_a) * u;
                let (sa, ca) = ang.sin_cos();
                let end_fade = smoothstep(0.0, 0.14, u) * smoothstep(1.0, 0.86, u);
                self.pts_scratch.push((
                    acx + ca * r,
                    acy + sa * r,
                    rgba(dark, 0.80 * m.veil_a * end_fade),
                ));
            }
            self.extrude_scratch(21.0, 0.072, false);
        }

        let icon_r = 42.0 * (0.65 + 0.35 * m.veil_reach);
        self.push_radial_glow(
            VOL_ICON_X + m.icon_x,
            VOL_ICON_Y,
            icon_r,
            0.050,
            rgba(dark, 0.82 * m.veil_a),
        );
    }

    /// Volume HUD v2: Macro 20px Right Crescent (pure sculptural silhouette, perceptual audio
    /// taper `v^0.68`, Auto Daylight Pearl <-> Night Smoked materials).
    #[cfg(test)]
    pub fn push_volume_crescent(&mut self, f: &KodoFrameState, m: &Concept7Motion) {
        self.push_volume_crescent_with_pearl(f, m, f.volume.pearl_w);
    }

    pub fn push_volume_crescent_with_pearl(
        &mut self,
        f: &KodoFrameState,
        m: &Concept7Motion,
        pearl_w: f32,
    ) {
        if m.arc_a <= 0.005 && m.orb_a <= 0.005 {
            return;
        }
        let ctx = CrescentContext::from_frame(f, m, pearl_w);
        self.push_volume_crescent_track(&ctx, m);
        self.push_volume_crescent_anchor_bloom(&ctx, m);
    }

    fn push_volume_crescent_track(&mut self, ctx: &CrescentContext, m: &Concept7Motion) {
        let track_start = lerp_f32(ctx.a_anchor, ctx.a_bot, m.arc_unfurl);
        let track_end = lerp_f32(ctx.a_anchor, ctx.a_top, m.arc_unfurl);
        if m.arc_a <= 0.005 || (track_end - track_start) <= 0.004 {
            return;
        }
        let arc_a = m.arc_a;

        let groove_rgb = lerp_rgb(RGB_WHITE, RGB_PEARL_INK, ctx.pearl_w);
        let groove_a = lerp_f32(0.16, 0.18, ctx.pearl_w) * arc_a;
        let groove_steps = (((track_end - track_start) / ctx.sweep) * 36.0)
            .ceil()
            .clamp(6.0, 40.0) as usize;
        let groove_col = rgba(groove_rgb, groove_a);
        self.push_arc_stroke_grad(
            ArcGeom {
                center: ctx.center,
                radius: ctx.radius,
                start_ang: track_start,
                end_ang: track_end,
            },
            ctx.thick,
            groove_steps,
            |_, _, _| groove_col,
        );

        if ctx.m_prog > 0.01 && ctx.vis_mem_norm > 0.005 {
            let ghost_start = track_start.max(lerp_f32(ctx.a_mem, ctx.a_bot, m.arc_unfurl));
            let ghost_end = track_end.min(ctx.a_mem);
            if (ghost_end - ghost_start) > 0.004 {
                let g_rgb = lerp_rgb(COLOR_SLATE_MUTE_NIGHT, COLOR_SLATE_MUTE_DAY, ctx.pearl_w);
                let g_alpha = lerp_f32(0.30, 0.34, ctx.pearl_w) * ctx.m_prog * arc_a;
                let g_steps = (((ghost_end - ghost_start) / ctx.sweep) * 32.0)
                    .ceil()
                    .clamp(4.0, 36.0) as usize;
                let g_col = rgba(g_rgb, g_alpha);
                self.push_arc_stroke_grad(
                    ArcGeom {
                        center: ctx.center,
                        radius: ctx.radius,
                        start_ang: ghost_start,
                        end_ang: ghost_end,
                    },
                    ctx.thick,
                    g_steps,
                    |_, _, _| g_col,
                );
            }
        }

        if ctx.live_vis > 0.01 && ctx.vis_norm > 0.005 {
            let fill_start = lerp_f32(ctx.a_cur, ctx.a_bot, m.arc_unfurl);
            if (ctx.a_cur - fill_start) > 0.004 {
                let blade_a = arc_a * ctx.live_vis;
                let fill_steps = (((ctx.a_cur - fill_start) / ctx.sweep) * 36.0)
                    .ceil()
                    .clamp(4.0, 40.0) as usize;
                let fill_arc = ArcGeom {
                    center: ctx.center,
                    radius: ctx.radius,
                    start_ang: fill_start,
                    end_ang: ctx.a_cur,
                };

                if ctx.night_w > 0.01 {
                    let halo_a = (0.14 + 0.08 * ctx.surge) * blade_a * ctx.night_w;
                    let halo_col = [ctx.n_acc[0], ctx.n_acc[1], ctx.n_acc[2], halo_a];
                    self.push_arc_stroke_grad(fill_arc, ctx.thick + 16.0, fill_steps, |_, _, _| {
                        halo_col
                    });
                }

                let ty = ctx.center.1 + ctx.a_cur.sin() * ctx.radius;
                let y_top = ty.min(420.0);
                let y_span = (436.0 - y_top).max(1.0);
                let (p_rgb, p_hex, n_acc, n_hex, pearl_w) =
                    (ctx.p_rgb, ctx.p_hex, ctx.n_acc, ctx.n_hex, ctx.pearl_w);
                self.push_arc_stroke_grad(fill_arc, ctx.thick, fill_steps, |_, _, py| {
                    let gt = ((436.0 - py) / y_span).clamp(0.0, 1.0);
                    let p_col = if gt < 0.75 {
                        let u = gt / 0.75;
                        let rgb = lerp_rgb(p_rgb, p_hex, u);
                        [rgb[0], rgb[1], rgb[2], lerp_f32(0.82, 1.0, u)]
                    } else {
                        [p_hex[0], p_hex[1], p_hex[2], 1.0]
                    };
                    let n_col = if gt < 0.84 {
                        let u = gt / 0.84;
                        let rgb = lerp_rgb(n_acc, n_hex, u);
                        [rgb[0], rgb[1], rgb[2], lerp_f32(0.56, 1.0, u)]
                    } else {
                        let u = (gt - 0.84) / 0.16;
                        let rgb = lerp_rgb(n_hex, [1.0, 1.0, 1.0], u);
                        [rgb[0], rgb[1], rgb[2], 1.0]
                    };
                    let mut c = lerp_rgba(n_col, p_col, pearl_w);
                    c[3] *= blade_a;
                    c
                });
            }
        }
    }

    fn push_volume_crescent_anchor_bloom(&mut self, ctx: &CrescentContext, m: &Concept7Motion) {
        if m.orb_a <= 0.005 {
            return;
        }
        let cap_r_base = ctx.thick * 0.5;
        let (sa, ca) = ctx.a_anchor.sin_cos();
        let ex = ctx.center.0 + ca * ctx.radius;
        let ey = ctx.center.1 + sa * ctx.radius;
        let orb_a = m.orb_a;

        if ctx.m_prog > 0.01 && ctx.vis_mem_norm > 0.005 {
            let n_dot_rgb = [186.0 / 255.0, 200.0 / 255.0, 218.0 / 255.0];
            let p_dot_rgb = [100.0 / 255.0, 116.0 / 255.0, 139.0 / 255.0];
            let m_rgb = lerp_rgb(n_dot_rgb, p_dot_rgb, ctx.pearl_w);
            if ctx.night_w > 0.01 && m.orb_spark > 0.02 {
                let mr = 14.0 + 6.0 * m.orb_spark;
                self.push_radial_glow(
                    ex,
                    ey,
                    mr,
                    2.3 / mr,
                    [
                        148.0 / 255.0,
                        163.0 / 255.0,
                        184.0 / 255.0,
                        0.30 * m.orb_spark * ctx.m_prog * orb_a * ctx.night_w,
                    ],
                );
            }
            let dot_r = cap_r_base + 0.50 + 0.5 * m.orb_spark;
            let dot_a = lerp_f32(0.86, 0.88, ctx.pearl_w) * ctx.m_prog * orb_a;
            self.push_disc(ex, ey, dot_r, [m_rgb[0], m_rgb[1], m_rgb[2], dot_a]);
        }

        if ctx.live_vis > 0.01 && (ctx.vis_norm > 0.005 || m.orb_spark > 0.05) {
            if ctx.night_w > 0.01 {
                let orb_r = 19.0 + 5.0 * ctx.surge + 7.0 * m.orb_spark;
                self.push_radial_glow(
                    ex,
                    ey,
                    orb_r,
                    2.25 / orb_r,
                    [
                        ctx.n_acc[0],
                        ctx.n_acc[1],
                        ctx.n_acc[2],
                        (0.38 + 0.14 * ctx.surge + 0.16 * m.orb_spark)
                            * ctx.live_vis
                            * orb_a
                            * ctx.night_w,
                    ],
                );
                self.push_radial_glow(
                    ex,
                    ey,
                    orb_r * 0.52,
                    2.35 / (orb_r * 0.52),
                    [1.0, 1.0, 1.0, 0.92 * ctx.live_vis * orb_a * ctx.night_w],
                );
            }
            let need_anchor_disc = if ctx.vis_norm <= 0.005 {
                1.0
            } else {
                1.0 - smoothstep(0.18, 0.65, m.arc_unfurl)
            };
            if need_anchor_disc > 0.01 {
                let cap_rgb = lerp_rgb([1.0, 1.0, 1.0], ctx.p_hex, ctx.pearl_w);
                let cap_r = cap_r_base + 0.50 + 0.5 * m.orb_spark;
                self.push_disc(
                    ex,
                    ey,
                    cap_r,
                    [
                        cap_rgb[0],
                        cap_rgb[1],
                        cap_rgb[2],
                        ctx.live_vis * orb_a * need_anchor_disc,
                    ],
                );
            }
        }
    }
}
