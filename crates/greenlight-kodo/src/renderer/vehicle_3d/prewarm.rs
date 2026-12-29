// SPDX-License-Identifier: GPL-3.0-or-later
//! Post-reveal incremental deferred 3D vehicle shader/mesh warmup and 1x1 depth-attached
//! offscreen Vivante GC2000 ISA pre-draws matching every real 3D pipeline state combination.

use core::mem::size_of;
use std::time::Instant;

use super::draw::{
    ACCENT_CYAN, CarDrawUniforms, bind_full_car_attribs, draw_blended_front_pass,
    draw_depth_prepass_count, draw_opaque_main_pass, restore_post_car_gl_state,
    upload_car_uniforms, upload_ghost_car_uniforms,
};
use super::math::{Vehicle3dCamera, Vehicle3dCameraParams, build_camera_mvp};
use super::ssaa::restore_post_ssaa_blit_gl_state;
use super::{LazyMeshSlot, Vehicle3dPrewarmFbo};
use crate::renderer::KodoRenderer;
use crate::renderer::gl::*;
use crate::renderer::lazy_gl::LazySlot;
use crate::state::KodoFrameState;
use crate::{SCREEN_H, SCREEN_W};

const PREDRAW_DEPTH_PREPASS_BIT: u8 = 0b0_0001;
const PREDRAW_GHOST_BLENDED_BIT: u8 = 0b0_0010;
const PREDRAW_MAIN_BLENDED_BIT: u8 = 0b0_0100;
const PREDRAW_MAIN_OPAQUE_BIT: u8 = 0b0_1000;
const PREDRAW_SSAA_BLIT_BIT: u8 = 0b1_0000;

fn try_create_depth_prewarm_fbo(
    gl: &Gl,
    internal_fmt: GLint,
    fmt: GLenum,
) -> Result<Vehicle3dPrewarmFbo, GLenum> {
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
            internal_fmt,
            1,
            1,
            0,
            fmt,
            GL_UNSIGNED_BYTE,
            core::ptr::null(),
        );

        (gl.gen_renderbuffers)(1, &mut depth_rbo);
        (gl.bind_renderbuffer)(GL_RENDERBUFFER, depth_rbo);
        (gl.renderbuffer_storage)(GL_RENDERBUFFER, GL_DEPTH_COMPONENT16, 1, 1);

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
        (gl.bind_renderbuffer)(GL_RENDERBUFFER, 0);
        (gl.bind_texture)(GL_TEXTURE_2D, 0);
        (gl.bind_framebuffer)(GL_FRAMEBUFFER, 0);
        if status != GL_FRAMEBUFFER_COMPLETE || fbo == 0 || color_tex == 0 || depth_rbo == 0 {
            if fbo != 0 {
                (gl.delete_framebuffers)(1, &fbo);
            }
            if color_tex != 0 {
                (gl.delete_textures)(1, &color_tex);
            }
            if depth_rbo != 0 {
                (gl.delete_renderbuffers)(1, &depth_rbo);
            }
            return Err(status);
        }
    }
    Ok(Vehicle3dPrewarmFbo {
        fbo,
        color_tex,
        depth_rbo,
    })
}

fn prewarm_camera(scale_fit: f32) -> Vehicle3dCamera {
    build_camera_mvp(Vehicle3dCameraParams {
        yaw: 0.72,
        pitch: 0.13,
        dist: 5.95,
        cx: 400.0,
        cy: 182.0,
        fov_px: 620.0,
        scale_fit,
    })
}

