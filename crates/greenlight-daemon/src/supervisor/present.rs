// SPDX-License-Identifier: GPL-3.0-or-later
//! 60 Hz frame presentation across Vivante GC2000 GLES2 (demand-driven CarPlay, zero-GPU `DP-FG`
//! atomic `NV12` overlay, and synchronous 60 Hz swaps) and demand-event polling.

use super::FrameClock;
use super::camera_video::TickCameraVideo;
use super::carplay_video::TickCarPlayVideo;
use super::ctx::SupervisorCtx;
use super::display_backend::{DisplayBackend, DrmYieldTracker};
use super::drm_flip::{
    DEMAND_CARPLAY_POLL_TIMEOUT_MS, DemandHostReadiness, DemandSceneState, FlipMode,
    FrameSceneSnapshot, InFlightDemandFlip, frame_in_transition, is_demand_carplay_eligible,
    is_direct_overlay_carplay_eligible, wait_for_demand_events,
};
use super::frame_telemetry::{CompletedGlesFrameMeta, FlipSettleEnv};
use crate::kodo_host::PacedDmabufClient;
use crate::kodo_host::linux_gles::KodoFlipSubmit;
use crate::log_ts::mono_now_us;
use crate::subsystems::unix_ipc::ContinuityIpcBridge;
use greenlight_daemon::realtime_input::RealtimeInputBridge;
use greenlight_kodo::state::Screen;
use greenlight_maps::ViewportFrame;
use std::os::unix::io::RawFd;
use std::thread;
use std::time::{Duration, Instant};

struct PresentPollFds {
    ui_wake_fd: Option<RawFd>,
    video_ipc_fd: Option<RawFd>,
    camera_ipc_fd: Option<RawFd>,
    continuity_fd: Option<RawFd>,
}

macro_rules! settle_env {
    ($ctx:expr) => {
        FlipSettleEnv {
            engine: &$ctx.engine,
            rev_hw: $ctx.motion.rev_hw,
            video_ipc: $ctx.video_ipc.as_ref(),
            camera_ipc: $ctx.camera_ipc.as_ref(),
            run_dir: $ctx.mzd.run_dir(),
            waterfall: &$ctx.waterfall,
            ui_rec: &$ctx.ui_rec,
        }
    };
}

