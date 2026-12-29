//! macOS CGL OpenGL 2.1 offscreen host, lossless PNG writer, and synthetic preview textures.

use core::ffi::{c_char, c_int, c_void};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use greenlight_kodo::msdf::MsdfAtlas;
use greenlight_kodo::renderer::KodoRenderer;
use greenlight_kodo::renderer::gl::{
    GL_COLOR_ATTACHMENT0, GL_FRAMEBUFFER, GL_FRAMEBUFFER_COMPLETE, GL_LINEAR, GL_RGBA,
    GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_TEXTURE_MIN_FILTER, GL_UNPACK_ALIGNMENT,
    GL_UNSIGNED_BYTE, GLint, GLsizei, GLuint, Gl,
};
use greenlight_kodo::state::KodoEngine;
use greenlight_kodo::{SCREEN_H, SCREEN_W};
use greenlight_maps::ViewportFrame;

type CGLPixelFormatObj = *mut c_void;
type CGLContextObj = *mut c_void;
type CGLError = c_int;

const KCGL_PFA_ACCELERATED: c_int = 73;
const KCGL_PFA_NO_RECOVERY: c_int = 72;
const KCGL_PFA_COLOR_SIZE: c_int = 8;
const KCGL_PFA_ALPHA_SIZE: c_int = 11;
const KCGL_PFA_DEPTH_SIZE: c_int = 12;
const KCGL_PFA_OPENGL_PROFILE: c_int = 99;
const KCGL_OGLP_VERSION_LEGACY: c_int = 0x1000;

const GL_RENDERBUFFER: GLuint = 0x8D41;
const GL_DEPTH_COMPONENT16: GLuint = 0x81A5;
const GL_DEPTH_ATTACHMENT: GLuint = 0x8D00;

pub struct OffscreenMacGl {
    lib: *mut c_void,
    ctx: CGLContextObj,
}

impl OffscreenMacGl {
    pub fn new() -> Result<Self, String> {
        let lib = unsafe {
            libc::dlopen(
                c"/System/Library/Frameworks/OpenGL.framework/OpenGL".as_ptr(),
                libc::RTLD_LAZY,
            )
        };
        if lib.is_null() {
            return Err("dlopen(OpenGL.framework) failed".into());
        }

        let choose: unsafe extern "C" fn(
            *const c_int,
            *mut CGLPixelFormatObj,
            *mut c_int,
        ) -> CGLError = unsafe {
            let sym = libc::dlsym(lib, c"CGLChoosePixelFormat".as_ptr());
            if sym.is_null() {
                return Err("Missing CGLChoosePixelFormat".into());
            }
            core::mem::transmute(sym)
        };
        let destroy_pf: unsafe extern "C" fn(CGLPixelFormatObj) -> CGLError =
            unsafe { core::mem::transmute(libc::dlsym(lib, c"CGLDestroyPixelFormat".as_ptr())) };
        let create_ctx: unsafe extern "C" fn(
            CGLPixelFormatObj,
            CGLContextObj,
            *mut CGLContextObj,
        ) -> CGLError =
            unsafe { core::mem::transmute(libc::dlsym(lib, c"CGLCreateContext".as_ptr())) };
        let set_cur: unsafe extern "C" fn(CGLContextObj) -> CGLError =
            unsafe { core::mem::transmute(libc::dlsym(lib, c"CGLSetCurrentContext".as_ptr())) };

        // Try hardware-accelerated Legacy 2.1 with 16-bit depth first (matches GLSL ES 1.00 /
        // 1.20 + EGL_DEPTH_SIZE=16 directly), falling back gracefully if headless VM refuses.
        let attrs_hw_depth: [c_int; 11] = [
            KCGL_PFA_OPENGL_PROFILE,
            KCGL_OGLP_VERSION_LEGACY,
            KCGL_PFA_COLOR_SIZE,
            24,
            KCGL_PFA_ALPHA_SIZE,
            8,
            KCGL_PFA_DEPTH_SIZE,
            16,
            KCGL_PFA_ACCELERATED,
            KCGL_PFA_NO_RECOVERY,
            0,
        ];
        let attrs_any_depth: [c_int; 9] = [
            KCGL_PFA_OPENGL_PROFILE,
            KCGL_OGLP_VERSION_LEGACY,
            KCGL_PFA_COLOR_SIZE,
            24,
            KCGL_PFA_ALPHA_SIZE,
            8,
            KCGL_PFA_DEPTH_SIZE,
            16,
            0,
        ];
        let attrs_hw: [c_int; 9] = [
            KCGL_PFA_OPENGL_PROFILE,
            KCGL_OGLP_VERSION_LEGACY,
            KCGL_PFA_COLOR_SIZE,
            24,
            KCGL_PFA_ALPHA_SIZE,
            8,
            KCGL_PFA_ACCELERATED,
            KCGL_PFA_NO_RECOVERY,
            0,
        ];
        let attrs_any: [c_int; 7] = [
            KCGL_PFA_OPENGL_PROFILE,
            KCGL_OGLP_VERSION_LEGACY,
            KCGL_PFA_COLOR_SIZE,
            24,
            KCGL_PFA_ALPHA_SIZE,
            8,
            0,
        ];

        let mut pf: CGLPixelFormatObj = core::ptr::null_mut();
        let mut npix: c_int = 0;
        let candidates: [&[c_int]; 4] = [&attrs_hw_depth, &attrs_any_depth, &attrs_hw, &attrs_any];
        let mut err: CGLError = 0;
        for attrs in candidates {
            err = unsafe { choose(attrs.as_ptr(), &mut pf, &mut npix) };
            if err == 0 && !pf.is_null() {
                break;
            }
        }
        if err != 0 || pf.is_null() {
            return Err(format!("CGLChoosePixelFormat failed: err={err}"));
        }

        let mut ctx: CGLContextObj = core::ptr::null_mut();
        let err = unsafe { create_ctx(pf, core::ptr::null_mut(), &mut ctx) };
        unsafe { destroy_pf(pf) };
        if err != 0 || ctx.is_null() {
            return Err(format!("CGLCreateContext failed: err={err}"));
        }
        let err = unsafe { set_cur(ctx) };
        if err != 0 {
            return Err(format!("CGLSetCurrentContext failed: err={err}"));
        }

        Ok(Self { lib, ctx })
    }

