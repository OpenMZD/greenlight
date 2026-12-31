//! Deterministic headless GLES2/GL2.1 mock backend for KodoRenderer unit tests.

use core::ffi::{c_char, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use crate::renderer::gl::*;

pub static LOCK: Mutex<()> = Mutex::new(());
static NEXT_ID: AtomicU32 = AtomicU32::new(1);
static GL_MODE: AtomicUsize = AtomicUsize::new(0);

pub static BUFFER_DATA_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static BUFFER_DATA_BYTES: AtomicUsize = AtomicUsize::new(0);
pub static BUFFER_SUB_DATA_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static BUFFER_SUB_DATA_BYTES: AtomicUsize = AtomicUsize::new(0);
pub static DRAW_ARRAYS_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static DRAW_ELEMENTS_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static DEPTH_CLEAR_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static DEPTH_CLEAR_FBO0_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static CLEAR_DEPTHF_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static CLEAR_DEPTH_D_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static ELEMENT_BUFFER_DATA_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static DEPTH_TEST_ENABLED: AtomicUsize = AtomicUsize::new(0);
pub static CULL_FACE_ENABLED: AtomicUsize = AtomicUsize::new(0);
pub static BLEND_ENABLED: AtomicUsize = AtomicUsize::new(0);
pub static SCISSOR_TEST_ENABLED: AtomicUsize = AtomicUsize::new(0);
pub static FLUSH_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static BOUND_ELEMENT_VBO: AtomicU32 = AtomicU32::new(0);
pub static LAST_RBO_INTERNAL_FMT: AtomicUsize = AtomicUsize::new(0);
pub static LAST_RBO_W: AtomicUsize = AtomicUsize::new(0);
pub static LAST_RBO_H: AtomicUsize = AtomicUsize::new(0);
pub static LAST_DEPTH_ATTACH_RBO: AtomicU32 = AtomicU32::new(0);
pub static LAST_VIEWPORT_W: AtomicUsize = AtomicUsize::new(0);
pub static LAST_VIEWPORT_H: AtomicUsize = AtomicUsize::new(0);
/// Fault injection for `glCheckFramebufferStatus`: 0 = complete, 1 = fail BGRA-attached FBO,
/// 2 = fail all depth-attached FBOs, 3 = fail depth-attached FBO when RBO height == 512
/// (models partial SSAA pool allocation where `wide` 768x256 succeeds and `compact` 512x512 fails).
pub static FORCE_INCOMPLETE_DEPTH_FBO: AtomicUsize = AtomicUsize::new(0);
/// Fault injection for `glCheckFramebufferStatus` on default/fallback targets:
/// `0` = normal, `1` = FBO 0 returns `GL_FRAMEBUFFER_UNDEFINED` (0x8219),
/// `2` = FBO 0 returns `GL_FRAMEBUFFER_UNDEFINED` AND non-zero FBOs return
/// `GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT` (0x8CD6).
pub static FORCE_INCOMPLETE_FBO0: AtomicUsize = AtomicUsize::new(0);
/// Fault injection for `GL_MAX_TEXTURE_SIZE` / `GL_MAX_RENDERBUFFER_SIZE` (`0` = default 8192).
pub static FORCE_MAX_SURFACE_DIM: AtomicUsize = AtomicUsize::new(0);
/// Fault injection for `glGetError` (`0` = `GL_NO_ERROR`; when non-zero, returned `FORCE_GL_ERROR_COUNT`
/// times, defaulting to 1 when count is 0, while a depth-attached FBO is active).
pub static FORCE_GL_ERROR_ONCE: AtomicU32 = AtomicU32::new(0);
pub static FORCE_GL_ERROR_COUNT: AtomicUsize = AtomicUsize::new(0);
/// Fault injection causing `CAR_SSAA_BLIT_VERT` (`u_ndcRect`) shader compilation to fail.
pub static FORCE_SSAA_BLIT_COMPILE_FAIL: AtomicUsize = AtomicUsize::new(0);
static FAILED_SHADER_ID: AtomicU32 = AtomicU32::new(0);
pub static LAST_TEX_MIN_FILTER: AtomicUsize = AtomicUsize::new(0);
pub static LAST_TEX_MAG_FILTER: AtomicUsize = AtomicUsize::new(0);
pub static LAST_TEX_WRAP_S: AtomicUsize = AtomicUsize::new(0);
pub static LAST_TEX_WRAP_T: AtomicUsize = AtomicUsize::new(0);
pub static TEX_IMAGE_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static TEX_SUB_IMAGE_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static LAST_TEX_INTERNAL_FMT: AtomicUsize = AtomicUsize::new(0);
pub static LAST_TEX_FMT: AtomicUsize = AtomicUsize::new(0);
pub static LAST_TEX_TYPE: AtomicUsize = AtomicUsize::new(0);
pub static LAST_TEX_W: AtomicUsize = AtomicUsize::new(0);
pub static LAST_TEX_H: AtomicUsize = AtomicUsize::new(0);
pub static LAST_UPLOAD_TEX_ID: AtomicU32 = AtomicU32::new(0);
pub static LAST_UNPACK_ALIGN: AtomicUsize = AtomicUsize::new(0);

static BOUND_ARRAY_VBO: AtomicU32 = AtomicU32::new(0);
static BOUND_FBO: AtomicU32 = AtomicU32::new(0);
static BOUND_RBO: AtomicU32 = AtomicU32::new(0);
static CURRENT_PROG: AtomicU32 = AtomicU32::new(0);
static ENABLED_VAA_MASK: AtomicU32 = AtomicU32::new(0);
static COLOR_MASK_R: AtomicU32 = AtomicU32::new(1);
static DEPTH_MASK_ON: AtomicU32 = AtomicU32::new(1);
static DEPTH_FUNC_CUR: AtomicU32 = AtomicU32::new(GL_LESS);
static BLEND_SRC_CUR: AtomicU32 = AtomicU32::new(GL_ONE);
static BLEND_DST_CUR: AtomicU32 = AtomicU32::new(GL_ONE_MINUS_SRC_ALPHA);
static FBO_HAS_DEPTH_ATTACH: AtomicU32 = AtomicU32::new(0);
static ACTIVE_TEX_UNIT: AtomicU32 = AtomicU32::new(0);
static BOUND_TEX_2D: [AtomicU32; 4] = [
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
];
pub static SUB_DATA_LOG: Mutex<Vec<(GLuint, GLintptr)>> = Mutex::new(Vec::new());
pub const CAP_DEPTH_TEST: u8 = 1 << 0;
pub const CAP_CULL_FACE: u8 = 1 << 1;
pub const CAP_BLEND: u8 = 1 << 2;
pub const CAP_SCISSOR_TEST: u8 = 1 << 3;

/// Captured `glDrawArrays` call state for SSAA downsample blit verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrawArraysCall {
    pub fbo: GLuint,
    pub prog: GLuint,
    pub tex0: GLuint,
    pub vaa_mask: u32,
    pub cap_mask: u8,
    pub blend_src: GLenum,
    pub blend_dst: GLenum,
    pub vp_w: usize,
    pub vp_h: usize,
    pub count: GLsizei,
}

