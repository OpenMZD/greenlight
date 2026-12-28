//! CarPlay & Reverse texture uploads (RGBA8, BGRA8888 zero-swizzle, RGB565), external OES
//! DMABUF bindings, black resets, and pre-detach Kawase snapshot preservation.

use core::ffi::c_void;

use super::KodoRenderer;
use super::resources::{CarPlayBlurStage, TextureStorage, bgra_upload_formats};
use crate::renderer::gl::*;
use crate::{SCREEN_H, SCREEN_W};

impl KodoRenderer {
    /// Capture the current live CarPlay texture into the renderer-owned 80x48 Kawase blur FBO
    /// (`fbo_blur_b`) BEFORE detaching external CODA960 DMABUF textures on a transient stream stop
    /// (e.g. switching CarPlay -> Home/Reverse while the CarPlay session remains connected).
    /// Preserves the vibrant blurred CarPlay Home backdrop with zero leaked DMABUF FDs.
    pub fn snapshot_carplay_blur_before_detach(&mut self, day_w: f32) {
        if self.rev_blur.entry_captured {
            return;
        }
        if self.rev_blur.holds_reverse && !self.has_sharp_carplay_surface() {
            return;
        }
        if let CarPlayBlurStage::Stage1PendingK2 { vib_gain_q } = self.cp_blur.stage
            && self.run_kawase_k2_from_a(vib_gain_q as f32 / 100.0)
        {
            self.cp_blur.stage = CarPlayBlurStage::Ready;
            self.cp_blur.valid = true;
            self.rev_blur.holds_reverse = false;
            self.cp_blur.vib_q = vib_gain_q;
            self.cp_blur.dirty = false;
            self.cp_blur.retained = true;
            return;
        }
        if !self.has_sharp_carplay_surface() {
            return;
        }
        let vib_gain = 0.78 + (0.68 - 0.78) * day_w.clamp(0.0, 1.0);
        let vib_q = (vib_gain * 100.0).round() as i32;
        if self.cp_blur.valid && !self.rev_blur.holds_reverse && self.cp_blur.vib_q == vib_q {
            self.cp_blur.stage = CarPlayBlurStage::Ready;
            self.cp_blur.retained = true;
            return;
        }
        let (src_tex, is_ext) = self
            .textures
            .external_carplay
            .unwrap_or((self.textures.carplay, false));
        self.run_kawase_2pass(src_tex, is_ext, self.textures.carplay, 1.22, vib_gain);
        self.cp_blur.stage = CarPlayBlurStage::Ready;
        self.cp_blur.valid = true;
        self.rev_blur.holds_reverse = false;
        self.cp_blur.vib_q = vib_q;
        self.cp_blur.dirty = false;
        self.cp_blur.retained = true;
    }

    /// Upload a new 800x480 RGBA8 CarPlay frame (desktop simulator / CPU fallback path).
    pub fn upload_carplay_rgba(&mut self, rgba: &[u8]) {
        if rgba.len() < (SCREEN_W * SCREEN_H * 4) as usize {
            return;
        }
        self.cp_blur.invalidate_for_new_frame();
        self.vol_frost.valid = false;
        upload_fullscreen_2d(
            &self.gl,
            self.textures.carplay,
            &mut self.textures.carplay_storage,
            TextureStorage::FullRgba,
            GL_RGBA as GLint,
            GL_RGBA,
            rgba.as_ptr() as *const c_void,
        );
    }

    /// Upload a new 800x480 `0xAARRGGBB` (`[B, G, R, A]` on little-endian) CarPlay frame directly
    /// via `GL_EXT_texture_format_BGRA8888` with zero CPU byte-swizzle on Vivante GC2000 etnaviv.
    pub fn upload_carplay_bgra_words(&mut self, bgra: &[u32]) {
        let pixels = (SCREEN_W * SCREEN_H) as usize;
        if bgra.len() < pixels {
            return;
        }
        if let Some((internal_fmt, fmt)) =
            bgra_upload_formats(self.gl.is_gles, self.gl.has_bgra_ext)
        {
            self.cp_blur.invalidate_for_new_frame();
            upload_fullscreen_2d(
                &self.gl,
                self.textures.carplay,
                &mut self.textures.carplay_storage,
                TextureStorage::FullBgra,
                internal_fmt,
                fmt,
                bgra.as_ptr() as *const c_void,
            );
            return;
        }
        self.swizzle_bgra_into_fallback(bgra);
        self.upload_carplay_fallback_scratch();
    }

    /// Reset CarPlay underlay texture back to 1x1 pure opaque black and clear external OES binding
    /// on disconnect/Stopped so zero stale frame ever lingers. Zero heap allocations.
    pub fn reset_carplay_to_black(&mut self) {
        self.textures.external_carplay = None;
        self.cp_blur.clear_cached_blur();
        self.cp_blur.bump_blur_b_gen();
        self.cp_blur.dirty = false;
        self.vol_frost.valid = false;
        self.skip_bg_cp_bind = false;
        if self.textures.carplay_storage != TextureStorage::Black1x1 {
            reset_texture_to_black_1x1(&self.gl, self.textures.carplay);
            self.textures.carplay_storage = TextureStorage::Black1x1;
        }
    }

