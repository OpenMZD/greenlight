//! PASS 3: Full-screen base composite (direct external-OES CarPlay, rack-focus un-blur, cached
//! 160x96 pre-composited backdrop, and full-res 2D composite fallback).

mod kawase;
mod reverse;

pub use reverse::ReverseDeinterlaceState;
#[cfg(test)]
pub(in crate::renderer) use reverse::eval_reverse_deinterlace_rgb;

use super::resources::{BackdropCacheKey, Blit2dProgram, CompositeProgram};
use super::{BackdropDrawKind, KodoRenderer};
use crate::renderer::gl::*;
use crate::state::KodoFrameState;
use crate::{SCREEN_H, SCREEN_W};

/// Parameters for `KodoRenderer::draw_base_composite`.
pub(super) struct BaseCompositeSpec {
    pub(super) target_fbo: GLuint,
    pub(super) transition: [f32; 4],
    pub(super) unblurring_cp: bool,
    pub(super) unblur_fade_from_dark: f32,
    pub(super) force_direct_cp_blit: bool,
}

/// Bindings and uniform weights for one `COMPOSITE_FRAG` pass into a destination FBO.
struct CompositePassSpec {
    dst_fbo: GLuint,
    dst_w: GLsizei,
    dst_h: GLsizei,
    mist_tex: GLuint,
    cp_tex: GLuint,
    blur_tex: GLuint,
    rev_tex: GLuint,
    cp_w: f32,
    cp_bg_vis: f32,
    wake: f32,
    day_w: f32,
    transition: [f32; 4],
}

#[inline]
fn q1000(v: f32) -> u16 {
    (v.clamp(0.0, 4.0) * 1000.0).round() as u16
}