    pub fn proc_addr(&self, name: &str) -> *const c_void {
        let mut buf = [0u8; 96];
        let n = name.len().min(95);
        buf[..n].copy_from_slice(&name.as_bytes()[..n]);
        unsafe { libc::dlsym(self.lib, buf.as_ptr() as *const c_char) }
    }
}

impl Drop for OffscreenMacGl {
    fn drop(&mut self) {
        unsafe {
            let set_cur: unsafe extern "C" fn(CGLContextObj) -> CGLError =
                core::mem::transmute(libc::dlsym(self.lib, c"CGLSetCurrentContext".as_ptr()));
            let destroy_ctx: unsafe extern "C" fn(CGLContextObj) -> CGLError =
                core::mem::transmute(libc::dlsym(self.lib, c"CGLDestroyContext".as_ptr()));
            set_cur(core::ptr::null_mut());
            destroy_ctx(self.ctx);
            libc::dlclose(self.lib);
        }
    }
}

type GlDeleteRenderbuffersFn = unsafe extern "C" fn(GLsizei, *const GLuint);

pub struct PreviewHarness {
    // Field drop order: `renderer` drops BEFORE `_host` so GL resources destroy while CGL is current.
    pub renderer: KodoRenderer,
    pub target_fbo: GLuint,
    pub has_depth_buffer: bool,
    target_depth_rbo: GLuint,
    delete_renderbuffers: Option<GlDeleteRenderbuffersFn>,
    out_dir: PathBuf,
    _host: OffscreenMacGl,
}

impl Drop for PreviewHarness {
    fn drop(&mut self) {
        if self.target_depth_rbo != 0
            && let Some(del) = self.delete_renderbuffers
        {
            unsafe { del(1, &self.target_depth_rbo) };
        }
    }
}