impl SupervisorCtx {
    /// Prepare offline Maps viewport, present the current frame (demand CarPlay / direct `DP-FG`
    /// overlay / sync GLES2 / CPU DRM), and park on unified `poll()` when demand-idle or yielded.
    pub(super) fn present_and_pace(
        &mut self,
        clock: FrameClock,
        frame_start: Instant,
        cp_vid: &mut TickCarPlayVideo,
        cam_vid: TickCameraVideo,
        in_live_carplay: bool,
    ) {
        if let Some(ref mut rt) = self.map_rt {
            rt.poll_loader(&mut self.engine, clock.elapsed_s);
            rt.sync_carplay_tbt_owner(
                self.subsys.is_carplay_tbt_active(),
                &mut self.engine,
                clock.elapsed_s,
            );
        }

        let fds = PresentPollFds {
            ui_wake_fd: self
                .input
                .input_bridge
                .as_ref()
                .map(RealtimeInputBridge::wake_raw_fd),
            video_ipc_fd: self.video_ipc.as_ref().and_then(PacedDmabufClient::raw_fd),
            camera_ipc_fd: self.camera_ipc.as_ref().and_then(PacedDmabufClient::raw_fd),
            continuity_fd: self
                .continuity_bridge
                .as_ref()
                .and_then(ContinuityIpcBridge::raw_fd),
        };

        if !in_live_carplay || !(cp_vid.dmabuf_live || cp_vid.shm_carplay_live) {
            self.telemetry.cp_vid_tracker.reset_stream_gap();
        } else {
            for _ in 0..cp_vid.dmabuf_dropped {
                self.telemetry.cp_vid_tracker.record_arrival(true);
            }
        }

        if self.drm_yield != DrmYieldTracker::Owned {
            self.demand_flip.on_drm_yield();
            self.mzd.wait_readable_with_extra(16, fds.ui_wake_fd);
            return;
        }

        self.flush_stale_post_idr_dmabufs(cp_vid.was_awaiting_post_idr_pre_input);
        self.maybe_settle_before_sync_swap(clock, cp_vid, in_live_carplay, fds.video_ipc_fd);

        let enter_demand_poll = match self.backend {
            Some(DisplayBackend::KodoGles(_)) => {
                let mut map_rt = self.map_rt.take();
                let map_frame = map_rt
                    .as_mut()
                    .and_then(|rt| rt.prepare_viewport_frame(&self.engine));
                let res = self.present_kodo_gles(
                    clock,
                    frame_start,
                    cp_vid,
                    in_live_carplay,
                    &fds,
                    map_frame,
                );
                self.map_rt = map_rt;
                res
            }
            Some(DisplayBackend::CpuDrm(_)) => {
                self.present_cpu_drm(frame_start, cp_vid, cam_vid, in_live_carplay);
                None
            }
            None => {
                self.mzd.wait_readable_with_extra(16, fds.ui_wake_fd);
                None
            }
        };

        if let Some(poll_drm_fd) = enter_demand_poll {
            let poll_fds = [
                poll_drm_fd.unwrap_or(-1),
                fds.video_ipc_fd.unwrap_or(-1),
                fds.camera_ipc_fd.unwrap_or(-1),
                self.mzd.hal_raw_fd().unwrap_or(-1),
                self.mzd.input_raw_fd().unwrap_or(-1),
                fds.ui_wake_fd.unwrap_or(-1),
                fds.continuity_fd.unwrap_or(-1),
            ];
            wait_for_demand_events(&poll_fds, DEMAND_CARPLAY_POLL_TIMEOUT_MS);
        }
    }

    fn flush_stale_post_idr_dmabufs(&mut self, was_awaiting_pre_input: bool) {
        if was_awaiting_pre_input || !self.subsys.is_awaiting_post_idr_reveal() {
            return;
        }
        if let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend {
            let flushed = host.discard_pending_dmabufs(self.video_ipc.as_ref());
            if flushed > 0 {
                gl_log!("CARPLAY_POST_IDR_REVEAL: flushed_stale_dmabufs={flushed}");
            }
        }
        self.demand_flip.clear_pending_present_rx();
    }

    fn maybe_settle_before_sync_swap(
        &mut self,
        clock: FrameClock,
        cp_vid: &mut TickCarPlayVideo,
        in_live_carplay: bool,
        video_ipc_fd: Option<RawFd>,
    ) {
        let needs_settle = if let Some(DisplayBackend::KodoGles(ref host)) = self.backend {
            let ef = self.engine.frame();
            let in_transition = frame_in_transition(ef, self.prev_set_scroll_sample);
            let demand_eligible = is_demand_carplay_eligible(
                DemandHostReadiness {
                    host_ready: host.is_demand_carplay_host_ready(),
                    video_ipc_connected: video_ipc_fd.is_some(),
                    guest_warmed_emitted: self.telemetry.guest_warmed_emitted,
                },
                DemandSceneState {
                    rev_hw: self.motion.rev_hw,
                    in_live_carplay,
                    in_transition,
                },
                ef,
            );
            !demand_eligible && self.demand_flip.is_in_flight()
        } else {
            false
        };
        if !needs_settle {
            return;
        }
        self.settle_in_flight_blocking();
        self.demand_flip.on_leave_demand_mode();
        if self.demand_flip.is_in_flight() {
            return;
        }
        let mut bound_now = None;
        if let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend
            && !host.is_flip_pending()
        {
            if (self.motion.rev_hw || self.engine.frame().screen == Screen::Reverse)
                && self.camera_ipc.is_some()
            {
                let _ = host.bind_pending_camera_dmabuf(self.camera_ipc.as_ref());
            }
            if cp_vid.bound_dmabuf_idx.is_none() {
                let force_bind = self.subsys.is_awaiting_post_idr_reveal()
                    || self.engine.frame().screen == Screen::CarPlay;
                bound_now = host.bind_pending_dmabuf(self.video_ipc.as_ref(), force_bind);
            }
        }
        if let Some(idx) = bound_now {
            cp_vid.bound_dmabuf_idx = Some(idx);
            cp_vid.bound_present_rx_us = self.demand_flip.take_present_rx();
            self.cp_video.carplay_video_frame_gen =
                self.cp_video.carplay_video_frame_gen.wrapping_add(1);
            let _ = self.subsys.on_carplay_video_frame(
                self.cp_video.carplay_video_frame_gen,
                clock.now_ms,
                &mut self.engine,
                clock.elapsed_s,
            );
        }
    }

