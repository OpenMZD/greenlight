// SPDX-License-Identifier: GPL-3.0-or-later
//! Per-frame GLES/DMABUF flip telemetry, async flip settling/watchdog, CPU DRM presentation, and
//! periodic `UI_FPS` reporting.

use super::boot_waterfall::{BootWaterfall, emit_guest_warmed_once};
use super::camera_video::TickCameraVideo;
use super::carplay_video::TickCarPlayVideo;
use super::ctx::SupervisorCtx;
use super::display_backend::DisplayBackend;
use super::drm_flip::{
    DEMAND_FLIP_WATCHDOG_TIMEOUT, DemandFlipState, FlipMode, FlipPacing, FrameSceneSnapshot,
    classify_gles_missed_vsync,
};
use super::screen_label;
use crate::display::{CpuCarPlayFrame, CpuPresentArgs};
use crate::kodo_host::PacedDmabufClient;
use crate::kodo_host::linux_gles::{KodoGlesHost, KodoSwapMetrics};
use crate::log_ts::{
    CarPlayVideoFpsTracker, FrameCadence, FrameMetricsSample, UiFpsLogTracker, mono_now_ms,
    mono_now_us,
};
use greenlight_daemon::profiler::BootStage;
use greenlight_kodo::state::KodoEngine;
use greenlight_recorder::{FlightEmitter, FlightEvent};
use std::path::Path;
use std::time::{Duration, Instant};

pub(super) struct CompletedGlesFrameMeta {
    pub(super) flip_t0: Instant,
    pub(super) frame_us: u64,
    pub(super) scene: FrameSceneSnapshot,
    pub(super) bound_dmabuf_idx: Option<u32>,
    pub(super) proj_frame_updated: bool,
    pub(super) flip_mode: FlipMode,
    pub(super) was_idle_parked: bool,
    pub(super) present_rx_us: Option<u64>,
    pub(super) submit_done_us: Option<u64>,
}

/// Borrowed environment passed into [`FrameTelemetryState`] settle/record calls so telemetry stays
/// self-owned inside `SupervisorCtx` without self-referential lifetimes.
#[derive(Clone, Copy)]
pub(super) struct FlipSettleEnv<'a> {
    pub(super) engine: &'a KodoEngine,
    pub(super) rev_hw: bool,
    pub(super) video_ipc: Option<&'a PacedDmabufClient>,
    pub(super) camera_ipc: Option<&'a PacedDmabufClient>,
    pub(super) run_dir: &'a Path,
    pub(super) waterfall: &'a BootWaterfall,
    pub(super) ui_rec: &'a FlightEmitter,
}

/// Shared per-frame telemetry, boot-waterfall, and DMABUF presentation counters across synchronous
/// 60 Hz swaps and non-blocking demand-driven CarPlay flips.
pub(super) struct FrameTelemetryState {
    pub(super) profile_stutters: bool,
    pub(super) fps_tracker: UiFpsLogTracker,
    pub(super) cp_vid_tracker: CarPlayVideoFpsTracker,
    pub(super) dmabuf_frames_presented: u64,
    pub(super) last_overlay_flip: Instant,
    pub(super) guest_warmed_emitted: bool,
    pub(super) backend_tag: &'static str,
    pub(super) boot_t: Instant,
}

impl FrameTelemetryState {
    pub(super) fn new(profile_stutters: bool, backend_tag: &'static str, boot_t: Instant) -> Self {
        Self {
            profile_stutters,
            fps_tracker: UiFpsLogTracker::new(mono_now_ms()),
            cp_vid_tracker: CarPlayVideoFpsTracker::new(mono_now_us()),
            dmabuf_frames_presented: 0,
            last_overlay_flip: Instant::now(),
            guest_warmed_emitted: false,
            backend_tag,
            boot_t,
        }
    }

