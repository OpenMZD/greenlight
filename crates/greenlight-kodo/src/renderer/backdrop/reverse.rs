//! Single-pass non-blended FMVSS 111 Reverse camera video renderer (direct external-OES,
//! external-OES optical blur mix, and 2D composite fallback).

use crate::renderer::KodoRenderer;
use crate::renderer::gl::*;
use crate::{SCREEN_H, SCREEN_W};

impl KodoRenderer {
    /// Render Reverse camera video (settled live, 200 ms entry crossfade, 120 ms exit defocus, or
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
        // FMVSS 111 external zero-copy ADV7180 CSI Reverse camera direct blit when settled crisp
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

        // Lightweight 1-sampler blit when holding 100% blurred Reverse at 1.00x / 0 smoke
        // (only when `blit_2d` is already warmed so cold Reverse never compiles extra shaders).
        if bm >= 0.999
            && rev_zoom <= 1.001
            && rev_smoke <= 0.001
            && let Some(blit) = self.programs.blit_2d.get()
        {
            let blur_tex_2d = self
                .fbos
                .blur_abc
                .get()
                .map(|(_, b, _)| b.tex)
                .unwrap_or(self.textures.carplay);
            self.draw_blit_2d(target_fbo, blur_tex_2d, blit);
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
