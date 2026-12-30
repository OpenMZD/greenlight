// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure CarPlay DMABUF ring sizing, `DP-FG` direct-overlay geometry/state, staggered NV12
//! shader pre-warming, unregistered-pool warning guard, and testable display/renderer ops.

use super::dmabuf_ipc::PacedDmabufClient;
use greenlight_kodo::renderer::KodoRenderer;
use greenlight_kodo::renderer::gl::GLuint;
use mzd_display::{DRM_FORMAT_NV12, DirectOverlaySlotDesc, GlDisplay};
use mzd_dmabuf_egl::{DmabufGeometry, DmabufSlotRing};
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
        telem: mzd_display::SwapTelemetry,
    },
    Pending {
        slot_index: u32,
    },
}

/// Build validated `DRM_FORMAT_NV12` direct-overlay slot descriptors for `DP-FG` registration.
pub(super) fn build_direct_overlay_slots(
    supports_direct_overlay: bool,
    geom: Option<DmabufGeometry>,
    slot_raw_fds: &[std::os::fd::RawFd],
    display_w: u32,
    display_h: u32,
) -> Option<(DmabufGeometry, Vec<DirectOverlaySlotDesc>)> {
    if !supports_direct_overlay || slot_raw_fds.is_empty() {
        return None;
    }
    let geom = geom?;
    if !is_direct_overlay_geometry_supported(geom, display_w, display_h) {
        return None;
    }
    let slots = slot_raw_fds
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
    Some((geom, slots))
}

pub(super) fn apply_direct_overlay_reg_result(
    overlay_pool: &mut DirectOverlayPool,
    geom: DmabufGeometry,
    slot_count: usize,
    res: Result<bool, impl std::fmt::Display>,
) {
    match res {
        Ok(true) => {
            *overlay_pool = DirectOverlayPool::Ready;
            gl_log!(
                "GREENLIGHT_KODO_DIRECT_OVERLAY_READY: slots={} {}x{} NV12",
                slot_count,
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

/// Single-shot per-unregistered-epoch warning guard for `DMABUF_CMD_PRESENT` arriving while no
/// CarPlay DMABUF slot pool is registered, ensuring pool desyncs are never silent without
/// spamming 60 fps logs.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct UnregisteredPresentGuard {
    warned: bool,
}

impl UnregisteredPresentGuard {
    pub(super) fn reset(&mut self) {
        self.warned = false;
    }

    pub(super) fn note_present_without_pool(&mut self, buf_idx: u32, seq: u32) -> bool {
        if self.warned {
            return false;
        }
        self.warned = true;
        gl_warn!(
            "GREENLIGHT_KODO_DMABUF_PRESENT_WITHOUT_POOL: buf_idx={buf_idx} seq={seq} (pool unregistered; releasing buffer)"
        );
        true
    }

    #[cfg(test)]
    pub(super) const fn has_warned(&self) -> bool {
        self.warned
    }
}

/// Display, renderer, and release-IPC seam for `CarPlayDmabufPool` register/release ordering.
pub(super) trait CarPlayPoolOps {
    fn wait_pending_flip(&mut self, phase: &str);
    fn is_direct_overlay_active(&self) -> bool;
    fn clear_direct_overlay_pool(&mut self);
    fn supports_direct_overlay(&self) -> bool;
    fn display_size(&self) -> (u32, u32);
    fn register_direct_overlay_pool(
        &mut self,
        slots: &[DirectOverlaySlotDesc],
    ) -> Result<bool, String>;
    fn set_external_carplay_texture(&mut self, tex: Option<(GLuint, bool)>);
    fn reset_carplay_to_black(&mut self);
    fn send_release(&mut self, buf_idx: u32);
}

pub(super) struct LiveCarPlayPoolOps<'a> {
    pub(super) ipc: Option<&'a PacedDmabufClient>,
    pub(super) renderer: &'a mut KodoRenderer,
    pub(super) display: &'a mut GlDisplay,
}

impl CarPlayPoolOps for LiveCarPlayPoolOps<'_> {
    fn wait_pending_flip(&mut self, phase: &str) {
        if self.display.is_flip_pending()
            && let Err(e) = self.display.wait_flip(Duration::from_millis(100))
        {
            gl_warn!("GREENLIGHT_WAIT_FLIP_ERR: phase={phase} err={e}");
        }
    }

    fn is_direct_overlay_active(&self) -> bool {
        self.display.is_direct_overlay_active()
    }

    fn clear_direct_overlay_pool(&mut self) {
        self.display.clear_direct_overlay_pool();
    }

    fn supports_direct_overlay(&self) -> bool {
        self.display.supports_direct_overlay()
    }

    fn display_size(&self) -> (u32, u32) {
        (self.display.width(), self.display.height())
    }

    fn register_direct_overlay_pool(
        &mut self,
        slots: &[DirectOverlaySlotDesc],
    ) -> Result<bool, String> {
        self.display
            .register_direct_overlay_pool(slots)
            .map_err(|e| e.to_string())
    }

    fn set_external_carplay_texture(&mut self, tex: Option<(GLuint, bool)>) {
        self.renderer.set_external_carplay_texture(tex);
    }

    fn reset_carplay_to_black(&mut self) {
        self.renderer.reset_carplay_to_black();
    }

    fn send_release(&mut self, buf_idx: u32) {
        if let Some(ipc) = self.ipc {
            ipc.send_release(buf_idx);
        }
    }
}
