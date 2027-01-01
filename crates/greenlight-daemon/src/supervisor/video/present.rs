// SPDX-License-Identifier: GPL-3.0-or-later
//! 60 Hz frame presentation across Vivante GC2000 GLES2 (demand-driven CarPlay, zero-GPU `DP-FG`
//! atomic `NV12` overlay, and synchronous 60 Hz swaps) and unified demand-event polling.

use super::carplay::TickCarPlayVideo;
use super::telemetry::CompletedGlesFrameMeta;
use super::{VideoExternalRefs, VideoPresentationPipeline};
use crate::kodo_host::PacedDmabufClient;
use crate::kodo_host::linux_gles::KodoFlipSubmit;
use crate::log_ts::mono_now_us;
use crate::supervisor::display_backend::DrmYieldTracker;
use crate::supervisor::drm_flip::{
    DEMAND_CARPLAY_POLL_TIMEOUT_MS, FlipMode, FrameSceneSnapshot, InFlightDemandFlip,
    is_direct_overlay_carplay_eligible, wait_for_demand_events,
};
use crate::supervisor::hal_bridge::HalBridge;
use greenlight_kodo::state::Screen;
use greenlight_maps::ViewportFrame;
use std::os::unix::io::RawFd;
use std::thread;
use std::time::{Duration, Instant};

/// External poll file descriptors multiplexed with DRM VSync while demand-idle or flip-pending.
#[derive(Clone, Copy)]
pub(in crate::supervisor) struct ExternalPollFds {
    pub(in crate::supervisor) ui_wake_fd: RawFd,
    pub(in crate::supervisor) hal_fd: Option<RawFd>,
    pub(in crate::supervisor) continuity_fd: Option<RawFd>,
}

/// Borrowed per-frame inputs passed into [`VideoPresentationPipeline::present_and_pace`].
#[derive(Clone, Copy)]
pub(in crate::supervisor) struct PresentFrameInputs<'a> {
    pub(in crate::supervisor) frame_start: Instant,
    pub(in crate::supervisor) in_live_carplay: bool,
    pub(in crate::supervisor) map_frame: Option<&'a ViewportFrame>,
    pub(in crate::supervisor) ext_fds: ExternalPollFds,
    pub(in crate::supervisor) hal: &'a HalBridge,
    pub(in crate::supervisor) ext: VideoExternalRefs<'a>,
}

/// Outcome of presenting a GLES2 / overlay frame in demand-driven CarPlay mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PresentOutcome {
    /// Proceed immediately to the next loop iteration (flip completed synchronously or swap error).
    Continue,
    /// Park on unified `poll()` waiting for DRM VSync (when `drm_fd` is `Some`) or new IPC/input.
    WaitForEvents { drm_fd: Option<RawFd> },
}

/// Outcome of attempting the zero-GPU hardware `DP-FG` atomic `NV12` overlay fast path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverlayAttempt {
    /// Overlay flip was submitted (or a prior flip is already in flight); stop presentation here.
    Submitted(PresentOutcome),
    /// Overlay not eligible or fell back; continue into GLES2 rendering for this frame.
    FallbackToGles,
}

impl VideoPresentationPipeline {
    /// Present the current frame (demand CarPlay / direct `DP-FG` overlay / sync GLES2) and park
    /// on unified `poll()` when demand-idle or cooperatively yielded to Layer 1.
    pub(in crate::supervisor) fn present_and_pace(
        &mut self,
        cp_vid: &mut TickCarPlayVideo,
        inputs: PresentFrameInputs<'_>,
    ) {
        if !inputs.in_live_carplay || !cp_vid.dmabuf_live {
            self.telemetry.cp_vid_tracker.reset_stream_gap();
        } else {
            for _ in 0..cp_vid.dmabuf_dropped {
                self.telemetry.cp_vid_tracker.record_arrival(true);
            }
        }

        if self.drm_yield != DrmYieldTracker::Owned {
            self.demand_flip.on_drm_yield();
            inputs
                .hal
                .wait_readable_with_extra(16, Some(inputs.ext_fds.ui_wake_fd));
            return;
        }

        self.maybe_settle_before_sync_swap(cp_vid, inputs.in_live_carplay, inputs.ext);

        let outcome = if self.host.is_some() {
            self.present_kodo_gles(cp_vid, inputs)
        } else {
            inputs
                .hal
                .wait_readable_with_extra(16, Some(inputs.ext_fds.ui_wake_fd));
            PresentOutcome::Continue
        };

        if let PresentOutcome::WaitForEvents { drm_fd } = outcome {
            let poll_fds = [
                drm_fd.unwrap_or(-1),
                self.video_ipc
                    .as_ref()
                    .and_then(PacedDmabufClient::raw_fd)
                    .unwrap_or(-1),
                self.camera_ipc
                    .as_ref()
                    .and_then(PacedDmabufClient::raw_fd)
                    .unwrap_or(-1),
                inputs.ext_fds.hal_fd.unwrap_or(-1),
                inputs.ext_fds.ui_wake_fd,
                inputs.ext_fds.continuity_fd.unwrap_or(-1),
            ];
            wait_for_demand_events(&poll_fds, DEMAND_CARPLAY_POLL_TIMEOUT_MS);
        }
    }

