// SPDX-License-Identifier: GPL-3.0-or-later
//! Owned CarPlay CODA960 DMABUF pool, zero-GPU `DP-FG` atomic `NV12` direct-overlay lifecycle,
//! deferred transition eviction, and staggered external-OES NV12 shader pre-warming.

use super::dmabuf_ipc::{PacedDmabufClient, should_skip_dmabuf_rebind};
use greenlight_kodo::renderer::KodoRenderer;
use greenlight_kodo::renderer::gl::GLuint;
use mzd_display::{
    DRM_FORMAT_NV12, DirectOverlaySlotDesc, FlipSubmission, GlDisplay, SwapTelemetry,
};
use mzd_dmabuf_egl::{
    DmabufFrameDesc, DmabufGeometry, DmabufSlotRing, EglDmabufImporter, TextureTarget,
};
use mzd_protocol::{DmabufPresent, DmabufRegV2};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::time::Duration;

/// Calm-frame spacing between NV12 EGLImage bind and individual external-OES shader pre-warms
/// while awake on Home/CarPlay so Home's animated radio waves never see back-to-back GPU bursts
/// (zero cooldown during Door-Open Stealth Pre-Wake while LVDS is dark!).
const NV12_WARM_AWAKE_COOLDOWN_FRAMES: u8 = 4;

/// Depth-2 bounded pending policy for CarPlay CODA960 DMABUF frames: absorbs 2-frame wireless
/// 2.4 GHz H.264 burst arrivals before VSync at zero GPU cost (`DP-FG` direct scanout), cutting
/// live-silicon CarPlay display drops 6x (12 down to 0-2 frames across 520-636 frame drags,
/// lifting coast to 58.5-60.7 fps with 0 missed VSyncs) while keeping CODA960 CMA slots strictly
/// bounded and leaving the Reverse camera ring strictly depth-1 for minimum FMVSS-111 latency.
pub(crate) const CARPLAY_DMABUF_MAX_PENDING: usize = 2;

/// Construct CarPlay's CODA960 DMABUF slot ring (depth-2 bounded FIFO, drop-oldest on overflow).
pub(crate) fn new_carplay_dmabuf_ring() -> DmabufSlotRing {
    DmabufSlotRing::with_max_pending(CARPLAY_DMABUF_MAX_PENDING)
}

