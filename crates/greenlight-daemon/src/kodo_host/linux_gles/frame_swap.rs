// SPDX-License-Identifier: GPL-3.0-or-later
//! Synchronous & non-blocking DRM/GLES2 frame swap, direct `DP-FG` overlay flip submission,
//! post-VSync DMABUF retirement, and calm-frame shader/NV12 pre-warming on [`KodoGlesHost`].

use super::{KodoFlipSubmit, KodoGlesHost, KodoSwapMetrics, PendingKodoFlip};
use crate::kodo_host::carplay_dmabuf::DirectOverlayFlipOutcome;
use crate::kodo_host::dmabuf_ipc::PacedDmabufClient;
use greenlight_kodo::renderer::FrameDrawStats;
use greenlight_kodo::state::{KodoEngine, ReverseExitPhase, Screen};
use mzd_display::FlipSubmission;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
struct SwappedFrameTiming {
    render_us: u64,
    swap_us: u64,
    stats: FrameDrawStats,
}

impl KodoGlesHost {
    /// Render one Kodo Obsidian v1.3 frame and swap on VSync (or readback into `display.shm`
    /// under `mzd-vm`), releasing BOTH CarPlay (`ipc`) and Reverse Camera (`cam_ipc`)
    /// superseded DMABUFs strictly AFTER swap.
    pub fn render_and_swap_with_camera(
        &mut self,
        engine: &KodoEngine,
        ipc: Option<&PacedDmabufClient>,
        cam_ipc: Option<&PacedDmabufClient>,
        map_frame: Option<&greenlight_maps::ViewportFrame>,
    ) -> Result<KodoSwapMetrics, String> {
        self.carplay.ensure_gles_synced(&mut self.renderer);
        let t_ren = Instant::now();
        self.renderer
            .render_frame_with_map(engine, self.display.default_framebuffer(), map_frame);
        let t_swap = Instant::now();
        let render_us = t_swap.duration_since(t_ren).as_micros() as u64;
        let stats = self.renderer.last_stats();
        let telem = self.display.swap_buffers().map_err(|e| e.to_string())?;
        let swap_us = t_swap.elapsed().as_micros() as u64;
        self.finish_swapped_frame(
            engine,
            ipc,
            cam_ipc,
            SwappedFrameTiming {
                render_us,
                swap_us,
                stats,
            },
        );
        Ok(KodoSwapMetrics {
            telem,
            render_us,
            swap_us,
            kawase_ran: stats.kawase_ran,
            stats,
        })
    }

    /// Render one Kodo frame and submit a non-blocking `drmModePageFlip` (`begin_flip()`)
    /// without sleeping on VSync.
    pub fn render_and_begin_flip_with_camera(
        &mut self,
        engine: &KodoEngine,
        ipc: Option<&PacedDmabufClient>,
        cam_ipc: Option<&PacedDmabufClient>,
        map_frame: Option<&greenlight_maps::ViewportFrame>,
    ) -> Result<KodoFlipSubmit, String> {
        self.carplay.ensure_gles_synced(&mut self.renderer);
        let t_ren = Instant::now();
        self.renderer
            .render_frame_with_map(engine, self.display.default_framebuffer(), map_frame);
        let t_swap = Instant::now();
        let render_us = t_swap.duration_since(t_ren).as_micros() as u64;
        let stats = self.renderer.last_stats();
        match self.display.begin_flip().map_err(|e| e.to_string())? {
            FlipSubmission::Completed(telem) => {
                let swap_us = t_swap.elapsed().as_micros() as u64;
                self.finish_swapped_frame(
                    engine,
                    ipc,
                    cam_ipc,
                    SwappedFrameTiming {
                        render_us,
                        swap_us,
                        stats,
                    },
                );
                Ok(KodoFlipSubmit::Completed(KodoSwapMetrics {
                    telem,
                    render_us,
                    swap_us,
                    kawase_ran: stats.kawase_ran,
                    stats,
                }))
            }
            FlipSubmission::Pending => Ok(KodoFlipSubmit::Pending(PendingKodoFlip {
                render_us,
                submit_t0: t_swap,
                kawase_ran: stats.kawase_ran,
                stats,
            })),
        }
    }

