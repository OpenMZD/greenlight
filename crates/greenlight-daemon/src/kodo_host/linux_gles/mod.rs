// SPDX-License-Identifier: GPL-3.0-or-later
//! Cross-platform Kodo GLES2 / GL host (`mzd-display::GlDisplay` + `mzd-dmabuf-egl` +
//! `KodoRenderer`), composing private-field [`CarPlayDmabufPool`] and [`CameraDmabufPool`]
//! owners with strict GL/EGL/DRM drop ordering.

mod frame_swap;

use super::camera_dmabuf::{CameraDmabufPool, ReverseFieldPacer};
use super::carplay_dmabuf::CarPlayDmabufPool;
use super::dmabuf_ipc::PacedDmabufClient;
use greenlight_kodo::msdf::MsdfAtlas;
use greenlight_kodo::renderer::gl::{GLuint, Gl};
use greenlight_kodo::renderer::{FrameDrawStats, KodoRenderer};
use mzd_display::{DisplayBackendKind, DisplayError, GlConfig, GlDisplay, SwapTelemetry};
use mzd_dmabuf_egl::EglDmabufImporter;
use mzd_protocol::{DmabufPresent, DmabufRegV2};
use std::os::fd::{OwnedFd, RawFd};
#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::thread;
use std::time::{Duration, Instant};

#[cfg(test)]
pub(crate) use super::camera_dmabuf::{
    ReverseFieldPacer as TestReverseFieldPacer, new_camera_dmabuf_ring,
};
#[cfg(test)]
pub(crate) use super::carplay_dmabuf::{
    CARPLAY_DMABUF_MAX_PENDING, Nv12PrewarmAction, Nv12PrewarmPacer,
    is_direct_overlay_geometry_supported, new_carplay_dmabuf_ring,
};

#[cfg(target_os = "linux")]
const ETNAVIV_RENDER_NODE: &str = "/dev/dri/renderD128";

/// Primary GLES2 / GL surface config requesting a 16-bit hardware depth buffer for 3D Vehicle rendering.
pub(crate) const KODO_3D_GL_CONFIG: GlConfig = GlConfig {
    depth_bits: 16,
    stencil_bits: 0,
};

/// 2D fallback surface config if a driver refuses `EGL_DEPTH_SIZE = 16` (3D renderer falls back to 2D art).
const KODO_2D_FALLBACK_GL_CONFIG: GlConfig = GlConfig {
    depth_bits: 0,
    stencil_bits: 0,
};

/// Per-frame render + swap telemetry returned by [`KodoGlesHost::render_and_swap_with_camera`]
/// and non-blocking demand-driven CarPlay flip completion helpers.
#[derive(Debug, Clone, Copy)]
pub struct KodoSwapMetrics {
    pub telem: SwapTelemetry,
    pub render_us: u64,
    pub swap_us: u64,
    pub kawase_ran: bool,
    pub stats: FrameDrawStats,
}

/// Metadata carried while an asynchronous DRM `begin_flip()` is awaiting VSync completion on
/// `drm_fd()`.
#[derive(Debug, Clone, Copy)]
pub struct PendingKodoFlip {
    pub render_us: u64,
    pub submit_t0: Instant,
    pub kawase_ran: bool,
    pub did_gles_render: bool,
    pub stats: FrameDrawStats,
}

/// Result of [`KodoGlesHost::render_and_begin_flip_with_camera`].
#[derive(Debug, Clone, Copy)]
pub enum KodoFlipSubmit {
    Completed(KodoSwapMetrics),
    Pending(PendingKodoFlip),
}

