// SPDX-License-Identifier: GPL-3.0-or-later
//! Owned FMVSS 111 Reverse camera IPU2 IC (`RG16`) zero-copy DMABUF pool, strictly isolated from
//! CarPlay's DMABUF pool so CarPlay teardown can never evict live Reverse camera `EGLImageKHR`s.

use super::dmabuf_ipc::PacedDmabufClient;
use greenlight_kodo::renderer::gl::GLuint;
use greenlight_kodo::renderer::{KodoRenderer, ReverseDeinterlaceState};
use mzd_dmabuf_egl::{DmabufGeometry, DmabufSlotRing, EglDmabufImporter};
use mzd_protocol::{DmabufPresent, DmabufRegV2};
use std::os::fd::OwnedFd;

/// 60 Hz field-phase tracker for 30 Hz interlaced-BT (`V4L2_FIELD_INTERLACED_BT`) Reverse camera
/// feeds: presents Bottom Field (`0`, odd rows `1,3,5...`) on the VSync a fresh frame arrives and
/// flips to Top Field (`1`, even rows `0,2,4...`) on the subsequent 60 Hz VSync while the same
/// DMABUF remains displayed. Saturates at `1` across 29.97/60 cadence slips so motion never steps
/// backwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReverseFieldPacer {
    interlaced: bool,
    field_phase: u8,
    source_height: u16,
}

impl Default for ReverseFieldPacer {
    fn default() -> Self {
        Self {
            interlaced: false,
            field_phase: 0,
            source_height: 480,
        }
    }
}

impl ReverseFieldPacer {
    pub(crate) fn set_interlaced(&mut self, interlaced: bool) {
        self.interlaced = interlaced;
    }

    pub(crate) fn set_source_height(&mut self, height: u32) {
        if height == greenlight_kodo::SCREEN_H {
            self.source_height = height as u16;
        } else {
            if self.source_height != 0 {
                gl_warn!(
                    "CAMERA_DEINT_NON_480P_PASSTHROUGH: unsupported source height={height} (expected {}); disabling shader deinterlacing",
                    greenlight_kodo::SCREEN_H
                );
            }
            self.source_height = 0;
        }
    }

    pub(crate) fn on_new_frame(&mut self) {
        self.field_phase = 0;
    }

    pub(crate) fn reset(&mut self) {
        self.field_phase = 0;
    }

    pub(crate) fn on_reverse_vsync_swapped(&mut self) {
        self.field_phase = 1;
    }

    pub(crate) const fn renderer_state(self) -> ReverseDeinterlaceState {
        ReverseDeinterlaceState {
            enabled: self.interlaced,
            field_phase: self.field_phase,
            source_height: self.source_height,
        }
    }
}

/// Construct the FMVSS 111 Reverse camera IPU2 IC DMABUF slot ring (strict depth-1
/// latest-frame-wins, minimum latency).
pub(crate) fn new_camera_dmabuf_ring() -> DmabufSlotRing {
    DmabufSlotRing::new()
}

/// Private-field owner of the Reverse camera DMABUF ring, `EGLImageKHR` importer, and bind-error
/// fallback counter.
pub(super) struct CameraDmabufPool {
    importer: Option<EglDmabufImporter>,
    tex_ext: GLuint,
    ring: DmabufSlotRing,
    consec_bind_errs: u8,
}

impl CameraDmabufPool {
    pub(super) fn new(importer: Option<EglDmabufImporter>, tex_ext: GLuint) -> Self {
        Self {
            importer,
            tex_ext,
            ring: new_camera_dmabuf_ring(),
            consec_bind_errs: 0,
        }
    }

    pub(super) fn has_importer(&self) -> bool {
        self.importer.is_some()
    }

    pub(super) fn stream_live(&self) -> bool {
        self.ring.has_bound_frame() && self.importer.is_some()
    }

    pub(super) fn permanently_failed(&self) -> bool {
        self.consec_bind_errs >= 4
    }