    fn maybe_settle_before_sync_swap(
        &mut self,
        cp_vid: &mut TickCarPlayVideo,
        in_live_carplay: bool,
        ext: VideoExternalRefs<'_>,
    ) {
        let in_transition = self.current_in_transition(ext.engine);
        let demand_eligible = self.is_demand_eligible(ext.engine, in_live_carplay, in_transition);
        if demand_eligible || !self.demand_flip.is_in_flight() {
            return;
        }
        self.settle_in_flight_blocking(ext);
        self.demand_flip.on_leave_demand_mode();
        if self.demand_flip.is_in_flight() {
            return;
        }
        if self.host.as_ref().is_none_or(|h| h.is_flip_pending()) {
            return;
        }
        if (ext.engine.hw_reverse_engaged() || ext.engine.frame().screen == Screen::Reverse)
            && self.camera_ipc.is_some()
            && let Some(ref mut host) = self.host
        {
            let _ = host.bind_pending_camera_dmabuf(self.camera_ipc.as_ref());
        }
        if cp_vid.bound_dmabuf_idx.is_none() {
            let (bound_idx, rx_us) = self.bind_pending_carplay_dmabuf(ext.engine.frame().screen);
            if let Some(idx) = bound_idx {
                cp_vid.bound_dmabuf_idx = Some(idx);
                cp_vid.bound_present_rx_us = rx_us;
            }
        }
    }

    fn present_kodo_gles(
        &mut self,
        cp_vid: &mut TickCarPlayVideo,
        inputs: PresentFrameInputs<'_>,
    ) -> PresentOutcome {
        let ef = inputs.ext.engine.frame();
        let screen_now = ef.screen;
        let rendered_scrim = ef.night_scrim_alpha;
        let in_transition = self.current_in_transition(inputs.ext.engine);
        self.prev_set_scroll_sample = (ef.set_scroll_y, ef.cat_x, ef.row_screen_y);

        let demand_eligible =
            self.is_demand_eligible(inputs.ext.engine, inputs.in_live_carplay, in_transition);
        let direct_overlay_eligible = self.host.as_ref().is_some_and(|h| {
            is_direct_overlay_carplay_eligible(
                demand_eligible,
                h.is_direct_overlay_carplay_ready(),
                ef,
            )
        });

        let scene = FrameSceneSnapshot {
            screen: screen_now,
            in_live_carplay: inputs.in_live_carplay,
            rev_hw: inputs.ext.engine.hw_reverse_engaged(),
            in_transition,
        };
        if demand_eligible {
            self.present_demand_gles(
                cp_vid,
                scene,
                rendered_scrim,
                direct_overlay_eligible,
                inputs.map_frame,
                inputs.ext,
            )
        } else {
            self.present_sync_gles_swap(cp_vid, scene, rendered_scrim, inputs);
            PresentOutcome::Continue
        }
    }