/// Self-contained Kodo Obsidian v1.3 GLES2/GL compositor host backed by `mzd-display::GlDisplay`.
///
/// Drop order (enforced by field order + explicit `Drop`):
/// 1. `Drop::drop()` waits any pending flip and tears down `carplay` (`DP-FG` overlay FBs,
///    deferred/cached `EGLImageKHR`s, GL texture, `OwnedFd`s) and `camera` (`EGLImageKHR`s,
///    GL texture, `OwnedFd`s) while the GL/EGL context is still current.
/// 2. `renderer` deletes GL programs/FBOs/VBOs/textures while context is current.
/// 3. `display` (`mzd_display::GlDisplay`) tears down EGL/GBM/DRM or CGL/FBO LAST.
pub struct KodoGlesHost {
    renderer: KodoRenderer,
    carplay: CarPlayDmabufPool,
    camera: CameraDmabufPool,
    camera_field: ReverseFieldPacer,
    display: GlDisplay,
    has_depth_buffer: bool,
    profile_init: bool,
    profile_frames_logged: u8,
    frames_swapped: u32,
    post_warm_frames: u8,
}

impl KodoGlesHost {
    /// Open the active GLES2/GL display surface via `mzd_display::GlDisplay::open_with_config`
    /// requesting `depth_bits = 16, stencil_bits = 0` (with explicit fallback to `depth_bits = 0`
    /// so `has_depth_buffer()` tells the renderer whether 3D occlusion is safe).
    ///
    /// Returns `Err(...)` if real Mazda Linux has no `renderD128` within 500 ms (outside
    /// `mzd-vm`) or if both depth-16 and depth-0 opens fail so `greenlightd` fails loudly and
    /// yields DRM ownership cleanly to Layer-1 `mzdd`.
    pub fn try_open() -> Result<Self, String> {
        let profile = std::env::var_os("GREENLIGHT_KODO_PROFILE_INIT").is_some();
        let t_open = Instant::now();
        let wait_ms = wait_for_etnaviv_render_node()?;

        let t_surf = Instant::now();
        let (display, has_depth_buffer) = open_display_with_depth_fallback()?;
        let surf_ms = t_surf.elapsed().as_secs_f64() * 1000.0;

        let t_gl = Instant::now();
        let gl = Gl::load_with(|name| display.get_proc_address(name))?;
        let gl_ms = t_gl.elapsed().as_secs_f64() * 1000.0;

        let t_ren = Instant::now();
        let renderer = KodoRenderer::new(gl, MsdfAtlas::builtin())?;
        let ren_ms = t_ren.elapsed().as_secs_f64() * 1000.0;

        let mut tex_carplay_ext: GLuint = 0;
        let mut tex_reverse_ext: GLuint = 0;
        unsafe {
            (renderer.gl().gen_textures)(1, &mut tex_carplay_ext);
            (renderer.gl().gen_textures)(1, &mut tex_reverse_ext);
        }

        let t_imp = Instant::now();
        let (dmabuf_importer, camera_dmabuf_importer) = open_dmabuf_importers(&display);
        let imp_ms = t_imp.elapsed().as_secs_f64() * 1000.0;

        let carplay = CarPlayDmabufPool::new(dmabuf_importer, tex_carplay_ext);
        let camera = CameraDmabufPool::new(camera_dmabuf_importer, tex_reverse_ext);

        if profile {
            gl_log!(
                "KODO_PROFILE_HOST: renderd_wait={wait_ms:.2}ms surface_open={surf_ms:.2}ms gl_load={gl_ms:.2}ms renderer_new={ren_ms:.2}ms dmabuf_imp={imp_ms:.2}ms scratch=0.00ms try_open_total={:.2}ms",
                t_open.elapsed().as_secs_f64() * 1000.0
            );
        }
        gl_log!(
            "GREENLIGHT_DRM_READY: {} {}x{}@60Hz (kodo-gles2/{:?}: {})",
            display.device_path().display(),
            display.width(),
            display.height(),
            display.backend(),
            display.renderer_info()
        );
        gl_log!(
            "GREENLIGHT_KODO_GLES2_READY: {} | depth_buf={} | oes_ext={} | bgra_ext={} | dmabuf_importer={} | cam_dmabuf={} | direct_overlay={}",
            display.renderer_info(),
            has_depth_buffer,
            renderer.gl().has_external_oes,
            renderer.gl().has_bgra_ext,
            carplay.has_importer(),
            camera.has_importer(),
            display.supports_direct_overlay()
        );

        Ok(Self {
            renderer,
            carplay,
            camera,
            camera_field: ReverseFieldPacer::default(),
            display,
            has_depth_buffer,
            profile_init: profile,
            profile_frames_logged: 0,
            frames_swapped: 0,
            post_warm_frames: 0,
        })
    }

