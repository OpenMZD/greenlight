// SPDX-License-Identifier: GPL-3.0-or-later
//! Volume HUD v2 floating 56 px stream icons on [`RibbonBatcher`] (Music speaker + breathing
//! acoustic waves / mute cross-morph, Navigation arrow, Phone handset, and Music-muted badge).

use super::{
    ArcGeom, Concept7Motion, Pt, RibbonBatcher, concept7_night_hex, concept7_pearl_hex, lerp_rgb,
    smoothstep,
};
use crate::state::{
    AudioStream, KodoFrameState, VOL_ICON_SIZE, VOL_ICON_X, VOL_ICON_Y, ease_out_cubic_01,
    perceptual_volume_taper,
};
use crate::tokens::{COLOR_SLATE_MUTE_DAY, COLOR_SLATE_MUTE_NIGHT};

struct StreamIconPass {
    stream: AudioStream,
    center: Pt,
    scale: f32,
    lw: f32,
    rgb: [f32; 3],
    alpha: f32,
    draw_fill: bool,
    raw_norm: f32,
    m_prog: f32,
    dp: f32,
}

impl RibbonBatcher {
    /// Volume HUD v2 Living 56px Floating Stream Icon at `(674 + icon_x, 240)`:
    /// - Music speaker (0.22 interior fill + 3 directional breathing acoustic waves keyed to
    ///   perceptual audio taper `v^0.68` + smooth `x` cross-morph via `vol_mute_s`), Nav arrow, Call handset.
    /// - Night-only subtle drop shadow; Daylight Pearl has ZERO drop shadow (razor-crisp flat vector!).
    #[cfg(test)]
    pub fn push_volume_stream_icon(&mut self, f: &KodoFrameState, m: &Concept7Motion) {
        self.push_volume_stream_icon_with_pearl(f, m, f.volume.pearl_w);
    }

    pub fn push_volume_stream_icon_with_pearl(
        &mut self,
        f: &KodoFrameState,
        m: &Concept7Motion,
        pearl_w: f32,
    ) {
        if m.icon_a <= 0.005 {
            return;
        }
        let cx = VOL_ICON_X + m.icon_x;
        let cy = VOL_ICON_Y;
        let s = (VOL_ICON_SIZE / 24.0) * m.icon_scale;
        let lw = 2.0 * s;
        let pearl_w = pearl_w.clamp(0.0, 1.0);
        let night_w = 1.0 - pearl_w;
        let m_prog = f.volume.mute_s.clamp(0.0, 1.0);
        let vis_norm = perceptual_volume_taper(f.volume.norm);
        let dp = f.volume.wave_pulse.clamp(-1.0, 1.0);

        let active_rgb = lerp_rgb(
            concept7_night_hex(f.volume.stream),
            concept7_pearl_hex(f.volume.stream),
            pearl_w,
        );
        let muted_rgb = lerp_rgb(COLOR_SLATE_MUTE_NIGHT, COLOR_SLATE_MUTE_DAY, pearl_w);
        let icon_rgb = lerp_rgb(active_rgb, muted_rgb, m_prog);

        if night_w > 0.02 {
            let sh_a = 0.24 * m.icon_a * night_w;
            self.push_radial_glow(
                cx,
                cy + 1.5,
                28.0 * m.icon_scale,
                0.10,
                [0.0, 0.0, 0.0, sh_a],
            );
            self.push_stream_icon_pass(StreamIconPass {
                stream: f.volume.stream,
                center: (cx, cy + 1.5),
                scale: s,
                lw: lw + 2.4,
                rgb: [0.0, 0.0, 0.0],
                alpha: 0.28 * m.icon_a * night_w,
                draw_fill: false,
                raw_norm: vis_norm,
                m_prog,
                dp,
            });
        }

        self.push_stream_icon_pass(StreamIconPass {
            stream: f.volume.stream,
            center: (cx, cy),
            scale: s,
            lw,
            rgb: icon_rgb,
            alpha: m.icon_a,
            draw_fill: true,
            raw_norm: vis_norm,
            m_prog,
            dp,
        });

        if f.volume.stream != AudioStream::Music && f.volume.music_muted {
            let badge_y = cy + 44.0 * m.icon_scale;
            let s_mini = (22.0 / 24.0) * m.icon_scale;
            let lw_mini = 2.0 * s_mini;
            let badge_a = m.icon_a * 0.92;
            if night_w > 0.02 {
                self.push_stream_icon_pass(StreamIconPass {
                    stream: AudioStream::Music,
                    center: (cx, badge_y + 1.0),
                    scale: s_mini,
                    lw: lw_mini + 1.6,
                    rgb: [0.0, 0.0, 0.0],
                    alpha: 0.26 * badge_a * night_w,
                    draw_fill: false,
                    raw_norm: 0.0,
                    m_prog: 1.0,
                    dp: 0.0,
                });
            }
            self.push_stream_icon_pass(StreamIconPass {
                stream: AudioStream::Music,
                center: (cx, badge_y),
                scale: s_mini,
                lw: lw_mini,
                rgb: muted_rgb,
                alpha: badge_a,
                draw_fill: true,
                raw_norm: 0.0,
                m_prog: 1.0,
                dp: 0.0,
            });
        }
    }