    pub(super) fn register(
        &mut self,
        info: DmabufRegV2,
        fds: Vec<OwnedFd>,
        cam_ipc: Option<&PacedDmabufClient>,
        renderer: &mut KodoRenderer,
    ) {
        renderer.set_external_reverse_texture(None);
        self.consec_bind_errs = 0;
        let geom = DmabufGeometry::from(info);
        let tr = self.ring.register(geom, fds);
        // CRITICAL ORDER: destroy old EGLImages BEFORE dropping `tr.old_fds`!
        if let Some(ref mut imp) = self.importer {
            imp.evict_generation(tr.old_generation);
        }
        if let Some(ipc) = cam_ipc {
            for idx in tr.release_indices {
                ipc.send_release(idx);
            }
        }
        drop(tr.old_fds);
        gl_log!(
            "GREENLIGHT_KODO_CAM_DMABUF_REGISTERED: count={} {}x{} stride={} format={}",
            self.ring.slot_count(),
            info.width,
            info.height,
            info.y_stride,
            geom.format_name()
        );
    }

    pub(super) fn clear(
        &mut self,
        cam_ipc: Option<&PacedDmabufClient>,
        renderer: &mut KodoRenderer,
    ) -> bool {
        let was_live = self.ring.is_live();
        renderer.reset_reverse_to_black();
        self.consec_bind_errs = 0;
        let tr = self.ring.clear();
        // CRITICAL ORDER: destroy EGLImages BEFORE dropping `tr.old_fds`!
        if let Some(ref mut imp) = self.importer {
            imp.clear();
        }
        if let Some(ipc) = cam_ipc {
            for idx in tr.release_indices {
                ipc.send_release(idx);
            }
        }
        drop(tr.old_fds);
        was_live
    }

    pub(super) fn release_active(
        &mut self,
        cam_ipc: Option<&PacedDmabufClient>,
        renderer: &mut KodoRenderer,
    ) {
        if !self.ring.has_any_tracked() {
            return;
        }
        renderer.reset_reverse_to_black();
        let released = self.ring.release_active_buffers();
        if let Some(ipc) = cam_ipc {
            for idx in released {
                ipc.send_release(idx);
            }
        }
    }

    pub(super) fn enqueue_present(
        &mut self,
        present: DmabufPresent,
        cam_ipc: Option<&PacedDmabufClient>,
    ) {
        if let Some(dropped) = self.ring.enqueue_present(present)
            && let Some(ipc) = cam_ipc
        {
            ipc.send_release(dropped);
        }
    }

    pub(super) fn bind_pending(
        &mut self,
        cam_ipc: Option<&PacedDmabufClient>,
        renderer: &mut KodoRenderer,
    ) -> Option<u32> {
        let importer = self.importer.as_mut()?;
        let pending = self.ring.peek_pending()?;
        match importer.bind_frame(pending.generation, &pending.frame, self.tex_ext) {
            Ok(target) => {
                self.consec_bind_errs = 0;
                self.ring.commit_bound(pending.slot_index);
                renderer
                    .set_external_reverse_texture(Some((self.tex_ext, target.is_external_oes())));
                Some(pending.slot_index)
            }
            Err(e) => {
                self.consec_bind_errs = self.consec_bind_errs.saturating_add(1);
                gl_warn!(
                    "GREENLIGHT_KODO_CAM_DMABUF_BIND_ERR(idx={}): {e}",
                    pending.slot_index
                );
                if let Some(bad_idx) = self.ring.reject_pending(pending.slot_index)
                    && let Some(ipc) = cam_ipc
                {
                    ipc.send_release(bad_idx);
                }
                None
            }
        }
    }

    pub(super) fn on_post_vsync_swap(&mut self, cam_ipc: Option<&PacedDmabufClient>) {
        let (cam_retired, cam_count) = self.ring.on_post_vsync_swap();
        if let Some(ipc) = cam_ipc {
            for &released_idx in &cam_retired[..cam_count] {
                ipc.send_release(released_idx);
            }
        }
    }

    /// Tear down cached `EGLImageKHR` handles, external GL texture, and `OwnedFd` ring strictly
    /// in safe EGL/GL order while the GL context is still current.
    pub(super) fn teardown(&mut self, renderer: &mut KodoRenderer) {
        renderer.set_external_reverse_texture(None);
        if let Some(ref mut imp) = self.importer {
            imp.clear();
        }
        self.consec_bind_errs = 0;
        if self.tex_ext != 0 {
            unsafe {
                (renderer.gl().delete_textures)(1, &self.tex_ext);
            }
            self.tex_ext = 0;
        }
        let _ = self.ring.clear();
    }
}
