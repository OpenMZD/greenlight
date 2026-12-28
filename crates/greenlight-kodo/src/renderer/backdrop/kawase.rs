//! PASS 1–2: Quarter-resolution atmospheric mist and pipelined 2-pass Dual-Kawase blur pyramid.

use crate::renderer::KodoRenderer;
use crate::renderer::gl::*;
use crate::renderer::resources::{BLUR_A_H, BLUR_A_W, FboTarget, KawaseProgram};
use crate::state::KodoFrameState;
use crate::{SCREEN_H, SCREEN_W};

/// Source texture and kernel parameters for one Kawase blur pass.
struct KawasePassSpec {
    src_tex: GLuint,
    is_external: bool,
    fallback_2d_tex: GLuint,
    dst: FboTarget,
    half_px: (f32, f32),
    offset: f32,
    sat: f32,
    flip_y: f32,
    vib_gain: f32,
}

impl KodoRenderer {
    pub(in crate::renderer) fn run_mist_pass(&mut self, f: &KodoFrameState) {
        let Some(fbo_mist) = self.ensure_fbo_mist() else {
            return;
        };
        let Some(mist) = self.ensure_mist() else {
            return;
        };
        let veil_home_reveal = if f.boot_veil.phase == crate::state::BootVeilPhase::ExitingToHome
            && f.boot_veil.alpha > 0.002
        {
            (1.0 - f.boot_veil.alpha).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let curtain_vis = (1.0 - f.screen_curtain.clamp(0.0, 1.0)).clamp(0.0, 1.0);
        let stage1_wake = if f.awake {
            let s1 = crate::state::ease_out_cubic_01(f.wake_reveal_u / 0.50) * veil_home_reveal;
            if s1 <= 0.001 { 0.0 } else { 0.18 + 0.82 * s1 }
        } else {
            f.wake
        } * curtain_vis;
        let eff_wake = if self.mist_state.fade < 0.999 {
            stage1_wake * (0.18 + 0.82 * self.mist_state.fade.clamp(0.0, 1.0))
        } else {
            stage1_wake
        };
        let gl = &self.gl;
        unsafe {
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo_mist.fbo);
            (gl.viewport)(0, 0, fbo_mist.w, fbo_mist.h);
            (gl.disable)(GL_BLEND);
            (gl.use_program)(mist.prog);
            (gl.uniform_1f)(mist.u_time, f.time_s);
            (gl.uniform_3f)(mist.u_col_a, f.col_a[0], f.col_a[1], f.col_a[2]);
            (gl.uniform_3f)(mist.u_col_b, f.col_b[0], f.col_b[1], f.col_b[2]);
            (gl.uniform_1f)(mist.u_set_w, f.screen_w[1]);
            (gl.uniform_1f)(mist.u_wake, eff_wake);
            (gl.uniform_1f)(mist.u_cam_z, f.cam_z);
            (gl.uniform_1f)(mist.u_cam_vel, f.cam_vel);
            (gl.uniform_4f)(
                mist.u_cam_pose,
                f.cam_pose[0],
                f.cam_pose[1],
                f.cam_pose[2],
                f.cam_pose[3],
            );
            (gl.uniform_2f)(mist.u_focus_pos, f.focus_pos[0], f.focus_pos[1]);
            (gl.uniform_1f)(mist.u_home_shift, f.home_scroll);
            (gl.uniform_1f)(mist.u_day_w, f.day_w);
            (gl.uniform_1f)(mist.u_ripple, f.ripple);
            self.draw_static_2d_strip(self.vbo_fs_quad);
        }
        self.mist_state.valid = true;
        self.mist_state.generation = self.mist_state.generation.wrapping_add(1);
        self.mist_state.last_day_w = f.day_w;
        self.mist_state.last_screen = Some(f.screen);
        self.last_stats.draw_calls += 1;
        self.last_stats.mist_ran = true;
    }

    /// Stage 1 of the pipelined 2-pass Kawase bokeh capture (`800x480 -> 160x96` into `fbo_blur_a`).
    pub(in crate::renderer) fn run_kawase_k1(
        &mut self,
        src_tex: GLuint,
        is_external: bool,
        fallback_2d_tex: GLuint,
        sat_boost: f32,
    ) -> bool {
        let Some((fbo_blur_a, _, _)) = self.ensure_blur_fbos() else {
            return false;
        };
        let Some(kawase_2d) = self.ensure_kawase() else {
            return false;
        };
        let kawase_ext = if is_external {
            self.ensure_kawase_ext()
        } else {
            None
        };
        self.kawase_pass(
            kawase_2d,
            kawase_ext,
            &KawasePassSpec {
                src_tex,
                is_external,
                fallback_2d_tex,
                dst: fbo_blur_a,
                half_px: (1.0 / SCREEN_W as f32, 1.0 / SCREEN_H as f32),
                offset: 1.75,
                sat: sat_boost,
                flip_y: 1.0,
                vib_gain: 0.0,
            },
        );
        self.last_stats.draw_calls += 1;
        self.last_stats.kawase_passes = self.last_stats.kawase_passes.saturating_add(1);
        self.vol_frost.valid = true;
        true
    }

