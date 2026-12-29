// SPDX-License-Identifier: GPL-3.0-or-later
//! Offscreen shape-matched SSAA (`GL_RGBA` + `GL_DEPTH_COMPONENT16` FBO pool) and exact 1-tap
//! `GL_LINEAR` premultiplied-alpha downsample blit for the generic 3D vehicle renderer.
//!
//! On Vivante GC2000 (`etnaviv`), sampling an FBO color texture triggers a full-surface hardware
//! RS resolve across the entire `width x height` texture regardless of active viewport size.
//! Splitting the pool into two tight, 64-px super-tile-aligned buckets (`Wide 768x256` = 197k px
//! for Home Stop 3 + `i-ELOOP` side profile, `Compact 512x512` = 262k px for all Maintenance
//! presets and full 360 deg touch orbits) avoids multiplying widest x tallest and slashes per-frame
//! RS resolve bandwidth by 4.3x-5.7x vs `1344x832` (32%-49% smaller than the native `800x480`
//! framebuffer!) while keeping smooth supersampled silhouettes across every view and glide.

use std::time::Instant;

use super::math::SsaaLogicalRect;
use super::shaders::{CAR_SSAA_BLIT_FRAG, CAR_SSAA_BLIT_VERT};
use crate::renderer::KodoRenderer;
use crate::renderer::gl::*;
use crate::renderer::lazy_gl::LazySlot;
use crate::{SCREEN_H, SCREEN_W};

/// Rational linear supersampling factor (`SSAA_SCALE_NUM / SSAA_SCALE_DEN` = `1.5x` per axis =
/// `2.25x` SSAA). Logical rects are aligned to `SSAA_SCALE_DEN` so nominal viewports are exact.
pub(crate) const SSAA_SCALE_NUM: i32 = 3;
pub(crate) const SSAA_SCALE_DEN: i32 = 2;

/// Shape-matched Wide SSAA FBO (`12 x 4` 64-px super-tiles = `768x256`, `196,608 px`: delivers
/// `1.20x` uniform SSAA on Home Stop 3 and `i-ELOOP` while cutting GC2000 RS resolve by 5.69x vs
/// `1344x832` and 26.2% vs `832x320`, locking both `i-ELOOP` Active and Home <-> Vehicle glides
/// at 60.0 fps).
pub(crate) const SSAA_WIDE_FBO_W: GLsizei = 768;
pub(crate) const SSAA_WIDE_FBO_H: GLsizei = 256;

/// Shape-matched Compact SSAA FBO (`8 x 8` 64-px super-tiles = `512x512`, `262,144 px`: delivers
/// `1.48x-1.50x` on all 4 Maintenance presets and `>= 1.35x` across all 360 deg touch orbits
/// while cutting GC2000 RS resolve by 4.27x vs `1344x832` and 21.0% vs `576x576`).
pub(crate) const SSAA_COMPACT_FBO_W: GLsizei = 512;
pub(crate) const SSAA_COMPACT_FBO_H: GLsizei = 512;

const GL_MAX_TEXTURE_SIZE: GLenum = 0x0D33;
const GL_MAX_RENDERBUFFER_SIZE: GLenum = 0x84E8;
const GL_NO_ERROR: GLenum = 0;

/// Single offscreen supersampled color (`GL_RGBA`) + 16-bit depth (`GL_DEPTH_COMPONENT16`) FBO.
#[derive(Clone, Copy)]
pub(super) struct Vehicle3dSsaaFbo {
    pub(super) fbo: GLuint,
    pub(super) color_tex: GLuint,
    pub(super) depth_rbo: GLuint,
    pub(super) width: GLsizei,
    pub(super) height: GLsizei,
}

/// Pair of shape-matched offscreen SSAA FBOs (`Wide` + `Compact`) sharing `GL_RGBA` + `DEPTH16`.
#[derive(Clone, Copy)]
pub(super) struct Vehicle3dSsaaPool {
    pub(super) wide: Vehicle3dSsaaFbo,
    pub(super) compact: Vehicle3dSsaaFbo,
}

/// Resolved offscreen SSAA bucket and exact pixel viewport `(vp_w, vp_h)` for one frame.
#[derive(Clone, Copy)]
pub(super) struct SsaaSelection {
    pub(super) fbo: Vehicle3dSsaaFbo,
    pub(super) vp_w: GLsizei,
    pub(super) vp_h: GLsizei,
}