impl DrawArraysCall {
    pub const fn depth_test(self) -> bool {
        (self.cap_mask & CAP_DEPTH_TEST) != 0
    }

    pub const fn cull_face(self) -> bool {
        (self.cap_mask & CAP_CULL_FACE) != 0
    }

    pub const fn blend(self) -> bool {
        (self.cap_mask & CAP_BLEND) != 0
    }

    pub const fn scissor_test(self) -> bool {
        (self.cap_mask & CAP_SCISSOR_TEST) != 0
    }
}

/// Captured `glDrawElements` call state for pass-A / pass-B / predraw verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrawElementsCall {
    pub fbo: GLuint,
    pub prog: GLuint,
    pub vaa_mask: u32,
    pub color_mask_r: bool,
    pub depth_mask: bool,
    pub cap_mask: u8,
    pub depth_func: GLenum,
    pub blend_src: GLenum,
    pub blend_dst: GLenum,
    pub count: GLsizei,
}

impl DrawElementsCall {
    pub const fn depth_test(self) -> bool {
        (self.cap_mask & CAP_DEPTH_TEST) != 0
    }

    pub const fn cull_face(self) -> bool {
        (self.cap_mask & CAP_CULL_FACE) != 0
    }

    pub const fn blend(self) -> bool {
        (self.cap_mask & CAP_BLEND) != 0
    }
}

/// Captured `glClear` call state for SSAA transparent clear verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClearCall {
    pub fbo: GLuint,
    pub mask: GLbitfield,
    pub rgba_bits: [u32; 4],
    pub scissor_test: bool,
}

pub static DRAW_ARRAYS_LOG: Mutex<Vec<DrawArraysCall>> = Mutex::new(Vec::new());
pub static DRAW_ELEMENTS_LOG: Mutex<Vec<DrawElementsCall>> = Mutex::new(Vec::new());
pub static CLEAR_LOG: Mutex<Vec<ClearCall>> = Mutex::new(Vec::new());
static LAST_CLEAR_RGBA_BITS: [AtomicU32; 4] = [
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
];
pub static DELETED_PROGRAMS: Mutex<Vec<GLuint>> = Mutex::new(Vec::new());
pub static DELETED_FRAMEBUFFERS: Mutex<Vec<GLuint>> = Mutex::new(Vec::new());
pub static DELETED_RENDERBUFFERS: Mutex<Vec<GLuint>> = Mutex::new(Vec::new());
pub static DELETED_TEXTURES: Mutex<Vec<GLuint>> = Mutex::new(Vec::new());

pub fn current_bound_fbo() -> GLuint {
    BOUND_FBO.load(Ordering::SeqCst)
}

pub fn current_prog() -> GLuint {
    CURRENT_PROG.load(Ordering::SeqCst)
}

pub fn current_array_vbo() -> GLuint {
    BOUND_ARRAY_VBO.load(Ordering::SeqCst)
}

pub fn current_active_tex_unit() -> u32 {
    ACTIVE_TEX_UNIT.load(Ordering::SeqCst)
}

pub fn take_draw_arrays_log() -> Vec<DrawArraysCall> {
    let mut log = DRAW_ARRAYS_LOG.lock().unwrap_or_else(|e| e.into_inner());
    core::mem::take(&mut *log)
}

pub fn take_clear_log() -> Vec<ClearCall> {
    let mut log = CLEAR_LOG.lock().unwrap_or_else(|e| e.into_inner());
    core::mem::take(&mut *log)
}

pub fn current_vaa_mask() -> u32 {
    ENABLED_VAA_MASK.load(Ordering::SeqCst)
}

pub fn current_color_mask_r() -> bool {
    COLOR_MASK_R.load(Ordering::SeqCst) != 0
}

pub fn current_depth_mask() -> bool {
    DEPTH_MASK_ON.load(Ordering::SeqCst) != 0
}

pub fn current_depth_func() -> GLenum {
    DEPTH_FUNC_CUR.load(Ordering::SeqCst)
}

pub fn current_blend_func() -> (GLenum, GLenum) {
    (
        BLEND_SRC_CUR.load(Ordering::SeqCst),
        BLEND_DST_CUR.load(Ordering::SeqCst),
    )
}

pub fn take_deleted_framebuffers() -> Vec<GLuint> {
    let mut log = DELETED_FRAMEBUFFERS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    core::mem::take(&mut *log)
}

pub fn take_deleted_renderbuffers() -> Vec<GLuint> {
    let mut log = DELETED_RENDERBUFFERS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    core::mem::take(&mut *log)
}

pub fn take_deleted_textures() -> Vec<GLuint> {
    let mut log = DELETED_TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
    core::mem::take(&mut *log)
}

pub fn bound_tex_2d(unit: usize) -> GLuint {
    BOUND_TEX_2D[unit].load(Ordering::SeqCst)
}

pub fn take_sub_data_log() -> Vec<(GLuint, GLintptr)> {
    let mut log = SUB_DATA_LOG.lock().unwrap_or_else(|e| e.into_inner());
    core::mem::take(&mut *log)
}