    fn push_stream_icon_pass(&mut self, pass: StreamIconPass) {
        if pass.alpha <= 0.004 {
            return;
        }
        let (cx, cy) = pass.center;
        let s = pass.scale;
        let rgb = pass.rgb;
        let alpha = pass.alpha;
        let stroke = [rgb[0], rgb[1], rgb[2], alpha];
        let pt = |lx: f32, ly: f32| (cx + lx * s, cy + ly * s);

        match pass.stream {
            AudioStream::Nav => {
                let p0 = pt(0.0, -10.5);
                let p1 = pt(8.5, 9.5);
                let p2 = pt(0.0, 5.2);
                let p3 = pt(-8.5, 9.5);
                if pass.draw_fill {
                    let fill = [rgb[0], rgb[1], rgb[2], 0.25 * alpha];
                    self.push_flat_tri(p0, p1, p2, fill);
                    self.push_flat_tri(p0, p2, p3, fill);
                }
                self.push_closed_polygon_stroke(&[p0, p1, p2, p3], pass.lw, stroke);
            }
            AudioStream::Phone => {
                let quad_pt = |a: Pt, c: Pt, b: Pt, t: f32| {
                    let inv = 1.0 - t;
                    let lx = inv * inv * a.0 + 2.0 * inv * t * c.0 + t * t * b.0;
                    let ly = inv * inv * a.1 + 2.0 * inv * t * c.1 + t * t * b.1;
                    pt(lx, ly)
                };
                let mut loop_pts: [Pt; 24] = [(0.0, 0.0); 24];
                let mut k = 0usize;
                for i in 0..=6 {
                    loop_pts[k] = quad_pt((-7.5, -8.5), (-9.5, -4.0), (-5.5, 3.0), i as f32 / 6.0);
                    k += 1;
                }
                for i in 1..=6 {
                    loop_pts[k] = quad_pt((-5.5, 3.0), (-1.0, 9.5), (6.5, 9.0), i as f32 / 6.0);
                    k += 1;
                }
                loop_pts[k] = pt(9.5, 5.8);
                k += 1;
                loop_pts[k] = pt(5.8, 2.5);
                k += 1;
                for i in 0..=6 {
                    loop_pts[k] = quad_pt((3.4, 4.4), (-1.2, 2.5), (-3.5, -2.5), i as f32 / 6.0);
                    k += 1;
                }
                loop_pts[k] = pt(-1.6, -5.0);
                k += 1;
                loop_pts[k] = pt(-4.8, -9.0);
                k += 1;
                self.push_closed_polygon_stroke(&loop_pts[..k], pass.lw, stroke);
            }
            AudioStream::Music => {
                let p0 = pt(-10.5, -3.8);
                let p1 = pt(-5.8, -3.8);
                let p2 = pt(0.2, -9.2);
                let p3 = pt(0.2, 9.2);
                let p4 = pt(-5.8, 3.8);
                let p5 = pt(-10.5, 3.8);
                if pass.draw_fill {
                    let fill = [rgb[0], rgb[1], rgb[2], 0.22 * alpha];
                    self.push_flat_tri(p0, p1, p4, fill);
                    self.push_flat_tri(p0, p4, p5, fill);
                    self.push_flat_tri(p1, p2, p3, fill);
                    self.push_flat_tri(p1, p3, p4, fill);
                }
                self.push_closed_polygon_stroke(&[p0, p1, p2, p3, p4, p5], pass.lw, stroke);

                let wave_master = if pass.raw_norm <= 0.005 {
                    0.0
                } else {
                    1.0 - smoothstep(0.0, 0.52, pass.m_prog)
                };
                let cross_master = smoothstep(0.38, 0.96, pass.m_prog);

                if wave_master > 0.01 {
                    let waves: [(f32, f32, f32, f32); 3] = [
                        (4.6, 0.00, 0.16, 0.78),
                        (8.2, 0.24, 0.18, 0.82),
                        (11.6, 0.58, 0.18, 0.84),
                    ];
                    let wcx = cx + 1.2 * s;
                    for (idx, &(wr, thresh, span, max_a)) in waves.iter().enumerate() {
                        let vis = smoothstep(thresh, thresh + span, pass.raw_norm) * wave_master;
                        if vis > 0.02 {
                            let r_delta = pass.dp * (0.58 + idx as f32 * 0.28);
                            let rad = (wr * (0.84 + 0.16 * wave_master) + r_delta).max(2.9) * s;
                            let half_span =
                                ((max_a + pass.dp * (0.07 + idx as f32 * 0.02)) * vis).max(0.28);
                            let w_col = [rgb[0], rgb[1], rgb[2], alpha * vis];
                            self.push_arc_stroke_grad(
                                ArcGeom {
                                    center: (wcx, cy),
                                    radius: rad,
                                    start_ang: -half_span,
                                    end_ang: half_span,
                                },
                                pass.lw,
                                12,
                                |_, _, _| w_col,
                            );
                        }
                    }
                }

                if cross_master > 0.01 {
                    let sc = 0.72 + 0.28 * ease_out_cubic_01(cross_master);
                    let xcx = cx + 7.6 * s;
                    let hx = 3.4 * sc * s;
                    let hy = 4.2 * sc * s;
                    let c_col = [rgb[0], rgb[1], rgb[2], alpha * cross_master];
                    self.push_segment_outward_caps(
                        (xcx - hx, cy - hy),
                        (xcx + hx, cy + hy),
                        pass.lw * sc,
                        c_col,
                    );
                    self.push_segment_outward_caps(
                        (xcx + hx, cy - hy),
                        (xcx - hx, cy + hy),
                        pass.lw * sc,
                        c_col,
                    );
                }
            }
        }
    }
}