    fn present_kodo_gles(
        &mut self,
        clock: FrameClock,
        frame_start: Instant,
        cp_vid: &mut TickCarPlayVideo,
        in_live_carplay: bool,
        fds: &PresentPollFds,
        map_frame: Option<&ViewportFrame>,
    ) -> Option<Option<RawFd>> {
        let ef = self.engine.frame();
        let screen_now = ef.screen;
        let rendered_scrim = ef.night_scrim_alpha;
        let in_transition = frame_in_transition(ef, self.prev_set_scroll_sample);
        self.prev_set_scroll_sample = (ef.set_scroll_y, ef.cat_x, ef.row_screen_y);

        let (demand_eligible, direct_overlay_eligible) =
            if let Some(DisplayBackend::KodoGles(ref host)) = self.backend {
                let demand = is_demand_carplay_eligible(
                    DemandHostReadiness {
                        host_ready: host.is_demand_carplay_host_ready(),
                        video_ipc_connected: fds.video_ipc_fd.is_some(),
                        guest_warmed_emitted: self.telemetry.guest_warmed_emitted,
                    },
                    DemandSceneState {
                        rev_hw: self.motion.rev_hw,
                        in_live_carplay,
                        in_transition,
                    },
                    ef,
                );
                let direct = is_direct_overlay_carplay_eligible(
                    demand,
                    host.is_direct_overlay_carplay_ready(),
                    ef,
                );
                (demand, direct)
            } else {
                return None;
            };

        let scene = FrameSceneSnapshot {
            screen: screen_now,
            in_live_carplay,
            rev_hw: self.motion.rev_hw,
            in_transition,
        };
        if demand_eligible {
            self.present_demand_gles(
                cp_vid,
                scene,
                rendered_scrim,
                direct_overlay_eligible,
                map_frame,
            )
        } else {
            self.present_sync_gles_swap(
                clock,
                frame_start,
                cp_vid,
                scene,
                rendered_scrim,
                fds.ui_wake_fd,
                map_frame,
            );
            None
        }
    }

