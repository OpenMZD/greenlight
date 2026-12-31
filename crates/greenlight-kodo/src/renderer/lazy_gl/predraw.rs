// SPDX-License-Identifier: GPL-3.0-or-later
//! 1x1 offscreen pre-draw passes for Vivante GC2000 ISA + Tile-Status warmup and external-OES
//! NV12 shader variant prewarming.

use crate::renderer::KodoRenderer;
use crate::renderer::gl::*;
use crate::renderer::resources::{BLUR_A_H, BLUR_A_W, CarPlayBlurStage};
use crate::{SCREEN_H, SCREEN_W};

impl KodoRenderer {
    /// Scoped helper for tiny offscreen pre-draw passes: binds `fbo`, sets viewport `(0, 0, w, h)`
    /// and blend state, runs `draw`, and unconditionally restores default framebuffer `0`.
    fn with_offscreen_predraw_viewport(
        &self,
        fbo: GLuint,
        w: GLsizei,
        h: GLsizei,
        blend: bool,
        draw: impl FnOnce(&Gl),
    ) {
        let gl = &self.gl;
        unsafe {
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
            (gl.viewport)(0, 0, w, h);
            if blend {
                (gl.enable)(GL_BLEND);
                (gl.blend_func)(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
            } else {
                (gl.disable)(GL_BLEND);
            }
            draw(gl);
            (gl.active_texture)(GL_TEXTURE0);
            if blend {
                (gl.disable)(GL_BLEND);
            }
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, 0);
            (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);
        }
    }

    /// Execute at most ONE tiny offscreen pre-draw pass without mutating live populated FBOs or
    /// default FBO `0`.
    pub(super) fn warm_next_predraw_step(&mut self) -> bool {
        if self.warmup.predraw_warmed_mask == 0b0011_1111 {
            return false;
        }
        if (self.warmup.predraw_warmed_mask & 0b0001) == 0 {
            self.warmup.predraw_warmed_mask |= 0b0001;
            self.predraw_blur_a();
            return true;
        }
        if (self.warmup.predraw_warmed_mask & 0b0010) == 0 {
            self.warmup.predraw_warmed_mask |= 0b0010;
            self.predraw_blur_b();
            return true;
        }
        if (self.warmup.predraw_warmed_mask & 0b0100) == 0 {
            self.warmup.predraw_warmed_mask |= 0b0100;
            self.predraw_backdrop();
            return true;
        }
        if (self.warmup.predraw_warmed_mask & 0b1000) == 0 {
            self.warmup.predraw_warmed_mask |= 0b1000;
            self.predraw_vol_veil();
            return true;
        }
        if (self.warmup.predraw_warmed_mask & 0b01_0000) == 0 {
            self.warmup.predraw_warmed_mask |= 0b01_0000;
            self.predraw_mist();
            return true;
        }
        if (self.warmup.predraw_warmed_mask & 0b10_0000) == 0 {
            self.warmup.predraw_warmed_mask |= 0b10_0000;
            self.predraw_blit_and_mercury();
            return true;
        }
        false
    }

    fn predraw_blur_a(&self) {
        if !self.cp_blur.valid
            && !self.rev_blur.holds_reverse
            && !self.vol_frost.valid
            && matches!(self.cp_blur.stage, CarPlayBlurStage::Empty)
            && let (Some((fbo_a, _, _)), Some(kawase)) =
                (self.fbos.blur_abc.get(), self.programs.kawase.get())
        {
            let cp_tex = self.textures.carplay;
            self.with_offscreen_predraw_viewport(fbo_a.fbo, 1, 1, false, |gl| unsafe {
                (gl.use_program)(kawase.prog);
                (gl.active_texture)(GL_TEXTURE0);
                (gl.bind_texture)(GL_TEXTURE_2D, cp_tex);
                (gl.uniform_1i)(kawase.u_tex, 0);
                (gl.uniform_2f)(
                    kawase.u_half_pixel,
                    1.0 / SCREEN_W as f32,
                    1.0 / SCREEN_H as f32,
                );
                (gl.uniform_1f)(kawase.u_offset, 1.75);
                (gl.uniform_1f)(kawase.u_sat, 1.22);
                (gl.uniform_1f)(kawase.u_flip_y, 1.0);
                if kawase.u_vib_gain >= 0 {
                    (gl.uniform_1f)(kawase.u_vib_gain, 0.0);
                }
                self.draw_static_2d_strip(self.vbo_fs_quad);
            });
        }
    }