pub fn take_draw_elements_log() -> Vec<DrawElementsCall> {
    let mut log = DRAW_ELEMENTS_LOG.lock().unwrap_or_else(|e| e.into_inner());
    core::mem::take(&mut *log)
}

pub fn take_deleted_programs() -> Vec<GLuint> {
    let mut log = DELETED_PROGRAMS.lock().unwrap_or_else(|e| e.into_inner());
    core::mem::take(&mut *log)
}

pub const MODE_GLES2_GC2000: usize = 0;
pub const MODE_DESKTOP_GL21: usize = 1;
pub const MODE_GLES2_NO_BGRA: usize = 2;

pub fn reset_counters() {
    BUFFER_DATA_CALLS.store(0, Ordering::SeqCst);
    BUFFER_DATA_BYTES.store(0, Ordering::SeqCst);
    BUFFER_SUB_DATA_CALLS.store(0, Ordering::SeqCst);
    BUFFER_SUB_DATA_BYTES.store(0, Ordering::SeqCst);
    DRAW_ARRAYS_CALLS.store(0, Ordering::SeqCst);
    DRAW_ELEMENTS_CALLS.store(0, Ordering::SeqCst);
    DEPTH_CLEAR_CALLS.store(0, Ordering::SeqCst);
    DEPTH_CLEAR_FBO0_CALLS.store(0, Ordering::SeqCst);
    CLEAR_DEPTHF_CALLS.store(0, Ordering::SeqCst);
    CLEAR_DEPTH_D_CALLS.store(0, Ordering::SeqCst);
    ELEMENT_BUFFER_DATA_CALLS.store(0, Ordering::SeqCst);
    DEPTH_TEST_ENABLED.store(0, Ordering::SeqCst);
    CULL_FACE_ENABLED.store(0, Ordering::SeqCst);
    BLEND_ENABLED.store(0, Ordering::SeqCst);
    SCISSOR_TEST_ENABLED.store(0, Ordering::SeqCst);
    FLUSH_CALLS.store(0, Ordering::SeqCst);
    BOUND_ELEMENT_VBO.store(0, Ordering::SeqCst);
    LAST_RBO_INTERNAL_FMT.store(0, Ordering::SeqCst);
    LAST_RBO_W.store(0, Ordering::SeqCst);
    LAST_RBO_H.store(0, Ordering::SeqCst);
    LAST_DEPTH_ATTACH_RBO.store(0, Ordering::SeqCst);
    LAST_VIEWPORT_W.store(0, Ordering::SeqCst);
    LAST_VIEWPORT_H.store(0, Ordering::SeqCst);
    FORCE_INCOMPLETE_DEPTH_FBO.store(0, Ordering::SeqCst);
    FORCE_INCOMPLETE_FBO0.store(0, Ordering::SeqCst);
    FORCE_MAX_SURFACE_DIM.store(0, Ordering::SeqCst);
    FORCE_GL_ERROR_ONCE.store(0, Ordering::SeqCst);
    FORCE_GL_ERROR_COUNT.store(0, Ordering::SeqCst);
    FORCE_SSAA_BLIT_COMPILE_FAIL.store(0, Ordering::SeqCst);
    FAILED_SHADER_ID.store(0, Ordering::SeqCst);
    LAST_TEX_MIN_FILTER.store(0, Ordering::SeqCst);
    LAST_TEX_MAG_FILTER.store(0, Ordering::SeqCst);
    LAST_TEX_WRAP_S.store(0, Ordering::SeqCst);
    LAST_TEX_WRAP_T.store(0, Ordering::SeqCst);
    TEX_IMAGE_CALLS.store(0, Ordering::SeqCst);
    TEX_SUB_IMAGE_CALLS.store(0, Ordering::SeqCst);
    LAST_TEX_INTERNAL_FMT.store(0, Ordering::SeqCst);
    LAST_TEX_FMT.store(0, Ordering::SeqCst);
    LAST_TEX_TYPE.store(0, Ordering::SeqCst);
    LAST_TEX_W.store(0, Ordering::SeqCst);
    LAST_TEX_H.store(0, Ordering::SeqCst);
    LAST_UPLOAD_TEX_ID.store(0, Ordering::SeqCst);
    LAST_UNPACK_ALIGN.store(0, Ordering::SeqCst);
    SUB_DATA_LOG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    DRAW_ARRAYS_LOG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    DRAW_ELEMENTS_LOG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    CLEAR_LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();
    for c in &LAST_CLEAR_RGBA_BITS {
        c.store(0, Ordering::SeqCst);
    }
    DELETED_PROGRAMS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    DELETED_FRAMEBUFFERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    DELETED_RENDERBUFFERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    DELETED_TEXTURES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    BOUND_FBO.store(0, Ordering::SeqCst);
    BOUND_RBO.store(0, Ordering::SeqCst);
    CURRENT_PROG.store(0, Ordering::SeqCst);
    ENABLED_VAA_MASK.store(0, Ordering::SeqCst);
    COLOR_MASK_R.store(1, Ordering::SeqCst);
    DEPTH_MASK_ON.store(1, Ordering::SeqCst);
    DEPTH_FUNC_CUR.store(GL_LESS, Ordering::SeqCst);
    BLEND_SRC_CUR.store(GL_ONE, Ordering::SeqCst);
    BLEND_DST_CUR.store(GL_ONE_MINUS_SRC_ALPHA, Ordering::SeqCst);
    FBO_HAS_DEPTH_ATTACH.store(0, Ordering::SeqCst);
}