    pub fn has_depth_buffer(&self) -> bool {
        self.has_depth_buffer
    }

    pub fn is_post_warm_ready(&self) -> bool {
        self.renderer.is_all_warmed() && self.post_warm_frames >= 1
    }

    pub fn is_drm_kms(&self) -> bool {
        self.display.backend() == DisplayBackendKind::DrmKms
    }

    pub fn display_backend(&self) -> DisplayBackendKind {
        self.display.backend()
    }

    pub fn display_width(&self) -> u32 {
        self.display.width()
    }

    pub fn display_height(&self) -> u32 {
        self.display.height()
    }

    pub fn drm_fd(&self) -> Option<RawFd> {
        self.display.drm_fd()
    }

    pub fn is_flip_pending(&self) -> bool {
        self.display.is_flip_pending()
    }

    pub fn has_pending_dmabuf(&self) -> bool {
        self.carplay.has_pending()
    }

    pub fn is_demand_carplay_host_ready(&self) -> bool {
        self.is_drm_kms()
            && self.is_post_warm_ready()
            && self.renderer.are_external_nv12_variants_warmed()
            && !self.renderer.has_stale_reverse_blur()
            && self.carplay.deferred_evicts_empty()
            && self.frames_swapped >= 4
            && self.dmabuf_stream_live()
    }

    pub fn is_direct_overlay_carplay_ready(&self) -> bool {
        self.carplay.is_direct_overlay_ready() && self.is_demand_carplay_host_ready()
    }

    pub fn is_direct_overlay_active(&self) -> bool {
        self.display.is_direct_overlay_active()
    }

    pub fn has_captured_reverse_exit_blur(&self) -> bool {
        self.renderer.has_captured_reverse_exit_blur()
    }

    pub fn drop_master(&mut self) -> Result<(), String> {
        self.carplay.on_drop_master();
        self.display.drop_master().map_err(|e| e.to_string())
    }

    pub fn reclaim_master(&mut self) -> Result<(), String> {
        self.display.reclaim_master().map_err(|e| e.to_string())?;
        self.carplay.on_reclaim_master(&mut self.display);
        Ok(())
    }

    pub fn warm_reverse_path(&mut self) {
        self.renderer.warm_reverse_path();
    }

    pub fn warm_home_fast_path(&mut self) {
        self.renderer.warm_home_fast_path();
    }

    pub fn warm_boot_veil_fast_path(&mut self) {
        self.renderer.warm_boot_veil_fast_path();
    }

    pub fn dmabuf_stream_live(&self) -> bool {
        self.carplay.stream_live()
    }

    pub fn register_dmabufs(
        &mut self,
        info: DmabufRegV2,
        fds: Vec<OwnedFd>,
        ipc: Option<&PacedDmabufClient>,
    ) {
        self.carplay
            .register(info, fds, ipc, &mut self.renderer, &mut self.display);
    }

    pub fn clear_dmabufs(&mut self, ipc: Option<&PacedDmabufClient>) -> bool {
        self.carplay
            .clear(ipc, &mut self.renderer, &mut self.display)
    }

    pub fn release_active_dmabufs(&mut self, ipc: Option<&PacedDmabufClient>) -> bool {
        self.carplay
            .release_active(ipc, &mut self.renderer, &mut self.display)
    }

    pub fn clear_dmabufs_preserving_blur(
        &mut self,
        ipc: Option<&PacedDmabufClient>,
        day_w: f32,
        defer_egl_destroy: bool,
    ) -> bool {
        self.carplay.clear_preserving_blur(
            ipc,
            day_w,
            defer_egl_destroy,
            &mut self.renderer,
            &mut self.display,
        )
    }