    fn predraw_blur_b(&self) {
        if !self.cp_blur.valid
            && !self.rev_blur.holds_reverse
            && let (Some((fbo_a, fbo_b, _)), Some(kawase)) =
                (self.fbos.blur_abc.get(), self.programs.kawase.get())
        {
            self.with_offscreen_predraw_viewport(fbo_b.fbo, 1, 1, false, |gl| unsafe {
                (gl.use_program)(kawase.prog);
                (gl.active_texture)(GL_TEXTURE0);
                (gl.bind_texture)(GL_TEXTURE_2D, fbo_a.tex);
                (gl.uniform_1i)(kawase.u_tex, 0);
                (gl.uniform_2f)(
                    kawase.u_half_pixel,
                    0.5 / BLUR_A_W as f32,
                    0.5 / BLUR_A_H as f32,
                );
                (gl.uniform_1f)(kawase.u_offset, 2.25);
                (gl.uniform_1f)(kawase.u_sat, 1.0);
                (gl.uniform_1f)(kawase.u_flip_y, 0.0);
                if kawase.u_vib_gain >= 0 {
                    (gl.uniform_1f)(kawase.u_vib_gain, 0.78);
                }
                self.draw_static_2d_strip(self.vbo_fs_quad);
            });
        }
    }

    fn predraw_backdrop(&mut self) {
        if self.cp_blur.backdrop_cache.is_none()
            && let (Some(fbo_bg), Some(comp)) =
                (self.fbos.backdrop.get(), self.programs.composite.get())
        {
            let mist_tex = self
                .fbos
                .mist
                .get()
                .map_or(self.textures.carplay, |m| m.tex);
            let blur_tex = self
                .fbos
                .blur_abc
                .get()
                .map_or(self.textures.carplay, |(_, b, _)| b.tex);
            let rev_tex = self.textures.active_reverse();
            let cp_tex = self.textures.carplay;
            self.with_offscreen_predraw_viewport(fbo_bg.fbo, 1, 1, false, |gl| unsafe {
                (gl.use_program)(comp.prog);
                (gl.active_texture)(GL_TEXTURE0);
                (gl.bind_texture)(GL_TEXTURE_2D, mist_tex);
                (gl.uniform_1i)(comp.u_mist_tex, 0);
                (gl.active_texture)(GL_TEXTURE1);
                (gl.bind_texture)(GL_TEXTURE_2D, cp_tex);
                (gl.uniform_1i)(comp.u_cp_sharp, 1);
                (gl.active_texture)(GL_TEXTURE0 + 2);
                (gl.bind_texture)(GL_TEXTURE_2D, blur_tex);
                (gl.uniform_1i)(comp.u_cp_blur, 2);
                (gl.active_texture)(GL_TEXTURE0 + 3);
                (gl.bind_texture)(GL_TEXTURE_2D, rev_tex);
                (gl.uniform_1i)(comp.u_rev_tex, 3);
                (gl.uniform_1f)(comp.u_cp_w, 0.0);
                (gl.uniform_1f)(comp.u_cp_bg_vis, 1.0);
                (gl.uniform_1f)(comp.u_wake, 1.0);
                (gl.uniform_1f)(comp.u_day_w, 0.0);
                (gl.uniform_1f)(comp.u_rev_w, 0.0);
                if comp.u_transition >= 0 {
                    (gl.uniform_4f)(comp.u_transition, 0.0, 0.0, 1.0, 0.0);
                }
                self.draw_static_2d_strip(self.vbo_fs_quad);
            });
            self.cp_blur.backdrop_cache = None;
        }
    }

    fn predraw_vol_veil(&self) {
        if let (Some((fbo_a, _, fbo_c)), Some(vol_veil)) =
            (self.fbos.blur_abc.get(), self.programs.vol_veil.get())
        {
            // `VOL_VEIL_VERT` maps `vbo_vol_strip` (`aPos.x in [528..800]`) to `ndcX in [+0.32..+1.0]`.
            // A `2x1` viewport maps that span to `winX in [1.32..2.00]`, cleanly rasterizing pixel (1, 0).
            self.with_offscreen_predraw_viewport(fbo_c.fbo, 2, 1, true, |gl| unsafe {
                (gl.use_program)(vol_veil.prog);
                (gl.active_texture)(GL_TEXTURE0);
                (gl.bind_texture)(GL_TEXTURE_2D, fbo_a.tex);
                (gl.uniform_1i)(vol_veil.u_blur_tex, 0);
                (gl.uniform_4f)(vol_veil.u_vol_params, 1.0, 1.0, 0.0, 1.0);
                (gl.uniform_4f)(vol_veil.u_tip_glow, 700.0, 240.0, 0.05, 0.0);
                (gl.uniform_3f)(vol_veil.u_accent_rgb, 0.85, 0.91, 0.98);
                self.draw_static_2d_strip(self.vbo_vol_strip);
            });
        }
    }