    pub(super) fn record_completed_gles(
        &mut self,
        host: &KodoGlesHost,
        metrics: KodoSwapMetrics,
        meta: CompletedGlesFrameMeta,
        env: FlipSettleEnv<'_>,
    ) {
        let telem = metrics.telem;
        let demand_driven = meta.flip_mode.is_demand();
        let direct_overlay = meta.flip_mode.is_direct_overlay();
        let actual_missed_vsync = classify_gles_missed_vsync(
            host.is_drm_kms(),
            metrics.render_us,
            telem.gpu_wait_us,
            telem.missed_vsync,
            FlipPacing::from_flags(demand_driven, meta.was_idle_parked),
        );
        if self.profile_stutters
            && meta.frame_us > 20_000
            && (!(demand_driven || meta.was_idle_parked) || actual_missed_vsync)
        {
            gl_log!(
                "STUTTER_FRAME: view={:?} frame_us={} render_us={} swap_us={} draws={} rib_v={} txt_v={} mist={} comp={} kawase={} vbo_grow={} demand={}",
                meta.scene.screen,
                meta.frame_us,
                metrics.render_us,
                metrics.swap_us,
                metrics.stats.draw_calls,
                metrics.stats.ribbon_verts,
                metrics.stats.text_verts,
                u8::from(metrics.stats.mist_ran),
                u8::from(metrics.stats.backdrop_composited),
                metrics.stats.kawase_passes,
                metrics.stats.vbo_grow_count,
                u8::from(demand_driven),
            );
        }
        self.fps_tracker.record_frame_sample(FrameMetricsSample {
            render_us: metrics.render_us,
            gpu_wait_us: telem.gpu_wait_us,
            frame_us: meta.frame_us,
            kawase_ran: metrics.kawase_ran,
            missed_vsync: actual_missed_vsync,
            in_transition: meta.scene.in_transition,
            cadence: if demand_driven {
                FrameCadence::DemandDriven
            } else {
                FrameCadence::Fixed60Hz
            },
        });
        if !self.guest_warmed_emitted && host.is_post_warm_ready() {
            self.guest_warmed_emitted = true;
            emit_guest_warmed_once(
                env.waterfall,
                env.run_dir,
                self.backend_tag,
                self.boot_t.elapsed().as_millis(),
            );
        }
        if let Some(buf_idx) = meta.bound_dmabuf_idx {
            self.dmabuf_frames_presented += 1;
            if meta.scene.in_live_carplay {
                let now_us = mono_now_us();
                if demand_driven {
                    let rx_to_flip_us = meta
                        .present_rx_us
                        .zip(meta.submit_done_us)
                        .map(|(rx, sub)| sub.saturating_sub(rx));
                    let rx_to_vsync_us = meta.present_rx_us.map(|rx| now_us.saturating_sub(rx));
                    self.cp_vid_tracker.record_demand_present(
                        now_us,
                        rx_to_flip_us,
                        rx_to_vsync_us,
                        direct_overlay,
                    );
                } else {
                    self.cp_vid_tracker.record_present(now_us);
                }
            }
            if !meta.scene.rev_hw {
                env.waterfall
                    .emit_stage(BootStage::FirstIdrOnGlass, Some("dmabuf"));
            }
            let gap_us = meta
                .flip_t0
                .duration_since(self.last_overlay_flip)
                .as_micros() as u32;
            self.last_overlay_flip = Instant::now();
            env.ui_rec.emit(FlightEvent::DrmFlip {
                seq: self.dmabuf_frames_presented as u32,
                plane: u32::from(direct_overlay),
                fb: buf_idx,
                flip_us: telem.gpu_wait_us as u32,
                gap_us,
                view: screen_label(meta.scene.screen).into(),
                live: meta.scene.in_live_carplay,
                dmabuf: true,
            });
        } else if meta.proj_frame_updated && !meta.scene.rev_hw && meta.scene.in_live_carplay {
            self.cp_vid_tracker.record_present(mono_now_us());
            env.waterfall
                .emit_stage(BootStage::FirstIdrOnGlass, Some("shm"));
        }
    }