impl KodoRenderer {
    fn ensure_vehicle_3d_prewarm_fbo(&mut self) -> Option<Vehicle3dPrewarmFbo> {
        match self.vehicle_3d.prewarm_fbo {
            LazySlot::Ready(pf) => Some(pf),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let t0 = Instant::now();
                // On Vivante GC2000 GLES2 (`etnaviv`), default FBO 0 uses `GBM_FORMAT_XRGB8888`
                // (native BGRA PE order, `frag_rb_swap = 0`). Try `GL_BGRA_EXT` first when
                // advertised so predraws compile the exact `frag_rb_swap = 0` ISA variant, then
                // fall back cleanly to `GL_RGBA` + `GL_DEPTH_COMPONENT16`.
                let created = if self.gl.is_gles && self.gl.has_bgra_ext {
                    try_create_depth_prewarm_fbo(&self.gl, GL_BGRA_EXT as GLint, GL_BGRA_EXT)
                        .or_else(|_| {
                            try_create_depth_prewarm_fbo(&self.gl, GL_RGBA as GLint, GL_RGBA)
                        })
                } else {
                    try_create_depth_prewarm_fbo(&self.gl, GL_RGBA as GLint, GL_RGBA)
                };
                match created {
                    Ok(pf) => {
                        self.log_lazy_ms("vehicle_3d_prewarm_fbo", t0);
                        self.vehicle_3d.prewarm_fbo = LazySlot::Ready(pf);
                        Some(pf)
                    }
                    Err(status) => {
                        eprintln!(
                            "KODO_FBO_ERR(vehicle_3d_prewarm_fbo): depth16 scratch FBO incomplete (0x{status:x})"
                        );
                        self.vehicle_3d.prewarm_fbo = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    /// Incrementally pre-warm at most ONE 3D vehicle GPU resource (`program`, `depth_program`,
    /// `ghost_program`, `ssaa_blit_program`, static `mesh` VBO/IBO, offscreen `ssaa_fbo`, or one
    /// of the 5 offscreen Vivante GC2000 pipeline ISA predraws) on settled post-reveal idle frames.
    ///
    /// Strictly gated by [`super::super::state_caches::WarmupState::vehicle_3d_warm_allowed`] so
    /// Boot Veil, cold-boot First Breath, FMVSS 111 Reverse, active scrolling, and
    /// `!has_depth_buffer` hosts incur `0.00 ms`.
    pub fn warm_next_vehicle_3d_deferred(&mut self) -> bool {
        if !self.warmup.vehicle_3d_warm_allowed || self.is_vehicle_3d_warmed() {
            return false;
        }
        if self.vehicle_3d.program.is_uninit() {
            let _ = self.ensure_vehicle_3d_program();
            return true;
        }
        if self.vehicle_3d.depth_program.is_uninit() {
            let _ = self.ensure_vehicle_3d_depth_program();
            return true;
        }
        if self.vehicle_3d.ghost_program.is_uninit() {
            let _ = self.ensure_vehicle_3d_ghost_program();
            return true;
        }
        if self.vehicle_3d.ssaa_blit_program.is_uninit() {
            let _ = self.ensure_vehicle_3d_ssaa_blit_program();
            return true;
        }
        if matches!(self.vehicle_3d.mesh, LazyMeshSlot::Uninit) {
            let _ = self.ensure_vehicle_3d_mesh();
            return true;
        }
        if self.vehicle_3d.ssaa_pool.is_uninit() {
            if self.vehicle_3d.ssaa_blit_program.is_ready() {
                let _ = self.ensure_vehicle_3d_ssaa_pool(0);
            } else {
                // Blit shader failed: skip allocating the SSAA FBO pool so Steps 7..10 fall
                // through cleanly to the 1x1 fallback scratch FBO matching direct FBO 0 fallback.
                self.vehicle_3d.ssaa_pool = LazySlot::Failed;
            }
            return true;
        }
        if (self.vehicle_3d.predraw_warmed_mask & PREDRAW_DEPTH_PREPASS_BIT) == 0 {
            self.vehicle_3d.predraw_warmed_mask |= PREDRAW_DEPTH_PREPASS_BIT;
            self.predraw_vehicle_3d_depth_isa();
            return true;
        }
        if (self.vehicle_3d.predraw_warmed_mask & PREDRAW_GHOST_BLENDED_BIT) == 0 {
            self.vehicle_3d.predraw_warmed_mask |= PREDRAW_GHOST_BLENDED_BIT;
            self.predraw_vehicle_3d_ghost_isa();
            return true;
        }
        if (self.vehicle_3d.predraw_warmed_mask & PREDRAW_MAIN_BLENDED_BIT) == 0 {
            self.vehicle_3d.predraw_warmed_mask |= PREDRAW_MAIN_BLENDED_BIT;
            self.predraw_vehicle_3d_main_blended_isa();
            return true;
        }
        if (self.vehicle_3d.predraw_warmed_mask & PREDRAW_MAIN_OPAQUE_BIT) == 0 {
            self.vehicle_3d.predraw_warmed_mask |= PREDRAW_MAIN_OPAQUE_BIT;
            self.predraw_vehicle_3d_main_opaque_isa();
            return true;
        }
        if (self.vehicle_3d.predraw_warmed_mask & PREDRAW_SSAA_BLIT_BIT) == 0 {
            self.vehicle_3d.predraw_warmed_mask |= PREDRAW_SSAA_BLIT_BIT;
            self.predraw_vehicle_3d_ssaa_blit_isa();
            return true;
        }
        false
    }

    fn predraw_vehicle_3d_offscreen(
        &mut self,
        prefer_wide_ssaa: bool,
        draw_fn: impl FnOnce(&Gl, &super::Vehicle3dMeshGpu, GLsizei),
    ) {
        // When the shape-matched SSAA FBO pool (`GL_RGBA` + `DEPTH16`) is ready, predraw across
        // BOTH `wide` (Steps 7-8) and `compact` (Steps 9-10) so `etnaviv` compiles the exact
        // `GL_RGBA` + `DEPTH16` ISA variants AND faults both backing BOs into DDR3 during idle
        // prewarm; fall back to the 1x1 BGRA+depth16 scratch FBO or `fbo_c` if SSAA failed.
        let target = if let Some(pool) = self.vehicle_3d.ssaa_pool.get() {
            let sf = if prefer_wide_ssaa {
                pool.wide
            } else {
                pool.compact
            };
            (sf.fbo, true, true)
        } else if let Some(pf) = self.ensure_vehicle_3d_prewarm_fbo() {
            (pf.fbo, true, false)
        } else if let Some((_, _, fbo_c)) = self.fbos.blur_abc.get() {
            (fbo_c.fbo, false, false)
        } else {
            return;
        };
        let Some(mesh) = self.vehicle_3d.mesh.get() else {
            return;
        };
        if mesh.index_count < 3 {
            return;
        }
        let stride = (8 * size_of::<f32>()) as GLsizei;
        let gl = &self.gl;
        let (fbo, has_depth, use_1x1_scissor) = target;
        unsafe {
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
            (gl.viewport)(0, 0, 1, 1);
            if use_1x1_scissor {
                (gl.enable)(GL_SCISSOR_TEST);
                (gl.scissor)(0, 0, 1, 1);
            }
            if has_depth {
                (gl.color_mask)(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
                (gl.clear_color)(0.0, 0.0, 0.0, 0.0);
                gl.clear_depth(1.0);
                (gl.depth_mask)(GL_TRUE);
                (gl.clear)(if use_1x1_scissor {
                    GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT
                } else {
                    GL_DEPTH_BUFFER_BIT
                });
                (gl.enable)(GL_DEPTH_TEST);
            } else {
                (gl.disable)(GL_DEPTH_TEST);
            }
            (gl.enable)(GL_CULL_FACE);
            (gl.cull_face)(GL_BACK);
            (gl.front_face)(GL_CCW);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, mesh.vbo);
            (gl.bind_buffer)(GL_ELEMENT_ARRAY_BUFFER, mesh.ibo);
            draw_fn(gl, mesh, stride);
            restore_post_car_gl_state(gl);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, 0);
            (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);
            (gl.flush)();
        }
    }

    /// Picks a complete destination framebuffer for the 1x1 transparent SSAA blit ISA prewarm.
    ///
    /// Prefers window-system FBO 0 when complete (exact XRGB8888 Y-flip / alpha-mask `etnaviv`
    /// ISA key match on real DRM/GBM so the first live Home Stop 3 or Vehicle frame incurs
    /// 0 ms blit shader compile on an empty Mesa disk cache). On surfaceless / non-zero
    /// `default_framebuffer()` hosts (macOS CGL `SimMacos`, Linux `EGL_NO_SURFACE`) where FBO 0
    /// is undefined, falls back to RGBA texture-backed `fbo_c` (verifying completeness) or
    /// returns `None` if unavailable so prewarm never emits `GL_INVALID_FRAMEBUFFER_OPERATION`.
    fn select_ssaa_blit_prewarm_target(&self) -> Option<(GLuint, GLsizei, GLsizei, f32, f32)> {
        let gl = &self.gl;
        let fbo0_complete = unsafe {
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, 0);
            (gl.check_framebuffer_status)(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE
        };
        if fbo0_complete {
            return Some((
                0,
                SCREEN_W as GLsizei,
                SCREEN_H as GLsizei,
                -1.0 + 2.0 / (SCREEN_W as f32),
                -1.0 + 2.0 / (SCREEN_H as f32),
            ));
        }
        if let Some((_, _, fbo_c)) = self.fbos.blur_abc.get() {
            let fbo_c_complete = unsafe {
                (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo_c.fbo);
                (gl.check_framebuffer_status)(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE
            };
            if fbo_c_complete {
                return Some((fbo_c.fbo, 1, 1, 1.0, 1.0));
            }
        }
        unsafe {
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, 0);
            (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);
        }
        None
    }

    fn predraw_vehicle_3d_ssaa_blit_isa(&mut self) {
        let Some(pool) = self.vehicle_3d.ssaa_pool.get() else {
            return;
        };
        let Some(blit) = self.vehicle_3d.ssaa_blit_program.get() else {
            return;
        };
        let Some((dst_fbo, vp_w, vp_h, ndc_x1, ndc_y1)) = self.select_ssaa_blit_prewarm_target()
        else {
            return;
        };
        let gl = &self.gl;
        // Clear the 2x2 corner of BOTH `pool.wide` and `pool.compact` to transparent `(0,0,0,0)`
        // and blend a single 1x1 scissored pixel at `(0, 0)` onto `dst_fbo` with
        // `GL_ONE, GL_ONE_MINUS_SRC_ALPHA` (`dst' = 0 + 1 * dst = dst`: zero visible pixels
        // modified, zero depth clear on FBO 0, zero swap) so `etnaviv` compiles the FBO 0 blit
        // ISA AND lazily allocates/faults BOTH `wide` and `compact` TILED RS-resolve shadow BOs
        // during idle prewarm.
        unsafe {
            for sf in [pool.wide, pool.compact] {
                let u_max = 2.0 / (sf.width as f32);
                let v_max = 2.0 / (sf.height as f32);
                (gl.bind_framebuffer)(GL_FRAMEBUFFER, sf.fbo);
                (gl.enable)(GL_SCISSOR_TEST);
                (gl.scissor)(0, 0, 2, 2);
                (gl.color_mask)(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
                (gl.clear_color)(0.0, 0.0, 0.0, 0.0);
                (gl.clear)(GL_COLOR_BUFFER_BIT);

                (gl.bind_framebuffer)(GL_FRAMEBUFFER, dst_fbo);
                (gl.viewport)(0, 0, vp_w, vp_h);
                (gl.enable)(GL_SCISSOR_TEST);
                (gl.scissor)(0, 0, 1, 1);
                (gl.disable)(GL_DEPTH_TEST);
                (gl.disable)(GL_CULL_FACE);
                (gl.color_mask)(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
                (gl.depth_mask)(GL_TRUE);
                (gl.enable)(GL_BLEND);
                (gl.blend_func)(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);

                (gl.use_program)(blit.prog);
                (gl.active_texture)(GL_TEXTURE0);
                (gl.bind_texture)(GL_TEXTURE_2D, sf.color_tex);
                (gl.uniform_1i)(blit.u_tex, 0);
                (gl.uniform_4f)(blit.u_ndc_rect, -1.0, -1.0, ndc_x1, ndc_y1);
                (gl.uniform_2f)(blit.u_uv_max, u_max, v_max);

                (gl.bind_buffer)(GL_ARRAY_BUFFER, self.vbo_fs_quad);
                (gl.enable_vertex_attrib_array)(0);
                (gl.disable_vertex_attrib_array)(1);
                (gl.disable_vertex_attrib_array)(2);
                (gl.disable_vertex_attrib_array)(3);
                (gl.vertex_attrib_pointer)(0, 2, GL_FLOAT, GL_FALSE, 0, core::ptr::null());
                (gl.draw_arrays)(GL_TRIANGLE_STRIP, 0, 4);
            }

            restore_post_ssaa_blit_gl_state(gl);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, 0);
            (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);
            (gl.flush)();
        }
    }

    fn predraw_vehicle_3d_depth_isa(&mut self) {
        let Some(dprog) = self.vehicle_3d.depth_program.get() else {
            return;
        };
        self.predraw_vehicle_3d_offscreen(true, |gl, mesh, stride| {
            let cam = prewarm_camera(mesh.header.scale_fit);
            unsafe {
                draw_depth_prepass_count(gl, dprog, mesh, stride, &cam.mvp, 0.0, 3);
            }
        });
    }

    fn predraw_vehicle_3d_ghost_isa(&mut self) {
        let Some(gprog) = self.vehicle_3d.ghost_program.get() else {
            return;
        };
        let ssaa_ready = self.vehicle_3d.ssaa_pool.is_ready();
        self.predraw_vehicle_3d_offscreen(true, |gl, mesh, stride| {
            let cam = prewarm_camera(mesh.header.scale_fit);
            let u = CarDrawUniforms {
                mvp: cam.mvp,
                cam_pos: cam.cam_pos,
                accent: ACCENT_CYAN,
                car_alpha: 1.0,
                ghost: 1.0,
                oil_glow: 0.0,
            };
            unsafe {
                (gl.use_program)(gprog.prog);
                bind_full_car_attribs(gl, stride);
                upload_ghost_car_uniforms(gl, gprog, mesh, 0.0, &u);
                if ssaa_ready {
                    draw_opaque_main_pass(gl, 3);
                } else {
                    draw_blended_front_pass(gl, 3);
                }
            }
        });
    }

    fn predraw_vehicle_3d_main_blended_isa(&mut self) {
        let Some(prog) = self.vehicle_3d.program.get() else {
            return;
        };
        let dummy_f = KodoFrameState::default();
        self.predraw_vehicle_3d_offscreen(false, |gl, mesh, stride| {
            let cam = prewarm_camera(mesh.header.scale_fit);
            let u = CarDrawUniforms {
                mvp: cam.mvp,
                cam_pos: cam.cam_pos,
                accent: ACCENT_CYAN,
                car_alpha: 0.5,
                ghost: 0.5,
                oil_glow: 0.0,
            };
            unsafe {
                (gl.use_program)(prog.prog);
                bind_full_car_attribs(gl, stride);
                upload_car_uniforms(gl, prog, mesh, &dummy_f, &u);
                draw_blended_front_pass(gl, 3);
            }
        });
    }

    fn predraw_vehicle_3d_main_opaque_isa(&mut self) {
        let Some(prog) = self.vehicle_3d.program.get() else {
            return;
        };
        let dummy_f = KodoFrameState::default();
        self.predraw_vehicle_3d_offscreen(false, |gl, mesh, stride| {
            let cam = prewarm_camera(mesh.header.scale_fit);
            let u = CarDrawUniforms {
                mvp: cam.mvp,
                cam_pos: cam.cam_pos,
                accent: ACCENT_CYAN,
                car_alpha: 1.0,
                ghost: 0.0,
                oil_glow: 0.0,
            };
            unsafe {
                (gl.use_program)(prog.prog);
                bind_full_car_attribs(gl, stride);
                upload_car_uniforms(gl, prog, mesh, &dummy_f, &u);
                draw_opaque_main_pass(gl, 3);
            }
        });
    }
}
