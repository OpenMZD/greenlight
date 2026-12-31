// SPDX-License-Identifier: GPL-3.0-or-later
//! Single-pass non-blended FMVSS 111 Reverse camera video renderer (direct 1-sampler 2D spatial
//! comb-adaptive 60p deinterlacer, direct external-OES, optical blur mix, and 2D composite).

use crate::renderer::KodoRenderer;
use crate::renderer::gl::*;
use crate::{SCREEN_H, SCREEN_W};

/// Single-frame spatial comb-adaptive 60p deinterlacing state for `800x480` interlaced-BT Reverse
/// camera feeds (`V4L2_FIELD_INTERLACED_BT`: odd rows = Bottom Field `t=0`, even rows = Top Field
/// `t=16.67 ms`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReverseDeinterlaceState {
    /// Enable shader deinterlacing (`false` = passthrough for progressive `vdic_60p` / simulator).
    pub enabled: bool,
    /// Active chronological field phase (`0` = Bottom Field / odd rows, `1` = Top Field / even rows).
    pub field_phase: u8,
    /// Source camera texture height in scanlines (must match `SCREEN_H = 480` to activate).
    pub source_height: u16,
}

impl Default for ReverseDeinterlaceState {
    fn default() -> Self {
        Self {
            enabled: false,
            field_phase: 0,
            source_height: SCREEN_H as u16,
        }
    }
}

impl ReverseDeinterlaceState {
    /// True only when deinterlacing is enabled AND source height matches native `480p` scanlines
    /// (1:1 row mapping prevents `GL_LINEAR` vertical bleed across temporal fields).
    #[inline]
    pub const fn is_active(self) -> bool {
        self.enabled && self.source_height == SCREEN_H as u16
    }

    /// Encode as GLSL `uDeint` `vec4(enable, activeRowParity, dy, height)`.
    ///
    /// Bottom Field (`field_phase == 0`) maps to odd rows (`1.0`); Top Field (`field_phase == 1`)
    /// maps to even rows (`0.0`). Disabled or non-480p height returns all zeros (passthrough).
    #[inline]
    pub fn to_uniform_vec4(self) -> [f32; 4] {
        if !self.is_active() {
            return [0.0, 0.0, 0.0, 0.0];
        }
        let h = f32::from(self.source_height);
        let active_parity = if (self.field_phase & 1) == 0 {
            1.0
        } else {
            0.0
        };
        [1.0, active_parity, 1.0 / h, h]
    }
}

