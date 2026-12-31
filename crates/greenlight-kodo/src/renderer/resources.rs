// SPDX-License-Identifier: GPL-3.0-or-later
//! GLES2 resource handles, triple-buffered streaming VBO ring, shader program descriptors,
//! lazy GPU slots, and FBO/texture helpers.

use core::ffi::c_void;

use super::lazy_gl::LazySlot;
use crate::renderer::gl::*;

pub(super) const MIST_W: GLsizei = 160;
pub(super) const MIST_H: GLsizei = 96;
pub(super) const BLUR_A_W: GLsizei = 160;
pub(super) const BLUR_A_H: GLsizei = 96;
pub(super) const BLUR_B_W: GLsizei = 80;
pub(super) const BLUR_B_H: GLsizei = 48;
pub(super) const BLUR_C_W: GLsizei = 40;
pub(super) const BLUR_C_H: GLsizei = 24;

pub(super) const MAX_RIBBON_VERTS: usize = 65_536;
pub(super) const MAX_TEXT_GLYPHS: usize = 2_048;
pub(super) const MAX_TEXT_VERTS: usize = MAX_TEXT_GLYPHS * 6;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TextureStorage {
    Black1x1,
    FullRgba,
    FullBgra,
    Rgb565 { w: u32, h: u32 },
}

pub(super) use super::vbo_ring::{
    INIT_PRIMARY_RIBBON_VBO_VERTS, INIT_PRIMARY_TEXT_VBO_VERTS, INIT_SECONDARY_RIBBON_VBO_VERTS,
    INIT_SECONDARY_TEXT_VBO_VERTS, StreamingVboRing, bgra_upload_formats,
};

/// Flat orthographic 800x480 column-major `mat4` (top-left origin `(0, 0)` -> `(-1, +1)`).
pub const ORTHO_800X480: [f32; 16] = [
    2.0 / 800.0,
    0.0,
    0.0,
    0.0,
    0.0,
    -2.0 / 480.0,
    0.0,
    0.0,
    0.0,
    0.0,
    -1.0,
    0.0,
    -1.0,
    1.0,
    0.0,
    1.0,
];

#[derive(Clone, Copy)]
pub(super) struct FboTarget {
    pub(super) fbo: GLuint,
    pub(super) tex: GLuint,
    pub(super) w: GLsizei,
    pub(super) h: GLsizei,
}

#[derive(Clone, Copy)]
pub(super) struct MistProgram {
    pub(super) prog: GLuint,
    pub(super) u_time: GLint,
    pub(super) u_col_a: GLint,
    pub(super) u_col_b: GLint,
    pub(super) u_set_w: GLint,
    pub(super) u_wake: GLint,
    pub(super) u_cam_z: GLint,
    pub(super) u_cam_vel: GLint,
    pub(super) u_cam_pose: GLint,
    pub(super) u_focus_pos: GLint,
    pub(super) u_home_shift: GLint,
    pub(super) u_day_w: GLint,
    pub(super) u_ripple: GLint,
}

#[derive(Clone, Copy)]
pub(super) struct KawaseProgram {
    pub(super) prog: GLuint,
    pub(super) u_tex: GLint,
    pub(super) u_half_pixel: GLint,
    pub(super) u_offset: GLint,
    pub(super) u_sat: GLint,
    pub(super) u_flip_y: GLint,
    pub(super) u_vib_gain: GLint,
}

#[derive(Clone, Copy)]
pub(super) struct CompositeProgram {
    pub(super) prog: GLuint,
    pub(super) u_mist_tex: GLint,
    pub(super) u_cp_sharp: GLint,
    pub(super) u_cp_blur: GLint,
    pub(super) u_rev_tex: GLint,
    pub(super) u_cp_w: GLint,
    pub(super) u_cp_bg_vis: GLint,
    pub(super) u_wake: GLint,
    pub(super) u_day_w: GLint,
    pub(super) u_rev_w: GLint,
    pub(super) u_transition: GLint,
}