    fn predraw_mist(&self) {
        if !self.mist_state.valid
            && let (Some(fbo_mist), Some(mist)) = (self.fbos.mist.get(), self.programs.mist.get())
        {
            self.with_offscreen_predraw_viewport(fbo_mist.fbo, 1, 1, false, |gl| unsafe {
                (gl.use_program)(mist.prog);
                (gl.uniform_1f)(mist.u_time, 0.0);
                (gl.uniform_3f)(mist.u_col_a, 0.25, 0.35, 0.50);
                (gl.uniform_3f)(mist.u_col_b, 0.10, 0.16, 0.28);
                (gl.uniform_1f)(mist.u_set_w, 0.0);
                (gl.uniform_1f)(mist.u_wake, 1.0);
                (gl.uniform_1f)(mist.u_cam_z, 0.0);
                (gl.uniform_1f)(mist.u_cam_vel, 0.0);
                (gl.uniform_4f)(mist.u_cam_pose, 0.0, 0.0, 0.0, 0.0);
                (gl.uniform_2f)(mist.u_focus_pos, 0.5, 0.5);
                (gl.uniform_1f)(mist.u_home_shift, 0.0);
                (gl.uniform_1f)(mist.u_day_w, 0.0);
                (gl.uniform_1f)(mist.u_ripple, 0.0);
                self.draw_static_2d_strip(self.vbo_fs_quad);
            });
        }
    }

    fn predraw_blit_and_mercury(&self) {
        if let Some((_, _, fbo_c)) = self.fbos.blur_abc.get() {
            if let Some(blit) = self.programs.blit_2d.get() {
                let src_tex = self
                    .fbos
                    .mist
                    .get()
                    .map_or(self.textures.carplay, |m| m.tex);
                self.with_offscreen_predraw_viewport(fbo_c.fbo, 1, 1, false, |gl| unsafe {
                    (gl.use_program)(blit.prog);
                    (gl.active_texture)(GL_TEXTURE0);
                    (gl.bind_texture)(GL_TEXTURE_2D, src_tex);
                    (gl.uniform_1i)(blit.u_tex, 0);
                    self.draw_static_2d_strip(self.vbo_fs_quad);
                });
            }
            if let Some(deint2d) = self.programs.reverse_deint_2d.get() {
                let rev_tex = self.textures.active_reverse();
                self.with_offscreen_predraw_viewport(fbo_c.fbo, 1, 1, false, |gl| unsafe {
                    (gl.use_program)(deint2d.prog);
                    (gl.active_texture)(GL_TEXTURE0);
                    (gl.bind_texture)(GL_TEXTURE_2D, rev_tex);
                    (gl.uniform_1i)(deint2d.u_rev_tex, 0);
                    if deint2d.u_deint >= 0 {
                        (gl.uniform_4f)(
                            deint2d.u_deint,
                            1.0,
                            1.0,
                            1.0 / SCREEN_H as f32,
                            SCREEN_H as f32,
                        );
                    }
                    self.draw_static_2d_strip(self.vbo_fs_quad);
                });
            }
            if let Some(merc) = self.programs.mercury.get() {
                let identity_mvp: [f32; 16] = [
                    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
                ];
                self.with_offscreen_predraw_viewport(fbo_c.fbo, 1, 1, true, |gl| unsafe {
                    (gl.use_program)(merc.prog);
                    (gl.uniform_matrix_4fv)(merc.u_mvp, 1, GL_FALSE, identity_mvp.as_ptr());
                    (gl.uniform_2f)(merc.u_dot_pos, 0.0, 0.0);
                    (gl.uniform_3f)(merc.u_col_a, 0.85, 0.91, 0.98);
                    (gl.uniform_1f)(merc.u_alpha, 0.0);
                    (gl.uniform_1f)(merc.u_day_boost, 0.0);
                    self.draw_static_2d_strip(self.vbo_fs_quad);
                });
            }
        }
    }