    pub(super) fn poll_in_flight(
        &mut self,
        demand: &mut DemandFlipState,
        backend: &mut Option<DisplayBackend>,
        env: FlipSettleEnv<'_>,
    ) -> bool {
        let Some(mut inflight) = demand.in_flight.take() else {
            return false;
        };
        let Some(DisplayBackend::KodoGles(ref mut host)) = *backend else {
            return false;
        };
        match host.poll_pending_flip(
            inflight.pending,
            env.engine,
            env.rev_hw,
            env.video_ipc,
            env.camera_ipc,
        ) {
            Ok(Some(metrics)) => {
                demand.on_in_flight_completed();
                self.record_completed_gles(
                    host,
                    metrics,
                    inflight.into_completed_meta(metrics),
                    env,
                );
                true
            }
            Ok(None) => {
                if !host.is_flip_pending() {
                    return false;
                }
                if inflight.pending.submit_t0.elapsed() >= DEMAND_FLIP_WATCHDOG_TIMEOUT {
                    match host.wait_pending_flip(
                        inflight.pending,
                        Duration::from_millis(5),
                        env.engine,
                        env.rev_hw,
                        env.video_ipc,
                        env.camera_ipc,
                    ) {
                        Ok(Some(metrics)) => {
                            demand.on_in_flight_completed();
                            self.record_completed_gles(
                                host,
                                metrics,
                                inflight.into_completed_meta(metrics),
                                env,
                            );
                            return true;
                        }
                        Ok(None) => {
                            if !inflight.timeout_logged {
                                inflight.timeout_logged = true;
                                gl_warn!(
                                    "GREENLIGHT_KODO_DEMAND_FLIP_TIMEOUT: elapsed_ms={}",
                                    inflight.pending.submit_t0.elapsed().as_millis()
                                );
                            }
                        }
                        Err(e) => {
                            gl_warn!("GREENLIGHT_KODO_SWAP_ERR: {e}");
                            if !host.is_flip_pending() {
                                return false;
                            }
                        }
                    }
                }
                demand.in_flight = Some(inflight);
                false
            }
            Err(e) => {
                gl_warn!("GREENLIGHT_KODO_SWAP_ERR: {e}");
                if host.is_flip_pending() {
                    demand.in_flight = Some(inflight);
                }
                false
            }
        }
    }

    pub(super) fn settle_in_flight_blocking(
        &mut self,
        demand: &mut DemandFlipState,
        backend: &mut Option<DisplayBackend>,
        env: FlipSettleEnv<'_>,
    ) {
        let Some(inflight) = demand.in_flight.take() else {
            return;
        };
        let Some(DisplayBackend::KodoGles(ref mut host)) = *backend else {
            return;
        };
        match host.wait_pending_flip(
            inflight.pending,
            DEMAND_FLIP_WATCHDOG_TIMEOUT,
            env.engine,
            env.rev_hw,
            env.video_ipc,
            env.camera_ipc,
        ) {
            Ok(Some(metrics)) => {
                demand.on_in_flight_completed();
                self.record_completed_gles(
                    host,
                    metrics,
                    inflight.into_completed_meta(metrics),
                    env,
                );
            }
            Ok(None) => {
                if host.is_flip_pending() {
                    gl_warn!(
                        "GREENLIGHT_KODO_DEMAND_FLIP_SETTLE_TIMEOUT: elapsed_ms={}",
                        inflight.pending.submit_t0.elapsed().as_millis()
                    );
                    demand.in_flight = Some(inflight);
                }
            }
            Err(e) => {
                gl_warn!("GREENLIGHT_KODO_SWAP_ERR: {e}");
                if host.is_flip_pending() {
                    demand.in_flight = Some(inflight);
                }
            }
        }
    }

    pub(super) fn settle_for_video_reset(
        &mut self,
        demand: &mut DemandFlipState,
        backend: &mut Option<DisplayBackend>,
        env: FlipSettleEnv<'_>,
    ) {
        self.settle_in_flight_blocking(demand, backend, env);
        demand.on_video_reset();
    }

    pub(super) fn settle_for_drm_yield(
        &mut self,
        demand: &mut DemandFlipState,
        backend: &mut Option<DisplayBackend>,
        env: FlipSettleEnv<'_>,
    ) {
        self.settle_in_flight_blocking(demand, backend, env);
        demand.on_drm_yield();
    }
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
    /// Step 5a-pre: Poll any in-flight non-blocking demand-driven CarPlay flip for VSync completion.
    pub(super) fn poll_in_flight_demand_flip(&mut self) {
        if !self.demand_flip.is_in_flight() {
            return;
        }
        let env = settle_env!(self);
        self.telemetry
            .poll_in_flight(&mut self.demand_flip, &mut self.backend, env);
    }

    pub(super) fn settle_in_flight_blocking(&mut self) {
        let env = settle_env!(self);
        self.telemetry
            .settle_in_flight_blocking(&mut self.demand_flip, &mut self.backend, env);
    }

    pub(super) fn settle_for_video_reset(&mut self) {
        let env = settle_env!(self);
        self.telemetry
            .settle_for_video_reset(&mut self.demand_flip, &mut self.backend, env);
    }

    pub(super) fn settle_for_drm_yield(&mut self) {
        let env = settle_env!(self);
        self.telemetry
            .settle_for_drm_yield(&mut self.demand_flip, &mut self.backend, env);
    }