    fn present_demand_gles(
        &mut self,
        cp_vid: &mut TickCarPlayVideo,
        scene: FrameSceneSnapshot,
        rendered_scrim: f32,
        direct_overlay_eligible: bool,
        map_frame: Option<&ViewportFrame>,
    ) -> Option<Option<RawFd>> {
        if let Some(poll_fd) =
            self.try_submit_direct_overlay(cp_vid, scene, rendered_scrim, direct_overlay_eligible)
        {
            return poll_fd;
        }

        let env = settle_env!(self);
        let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend else {
            return None;
        };
        if self.demand_flip.is_in_flight() || host.is_flip_pending() {
            return Some(host.drm_fd());
        }
        if cp_vid.bound_dmabuf_idx.is_none() {
            let force_bind =
                self.subsys.is_awaiting_post_idr_reveal() || scene.screen == Screen::CarPlay;
            if let Some(idx) = host.bind_pending_dmabuf(env.video_ipc, force_bind) {
                cp_vid.bound_dmabuf_idx = Some(idx);
                if cp_vid.bound_present_rx_us.is_none() {
                    cp_vid.bound_present_rx_us = self.demand_flip.take_present_rx();
                }
            }
        }

        let scrim_dirty = self.demand_flip.scrim_dirty(rendered_scrim);
        let needs_present = !self.demand_flip.is_settled_rendered()
            || cp_vid.bound_dmabuf_idx.is_some()
            || scrim_dirty
            || (!direct_overlay_eligible && host.is_direct_overlay_active());
        if needs_present {
            let flip_t0 = Instant::now();
            match host.render_and_begin_flip_with_camera(
                env.engine,
                env.rev_hw,
                env.video_ipc,
                env.camera_ipc,
                map_frame,
            ) {
                Ok(KodoFlipSubmit::Completed(metrics)) => {
                    let was_idle_parked = self.demand_flip.on_demand_flip_completed(rendered_scrim);
                    let done_us = mono_now_us();
                    self.telemetry.record_completed_gles(
                        host,
                        metrics,
                        CompletedGlesFrameMeta {
                            flip_t0,
                            frame_us: flip_t0.elapsed().as_micros() as u64,
                            scene,
                            bound_dmabuf_idx: cp_vid.bound_dmabuf_idx,
                            proj_frame_updated: cp_vid.proj_frame_updated,
                            flip_mode: FlipMode::DemandGles,
                            was_idle_parked,
                            present_rx_us: cp_vid.bound_present_rx_us,
                            submit_done_us: Some(done_us),
                        },
                        env,
                    );
                    None
                }
                Ok(KodoFlipSubmit::Pending(pending)) => {
                    self.demand_flip
                        .on_demand_flip_pending(rendered_scrim, |was_idle_parked| {
                            InFlightDemandFlip {
                                pending,
                                bound_dmabuf_idx: cp_vid.bound_dmabuf_idx,
                                present_rx_us: cp_vid.bound_present_rx_us,
                                submit_done_us: mono_now_us(),
                                flip_mode: FlipMode::DemandGles,
                                scene,
                                was_idle_parked,
                                timeout_logged: false,
                            }
                        });
                    Some(host.drm_fd())
                }
                Err(e) => {
                    gl_warn!("GREENLIGHT_KODO_SWAP_ERR: {e}");
                    thread::sleep(Duration::from_millis(2));
                    None
                }
            }
        } else if !host.has_pending_dmabuf() {
            self.demand_flip.mark_parked_idle();
            self.telemetry.fps_tracker.note_demand_idle();
            Some(None)
        } else {
            None
        }
    }

    /// Returns `Some(poll_result)` when a direct overlay flip was submitted (or already in flight),
    /// or `None` when the caller should fall through to GLES2 presentation on this frame.
    fn try_submit_direct_overlay(
        &mut self,
        cp_vid: &mut TickCarPlayVideo,
        scene: FrameSceneSnapshot,
        rendered_scrim: f32,
        direct_overlay_eligible: bool,
    ) -> Option<Option<Option<RawFd>>> {
        let env = settle_env!(self);
        let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend else {
            return Some(None);
        };
        if self.demand_flip.is_in_flight() || host.is_flip_pending() {
            return Some(Some(host.drm_fd()));
        }
        if !(direct_overlay_eligible && host.has_pending_dmabuf()) {
            return None;
        }
        let flip_t0 = Instant::now();
        let direct_rx_us = cp_vid
            .bound_present_rx_us
            .take()
            .or_else(|| self.demand_flip.take_present_rx());
        match host.begin_direct_overlay_carplay_flip(
            env.engine,
            env.rev_hw,
            env.video_ipc,
            env.camera_ipc,
        ) {
            Ok(Some((slot_idx, KodoFlipSubmit::Completed(metrics)))) => {
                let was_idle_parked = self.demand_flip.on_demand_flip_completed(rendered_scrim);
                let done_us = mono_now_us();
                self.telemetry.record_completed_gles(
                    host,
                    metrics,
                    CompletedGlesFrameMeta {
                        flip_t0,
                        frame_us: flip_t0.elapsed().as_micros() as u64,
                        scene,
                        bound_dmabuf_idx: Some(slot_idx),
                        proj_frame_updated: cp_vid.proj_frame_updated,
                        flip_mode: FlipMode::DirectOverlay,
                        was_idle_parked,
                        present_rx_us: direct_rx_us,
                        submit_done_us: Some(done_us),
                    },
                    env,
                );
                Some(None)
            }
            Ok(Some((slot_idx, KodoFlipSubmit::Pending(pending)))) => {
                self.demand_flip
                    .on_demand_flip_pending(rendered_scrim, |was_idle_parked| InFlightDemandFlip {
                        pending,
                        bound_dmabuf_idx: Some(slot_idx),
                        present_rx_us: direct_rx_us,
                        submit_done_us: mono_now_us(),
                        flip_mode: FlipMode::DirectOverlay,
                        scene,
                        was_idle_parked,
                        timeout_logged: false,
                    });
                Some(Some(host.drm_fd()))
            }
            Ok(None) | Err(_) => {
                cp_vid.bound_present_rx_us = direct_rx_us;
                None
            }
        }
    }

