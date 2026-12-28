//! On-demand offscreen FBO allocation and embedded texture uploads (MSDF atlas & crest normal map).

use std::time::Instant;

use super::LazySlot;
use crate::renderer::KodoRenderer;
use crate::renderer::gl::GLuint;
use crate::renderer::resources::{
    BLUR_A_H, BLUR_A_W, BLUR_B_H, BLUR_B_W, BLUR_C_H, BLUR_C_W, FboTarget, MIST_H, MIST_W,
    create_fbo, create_rgba_texture,
};

impl KodoRenderer {
    pub(in crate::renderer) fn ensure_fbo_mist(&mut self) -> Option<FboTarget> {
        match self.fbos.mist {
            LazySlot::Ready(f) => Some(f),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let t0 = Instant::now();
                match create_fbo(&self.gl, MIST_W, MIST_H) {
                    Ok(f) => {
                        self.log_lazy_ms("fbo_mist", t0);
                        self.fbos.mist = LazySlot::Ready(f);
                        Some(f)
                    }
                    Err(e) => {
                        eprintln!("KODO_FBO_ERR(fbo_mist): {e}");
                        self.fbos.mist = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(in crate::renderer) fn ensure_fbo_backdrop(&mut self) -> Option<FboTarget> {
        match self.fbos.backdrop {
            LazySlot::Ready(f) => Some(f),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let t0 = Instant::now();
                match create_fbo(&self.gl, MIST_W, MIST_H) {
                    Ok(f) => {
                        self.log_lazy_ms("fbo_backdrop", t0);
                        self.fbos.backdrop = LazySlot::Ready(f);
                        self.cp_blur.backdrop_cache = None;
                        Some(f)
                    }
                    Err(e) => {
                        eprintln!("KODO_FBO_ERR(fbo_backdrop): {e}");
                        self.fbos.backdrop = LazySlot::Failed;
                        None
                    }
                }
            }
        }
    }

    pub(in crate::renderer) fn ensure_blur_fbos(
        &mut self,
    ) -> Option<(FboTarget, FboTarget, FboTarget)> {
        match self.fbos.blur_abc {
            LazySlot::Ready(fbos) => Some(fbos),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let t0 = Instant::now();
                let a = match create_fbo(&self.gl, BLUR_A_W, BLUR_A_H) {
                    Ok(f) => f,
                    Err(e) => {
                        eprintln!("KODO_FBO_ERR(fbo_blur_a): {e}");
                        self.fbos.blur_abc = LazySlot::Failed;
                        return None;
                    }
                };
                let b = match create_fbo(&self.gl, BLUR_B_W, BLUR_B_H) {
                    Ok(f) => f,
                    Err(e) => {
                        eprintln!("KODO_FBO_ERR(fbo_blur_b): {e}");
                        unsafe {
                            (self.gl.delete_framebuffers)(1, &a.fbo);
                            (self.gl.delete_textures)(1, &a.tex);
                        }
                        self.fbos.blur_abc = LazySlot::Failed;
                        return None;
                    }
                };
                let c = match create_fbo(&self.gl, BLUR_C_W, BLUR_C_H) {
                    Ok(f) => f,
                    Err(e) => {
                        eprintln!("KODO_FBO_ERR(fbo_blur_c): {e}");
                        unsafe {
                            let fbos = [a.fbo, b.fbo];
                            let texs = [a.tex, b.tex];
                            (self.gl.delete_framebuffers)(2, fbos.as_ptr());
                            (self.gl.delete_textures)(2, texs.as_ptr());
                        }
                        self.fbos.blur_abc = LazySlot::Failed;
                        return None;
                    }
                };
                self.log_lazy_ms("fbo_blur_abc", t0);
                let triad = (a, b, c);
                self.fbos.blur_abc = LazySlot::Ready(triad);
                Some(triad)
            }
        }
    }

    pub(in crate::renderer) fn ensure_tex_msdf(&mut self) -> Option<GLuint> {
        match self.textures.msdf {
            LazySlot::Ready(tex) => Some(tex),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let t0 = Instant::now();
                // Expand packed RGB8 MSDF atlas to 4-byte-aligned RGBA8 once at init.
                let px_count = (self.atlas.width as usize)
                    .saturating_mul(self.atlas.height as usize)
                    .min(self.atlas.rgb_pixels.len() / 3);
                let mut rgba = vec![255u8; px_count.saturating_mul(4)];
                let rgb = self.atlas.rgb_pixels;
                for i in 0..px_count {
                    let s = i * 3;
                    let d = i * 4;
                    rgba[d] = rgb[s];
                    rgba[d + 1] = rgb[s + 1];
                    rgba[d + 2] = rgb[s + 2];
                }
                let tex = create_rgba_texture(
                    &self.gl,
                    self.atlas.width as _,
                    self.atlas.height as _,
                    &rgba,
                );
                self.log_lazy_ms("tex_msdf_rgba8", t0);
                self.textures.msdf = LazySlot::Ready(tex);
                Some(tex)
            }
        }
    }

    pub(in crate::renderer) fn ensure_tex_crest_normal(&mut self) -> Option<GLuint> {
        match self.textures.crest_normal {
            LazySlot::Ready(t) => Some(t),
            LazySlot::Failed => None,
            LazySlot::Uninit => {
                let t0 = Instant::now();
                let map = crate::crest_normal::decode_embedded();
                let tex = create_rgba_texture(&self.gl, map.width as _, map.height as _, &map.rgba);
                self.log_lazy_ms("tex_crest_normal", t0);
                self.textures.crest_normal = LazySlot::Ready(tex);
                Some(tex)
            }
        }
    }
}