    /// Submit a zero-GPU asynchronous atomic `DP-FG` overlay flip for the latest pending
    /// CODA960 `NV12` CarPlay DMABUF slot, bypassing Vivante GC2000 & EGL completely.
    pub fn begin_direct_overlay_carplay_flip(
        &mut self,
        engine: &KodoEngine,
        ipc: Option<&PacedDmabufClient>,
        cam_ipc: Option<&PacedDmabufClient>,
    ) -> Result<Option<(u32, KodoFlipSubmit)>, String> {
        if !self.is_direct_overlay_carplay_ready() {
            return Ok(None);
        }
        let t_swap = Instant::now();
        match self.carplay.begin_direct_overlay_flip(&mut self.display)? {
            DirectOverlayFlipOutcome::NotReady => Ok(None),
            DirectOverlayFlipOutcome::Completed { slot_index, telem } => {
                let swap_us = t_swap.elapsed().as_micros() as u64;
                let stats = FrameDrawStats::default();
                self.finish_swapped_frame(
                    engine,
                    ipc,
                    cam_ipc,
                    SwappedFrameTiming {
                        render_us: 0,
                        swap_us,
                        stats,
                    },
                );
                Ok(Some((
                    slot_index,
                    KodoFlipSubmit::Completed(KodoSwapMetrics {
                        telem,
                        render_us: 0,
                        swap_us,
                        kawase_ran: false,
                        stats,
                    }),
                )))
            }
            DirectOverlayFlipOutcome::Pending { slot_index } => Ok(Some((
                slot_index,
                KodoFlipSubmit::Pending(PendingKodoFlip {
                    render_us: 0,
                    submit_t0: t_swap,
                    kawase_ran: false,
                    stats: FrameDrawStats::default(),
                }),
            ))),
        }
    }

    /// Non-blocking completion check for an in-flight [`PendingKodoFlip`].
    pub fn poll_pending_flip(
        &mut self,
        pending: PendingKodoFlip,
        engine: &KodoEngine,
        ipc: Option<&PacedDmabufClient>,
        cam_ipc: Option<&PacedDmabufClient>,
    ) -> Result<Option<KodoSwapMetrics>, String> {
        let Some(telem) = self.display.poll_flip().map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let swap_us = pending.submit_t0.elapsed().as_micros() as u64;
        self.finish_swapped_frame(
            engine,
            ipc,
            cam_ipc,
            SwappedFrameTiming {
                render_us: pending.render_us,
                swap_us,
                stats: pending.stats,
            },
        );
        Ok(Some(KodoSwapMetrics {
            telem,
            render_us: pending.render_us,
            swap_us,
            kawase_ran: pending.kawase_ran,
            stats: pending.stats,
        }))
    }

    /// Bounded blocking completion wait for an in-flight [`PendingKodoFlip`].
    pub fn wait_pending_flip(
        &mut self,
        pending: PendingKodoFlip,
        timeout: Duration,
        engine: &KodoEngine,
        ipc: Option<&PacedDmabufClient>,
        cam_ipc: Option<&PacedDmabufClient>,
    ) -> Result<Option<KodoSwapMetrics>, String> {
        let Some(telem) = self.display.wait_flip(timeout).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let swap_us = pending.submit_t0.elapsed().as_micros() as u64;
        self.finish_swapped_frame(
            engine,
            ipc,
            cam_ipc,
            SwappedFrameTiming {
                render_us: pending.render_us,
                swap_us,
                stats: pending.stats,
            },
        );
        Ok(Some(KodoSwapMetrics {
            telem,
            render_us: pending.render_us,
            swap_us,
            kawase_ran: pending.kawase_ran,
            stats: pending.stats,
        }))
    }