    fn present_sync_gles_swap(
        &mut self,
        clock: FrameClock,
        frame_start: Instant,
        cp_vid: &mut TickCarPlayVideo,
        scene: FrameSceneSnapshot,
        rendered_scrim: f32,
        ui_wake_fd: Option<RawFd>,
        map_frame: Option<&ViewportFrame>,
    ) {
        let mut bound_now = None;
        if cp_vid.bound_dmabuf_idx.is_none()
            && let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend
        {
            let force_bind =
                self.subsys.is_awaiting_post_idr_reveal() || scene.screen == Screen::CarPlay;
            bound_now = host.bind_pending_dmabuf(self.video_ipc.as_ref(), force_bind);
        }
        if let Some(idx) = bound_now {
            cp_vid.bound_dmabuf_idx = Some(idx);
            let _ = self.demand_flip.take_present_rx();
            self.cp_video.carplay_video_frame_gen =
                self.cp_video.carplay_video_frame_gen.wrapping_add(1);
            let _ = self.subsys.on_carplay_video_frame(
                self.cp_video.carplay_video_frame_gen,
                clock.now_ms,
                &mut self.engine,
                clock.elapsed_s,
            );
        }

        let env = settle_env!(self);
        let Some(DisplayBackend::KodoGles(ref mut host)) = self.backend else {
            return;
        };
        let flip_t0 = Instant::now();
        let mut pace_sim = false;
        match host.render_and_swap_with_camera(
            env.engine,
            env.rev_hw,
            env.video_ipc,
            env.camera_ipc,
            map_frame,
        ) {
            Ok(metrics) => {
                let was_idle_parked = self.demand_flip.on_sync_swap_completed(rendered_scrim);
                self.telemetry.record_completed_gles(
                    host,
                    metrics,
                    CompletedGlesFrameMeta {
                        flip_t0,
                        frame_us: flip_t0.elapsed().as_micros() as u64,
                        scene,
                        bound_dmabuf_idx: cp_vid.bound_dmabuf_idx,
                        proj_frame_updated: cp_vid.proj_frame_updated,
                        flip_mode: FlipMode::SyncSwap,
                        was_idle_parked,
                        present_rx_us: None,
                        submit_done_us: None,
                    },
                    env,
                );
                pace_sim = !host.is_drm_kms();
            }
            Err(e) => {
                self.demand_flip.on_leave_demand_mode();
                gl_warn!("GREENLIGHT_KODO_SWAP_ERR: {e}");
                thread::sleep(Duration::from_millis(2));
            }
        }
        if pace_sim {
            let target = Duration::from_micros(15_500);
            let elapsed = frame_start.elapsed();
            if elapsed < target {
                let rem_ms = (target - elapsed).as_millis().min(15) as i32;
                if rem_ms > 0 {
                    self.mzd.wait_readable_with_extra(rem_ms, ui_wake_fd);
                }
            }
        }
    }
}