    pub fn reset_carplay_to_black(&mut self) {
        self.renderer.reset_carplay_to_black();
    }

    pub fn enqueue_dmabuf_present(
        &mut self,
        present: DmabufPresent,
        ipc: Option<&PacedDmabufClient>,
    ) -> bool {
        self.carplay.enqueue_present(present, ipc)
    }

    pub fn bind_pending_dmabuf(
        &mut self,
        ipc: Option<&PacedDmabufClient>,
        force_bind: bool,
    ) -> Option<u32> {
        self.carplay
            .bind_pending(ipc, force_bind, &mut self.renderer)
    }

    pub(super) fn sync_camera_deinterlace(&mut self) {
        self.renderer
            .set_reverse_deinterlace(self.camera_field.renderer_state());
    }

    pub fn set_camera_interlaced(&mut self, interlaced: bool) {
        self.camera_field.set_interlaced(interlaced);
        self.sync_camera_deinterlace();
    }

    pub fn camera_dmabuf_stream_live(&self) -> bool {
        self.camera.stream_live()
    }

    pub fn register_camera_dmabufs(
        &mut self,
        info: DmabufRegV2,
        fds: Vec<OwnedFd>,
        cam_ipc: Option<&PacedDmabufClient>,
    ) {
        self.camera_field.set_source_height(info.height);
        self.camera_field.reset();
        self.sync_camera_deinterlace();
        self.camera.register(info, fds, cam_ipc, &mut self.renderer);
    }

    pub fn clear_camera_dmabufs(&mut self, cam_ipc: Option<&PacedDmabufClient>) -> bool {
        self.camera_field.reset();
        self.sync_camera_deinterlace();
        self.camera.clear(cam_ipc, &mut self.renderer)
    }

    pub fn release_active_camera_dmabufs(&mut self, cam_ipc: Option<&PacedDmabufClient>) {
        self.camera_field.reset();
        self.sync_camera_deinterlace();
        self.camera.release_active(cam_ipc, &mut self.renderer);
    }

    pub fn enqueue_camera_dmabuf_present(
        &mut self,
        present: DmabufPresent,
        cam_ipc: Option<&PacedDmabufClient>,
    ) {
        self.camera.enqueue_present(present, cam_ipc);
    }

    pub fn camera_dmabuf_permanently_failed(&self) -> bool {
        self.camera.permanently_failed()
    }

    pub fn bind_pending_camera_dmabuf(
        &mut self,
        cam_ipc: Option<&PacedDmabufClient>,
    ) -> Option<u32> {
        let bound = self.camera.bind_pending(cam_ipc, &mut self.renderer);
        if bound.is_some() {
            self.camera_field.on_new_frame();
            self.sync_camera_deinterlace();
        }
        bound
    }

    pub fn upload_camera_bgra(&mut self, words: &[u32]) {
        self.camera_field.set_source_height(480);
        self.camera_field.on_new_frame();
        self.sync_camera_deinterlace();
        self.renderer.set_external_reverse_texture(None);
        self.renderer.upload_reverse_bgra_words(words);
    }

    pub fn upload_camera_rgb565(&mut self, width: u32, height: u32, rgb565_bytes: &[u8]) {
        self.camera_field.set_source_height(height);
        self.camera_field.on_new_frame();
        self.sync_camera_deinterlace();
        self.renderer.set_external_reverse_texture(None);
        self.renderer
            .upload_reverse_rgb565(width, height, rgb565_bytes);
    }

    pub fn clear_camera_to_black(&mut self) {
        self.camera_field.reset();
        self.sync_camera_deinterlace();
        self.renderer.reset_reverse_to_black();
    }
}

impl Drop for KodoGlesHost {
    fn drop(&mut self) {
        if self.display.is_flip_pending()
            && let Err(e) = self.display.wait_flip(Duration::from_millis(100))
        {
            gl_warn!("GREENLIGHT_WAIT_FLIP_ERR: phase=drop err={e}");
        }
        self.carplay.teardown(&mut self.renderer, &mut self.display);
        self.camera.teardown(&mut self.renderer);
    }
}

