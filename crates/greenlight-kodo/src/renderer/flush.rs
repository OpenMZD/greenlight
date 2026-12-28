//! Streaming VBO flushes (ribbons & MSDF text), static 2D strip draw, and framebuffer clear/scrim.

use core::ffi::c_void;
use core::mem::size_of;

use super::KodoRenderer;
use super::resources::ORTHO_800X480;
use crate::msdf::TextVertex;
use crate::renderer::geometry::RibbonVertex;
use crate::renderer::gl::*;
use crate::{SCREEN_H, SCREEN_W};

impl KodoRenderer {
    /// Advance the triple-buffered streaming VBO ring to the next GPU-idle slot and reset
    /// monotonic per-frame append cursors.
    pub(super) fn begin_frame_vbos(&mut self) {
        self.vbo_ribbon_ring.begin_frame();
        self.vbo_text_ring.begin_frame();
    }

    pub(super) fn clear_target_rgb(&self, target_fbo: GLuint, r: f32, g: f32, b: f32) {
        let gl = &self.gl;
        unsafe {
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, target_fbo);
            (gl.viewport)(0, 0, SCREEN_W as GLsizei, SCREEN_H as GLsizei);
            (gl.disable)(GL_BLEND);
            (gl.clear_color)(r, g, b, 1.0);
            (gl.clear)(GL_COLOR_BUFFER_BIT);
        }
    }

    pub(super) fn draw_night_scrim(&mut self, alpha: f32, count_fullscreen: bool) {
        let a = alpha.clamp(0.0, 1.0);
        self.ribbons.clear();
        self.ribbons.push_gradient_rect(
            0.0,
            0.0,
            SCREEN_W as f32,
            SCREEN_H as f32,
            [0.0, 0.0, 0.0, a],
            [0.0, 0.0, 0.0, a],
        );
        self.flush_ribbons(&ORTHO_800X480, false);
        if count_fullscreen {
            self.last_stats.fullscreen_passes += 1;
            self.last_stats.fullscreen_blended_passes += 1;
        }
    }

    pub(super) fn flush_ribbons(&mut self, mvp: &[f32; 16], feather: bool) {
        self.flush_ribbons_with_feather(
            mvp,
            feather.then_some(crate::layout::SETTINGS_LIST_STANDARD.feather()),
        );
    }

    pub(super) fn flush_ribbons_with_feather(
        &mut self,
        mvp: &[f32; 16],
        feather: Option<[f32; 5]>,
    ) {
        let req_count = self.ribbons.vertices().len();
        if req_count == 0 {
            return;
        }
        let Some(ribbon_prog) = self.ensure_ribbon() else {
            return;
        };
        let (vbo, first_vert, count, grew) =
            self.vbo_ribbon_ring
                .reserve_slice(&self.gl, req_count, size_of::<RibbonVertex>());
        if grew {
            self.last_stats.vbo_grow_count = self.last_stats.vbo_grow_count.saturating_add(1);
        }
        if count == 0 {
            return;
        }
        let verts = self.ribbons.vertices();
        let gl = &self.gl;
        let stride = size_of::<RibbonVertex>() as GLsizei;
        let byte_offset = (first_vert * size_of::<RibbonVertex>()) as GLintptr;
        let byte_len = (count * size_of::<RibbonVertex>()) as GLsizeiptr;
        unsafe {
            (gl.enable)(GL_BLEND);
            (gl.blend_func)(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
            (gl.use_program)(ribbon_prog.prog);
            (gl.uniform_matrix_4fv)(ribbon_prog.u_mvp, 1, GL_FALSE, mvp.as_ptr());
            if let Some([top0, top1, bot0, bot_mid, bot_end]) = feather {
                (gl.uniform_4f)(ribbon_prog.u_feather, 1.0, top0, top1, bot0);
                (gl.uniform_2f)(ribbon_prog.u_feather_bot, bot_mid, bot_end);
            } else {
                (gl.uniform_4f)(ribbon_prog.u_feather, 0.0, 0.0, 0.0, 0.0);
                (gl.uniform_2f)(ribbon_prog.u_feather_bot, 0.0, 0.0);
            }

            (gl.bind_buffer)(GL_ARRAY_BUFFER, vbo);
            (gl.buffer_sub_data)(
                GL_ARRAY_BUFFER,
                byte_offset,
                byte_len,
                verts.as_ptr() as *const c_void,
            );

            (gl.enable_vertex_attrib_array)(0);
            (gl.enable_vertex_attrib_array)(1);
            (gl.enable_vertex_attrib_array)(2);
            (gl.disable_vertex_attrib_array)(3);
            (gl.vertex_attrib_pointer)(0, 2, GL_FLOAT, GL_FALSE, stride, core::ptr::null());
            (gl.vertex_attrib_pointer)(1, 3, GL_FLOAT, GL_FALSE, stride, (2 * 4) as *const c_void);
            (gl.vertex_attrib_pointer)(2, 4, GL_FLOAT, GL_FALSE, stride, (5 * 4) as *const c_void);

            (gl.draw_arrays)(GL_TRIANGLES, first_vert as GLint, count as GLsizei);

            (gl.disable_vertex_attrib_array)(2);
            (gl.disable_vertex_attrib_array)(1);
            (gl.disable_vertex_attrib_array)(0);
        }
        self.last_stats.draw_calls += 1;
        self.last_stats.ribbon_verts += count;
        #[cfg(test)]
        {
            let mut area_px = 0.0f32;
            let mut i = 0usize;
            while i + 3 <= count {
                let x0 = verts[i].x.clamp(0.0, SCREEN_W as f32);
                let y0 = verts[i].y.clamp(0.0, SCREEN_H as f32);
                let x1 = verts[i + 1].x.clamp(0.0, SCREEN_W as f32);
                let y1 = verts[i + 1].y.clamp(0.0, SCREEN_H as f32);
                let x2 = verts[i + 2].x.clamp(0.0, SCREEN_W as f32);
                let y2 = verts[i + 2].y.clamp(0.0, SCREEN_H as f32);
                area_px += 0.5 * ((x1 - x0) * (y2 - y0) - (x2 - x0) * (y1 - y0)).abs();
                i += 3;
            }
            self.last_stats.probe.blended_ribbon_px = self
                .last_stats
                .probe
                .blended_ribbon_px
                .saturating_add(area_px.round() as u32);
        }
    }

    pub(super) fn flush_text(&mut self, mvp: &[f32; 16], feather: bool) {
        self.flush_text_with_feather(
            mvp,
            feather.then_some(crate::layout::SETTINGS_LIST_STANDARD.feather()),
        );
    }

    pub(super) fn flush_text_with_feather(&mut self, mvp: &[f32; 16], feather: Option<[f32; 5]>) {
        let req_count = self.text.vertices().len();
        if req_count == 0 {
            return;
        }
        let Some(msdf_prog) = self.ensure_msdf() else {
            return;
        };
        let Some(tex_msdf) = self.ensure_tex_msdf() else {
            return;
        };
        let (vbo, first_vert, count, grew) =
            self.vbo_text_ring
                .reserve_slice(&self.gl, req_count, size_of::<TextVertex>());
        if grew {
            self.last_stats.vbo_grow_count = self.last_stats.vbo_grow_count.saturating_add(1);
        }
        if count == 0 {
            return;
        }
        let verts = self.text.vertices();
        let gl = &self.gl;
        let stride = size_of::<TextVertex>() as GLsizei;
        let byte_offset = (first_vert * size_of::<TextVertex>()) as GLintptr;
        let byte_len = (count * size_of::<TextVertex>()) as GLsizeiptr;
        unsafe {
            (gl.enable)(GL_BLEND);
            (gl.blend_func)(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
            (gl.use_program)(msdf_prog.prog);
            (gl.uniform_matrix_4fv)(msdf_prog.u_mvp, 1, GL_FALSE, mvp.as_ptr());
            (gl.active_texture)(GL_TEXTURE0);
            (gl.bind_texture)(GL_TEXTURE_2D, tex_msdf);
            (gl.uniform_1i)(msdf_prog.u_atlas, 0);
            if let Some([top0, top1, bot0, bot_mid, bot_end]) = feather {
                (gl.uniform_4f)(msdf_prog.u_feather, 1.0, top0, top1, bot0);
                (gl.uniform_2f)(msdf_prog.u_feather_bot, bot_mid, bot_end);
            } else {
                (gl.uniform_4f)(msdf_prog.u_feather, 0.0, 0.0, 0.0, 0.0);
                (gl.uniform_2f)(msdf_prog.u_feather_bot, 0.0, 0.0);
            }

            (gl.bind_buffer)(GL_ARRAY_BUFFER, vbo);
            (gl.buffer_sub_data)(
                GL_ARRAY_BUFFER,
                byte_offset,
                byte_len,
                verts.as_ptr() as *const c_void,
            );

            (gl.enable_vertex_attrib_array)(0);
            (gl.enable_vertex_attrib_array)(1);
            (gl.enable_vertex_attrib_array)(2);
            (gl.enable_vertex_attrib_array)(3);
            (gl.vertex_attrib_pointer)(0, 2, GL_FLOAT, GL_FALSE, stride, core::ptr::null());
            (gl.vertex_attrib_pointer)(1, 2, GL_FLOAT, GL_FALSE, stride, (2 * 4) as *const c_void);
            (gl.vertex_attrib_pointer)(2, 4, GL_FLOAT, GL_FALSE, stride, (4 * 4) as *const c_void);
            (gl.vertex_attrib_pointer)(3, 1, GL_FLOAT, GL_FALSE, stride, (8 * 4) as *const c_void);

            (gl.draw_arrays)(GL_TRIANGLES, first_vert as GLint, count as GLsizei);

            (gl.disable_vertex_attrib_array)(3);
            (gl.disable_vertex_attrib_array)(2);
            (gl.disable_vertex_attrib_array)(1);
            (gl.disable_vertex_attrib_array)(0);
        }
        self.last_stats.draw_calls += 1;
        self.last_stats.text_verts += count;
    }

    pub(super) unsafe fn draw_static_2d_strip(&self, vbo: GLuint) {
        let gl = &self.gl;
        unsafe {
            (gl.bind_buffer)(GL_ARRAY_BUFFER, vbo);
            (gl.enable_vertex_attrib_array)(0);
            (gl.disable_vertex_attrib_array)(1);
            (gl.disable_vertex_attrib_array)(2);
            (gl.disable_vertex_attrib_array)(3);
            (gl.vertex_attrib_pointer)(0, 2, GL_FLOAT, GL_FALSE, 0, core::ptr::null());
            (gl.draw_arrays)(GL_TRIANGLE_STRIP, 0, 4);
            (gl.disable_vertex_attrib_array)(0);
        }
    }
}