impl KodoRenderer {
    fn draw_blit_2d(&mut self, target_fbo: GLuint, tex: GLuint, blit: Blit2dProgram) {
        let gl = &self.gl;
        unsafe {
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, target_fbo);
            (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);
            (gl.disable)(GL_BLEND);
            (gl.use_program)(blit.prog);
            (gl.active_texture)(GL_TEXTURE0);
            (gl.bind_texture)(GL_TEXTURE_2D, tex);
            (gl.uniform_1i)(blit.u_tex, 0);
            self.draw_static_2d_strip(self.vbo_fs_quad);
        }
        self.last_stats.backdrop_kind = BackdropDrawKind::Blit2d;
        self.last_stats.draw_calls += 1;
        self.last_stats.fullscreen_passes += 1;
    }

    fn draw_composite_to_fbo(&self, comp: CompositeProgram, spec: &CompositePassSpec) {
        let gl = &self.gl;
        unsafe {
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, spec.dst_fbo);
            (gl.viewport)(0, 0, spec.dst_w, spec.dst_h);
            (gl.disable)(GL_BLEND);
            (gl.use_program)(comp.prog);

            (gl.active_texture)(GL_TEXTURE0);
            (gl.bind_texture)(GL_TEXTURE_2D, spec.mist_tex);
            (gl.uniform_1i)(comp.u_mist_tex, 0);

            (gl.active_texture)(GL_TEXTURE1);
            (gl.bind_texture)(GL_TEXTURE_2D, spec.cp_tex);
            (gl.uniform_1i)(comp.u_cp_sharp, 1);

            (gl.active_texture)(GL_TEXTURE0 + 2);
            (gl.bind_texture)(GL_TEXTURE_2D, spec.blur_tex);
            (gl.uniform_1i)(comp.u_cp_blur, 2);

            (gl.active_texture)(GL_TEXTURE0 + 3);
            (gl.bind_texture)(GL_TEXTURE_2D, spec.rev_tex);
            (gl.uniform_1i)(comp.u_rev_tex, 3);

            (gl.uniform_1f)(comp.u_cp_w, spec.cp_w);
            (gl.uniform_1f)(comp.u_cp_bg_vis, spec.cp_bg_vis);
            (gl.uniform_1f)(comp.u_wake, spec.wake);
            (gl.uniform_1f)(comp.u_day_w, spec.day_w);
            (gl.uniform_1f)(comp.u_rev_w, 0.0);
            if comp.u_transition >= 0 {
                (gl.uniform_4f)(
                    comp.u_transition,
                    spec.transition[0],
                    spec.transition[1],
                    spec.transition[2],
                    spec.transition[3],
                );
            }
            if comp.u_rev_deint >= 0 {
                (gl.uniform_4f)(comp.u_rev_deint, 0.0, 0.0, 0.0, 0.0);
            }

            self.draw_static_2d_strip(self.vbo_fs_quad);
            (gl.active_texture)(GL_TEXTURE0);
        }
    }

    fn try_draw_direct_ext_carplay(&mut self, target_fbo: GLuint, eligible: bool) -> bool {
        if let (true, Some((cp_tex, true))) = (eligible, self.textures.external_carplay)
            && let Some(direct_ext) = self.ensure_reverse_ext()
        {
            let gl = &self.gl;
            unsafe {
                (gl.bind_framebuffer)(GL_FRAMEBUFFER, target_fbo);
                (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);
                (gl.disable)(GL_BLEND);
                (gl.use_program)(direct_ext.prog);
                (gl.active_texture)(GL_TEXTURE0);
                (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, cp_tex);
                (gl.uniform_1i)(direct_ext.u_rev_tex, 0);
                if direct_ext.u_rev_alpha >= 0 {
                    (gl.uniform_1f)(direct_ext.u_rev_alpha, 1.0);
                }
                if direct_ext.u_deint >= 0 {
                    (gl.uniform_4f)(direct_ext.u_deint, 0.0, 0.0, 0.0, 0.0);
                }
                self.draw_static_2d_strip(self.vbo_fs_quad);
                (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, 0);
            }
            self.last_stats.draw_calls += 1;
            self.last_stats.fullscreen_passes += 1;
            return true;
        }
        false
    }

    fn try_draw_unblur_ext_carplay(
        &mut self,
        spec: &BaseCompositeSpec,
        blur_tex_2d: GLuint,
        optical_cp_w: f32,
        fade_from_dark: f32,
    ) -> bool {
        if spec.unblurring_cp
            && let Some((cp_tex, true)) = self.textures.external_carplay
            && let Some(unblur_ext) = self.ensure_unblur_ext()
        {
            let gl = &self.gl;
            unsafe {
                (gl.bind_framebuffer)(GL_FRAMEBUFFER, spec.target_fbo);
                (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);
                (gl.disable)(GL_BLEND);
                (gl.use_program)(unblur_ext.prog);

                (gl.active_texture)(GL_TEXTURE0);
                (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, cp_tex);
                (gl.uniform_1i)(unblur_ext.u_cp_sharp, 0);

                (gl.active_texture)(GL_TEXTURE0 + 1);
                (gl.bind_texture)(GL_TEXTURE_2D, blur_tex_2d);
                (gl.uniform_1i)(unblur_ext.u_cp_blur, 1);

                (gl.uniform_4f)(
                    unblur_ext.u_params,
                    optical_cp_w,
                    spec.transition[1],
                    spec.transition[2],
                    fade_from_dark,
                );

                self.draw_static_2d_strip(self.vbo_fs_quad);

                (gl.active_texture)(GL_TEXTURE0);
                (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, 0);
            }
            self.last_stats.draw_calls += 1;
            self.last_stats.fullscreen_passes += 1;
            self.last_stats.backdrop_kind = BackdropDrawKind::ExtCarPlayComposite;
            return true;
        }
        false
    }

    pub(super) fn draw_base_composite(&mut self, f: &KodoFrameState, spec: &BaseCompositeSpec) {
        let has_sharp_cp = self.has_sharp_carplay_surface();
        let modal_scrim_w = spec.transition[0].clamp(0.0, 1.0);
        let unblurring_from_rev = spec.unblurring_cp
            && f.reverse.exit_phase == crate::state::ReverseExitPhase::UnblurringCarPlay;
        let fade_from_dark = if spec.unblurring_cp && !unblurring_from_rev {
            spec.unblur_fade_from_dark.clamp(0.0, 1.0)
        } else {
            0.0
        };
        #[cfg(test)]
        {
            self.last_stats.probe.unblur_fade_from_dark = fade_from_dark;
            self.last_stats.probe.composite_unblur_branch = spec.unblurring_cp;
        }

        let curtain_vis = (1.0 - f.screen_curtain.clamp(0.0, 1.0)).clamp(0.0, 1.0);
        let eff_wake = (f.wake.clamp(0.0, 1.0) * curtain_vis).clamp(0.0, 1.0);

        let optical_cp_w = if unblurring_from_rev {
            f.reverse.exit_progress.clamp(0.0, 1.0)
        } else if f.screen == crate::state::Screen::CarPlay
            || (f.screen == crate::state::Screen::Reverse
                && f.reverse.camera.is_warming_up()
                && f.prev_screen == crate::state::Screen::CarPlay)
        {
            f.carplay.unblur.clamp(0.0, 1.0) * (1.0 - modal_scrim_w) * eff_wake
        } else {
            f.carplay.w.clamp(0.0, 1.0) * (1.0 - modal_scrim_w)
        };

        // Guard against full-screen backup-cam flash during `UnblurringCarPlay` mid-flight re-lock.
        if unblurring_from_rev
            && !has_sharp_cp
            && self.rev_blur.holds_reverse
            && optical_cp_w > 0.05
        {
            self.clear_target_rgb(spec.target_fbo, 0.0, 0.0, 0.0);
            self.last_stats.fullscreen_passes += 1;
            return;
        }

        let direct_ext_eligible = spec.force_direct_cp_blit
            || (optical_cp_w >= 0.999
                && modal_scrim_w <= 0.001
                && spec.transition[3] <= 0.001
                && eff_wake >= 0.999
                && (f.screen == crate::state::Screen::CarPlay
                    || (f.screen == crate::state::Screen::Reverse
                        && f.reverse.camera.is_warming_up()
                        && f.prev_screen == crate::state::Screen::CarPlay)));
        if self.try_draw_direct_ext_carplay(spec.target_fbo, direct_ext_eligible) {
            return;
        }

        let blur_tex_2d = self
            .fbos
            .blur_abc
            .get()
            .map(|(_, b, _)| b.tex)
            .unwrap_or(self.textures.carplay);

        if self.try_draw_unblur_ext_carplay(spec, blur_tex_2d, optical_cp_w, fade_from_dark) {
            return;
        }

        let blur_only_cp = spec.transition[3] <= 0.001
            && spec.transition[1] <= 0.5
            && (self.textures.external_carplay.is_some()
                || !has_sharp_cp
                || (self.cp_blur.valid
                    && !self.rev_blur.holds_reverse
                    && f.screen != crate::state::Screen::CarPlay));

        let effective_cp_w = if has_sharp_cp || (blur_only_cp && self.has_live_carplay_surface()) {
            optical_cp_w
        } else {
            0.0
        };
        let force_cp_bg =
            f.screen == crate::state::Screen::CarPlay && f.carplay.enter_from.is_none();
        let effective_cp_bg_vis = if spec.unblurring_cp {
            1.0
        } else if has_sharp_cp && (self.cp_blur.valid || force_cp_bg) {
            self.effective_cp_bg_vis(f)
                .max(if force_cp_bg { 1.0 } else { 0.0 })
        } else if self.cp_blur.retained {
            f.carplay
                .bg_vis
                .max(f.carplay.w)
                .max(if force_cp_bg { 1.0 } else { 0.0 })
        } else {
            0.0
        };
        #[cfg(test)]
        {
            self.last_stats.probe.effective_cp_bg_vis = effective_cp_bg_vis;
        }

        // Fast-Path 3: Pure mist direct blit via 1-sampler `BLIT_2D_FRAG`.
        let cp_underlay_vis = effective_cp_w.max(effective_cp_bg_vis * eff_wake);
        if !spec.unblurring_cp
            && cp_underlay_vis <= 0.01
            && modal_scrim_w <= 0.001
            && spec.transition[3] <= 0.001
            && self.mist_state.valid
            && let Some(fbo_mist) = self.fbos.mist.get()
            && let Some(blit) = self.ensure_blit_2d()
        {
            self.draw_blit_2d(spec.target_fbo, fbo_mist.tex, blit);
            return;
        }

        let Some(comp) = self.ensure_composite() else {
            return;
        };
        let params = BackdropCompositeInputs {
            blur_tex_2d,
            effective_cp_w,
            effective_cp_bg_vis,
            #[cfg(test)]
            optical_cp_w,
            fade_from_dark,
            blur_only_cp,
            #[cfg(test)]
            unblurring_from_rev,
        };
        self.draw_cached_or_full_composite(f, comp, spec, &params);
    }

    fn draw_cached_or_full_composite(
        &mut self,
        f: &KodoFrameState,
        comp: CompositeProgram,
        spec: &BaseCompositeSpec,
        p: &BackdropCompositeInputs,
    ) {
        let cp_tex_2d = match self.textures.external_carplay {
            Some((tex, false)) if !p.blur_only_cp => tex,
            _ => self.textures.carplay,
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
        let transition_z = if p.blur_only_cp {
            1.0
        } else {
            spec.transition[2]
        };

        let curtain_vis = (1.0 - f.screen_curtain.clamp(0.0, 1.0)).clamp(0.0, 1.0);
        let eff_wake = (f.wake.clamp(0.0, 1.0) * curtain_vis).clamp(0.0, 1.0);
        // Fast-Path 4: Cached 160x96 pre-composited blur-only backdrop.
        let lowres_backdrop_eligible = !spec.unblurring_cp
            && (p.blur_only_cp || p.effective_cp_w <= 0.001)
            && self.mist_state.valid;
        if lowres_backdrop_eligible
            && let (Some(fbo_bg), Some(blit)) = (self.ensure_fbo_backdrop(), self.ensure_blit_2d())
        {
            let cache_key = BackdropCacheKey {
                mist_tex: mist_tex_2d,
                blur_tex: p.blur_tex_2d,
                mist_gen: self.mist_state.generation,
                blur_b_gen: self.cp_blur.blur_b_gen,
                cp_w_q: q1000(p.effective_cp_w),
                cp_bg_vis_q: q1000(p.effective_cp_bg_vis),
                wake_q: q1000(eff_wake),
                day_w_q: q1000(f.day_w),
                modal_w_q: q1000(spec.transition[0]),
                zoom_q: q1000(spec.transition[1]),
                smoke_q: q1000(transition_z),
                dissolve_q: q1000(spec.transition[3]),
            };
            if self.cp_blur.backdrop_cache != Some(cache_key) {
                self.draw_composite_to_fbo(
                    comp,
                    &CompositePassSpec {
                        dst_fbo: fbo_bg.fbo,
                        dst_w: fbo_bg.w,
                        dst_h: fbo_bg.h,
                        mist_tex: mist_tex_2d,
                        cp_tex: cp_tex_2d,
                        blur_tex: p.blur_tex_2d,
                        rev_tex: rev_tex_2d,
                        cp_w: p.effective_cp_w,
                        cp_bg_vis: p.effective_cp_bg_vis,
                        wake: eff_wake,
                        day_w: f.day_w,
                        transition: [
                            spec.transition[0],
                            spec.transition[1],
                            transition_z,
                            spec.transition[3],
                        ],
                    },
                );
                self.cp_blur.backdrop_cache = Some(cache_key);
                self.last_stats.draw_calls += 1;
                self.last_stats.backdrop_composited = true;
            }
            self.draw_blit_2d(spec.target_fbo, fbo_bg.tex, blit);
            return;
        }

        // Full-res 800x480 fallback (`GL_TEXTURE_2D` sharp CarPlay preview & un-blur).
        let comp_t0 = if spec.unblurring_cp {
            p.fade_from_dark
        } else {
            spec.transition[0]
        };
        let (comp_t1, comp_t2, comp_t3) = if !spec.unblurring_cp && spec.transition[3] <= 0.001 {
            (0.0, transition_z, 0.0)
        } else {
            (spec.transition[1], transition_z, spec.transition[3])
        };
        #[cfg(test)]
        {
            if comp_t1 > 0.5 && comp_t3 <= 0.001 && self.rev_blur.holds_reverse {
                self.last_stats.probe.flashed_reverse_blur_in_composite =
                    !p.unblurring_from_rev || p.effective_cp_w <= 0.001 && p.optical_cp_w > 0.05;
            }
        }
        self.draw_composite_to_fbo(
            comp,
            &CompositePassSpec {
                dst_fbo: spec.target_fbo,
                dst_w: SCREEN_W as GLsizei,
                dst_h: SCREEN_H as GLsizei,
                mist_tex: mist_tex_2d,
                cp_tex: cp_tex_2d,
                blur_tex: p.blur_tex_2d,
                rev_tex: rev_tex_2d,
                cp_w: p.effective_cp_w,
                cp_bg_vis: p.effective_cp_bg_vis,
                wake: eff_wake,
                day_w: f.day_w,
                transition: [comp_t0, comp_t1, comp_t2, comp_t3],
            },
        );
        self.last_stats.backdrop_kind = BackdropDrawKind::DirectComposite;
        self.last_stats.draw_calls += 1;
        self.last_stats.fullscreen_passes += 1;
    }
}

struct BackdropCompositeInputs {
    blur_tex_2d: GLuint,
    effective_cp_w: f32,
    effective_cp_bg_vis: f32,
    #[cfg(test)]
    optical_cp_w: f32,
    fade_from_dark: f32,
    blur_only_cp: bool,
    #[cfg(test)]
    unblurring_from_rev: bool,
}