/// Only GL/EGL/CGL errors (`DisplayError::Gl`) can indicate a driver refusal of `depth_bits = 16`
/// (e.g., `eglChooseConfig` or FBO depth renderbuffer rejection). Transient DRM/KMS master races,
/// I/O errors, or library-load failures must propagate directly so `reopen_with_retries` retries
/// `depth_bits = 16` instead of silently downgrading the session to 2D.
#[inline]
pub(crate) fn is_depth_fallback_display_error(err: &DisplayError) -> bool {
    matches!(err, DisplayError::Gl(_))
}

pub(crate) fn open_display_with_depth_fallback_with<T, E: std::fmt::Display>(
    mut open_fn: impl FnMut(GlConfig) -> Result<T, E>,
    is_depth_fallback_err: impl Fn(&E) -> bool,
) -> Result<(T, bool), String> {
    match open_fn(KODO_3D_GL_CONFIG) {
        Ok(display) => Ok((display, true)),
        Err(e_depth) if is_depth_fallback_err(&e_depth) => {
            gl_warn!(
                "GREENLIGHT_KODO_DEPTH16_FALLBACK: GlDisplay::open_with_config(depth=16) failed ({e_depth}); retrying depth=0 (3D vehicle falls back to 2D art)"
            );
            let display = open_fn(KODO_2D_FALLBACK_GL_CONFIG).map_err(|e_fallback| {
                format!("depth16 open failed ({e_depth}); depth0 fallback failed ({e_fallback})")
            })?;
            Ok((display, false))
        }
        Err(e_other) => Err(format!("depth16 open failed ({e_other})")),
    }
}

fn open_display_with_depth_fallback() -> Result<(GlDisplay, bool), String> {
    open_display_with_depth_fallback_with(
        GlDisplay::open_with_config,
        is_depth_fallback_display_error,
    )
}

fn wait_for_etnaviv_render_node() -> Result<f64, String> {
    #[cfg(target_os = "linux")]
    {
        let in_sim_shm =
            std::env::var_os(mzd_protocol::ENV_SIM_DISPLAY_SHM).is_some_and(|v| !v.is_empty());
        if !in_sim_shm {
            let wait_t0 = Instant::now();
            while !Path::new(ETNAVIV_RENDER_NODE).exists()
                && wait_t0.elapsed() < Duration::from_millis(500)
            {
                thread::sleep(Duration::from_millis(5));
            }
            if !Path::new(ETNAVIV_RENDER_NODE).exists() {
                return Err(format!(
                    "{ETNAVIV_RENDER_NODE} not present after {} ms (etnaviv unavailable)",
                    wait_t0.elapsed().as_millis()
                ));
            }
            return Ok(wait_t0.elapsed().as_secs_f64() * 1000.0);
        }
    }
    Ok(0.0)
}

fn open_dmabuf_importers(
    display: &GlDisplay,
) -> (Option<EglDmabufImporter>, Option<EglDmabufImporter>) {
    #[cfg(target_os = "linux")]
    {
        if display.backend() == DisplayBackendKind::DrmKms
            && let Some(egl_dpy) = display.egl_display()
        {
            let main_imp = match unsafe { EglDmabufImporter::for_display(egl_dpy) } {
                Ok(imp) => Some(imp),
                Err(e) => {
                    gl_warn!("GREENLIGHT_KODO_DMABUF_INIT_WARN: {e} (falling back to SHM CarPlay)");
                    None
                }
            };
            let cam_imp = if main_imp.is_some() {
                match unsafe { EglDmabufImporter::for_display(egl_dpy) } {
                    Ok(imp) => Some(imp),
                    Err(e) => {
                        gl_warn!(
                            "GREENLIGHT_KODO_CAM_DMABUF_INIT_WARN: {e} (falling back to SHM Camera)"
                        );
                        None
                    }
                }
            } else {
                None
            };
            return (main_imp, cam_imp);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = display;
    (None, None)
}
