//! Triple-buffered per-flush lazy-grow streaming VBO ring and BGRA upload format resolution.

use core::ffi::c_void;

use crate::renderer::gl::*;

/// Triple-buffered per-flush lazy-grow streaming VBO ring eliminates both `glBufferData(NULL)`
/// CMA/GEM VBO orphaning and Mesa `etnaviv` `valid_buffer_range` intra-frame BO aliasing stalls.
///
/// Every flush within a frame writes at offset `0` into its own dedicated VBO slot
/// `vbos[frame_slot][flush_idx]` that is 3 VSyncs (~50 ms) old and guaranteed GPU-idle.
pub(super) const VBO_RING_LEN: usize = 3;
pub(super) const MAX_FLUSHES_PER_FRAME: usize = 8;
pub(super) const INIT_PRIMARY_RIBBON_VBO_VERTS: usize = 8_192;
pub(super) const INIT_SECONDARY_RIBBON_VBO_VERTS: usize = 1_024;
pub(super) const INIT_PRIMARY_TEXT_VBO_VERTS: usize = 2_048;
pub(super) const INIT_SECONDARY_TEXT_VBO_VERTS: usize = 1_024;

pub(super) struct StreamingVboRing {
    vbos: [[GLuint; MAX_FLUSHES_PER_FRAME]; VBO_RING_LEN],
    caps: [[usize; MAX_FLUSHES_PER_FRAME]; VBO_RING_LEN],
    primary_init_verts: usize,
    secondary_init_verts: usize,
    max_verts: usize,
    slot: usize,
    flush_idx: usize,
    frame_verts: usize,
}

impl StreamingVboRing {
    pub(super) fn new(
        gl: &Gl,
        primary_init_verts: usize,
        secondary_init_verts: usize,
        max_verts: usize,
    ) -> Self {
        let mut flat = [0u32; VBO_RING_LEN * MAX_FLUSHES_PER_FRAME];
        unsafe {
            (gl.gen_buffers)(flat.len() as GLsizei, flat.as_mut_ptr());
        }
        let mut vbos = [[0u32; MAX_FLUSHES_PER_FRAME]; VBO_RING_LEN];
        for (f, row) in vbos.iter_mut().enumerate() {
            let base = f * MAX_FLUSHES_PER_FRAME;
            row.copy_from_slice(&flat[base..base + MAX_FLUSHES_PER_FRAME]);
        }
        Self {
            vbos,
            caps: [[0; MAX_FLUSHES_PER_FRAME]; VBO_RING_LEN],
            primary_init_verts: primary_init_verts.min(max_verts),
            secondary_init_verts: secondary_init_verts.min(max_verts),
            max_verts,
            slot: 0,
            flush_idx: 0,
            frame_verts: 0,
        }
    }

    #[inline]
    pub(super) fn begin_frame(&mut self) {
        self.slot = (self.slot + 1) % VBO_RING_LEN;
        self.flush_idx = 0;
        self.frame_verts = 0;
    }

    #[inline]
    pub(super) fn frame_verts(&self) -> usize {
        self.frame_verts
    }

    /// Reserve a dedicated per-flush VBO at offset `0` in the current frame's ring slot.
    /// Returns `(vbo, first_vert, count, grew)` where `grew` is `true` iff `glBufferData` ran.
    pub(super) fn reserve_slice(
        &mut self,
        gl: &Gl,
        count: usize,
        elem_bytes: usize,
    ) -> (GLuint, usize, usize, bool) {
        let remaining = self.max_verts.saturating_sub(self.frame_verts);
        let want = count.min(remaining);
        if want == 0 {
            return (0, 0, 0, false);
        }
        let slot = self.slot;
        let overflow = self.flush_idx >= MAX_FLUSHES_PER_FRAME;
        let fidx = self.flush_idx.min(MAX_FLUSHES_PER_FRAME - 1);
        let vbo = self.vbos[slot][fidx];
        let min_init = if fidx == 0 {
            self.primary_init_verts
        } else {
            self.secondary_init_verts
        };
        let mut grew = false;
        if overflow || want > self.caps[slot][fidx] {
            let new_cap = want
                .next_power_of_two()
                .max(min_init)
                .max(self.caps[slot][fidx])
                .min(self.max_verts);
            unsafe {
                (gl.bind_buffer)(GL_ARRAY_BUFFER, vbo);
                (gl.buffer_data)(
                    GL_ARRAY_BUFFER,
                    (new_cap * elem_bytes) as GLsizeiptr,
                    core::ptr::null(),
                    GL_STREAM_DRAW,
                );
            }
            self.caps[slot][fidx] = new_cap;
            grew = true;
        }
        let take = want.min(self.caps[slot][fidx]);
        self.flush_idx = self.flush_idx.saturating_add(1);
        self.frame_verts += take;
        (vbo, 0, take, grew)
    }

    /// Pre-allocate all triple-buffered VBOs for flush index `fidx` once during idle post-boot
    /// warmup so multi-flush transitions incur zero mid-animation `glBufferData` allocations.
    pub(super) fn prewarm_flush_slot(
        &mut self,
        gl: &Gl,
        fidx: usize,
        min_verts: usize,
        elem_bytes: usize,
    ) {
        if fidx >= MAX_FLUSHES_PER_FRAME {
            return;
        }
        let target_cap = min_verts.min(self.max_verts);
        let zero_vert = [0u8; 64];
        let touch_bytes = elem_bytes.min(zero_vert.len());
        for slot in 0..VBO_RING_LEN {
            if self.caps[slot][fidx] < target_cap {
                let vbo = self.vbos[slot][fidx];
                unsafe {
                    (gl.bind_buffer)(GL_ARRAY_BUFFER, vbo);
                    (gl.buffer_data)(
                        GL_ARRAY_BUFFER,
                        (target_cap * elem_bytes) as GLsizeiptr,
                        core::ptr::null(),
                        GL_STREAM_DRAW,
                    );
                    if touch_bytes > 0 {
                        (gl.buffer_sub_data)(
                            GL_ARRAY_BUFFER,
                            0,
                            touch_bytes as GLsizeiptr,
                            zero_vert.as_ptr() as *const c_void,
                        );
                    }
                }
                self.caps[slot][fidx] = target_cap;
            }
        }
    }

    pub(super) unsafe fn delete(&self, gl: &Gl) {
        for row in &self.vbos {
            unsafe {
                (gl.delete_buffers)(row.len() as GLsizei, row.as_ptr());
            }
        }
    }
}

/// Resolve `(internalformat, format)` for direct zero-swizzle `0xAARRGGBB` (`[B, G, R, A]`) uploads.
/// - GLES 2.0 (`GL_EXT_texture_format_BGRA8888`): `internalformat` MUST match `GL_BGRA_EXT`.
/// - Desktop OpenGL 2.1 (macOS CGL / GLX): `internalformat` MUST be `GL_RGBA`, `format = GL_BGRA_EXT`.
#[inline]
pub(super) fn bgra_upload_formats(is_gles: bool, has_bgra_ext: bool) -> Option<(GLint, GLenum)> {
    if !cfg!(target_endian = "little") || !has_bgra_ext {
        return None;
    }
    if is_gles {
        Some((GL_BGRA_EXT as GLint, GL_BGRA_EXT))
    } else {
        Some((GL_RGBA as GLint, GL_BGRA_EXT))
    }
}