#[derive(Clone, Copy)]
pub(super) struct ReverseExtProgram {
    pub(super) prog: GLuint,
    pub(super) u_rev_tex: GLint,
    pub(super) u_rev_alpha: GLint,
}

#[derive(Clone, Copy)]
pub(super) struct ReverseDeint2dProgram {
    pub(super) prog: GLuint,
    pub(super) u_rev_tex: GLint,
    pub(super) u_deint: GLint,
}

#[derive(Clone, Copy)]
pub(super) struct UnblurExtProgram {
    pub(super) prog: GLuint,
    pub(super) u_cp_sharp: GLint,
    pub(super) u_cp_blur: GLint,
    pub(super) u_params: GLint,
}

#[derive(Clone, Copy)]
pub(super) struct Blit2dProgram {
    pub(super) prog: GLuint,
    pub(super) u_tex: GLint,
}

#[derive(Clone, Copy)]
pub(super) struct RibbonProgram {
    pub(super) prog: GLuint,
    pub(super) u_mvp: GLint,
    pub(super) u_feather: GLint,
    pub(super) u_feather_bot: GLint,
}

#[derive(Clone, Copy)]
pub(super) struct MercuryProgram {
    pub(super) prog: GLuint,
    pub(super) u_mvp: GLint,
    pub(super) u_dot_pos: GLint,
    pub(super) u_col_a: GLint,
    pub(super) u_alpha: GLint,
    pub(super) u_day_boost: GLint,
}

#[derive(Clone, Copy)]
pub(super) struct VolVeilProgram {
    pub(super) prog: GLuint,
    pub(super) u_blur_tex: GLint,
    pub(super) u_vol_params: GLint,
    pub(super) u_tip_glow: GLint,
    pub(super) u_accent_rgb: GLint,
}

#[derive(Clone, Copy)]
pub(super) struct MsdfProgram {
    pub(super) prog: GLuint,
    pub(super) u_mvp: GLint,
    pub(super) u_atlas: GLint,
    pub(super) u_feather: GLint,
    pub(super) u_feather_bot: GLint,
}

#[derive(Clone, Copy)]
pub(super) struct CrestVeilProgram {
    pub(super) prog: GLuint,
    pub(super) u_quad_rect: GLint,
    pub(super) u_normal_map: GLint,
    pub(super) u_light_pos: GLint,
    pub(super) u_veil_params: GLint,
}

/// Exact quantized input key for the `160x96` pre-composited `fbo_backdrop` cache.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct BackdropCacheKey {
    pub(super) mist_tex: GLuint,
    pub(super) blur_tex: GLuint,
    pub(super) mist_gen: u64,
    pub(super) blur_b_gen: u64,
    pub(super) cp_w_q: u16,
    pub(super) cp_bg_vis_q: u16,
    pub(super) wake_q: u16,
    pub(super) day_w_q: u16,
    pub(super) modal_w_q: u16,
    pub(super) zoom_q: u16,
    pub(super) smoke_q: u16,
    pub(super) dissolve_q: u16,
}

/// Pipelined 2-pass Kawase bokeh capture stage (`K1 160x96` on Frame 0 -> `K2 80x48` on Frame 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CarPlayBlurStage {
    Empty,
    Stage1PendingK2 { vib_gain_q: i32 },
    Ready,
}

/// Lazily compiled GLSL ES 1.00 shader program slots owned by `KodoRenderer`.
pub(super) struct LazyPrograms {
    pub(super) vs_fullscreen: LazySlot<GLuint>,
    pub(super) mist: LazySlot<MistProgram>,
    pub(super) kawase: LazySlot<KawaseProgram>,
    pub(super) kawase_ext: LazySlot<KawaseProgram>,
    pub(super) composite: LazySlot<CompositeProgram>,
    pub(super) blit_2d: LazySlot<Blit2dProgram>,
    pub(super) unblur_ext: LazySlot<UnblurExtProgram>,
    pub(super) reverse_ext: LazySlot<ReverseExtProgram>,
    pub(super) reverse_deint_2d: LazySlot<ReverseDeint2dProgram>,
    pub(super) ribbon: LazySlot<RibbonProgram>,
    pub(super) mercury: LazySlot<MercuryProgram>,
    pub(super) vol_veil: LazySlot<VolVeilProgram>,
    pub(super) msdf: LazySlot<MsdfProgram>,
    pub(super) crest_veil: LazySlot<CrestVeilProgram>,
}

