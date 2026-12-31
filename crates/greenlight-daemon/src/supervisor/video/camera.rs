// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-copy IPU2 `camera.sock` DMABUF draining & binding, read-only `/run/mzd/camera.shm`
//! fallback, Reverse camera signal arbitration, and Auto Pearl/Night right-edge luma sampling.

use super::{VideoDrainRefs, VideoPresentationPipeline};
use crate::camera_shm::{
    CAMERA_MAX_H, CAMERA_MAX_W, CameraShmHeader, CameraShmReader, ShmPixelFormat,
};
use crate::kodo_host::PacedDmabufClient;
use crate::supervisor::{FrameClock, screen_label};
use greenlight_kodo::state::{KodoEngine, KodoInput, ReverseExitPhase, Screen};
use greenlight_recorder::{FlightEmitter, FlightEvent};
use mzd_dmabuf_egl::DmabufIpcEvent;
use mzd_protocol::StateSnapshot;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(super) const CAM_SHM_RETRY_INTERVAL: Duration = Duration::from_millis(500);

/// Resolve `(locked, warming_up)` for Reverse camera presentation across DMABUF and SHM paths.
pub(in crate::supervisor) const fn resolve_reverse_camera_signal(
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

fn sample_bgra_right_edge_luma(buf: &[u32], width: usize, height: usize) -> Option<u8> {
    if buf.len() < width.saturating_mul(height) || width < 780 || height < 340 {
        return None;
    }
    let mut sum: u64 = 0;
    let mut cnt: u64 = 0;
    for y in (140..340).step_by(4) {
        let row = y * width;
        for x in (680..780).step_by(4) {
            let px = buf[row + x];
            let r = (px >> 16) & 0xff;
            let g = (px >> 8) & 0xff;
            let b = px & 0xff;
            sum += u64::from((r * 77 + g * 150 + b * 29) >> 8);
            cnt += 1;
        }
    }
    (cnt > 0).then(|| (sum / cnt).min(255) as u8)
}

fn sample_rgb565_right_edge_luma(src_w: u32, src_h: u32, rgb565_bytes: &[u8]) -> Option<u8> {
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

/// Persistent Reverse camera surface & signal state held privately inside [`VideoPresentationPipeline`].
pub(super) struct CameraVideoState {
    pub(super) shm_path: PathBuf,
    last_shm_retry: Option<Instant>,
    last_cam_seq: u32,
    cam_has_frame: bool,
    pub(super) last_cam_ipc_sig: Option<u8>,
    pub(super) last_cam_signal: Option<(bool, bool)>,
    last_reverse_edge_luma: Option<u8>,
}

impl CameraVideoState {
    pub(super) fn new(shm_path: PathBuf, last_cam_signal: Option<(bool, bool)>) -> Self {
        Self {
            shm_path,
            last_shm_retry: None,
            last_cam_seq: 0,
            cam_has_frame: false,
            last_cam_ipc_sig: None,
            last_cam_signal,
            last_reverse_edge_luma: None,
        }
    }
}

/// Debounced right-edge luminance push tracker for Auto Pearl/Night pill contrast.
#[derive(Debug, Default)]
pub(super) struct EdgeLumaState {
    last_pushed: Option<u8>,
    initialized: bool,
    last_presented_screen: Option<Screen>,
}

/// Per-tick Reverse camera signal snapshot passed from Step 5e into Step 5k.
#[derive(Debug, Clone, Copy)]
pub(in crate::supervisor) struct TickCameraVideo {
    pub(super) cam_locked: bool,
    pub(super) cam_dmabuf_live: bool,
    pub(super) cam_hdr: Option<CameraShmHeader>,
    pub(super) capture_mode: &'static str,
}

impl VideoPresentationPipeline {
    pub(super) fn drain_camera_dmabuf_events(&mut self) {
        let Some(ref mut cipc) = self.camera_ipc else {
            return;
        };
        while let Some(cev) = cipc.try_recv() {
            match cev {
                DmabufIpcEvent::Registered { info, fds } => {
                    if let Some(ref mut host) = self.host {
                        host.register_camera_dmabufs(info, fds, Some(&*cipc));
                    }
                }
                DmabufIpcEvent::Present(present) => {
                    let cam_sig = present.camera_signal_state().map(|st| st as u8);
                    if let Some(st) = cam_sig {
                        self.cam_video.last_cam_ipc_sig = Some(st);
                    }
                    if cam_sig == Some(1) {
                        cipc.send_release(present.buf_idx);
                        if let Some(ref mut host) = self.host {
                            host.release_active_camera_dmabufs(Some(&*cipc));
                        }
                    } else if let Some(ref mut host) = self.host {
                        host.enqueue_camera_dmabuf_present(present, Some(&*cipc));
                    } else {
                        cipc.send_release(present.buf_idx);
                    }
                }
                DmabufIpcEvent::Stopped => {
                    self.cam_video.last_cam_ipc_sig = None;
                    if let Some(ref mut host) = self.host {
                        let _ = host.clear_camera_dmabufs(Some(&*cipc));
                    }
                }
            }
        }
    }

    pub(super) fn bind_camera_dmabuf_and_signal(
        &mut self,
        clock: FrameClock,
        snap: &StateSnapshot,
        refs: &mut VideoDrainRefs<'_>,
    ) -> TickCameraVideo {
        let rev_hw = refs.engine.hw_reverse_engaged();
        let cam_visible_pre = rev_hw || refs.engine.frame().screen == Screen::Reverse;
        if cam_visible_pre && self.demand_flip.is_in_flight() {
            self.settle_in_flight_blocking(refs.as_external());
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
            self.cam_reader = CameraShmReader::open_readonly(&self.cam_video.shm_path).ok();
        }
        if let Some(ref mut host) = self.host {
            host.set_camera_interlaced(refs.camera_interlaced);
        }
        if cam_visible_pre
            && !self.demand_flip.is_in_flight()
            && let Some(ref mut host) = self.host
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
            .host
            .as_ref()
            .is_some_and(|h| h.camera_dmabuf_stream_live());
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
                "CAMERA_SIGNAL: locked={} warming_up={} dmabuf={} rev_hw={} display={} capture={}",
                cam_signal.0,
                cam_signal.1,
                cam_dmabuf_live,
                rev_hw,
                self.display_mode_log(),
                refs.camera_capture_mode,
            );
            refs.engine.handle_input(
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
            capture_mode: refs.camera_capture_mode,
        }
    }

    /// Step 5k: Update SHM fallback camera texture, Auto Pearl/Night right-edge luma, and screen
    /// transition telemetry.
    pub(in crate::supervisor) fn update_camera_shm_and_edge_luma(
        &mut self,
        clock: FrameClock,
        cam: TickCameraVideo,
        in_live_carplay: bool,
        engine: &mut KodoEngine,
        ui_rec: &FlightEmitter,
    ) {
        let rev_hw = engine.hw_reverse_engaged();
        let screen_now = engine.frame().screen;
        let cam_visible = rev_hw || screen_now == Screen::Reverse;
        let exit_blur_captured = self
            .host
            .as_ref()
            .is_some_and(|h| h.has_captured_reverse_exit_blur());
        let keep_cam_for_exit_blur = !cam_visible
            && engine.frame().reverse.exit_phase != ReverseExitPhase::Idle
            && !exit_blur_captured;
        if !cam_visible && !keep_cam_for_exit_blur {
            if let Some(ref mut host) = self.host {
                host.release_active_camera_dmabufs(self.camera_ipc.as_ref());
            }
            self.cam_video.last_cam_ipc_sig = None;
        }
        self.update_camera_surface(cam, cam_visible, keep_cam_for_exit_blur);
        self.sync_right_edge_luma(screen_now, cam.cam_locked, clock.elapsed_s, engine);
        self.record_screen_transition(
            screen_now,
            rev_hw,
            in_live_carplay,
            cam.capture_mode,
            ui_rec,
        );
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
                if let Some(ref mut host) = self.host {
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
                if let Some(ref mut host) = self.host {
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
        let (Some(r), Some(hdr), Some(ref mut host)) =
            (self.cam_reader.as_ref(), cam.cam_hdr, self.host.as_mut())
        else {
            return;
        };
        if hdr.frame_seq == self.cam_video.last_cam_seq {
            return;
        }
        if hdr.pixel_format() == Some(ShmPixelFormat::PingPongRgb565) {
            if let Some(seq) = r.with_rgb565_slot_if_active(|w, h, bytes| {
                self.cam_video.last_reverse_edge_luma = sample_rgb565_right_edge_luma(w, h, bytes);
                host.upload_camera_rgb565(w, h, bytes);
            }) {
                self.cam_video.last_cam_seq = seq;
                self.cam_video.cam_has_frame = true;
            }
        } else {
            if self.cam_buf.len() < CAMERA_MAX_W * CAMERA_MAX_H {
                self.cam_buf.resize(CAMERA_MAX_W * CAMERA_MAX_H, 0);
            }
            if let Some(seq) = r.copy_frame_if_active(&mut self.cam_buf) {
                self.cam_video.last_cam_seq = seq;
                self.cam_video.last_reverse_edge_luma =
                    sample_bgra_right_edge_luma(&self.cam_buf, CAMERA_MAX_W, CAMERA_MAX_H);
                host.upload_camera_bgra(&self.cam_buf);
                self.cam_video.cam_has_frame = true;
            }
        }
    }

    fn sync_right_edge_luma(
        &mut self,
        screen_now: Screen,
        cam_locked: bool,
        elapsed_s: f64,
        engine: &mut KodoEngine,
    ) {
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
            engine.handle_input(KodoInput::RightEdgeLuma(desired_edge_luma), elapsed_s);
        }
    }

    fn record_screen_transition(
        &mut self,
        screen_now: Screen,
        rev_hw: bool,
        in_live_carplay: bool,
        camera_capture_mode: &'static str,
        ui_rec: &FlightEmitter,
    ) {
        if self.edge_luma.last_presented_screen == Some(screen_now) {
            return;
        }
        if screen_now == Screen::Reverse {
            gl_log!(
                "UI_SCREEN: {:?} -> {:?} (carplay_live={} rev_hw={} display={} capture={})",
                self.edge_luma.last_presented_screen,
                screen_now,
                self.cp_video.last_carplay_live,
                rev_hw,
                self.display_mode_log(),
                camera_capture_mode,
            );
        } else {
            gl_log!(
                "UI_SCREEN: {:?} -> {:?} (carplay_live={} rev_hw={})",
                self.edge_luma.last_presented_screen,
                screen_now,
                self.cp_video.last_carplay_live,
                rev_hw
            );
        }
        ui_rec.emit(FlightEvent::UiState {
            view: screen_label(screen_now).into(),
            reason: if rev_hw {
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