    fn finish_swapped_frame(
        &mut self,
        engine: &KodoEngine,
        ipc: Option<&PacedDmabufClient>,
        cam_ipc: Option<&PacedDmabufClient>,
        timing: SwappedFrameTiming,
    ) {
        let rev_hw = engine.hw_reverse_engaged();
        if self.profile_init && self.profile_frames_logged < 3 {
            let ren_ms = timing.render_us as f64 / 1000.0;
            let swap_ms = timing.swap_us as f64 / 1000.0;
            gl_log!(
                "KODO_PROFILE_FRAME[{}]: render={ren_ms:.2}ms swap={swap_ms:.2}ms draws={} rib_v={} txt_v={} kawase={} rev={rev_hw}",
                self.profile_frames_logged,
                timing.stats.draw_calls,
                timing.stats.ribbon_verts,
                timing.stats.text_verts,
                timing.stats.kawase_ran
            );
            self.profile_frames_logged += 1;
        }

        self.carplay.on_post_vsync_swap(ipc);
        self.camera.on_post_vsync_swap(cam_ipc);
        self.frames_swapped = self.frames_swapped.saturating_add(1);
        if self.renderer.is_all_warmed() {
            self.post_warm_frames = self.post_warm_frames.saturating_add(1);
        }
        let frame = engine.frame();
        if !self.carplay.deferred_evicts_empty()
            && frame.carplay.w <= 0.001
            && frame.carplay.unblur <= 0.001
            && frame.carplay.enter_from.is_none()
        {
            self.carplay.flush_deferred_evicts();
        }

        let settled_home_idle = frame.wake >= 0.999 && frame.carplay.w <= 0.001;
        let settled_stealth_dark = !frame.awake && frame.wake <= 0.001 && frame.carplay.w <= 0.001;
        let settled_direct_cp = frame.screen == Screen::CarPlay
            && frame.carplay.unblur >= 0.999
            && self.carplay.has_bound_frame()
            && self.frames_swapped >= 4;
        let settled_reverse_idle = rev_hw
            && frame.screen == Screen::Reverse
            && frame.awake
            && frame.wake >= 0.999
            && frame.reverse.exit_phase == ReverseExitPhase::Idle
            && ((frame.reverse.camera.is_live() && frame.reverse.video_alpha >= 0.999)
                || frame.reverse.camera.is_unavailable())
            && self.frames_swapped >= 30
            && self.frames_swapped.is_multiple_of(2);

        if (!rev_hw && self.frames_swapped >= 2) || settled_reverse_idle {
            let mut warmed_step = false;
            if !self.renderer.is_all_warmed()
                && (settled_home_idle
                    || settled_direct_cp
                    || settled_stealth_dark
                    || settled_reverse_idle)
            {
                warmed_step = self.renderer.warm_next_deferred();
            } else if !self.renderer.are_external_nv12_variants_warmed()
                && self.renderer.is_deferred_warm_allowed()
            {
                if settled_direct_cp {
                    warmed_step = self.carplay.warm_next_live_nv12_variant(&mut self.renderer);
                } else if settled_home_idle || settled_stealth_dark || settled_reverse_idle {
                    warmed_step = self
                        .carplay
                        .warm_next_registered_nv12_slot0(settled_stealth_dark, &mut self.renderer);
                }
            }
            // Wait until `post_warm_frames >= 2` so `host.is_post_warm_ready()` (`>= 1`) returns
            // to the supervisor, emits `BOOT_STAGE stage=kodo_warmed`, and stamps
            // `/run/mzd/guest-warmed` with strictly 0 ms delay from 3D shader/mesh prewarm.
            if post_warm_frames_allow_vehicle_3d_prewarm(self.post_warm_frames, warmed_step, rev_hw)
                && self.renderer.is_all_warmed()
                && !self.renderer.is_vehicle_3d_warmed()
                && self.renderer.is_vehicle_3d_warm_allowed()
                && (settled_home_idle || settled_direct_cp || settled_stealth_dark)
            {
                self.renderer.warm_next_vehicle_3d_deferred();
            }
        }
    }
}

/// Strictly require `post_warm_frames >= 2` so `KodoGlesHost::is_post_warm_ready()` (`>= 1`)
/// always emits `BOOT_STAGE stage=kodo_warmed` and stamps `/run/mzd/guest-warmed` before any
/// deferred 3D vehicle shader/mesh prewarm runs.
#[inline]
const fn post_warm_frames_allow_vehicle_3d_prewarm(
    post_warm_frames: u8,
    warmed_step: bool,
    rev_hw: bool,
) -> bool {
    post_warm_frames >= 2 && !warmed_step && !rev_hw
}

#[cfg(test)]
mod tests {
    use super::post_warm_frames_allow_vehicle_3d_prewarm;

    #[test]
    fn vehicle_3d_prewarm_waits_until_after_guest_warmed_frame() {
        assert!(!post_warm_frames_allow_vehicle_3d_prewarm(0, false, false));
        assert!(!post_warm_frames_allow_vehicle_3d_prewarm(1, false, false));
        assert!(post_warm_frames_allow_vehicle_3d_prewarm(2, false, false));
        assert!(!post_warm_frames_allow_vehicle_3d_prewarm(2, true, false));
        assert!(!post_warm_frames_allow_vehicle_3d_prewarm(2, false, true));
    }
}
