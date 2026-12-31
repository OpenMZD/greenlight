// SPDX-License-Identifier: GPL-3.0-or-later
//! Kodo Obsidian Zero-Allocation GLES2 Renderer (`<= 8.0 ms` Vivante GC2000 budget).
//!
//! Architecture overview:
//! - Quarter-res `160x96` FBO for atmospheric mist + starlight + road ribs (`< 0.3 ms`)
//! - Pipelined 2-pass Dual-Kawase blur pyramid (`160x96 -> 80x48`, `< 0.5 ms`) over live CarPlay
//! - Pre-allocated geometry-tight triangle-strip ribbons (`< 12%` screen fill)
//! - Pre-warmed MSDF atlas with 1 draw call per 3D plane (zero `fwidth` / zero runtime rasterization)
//! - Zero heap allocations, zero shader compiles, zero blocking I/O in `render_frame()`.

mod audio;
mod backdrop;
mod boot_veil;
#[cfg(any(test, feature = "preview"))]
mod demo_textures;
mod flush;
mod frame;
mod frame_passes;
mod frame_reverse;
pub mod geometry;
pub mod gl;
mod home;
mod lazy_gl;
mod maps;
mod overlays;
mod resources;
mod settings;
pub mod shaders;
mod standby;
mod state_caches;
mod telltales;
mod textures;
mod vbo_ring;
mod vehicle;
pub(crate) mod vehicle_3d;

#[cfg(test)]
mod tests;

pub use backdrop::ReverseDeinterlaceState;
pub use boot_veil::{CrestLightState, compute_crest_light_state};
#[cfg(any(test, feature = "preview"))]
pub use demo_textures::{fill_demo_carplay_rgba, fill_demo_reverse_rgba};
#[cfg(test)]
pub(crate) use overlays::usb_bundle_install_action_label;
pub use resources::ORTHO_800X480;

use core::fmt::Write;

use resources::{
    INIT_PRIMARY_RIBBON_VBO_VERTS, INIT_PRIMARY_TEXT_VBO_VERTS, INIT_SECONDARY_RIBBON_VBO_VERTS,
    INIT_SECONDARY_TEXT_VBO_VERTS, LazyFbos, LazyPrograms, MAX_RIBBON_VERTS, MAX_TEXT_GLYPHS,
    MAX_TEXT_VERTS, StreamingVboRing, SurfaceTextures, create_static_vbo,
};
use state_caches::{
    CarPlayBlurState, MistCacheState, ReverseBlurState, VolFrostState, WarmupState,
};

use crate::msdf::{MsdfAtlas, TextBatcher};
use crate::renderer::geometry::{RibbonBatcher, StackStr};
use crate::renderer::gl::*;
use crate::state::{KodoFrameState, LifecycleOpState, Screen};

/// Returns `true` when the entire 800x480 frame is mathematically pure `#000000` obsidian
/// (e.g. cold-boot Frame 0 with `arm_cold_boot_reveal()` or fully asleep) so we can clear
/// directly with 0 GLSL shader compiles, 0 FBOs, and 0 draw calls.
#[inline]
pub(super) fn is_pure_black_frame(f: &KodoFrameState) -> bool {
    let fully_dark =
        (f.wake <= 0.001 && (f.carplay.w <= 0.001 || !f.awake)) || f.screen_curtain >= 0.999;
    f.screen != Screen::Reverse
        && !f.boot_veil_visible()
        && f.reverse.w <= 0.001
        && f.reverse.exit_phase == crate::state::ReverseExitPhase::Idle
        && fully_dark
        && f.volume.phase == crate::state::VolHudPhase::Hidden
        && f.volume.alpha <= 0.015
        && (f.screen_curtain >= 0.999
            || f.confirm.w <= 0.005
            || (f.confirm.active.is_none() && f.confirm.visual.is_none()))
        && matches!(f.lifecycle_op_visible, LifecycleOpState::Idle)
}

/// Mutually exclusive Pass-3 full-screen backdrop strategy executed on a frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BackdropDrawKind {
    #[default]
    None,
    /// Zero-FBO `glClearColor` fast Home backdrop (2-shader boot path).
    FastHomeClear,
    /// 1-sampler `BLIT_2D_FRAG` full-screen blit from `fbo_mist` or cached `fbo_backdrop`.
    Blit2d,
    /// Dedicated 2-texture `UNBLUR_EXT_FRAG` (NV12 external-OES + 80x48 blur mix).
    ExtCarPlayComposite,
    /// Full-resolution `COMPOSITE_FRAG` fallback.
    DirectComposite,
}

