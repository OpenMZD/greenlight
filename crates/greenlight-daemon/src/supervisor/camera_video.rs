// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-copy IPU2 `camera.sock` DMABUF draining & binding, read-only `/run/mzd/camera.shm`
//! fallback, Reverse camera signal arbitration, and Auto Pearl/Night right-edge luma sampling.

use super::FrameClock;
use super::carplay_video::sample_bgra_right_edge_luma;
use super::ctx::SupervisorCtx;
use super::display_backend::DisplayBackend;
use super::screen_label;
use crate::kodo_host::PacedDmabufClient;
use greenlight_compositor::projection_shm::{self, ProjectionHeader, ShmPixelFormat};
use greenlight_compositor::ui::{SCREEN_H, SCREEN_W};
use greenlight_kodo::state::{KodoInput, ReverseExitPhase, Screen};
use greenlight_recorder::FlightEvent;
use mzd_dmabuf_egl::DmabufIpcEvent;
use mzd_protocol::StateSnapshot;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(super) const CAM_SHM_RETRY_INTERVAL: Duration = Duration::from_millis(500);

/// Resolve `(locked, warming_up)` for Reverse camera presentation across DMABUF and SHM paths.
pub(super) const fn resolve_reverse_camera_signal(
    last_cam_ipc_sig: Option<u8>,
    snap_camera_sig_state: u8,
    cam_ipc_connected: bool,
    cam_dmabuf_live: bool,
    cam_shm_active_locked: bool,
) -> (bool, bool) {
    let explicit_sig = match last_cam_ipc_sig {
        Some(s) => Some(s),
        None if snap_camera_sig_state > 0 => Some(snap_camera_sig_state),
        None => None,
    };
    if matches!(explicit_sig, Some(1)) {
        return (false, true);
    }
    let locked = if cam_ipc_connected {
        cam_dmabuf_live && matches!(explicit_sig, Some(2) | None)
    } else {
        match explicit_sig {
            Some(2) => true,
            _ => cam_dmabuf_live || cam_shm_active_locked,
        }
    };
    let warming = !locked;
    (locked, warming)
}

pub(super) fn sample_rgb565_right_edge_luma(
    src_w: u32,
    src_h: u32,
    rgb565_bytes: &[u8],
) -> Option<u8> {
    let w = src_w as usize;
    let h = src_h as usize;
    if w < 16 || h < 16 || rgb565_bytes.len() < w * h * 2 {
        return None;
    }
    let x0 = (w * 680) / 800;
    let x1 = ((w * 780) / 800).min(w);
    let y0 = (h * 140) / 480;
    let y1 = ((h * 340) / 480).min(h);
    let mut sum: u64 = 0;
    let mut cnt: u64 = 0;
    for y in (y0..y1).step_by(4) {
        let row = y * w * 2;
        for x in (x0..x1).step_by(4) {
            let off = row + x * 2;
            let p565 = u16::from_le_bytes([rgb565_bytes[off], rgb565_bytes[off + 1]]);
            let r = u32::from((p565 >> 11) & 0x1f) * 255 / 31;
            let g = u32::from((p565 >> 5) & 0x3f) * 255 / 63;
            let b = u32::from(p565 & 0x1f) * 255 / 31;
            sum += u64::from((r * 77 + g * 150 + b * 29) >> 8);
            cnt += 1;
        }
    }
    (cnt > 0).then(|| (sum / cnt).min(255) as u8)
}

pub(super) fn rgb565_to_bgra8888_nearest(
    src_w: u32,
    src_h: u32,
    rgb565_bytes: &[u8],
    dst: &mut [u32],
) {
    let sw = src_w as usize;
    let sh = src_h as usize;
    if sw == 0 || sh == 0 || rgb565_bytes.len() < sw * sh * 2 || dst.len() < SCREEN_W * SCREEN_H {
        return;
    }
    for y in 0..SCREEN_H {
        let sy = (y * sh) / SCREEN_H;
        let srow = sy * sw * 2;
        let drow = y * SCREEN_W;
        for x in 0..SCREEN_W {
            let sx = (x * sw) / SCREEN_W;
            let off = srow + sx * 2;
            let p565 = u16::from_le_bytes([rgb565_bytes[off], rgb565_bytes[off + 1]]);
            let r = u32::from((p565 >> 11) & 0x1f) * 255 / 31;
            let g = u32::from((p565 >> 5) & 0x3f) * 255 / 63;
            let b = u32::from(p565 & 0x1f) * 255 / 31;
            dst[drow + x] = 0xff00_0000 | (r << 16) | (g << 8) | b;
        }
    }
}

