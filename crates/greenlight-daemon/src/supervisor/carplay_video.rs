// SPDX-License-Identifier: GPL-3.0-or-later
//! Zero-copy CODA960 `video.sock` DMABUF draining & binding, optional projection SHM fallback,
//! CarPlay Continuity IPC polling, and session teardown.

use super::FrameClock;
use super::bt_pairing::resolve_active_carplay_bt_mac;
use super::camera_video::TickCameraVideo;
use super::ctx::SupervisorCtx;
use super::display_backend::DisplayBackend;
use super::drm_flip::{
    DemandHostReadiness, DemandSceneState, frame_in_transition, is_demand_carplay_eligible,
    is_direct_overlay_carplay_eligible,
};
use super::frame_telemetry::FlipSettleEnv;
use crate::clock_sync::PhoneTimeUpdate;
use crate::kodo_host::PacedDmabufClient;
use crate::log_ts::mono_now_us;
use greenlight_compositor::ui::{SCREEN_H, SCREEN_W};
use greenlight_kodo::state::{KodoInput, Screen};
use mzd_dmabuf_egl::DmabufIpcEvent;
use mzd_protocol::StateSnapshot;
use std::sync::mpsc::TryRecvError;

pub(super) fn sample_bgra_right_edge_luma(buf: &[u32], width: usize, height: usize) -> Option<u8> {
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

/// Persistent CarPlay video surface state held across ticks inside [`SupervisorCtx`].
#[derive(Debug, Default)]
pub(super) struct CarPlayVideoState {
    pub(super) last_proj_seq: u32,
    pub(super) carplay_video_frame_gen: u64,
    pub(super) shm_has_frame: bool,
    pub(super) last_carplay_live: bool,
    pub(super) last_cp_video_ready: bool,
    pub(super) last_carplay_edge_luma: Option<u8>,
}

/// Per-tick CarPlay video frame accounting passed from Step 5e into presentation & FPS logging.
#[derive(Debug, Clone, Copy)]
pub(super) struct TickCarPlayVideo {
    pub(super) bound_dmabuf_idx: Option<u32>,
    pub(super) bound_present_rx_us: Option<u64>,
    pub(super) dmabuf_dropped: u32,
    pub(super) dmabuf_live: bool,
    pub(super) shm_carplay_live: bool,
    pub(super) proj_frame_updated: bool,
    pub(super) was_awaiting_post_idr_pre_input: bool,
}

impl SupervisorCtx {
    /// Settle any in-flight demand-driven DRM flip, release active CarPlay DMABUF/SHM frames, and
    /// notify `KodoEngine` that CarPlay video is no longer ready.
    pub(super) fn teardown_local_carplay_video(&mut self, elapsed_s: f64) {
        self.settle_for_video_reset();
        if let Some(b) = self.backend.as_mut() {
            b.clear_carplay_video(self.video_ipc.as_ref());
        }
        self.cp_video.shm_has_frame = false;
        self.cp_video.last_proj_seq = 0;
        self.cp_video.last_carplay_edge_luma = None;
        if self.cp_video.last_cp_video_ready {
            self.cp_video.last_cp_video_ready = false;
            self.engine
                .handle_input(KodoInput::CarPlayVideoReady(false), elapsed_s);
        }
    }

    /// Step 5d: Poll deferred OEM icon loader & CarPlay Continuity Unix client IPC
    /// (`/run/cprxd/control.sock`) plus phone wall-clock updates.
    pub(super) fn poll_continuity_and_icons(&mut self, clock: FrameClock) {
        if let Some(ref rx) = self.oem_icons_rx {
            match rx.try_recv() {
                Ok(icons) => {
                    self.subsys.set_oem_icons(icons);
                    self.oem_icons_rx = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.subsys.set_oem_icons(None);
                    self.oem_icons_rx = None;
                }
            }
        }
        self.scratch.cont_batch.clear();
        let mut connected = false;
        let mut unix_disconnected = false;
        if let Some(ref mut cb) = self.continuity_bridge {
            let cont_poll = cb.poll_events(&mut self.scratch.cont_batch, 32);
            connected = cont_poll.connected;
            unix_disconnected = cont_poll.unix_disconnected;
        }
        if connected {
            self.subsys.on_continuity_connected();
        }
        if unix_disconnected {
            if self.cp_video.last_carplay_live {
                self.teardown_local_carplay_video(clock.elapsed_s);
            }
            self.subsys
                .on_continuity_disconnected(clock.now_ms, &mut self.engine, clock.elapsed_s);
        }
        for cev in self.scratch.cont_batch.drain(..) {
            self.subsys
                .on_continuity_event(cev, clock.now_ms, &mut self.engine, clock.elapsed_s);
        }
        let mut phone_time_changed = false;
        for pt in self.subsys.drain_phone_time_updates() {
            phone_time_changed = true;
            match pt {
                PhoneTimeUpdate::Observation(obs) => {
                    self.clock_sync.on_phone_time_observation(obs, clock.now_ms);
                }
                PhoneTimeUpdate::Disconnected => {
                    self.clock_sync.on_phone_disconnected(clock.now_ms);
                }
            }
        }
        if phone_time_changed {
            self.clock_sync.sync_if_needed(clock.now_ms);
        }
    }

    /// Step 5e: Drain `video.sock` and `camera.sock` DMABUF channels, bind pending slots, handle
    /// optional SHM CarPlay fallback, and synchronize CarPlay session + Reverse camera signals.
    pub(super) fn drain_and_bind_video(
        &mut self,
        clock: FrameClock,
        snap: &StateSnapshot,
    ) -> (TickCarPlayVideo, TickCameraVideo) {
        let dmabuf_dropped = self.drain_video_dmabuf_events();
        self.drain_camera_dmabuf_events();
        let (bound_dmabuf_idx, bound_present_rx_us) = self.maybe_bind_carplay_dmabuf();
        let dmabuf_live = self
            .backend
            .as_ref()
            .is_some_and(DisplayBackend::dmabuf_stream_live);
        let (shm_carplay_live, proj_frame_updated) = self.poll_projection_shm_fallback(dmabuf_live);

        let fresh_cp_frame = bound_dmabuf_idx.is_some() || proj_frame_updated;
        if fresh_cp_frame {
            self.cp_video.carplay_video_frame_gen =
                self.cp_video.carplay_video_frame_gen.wrapping_add(1);
            let _ = self.subsys.on_carplay_video_frame(
                self.cp_video.carplay_video_frame_gen,
                clock.now_ms,
                &mut self.engine,
                clock.elapsed_s,
            );
        }
        let was_awaiting_post_idr_pre_input = self.subsys.is_awaiting_post_idr_reveal();
        self.sync_carplay_video_and_session(clock, dmabuf_live);
        let cam_vid = self.bind_camera_dmabuf_and_signal(clock, snap);

        let cp_vid = TickCarPlayVideo {
            bound_dmabuf_idx,
            bound_present_rx_us,
            dmabuf_dropped,
            dmabuf_live,
            shm_carplay_live,
            proj_frame_updated,
            was_awaiting_post_idr_pre_input,
        };
        (cp_vid, cam_vid)
    }

    fn drain_video_dmabuf_events(&mut self) -> u32 {
        let mut dropped_count = 0u32;
        let Some(mut vipc) = self.video_ipc.take() else {
            return 0;
        };
        while let Some(vev) = vipc.try_recv() {
            match vev {
                DmabufIpcEvent::Registered { info, fds } => {
                    self.telemetry.cp_vid_tracker.reset_stream_gap();
                    let env = FlipSettleEnv {
                        engine: &self.engine,
                        rev_hw: self.motion.rev_hw,
                        video_ipc: Some(&vipc),
                        camera_ipc: self.camera_ipc.as_ref(),
                        run_dir: self.mzd.run_dir(),
                        waterfall: &self.waterfall,
                        ui_rec: &self.ui_rec,
                    };
                    self.telemetry.settle_for_video_reset(
                        &mut self.demand_flip,
                        &mut self.backend,
                        env,
                    );
                    if let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend {
                        host.register_dmabufs(info, fds, Some(&vipc));
                    }
                }
                DmabufIpcEvent::Present(present) => {
                    if let Some(y) = present.right_edge_luma() {
                        self.cp_video.last_carplay_edge_luma = Some(y);
                    }
                    let dropped = if let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend
                    {
                        let rx_us = mono_now_us();
                        let d = host.enqueue_dmabuf_present(present, Some(&vipc));
                        if host.has_pending_dmabuf() {
                            self.demand_flip.note_present_rx(rx_us);
                        }
                        d
                    } else {
                        vipc.send_release(present.buf_idx);
                        false
                    };
                    if dropped {
                        dropped_count = dropped_count.saturating_add(1);
                    }
                }
                DmabufIpcEvent::Stopped => {
                    self.telemetry.cp_vid_tracker.reset_stream_gap();
                    let env = FlipSettleEnv {
                        engine: &self.engine,
                        rev_hw: self.motion.rev_hw,
                        video_ipc: Some(&vipc),
                        camera_ipc: self.camera_ipc.as_ref(),
                        run_dir: self.mzd.run_dir(),
                        waterfall: &self.waterfall,
                        ui_rec: &self.ui_rec,
                    };
                    self.telemetry.settle_for_video_reset(
                        &mut self.demand_flip,
                        &mut self.backend,
                        env,
                    );
                    if let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend {
                        let day_w = if self.display_cache.last_night {
                            0.0
                        } else {
                            1.0
                        };
                        let ef = self.engine.frame();
                        let defer_egl_destroy = ef.screen == Screen::CarPlay
                            || ef.cp_w > 0.001
                            || ef.cp_unblur > 0.001
                            || ef.cp_enter_from.is_some();
                        let _ = host.clear_dmabufs_preserving_blur(
                            Some(&vipc),
                            day_w,
                            defer_egl_destroy,
                        );
                    }
                }
            }
        }
        self.video_ipc = Some(vipc);
        dropped_count
    }

    fn maybe_bind_carplay_dmabuf(&mut self) -> (Option<u32>, Option<u64>) {
        if self.demand_flip.is_in_flight() {
            return (None, None);
        }
        let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend else {
            return (None, None);
        };
        if host.is_flip_pending() {
            return (None, None);
        }
        let ef_pre = self.engine.frame();
        let demand_pre = is_demand_carplay_eligible(
            DemandHostReadiness {
                host_ready: host.is_demand_carplay_host_ready(),
                video_ipc_connected: self
                    .video_ipc
                    .as_ref()
                    .and_then(PacedDmabufClient::raw_fd)
                    .is_some(),
                guest_warmed_emitted: self.telemetry.guest_warmed_emitted,
            },
            DemandSceneState {
                rev_hw: self.motion.rev_hw,
                in_live_carplay: self.cp_video.last_carplay_live,
                in_transition: frame_in_transition(ef_pre, self.prev_set_scroll_sample),
            },
            ef_pre,
        );
        if is_direct_overlay_carplay_eligible(
            demand_pre,
            host.is_direct_overlay_carplay_ready(),
            ef_pre,
        ) {
            return (None, None);
        }
        let force_bind =
            self.subsys.is_awaiting_post_idr_reveal() || ef_pre.screen == Screen::CarPlay;
        let bound_idx = host.bind_pending_dmabuf(self.video_ipc.as_ref(), force_bind);
        let rx_us = bound_idx.and_then(|_| self.demand_flip.take_present_rx());
        (bound_idx, rx_us)
    }

    fn poll_projection_shm_fallback(&mut self, dmabuf_live: bool) -> (bool, bool) {
        let proj_hdr = self.proj_reader.as_ref().map(|r| r.header());
        let shm_carplay_live = proj_hdr
            .map(|h| h.active != 0 && h.width == SCREEN_W as u32 && h.height == SCREEN_H as u32)
            .unwrap_or(false);
        let mut proj_frame_updated = false;
        if !shm_carplay_live {
            self.cp_video.shm_has_frame = false;
            self.cp_video.last_proj_seq = 0;
        } else if !dmabuf_live {
            let seq = proj_hdr.map(|h| h.frame_seq).unwrap_or(0);
            if seq != self.cp_video.last_proj_seq
                && let Some(r) = self.proj_reader.as_ref()
            {
                if self.scratch.proj_buf.len() < SCREEN_W * SCREEN_H {
                    self.scratch.proj_buf.resize(SCREEN_W * SCREEN_H, 0);
                }
                if let Some(copied_seq) = r.copy_frame_if_active(&mut self.scratch.proj_buf) {
                    self.cp_video.last_proj_seq = copied_seq;
                    self.cp_video.shm_has_frame = true;
                    proj_frame_updated = true;
                    self.cp_video.last_carplay_edge_luma =
                        sample_bgra_right_edge_luma(&self.scratch.proj_buf, SCREEN_W, SCREEN_H);
                    if let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend {
                        host.upload_projection_bgra(&self.scratch.proj_buf);
                    }
                }
            }
        }
        (shm_carplay_live, proj_frame_updated)
    }

    fn sync_carplay_video_and_session(&mut self, clock: FrameClock, dmabuf_live: bool) {
        let cp_video_ready = dmabuf_live || self.cp_video.shm_has_frame;
        if cp_video_ready != self.cp_video.last_cp_video_ready {
            self.cp_video.last_cp_video_ready = cp_video_ready;
            self.engine.handle_input(
                KodoInput::CarPlayVideoReady(cp_video_ready),
                clock.elapsed_s,
            );
        }
        if (!cp_video_ready || self.power_sync.is_power_awake())
            && self.subsys.on_video_stream_live(
                cp_video_ready,
                clock.now_ms,
                &mut self.engine,
                clock.elapsed_s,
            )
        {
            gl_log!("GREENLIGHT_UI_AUTO_FOCUS_CARPLAY! (dmabuf={dmabuf_live})");
        }
        let carplay_live = self.subsys.modes.carplay_connected();
        if carplay_live != self.cp_video.last_carplay_live {
            self.cp_video.last_carplay_live = carplay_live;
            self.input.hid_sender.reset_session_log();
            if carplay_live {
                if let Some(cp_name) = self.subsys.last_carplay_device() {
                    let _ = self.storage.promote_cached_paired_device_name(cp_name);
                }
                self.bt.last_active_carplay_mac = resolve_active_carplay_bt_mac(
                    &self.bt.devices,
                    self.bt.active_connect_mac.as_deref(),
                    self.subsys.last_carplay_device(),
                    None,
                );
                self.bt.active_connect_mac = None;
            } else {
                self.bt.last_active_carplay_mac = None;
                self.cp_video.last_carplay_edge_luma = None;
                if let Some(b) = self.backend.as_mut() {
                    b.reset_carplay_to_black();
                }
            }
            gl_log!("CARPLAY_SESSION: live={carplay_live} dmabuf={dmabuf_live}");
        }
    }
}