impl LazyPrograms {
    pub(super) fn uninit() -> Self {
        Self {
            vs_fullscreen: LazySlot::Uninit,
            mist: LazySlot::Uninit,
            kawase: LazySlot::Uninit,
            kawase_ext: LazySlot::Uninit,
            composite: LazySlot::Uninit,
            blit_2d: LazySlot::Uninit,
            unblur_ext: LazySlot::Uninit,
            reverse_ext: LazySlot::Uninit,
            reverse_deint_2d: LazySlot::Uninit,
            ribbon: LazySlot::Uninit,
            mercury: LazySlot::Uninit,
            vol_veil: LazySlot::Uninit,
            msdf: LazySlot::Uninit,
            crest_veil: LazySlot::Uninit,
        }
    }

    pub(super) fn compiled_count(&self) -> usize {
        usize::from(self.mist.is_ready())
            + usize::from(self.kawase.is_ready())
            + usize::from(self.kawase_ext.is_ready())
            + usize::from(self.composite.is_ready())
            + usize::from(self.blit_2d.is_ready())
            + usize::from(self.unblur_ext.is_ready())
            + usize::from(self.reverse_ext.is_ready())
            + usize::from(self.reverse_deint_2d.is_ready())
            + usize::from(self.ribbon.is_ready())
            + usize::from(self.mercury.is_ready())
            + usize::from(self.vol_veil.is_ready())
            + usize::from(self.msdf.is_ready())
            + usize::from(self.crest_veil.is_ready())
    }

    pub(super) unsafe fn delete(&self, gl: &Gl) {
        unsafe {
            if let Some(p) = self.mist.get() {
                (gl.delete_program)(p.prog);
            }
            if let Some(p) = self.kawase.get() {
                (gl.delete_program)(p.prog);
            }
            if let Some(p) = self.kawase_ext.get() {
                (gl.delete_program)(p.prog);
            }
            if let Some(p) = self.composite.get() {
                (gl.delete_program)(p.prog);
            }
            if let Some(p) = self.blit_2d.get() {
                (gl.delete_program)(p.prog);
            }
            if let Some(p) = self.unblur_ext.get() {
                (gl.delete_program)(p.prog);
            }
            if let Some(p) = self.reverse_ext.get() {
                (gl.delete_program)(p.prog);
            }
            if let Some(p) = self.reverse_deint_2d.get() {
                (gl.delete_program)(p.prog);
            }
            if let Some(p) = self.ribbon.get() {
                (gl.delete_program)(p.prog);
            }
            if let Some(p) = self.mercury.get() {
                (gl.delete_program)(p.prog);
            }
            if let Some(p) = self.vol_veil.get() {
                (gl.delete_program)(p.prog);
            }
            if let Some(p) = self.msdf.get() {
                (gl.delete_program)(p.prog);
            }
            if let Some(p) = self.crest_veil.get() {
                (gl.delete_program)(p.prog);
            }
            if let Some(vs) = self.vs_fullscreen.get() {
                (gl.delete_shader)(vs);
            }
        }
    }
}

/// Lazily allocated offscreen FBOs (`mist`, `backdrop`, and 3-level Kawase blur pyramid).
pub(super) struct LazyFbos {
    pub(super) mist: LazySlot<FboTarget>,
    pub(super) backdrop: LazySlot<FboTarget>,
    pub(super) blur_abc: LazySlot<(FboTarget, FboTarget, FboTarget)>,
}

impl LazyFbos {
    pub(super) fn uninit() -> Self {
        Self {
            mist: LazySlot::Uninit,
            backdrop: LazySlot::Uninit,
            blur_abc: LazySlot::Uninit,
        }
    }
}