/// Persistent Reverse camera surface & signal state held across ticks inside [`SupervisorCtx`].
pub(super) struct CameraVideoState {
    pub(super) shm_path: PathBuf,
    pub(super) last_shm_retry: Option<Instant>,
    pub(super) last_cam_seq: u32,
    pub(super) cam_has_frame: bool,
    pub(super) last_cam_ipc_sig: Option<u8>,
    pub(super) last_cam_signal: Option<(bool, bool)>,
    pub(super) last_reverse_edge_luma: Option<u8>,
}

/// Debounced right-edge luminance push tracker for Auto Pearl/Night pill contrast.
#[derive(Debug, Default)]
pub(super) struct EdgeLumaState {
    pub(super) last_pushed: Option<u8>,
    pub(super) initialized: bool,
    pub(super) last_presented_screen: Option<Screen>,
}

/// Per-tick Reverse camera signal snapshot passed from Step 5e into Step 5k and presentation.
#[derive(Debug, Clone, Copy)]
pub(super) struct TickCameraVideo {
    pub(super) cam_locked: bool,
    pub(super) cam_dmabuf_live: bool,
    pub(super) cam_hdr: Option<ProjectionHeader>,
}

impl SupervisorCtx {
    pub(super) fn drain_camera_dmabuf_events(&mut self) {
        let Some(mut cipc) = self.camera_ipc.take() else {
            return;
        };
        while let Some(cev) = cipc.try_recv() {
            match cev {
                DmabufIpcEvent::Registered { info, fds } => {
                    if let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend {
                        host.register_camera_dmabufs(info, fds, Some(&cipc));
                    }
                }
                DmabufIpcEvent::Present(present) => {
                    let cam_sig = present.camera_signal_state().map(|st| st as u8);
                    if let Some(st) = cam_sig {
                        self.cam_video.last_cam_ipc_sig = Some(st);
                    }
                    if cam_sig == Some(1) {
                        cipc.send_release(present.buf_idx);
                        if let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend {
                            host.release_active_camera_dmabufs(Some(&cipc));
                        }
                    } else if let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend {
                        host.enqueue_camera_dmabuf_present(present, Some(&cipc));
                    } else {
                        cipc.send_release(present.buf_idx);
                    }
                }
                DmabufIpcEvent::Stopped => {
                    self.cam_video.last_cam_ipc_sig = None;
                    if let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend {
                        let _ = host.clear_camera_dmabufs(Some(&cipc));
                    }
                }
            }
        }
        self.camera_ipc = Some(cipc);
    }