impl KodoRenderer {
    /// Render Reverse camera video (settled live, 200 ms entry crossfade, 160 ms exit blur, or
    /// serene blurred hold) in one single non-blended (`GL_BLEND` OFF) full-screen pass.
    pub(in crate::renderer) fn draw_reverse_single_pass(
        &mut self,
        target_fbo: GLuint,
        rev_blur_mix: f32,
        rev_zoom: f32,
        rev_smoke: f32,
    ) {
        let bm = rev_blur_mix.clamp(0.0, 1.0);
        #[cfg(test)]
        {
            self.last_stats.probe.reverse_single_pass_bm = Some(bm);
        }
        // FMVSS 111 external-OES direct blit when settled crisp
        if bm <= 0.001
            && let Some((rev_tex, true)) = self.textures.external_reverse
            && let Some(rev_ext) = self.ensure_reverse_ext()
        {
            let gl = &self.gl;
            unsafe {
                (gl.bind_framebuffer)(GL_FRAMEBUFFER, target_fbo);
                (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);
                (gl.disable)(GL_BLEND);
                (gl.use_program)(rev_ext.prog);
                (gl.active_texture)(GL_TEXTURE0);
                (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, rev_tex);
                (gl.uniform_1i)(rev_ext.u_rev_tex, 0);
                if rev_ext.u_rev_alpha >= 0 {
                    (gl.uniform_1f)(rev_ext.u_rev_alpha, 1.0);
                }
                self.draw_static_2d_strip(self.vbo_fs_quad);
                (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, 0);
            }
            self.last_stats.draw_calls += 1;
            self.last_stats.fullscreen_passes += 1;
            return;
        }
        // Dedicated minimal 1-sampler `GL_TEXTURE_2D` spatial comb-adaptive 60p deinterlace fast
        // path for settled `800x480` `RGB565` interlaced-BT Reverse camera feeds (avoids the
        // 4-sampler `COMPOSITE_FRAG` uber-shader on Vivante GC2000).
        if bm <= 0.001
            && !matches!(self.textures.external_reverse, Some((_, true)))
            && self.reverse_deint.is_active()
            && let Some(deint2d) = self.ensure_reverse_deint_2d()
        {
            let rev_tex_2d = match self.textures.external_reverse {
                Some((tex, false)) => tex,
                _ => self.textures.active_reverse(),
            };
            let d = self.reverse_deint.to_uniform_vec4();
            let gl = &self.gl;
            unsafe {
                (gl.bind_framebuffer)(GL_FRAMEBUFFER, target_fbo);
                (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);
                (gl.disable)(GL_BLEND);
                (gl.use_program)(deint2d.prog);
                (gl.active_texture)(GL_TEXTURE0);
                (gl.bind_texture)(GL_TEXTURE_2D, rev_tex_2d);
                (gl.uniform_1i)(deint2d.u_rev_tex, 0);
                if deint2d.u_deint >= 0 {
                    (gl.uniform_4f)(deint2d.u_deint, d[0], d[1], d[2], d[3]);
                }
                self.draw_static_2d_strip(self.vbo_fs_quad);
            }
            self.last_stats.draw_calls += 1;
            self.last_stats.fullscreen_passes += 1;
            return;
        }
        // External-OES camera optical blur mix (`0.001 < bm < 0.999`) via `UNBLUR_EXT_FRAG`.
        if bm > 0.001
            && bm < 0.999
            && let Some((rev_tex, true)) = self.textures.external_reverse
            && let Some(unblur_ext) = self.ensure_unblur_ext()
        {
            let blur_tex_2d = self
                .fbos
                .blur_abc
                .get()
                .map(|(_, b, _)| b.tex)
                .unwrap_or(self.textures.carplay);
            let t = (1.0 - bm).clamp(0.0, 1.0);
            let gl = &self.gl;
            unsafe {
                (gl.bind_framebuffer)(GL_FRAMEBUFFER, target_fbo);
                (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);
                (gl.disable)(GL_BLEND);
                (gl.use_program)(unblur_ext.prog);
                (gl.active_texture)(GL_TEXTURE0);
                (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, rev_tex);
                (gl.uniform_1i)(unblur_ext.u_cp_sharp, 0);
                (gl.active_texture)(GL_TEXTURE0 + 1);
                (gl.bind_texture)(GL_TEXTURE_2D, blur_tex_2d);
                (gl.uniform_1i)(unblur_ext.u_cp_blur, 1);
                (gl.uniform_4f)(
                    unblur_ext.u_params,
                    t,
                    rev_zoom.max(1.0),
                    rev_smoke.clamp(0.0, 1.0),
                    0.0,
                );
                self.draw_static_2d_strip(self.vbo_fs_quad);
                (gl.active_texture)(GL_TEXTURE0);
                (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, 0);
            }
            self.last_stats.draw_calls += 1;
            self.last_stats.fullscreen_passes += 1;
            return;
        }

        let Some(comp) = self.ensure_composite() else {
            return;
        };
        let rev_tex_2d = match self.textures.external_reverse {
            Some((tex, false)) => tex,
            _ => self.textures.active_reverse(),
        };
        let mist_tex_2d = self
            .fbos
            .mist
            .get()
            .map(|t| t.tex)
            .unwrap_or(self.textures.carplay);
        let blur_tex_2d = self
            .fbos
            .blur_abc
            .get()
            .map(|(_, b, _)| b.tex)
            .unwrap_or(self.textures.carplay);

        let gl = &self.gl;
        unsafe {
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, target_fbo);
            (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);
            (gl.disable)(GL_BLEND);
            (gl.use_program)(comp.prog);

            (gl.active_texture)(GL_TEXTURE0);
            (gl.bind_texture)(GL_TEXTURE_2D, mist_tex_2d);
            (gl.uniform_1i)(comp.u_mist_tex, 0);

            (gl.active_texture)(GL_TEXTURE1);
            (gl.bind_texture)(GL_TEXTURE_2D, self.textures.carplay);
            (gl.uniform_1i)(comp.u_cp_sharp, 1);

            (gl.active_texture)(GL_TEXTURE0 + 2);
            (gl.bind_texture)(GL_TEXTURE_2D, blur_tex_2d);
            (gl.uniform_1i)(comp.u_cp_blur, 2);

            (gl.active_texture)(GL_TEXTURE0 + 3);
            (gl.bind_texture)(GL_TEXTURE_2D, rev_tex_2d);
            (gl.uniform_1i)(comp.u_rev_tex, 3);

            (gl.uniform_1f)(comp.u_cp_w, 0.0);
            (gl.uniform_1f)(comp.u_cp_bg_vis, 0.0);
            (gl.uniform_1f)(comp.u_wake, 1.0);
            (gl.uniform_1f)(comp.u_day_w, 0.0);
            (gl.uniform_1f)(comp.u_rev_w, 1.0);
            if comp.u_transition >= 0 {
                (gl.uniform_4f)(comp.u_transition, bm, rev_zoom.max(1.0), rev_smoke, 0.0);
            }

            self.draw_static_2d_strip(self.vbo_fs_quad);
            (gl.active_texture)(GL_TEXTURE0);
        }
        self.last_stats.draw_calls += 1;
        self.last_stats.fullscreen_passes += 1;
    }
}