    /// Upload a new 800x480 RGBA8 ADV7180 Reverse Camera frame into the inactive ping-pong slot.
    pub fn upload_reverse_rgba(&mut self, rgba: &[u8]) {
        if rgba.len() < (SCREEN_W * SCREEN_H * 4) as usize {
            return;
        }
        let next = self.textures.reverse_active ^ 1;
        let tex = self.textures.reverse[next];
        upload_fullscreen_2d(
            &self.gl,
            tex,
            &mut self.textures.reverse_storage[next],
            TextureStorage::FullRgba,
            GL_RGBA as GLint,
            GL_RGBA,
            rgba.as_ptr() as *const c_void,
        );
        self.textures.reverse_active = next;
    }

    /// Upload a new 800x480 `0xAARRGGBB` (`[B, G, R, A]` on little-endian) ADV7180/ADV7182 Reverse
    /// Camera frame directly via `GL_EXT_texture_format_BGRA8888` into the inactive ping-pong slot.
    pub fn upload_reverse_bgra_words(&mut self, bgra: &[u32]) {
        let pixels = (SCREEN_W * SCREEN_H) as usize;
        if bgra.len() < pixels {
            return;
        }
        if let Some((internal_fmt, fmt)) =
            bgra_upload_formats(self.gl.is_gles, self.gl.has_bgra_ext)
        {
            let next = self.textures.reverse_active ^ 1;
            let tex = self.textures.reverse[next];
            upload_fullscreen_2d(
                &self.gl,
                tex,
                &mut self.textures.reverse_storage[next],
                TextureStorage::FullBgra,
                internal_fmt,
                fmt,
                bgra.as_ptr() as *const c_void,
            );
            self.textures.reverse_active = next;
            return;
        }
        self.swizzle_bgra_into_fallback(bgra);
        self.upload_reverse_fallback_scratch();
    }