    pub(super) fn bind_camera_dmabuf_and_signal(
        &mut self,
        clock: FrameClock,
        snap: &StateSnapshot,
    ) -> TickCameraVideo {
        let cam_visible_pre = self.motion.rev_hw || self.engine.frame().screen == Screen::Reverse;
        if cam_visible_pre && self.demand_flip.is_in_flight() {
            self.settle_in_flight_blocking();
            self.demand_flip.on_leave_demand_mode();
        }
        let cam_ipc_connected = self
            .camera_ipc
            .as_ref()
            .is_some_and(PacedDmabufClient::is_connected);
        if self.cam_reader.is_none()
            && !cam_ipc_connected
            && self
                .cam_video
                .last_shm_retry
                .is_none_or(|t| t.elapsed() >= CAM_SHM_RETRY_INTERVAL)
        {
            self.cam_video.last_shm_retry = Some(Instant::now());
            self.cam_reader =
                projection_shm::linux::ProjectionShmReader::open_readonly(&self.cam_video.shm_path)
                    .ok();
        }
        if cam_visible_pre
            && !self.demand_flip.is_in_flight()
            && let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend
            && !host.is_flip_pending()
        {
            let _ = host.bind_pending_camera_dmabuf(self.camera_ipc.as_ref());
            if host.camera_dmabuf_permanently_failed() && self.camera_ipc.is_some() {
                let _ = host.clear_camera_dmabufs(self.camera_ipc.as_ref());
                self.camera_ipc = None;
                self.cam_video.last_cam_ipc_sig = None;
            }
        }
        let cam_ipc_connected = self
            .camera_ipc
            .as_ref()
            .is_some_and(PacedDmabufClient::is_connected);
        let cam_dmabuf_live = self
            .backend
            .as_ref()
            .is_some_and(DisplayBackend::camera_dmabuf_stream_live);
        let cam_hdr = self.cam_reader.as_ref().map(|r| r.header());
        let cam_shm_active_locked = cam_hdr
            .map(|h| h.active != 0 && h.reserved[2] != 1)
            .unwrap_or(false);
        let cam_signal = resolve_reverse_camera_signal(
            self.cam_video.last_cam_ipc_sig,
            snap.camera_sig_state,
            cam_ipc_connected,
            cam_dmabuf_live,
            cam_shm_active_locked,
        );
        if Some(cam_signal) != self.cam_video.last_cam_signal {
            self.cam_video.last_cam_signal = Some(cam_signal);
            gl_log!(
                "CAMERA_SIGNAL: locked={} warming_up={} dmabuf={} rev_hw={}",
                cam_signal.0,
                cam_signal.1,
                cam_dmabuf_live,
                self.motion.rev_hw
            );
            self.engine.handle_input(
                KodoInput::ReverseCameraSignal {
                    locked: cam_signal.0,
                    warming_up: cam_signal.1,
                },
                clock.elapsed_s,
            );
        }
        TickCameraVideo {
            cam_locked: cam_signal.0,
            cam_dmabuf_live,
            cam_hdr,
        }
    }

    /// Step 5k: Update SHM fallback camera texture, Auto Pearl/Night right-edge luma, and screen
    /// transition telemetry.
    pub(super) fn update_camera_shm_and_edge_luma(
        &mut self,
        clock: FrameClock,
        cam: TickCameraVideo,
        in_live_carplay: bool,
    ) {
        let screen_now = self.engine.frame().screen;
        let cam_visible = self.motion.rev_hw || screen_now == Screen::Reverse;
        let exit_blur_captured = match self.backend {
            Some(DisplayBackend::KodoGles(ref host)) => host.has_captured_reverse_exit_blur(),
            _ => false,
        };
        let keep_cam_for_exit_blur = !cam_visible
            && self.engine.frame().reverse_exit_phase != ReverseExitPhase::Idle
            && !exit_blur_captured;
        if !cam_visible && !keep_cam_for_exit_blur {
            if let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend {
                host.release_active_camera_dmabufs(self.camera_ipc.as_ref());
            }
            self.cam_video.last_cam_ipc_sig = None;
        }
        self.update_camera_surface(cam, cam_visible, keep_cam_for_exit_blur);
        self.sync_right_edge_luma(screen_now, cam.cam_locked, clock.elapsed_s);
        self.record_screen_transition(screen_now, in_live_carplay);
    }