/// Pure geometry gate for zero-GPU `DP-FG` atomic `NV12` direct scanout:
/// requires exact `800x480` (matching display surface) linear `DRM_FORMAT_NV12` with full-frame
/// crop so non-native resolutions or cropped streams transparently fall back to GLES2 scaling.
#[inline]
pub(crate) const fn is_direct_overlay_geometry_supported(
    geom: DmabufGeometry,
    display_w: u32,
    display_h: u32,
) -> bool {
    let full_crop = geom.crop.x == 0
        && geom.crop.y == 0
        && (geom.crop.width == 0 || geom.crop.width == geom.width)
        && (geom.crop.height == 0 || geom.crop.height == geom.height);
    geom.resolved_fourcc() == DRM_FORMAT_NV12
        && geom.width > 0
        && geom.height > 0
        && geom.width == display_w
        && geom.height == display_h
        && full_crop
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Nv12PrewarmAction {
    #[default]
    Idle,
    BindSlot0Only,
    WarmNextVariant,
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Nv12PrewarmPacer {
    bound_gen: Option<u64>,
    cooldown_frames: u8,
}

impl Nv12PrewarmPacer {
    pub(crate) fn reset(&mut self) {
        self.bound_gen = None;
        self.cooldown_frames = 0;
    }

    pub(crate) fn next_action(
        &mut self,
        pool_gen: Option<u64>,
        stealth_dark: bool,
    ) -> Nv12PrewarmAction {
        if !stealth_dark && self.cooldown_frames > 0 {
            self.cooldown_frames -= 1;
            return Nv12PrewarmAction::Idle;
        }
        let action = match pool_gen {
            Some(g) if self.bound_gen != Some(g) => {
                self.bound_gen = Some(g);
                Nv12PrewarmAction::BindSlot0Only
            }
            _ => Nv12PrewarmAction::WarmNextVariant,
        };
        self.cooldown_frames = if stealth_dark {
            0
        } else {
            NV12_WARM_AWAKE_COOLDOWN_FRAMES
        };
        action
    }
}

/// Exclusive registration state for the hardware `DP-FG` atomic `NV12` overlay pool.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum DirectOverlayPool {
    #[default]
    Unavailable,
    Ready,
    FailedThisPool,
}

impl DirectOverlayPool {
    pub(super) const fn is_ready(self) -> bool {
        matches!(self, Self::Ready)
    }

    pub(super) fn on_drop_master(&mut self) {
        *self = Self::Unavailable;
    }
}

/// Outcome of attempting an asynchronous zero-GPU `DP-FG` atomic `NV12` overlay flip.
pub(super) enum DirectOverlayFlipOutcome {
    NotReady,
    Completed {
        slot_index: u32,
        telem: SwapTelemetry,
    },
    Pending {
        slot_index: u32,
    },
}

/// Private-field owner of CarPlay's CODA960 DMABUF ring, `EGLImageKHR` cache, `DP-FG` overlay
/// registration, deferred generation evictions, and NV12 shader pre-warming.
pub(super) struct CarPlayDmabufPool {
    importer: Option<EglDmabufImporter>,
    tex_ext: GLuint,
    ring: DmabufSlotRing,
    slot_raw_fds: Vec<RawFd>,
    overlay_pool: DirectOverlayPool,
    needs_gles_resync: bool,
    deferred_evicts: Vec<(u64, Vec<OwnedFd>)>,
    prewarm_slot0: Option<(u64, DmabufFrameDesc)>,
    nv12_pacer: Nv12PrewarmPacer,
}

impl CarPlayDmabufPool {
    pub(super) fn new(importer: Option<EglDmabufImporter>, tex_ext: GLuint) -> Self {
        Self {
            importer,
            tex_ext,
            ring: new_carplay_dmabuf_ring(),
            slot_raw_fds: Vec::new(),
            overlay_pool: DirectOverlayPool::Unavailable,
            needs_gles_resync: false,
            deferred_evicts: Vec::new(),
            prewarm_slot0: None,
            nv12_pacer: Nv12PrewarmPacer::default(),
        }
    }

    pub(super) fn has_importer(&self) -> bool {
        self.importer.is_some()
    }

    pub(super) fn has_pending(&self) -> bool {
        self.ring.peek_pending().is_some()
    }

    pub(super) fn has_bound_frame(&self) -> bool {
        self.ring.has_bound_frame()
    }

    pub(super) fn deferred_evicts_empty(&self) -> bool {
        self.deferred_evicts.is_empty()
    }

    pub(super) fn stream_live(&self) -> bool {
        self.ring.has_bound_frame() && self.importer.is_some()
    }

    pub(super) const fn is_direct_overlay_ready(&self) -> bool {
        self.overlay_pool.is_ready()
    }

    pub(super) fn on_drop_master(&mut self) {
        self.overlay_pool.on_drop_master();
    }

    pub(super) fn on_reclaim_master(&mut self, display: &mut GlDisplay) {
        if self.ring.is_live() && !self.slot_raw_fds.is_empty() {
            self.register_direct_overlay_from_ring(display);
        }
    }

    fn clear_direct_overlay_state(&mut self, display: &mut GlDisplay) {
        display.clear_direct_overlay_pool();
        self.overlay_pool = DirectOverlayPool::Unavailable;
        self.needs_gles_resync = false;
    }

    fn register_direct_overlay_from_ring(&mut self, display: &mut GlDisplay) {
        self.overlay_pool = DirectOverlayPool::Unavailable;
        if !display.supports_direct_overlay() || self.slot_raw_fds.is_empty() {
            return;
        }
        let Some(geom) = self.ring.geometry() else {
            return;
        };
        if !is_direct_overlay_geometry_supported(geom, display.width(), display.height()) {
            return;
        }
        let slots: Vec<DirectOverlaySlotDesc> = self
            .slot_raw_fds
            .iter()
            .map(|&dmabuf_fd| DirectOverlaySlotDesc {
                dmabuf_fd,
                width: geom.width,
                height: geom.height,
                fourcc: DRM_FORMAT_NV12,
                y_stride: geom.y_stride,
                u_offset: geom.u_offset,
                uv_stride: geom.uv_stride,
            })
            .collect();
        match display.register_direct_overlay_pool(&slots) {
            Ok(true) => {
                self.overlay_pool = DirectOverlayPool::Ready;
                gl_log!(
                    "GREENLIGHT_KODO_DIRECT_OVERLAY_READY: slots={} {}x{} NV12",
                    slots.len(),
                    geom.width,
                    geom.height
                );
            }
            Ok(false) => {}
            Err(e) => {
                gl_warn!("GREENLIGHT_KODO_DIRECT_OVERLAY_REG_ERR: {e} (using GLES2 CarPlay)");
            }
        }
    }

    /// Ensure GLES2 `tex_ext` is bound to the exact slot last displayed by zero-GPU `DP-FG`
    /// direct scanout before any GLES2 render or Kawase blur snapshot.
    pub(super) fn ensure_gles_synced(&mut self, renderer: &mut KodoRenderer) {
        if !self.needs_gles_resync {
            return;
        }
        self.needs_gles_resync = false;
        let Some((slot_idx, _)) = self.ring.displayed() else {
            return;
        };
        let Some(geometry) = self.ring.geometry() else {
            return;
        };
        let Some(&dmabuf_fd) = self.slot_raw_fds.get(slot_idx as usize) else {
            return;
        };
        let Some(ref mut importer) = self.importer else {
            return;
        };
        let frame = DmabufFrameDesc {
            dmabuf_fd,
            geometry,
        };
        match importer.bind_frame(self.ring.generation(), &frame, self.tex_ext) {
            Ok(target) => {
                renderer
                    .set_external_carplay_texture(Some((self.tex_ext, target.is_external_oes())));
            }
            Err(e) => {
                gl_warn!("GREENLIGHT_KODO_DIRECT_OVERLAY_GLES_RESYNC_ERR(slot={slot_idx}): {e}");
            }
        }
    }

    /// Destroy any deferred CarPlay DMABUF `EGLImageKHR` handles strictly BEFORE closing their
    /// `OwnedFd`s. Safe to call repeatedly; no-op when empty.
    pub(super) fn flush_deferred_evicts(&mut self) {
        if self.deferred_evicts.is_empty() {
            return;
        }
        for (old_gen, old_fds) in self.deferred_evicts.drain(..) {
            if let Some(ref mut imp) = self.importer {
                imp.evict_generation(old_gen);
            }
            drop(old_fds);
        }
    }

    fn wait_pending_flip_before_mutation(display: &mut GlDisplay, phase: &str) {
        if display.is_flip_pending()
            && let Err(e) = display.wait_flip(Duration::from_millis(100))
        {
            gl_warn!("GREENLIGHT_WAIT_FLIP_ERR: phase={phase} err={e}");
        }
    }

    fn send_release_indices(ipc: Option<&PacedDmabufClient>, indices: &[u32]) {
        if let Some(ipc) = ipc {
            for &idx in indices {
                ipc.send_release(idx);
            }
        }
    }

    pub(super) fn register(
        &mut self,
        info: DmabufRegV2,
        fds: Vec<OwnedFd>,
        ipc: Option<&PacedDmabufClient>,
        renderer: &mut KodoRenderer,
        display: &mut GlDisplay,
    ) {
        Self::wait_pending_flip_before_mutation(display, "register_dmabufs");
        // CRITICAL ORDER: disable DP-FG & release prior KMS overlay FBs BEFORE releasing
        // prior VPU buffer indices or closing `old_fds`!
        self.clear_direct_overlay_state(display);
        self.prewarm_slot0 = None;
        self.nv12_pacer.reset();
        self.flush_deferred_evicts();
        renderer.set_external_carplay_texture(None);
        let geom = DmabufGeometry::from(info);
        self.slot_raw_fds = fds.iter().map(AsRawFd::as_raw_fd).collect();
        let slot0_fd = self.slot_raw_fds.first().copied();
        let tr = self.ring.register(geom, fds);
        if geom.texture_target() == TextureTarget::ExternalOes
            && let Some(dmabuf_fd) = slot0_fd
        {
            self.prewarm_slot0 = Some((
                tr.new_generation,
                DmabufFrameDesc {
                    dmabuf_fd,
                    geometry: geom,
                },
            ));
        }
        // CRITICAL ORDER: destroy old EGLImages BEFORE dropping `tr.old_fds`!
        if let Some(ref mut imp) = self.importer {
            imp.evict_generation(tr.old_generation);
        }
        Self::send_release_indices(ipc, &tr.release_indices);
        drop(tr.old_fds);
        self.register_direct_overlay_from_ring(display);
        gl_log!(
            "GREENLIGHT_KODO_DMABUF_REGISTERED: count={} {}x{} stride={} format={} direct_overlay={}",
            self.ring.slot_count(),
            info.width,
            info.height,
            info.y_stride,
            geom.format_name(),
            self.overlay_pool.is_ready()
        );
    }

    pub(super) fn clear(
        &mut self,
        ipc: Option<&PacedDmabufClient>,
        renderer: &mut KodoRenderer,
        display: &mut GlDisplay,
    ) -> bool {
        Self::wait_pending_flip_before_mutation(display, "clear_dmabufs");
        self.clear_direct_overlay_state(display);
        self.prewarm_slot0 = None;
        self.nv12_pacer.reset();
        let was_live = self.ring.is_live();
        renderer.reset_carplay_to_black();
        self.flush_deferred_evicts();
        self.detach_ring(ipc, display);
        was_live
    }

    pub(super) fn clear_preserving_blur(
        &mut self,
        ipc: Option<&PacedDmabufClient>,
        day_w: f32,
        defer_egl_destroy: bool,
        renderer: &mut KodoRenderer,
        display: &mut GlDisplay,
    ) -> bool {
        if !self.ring.is_live() {
            return false;
        }
        Self::wait_pending_flip_before_mutation(display, "clear_dmabufs_preserving_blur");
        self.ensure_gles_synced(renderer);
        self.prewarm_slot0 = None;
        self.nv12_pacer.reset();
        renderer.snapshot_carplay_blur_before_detach(day_w);
        self.clear_direct_overlay_state(display);
        renderer.set_external_carplay_texture(None);
        if defer_egl_destroy && self.importer.is_some() {
            self.flush_deferred_evicts();
            self.slot_raw_fds.clear();
            let tr = self.ring.clear();
            Self::send_release_indices(ipc, &tr.release_indices);
            self.deferred_evicts.push((tr.old_generation, tr.old_fds));
        } else {
            self.flush_deferred_evicts();
            self.detach_ring(ipc, display);
        }
        true
    }

    fn detach_ring(&mut self, ipc: Option<&PacedDmabufClient>, display: &mut GlDisplay) {
        self.clear_direct_overlay_state(display);
        self.prewarm_slot0 = None;
        self.nv12_pacer.reset();
        self.slot_raw_fds.clear();
        let tr = self.ring.clear();
        // CRITICAL ORDER: destroy EGLImages BEFORE dropping `tr.old_fds`!
        if let Some(ref mut imp) = self.importer {
            imp.clear();
        }
        Self::send_release_indices(ipc, &tr.release_indices);
        drop(tr.old_fds);
    }

    pub(super) fn enqueue_present(
        &mut self,
        present: DmabufPresent,
        ipc: Option<&PacedDmabufClient>,
    ) -> bool {
        if let Some(dropped) = self.ring.enqueue_present(present) {
            if let Some(ipc) = ipc {
                ipc.send_release(dropped);
            }
            true
        } else {
            false
        }
    }

    pub(super) fn bind_pending(
        &mut self,
        ipc: Option<&PacedDmabufClient>,
        force_bind: bool,
        renderer: &mut KodoRenderer,
    ) -> Option<u32> {
        if should_skip_dmabuf_rebind(
            self.ring.has_bound_frame(),
            renderer.should_skip_bg_carplay_bind(),
            force_bind,
        ) {
            return None;
        }
        let importer = self.importer.as_mut()?;
        let pending = self.ring.peek_pending()?;
        match importer.bind_frame(pending.generation, &pending.frame, self.tex_ext) {
            Ok(target) => {
                self.prewarm_slot0 = None;
                self.needs_gles_resync = false;
                self.ring.commit_bound(pending.slot_index);
                renderer
                    .set_external_carplay_texture(Some((self.tex_ext, target.is_external_oes())));
                Some(pending.slot_index)
            }
            Err(e) => {
                gl_warn!(
                    "GREENLIGHT_KODO_DMABUF_BIND_ERR(idx={}): {e}",
                    pending.slot_index
                );
                if let Some(bad_idx) = self.ring.reject_pending(pending.slot_index)
                    && let Some(ipc) = ipc
                {
                    ipc.send_release(bad_idx);
                }
                None
            }
        }
    }

    pub(super) fn begin_direct_overlay_flip(
        &mut self,
        display: &mut GlDisplay,
    ) -> Result<DirectOverlayFlipOutcome, String> {
        if !self.overlay_pool.is_ready() {
            return Ok(DirectOverlayFlipOutcome::NotReady);
        }
        let Some(pending) = self.ring.peek_pending() else {
            return Ok(DirectOverlayFlipOutcome::NotReady);
        };
        let slot_idx = pending.slot_index as usize;
        if slot_idx >= self.slot_raw_fds.len() {
            return Ok(DirectOverlayFlipOutcome::NotReady);
        }
        match display.begin_direct_overlay_flip(slot_idx) {
            Ok(FlipSubmission::Completed(telem)) => {
                self.prewarm_slot0 = None;
                self.ring.commit_bound(pending.slot_index);
                self.needs_gles_resync = true;
                Ok(DirectOverlayFlipOutcome::Completed {
                    slot_index: pending.slot_index,
                    telem,
                })
            }
            Ok(FlipSubmission::Pending) => {
                self.prewarm_slot0 = None;
                self.ring.commit_bound(pending.slot_index);
                self.needs_gles_resync = true;
                Ok(DirectOverlayFlipOutcome::Pending {
                    slot_index: pending.slot_index,
                })
            }
            Err(e) => {
                gl_warn!(
                    "GREENLIGHT_KODO_DIRECT_OVERLAY_FLIP_ERR(slot={slot_idx}): {e} (falling back to GLES2)"
                );
                self.clear_direct_overlay_state(display);
                self.overlay_pool = DirectOverlayPool::FailedThisPool;
                Err(e.to_string())
            }
        }
    }

    pub(super) fn on_post_vsync_swap(&mut self, ipc: Option<&PacedDmabufClient>) {
        let (retired, count) = self.ring.on_post_vsync_swap();
        Self::send_release_indices(ipc, &retired[..count]);
    }

    pub(super) fn warm_next_live_nv12_variant(&mut self, renderer: &mut KodoRenderer) -> bool {
        if self.nv12_pacer.next_action(None, false) == Nv12PrewarmAction::WarmNextVariant {
            return renderer.warm_next_external_nv12_variant();
        }
        false
    }

    pub(super) fn warm_next_registered_nv12_slot0(
        &mut self,
        stealth_dark: bool,
        renderer: &mut KodoRenderer,
    ) -> bool {
        if self.ring.has_bound_frame() {
            return false;
        }
        let Some((pool_gen, frame_desc)) = self.prewarm_slot0 else {
            return false;
        };
        if !(self.ring.is_live() && self.ring.generation() == pool_gen) {
            return false;
        }
        let Some(ref mut importer) = self.importer else {
            self.prewarm_slot0 = None;
            self.nv12_pacer.reset();
            return false;
        };
        let warm_variant = match self.nv12_pacer.next_action(Some(pool_gen), stealth_dark) {
            Nv12PrewarmAction::Idle => return false,
            Nv12PrewarmAction::BindSlot0Only => false,
            Nv12PrewarmAction::WarmNextVariant => true,
        };
        match importer.bind_frame(pool_gen, &frame_desc, self.tex_ext) {
            Ok(target) if target.is_external_oes() => {
                if warm_variant {
                    let ran = renderer.warm_next_external_nv12_variant_with_tex(self.tex_ext);
                    if renderer.are_external_nv12_variants_warmed() {
                        self.prewarm_slot0 = None;
                    }
                    return ran;
                }
                true
            }
            Ok(_) => {
                self.prewarm_slot0 = None;
                self.nv12_pacer.reset();
                false
            }
            Err(e) => {
                gl_warn!("GREENLIGHT_KODO_NV12_PREWARM_ERR: {e}");
                self.prewarm_slot0 = None;
                self.nv12_pacer.reset();
                false
            }
        }
    }

    /// Tear down `DP-FG` overlay FBs, deferred/cached `EGLImageKHR` handles, GL external texture,
    /// and `OwnedFd` ring strictly in safe EGL/DRM order while the GL context is still current.
    pub(super) fn teardown(&mut self, renderer: &mut KodoRenderer, display: &mut GlDisplay) {
        self.clear_direct_overlay_state(display);
        self.slot_raw_fds.clear();
        self.prewarm_slot0 = None;
        self.nv12_pacer.reset();
        renderer.set_external_carplay_texture(None);
        self.flush_deferred_evicts();
        if let Some(ref mut imp) = self.importer {
            imp.clear();
        }
        if self.tex_ext != 0 {
            unsafe {
                (renderer.gl().delete_textures)(1, &self.tex_ext);
            }
            self.tex_ext = 0;
        }
        // Destroy EGLImages & overlay FBs above strictly BEFORE clearing `OwnedFd`-backed ring!
        let _ = self.ring.clear();
    }
}
