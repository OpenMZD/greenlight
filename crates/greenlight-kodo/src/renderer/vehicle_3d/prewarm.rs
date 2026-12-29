// SPDX-License-Identifier: GPL-3.0-or-later
//! Post-reveal incremental deferred 3D vehicle shader/mesh warmup and 1x1 offscreen Vivante
//! GC2000 ISA pre-draws into the dedicated scratch FBO (`fbo_c`).

use core::mem::size_of;

use super::LazyMeshSlot;
use super::draw::{
    ACCENT_CYAN, CarDrawUniforms, bind_depth_car_attribs, bind_full_car_attribs,
    restore_post_car_gl_state, upload_car_uniforms, upload_depth_car_uniforms,
    upload_ghost_car_uniforms,
};
use super::math::{Vehicle3dCameraParams, build_camera_mvp};
use crate::renderer::KodoRenderer;
use crate::renderer::gl::*;
use crate::state::KodoFrameState;
use crate::{SCREEN_H, SCREEN_W};

impl KodoRenderer {
    /// Incrementally pre-warm at most ONE 3D vehicle GPU resource (`program`, `depth_program`,
    /// `ghost_program`, static `mesh` VBO/IBO, or 1x1 offscreen ISA predraw) on settled
    /// post-reveal idle frames.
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
        if matches!(self.vehicle_3d.mesh, LazyMeshSlot::Uninit) {
            let _ = self.ensure_vehicle_3d_mesh();
            return true;
        }
        if (self.vehicle_3d.predraw_warmed_mask & 0b001) == 0 {
            self.vehicle_3d.predraw_warmed_mask |= 0b001;
            self.predraw_vehicle_3d_main_isa();
            return true;
        }
        if (self.vehicle_3d.predraw_warmed_mask & 0b010) == 0 {
            self.vehicle_3d.predraw_warmed_mask |= 0b010;
            self.predraw_vehicle_3d_depth_isa();
            return true;
        }
        if (self.vehicle_3d.predraw_warmed_mask & 0b100) == 0 {
            self.vehicle_3d.predraw_warmed_mask |= 0b100;
            self.predraw_vehicle_3d_ghost_isa();
            return true;
        }
        false
    }

    fn predraw_vehicle_3d_offscreen(
        &self,
        draw_fn: impl FnOnce(&Gl, &super::Vehicle3dMeshGpu, GLsizei),
    ) {
        let Some((_, _, fbo_c)) = self.fbos.blur_abc.get() else {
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
        unsafe {
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo_c.fbo);
            (gl.viewport)(0, 0, 1, 1);
            (gl.disable)(GL_DEPTH_TEST);
            (gl.disable)(GL_CULL_FACE);
            (gl.disable)(GL_BLEND);
            (gl.depth_mask)(GL_FALSE);
            (gl.color_mask)(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
            (gl.bind_buffer)(GL_ARRAY_BUFFER, mesh.vbo);
            (gl.bind_buffer)(GL_ELEMENT_ARRAY_BUFFER, mesh.ibo);
            draw_fn(gl, mesh, stride);
            restore_post_car_gl_state(gl);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, 0);
            (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);
        }
    }

    fn predraw_vehicle_3d_main_isa(&self) {
        let Some(prog) = self.vehicle_3d.program.get() else {
            return;
        };
        let dummy_f = KodoFrameState::default();
        self.predraw_vehicle_3d_offscreen(|gl, mesh, stride| {
            let cam = build_camera_mvp(Vehicle3dCameraParams {
                yaw: 0.72,
                pitch: 0.13,
                dist: 5.95,
                cx: 400.0,
                cy: 182.0,
                fov_px: 620.0,
                scale_fit: mesh.header.scale_fit,
            });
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
                (gl.draw_elements)(GL_TRIANGLES, 3, GL_UNSIGNED_SHORT, core::ptr::null());
            }
        });
    }

    fn predraw_vehicle_3d_depth_isa(&self) {
        let Some(dprog) = self.vehicle_3d.depth_program.get() else {
            return;
        };
        self.predraw_vehicle_3d_offscreen(|gl, mesh, stride| {
            let cam = build_camera_mvp(Vehicle3dCameraParams {
                yaw: 0.72,
                pitch: 0.13,
                dist: 5.95,
                cx: 400.0,
                cy: 182.0,
                fov_px: 620.0,
                scale_fit: mesh.header.scale_fit,
            });
            unsafe {
                (gl.use_program)(dprog.prog);
                bind_depth_car_attribs(gl, stride);
                upload_depth_car_uniforms(gl, dprog, mesh, &cam.mvp, 0.0);
                (gl.draw_elements)(GL_TRIANGLES, 3, GL_UNSIGNED_SHORT, core::ptr::null());
            }
        });
    }

    fn predraw_vehicle_3d_ghost_isa(&self) {
        let Some(gprog) = self.vehicle_3d.ghost_program.get() else {
            return;
        };
        self.predraw_vehicle_3d_offscreen(|gl, mesh, stride| {
            let cam = build_camera_mvp(Vehicle3dCameraParams {
                yaw: 0.72,
                pitch: 0.13,
                dist: 5.95,
                cx: 400.0,
                cy: 182.0,
                fov_px: 620.0,
                scale_fit: mesh.header.scale_fit,
            });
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
                (gl.draw_elements)(GL_TRIANGLES, 3, GL_UNSIGNED_SHORT, core::ptr::null());
            }
        });
    }
}