    /// Pre-warm Mesa `etnaviv` Vivante GC2000 hardware ISA variants for `UNBLUR_EXT_FRAG`,
    /// `REVERSE_EXT_FRAG`, and `KAWASE_EXT_FRAG` with an already-bound live NV12 external texture.
    pub fn warm_next_external_nv12_variant(&mut self) -> bool {
        let Some((cp_tex, true)) = self.textures.external_carplay else {
            return false;
        };
        self.warm_next_external_nv12_variant_with_tex(cp_tex)
    }

    /// Pre-warm one external-OES NV12 shader variant step using an explicit `GL_TEXTURE_EXTERNAL_OES`
    /// texture bound by the host. Split across 3 calm idle frames (`UNBLUR_EXT`, `REVERSE_EXT`,
    /// `KAWASE_EXT`).
    pub fn warm_next_external_nv12_variant_with_tex(&mut self, cp_tex: GLuint) -> bool {
        if !self.warmup.deferred_warm_allowed
            || self.warmup.ext_nv12_warmed_mask == 0b111
            || cp_tex == 0
        {
            return false;
        }
        if !(self.gl.is_gles && self.gl.has_external_oes) {
            return false;
        }
        let Some((_, _, fbo_c)) = self.ensure_blur_fbos() else {
            return false;
        };

        if (self.warmup.ext_nv12_warmed_mask & 0b001) == 0 {
            self.warmup.ext_nv12_warmed_mask |= 0b001;
            if let Some(unblur_ext) = self.ensure_unblur_ext() {
                let cp_2d = self.textures.carplay;
                self.with_offscreen_predraw_viewport(fbo_c.fbo, 1, 1, false, |gl| unsafe {
                    (gl.use_program)(unblur_ext.prog);
                    (gl.active_texture)(GL_TEXTURE0);
                    (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, cp_tex);
                    (gl.uniform_1i)(unblur_ext.u_cp_sharp, 0);
                    (gl.active_texture)(GL_TEXTURE0 + 1);
                    (gl.bind_texture)(GL_TEXTURE_2D, cp_2d);
                    (gl.uniform_1i)(unblur_ext.u_cp_blur, 1);
                    (gl.uniform_4f)(unblur_ext.u_params, 0.5, 1.18, 0.48, 0.0);
                    self.draw_static_2d_strip(self.vbo_fs_quad);
                    (gl.active_texture)(GL_TEXTURE0);
                    (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, 0);
                });
            }
            return true;
        }

        if (self.warmup.ext_nv12_warmed_mask & 0b010) == 0 {
            self.warmup.ext_nv12_warmed_mask |= 0b010;
            if let Some(rev_ext) = self.ensure_reverse_ext() {
                self.with_offscreen_predraw_viewport(fbo_c.fbo, 1, 1, false, |gl| unsafe {
                    (gl.use_program)(rev_ext.prog);
                    (gl.active_texture)(GL_TEXTURE0);
                    (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, cp_tex);
                    (gl.uniform_1i)(rev_ext.u_rev_tex, 0);
                    if rev_ext.u_rev_alpha >= 0 {
                        (gl.uniform_1f)(rev_ext.u_rev_alpha, 1.0);
                    }
                    self.draw_static_2d_strip(self.vbo_fs_quad);
                    (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, 0);
                });
            }
            return true;
        }

        if (self.warmup.ext_nv12_warmed_mask & 0b100) == 0 {
            self.warmup.ext_nv12_warmed_mask |= 0b100;
            if let Some(kawase_ext) = self.ensure_kawase_ext() {
                self.with_offscreen_predraw_viewport(fbo_c.fbo, 1, 1, false, |gl| unsafe {
                    (gl.use_program)(kawase_ext.prog);
                    (gl.active_texture)(GL_TEXTURE0);
                    (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, cp_tex);
                    (gl.uniform_1i)(kawase_ext.u_tex, 0);
                    (gl.uniform_2f)(
                        kawase_ext.u_half_pixel,
                        1.0 / SCREEN_W as f32,
                        1.0 / SCREEN_H as f32,
                    );
                    (gl.uniform_1f)(kawase_ext.u_offset, 1.75);
                    (gl.uniform_1f)(kawase_ext.u_sat, 1.22);
                    (gl.uniform_1f)(kawase_ext.u_flip_y, 1.0);
                    self.draw_static_2d_strip(self.vbo_fs_quad);
                    (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, 0);
                });
            }
            return true;
        }

        false
    }
}
