//! PASS 8a: Sculpted right-crescent Volume HUD overlay (frosted wing on video + vector crescent).

use std::f32::consts::PI;

use crate::SCREEN_H;
use crate::layout::{VOL_VEIL_SCISSOR_W, VOL_VEIL_SCISSOR_X};
use crate::renderer::geometry::{concept7_motion, concept7_night_accent};
use crate::renderer::gl::*;
use crate::renderer::{KodoRenderer, ORTHO_800X480};
use crate::state::{
    KodoFrameState, Screen, VOL_ARC_CX, VOL_ARC_CY, VOL_ARC_HALF_ANGLE, VOL_ARC_RADIUS,
    perceptual_volume_taper,
};

impl KodoRenderer {
    /// PASS 8a: Sculpted Right Crescent Volume HUD (pure icon, zero text/boxes,
    /// scissor-clipped `x=528..800`, 1-pass 200x120 K1 frost in `fbo_blur_a`).
    pub(in crate::renderer) fn draw_volume_layer(
        &mut self,
        f: &KodoFrameState,
        use_video_blur: bool,
    ) {
        let wake_mul = if f.screen == Screen::Reverse {
            1.0
        } else {
            f.wake_text.clamp(0.0, 1.0)
        };
        let m =
            concept7_motion(f.volume.phase, f.volume.anim_t, f.volume.alpha).scale_alpha(wake_mul);
        if !m.any_visible() {
            return;
        }

        // 1. Scissor-clipped (`x=528..800`, 272x480) curved frosted optical right wing strictly on
        //    live video backdrops (`use_video_blur == true`: CarPlay / Reverse). Native Kodo
        //    screens stay pure dark obsidian so the `VOL_VEIL_FRAG` pass is skipped completely and
        //    replaced by a zero-texture obsidian cushion batched into the ribbon draw call.
        let use_frosted_veil = use_video_blur;
        let pearl_w = if use_video_blur {
            f.volume.pearl_w.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if use_frosted_veil
            && m.veil_a > 0.005
            && m.veil_reach > 0.01
            && let Some(vol_veil) = self.ensure_vol_veil()
        {
            let use_frost = use_video_blur && self.vol_frost.valid;
            let blur_tex = if use_frost {
                self.fbos
                    .blur_abc
                    .get()
                    .map(|(a, _, _)| a.tex)
                    .unwrap_or(self.textures.carplay)
            } else {
                self.textures.carplay
            };
            let live_vis = 1.0 - f.volume.mute_s.clamp(0.0, 1.0);
            let vis_norm = perceptual_volume_taper(f.volume.norm);
            let surge = f.volume.energy.clamp(0.0, 1.0);
            let tip_alpha = if live_vis > 0.02 && vis_norm > 0.02 {
                (0.050 + 0.035 * surge) * live_vis * (1.0 - pearl_w) * m.veil_a
            } else {
                0.0
            };
            let a_bot = PI - VOL_ARC_HALF_ANGLE;
            let a_cur = a_bot + vis_norm * (2.0 * VOL_ARC_HALF_ANGLE);
            let (sa, ca) = a_cur.sin_cos();
            let tip_x = VOL_ARC_CX + m.arc_x + ca * VOL_ARC_RADIUS;
            let tip_y = VOL_ARC_CY + sa * VOL_ARC_RADIUS;
            let accent = concept7_night_accent(f.volume.stream);
            let gl = &self.gl;
            unsafe {
                (gl.enable)(GL_SCISSOR_TEST);
                (gl.scissor)(
                    VOL_VEIL_SCISSOR_X,
                    0,
                    VOL_VEIL_SCISSOR_W,
                    SCREEN_H as GLsizei,
                );
                (gl.enable)(GL_BLEND);
                (gl.blend_func)(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
                (gl.use_program)(vol_veil.prog);
                (gl.active_texture)(GL_TEXTURE0);
                (gl.bind_texture)(GL_TEXTURE_2D, blur_tex);
                (gl.uniform_1i)(vol_veil.u_blur_tex, 0);
                (gl.uniform_4f)(
                    vol_veil.u_vol_params,
                    m.veil_a,
                    m.veil_reach,
                    pearl_w,
                    if use_frost { 1.0 } else { 0.0 },
                );
                (gl.uniform_4f)(vol_veil.u_tip_glow, tip_x, tip_y, tip_alpha, 0.0);
                (gl.uniform_3f)(vol_veil.u_accent_rgb, accent[0], accent[1], accent[2]);
                self.draw_static_2d_strip(self.vbo_vol_strip);
                (gl.disable)(GL_SCISSOR_TEST);
            }
            self.last_stats.draw_calls += 1;
            self.last_stats.vol_veil_draws = self.last_stats.vol_veil_draws.saturating_add(1);
        }

        // 2. Pure borderless 20px right crescent + floating 56px stream icon (zero text)
        self.ribbons.clear();
        if !use_frosted_veil {
            self.ribbons.push_volume_native_cushion(f, &m);
        }
        self.ribbons.push_volume_crescent_with_pearl(f, &m, pearl_w);
        self.ribbons
            .push_volume_stream_icon_with_pearl(f, &m, pearl_w);

        self.flush_ribbons(&ORTHO_800X480, false);
    }
}
