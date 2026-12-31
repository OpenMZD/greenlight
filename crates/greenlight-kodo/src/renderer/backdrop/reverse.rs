// SPDX-License-Identifier: GPL-3.0-or-later
//! Single-pass non-blended FMVSS 111 Reverse camera video renderer (direct external-OES,
//! external-OES optical blur mix, 2D composite fallback, and motion-adaptive 60p deinterlacing).

use crate::renderer::KodoRenderer;
use crate::renderer::gl::*;
use crate::{SCREEN_H, SCREEN_W};

/// Single-pass motion-adaptive 60p deinterlacing state for interlaced-BT Reverse camera feeds
/// (`V4L2_FIELD_INTERLACED_BT`: odd rows = Bottom Field `t=0`, even rows = Top Field `t=16.67 ms`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReverseDeinterlaceState {
    /// Enable shader deinterlacing (`false` = passthrough for progressive `vdic_60p` / simulator).
    pub enabled: bool,
    /// Active chronological field phase (`0` = Bottom Field / odd rows, `1` = Top Field / even rows).
    pub field_phase: u8,
    /// Source camera texture height in scanlines (typically `480`).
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
    /// Encode as GLSL `uDeint` / `uRevDeint` `vec4(enable, activeRowParity, dy, height)`.
    ///
    /// Bottom Field (`field_phase == 0`) maps to odd rows (`1.0`); Top Field (`field_phase == 1`)
    /// maps to even rows (`0.0`). Disabled or invalid height returns all zeros (passthrough).
    #[inline]
    pub fn to_uniform_vec4(self) -> [f32; 4] {
        if !self.enabled || self.source_height < 4 {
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

/// Deterministic CPU mirror of the `REVERSE_EXT_FRAG` / `COMPOSITE_FRAG` single-pass
/// motion-adaptive 60p deinterlace formula for pixel-exact unit tests.
#[cfg(test)]
pub(in crate::renderer) fn eval_reverse_deinterlace_rgb(
    width: usize,
    height: usize,
    pixels_top_down: &[[f32; 3]],
    x: usize,
    row_top_down: usize,
    deint: [f32; 4],
) -> [f32; 3] {
    let sample = |uv_y: f32| -> [f32; 3] {
        let clamped_y = uv_y.clamp(0.0, 1.0);
        let row = ((clamped_y * height as f32).floor() as usize).min(height - 1);
        pixels_top_down[row * width + x]
    };
    let uv_y = (row_top_down as f32 + 0.5) / height as f32;
    let mut curr = sample(uv_y);
    if deint[0] > 0.5 {
        let row_parity = (uv_y * deint[3]).floor().rem_euclid(2.0);
        if (row_parity - deint[1]).abs() > 0.5 {
            let dy = deint[2];
            let y_above = if uv_y < dy { uv_y + dy } else { uv_y - dy };
            let y_below = if uv_y > 1.0 - dy {
                uv_y - dy
            } else {
                uv_y + dy
            };
            let above = sample(y_above);
            let below = sample(y_below);
            let over = [
                (curr[0] - above[0].max(below[0]))
                    .max(above[0].min(below[0]) - curr[0])
                    .max(0.0),
                (curr[1] - above[1].max(below[1]))
                    .max(above[1].min(below[1]) - curr[1])
                    .max(0.0),
                (curr[2] - above[2].max(below[2]))
                    .max(above[2].min(below[2]) - curr[2])
                    .max(0.0),
            ];
            let comb_peak = over[0].max(over[1].max(over[2]));
            if comb_peak > 0.03 {
                let dy2 = dy + dy;
                let y_above2 = if uv_y < dy2 { uv_y + dy2 } else { uv_y - dy2 };
                let y_below2 = if uv_y > 1.0 - dy2 {
                    uv_y - dy2
                } else {
                    uv_y + dy2
                };
                let a2 = sample(y_above2);
                let b2 = sample(y_below2);
                let da2 = (curr[0] - a2[0])
                    .abs()
                    .max((curr[1] - a2[1]).abs().max((curr[2] - a2[2]).abs()));
                let db2 = (curr[0] - b2[0])
                    .abs()
                    .max((curr[1] - b2[1]).abs().max((curr[2] - b2[2]).abs()));
                let same_diff = da2.min(db2);
                let comb = (comb_peak - same_diff).max(0.0);
                let t = ((comb - 0.03) / (0.12 - 0.03)).clamp(0.0, 1.0);
                let w = t * t * (3.0 - 2.0 * t);
                let interp = [
                    0.5 * (above[0] + below[0]),
                    0.5 * (above[1] + below[1]),
                    0.5 * (above[2] + below[2]),
                ];
                curr = [
                    curr[0] + (interp[0] - curr[0]) * w,
                    curr[1] + (interp[1] - curr[1]) * w,
                    curr[2] + (interp[2] - curr[2]) * w,
                ];
            }
        }
    }
    curr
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
                if rev_ext.u_deint >= 0 {
                    let d = self.reverse_deint.to_uniform_vec4();
                    (gl.uniform_4f)(rev_ext.u_deint, d[0], d[1], d[2], d[3]);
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
            if comp.u_rev_deint >= 0 {
                let d = self.reverse_deint.to_uniform_vec4();
                (gl.uniform_4f)(comp.u_rev_deint, d[0], d[1], d[2], d[3]);
            }

            self.draw_static_2d_strip(self.vbo_fs_quad);
            (gl.active_texture)(GL_TEXTURE0);
        }
        self.last_stats.draw_calls += 1;
        self.last_stats.fullscreen_passes += 1;
    }
}