    fn present_demand_gles(
        &mut self,
        cp_vid: &mut TickCarPlayVideo,
        scene: FrameSceneSnapshot,
        rendered_scrim: f32,
        direct_overlay_eligible: bool,
        map_frame: Option<&ViewportFrame>,
        ext: VideoExternalRefs<'_>,
    ) -> PresentOutcome {
        if let OverlayAttempt::Submitted(outcome) = self.try_submit_direct_overlay(
            cp_vid,
            scene,
            rendered_scrim,
            direct_overlay_eligible,
            ext,
        ) {
            return outcome;
        }

        if cp_vid.bound_dmabuf_idx.is_none() {
            let (bound_idx, rx_us) = self.bind_pending_carplay_dmabuf(scene.screen);
            if let Some(idx) = bound_idx {
                cp_vid.bound_dmabuf_idx = Some(idx);
                if cp_vid.bound_present_rx_us.is_none() {
                    cp_vid.bound_present_rx_us = rx_us;
                }
            }
        }

        let Some(ref mut host) = self.host else {
            return PresentOutcome::Continue;
        };
        if self.demand_flip.is_in_flight() || host.is_flip_pending() {
            return PresentOutcome::WaitForEvents {
                drm_fd: host.drm_fd(),
            };
        }

        let scrim_dirty = self.demand_flip.scrim_dirty(rendered_scrim);
        let needs_present = !self.demand_flip.is_settled_rendered()
            || cp_vid.bound_dmabuf_idx.is_some()
            || scrim_dirty
            || (!direct_overlay_eligible && host.is_direct_overlay_active());
        if needs_present {
            let flip_t0 = Instant::now();
            match host.render_and_begin_flip_with_camera(
                ext.engine,
                self.video_ipc.as_ref(),
                self.camera_ipc.as_ref(),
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
                            flip_mode: FlipMode::DemandGles,
                            was_idle_parked,
                            present_rx_us: cp_vid.bound_present_rx_us,
                            submit_done_us: Some(done_us),
                        },
                        ext,
                    );
                    PresentOutcome::Continue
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
                    PresentOutcome::WaitForEvents {
                        drm_fd: host.drm_fd(),
                    }
                }
                Err(e) => {
                    gl_warn!("GREENLIGHT_KODO_SWAP_ERR: {e}");
                    thread::sleep(Duration::from_millis(2));
                    PresentOutcome::Continue
                }
            }
        } else if !host.has_pending_dmabuf() {
            if self.demand_flip.poll_idle_prewarm_ready(Instant::now())
                && host
                    .step_idle_vehicle_3d_prewarm(ext.engine, self.telemetry.guest_warmed_emitted)
            {
                self.demand_flip.on_idle_prewarm_stepped(Instant::now());
            }
            self.demand_flip.mark_parked_idle();
            self.telemetry.fps_tracker.note_demand_idle();
            PresentOutcome::WaitForEvents { drm_fd: None }
        } else {
            PresentOutcome::Continue
        }
    }

    fn try_submit_direct_overlay(
        &mut self,
        cp_vid: &mut TickCarPlayVideo,
        scene: FrameSceneSnapshot,
        rendered_scrim: f32,
        direct_overlay_eligible: bool,
        ext: VideoExternalRefs<'_>,
    ) -> OverlayAttempt {
        let Some(ref mut host) = self.host else {
            return OverlayAttempt::Submitted(PresentOutcome::Continue);
        };
        if self.demand_flip.is_in_flight() || host.is_flip_pending() {
            return OverlayAttempt::Submitted(PresentOutcome::WaitForEvents {
                drm_fd: host.drm_fd(),
            });
        }
        if !(direct_overlay_eligible && host.has_pending_dmabuf()) {
            return OverlayAttempt::FallbackToGles;
        }
        let flip_t0 = Instant::now();
        match host.begin_direct_overlay_carplay_flip(
            ext.engine,
            self.video_ipc.as_ref(),
            self.camera_ipc.as_ref(),
        ) {
            Ok(Some((slot_idx, KodoFlipSubmit::Completed(metrics)))) => {
                let direct_rx_us = cp_vid
                    .bound_present_rx_us
                    .take()
                    .or_else(|| self.demand_flip.take_present_rx_for_slot(slot_idx));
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
                        flip_mode: FlipMode::DirectOverlay,
                        was_idle_parked,
                        present_rx_us: direct_rx_us,
                        submit_done_us: Some(done_us),
                    },
                    ext,
                );
                OverlayAttempt::Submitted(PresentOutcome::Continue)
            }
            Ok(Some((slot_idx, KodoFlipSubmit::Pending(pending)))) => {
                let direct_rx_us = cp_vid
                    .bound_present_rx_us
                    .take()
                    .or_else(|| self.demand_flip.take_present_rx_for_slot(slot_idx));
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
                OverlayAttempt::Submitted(PresentOutcome::WaitForEvents {
                    drm_fd: host.drm_fd(),
                })
            }
            Ok(None) | Err(_) => OverlayAttempt::FallbackToGles,
        }
    }

    fn present_sync_gles_swap(
        &mut self,
        cp_vid: &mut TickCarPlayVideo,
        scene: FrameSceneSnapshot,
        rendered_scrim: f32,
        inputs: PresentFrameInputs<'_>,
    ) {
        if cp_vid.bound_dmabuf_idx.is_none() {
            let (bound_idx, _) = self.bind_pending_carplay_dmabuf(scene.screen);
            if let Some(idx) = bound_idx {
                cp_vid.bound_dmabuf_idx = Some(idx);
            }
        }

        let Some(ref mut host) = self.host else {
            return;
        };
        let flip_t0 = Instant::now();
        let mut pace_sim = false;
        match host.render_and_swap_with_camera(
            inputs.ext.engine,
            self.video_ipc.as_ref(),
            self.camera_ipc.as_ref(),
            inputs.map_frame,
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
                        flip_mode: FlipMode::SyncSwap,
                        was_idle_parked,
                        present_rx_us: None,
                        submit_done_us: None,
                    },
                    inputs.ext,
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
            let elapsed = inputs.frame_start.elapsed();
            if elapsed < target {
                let rem_ms = (target - elapsed).as_millis().min(15) as i32;
                if rem_ms > 0 {
                    inputs
                        .hal
                        .wait_readable_with_extra(rem_ms, Some(inputs.ext_fds.ui_wake_fd));
                }
            }
        }
    }
}