fn alloc_id() -> GLuint {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

unsafe extern "C" fn mock_active_texture(tex: GLenum) {
    let unit = tex.saturating_sub(GL_TEXTURE0);
    ACTIVE_TEX_UNIT.store(unit, Ordering::SeqCst);
}
unsafe extern "C" fn mock_attach_shader(_: GLuint, _: GLuint) {}
unsafe extern "C" fn mock_bind_attrib_location(_: GLuint, _: GLuint, _: *const GLchar) {}
unsafe extern "C" fn mock_bind_buffer(target: GLenum, vbo: GLuint) {
    if target == GL_ARRAY_BUFFER {
        BOUND_ARRAY_VBO.store(vbo, Ordering::SeqCst);
    } else if target == GL_ELEMENT_ARRAY_BUFFER {
        BOUND_ELEMENT_VBO.store(vbo, Ordering::SeqCst);
    }
}
unsafe extern "C" fn mock_bind_framebuffer(_: GLenum, fbo: GLuint) {
    BOUND_FBO.store(fbo, Ordering::SeqCst);
    if fbo == 0 {
        FBO_HAS_DEPTH_ATTACH.store(0, Ordering::SeqCst);
    }
}
unsafe extern "C" fn mock_bind_renderbuffer(_: GLenum, rbo: GLuint) {
    BOUND_RBO.store(rbo, Ordering::SeqCst);
}
unsafe extern "C" fn mock_bind_texture(target: GLenum, tex: GLuint) {
    if target == GL_TEXTURE_2D {
        let unit = ACTIVE_TEX_UNIT.load(Ordering::SeqCst) as usize;
        if unit < BOUND_TEX_2D.len() {
            BOUND_TEX_2D[unit].store(tex, Ordering::SeqCst);
        }
    }
}
unsafe extern "C" fn mock_blend_func(sfactor: GLenum, dfactor: GLenum) {
    BLEND_SRC_CUR.store(sfactor, Ordering::SeqCst);
    BLEND_DST_CUR.store(dfactor, Ordering::SeqCst);
}
unsafe extern "C" fn mock_buffer_data(
    target: GLenum,
    size: GLsizeiptr,
    _: *const c_void,
    _: GLenum,
) {
    BUFFER_DATA_CALLS.fetch_add(1, Ordering::SeqCst);
    if target == GL_ELEMENT_ARRAY_BUFFER {
        ELEMENT_BUFFER_DATA_CALLS.fetch_add(1, Ordering::SeqCst);
    }
    if size > 0 {
        BUFFER_DATA_BYTES.fetch_add(size as usize, Ordering::SeqCst);
    }
}
unsafe extern "C" fn mock_buffer_sub_data(
    _: GLenum,
    offset: GLintptr,
    size: GLsizeiptr,
    _: *const c_void,
) {
    BUFFER_SUB_DATA_CALLS.fetch_add(1, Ordering::SeqCst);
    if size > 0 {
        BUFFER_SUB_DATA_BYTES.fetch_add(size as usize, Ordering::SeqCst);
    }
    let vbo = BOUND_ARRAY_VBO.load(Ordering::SeqCst);
    SUB_DATA_LOG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((vbo, offset));
}
unsafe extern "C" fn mock_check_framebuffer_status(_: GLenum) -> GLenum {
    let fbo0_mode = FORCE_INCOMPLETE_FBO0.load(Ordering::SeqCst);
    let bound = BOUND_FBO.load(Ordering::SeqCst);
    if fbo0_mode != 0 {
        if bound == 0 {
            return 0x8219; // GL_FRAMEBUFFER_UNDEFINED
        }
        if fbo0_mode >= 2 {
            return 0x8CD6; // GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT
        }
    }
    let mode = FORCE_INCOMPLETE_DEPTH_FBO.load(Ordering::SeqCst);
    let has_depth = FBO_HAS_DEPTH_ATTACH.load(Ordering::SeqCst) != 0;
    if has_depth {
        if mode == 2 {
            return 0x8CD6; // GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT
        }
        if mode == 3 && LAST_RBO_H.load(Ordering::SeqCst) == 512 {
            return 0x8CD6; // GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT (compact bucket only)
        }
        if mode == 1 && LAST_TEX_FMT.load(Ordering::SeqCst) == GL_BGRA_EXT as usize {
            return 0x8CD6;
        }
    }
    GL_FRAMEBUFFER_COMPLETE
}
unsafe extern "C" fn mock_clear(mask: GLbitfield) {
    let fbo = BOUND_FBO.load(Ordering::SeqCst);
    let rgba = [
        LAST_CLEAR_RGBA_BITS[0].load(Ordering::SeqCst),
        LAST_CLEAR_RGBA_BITS[1].load(Ordering::SeqCst),
        LAST_CLEAR_RGBA_BITS[2].load(Ordering::SeqCst),
        LAST_CLEAR_RGBA_BITS[3].load(Ordering::SeqCst),
    ];
    CLEAR_LOG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(ClearCall {
            fbo,
            mask,
            rgba_bits: rgba,
            scissor_test: SCISSOR_TEST_ENABLED.load(Ordering::SeqCst) != 0,
        });
    if (mask & GL_DEPTH_BUFFER_BIT) != 0 {
        DEPTH_CLEAR_CALLS.fetch_add(1, Ordering::SeqCst);
        if fbo == 0 {
            DEPTH_CLEAR_FBO0_CALLS.fetch_add(1, Ordering::SeqCst);
        }
    }
}
unsafe extern "C" fn mock_clear_color(r: GLfloat, g: GLfloat, b: GLfloat, a: GLfloat) {
    LAST_CLEAR_RGBA_BITS[0].store(r.to_bits(), Ordering::SeqCst);
    LAST_CLEAR_RGBA_BITS[1].store(g.to_bits(), Ordering::SeqCst);
    LAST_CLEAR_RGBA_BITS[2].store(b.to_bits(), Ordering::SeqCst);
    LAST_CLEAR_RGBA_BITS[3].store(a.to_bits(), Ordering::SeqCst);
}
unsafe extern "C" fn mock_clear_depthf(_: GLfloat) {
    CLEAR_DEPTHF_CALLS.fetch_add(1, Ordering::SeqCst);
}
unsafe extern "C" fn mock_clear_depth_d(_: f64) {
    CLEAR_DEPTH_D_CALLS.fetch_add(1, Ordering::SeqCst);
}
unsafe extern "C" fn mock_color_mask(r: GLboolean, _: GLboolean, _: GLboolean, _: GLboolean) {
    COLOR_MASK_R.store(u32::from(r != 0), Ordering::SeqCst);
}
unsafe extern "C" fn mock_compile_shader(_: GLuint) {}
unsafe extern "C" fn mock_create_program() -> GLuint {
    alloc_id()
}
unsafe extern "C" fn mock_create_shader(_: GLenum) -> GLuint {
    alloc_id()
}
unsafe extern "C" fn mock_cull_face(_: GLenum) {}
unsafe extern "C" fn mock_delete_handles(_: GLsizei, _: *const GLuint) {}
unsafe extern "C" fn mock_delete_framebuffers(n: GLsizei, ids: *const GLuint) {
    let mut log = DELETED_FRAMEBUFFERS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for i in 0..(n.max(0) as usize) {
        log.push(unsafe { *ids.add(i) });
    }
}
unsafe extern "C" fn mock_delete_renderbuffers(n: GLsizei, ids: *const GLuint) {
    let mut log = DELETED_RENDERBUFFERS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for i in 0..(n.max(0) as usize) {
        log.push(unsafe { *ids.add(i) });
    }
}
unsafe extern "C" fn mock_delete_textures(n: GLsizei, ids: *const GLuint) {
    let mut log = DELETED_TEXTURES.lock().unwrap_or_else(|e| e.into_inner());
    for i in 0..(n.max(0) as usize) {
        log.push(unsafe { *ids.add(i) });
    }
}
unsafe extern "C" fn mock_delete_handle(_: GLuint) {}
unsafe extern "C" fn mock_delete_program(prog: GLuint) {
    DELETED_PROGRAMS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(prog);
}
unsafe extern "C" fn mock_depth_func(func: GLenum) {
    DEPTH_FUNC_CUR.store(func, Ordering::SeqCst);
}
unsafe extern "C" fn mock_depth_mask(flag: GLboolean) {
    DEPTH_MASK_ON.store(u32::from(flag != 0), Ordering::SeqCst);
}
unsafe extern "C" fn mock_disable(cap: GLenum) {
    if cap == GL_DEPTH_TEST {
        DEPTH_TEST_ENABLED.store(0, Ordering::SeqCst);
    } else if cap == GL_CULL_FACE {
        CULL_FACE_ENABLED.store(0, Ordering::SeqCst);
    } else if cap == GL_BLEND {
        BLEND_ENABLED.store(0, Ordering::SeqCst);
    } else if cap == GL_SCISSOR_TEST {
        SCISSOR_TEST_ENABLED.store(0, Ordering::SeqCst);
    }
}
unsafe extern "C" fn mock_disable_vaa(idx: GLuint) {
    if idx < 32 {
        ENABLED_VAA_MASK.fetch_and(!(1u32 << idx), Ordering::SeqCst);
    }
}
unsafe extern "C" fn mock_draw_arrays(_: GLenum, _: GLint, count: GLsizei) {
    DRAW_ARRAYS_CALLS.fetch_add(1, Ordering::SeqCst);
    let mut cap_mask = 0u8;
    if DEPTH_TEST_ENABLED.load(Ordering::SeqCst) != 0 {
        cap_mask |= CAP_DEPTH_TEST;
    }
    if CULL_FACE_ENABLED.load(Ordering::SeqCst) != 0 {
        cap_mask |= CAP_CULL_FACE;
    }
    if BLEND_ENABLED.load(Ordering::SeqCst) != 0 {
        cap_mask |= CAP_BLEND;
    }
    if SCISSOR_TEST_ENABLED.load(Ordering::SeqCst) != 0 {
        cap_mask |= CAP_SCISSOR_TEST;
    }
    DRAW_ARRAYS_LOG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(DrawArraysCall {
            fbo: BOUND_FBO.load(Ordering::SeqCst),
            prog: CURRENT_PROG.load(Ordering::SeqCst),
            tex0: BOUND_TEX_2D[0].load(Ordering::SeqCst),
            vaa_mask: ENABLED_VAA_MASK.load(Ordering::SeqCst),
            cap_mask,
            blend_src: BLEND_SRC_CUR.load(Ordering::SeqCst),
            blend_dst: BLEND_DST_CUR.load(Ordering::SeqCst),
            vp_w: LAST_VIEWPORT_W.load(Ordering::SeqCst),
            vp_h: LAST_VIEWPORT_H.load(Ordering::SeqCst),
            count,
        });
}
unsafe extern "C" fn mock_draw_elements(_: GLenum, count: GLsizei, _: GLenum, _: *const c_void) {
    DRAW_ELEMENTS_CALLS.fetch_add(1, Ordering::SeqCst);
    let mut cap_mask = 0u8;
    if DEPTH_TEST_ENABLED.load(Ordering::SeqCst) != 0 {
        cap_mask |= CAP_DEPTH_TEST;
    }
    if CULL_FACE_ENABLED.load(Ordering::SeqCst) != 0 {
        cap_mask |= CAP_CULL_FACE;
    }
    if BLEND_ENABLED.load(Ordering::SeqCst) != 0 {
        cap_mask |= CAP_BLEND;
    }
    DRAW_ELEMENTS_LOG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(DrawElementsCall {
            fbo: BOUND_FBO.load(Ordering::SeqCst),
            prog: CURRENT_PROG.load(Ordering::SeqCst),
            vaa_mask: ENABLED_VAA_MASK.load(Ordering::SeqCst),
            color_mask_r: COLOR_MASK_R.load(Ordering::SeqCst) != 0,
            depth_mask: DEPTH_MASK_ON.load(Ordering::SeqCst) != 0,
            cap_mask,
            depth_func: DEPTH_FUNC_CUR.load(Ordering::SeqCst),
            blend_src: BLEND_SRC_CUR.load(Ordering::SeqCst),
            blend_dst: BLEND_DST_CUR.load(Ordering::SeqCst),
            count,
        });
}
unsafe extern "C" fn mock_enable(cap: GLenum) {
    if cap == GL_DEPTH_TEST {
        DEPTH_TEST_ENABLED.store(1, Ordering::SeqCst);
    } else if cap == GL_CULL_FACE {
        CULL_FACE_ENABLED.store(1, Ordering::SeqCst);
    } else if cap == GL_BLEND {
        BLEND_ENABLED.store(1, Ordering::SeqCst);
    } else if cap == GL_SCISSOR_TEST {
        SCISSOR_TEST_ENABLED.store(1, Ordering::SeqCst);
    }
}
unsafe extern "C" fn mock_enable_vaa(idx: GLuint) {
    if idx < 32 {
        ENABLED_VAA_MASK.fetch_or(1u32 << idx, Ordering::SeqCst);
    }
}
unsafe extern "C" fn mock_finish() {}
unsafe extern "C" fn mock_flush() {
    FLUSH_CALLS.fetch_add(1, Ordering::SeqCst);
}
unsafe extern "C" fn mock_fb_rbo(_: GLenum, attachment: GLenum, _: GLenum, renderbuffer: GLuint) {
    if attachment == GL_DEPTH_ATTACHMENT {
        LAST_DEPTH_ATTACH_RBO.store(renderbuffer, Ordering::SeqCst);
        FBO_HAS_DEPTH_ATTACH.store(u32::from(renderbuffer != 0), Ordering::SeqCst);
    }
}
unsafe extern "C" fn mock_fb_tex_2d(_: GLenum, _: GLenum, _: GLenum, _: GLuint, _: GLint) {}
unsafe extern "C" fn mock_front_face(_: GLenum) {}
unsafe extern "C" fn mock_gen_handles(n: GLsizei, out: *mut GLuint) {
    for i in 0..(n.max(0) as usize) {
        unsafe {
            *out.add(i) = alloc_id();
        }
    }
}
unsafe extern "C" fn mock_get_attrib_location(_: GLuint, _: *const GLchar) -> GLint {
    0
}
unsafe extern "C" fn mock_get_error() -> GLenum {
    let err = FORCE_GL_ERROR_ONCE.load(Ordering::SeqCst);
    if err != 0 && FBO_HAS_DEPTH_ATTACH.load(Ordering::SeqCst) != 0 {
        let rem = FORCE_GL_ERROR_COUNT.load(Ordering::SeqCst);
        if rem > 1 {
            FORCE_GL_ERROR_COUNT.store(rem - 1, Ordering::SeqCst);
            return err;
        }
        FORCE_GL_ERROR_COUNT.store(0, Ordering::SeqCst);
        return FORCE_GL_ERROR_ONCE.swap(0, Ordering::SeqCst);
    }
    0
}
unsafe extern "C" fn mock_get_integer_v(pname: GLenum, out: *mut GLint) {
    const GL_MAX_TEXTURE_SIZE: GLenum = 0x0D33;
    const GL_MAX_RENDERBUFFER_SIZE: GLenum = 0x84E8;
    let val = if pname == GL_MAX_TEXTURE_SIZE || pname == GL_MAX_RENDERBUFFER_SIZE {
        let forced = FORCE_MAX_SURFACE_DIM.load(Ordering::SeqCst);
        if forced > 0 { forced as GLint } else { 8192 }
    } else {
        0
    };
    unsafe {
        *out = val;
    }
}
unsafe extern "C" fn mock_get_info_log(_: GLuint, _: GLsizei, len: *mut GLsizei, _: *mut GLchar) {
    if !len.is_null() {
        unsafe {
            *len = 0;
        }
    }
}
unsafe extern "C" fn mock_get_iv(id: GLuint, pname: GLenum, out: *mut GLint) {
    let val = if pname == GL_COMPILE_STATUS {
        let failed = FAILED_SHADER_ID.load(Ordering::SeqCst);
        i32::from(failed == 0 || id != failed)
    } else if pname == GL_LINK_STATUS {
        1
    } else {
        0
    };
    unsafe {
        *out = val;
    }
}
unsafe extern "C" fn mock_get_string(name: GLenum) -> *const u8 {
    let mode = GL_MODE.load(Ordering::SeqCst);
    match (name, mode) {
        (GL_VERSION, MODE_DESKTOP_GL21) => c"2.1 Metal - 88".as_ptr().cast::<u8>(),
        (GL_VERSION, _) => c"OpenGL ES 2.0 Mesa 24.0.9".as_ptr().cast::<u8>(),
        (GL_RENDERER, MODE_DESKTOP_GL21) => c"Apple M2".as_ptr().cast::<u8>(),
        (GL_RENDERER, _) => c"Vivante GC2000 rev 5108".as_ptr().cast::<u8>(),
        (GL_EXTENSIONS, MODE_GLES2_GC2000) => {
            c"GL_OES_EGL_image_external GL_EXT_texture_format_BGRA8888"
                .as_ptr()
                .cast::<u8>()
        }
        (GL_EXTENSIONS, MODE_GLES2_NO_BGRA) => c"GL_OES_EGL_image_external".as_ptr().cast::<u8>(),
        _ => c"".as_ptr().cast::<u8>(),
    }
}

pub static URIPPLE_1F_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static URIPPLE_4F_CALLS: AtomicUsize = AtomicUsize::new(0);
const LOC_URIPPLE: GLint = 11;
const LOC_UDEINT: GLint = 12;
pub static LAST_DEINT_4F: std::sync::Mutex<[f32; 4]> = std::sync::Mutex::new([-1.0; 4]);
pub static DEINT_4F_CALLS: AtomicUsize = AtomicUsize::new(0);

pub fn reset_last_deint_4f() {
    *LAST_DEINT_4F.lock().unwrap_or_else(|e| e.into_inner()) = [-1.0; 4];
    DEINT_4F_CALLS.store(0, Ordering::SeqCst);
}

pub fn last_deint_4f() -> [f32; 4] {
    *LAST_DEINT_4F.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn deint_4f_calls() -> usize {
    DEINT_4F_CALLS.load(Ordering::SeqCst)
}

unsafe extern "C" fn mock_get_uniform_location(_: GLuint, name: *const GLchar) -> GLint {
    if !name.is_null() {
        let s = unsafe { std::ffi::CStr::from_ptr(name) }.to_bytes();
        if s == b"uRipple" {
            return LOC_URIPPLE;
        }
        if s == b"uDeint" {
            return LOC_UDEINT;
        }
    }
    0
}
unsafe extern "C" fn mock_link_program(_: GLuint) {}
unsafe extern "C" fn mock_pixel_store_i(pname: GLenum, param: GLint) {
    if pname == GL_UNPACK_ALIGNMENT {
        LAST_UNPACK_ALIGN.store(param.max(0) as usize, Ordering::SeqCst);
    }
}
unsafe extern "C" fn mock_read_pixels(
    _: GLint,
    _: GLint,
    _: GLsizei,
    _: GLsizei,
    _: GLenum,
    _: GLenum,
    _: *mut c_void,
) {
}

pub static SCISSOR_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static LAST_SCISSOR_X: AtomicUsize = AtomicUsize::new(0);
pub static LAST_SCISSOR_W: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn mock_scissor(x: GLint, _y: GLint, width: GLsizei, _height: GLsizei) {
    SCISSOR_CALLS.fetch_add(1, Ordering::SeqCst);
    LAST_SCISSOR_X.store(x.max(0) as usize, Ordering::SeqCst);
    LAST_SCISSOR_W.store(width.max(0) as usize, Ordering::SeqCst);
}
unsafe extern "C" fn mock_shader_source(
    sh: GLuint,
    count: GLsizei,
    strings: *const *const c_char,
    lengths: *const GLint,
) {
    if FORCE_SSAA_BLIT_COMPILE_FAIL.load(Ordering::SeqCst) != 0
        && count >= 1
        && !strings.is_null()
        && !lengths.is_null()
    {
        let ptr = unsafe { *strings };
        let len = unsafe { *lengths };
        if !ptr.is_null() && len > 0 {
            let bytes = unsafe { core::slice::from_raw_parts(ptr.cast::<u8>(), len as usize) };
            if bytes.windows(9).any(|w| w == b"u_ndcRect") {
                FAILED_SHADER_ID.store(sh, Ordering::SeqCst);
            }
        }
    }
}
unsafe extern "C" fn mock_tex_image_2d(
    _: GLenum,
    _: GLint,
    internalformat: GLint,
    width: GLsizei,
    height: GLsizei,
    _: GLint,
    format: GLenum,
    ty: GLenum,
    _: *const c_void,
) {
    TEX_IMAGE_CALLS.fetch_add(1, Ordering::SeqCst);
    LAST_TEX_INTERNAL_FMT.store(internalformat as usize, Ordering::SeqCst);
    LAST_TEX_FMT.store(format as usize, Ordering::SeqCst);
    LAST_TEX_TYPE.store(ty as usize, Ordering::SeqCst);
    LAST_TEX_W.store(width.max(0) as usize, Ordering::SeqCst);
    LAST_TEX_H.store(height.max(0) as usize, Ordering::SeqCst);
    let unit = ACTIVE_TEX_UNIT.load(Ordering::SeqCst) as usize;
    if unit < BOUND_TEX_2D.len() {
        LAST_UPLOAD_TEX_ID.store(BOUND_TEX_2D[unit].load(Ordering::SeqCst), Ordering::SeqCst);
    }
}
unsafe extern "C" fn mock_tex_parameter_i(_: GLenum, pname: GLenum, param: GLint) {
    if pname == GL_TEXTURE_MIN_FILTER {
        LAST_TEX_MIN_FILTER.store(param as usize, Ordering::SeqCst);
    } else if pname == GL_TEXTURE_MAG_FILTER {
        LAST_TEX_MAG_FILTER.store(param as usize, Ordering::SeqCst);
    } else if pname == GL_TEXTURE_WRAP_S {
        LAST_TEX_WRAP_S.store(param as usize, Ordering::SeqCst);
    } else if pname == GL_TEXTURE_WRAP_T {
        LAST_TEX_WRAP_T.store(param as usize, Ordering::SeqCst);
    }
}
unsafe extern "C" fn mock_tex_sub_image_2d(
    _: GLenum,
    _: GLint,
    _: GLint,
    _: GLint,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    ty: GLenum,
    _: *const c_void,
) {
    TEX_SUB_IMAGE_CALLS.fetch_add(1, Ordering::SeqCst);
    LAST_TEX_FMT.store(format as usize, Ordering::SeqCst);
    LAST_TEX_TYPE.store(ty as usize, Ordering::SeqCst);
    LAST_TEX_W.store(width.max(0) as usize, Ordering::SeqCst);
    LAST_TEX_H.store(height.max(0) as usize, Ordering::SeqCst);
    let unit = ACTIVE_TEX_UNIT.load(Ordering::SeqCst) as usize;
    if unit < BOUND_TEX_2D.len() {
        LAST_UPLOAD_TEX_ID.store(BOUND_TEX_2D[unit].load(Ordering::SeqCst), Ordering::SeqCst);
    }
}
unsafe extern "C" fn mock_uniform_1f(loc: GLint, _: GLfloat) {
    if loc == LOC_URIPPLE {
        URIPPLE_1F_CALLS.fetch_add(1, Ordering::SeqCst);
    }
}
unsafe extern "C" fn mock_uniform_1i(_: GLint, _: GLint) {}
unsafe extern "C" fn mock_uniform_2f(_: GLint, _: GLfloat, _: GLfloat) {}
unsafe extern "C" fn mock_uniform_3f(_: GLint, _: GLfloat, _: GLfloat, _: GLfloat) {}
unsafe extern "C" fn mock_uniform_3fv(_: GLint, _: GLsizei, _: *const GLfloat) {}
unsafe extern "C" fn mock_uniform_4f(loc: GLint, x: GLfloat, y: GLfloat, z: GLfloat, w: GLfloat) {
    if loc == LOC_URIPPLE {
        URIPPLE_4F_CALLS.fetch_add(1, Ordering::SeqCst);
    } else if loc == LOC_UDEINT {
        DEINT_4F_CALLS.fetch_add(1, Ordering::SeqCst);
        *LAST_DEINT_4F.lock().unwrap_or_else(|e| e.into_inner()) = [x, y, z, w];
    }
}
unsafe extern "C" fn mock_uniform_matrix_4fv(
    _: GLint,
    _: GLsizei,
    _: GLboolean,
    _: *const GLfloat,
) {
}
unsafe extern "C" fn mock_use_program(prog: GLuint) {
    CURRENT_PROG.store(prog, Ordering::SeqCst);
}
unsafe extern "C" fn mock_vertex_attrib_pointer(
    _: GLuint,
    _: GLint,
    _: GLenum,
    _: GLboolean,
    _: GLsizei,
    _: *const c_void,
) {
}
unsafe extern "C" fn mock_renderbuffer_storage(
    _: GLenum,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
) {
    LAST_RBO_INTERNAL_FMT.store(internalformat as usize, Ordering::SeqCst);
    LAST_RBO_W.store(width.max(0) as usize, Ordering::SeqCst);
    LAST_RBO_H.store(height.max(0) as usize, Ordering::SeqCst);
}
unsafe extern "C" fn mock_viewport(_: GLint, _: GLint, width: GLsizei, height: GLsizei) {
    LAST_VIEWPORT_W.store(width.max(0) as usize, Ordering::SeqCst);
    LAST_VIEWPORT_H.store(height.max(0) as usize, Ordering::SeqCst);
}

pub fn make_gl(mode: usize) -> Gl {
    GL_MODE.store(mode, Ordering::SeqCst);
    Gl::load_with(|name| match name {
        "glActiveTexture" => mock_active_texture as *const c_void,
        "glAttachShader" => mock_attach_shader as *const c_void,
        "glBindAttribLocation" => mock_bind_attrib_location as *const c_void,
        "glBindBuffer" => mock_bind_buffer as *const c_void,
        "glBindFramebuffer" => mock_bind_framebuffer as *const c_void,
        "glBindRenderbuffer" => mock_bind_renderbuffer as *const c_void,
        "glBindTexture" => mock_bind_texture as *const c_void,
        "glBlendFunc" => mock_blend_func as *const c_void,
        "glBufferData" => mock_buffer_data as *const c_void,
        "glBufferSubData" => mock_buffer_sub_data as *const c_void,
        "glCheckFramebufferStatus" => mock_check_framebuffer_status as *const c_void,
        "glClear" => mock_clear as *const c_void,
        "glClearColor" => mock_clear_color as *const c_void,
        // Return non-null for both symbols even on desktop GL 2.1 (mirrors Mesa/GLX trampolines)
        // so `Gl::load_with` must select `glClearDepth` on `!is_gles` and `glClearDepthf` on ES.
        "glClearDepthf" => mock_clear_depthf as *const c_void,
        "glClearDepth" => mock_clear_depth_d as *const c_void,
        "glColorMask" => mock_color_mask as *const c_void,
        "glCompileShader" => mock_compile_shader as *const c_void,
        "glCreateProgram" => mock_create_program as *const c_void,
        "glCreateShader" => mock_create_shader as *const c_void,
        "glCullFace" => mock_cull_face as *const c_void,
        "glDeleteBuffers" => mock_delete_handles as *const c_void,
        "glDeleteFramebuffers" => mock_delete_framebuffers as *const c_void,
        "glDeleteProgram" => mock_delete_program as *const c_void,
        "glDeleteRenderbuffers" => mock_delete_renderbuffers as *const c_void,
        "glDeleteShader" => mock_delete_handle as *const c_void,
        "glDeleteTextures" => mock_delete_textures as *const c_void,
        "glDepthFunc" => mock_depth_func as *const c_void,
        "glDepthMask" => mock_depth_mask as *const c_void,
        "glDisable" => mock_disable as *const c_void,
        "glDisableVertexAttribArray" => mock_disable_vaa as *const c_void,
        "glDrawArrays" => mock_draw_arrays as *const c_void,
        "glDrawElements" => mock_draw_elements as *const c_void,
        "glEnable" => mock_enable as *const c_void,
        "glEnableVertexAttribArray" => mock_enable_vaa as *const c_void,
        "glFinish" => mock_finish as *const c_void,
        "glFlush" => mock_flush as *const c_void,
        "glFramebufferRenderbuffer" => mock_fb_rbo as *const c_void,
        "glFramebufferTexture2D" => mock_fb_tex_2d as *const c_void,
        "glFrontFace" => mock_front_face as *const c_void,
        "glGenBuffers" | "glGenFramebuffers" | "glGenRenderbuffers" | "glGenTextures" => {
            mock_gen_handles as *const c_void
        }
        "glGetAttribLocation" => mock_get_attrib_location as *const c_void,
        "glGetError" => mock_get_error as *const c_void,
        "glGetIntegerv" => mock_get_integer_v as *const c_void,
        "glGetProgramInfoLog" | "glGetShaderInfoLog" => mock_get_info_log as *const c_void,
        "glGetProgramiv" | "glGetShaderiv" => mock_get_iv as *const c_void,
        "glGetString" => mock_get_string as *const c_void,
        "glGetUniformLocation" => mock_get_uniform_location as *const c_void,
        "glLinkProgram" => mock_link_program as *const c_void,
        "glPixelStorei" => mock_pixel_store_i as *const c_void,
        "glReadPixels" => mock_read_pixels as *const c_void,
        "glRenderbufferStorage" => mock_renderbuffer_storage as *const c_void,
        "glScissor" => mock_scissor as *const c_void,
        "glShaderSource" => mock_shader_source as *const c_void,
        "glTexImage2D" => mock_tex_image_2d as *const c_void,
        "glTexParameteri" => mock_tex_parameter_i as *const c_void,
        "glTexSubImage2D" => mock_tex_sub_image_2d as *const c_void,
        "glUniform1f" => mock_uniform_1f as *const c_void,
        "glUniform1i" => mock_uniform_1i as *const c_void,
        "glUniform2f" => mock_uniform_2f as *const c_void,
        "glUniform3f" => mock_uniform_3f as *const c_void,
        "glUniform3fv" => mock_uniform_3fv as *const c_void,
        "glUniform4f" => mock_uniform_4f as *const c_void,
        "glUniformMatrix4fv" => mock_uniform_matrix_4fv as *const c_void,
        "glUseProgram" => mock_use_program as *const c_void,
        "glVertexAttribPointer" => mock_vertex_attrib_pointer as *const c_void,
        "glViewport" => mock_viewport as *const c_void,
        other => panic!("unexpected GL symbol requested by KodoRenderer: {other}"),
    })
    .expect("mock GL loader must succeed")
}