unsafe fn attach_depth16_renderbuffer(
    host: &OffscreenMacGl,
    gl: &Gl,
) -> (GLuint, Option<GlDeleteRenderbuffersFn>, bool) {
    let gen_p = host.proc_addr("glGenRenderbuffers");
    let bind_p = host.proc_addr("glBindRenderbuffer");
    let storage_p = host.proc_addr("glRenderbufferStorage");
    let fb_rb_p = host.proc_addr("glFramebufferRenderbuffer");
    let del_p = host.proc_addr("glDeleteRenderbuffers");
    if gen_p.is_null() || bind_p.is_null() || storage_p.is_null() || fb_rb_p.is_null() {
        return (0, None, false);
    }
    let gen_rb: unsafe extern "C" fn(GLsizei, *mut GLuint) = unsafe { core::mem::transmute(gen_p) };
    let bind_rb: unsafe extern "C" fn(GLuint, GLuint) = unsafe { core::mem::transmute(bind_p) };
    let rb_storage: unsafe extern "C" fn(GLuint, GLuint, GLsizei, GLsizei) =
        unsafe { core::mem::transmute(storage_p) };
    let fb_rb: unsafe extern "C" fn(GLuint, GLuint, GLuint, GLuint) =
        unsafe { core::mem::transmute(fb_rb_p) };
    let del_rb: Option<GlDeleteRenderbuffersFn> = if del_p.is_null() {
        None
    } else {
        Some(unsafe { core::mem::transmute::<*const c_void, GlDeleteRenderbuffersFn>(del_p) })
    };

    let mut rbo: GLuint = 0;
    unsafe {
        gen_rb(1, &mut rbo);
        bind_rb(GL_RENDERBUFFER, rbo);
        rb_storage(
            GL_RENDERBUFFER,
            GL_DEPTH_COMPONENT16,
            SCREEN_W as GLsizei,
            SCREEN_H as GLsizei,
        );
        fb_rb(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, rbo);
        bind_rb(GL_RENDERBUFFER, 0);
        if (gl.check_framebuffer_status)(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE {
            return (rbo, del_rb, true);
        }
        // Fallback cleanly to color-only FBO if driver rejects 16-bit depth renderbuffer.
        fb_rb(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, 0);
        if let Some(del) = del_rb {
            del(1, &rbo);
        }
    }
    (0, del_rb, false)
}

impl PreviewHarness {
    pub fn new(out_dir: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&out_dir).map_err(|e| format!("mkdir {}: {e}", out_dir.display()))?;

        let host = OffscreenMacGl::new()?;
        let gl = Gl::load_with(|name| host.proc_addr(name))?;

        let mut target_fbo: GLuint = 0;
        let mut target_tex: GLuint = 0;
        let (target_depth_rbo, delete_renderbuffers, has_depth_buffer) = unsafe {
            (gl.gen_textures)(1, &mut target_tex);
            (gl.bind_texture)(GL_TEXTURE_2D, target_tex);
            (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            (gl.tex_parameter_i)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            (gl.tex_image_2d)(
                GL_TEXTURE_2D,
                0,
                GL_RGBA as GLint,
                SCREEN_W as GLsizei,
                SCREEN_H as GLsizei,
                0,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                core::ptr::null(),
            );
            (gl.gen_framebuffers)(1, &mut target_fbo);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, target_fbo);
            (gl.framebuffer_texture_2d)(
                GL_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_2D,
                target_tex,
                0,
            );
            let depth = attach_depth16_renderbuffer(&host, &gl);
            let st = (gl.check_framebuffer_status)(GL_FRAMEBUFFER);
            if st != GL_FRAMEBUFFER_COMPLETE {
                return Err(format!("Offscreen 800x480 FBO incomplete: 0x{st:x}"));
            }
            depth
        };

        println!(
            "GL Context: {} | Renderer: {} | is_gles={} | depth16={}",
            gl.version_string(),
            gl.renderer_string(),
            gl.is_gles,
            has_depth_buffer
        );

        let atlas = MsdfAtlas::builtin();
        println!(
            "MSDF Atlas: {}x{} ({} glyphs, px_range={})",
            atlas.width,
            atlas.height,
            atlas.glyphs.len(),
            atlas.px_range
        );

        let mut renderer = KodoRenderer::new(gl, atlas)?;
        // Explicitly opt in to synthetic demo CarPlay & Reverse backdrops for this offline preview harness
        // (live KodoRenderer::new() initializes both textures to pure opaque black per FMVSS 111!).
        renderer.seed_demo_textures(false);

        let harness = Self {
            renderer,
            target_fbo,
            has_depth_buffer,
            target_depth_rbo,
            delete_renderbuffers,
            out_dir,
            _host: host,
        };
        println!(
            "Preview FBO: {}x{} | depth16={}",
            SCREEN_W, SCREEN_H, harness.has_depth_buffer
        );
        Ok(harness)
    }

    pub fn render(&mut self, eng: &KodoEngine) {
        self.renderer.render_frame(eng, self.target_fbo);
    }

    pub fn shot(&mut self, name: &str, eng: &KodoEngine) -> Result<(), String> {
        let t0 = Instant::now();
        self.renderer.render_frame(eng, self.target_fbo);
        unsafe { (self.renderer.gl().finish)() };
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let st = self.renderer.last_stats();
        let path = self.out_dir.join(format!("{name}.png"));
        capture_fbo_png(self.renderer.gl(), self.target_fbo, &path)?;
        println!(
            "  [{name:28}] {ms:5.2} ms | draws={:2} | rib_v={:5} | txt_v={:4} | grows={} | kawase={}",
            st.draw_calls, st.ribbon_verts, st.text_verts, st.vbo_grow_count, st.kawase_ran
        );
        Ok(())
    }

    pub fn shot_map(
        &mut self,
        name: &str,
        eng: &KodoEngine,
        vf: Option<&ViewportFrame>,
    ) -> Result<(), String> {
        let t0 = Instant::now();
        self.renderer
            .render_frame_with_map(eng, self.target_fbo, vf);
        unsafe { (self.renderer.gl().finish)() };
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let st = self.renderer.last_stats();
        let path = self.out_dir.join(format!("{name}.png"));
        capture_fbo_png(self.renderer.gl(), self.target_fbo, &path)?;
        println!(
            "  [{name:28}] {ms:5.2} ms | draws={:2} | rib_v={:5} | txt_v={:4} | grows={} | kawase={}",
            st.draw_calls, st.ribbon_verts, st.text_verts, st.vbo_grow_count, st.kawase_ran
        );
        Ok(())
    }
}