/// Owned textures (lazy MSDF/crest + CarPlay + double-buffered ping-pong Reverse) and external
/// DMABUF/OES texture handles.
pub(super) struct SurfaceTextures {
    pub(super) msdf: LazySlot<GLuint>,
    pub(super) crest_normal: LazySlot<GLuint>,
    pub(super) carplay: GLuint,
    pub(super) carplay_storage: TextureStorage,
    pub(super) reverse: [GLuint; 2],
    pub(super) reverse_storage: [TextureStorage; 2],
    pub(super) reverse_active: usize,
    pub(super) external_carplay: Option<(GLuint, bool)>,
    pub(super) external_reverse: Option<(GLuint, bool)>,
}

impl SurfaceTextures {
    pub(super) fn new(gl: &Gl) -> Self {
        let black_px: [u8; 4] = [0, 0, 0, 255];
        let carplay = create_rgba_texture(gl, 1, 1, &black_px);
        let reverse = [
            create_rgba_texture(gl, 1, 1, &black_px),
            create_rgba_texture(gl, 1, 1, &black_px),
        ];
        Self {
            msdf: LazySlot::Uninit,
            crest_normal: LazySlot::Uninit,
            carplay,
            carplay_storage: TextureStorage::Black1x1,
            reverse,
            reverse_storage: [TextureStorage::Black1x1; 2],
            reverse_active: 0,
            external_carplay: None,
            external_reverse: None,
        }
    }

    #[inline]
    pub(super) fn active_reverse(&self) -> GLuint {
        self.reverse[self.reverse_active]
    }

    #[inline]
    pub(super) fn has_sharp_carplay(&self) -> bool {
        self.external_carplay.is_some() || self.carplay_storage != TextureStorage::Black1x1
    }
}

pub(super) fn create_fbo(gl: &Gl, w: GLsizei, h: GLsizei) -> Result<FboTarget, String> {
    let mut fbo: GLuint = 0;
    let mut tex: GLuint = 0;
    unsafe {
        (gl.gen_textures)(1, &mut tex);
        (gl.bind_texture)(GL_TEXTURE_2D, tex);
        (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
        (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        (gl.tex_image_2d)(
            GL_TEXTURE_2D,
            0,
            GL_RGBA as GLint,
            w,
            h,
            0,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            core::ptr::null(),
        );

        (gl.gen_framebuffers)(1, &mut fbo);
        (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
        (gl.framebuffer_texture_2d)(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
        let status = (gl.check_framebuffer_status)(GL_FRAMEBUFFER);
        (gl.bind_framebuffer)(GL_FRAMEBUFFER, 0);
        if status != GL_FRAMEBUFFER_COMPLETE {
            (gl.delete_framebuffers)(1, &fbo);
            (gl.delete_textures)(1, &tex);
            return Err(format!("FBO {w}x{h} incomplete: 0x{status:x}"));
        }
    }
    Ok(FboTarget { fbo, tex, w, h })
}

pub(super) fn create_rgba_texture(gl: &Gl, w: GLsizei, h: GLsizei, pixels: &[u8]) -> GLuint {
    let mut tex: GLuint = 0;
    unsafe {
        (gl.gen_textures)(1, &mut tex);
        (gl.bind_texture)(GL_TEXTURE_2D, tex);
        (gl.pixel_store_i)(GL_UNPACK_ALIGNMENT, 4);
        (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
        (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        (gl.tex_image_2d)(
            GL_TEXTURE_2D,
            0,
            GL_RGBA as GLint,
            w,
            h,
            0,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            pixels.as_ptr() as *const c_void,
        );
    }
    tex
}

pub(super) fn create_static_vbo(gl: &Gl, data: &[f32]) -> GLuint {
    let mut vbo: GLuint = 0;
    unsafe {
        (gl.gen_buffers)(1, &mut vbo);
        (gl.bind_buffer)(GL_ARRAY_BUFFER, vbo);
        (gl.buffer_data)(
            GL_ARRAY_BUFFER,
            core::mem::size_of_val(data) as GLsizeiptr,
            data.as_ptr() as *const c_void,
            GL_STATIC_DRAW,
        );
    }
    vbo
}