    fn update_camera_surface(
        &mut self,
        cam: TickCameraVideo,
        cam_visible: bool,
        keep_cam_for_exit_blur: bool,
    ) {
        if cam.cam_dmabuf_live {
            if !cam_visible && !keep_cam_for_exit_blur {
                self.cam_video.cam_has_frame = false;
                self.cam_video.last_reverse_edge_luma = None;
            } else if cam_visible && !cam.cam_locked {
                if let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend {
                    host.release_active_camera_dmabufs(self.camera_ipc.as_ref());
                }
                self.cam_video.cam_has_frame = false;
                self.cam_video.last_reverse_edge_luma = None;
            } else if cam_visible {
                self.cam_video.cam_has_frame = true;
            }
            return;
        }
        if !cam.cam_locked {
            if self.cam_video.cam_has_frame && !keep_cam_for_exit_blur {
                if let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend {
                    host.clear_camera_to_black();
                }
                self.cam_video.cam_has_frame = false;
            }
            self.cam_video.last_cam_seq = 0;
            self.cam_video.last_reverse_edge_luma = None;
            return;
        }
        if !cam_visible {
            return;
        }
        let Some(r) = self.cam_reader.as_ref() else {
            return;
        };
        let Some(hdr) = cam.cam_hdr else {
            return;
        };
        if hdr.frame_seq == self.cam_video.last_cam_seq {
            return;
        }
        if hdr.pixel_format() == Some(ShmPixelFormat::PingPongRgb565) {
            let uploaded = match self.backend {
                Some(DisplayBackend::KodoGles(ref mut host)) => {
                    r.with_rgb565_slot_if_active(|w, h, bytes| {
                        self.cam_video.last_reverse_edge_luma =
                            sample_rgb565_right_edge_luma(w, h, bytes);
                        host.upload_camera_rgb565(w, h, bytes);
                    })
                }
                Some(DisplayBackend::CpuDrm(_)) => {
                    if self.scratch.cam_buf.len() < SCREEN_W * SCREEN_H {
                        self.scratch.cam_buf.resize(SCREEN_W * SCREEN_H, 0);
                    }
                    r.with_rgb565_slot_if_active(|w, h, bytes| {
                        self.cam_video.last_reverse_edge_luma =
                            sample_rgb565_right_edge_luma(w, h, bytes);
                        rgb565_to_bgra8888_nearest(w, h, bytes, &mut self.scratch.cam_buf);
                    })
                }
                None => None,
            };
            if let Some(seq) = uploaded {
                self.cam_video.last_cam_seq = seq;
                self.cam_video.cam_has_frame = true;
            }
        } else {
            if self.scratch.cam_buf.len() < SCREEN_W * SCREEN_H {
                self.scratch.cam_buf.resize(SCREEN_W * SCREEN_H, 0);
            }
            if let Some(seq) = r.copy_frame_if_active(&mut self.scratch.cam_buf) {
                self.cam_video.last_cam_seq = seq;
                self.cam_video.last_reverse_edge_luma =
                    sample_bgra_right_edge_luma(&self.scratch.cam_buf, SCREEN_W, SCREEN_H);
                if let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend {
                    host.upload_camera_bgra(&self.scratch.cam_buf);
                }
                self.cam_video.cam_has_frame = true;
            }
        }
    }

    fn sync_right_edge_luma(&mut self, screen_now: Screen, cam_locked: bool, elapsed_s: f64) {
        let desired_edge_luma = if screen_now == Screen::Reverse && cam_locked {
            self.cam_video.last_reverse_edge_luma
        } else if screen_now == Screen::CarPlay {
            self.cp_video.last_carplay_edge_luma
        } else {
            None
        };
        let edge_changed = !self.edge_luma.initialized
            || match (self.edge_luma.last_pushed, desired_edge_luma) {
                (Some(a), Some(b)) => a.abs_diff(b) >= 2,
                (a, b) => a != b,
            };
        if edge_changed {
            self.edge_luma.initialized = true;
            self.edge_luma.last_pushed = desired_edge_luma;
            self.engine
                .handle_input(KodoInput::RightEdgeLuma(desired_edge_luma), elapsed_s);
        }
    }

    fn record_screen_transition(&mut self, screen_now: Screen, in_live_carplay: bool) {
        if self.edge_luma.last_presented_screen == Some(screen_now) {
            return;
        }
        gl_log!(
            "UI_SCREEN: {:?} -> {:?} (carplay_live={} rev_hw={})",
            self.edge_luma.last_presented_screen,
            screen_now,
            self.cp_video.last_carplay_live,
            self.motion.rev_hw
        );
        self.ui_rec.emit(FlightEvent::UiState {
            view: screen_label(screen_now).into(),
            reason: if self.motion.rev_hw {
                "reverse"
            } else if in_live_carplay {
                "carplay"
            } else {
                "nav"
            }
            .into(),
        });
        self.edge_luma.last_presented_screen = Some(screen_now);
    }
}