pub fn step_settled(engine: &mut KodoEngine, frames: usize, t: &mut f64) {
    let dt = 1.0f32 / 60.0;
    for _ in 0..frames {
        *t += dt as f64;
        engine.step(dt, *t);
    }
}

/// Realistic bright white Apple Maps Daylight CarPlay stress-test texture (right-edge Y ~= 236).
pub fn make_day_maps_rgba() -> Vec<u8> {
    let mut day_maps_rgba = vec![0u8; (SCREEN_W * SCREEN_H * 4) as usize];
    for y in 0..SCREEN_H {
        for x in 0..SCREEN_W {
            let fx = x as f32;
            let fy = y as f32;
            let mut r = 243u8;
            let mut g = 241u8;
            let mut b = 234u8;
            if (x % 46 < 3) || (y % 42 < 3) {
                r = 255;
                g = 255;
                b = 255;
            }
            let bay_edge = 600.0 + (fy * 0.015).sin() * 28.0 + (fy - 220.0) * 0.18;
            if fx > bay_edge && fy < 210.0 {
                r = 182;
                g = 216;
                b = 242;
            }
            let dx_p = (fx - 690.0) / 86.0;
            let dy_p = (fy - 340.0) / 68.0;
            if dx_p * dx_p + dy_p * dy_p < 1.0 {
                r = 205;
                g = 232;
                b = 197;
            }
            let hwy_x = 650.0 + (fy - 240.0) * 0.28 + (fy * 0.014).sin() * 22.0;
            let d_hwy = (fx - hwy_x).abs();
            if d_hwy < 7.5 {
                r = 250;
                g = 204;
                b = 78;
            } else if d_hwy < 10.0 {
                r = 214;
                g = 158;
                b = 46;
            }
            let rt_x = 390.0 + (fy - 240.0) * 0.14;
            if (fx - rt_x).abs() < 6.0 {
                r = 37;
                g = 132;
                b = 246;
            }
            if x < 64 {
                r = 229;
                g = 231;
                b = 235;
            }
            let off = ((y * SCREEN_W + x) * 4) as usize;
            day_maps_rgba[off] = r;
            day_maps_rgba[off + 1] = g;
            day_maps_rgba[off + 2] = b;
            day_maps_rgba[off + 3] = 255;
        }
    }
    day_maps_rgba
}