/// Test-only per-frame render observability probes (zero cost in release builds).
#[cfg(test)]
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameTestProbe {
    /// Total screen-clipped blended ribbon triangle area emitted this frame.
    pub blended_ribbon_px: u32,
    /// Effective `uCpBgVis` passed to base composite this frame.
    pub effective_cp_bg_vis: f32,
    /// Dark-obsidian reveal weight passed in `UNBLUR_EXT_FRAG` `uParams.w` / `COMPOSITE_FRAG`.
    pub unblur_fade_from_dark: f32,
    /// True when Pass 3 entered the optical CarPlay un-blur path.
    pub composite_unblur_branch: bool,
    /// True if `COMPOSITE_FRAG` mistakenly took the unblur branch with `blur_holds_reverse`.
    pub flashed_reverse_blur_in_composite: bool,
    /// `bm` weight passed into `draw_reverse_single_pass` this frame (`None` if not called).
    pub reverse_single_pass_bm: Option<f32>,
    /// Scale zoom factor passed on Reverse exit (`Some(1.0)` = zero scale zoom-out).
    pub reverse_exit_zoom: Option<f32>,
    /// True when the Sculpted Mazda Crest Boot Veil drew this frame.
    pub boot_veil_drawn: bool,
    /// Opacity passed to `draw_boot_veil_layer` this frame.
    pub boot_veil_alpha_drawn: f32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FrameDrawStats {
    pub draw_calls: u32,
    pub ribbon_verts: usize,
    pub text_verts: usize,
    pub kawase_ran: bool,
    /// Number of individual offscreen Kawase FBO passes executed this frame (`<= 1` during
    /// pipelined `CarPlay -> Home` transitions on Vivante GC2000).
    pub kawase_passes: u8,
    /// Mutually exclusive Pass-3 full-screen backdrop strategy executed this frame.
    pub backdrop_kind: BackdropDrawKind,
    /// Full-screen 800x480 framebuffer write passes executed this frame (target <= 1).
    pub fullscreen_passes: u32,
    /// Full-screen 800x480 passes executed with GL_BLEND enabled (MUST be 0 on all views/transitions).
    pub fullscreen_blended_passes: u32,
    /// Number of 3D foreground UI planes drawn this frame (MUST be `<= 1` on every frame).
    pub active_ui_planes: u8,
    /// `true` when the `160x96` `fbo_backdrop` pre-composite ran this frame (cache miss).
    pub backdrop_composited: bool,
    /// `true` when quarter-res `MIST_FRAG` FBO pass executed this frame.
    pub mist_ran: bool,
    /// Number of scissor-clipped `VOL_VEIL_FRAG` frosted right wing draws executed this frame.
    pub vol_veil_draws: u8,
    /// Number of dynamic streaming VBO `glBufferData` growths triggered this frame (target: 0).
    pub vbo_grow_count: u8,
    /// Test-only detailed per-frame probes.
    #[cfg(test)]
    pub probe: FrameTestProbe,
}

impl FrameDrawStats {
    #[inline]
    pub const fn used_fast_home_clear(self) -> bool {
        matches!(self.backdrop_kind, BackdropDrawKind::FastHomeClear)
    }

    #[inline]
    pub const fn sampled_ext_carplay_composite(self) -> bool {
        matches!(self.backdrop_kind, BackdropDrawKind::ExtCarPlayComposite)
    }

    #[inline]
    pub const fn used_blit_2d(self) -> bool {
        matches!(self.backdrop_kind, BackdropDrawKind::Blit2d)
    }

    #[inline]
    pub const fn vol_veil_ran(self) -> bool {
        self.vol_veil_draws > 0
    }
}

pub struct KodoRenderer {
    gl: Gl,
    atlas: &'static MsdfAtlas,
    warmup: WarmupState,
    programs: LazyPrograms,
    fbos: LazyFbos,
    textures: SurfaceTextures,

    vbo_fs_quad: GLuint,
    vbo_mercury_quad: GLuint,
    vbo_vol_strip: GLuint,
    vbo_ribbon_ring: StreamingVboRing,
    vbo_text_ring: StreamingVboRing,
    vehicle_3d: vehicle_3d::Vehicle3dResources,

    cp_blur: CarPlayBlurState,
    rev_blur: ReverseBlurState,
    mist_state: MistCacheState,
    vol_frost: VolFrostState,
    reverse_deint: ReverseDeinterlaceState,
    skip_bg_cp_bind: bool,

    ribbons: RibbonBatcher,
    text: TextBatcher,
    str_buf: StackStr<128>,
    map_pts_scratch: Vec<(f32, f32)>,
    rgba_fallback_scratch: Vec<u8>,
    last_stats: FrameDrawStats,
}

impl KodoRenderer {
    /// Initialize lightweight static/streaming VBOs and 1x1 opaque black placeholder textures
    /// (`< 2 ms` on Vivante GC2000). All GLSL ES 1.00 shaders, FBOs, and the 1024x512 MSDF atlas
    /// initialize lazily on first use or via incremental post-boot `warm_next_deferred()`.
    pub fn new(gl: Gl, atlas: &'static MsdfAtlas) -> Result<Self, String> {
        let profile = std::env::var_os("GREENLIGHT_KODO_PROFILE_INIT").is_some();
        let t_all = std::time::Instant::now();

        let textures = SurfaceTextures::new(&gl);

        let fs_verts: [f32; 8] = [-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0];
        let vbo_fs_quad = create_static_vbo(&gl, &fs_verts);

        let merc_verts = crate::layout::HOME_MERCURY_QUAD.to_strip_verts();
        let vbo_mercury_quad = create_static_vbo(&gl, &merc_verts);

        let vol_verts = crate::layout::VOL_VEIL_QUAD.to_strip_verts();
        let vbo_vol_strip = create_static_vbo(&gl, &vol_verts);

        let vbo_ribbon_ring = StreamingVboRing::new(
            &gl,
            INIT_PRIMARY_RIBBON_VBO_VERTS,
            INIT_SECONDARY_RIBBON_VBO_VERTS,
            MAX_RIBBON_VERTS,
        );
        let vbo_text_ring = StreamingVboRing::new(
            &gl,
            INIT_PRIMARY_TEXT_VBO_VERTS,
            INIT_SECONDARY_TEXT_VBO_VERTS,
            MAX_TEXT_VERTS,
        );

        unsafe {
            (gl.disable)(GL_DEPTH_TEST);
            (gl.disable)(GL_CULL_FACE);
            (gl.disable)(GL_SCISSOR_TEST);
            (gl.bind_framebuffer)(GL_FRAMEBUFFER, 0);
        }
        if profile {
            println!(
                "KODO_PROFILE_RESOURCES: mode=lazy_init tex_black_1x1+vbos={:.2}ms shaders_compiled=0",
                t_all.elapsed().as_secs_f64() * 1000.0
            );
        }

        Ok(Self {
            gl,
            atlas,
            warmup: WarmupState::new(profile),
            programs: LazyPrograms::uninit(),
            fbos: LazyFbos::uninit(),
            textures,
            vbo_fs_quad,
            vbo_mercury_quad,
            vbo_vol_strip,
            vbo_ribbon_ring,
            vbo_text_ring,
            vehicle_3d: vehicle_3d::Vehicle3dResources::new(),
            cp_blur: CarPlayBlurState::new(),
            rev_blur: ReverseBlurState::new(),
            mist_state: MistCacheState::new(),
            vol_frost: VolFrostState::new(),
            reverse_deint: ReverseDeinterlaceState::default(),
            skip_bg_cp_bind: false,
            ribbons: RibbonBatcher::new(MAX_RIBBON_VERTS),
            text: TextBatcher::new(atlas, MAX_TEXT_GLYPHS),
            str_buf: StackStr::new(),
            map_pts_scratch: Vec::with_capacity(512),
            rgba_fallback_scratch: Vec::new(),
            last_stats: FrameDrawStats::default(),
        })
    }

    pub fn gl(&self) -> &Gl {
        &self.gl
    }

    pub fn last_stats(&self) -> FrameDrawStats {
        self.last_stats
    }

    /// Configure single-frame spatial comb-adaptive 60p deinterlacing for the Reverse camera pass.
    #[inline]
    pub fn set_reverse_deinterlace(&mut self, state: ReverseDeinterlaceState) {
        self.reverse_deint = state;
    }

    #[inline]
    pub const fn reverse_deinterlace(&self) -> ReverseDeinterlaceState {
        self.reverse_deint
    }

    /// Returns `true` when the renderer is on a non-CarPlay native screen with a valid frozen
    /// CarPlay bokeh snapshot so the GL host can skip redundant background DMABUF rebinds.
    #[inline]
    pub fn should_skip_bg_carplay_bind(&self) -> bool {
        self.skip_bg_cp_bind && self.cp_blur.valid && !self.rev_blur.holds_reverse
    }

    #[inline]
    pub(super) fn has_sharp_carplay_surface(&self) -> bool {
        self.textures.has_sharp_carplay()
    }

    #[inline]
    pub(super) fn has_live_carplay_surface(&self) -> bool {
        self.has_sharp_carplay_surface() || self.cp_blur.retained
    }

    /// Returns `true` when deferred atmospheric mist + composite + `blit_2d` + `fbo_backdrop`
    /// resources are warmed and ready.
    #[inline]
    pub(super) fn is_mist_composite_ready(&self) -> bool {
        self.fbos.mist.is_ready()
            && self.programs.mist.is_ready()
            && self.programs.composite.is_ready()
            && self.programs.blit_2d.is_ready()
            && self.fbos.backdrop.is_ready()
    }

    #[inline]
    pub(super) fn effective_cp_bg_vis(&self, f: &KodoFrameState) -> f32 {
        if self.has_live_carplay_surface() {
            f.carplay.bg_vis
        } else {
            0.0
        }
    }

    /// True once Frame 0 of the active Reverse exit has captured its 1-shot Kawase snapshot.
    #[inline]
    pub fn has_captured_reverse_exit_blur(&self) -> bool {
        self.rev_blur.exit_captured
    }

    /// True while `fbo_blur_b` still contains a Reverse-exit backup-camera snapshot that has not
    /// yet been cleared back to black.
    #[inline]
    pub fn has_stale_reverse_blur(&self) -> bool {
        self.rev_blur.holds_reverse
    }
}

impl Drop for KodoRenderer {
    fn drop(&mut self) {
        let gl = &self.gl;
        unsafe {
            let mut fbos = [0u32; 5];
            let mut fbo_n = 0usize;
            let mut texs = [0u32; 10];
            let mut tex_n = 0usize;
            if let Some(m) = self.fbos.mist.get() {
                fbos[fbo_n] = m.fbo;
                fbo_n += 1;
                texs[tex_n] = m.tex;
                tex_n += 1;
            }
            if let Some(bg) = self.fbos.backdrop.get() {
                fbos[fbo_n] = bg.fbo;
                fbo_n += 1;
                texs[tex_n] = bg.tex;
                tex_n += 1;
            }
            if let Some((a, b, c)) = self.fbos.blur_abc.get() {
                for target in [a, b, c] {
                    fbos[fbo_n] = target.fbo;
                    fbo_n += 1;
                    texs[tex_n] = target.tex;
                    tex_n += 1;
                }
            }
            if let Some(t) = self.textures.msdf.get() {
                texs[tex_n] = t;
                tex_n += 1;
            }
            if let Some(t) = self.textures.crest_normal.get() {
                texs[tex_n] = t;
                tex_n += 1;
            }
            texs[tex_n] = self.textures.carplay;
            tex_n += 1;
            for &rev_tex in &self.textures.reverse {
                texs[tex_n] = rev_tex;
                tex_n += 1;
            }

            if fbo_n > 0 {
                (gl.delete_framebuffers)(fbo_n as GLsizei, fbos.as_ptr());
            }
            (gl.delete_textures)(tex_n as GLsizei, texs.as_ptr());
            let vbos = [self.vbo_fs_quad, self.vbo_mercury_quad, self.vbo_vol_strip];
            (gl.delete_buffers)(vbos.len() as GLsizei, vbos.as_ptr());
            self.vbo_ribbon_ring.delete(gl);
            self.vbo_text_ring.delete(gl);
            self.vehicle_3d.delete_all(gl);
            self.programs.delete(gl);
        }
    }
}

#[inline]
pub(super) fn day_mix(night_a: f32, day_a: f32, day_w: f32) -> f32 {
    night_a + (day_a - night_a) * day_w.clamp(0.0, 1.0)
}

pub(super) fn format_mm_ss<const N: usize>(buf: &mut StackStr<N>, sec: f32) {
    buf.clear();
    let s = sec.max(0.0) as u32;
    let _ = write!(buf, "{:02}:{:02}", s / 60, s % 60);
}