    pub(super) fn present_cpu_drm(
        &mut self,
        frame_start: Instant,
        cp_vid: &TickCarPlayVideo,
        cam_vid: TickCameraVideo,
        in_live_carplay: bool,
    ) {
        let Some(DisplayBackend::CpuDrm(ref mut cpu)) = self.backend else {
            return;
        };
        let carplay_frame =
            (in_live_carplay && cp_vid.shm_carplay_live).then_some(CpuCarPlayFrame {
                buf: &self.scratch.proj_buf,
                updated: cp_vid.proj_frame_updated,
            });
        let camera_frame = cam_vid
            .cam_locked
            .then_some(self.scratch.cam_buf.as_slice());
        let presented = cpu.present_frame(CpuPresentArgs {
            engine: &self.engine,
            rev_hw: self.motion.rev_hw,
            carplay_frame,
            camera_frame,
            frame_start,
        });
        if !presented {
            return;
        }
        if !self.telemetry.guest_warmed_emitted {
            self.telemetry.guest_warmed_emitted = true;
            emit_guest_warmed_once(
                &self.waterfall,
                self.mzd.run_dir(),
                self.telemetry.backend_tag,
                self.boot.boot_t.elapsed().as_millis(),
            );
        }
        self.telemetry
            .fps_tracker
            .record_frame(0, 0, 0, false, false, false);
        if !in_live_carplay || !cp_vid.shm_carplay_live {
            self.telemetry.cp_vid_tracker.reset_stream_gap();
        } else if cp_vid.proj_frame_updated && !self.motion.rev_hw {
            self.telemetry.cp_vid_tracker.record_present(mono_now_us());
            self.waterfall
                .emit_stage(BootStage::FirstIdrOnGlass, Some("cpu_shm"));
        }
    }

    pub(super) fn log_fps_if_due(&mut self, cp_vid: &TickCarPlayVideo, in_live_carplay: bool) {
        let Some(rep) = self.telemetry.fps_tracker.evaluate(mono_now_ms()) else {
            return;
        };
        let screen_now = self.engine.frame().screen;
        let carplay_live = self.cp_video.last_carplay_live;
        let cp_vid_suffix = self
            .telemetry
            .cp_vid_tracker
            .take_report(
                mono_now_us(),
                in_live_carplay && (cp_vid.dmabuf_live || cp_vid.shm_carplay_live),
            )
            .map(|v| v.format_log_suffix())
            .unwrap_or_default();
        match &self.backend {
            Some(DisplayBackend::KodoGles(_)) => {
                if rep.missed_vsync > 0 || rep.anomaly {
                    gl_log!(
                        "UI_FPS: {:.1} fps (view={:?} carplay_live={} dmabuf={} overlay_frames={} kodo_gles2=true render_avg_us={} gpu_avg_us={} kawase_runs={} missed_vsync={} max_frame_ms={:.1} trans_max_ms={:.1}{}{})",
                        rep.fps,
                        screen_now,
                        carplay_live,
                        cp_vid.dmabuf_live,
                        self.telemetry.dmabuf_frames_presented,
                        rep.avg_render_us,
                        rep.avg_gpu_us,
                        rep.kawase_runs,
                        rep.missed_vsync,
                        rep.max_frame_us as f64 / 1000.0,
                        rep.transition_max_us as f64 / 1000.0,
                        if rep.anomaly { " anomaly=1" } else { "" },
                        cp_vid_suffix
                    );
                } else {
                    gl_log!(
                        "UI_FPS: {:.1} fps (view={:?} carplay_live={} dmabuf={} overlay_frames={} kodo_gles2=true render_avg_us={} gpu_avg_us={} kawase_runs={} missed_vsync={}{})",
                        rep.fps,
                        screen_now,
                        carplay_live,
                        cp_vid.dmabuf_live,
                        self.telemetry.dmabuf_frames_presented,
                        rep.avg_render_us,
                        rep.avg_gpu_us,
                        rep.kawase_runs,
                        rep.missed_vsync,
                        cp_vid_suffix
                    );
                }
            }
            Some(DisplayBackend::CpuDrm(_)) => {
                gl_log!(
                    "UI_FPS: {:.1} fps (view={:?} carplay_live={} dmabuf=false overlay_frames=0 kodo_gles2=false{})",
                    rep.fps,
                    screen_now,
                    carplay_live,
                    cp_vid_suffix
                );
            }
            None => {}
        }
    }
}