/// Dark CarPlay Maps canvas (`#0D1522`) for Critical Warning modal over live CarPlay preview.
pub fn make_dark_carplay_maps_rgba() -> Vec<u8> {
    let mut dark_cp_rgba = vec![0u8; (SCREEN_W * SCREEN_H * 4) as usize];
    for y in 0..SCREEN_H {
        for x in 0..SCREEN_W {
            let fx = x as f32;
            let fy = y as f32;
            let mut r = 13u8;
            let mut g = 21u8;
            let mut b = 34u8;
            if fx > 620.0 + (fy * 0.02).sin() * 18.0 && fy < 240.0 {
                r = 17;
                g = 34;
                b = 56;
            }
            if ((x + 18) % 88 < 6) || ((y + 12) % 76 < 5) {
                r = 30;
                g = 44;
                b = 66;
            }
            let route_x = 300.0 + (480.0 - fy) * 0.45 + (fy * 0.012).sin() * 24.0;
            if (fx - route_x).abs() < 6.5 {
                r = 56;
                g = 189;
                b = 248;
            }
            if (102..378).contains(&x) && (18..102).contains(&y) {
                r = 22;
                g = 30;
                b = 42;
            }
            if (524..780).contains(&x) && (240..458).contains(&y) {
                r = 26;
                g = 32;
                b = 44;
            }
            if x < 84 {
                r = 18;
                g = 22;
                b = 30;
            }
            let off = ((y * SCREEN_W + x) * 4) as usize;
            dark_cp_rgba[off] = r;
            dark_cp_rgba[off + 1] = g;
            dark_cp_rgba[off + 2] = b;
            dark_cp_rgba[off + 3] = 255;
        }
    }
    dark_cp_rgba
}

fn capture_fbo_png(gl: &Gl, fbo: GLuint, path: &Path) -> Result<(), String> {
    let w = SCREEN_W as usize;
    let h = SCREEN_H as usize;
    let mut raw = vec![0u8; w * h * 4];
    unsafe {
        (gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
        (gl.finish)();
        (gl.pixel_store_i)(GL_UNPACK_ALIGNMENT, 4);
        (gl.read_pixels)(
            0,
            0,
            SCREEN_W as GLsizei,
            SCREEN_H as GLsizei,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            raw.as_mut_ptr() as *mut c_void,
        );
    }
    let mut flipped = vec![0u8; w * h * 4];
    for y in 0..h {
        let src = (h - 1 - y) * w * 4;
        let dst = y * w * 4;
        flipped[dst..dst + w * 4].copy_from_slice(&raw[src..src + w * 4]);
    }
    write_png_rgba(path, SCREEN_W, SCREEN_H, &flipped)
}

/// Zero-dependency valid PNG writer (uncompressed zlib stored blocks — fast & lossless!).
fn write_png_rgba(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    let mut out = Vec::with_capacity(rgba.len() + 4096);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    push_png_chunk(&mut out, b"IHDR", &ihdr);

    let row_bytes = (width as usize) * 4;
    let mut raw_scanlines = Vec::with_capacity((row_bytes + 1) * (height as usize));
    for y in 0..(height as usize) {
        raw_scanlines.push(0u8); // Filter type 0 (None)
        let row = &rgba[y * row_bytes..(y + 1) * row_bytes];
        raw_scanlines.extend_from_slice(row);
    }

    // Wrap raw scanlines in zlib stored blocks (CMF=0x78, FLG=0x01)
    let mut zlib = Vec::with_capacity(raw_scanlines.len() + 64);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut pos = 0usize;
    while pos < raw_scanlines.len() {
        let chunk_len = (raw_scanlines.len() - pos).min(65535);
        let is_final = u8::from(pos + chunk_len >= raw_scanlines.len());
        zlib.push(is_final);
        let len16 = chunk_len as u16;
        zlib.extend_from_slice(&len16.to_le_bytes());
        zlib.extend_from_slice(&(!len16).to_le_bytes());
        zlib.extend_from_slice(&raw_scanlines[pos..pos + chunk_len]);
        pos += chunk_len;
    }
    let adler = adler32(&raw_scanlines);
    zlib.extend_from_slice(&adler.to_be_bytes());

    push_png_chunk(&mut out, b"IDAT", &zlib);
    push_png_chunk(&mut out, b"IEND", &[]);

    let mut f = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    f.write_all(&out)
        .map_err(|e| format!("write {}: {e}", path.display()))
}

fn push_png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    let crc = crc32(tag, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + byte as u32) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
}

fn crc32(tag: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in tag.iter().chain(data.iter()) {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}