    /// Upload a native `width x height` 16-bit little-endian `RGB565`
    /// (`GL_RGB` / `GL_UNSIGNED_SHORT_5_6_5`) Reverse Camera frame into the inactive ping-pong slot.
    pub fn upload_reverse_rgb565(&mut self, width: u32, height: u32, rgb565_bytes: &[u8]) {
        if width == 0 || height == 0 || width > 2048 || height > 2048 {
            return;
        }
        let Some(needed_bytes) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(2))
        else {
            return;
        };
        if rgb565_bytes.len() < needed_bytes {
            return;
        }
        let next = self.textures.reverse_active ^ 1;
        let tex = self.textures.reverse[next];
        let target = TextureStorage::Rgb565 {
            w: width,
            h: height,
        };
        unsafe {
            (self.gl.active_texture)(GL_TEXTURE0);
            (self.gl.bind_texture)(GL_TEXTURE_2D, tex);
            (self.gl.pixel_store_i)(GL_UNPACK_ALIGNMENT, 2);
            if self.textures.reverse_storage[next] == target {
                (self.gl.tex_sub_image_2d)(
                    GL_TEXTURE_2D,
                    0,
                    0,
                    0,
                    width as GLsizei,
                    height as GLsizei,
                    GL_RGB,
                    GL_UNSIGNED_SHORT_5_6_5,
                    rgb565_bytes.as_ptr() as *const c_void,
                );
            } else {
                (self.gl.tex_image_2d)(
                    GL_TEXTURE_2D,
                    0,
                    GL_RGB as GLint,
                    width as GLsizei,
                    height as GLsizei,
                    0,
                    GL_RGB,
                    GL_UNSIGNED_SHORT_5_6_5,
                    rgb565_bytes.as_ptr() as *const c_void,
                );
                self.textures.reverse_storage[next] = target;
            }
        }
        self.textures.reverse_active = next;
    }

    fn swizzle_bgra_into_fallback(&mut self, bgra: &[u32]) {
        let needed = (SCREEN_W * SCREEN_H * 4) as usize;
        if self.rgba_fallback_scratch.len() < needed {
            self.rgba_fallback_scratch.resize(needed, 0);
        }
        let pixels = (SCREEN_W * SCREEN_H) as usize;
        let (rgba_chunks, _) = self.rgba_fallback_scratch[..needed].as_chunks_mut::<4>();
        for (&px, out) in bgra.iter().take(pixels).zip(rgba_chunks.iter_mut()) {
            out[0] = ((px >> 16) & 0xff) as u8;
            out[1] = ((px >> 8) & 0xff) as u8;
            out[2] = (px & 0xff) as u8;
            out[3] = 0xff;
        }
    }

    fn upload_carplay_fallback_scratch(&mut self) {
        self.cp_blur.invalidate_for_new_frame();
        self.vol_frost.valid = false;
        let ptr = self.rgba_fallback_scratch.as_ptr() as *const c_void;
        upload_fullscreen_2d(
            &self.gl,
            self.textures.carplay,
            &mut self.textures.carplay_storage,
            TextureStorage::FullRgba,
            GL_RGBA as GLint,
            GL_RGBA,
            ptr,
        );
    }

    fn upload_reverse_fallback_scratch(&mut self) {
        let next = self.textures.reverse_active ^ 1;
        let tex = self.textures.reverse[next];
        let ptr = self.rgba_fallback_scratch.as_ptr() as *const c_void;
        upload_fullscreen_2d(
            &self.gl,
            tex,
            &mut self.textures.reverse_storage[next],
            TextureStorage::FullRgba,
            GL_RGBA as GLint,
            GL_RGBA,
            ptr,
        );
        self.textures.reverse_active = next;
    }

    /// Reset BOTH ping-pong Reverse camera textures back to 1x1 pure opaque black in `< 0.05 ms`
    /// (FMVSS 111: zero stale frozen camera frame in either slot).
    pub fn reset_reverse_to_black(&mut self) {
        self.textures.external_reverse = None;
        for slot in 0..self.textures.reverse.len() {
            if self.textures.reverse_storage[slot] != TextureStorage::Black1x1 {
                reset_texture_to_black_1x1(&self.gl, self.textures.reverse[slot]);
                self.textures.reverse_storage[slot] = TextureStorage::Black1x1;
            }
        }
    }

    /// Bind a zero-copy CODA960 `EGLImage` CarPlay texture (ARMv7 Etnaviv path).
    /// Tuple is `(gl_tex_id, is_texture_external_oes)`.
    pub fn set_external_carplay_texture(&mut self, tex_id: Option<(GLuint, bool)>) {
        if tex_id.is_some() {
            // Preserve an already-retained Home blur across first IDR bind so Home -> CarPlay
            // unblurs smoothly in 0 Kawase passes without a 1-frame blur jump.
            if self.textures.external_carplay.is_none() && !self.cp_blur.retained {
                self.cp_blur.valid = false;
                self.cp_blur.stage = CarPlayBlurStage::Empty;
            }
            self.cp_blur.retained = false;
            self.cp_blur.dirty = true;
        } else {
            self.skip_bg_cp_bind = false;
            if !self.cp_blur.retained
                && !matches!(self.cp_blur.stage, CarPlayBlurStage::Stage1PendingK2 { .. })
            {
                self.cp_blur.valid = false;
                self.cp_blur.stage = CarPlayBlurStage::Empty;
            }
        }
        self.textures.external_carplay = tex_id;
    }

    /// Bind a zero-copy ADV7180 CSI `EGLImage` Reverse Camera texture (ARMv7 Etnaviv path).
    /// Tuple is `(gl_tex_id, is_texture_external_oes)`.
    pub fn set_external_reverse_texture(&mut self, tex_id: Option<(GLuint, bool)>) {
        self.textures.external_reverse = tex_id;
    }

    /// Explicitly opt in to synthetic demo CarPlay & Reverse textures for desktop preview/sim harnesses.
    #[cfg(any(test, feature = "preview"))]
    pub fn seed_demo_textures(&mut self, day_mode: bool) {
        let mut demo_cp = vec![0u8; (SCREEN_W * SCREEN_H * 4) as usize];
        super::fill_demo_carplay_rgba(&mut demo_cp, day_mode);
        self.upload_carplay_rgba(&demo_cp);

        let mut demo_rev = vec![0u8; (SCREEN_W * SCREEN_H * 4) as usize];
        super::fill_demo_reverse_rgba(&mut demo_rev, day_mode);
        self.upload_reverse_rgba(&demo_rev);
    }
}

fn upload_fullscreen_2d(
    gl: &Gl,
    tex: GLuint,
    storage: &mut TextureStorage,
    target_storage: TextureStorage,
    internal_fmt: GLint,
    fmt: GLenum,
    ptr: *const c_void,
) {
    unsafe {
        (gl.active_texture)(GL_TEXTURE0);
        (gl.bind_texture)(GL_TEXTURE_2D, tex);
        (gl.pixel_store_i)(GL_UNPACK_ALIGNMENT, 4);
        if *storage == target_storage {
            (gl.tex_sub_image_2d)(
                GL_TEXTURE_2D,
                0,
                0,
                0,
                SCREEN_W as GLsizei,
                SCREEN_H as GLsizei,
                fmt,
                GL_UNSIGNED_BYTE,
                ptr,
            );
        } else {
            (gl.tex_image_2d)(
                GL_TEXTURE_2D,
                0,
                internal_fmt,
                SCREEN_W as GLsizei,
                SCREEN_H as GLsizei,
                0,
                fmt,
                GL_UNSIGNED_BYTE,
                ptr,
            );
            *storage = target_storage;
        }
    }
}

fn reset_texture_to_black_1x1(gl: &Gl, tex: GLuint) {
    let black_px: [u8; 4] = [0, 0, 0, 255];
    unsafe {
        (gl.active_texture)(GL_TEXTURE0);
        (gl.bind_texture)(GL_TEXTURE_2D, tex);
        (gl.pixel_store_i)(GL_UNPACK_ALIGNMENT, 4);
        (gl.tex_image_2d)(
            GL_TEXTURE_2D,
            0,
            GL_RGBA as GLint,
            1,
            1,
            0,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            black_px.as_ptr() as *const c_void,
        );
    }
}
