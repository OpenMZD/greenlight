// SPDX-License-Identifier: GPL-3.0-or-later
//! Offscreen 4x SSAA (`2x2` supersampled `GL_RGBA` + `GL_DEPTH_COMPONENT16` FBO) and exact
//! 1-tap `GL_LINEAR` premultiplied-alpha downsample blit for the generic 3D vehicle renderer.
//!
//! Sized tightly to `1344x832` (`21x13` Vivante GC2000 64-px super-tiles = `672x416` max logical
//! screen rect, 27.2% smaller than full-screen `1600x960`) so every preset, cross-morph glide, and
//! full 360 deg Maintenance orbit renders with zero clipping while only blitting the tight active
//! vehicle bounding rect back onto `target_fbo`.

use std::time::Instant;

use super::math::SsaaLogicalRect;
use super::shaders::{CAR_SSAA_BLIT_FRAG, CAR_SSAA_BLIT_VERT};
use crate::renderer::KodoRenderer;
use crate::renderer::gl::*;
use crate::renderer::lazy_gl::LazySlot;
use crate::{SCREEN_H, SCREEN_W};

/// Linear supersampling factor per axis (`2x2` = 4x SSAA).
pub(crate) const SSAA_SCALE: GLsizei = 2;
/// Tightly-scoped SSAA FBO width (`21 * 64` Vivante GC2000 super-tiles = `672` logical px).
pub(crate) const SSAA_FBO_W: GLsizei = 1_344;
/// Tightly-scoped SSAA FBO height (`13 * 64` Vivante GC2000 super-tiles = `416` logical px).
pub(crate) const SSAA_FBO_H: GLsizei = 832;
/// Maximum logical screen width covered at full 2x2 SSAA inside the reusable offscreen FBO.
pub(crate) const SSAA_MAX_LOGICAL_W: i32 = SSAA_FBO_W / SSAA_SCALE;
/// Maximum logical screen height covered at full 2x2 SSAA inside the reusable offscreen FBO.
pub(crate) const SSAA_MAX_LOGICAL_H: i32 = SSAA_FBO_H / SSAA_SCALE;

const GL_MAX_TEXTURE_SIZE: GLenum = 0x0D33;
const GL_MAX_RENDERBUFFER_SIZE: GLenum = 0x84E8;
const GL_NO_ERROR: GLenum = 0;

/// Offscreen `2x2` supersampled color (`GL_RGBA`) + 16-bit depth (`GL_DEPTH_COMPONENT16`) FBO.
#[derive(Clone, Copy)]
pub(super) struct Vehicle3dSsaaFbo {
    pub(super) fbo: GLuint,
    pub(super) color_tex: GLuint,
    pub(super) depth_rbo: GLuint,
    pub(super) width: GLsizei,
    pub(super) height: GLsizei,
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

/// Blit the active `2*rect.w x 2*rect.h` supersampled region of `ssaa` onto `target_fbo` at exact
/// logical rect `rect` using premultiplied-alpha `GL_LINEAR` 2x2 downsampling, then unconditionally
/// restore all GLES2 state for subsequent Pass 5..9 2D rendering.
pub(super) unsafe fn blit_ssaa_to_target(
    gl: &Gl,
    target_fbo: GLuint,
    ssaa: Vehicle3dSsaaFbo,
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
    let u_max = ((rect.w * SSAA_SCALE) as f32) / (ssaa.width as f32);
    let v_max = ((rect.h * SSAA_SCALE) as f32) / (ssaa.height as f32);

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
        (gl.bind_texture)(GL_TEXTURE_2D, ssaa.color_tex);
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

    pub(super) fn ensure_vehicle_3d_ssaa_fbo(
        &mut self,
        restore_fbo: GLuint,
    ) -> Option<Vehicle3dSsaaFbo> {
        match self.vehicle_3d.ssaa_fbo {
            LazySlot::Ready(fbo) => Some(fbo),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                if matches!(self.vehicle_3d.ssaa_blit_program, LazySlot::Failed) {
                    self.vehicle_3d.ssaa_fbo = LazySlot::Failed;
                    return None;
                }
                let t0 = Instant::now();
                match try_create_ssaa_fbo(&self.gl, SSAA_FBO_W, SSAA_FBO_H, restore_fbo) {
                    Ok(fbo) => {
                        self.log_lazy_ms("vehicle_3d_ssaa_fbo", t0);
                        self.vehicle_3d.ssaa_fbo = LazySlot::Ready(fbo);
                        Some(fbo)
                    }
                    Err(err) => {
                        eprintln!(
                            "KODO_FBO_WARN(vehicle_3d_ssaa): {err}; falling back to direct FBO"
                        );
                        self.vehicle_3d.ssaa_fbo = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    /// True once the offscreen 4x SSAA color + depth16 FBO has been allocated cleanly.
    #[inline]
    pub fn is_vehicle_3d_ssaa_fbo_ready(&self) -> bool {
        self.vehicle_3d.ssaa_fbo.is_ready()
    }

    /// True once the 4x SSAA linear downsample blit shader program has been compiled.
    #[inline]
    pub fn is_vehicle_3d_ssaa_blit_program_ready(&self) -> bool {
        self.vehicle_3d.ssaa_blit_program.is_ready()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn vehicle_3d_ssaa_fbo_ids(
        &self,
    ) -> Option<(GLuint, GLuint, GLuint, GLsizei, GLsizei)> {
        self.vehicle_3d
            .ssaa_fbo
            .get()
            .map(|s| (s.fbo, s.color_tex, s.depth_rbo, s.width, s.height))
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn vehicle_3d_ssaa_blit_program_id(&self) -> Option<GLuint> {
        self.vehicle_3d.ssaa_blit_program.get().map(|p| p.prog)
    }
}