/// Compiled GLSL ES 1.00 linear downsample blit program (`CAR_SSAA_BLIT_VERT` + `CAR_SSAA_BLIT_FRAG`).
#[derive(Clone, Copy)]
pub(super) struct Vehicle3dSsaaBlitProgram {
    pub(super) prog: GLuint,
    pub(super) u_ndc_rect: GLint,
    pub(super) u_uv_max: GLint,
    pub(super) u_tex: GLint,
}

fn take_first_and_drain_gl_errors(gl: &Gl) -> GLenum {
    let mut first = GL_NO_ERROR;
    for _ in 0..8 {
        let err = unsafe { (gl.get_error)() };
        if err == GL_NO_ERROR {
            break;
        }
        if first == GL_NO_ERROR {
            first = err;
        }
    }
    first
}

fn drain_gl_errors(gl: &Gl) {
    let _ = take_first_and_drain_gl_errors(gl);
}

pub(super) unsafe fn delete_ssaa_fbo(gl: &Gl, sf: Vehicle3dSsaaFbo) {
    unsafe {
        (gl.delete_framebuffers)(1, &sf.fbo);
        (gl.delete_textures)(1, &sf.color_tex);
        (gl.delete_renderbuffers)(1, &sf.depth_rbo);
    }
}

fn try_create_ssaa_fbo(
    gl: &Gl,
    width: GLsizei,
    height: GLsizei,
    restore_fbo: GLuint,
) -> Result<Vehicle3dSsaaFbo, String> {
    let mut max_tex: GLint = 0;
    let mut max_rbo: GLint = 0;
    unsafe {
        (gl.get_integer_v)(GL_MAX_TEXTURE_SIZE, &mut max_tex);
        (gl.get_integer_v)(GL_MAX_RENDERBUFFER_SIZE, &mut max_rbo);
    }
    if (max_tex > 0 && (max_tex < width || max_tex < height))
        || (max_rbo > 0 && (max_rbo < width || max_rbo < height))
    {
        return Err(format!(
            "unsupported SSAA size {width}x{height} (max_tex={max_tex}, max_rbo={max_rbo})"
        ));
    }

    drain_gl_errors(gl);

    let mut color_tex: GLuint = 0;
    let mut depth_rbo: GLuint = 0;
    let mut fbo: GLuint = 0;

    unsafe {
        (gl.active_texture)(GL_TEXTURE0);
        (gl.gen_textures)(1, &mut color_tex);
        (gl.bind_texture)(GL_TEXTURE_2D, color_tex);
        (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
        (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        (gl.tex_image_2d)(
            GL_TEXTURE_2D,
            0,
            GL_RGBA as GLint,
            width,
            height,
            0,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            core::ptr::null(),
        );

        (gl.gen_renderbuffers)(1, &mut depth_rbo);
        (gl.bind_renderbuffer)(GL_RENDERBUFFER, depth_rbo);
        (gl.renderbuffer_storage)(GL_RENDERBUFFER, GL_DEPTH_COMPONENT16, width, height);

        (gl.gen_framebuffers)(1, &mut fbo);
        (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
        (gl.framebuffer_texture_2d)(
            GL_FRAMEBUFFER,
            GL_COLOR_ATTACHMENT0,
            GL_TEXTURE_2D,
            color_tex,
            0,
        );
        (gl.framebuffer_renderbuffer)(
            GL_FRAMEBUFFER,
            GL_DEPTH_ATTACHMENT,
            GL_RENDERBUFFER,
            depth_rbo,
        );

        let status = (gl.check_framebuffer_status)(GL_FRAMEBUFFER);
        let gl_err = take_first_and_drain_gl_errors(gl);

        (gl.bind_renderbuffer)(GL_RENDERBUFFER, 0);
        (gl.bind_texture)(GL_TEXTURE_2D, 0);
        (gl.bind_framebuffer)(GL_FRAMEBUFFER, restore_fbo);

        if status != GL_FRAMEBUFFER_COMPLETE
            || gl_err != GL_NO_ERROR
            || fbo == 0
            || color_tex == 0
            || depth_rbo == 0
        {
            if fbo != 0 {
                (gl.delete_framebuffers)(1, &fbo);
            }
            if color_tex != 0 {
                (gl.delete_textures)(1, &color_tex);
            }
            if depth_rbo != 0 {
                (gl.delete_renderbuffers)(1, &depth_rbo);
            }
            return Err(format!(
                "SSAA FBO {width}x{height} failed (status=0x{status:x}, gl_err=0x{gl_err:x})"
            ));
        }
    }

    Ok(Vehicle3dSsaaFbo {
        fbo,
        color_tex,
        depth_rbo,
        width,
        height,
    })
}

/// Select the tightest shape-matched SSAA bucket and exact supersampled viewport `(vp_w, vp_h)`
/// for logical screen rect `rect`.
///
/// - When `rect` fits at full nominal scale (`SSAA_SCALE_NUM / SSAA_SCALE_DEN`) inside one or both
///   buckets, picks the smallest-pixel-area bucket that fits (minimizing `etnaviv` RS resolve).
/// - On rare mid-morph transition frames whose rect exceeds full nominal scale in both buckets,
///   smoothly clamps to the bucket yielding the highest uniform supersample factor `>= 1.0x` so
///   the car never snaps abruptly to direct `target_fbo`.
/// - Fails closed to `None` if neither bucket can hold at least `1.0x` (`rect.w x rect.h`).
pub(super) fn select_ssaa_bucket(
    pool: &Vehicle3dSsaaPool,
    rect: SsaaLogicalRect,
) -> Option<SsaaSelection> {
    if rect.w <= 0 || rect.h <= 0 {
        return None;
    }
    let nom_w = (rect.w * SSAA_SCALE_NUM) / SSAA_SCALE_DEN;
    let nom_h = (rect.h * SSAA_SCALE_NUM) / SSAA_SCALE_DEN;

    let candidates = [pool.compact, pool.wide];
    let mut best_full: Option<Vehicle3dSsaaFbo> = None;
    for fbo in candidates {
        if nom_w <= fbo.width && nom_h <= fbo.height {
            let area = (fbo.width as i64) * (fbo.height as i64);
            let better = match best_full {
                None => true,
                Some(cur) => area < (cur.width as i64) * (cur.height as i64),
            };
            if better {
                best_full = Some(fbo);
            }
        }
    }
    if let Some(fbo) = best_full {
        return Some(SsaaSelection {
            fbo,
            vp_w: nom_w,
            vp_h: nom_h,
        });
    }

    let target_scale = (SSAA_SCALE_NUM as f32) / (SSAA_SCALE_DEN as f32);
    let mut best_fit: Option<(f32, i64, Vehicle3dSsaaFbo)> = None;
    for fbo in candidates {
        if rect.w > fbo.width || rect.h > fbo.height {
            continue;
        }
        let sx = (fbo.width as f32) / (rect.w as f32);
        let sy = (fbo.height as f32) / (rect.h as f32);
        let scale = sx.min(sy).min(target_scale);
        if scale < 1.0 {
            continue;
        }
        let area = (fbo.width as i64) * (fbo.height as i64);
        let better = match best_fit {
            None => true,
            Some((cur_s, cur_area, _)) => {
                scale > cur_s + 1e-4 || ((scale - cur_s).abs() <= 1e-4 && area < cur_area)
            }
        };
        if better {
            best_fit = Some((scale, area, fbo));
        }
    }
    let (scale, _, fbo) = best_fit?;
    let vp_w = ((rect.w as f32) * scale)
        .floor()
        .clamp(rect.w as f32, fbo.width as f32) as GLsizei;
    let vp_h = ((rect.h as f32) * scale)
        .floor()
        .clamp(rect.h as f32, fbo.height as f32) as GLsizei;
    Some(SsaaSelection { fbo, vp_w, vp_h })
}

/// Blit the active `vp_w x vp_h` supersampled region of `ssaa` onto `target_fbo` at exact logical
/// rect `rect` using premultiplied-alpha `GL_LINEAR` downsampling, then unconditionally restore
/// all GLES2 state for subsequent Pass 5..9 2D rendering.
pub(super) unsafe fn blit_ssaa_to_target(
    gl: &Gl,
    target_fbo: GLuint,
    sel: SsaaSelection,
    blit: Vehicle3dSsaaBlitProgram,
    quad_vbo: GLuint,
    rect: SsaaLogicalRect,
) {
    let half_sw = (SCREEN_W as f32) * 0.5;
    let half_sh = (SCREEN_H as f32) * 0.5;
    let ndc_x0 = (rect.x as f32) / half_sw - 1.0;
    let ndc_x1 = ((rect.x + rect.w) as f32) / half_sw - 1.0;
    let ndc_y0 = 1.0 - ((rect.y + rect.h) as f32) / half_sh;
    let ndc_y1 = 1.0 - (rect.y as f32) / half_sh;
    let u_max = (sel.vp_w as f32) / (sel.fbo.width as f32);
    let v_max = (sel.vp_h as f32) / (sel.fbo.height as f32);

    unsafe {
        (gl.bind_framebuffer)(GL_FRAMEBUFFER, target_fbo);
        (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);
        (gl.disable)(GL_SCISSOR_TEST);
        (gl.disable)(GL_DEPTH_TEST);
        (gl.disable)(GL_CULL_FACE);
        (gl.color_mask)(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
        (gl.depth_mask)(GL_TRUE);
        (gl.enable)(GL_BLEND);
        (gl.blend_func)(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);

        (gl.use_program)(blit.prog);
        (gl.active_texture)(GL_TEXTURE0);
        (gl.bind_texture)(GL_TEXTURE_2D, sel.fbo.color_tex);
        (gl.uniform_1i)(blit.u_tex, 0);
        (gl.uniform_4f)(blit.u_ndc_rect, ndc_x0, ndc_y0, ndc_x1, ndc_y1);
        (gl.uniform_2f)(blit.u_uv_max, u_max, v_max);

        (gl.bind_buffer)(GL_ARRAY_BUFFER, quad_vbo);
        (gl.enable_vertex_attrib_array)(0);
        (gl.disable_vertex_attrib_array)(1);
        (gl.disable_vertex_attrib_array)(2);
        (gl.disable_vertex_attrib_array)(3);
        (gl.vertex_attrib_pointer)(0, 2, GL_FLOAT, GL_FALSE, 0, core::ptr::null());
        (gl.draw_arrays)(GL_TRIANGLE_STRIP, 0, 4);

        restore_post_ssaa_blit_gl_state(gl);
    }
}

pub(super) unsafe fn restore_post_ssaa_blit_gl_state(gl: &Gl) {
    unsafe {
        (gl.disable_vertex_attrib_array)(0);
        (gl.bind_buffer)(GL_ARRAY_BUFFER, 0);
        (gl.bind_buffer)(GL_ELEMENT_ARRAY_BUFFER, 0);
        (gl.active_texture)(GL_TEXTURE0);
        (gl.bind_texture)(GL_TEXTURE_2D, 0);
        (gl.use_program)(0);
        (gl.disable)(GL_SCISSOR_TEST);
        (gl.disable)(GL_DEPTH_TEST);
        (gl.disable)(GL_CULL_FACE);
        (gl.color_mask)(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
        (gl.depth_mask)(GL_TRUE);
        (gl.depth_func)(GL_LESS);
        (gl.enable)(GL_BLEND);
        (gl.blend_func)(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
    }
}

impl KodoRenderer {
    pub(super) fn ensure_vehicle_3d_ssaa_blit_program(
        &mut self,
    ) -> Option<Vehicle3dSsaaBlitProgram> {
        match self.vehicle_3d.ssaa_blit_program {
            LazySlot::Ready(p) => Some(p),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let t0 = Instant::now();
                match self.gl.compile_program(
                    "vehicle_3d_ssaa_blit",
                    CAR_SSAA_BLIT_VERT,
                    CAR_SSAA_BLIT_FRAG,
                    &[(0, "a_pos")],
                ) {
                    Ok(prog) => {
                        let p = Vehicle3dSsaaBlitProgram {
                            u_ndc_rect: self.gl.uniform_loc(prog, "u_ndcRect"),
                            u_uv_max: self.gl.uniform_loc(prog, "u_uvMax"),
                            u_tex: self.gl.uniform_loc(prog, "u_tex"),
                            prog,
                        };
                        self.log_lazy_ms("vehicle_3d_ssaa_blit_prog", t0);
                        self.vehicle_3d.ssaa_blit_program = LazySlot::Ready(p);
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("KODO_SHADER_ERR(vehicle_3d_ssaa_blit): {e}");
                        self.vehicle_3d.ssaa_blit_program = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(super) fn ensure_vehicle_3d_ssaa_pool(
        &mut self,
        restore_fbo: GLuint,
    ) -> Option<Vehicle3dSsaaPool> {
        match self.vehicle_3d.ssaa_pool {
            LazySlot::Ready(pool) => Some(pool),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                if matches!(self.vehicle_3d.ssaa_blit_program, LazySlot::Failed) {
                    self.vehicle_3d.ssaa_pool = LazySlot::Failed;
                    return None;
                }
                let t0 = Instant::now();
                let wide = match try_create_ssaa_fbo(
                    &self.gl,
                    SSAA_WIDE_FBO_W,
                    SSAA_WIDE_FBO_H,
                    restore_fbo,
                ) {
                    Ok(f) => f,
                    Err(err) => {
                        eprintln!(
                            "KODO_FBO_WARN(vehicle_3d_ssaa_wide): {err}; falling back to direct FBO"
                        );
                        self.vehicle_3d.ssaa_pool = LazySlot::Failed;
                        return None;
                    }
                };
                let compact = match try_create_ssaa_fbo(
                    &self.gl,
                    SSAA_COMPACT_FBO_W,
                    SSAA_COMPACT_FBO_H,
                    restore_fbo,
                ) {
                    Ok(f) => f,
                    Err(err) => {
                        unsafe {
                            delete_ssaa_fbo(&self.gl, wide);
                        }
                        eprintln!(
                            "KODO_FBO_WARN(vehicle_3d_ssaa_compact): {err}; falling back to direct FBO"
                        );
                        self.vehicle_3d.ssaa_pool = LazySlot::Failed;
                        return None;
                    }
                };
                self.log_lazy_ms("vehicle_3d_ssaa_pool", t0);
                let pool = Vehicle3dSsaaPool { wide, compact };
                self.vehicle_3d.ssaa_pool = LazySlot::Ready(pool);
                Some(pool)
            }
        }
    }

    /// True once the offscreen shape-matched SSAA FBO pool has been allocated cleanly.
    #[inline]
    pub fn is_vehicle_3d_ssaa_fbo_ready(&self) -> bool {
        self.vehicle_3d.ssaa_pool.is_ready()
    }

    /// True once the SSAA linear downsample blit shader program has been compiled.
    #[inline]
    pub fn is_vehicle_3d_ssaa_blit_program_ready(&self) -> bool {
        self.vehicle_3d.ssaa_blit_program.is_ready()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn vehicle_3d_ssaa_pool_ids(&self) -> Option<(SsaaFboIds, SsaaFboIds)> {
        self.vehicle_3d.ssaa_pool.get().map(|p| {
            (
                (
                    p.wide.fbo,
                    p.wide.color_tex,
                    p.wide.depth_rbo,
                    p.wide.width,
                    p.wide.height,
                ),
                (
                    p.compact.fbo,
                    p.compact.color_tex,
                    p.compact.depth_rbo,
                    p.compact.width,
                    p.compact.height,
                ),
            )
        })
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn vehicle_3d_ssaa_blit_program_id(&self) -> Option<GLuint> {
        self.vehicle_3d.ssaa_blit_program.get().map(|p| p.prog)
    }
}

#[cfg(test)]
pub(crate) type SsaaFboIds = (GLuint, GLuint, GLuint, GLsizei, GLsizei);

#[cfg(test)]
pub(crate) fn select_ssaa_bucket_dims(
    rect: SsaaLogicalRect,
) -> Option<(GLsizei, GLsizei, GLsizei, GLsizei)> {
    let pool = Vehicle3dSsaaPool {
        wide: Vehicle3dSsaaFbo {
            fbo: 1,
            color_tex: 1,
            depth_rbo: 1,
            width: SSAA_WIDE_FBO_W,
            height: SSAA_WIDE_FBO_H,
        },
        compact: Vehicle3dSsaaFbo {
            fbo: 2,
            color_tex: 2,
            depth_rbo: 2,
            width: SSAA_COMPACT_FBO_W,
            height: SSAA_COMPACT_FBO_H,
        },
    };
    select_ssaa_bucket(&pool, rect).map(|s| (s.fbo.width, s.fbo.height, s.vp_w, s.vp_h))
}