    /// Stage 2 of the pipelined 2-pass Kawase bokeh capture (`160x96 -> 80x48` into `fbo_blur_b`
    /// with pre-baked Apple Dark Vibrancy).
    pub(in crate::renderer) fn run_kawase_k2_from_a(&mut self, vib_gain: f32) -> bool {
        let Some((fbo_blur_a, fbo_blur_b, _)) = self.ensure_blur_fbos() else {
            return false;
        };
        let Some(kawase_2d) = self.ensure_kawase() else {
            return false;
        };
        self.kawase_pass(
            kawase_2d,
            None,
            &KawasePassSpec {
                src_tex: fbo_blur_a.tex,
                is_external: false,
                fallback_2d_tex: fbo_blur_a.tex,
                dst: fbo_blur_b,
                half_px: (0.5 / BLUR_A_W as f32, 0.5 / BLUR_A_H as f32),
                offset: 2.25,
                sat: 1.0,
                flip_y: 0.0,
                vib_gain,
            },
        );
        self.cp_blur.blur_b_gen = self.cp_blur.blur_b_gen.wrapping_add(1);
        self.last_stats.draw_calls += 1;
        self.last_stats.kawase_passes = self.last_stats.kawase_passes.saturating_add(1);
        true
    }

    /// Complete 2-pass Kawase bokeh capture (`800x480 -> 160x96 -> 80x48`).
    pub(in crate::renderer) fn run_kawase_2pass(
        &mut self,
        src_tex: GLuint,
        is_external: bool,
        fallback_2d_tex: GLuint,
        sat_boost: f32,
        vib_gain: f32,
    ) {
        if self.run_kawase_k1(src_tex, is_external, fallback_2d_tex, sat_boost) {
            let _ = self.run_kawase_k2_from_a(vib_gain);
        }
    }

    /// Single-pass `160x96` K1 optical frost into `fbo_blur_a` only (never touches `fbo_blur_b`).
    pub(in crate::renderer) fn run_vol_wing_frost(
        &mut self,
        src_tex: GLuint,
        is_external: bool,
        fallback_2d_tex: GLuint,
    ) {
        let Some((fbo_blur_a, _, _)) = self.ensure_blur_fbos() else {
            return;
        };
        let Some(kawase_2d) = self.ensure_kawase() else {
            return;
        };
        let kawase_ext = if is_external {
            self.ensure_kawase_ext()
        } else {
            None
        };
        self.kawase_pass(
            kawase_2d,
            kawase_ext,
            &KawasePassSpec {
                src_tex,
                is_external,
                fallback_2d_tex,
                dst: fbo_blur_a,
                half_px: (1.0 / SCREEN_W as f32, 1.0 / SCREEN_H as f32),
                offset: 1.8,
                sat: 1.08,
                flip_y: 1.0,
                vib_gain: 0.0,
            },
        );
        self.last_stats.draw_calls += 1;
        self.vol_frost.valid = true;
    }

    fn kawase_pass(
        &self,
        kawase_2d: KawaseProgram,
        kawase_ext: Option<KawaseProgram>,
        spec: &KawasePassSpec,
    ) {
        let gl = &self.gl;
        let (prog_info, target, bound_tex, used_ext) = if spec.is_external {
            if let Some(ext) = kawase_ext {
                (ext, GL_TEXTURE_EXTERNAL_OES, spec.src_tex, true)
            } else {
                (kawase_2d, GL_TEXTURE_2D, spec.fallback_2d_tex, false)
            }
        } else {
            (kawase_2d, GL_TEXTURE_2D, spec.src_tex, false)
        };
        unsafe {
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, spec.dst.fbo);
            (gl.viewport)(0, 0, spec.dst.w, spec.dst.h);
            (gl.disable)(GL_BLEND);
            (gl.use_program)(prog_info.prog);
            (gl.active_texture)(GL_TEXTURE0);
            (gl.bind_texture)(target, bound_tex);
            (gl.uniform_1i)(prog_info.u_tex, 0);
            (gl.uniform_2f)(prog_info.u_half_pixel, spec.half_px.0, spec.half_px.1);
            (gl.uniform_1f)(prog_info.u_offset, spec.offset);
            (gl.uniform_1f)(prog_info.u_sat, spec.sat);
            (gl.uniform_1f)(prog_info.u_flip_y, spec.flip_y);
            if prog_info.u_vib_gain >= 0 {
                (gl.uniform_1f)(prog_info.u_vib_gain, spec.vib_gain);
            }
            self.draw_static_2d_strip(self.vbo_fs_quad);
            if used_ext {
                (gl.bind_texture)(GL_TEXTURE_EXTERNAL_OES, 0);
            }
        }
    }

    /// Clear `fbo_blur_b` (`80x48` = 3,840 px) to pure `#000000` when Reverse exit completes so
    /// zero stale backup-camera pixels can survive in `fbo_blur_b` VRAM.
    pub(in crate::renderer) fn clear_blur_b_to_black(&mut self, restore_fbo: GLuint) {
        let Some((_, fbo_b, _)) = self.fbos.blur_abc.get() else {
            return;
        };
        let gl = &self.gl;
        unsafe {
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo_b.fbo);
            (gl.viewport)(0, 0, fbo_b.w, fbo_b.h);
            (gl.disable)(GL_BLEND);
            (gl.clear_color)(0.0, 0.0, 0.0, 1.0);
            (gl.clear)(GL_COLOR_BUFFER_BIT);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, restore_fbo);
            (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);
        }
    }
}
