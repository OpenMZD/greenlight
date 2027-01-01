// SPDX-License-Identifier: GPL-3.0-or-later
//! Synchronous & non-blocking DRM/GLES2 frame swap, direct `DP-FG` overlay flip submission,
//! post-VSync DMABUF retirement, and calm-frame shader/NV12 pre-warming on [`KodoGlesHost`].

use super::{KodoFlipSubmit, KodoGlesHost, KodoSwapMetrics, PendingKodoFlip};
use crate::kodo_host::carplay_dmabuf::DirectOverlayFlipOutcome;
use crate::kodo_host::dmabuf_ipc::PacedDmabufClient;
use greenlight_kodo::renderer::FrameDrawStats;
use greenlight_kodo::state::{BootVeilPhase, KodoEngine, KodoFrameState, ReverseExitPhase, Screen};
use mzd_display::FlipSubmission;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
struct SwappedFrameTiming {
    render_us: u64,
    swap_us: u64,
    did_gles_render: bool,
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
                did_gles_render: true,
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
                        did_gles_render: true,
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
                did_gles_render: true,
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
                        did_gles_render: false,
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
                    did_gles_render: false,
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
                did_gles_render: pending.did_gles_render,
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
                did_gles_render: pending.did_gles_render,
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

    /// Advance at most ONE incremental 3D vehicle prewarm step during a demand-idle CarPlay gap
    /// (zero flips in flight, zero pending CarPlay DMABUFs, `guest-warmed` already emitted).
    ///
    /// Never calls `eglSwapBuffers`, never touches `FBO 0`, and never disturbs `DP-FG` direct
    /// scanout; updates `WarmupState` so `Boot Veil -> DirectOverlay CarPlay` cleanly settles and
    /// finishes all 3D shader/mesh/ISA warmup steps even on a static CarPlay screen.
    pub fn step_idle_vehicle_3d_prewarm(
        &mut self,
        engine: &KodoEngine,
        guest_warmed_emitted: bool,
    ) -> bool {
        if self.renderer.is_vehicle_3d_warmed() {
            return false;
        }
        let rev_hw = engine.hw_reverse_engaged();
        let frame = engine.frame();
        let settled_direct_cp =
            is_settled_direct_carplay(frame, self.carplay.has_bound_frame(), self.frames_swapped);
        let activity = IdlePrewarmHostActivity::from_host(
            rev_hw,
            self.display.is_flip_pending(),
            self.carplay.has_pending(),
        );
        if !idle_vehicle_3d_prewarm_allowed(
            guest_warmed_emitted,
            self.is_post_warm_ready(),
            settled_direct_cp,
            activity,
        ) {
            return false;
        }
        self.renderer.sync_warmup_gate(engine);
        if !self.renderer.is_vehicle_3d_warm_allowed() {
            return false;
        }
        self.renderer.warm_next_vehicle_3d_deferred()
    }

    fn finish_swapped_frame(
        &mut self,
        engine: &KodoEngine,
        ipc: Option<&PacedDmabufClient>,
        cam_ipc: Option<&PacedDmabufClient>,
        timing: SwappedFrameTiming,
    ) {
        let rev_hw = engine.hw_reverse_engaged();
        if !timing.did_gles_render {
            // DirectOverlay CarPlay flips bypass `render_frame_with_map()`, so refresh warmup
            // settle gates here so `vehicle_3d_warm_allowed` never stays stale `false`.
            self.renderer.sync_warmup_gate(engine);
        }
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
        if !self.carplay.deferred_evicts_empty() && should_flush_carplay_deferred_evicts(frame) {
            self.carplay.flush_deferred_evicts();
        }

        let settled_home_idle = frame.wake >= 0.999 && frame.carplay.w <= 0.001;
        let settled_stealth_dark = !frame.awake && frame.wake <= 0.001 && frame.carplay.w <= 0.001;
        let settled_direct_cp =
            is_settled_direct_carplay(frame, self.carplay.has_bound_frame(), self.frames_swapped);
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
                if settled_direct_cp || (settled_reverse_idle && self.carplay.has_bound_frame()) {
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
            // On Linux DRM/KMS CarPlay (`settled_direct_cp`), defer 3D prewarm strictly to
            // `step_idle_vehicle_3d_prewarm()` during parked demand-idle gaps so active flips
            // right after Reverse -> CarPlay exit never drop VSyncs.
            if post_warm_frames_allow_vehicle_3d_prewarm(
                self.post_warm_frames,
                warmed_step,
                rev_hw,
                self.is_drm_kms(),
                frame.screen,
            ) && self.renderer.is_all_warmed()
                && !self.renderer.is_vehicle_3d_warmed()
                && self.renderer.is_vehicle_3d_warm_allowed()
                && (settled_home_idle || settled_direct_cp || settled_stealth_dark)
            {
                self.renderer.warm_next_vehicle_3d_deferred();
            }
        }
    }
}

/// Flush deferred CarPlay `EGLImageKHR` evictions once CarPlay is no longer referenced on glass:
/// either settled off CarPlay or settled inside live/unavailable Reverse (so `screen=borrow:acc`
/// teardown evictions complete calmly during Reverse instead of mid-Reverse-exit `register_dmabufs`).
#[inline]
fn should_flush_carplay_deferred_evicts(frame: &KodoFrameState) -> bool {
    let off_carplay = frame.carplay.w <= 0.001
        && frame.carplay.unblur <= 0.001
        && frame.carplay.enter_from.is_none();
    let settled_reverse = frame.screen == Screen::Reverse
        && frame.reverse.w >= 0.999
        && frame.reverse.exit_phase == ReverseExitPhase::Idle
        && ((frame.reverse.camera.is_live() && frame.reverse.video_alpha >= 0.999)
            || frame.reverse.camera.is_unavailable());
    off_carplay || settled_reverse
}

#[inline]
fn is_settled_direct_carplay(
    frame: &KodoFrameState,
    has_bound_carplay: bool,
    frames_swapped: u32,
) -> bool {
    frame.screen == Screen::CarPlay
        && frame.boot_veil.phase == BootVeilPhase::Inactive
        && frame.reverse.exit_phase == ReverseExitPhase::Idle
        && frame.carplay.w >= 0.995
        && frame.carplay.unblur >= 0.999
        && frame.carplay.enter_from.is_none()
        && has_bound_carplay
        && frames_swapped >= 4
}

/// Strictly require `post_warm_frames >= 2` so `KodoGlesHost::is_post_warm_ready()` (`>= 1`)
/// always emits `BOOT_STAGE stage=kodo_warmed` and stamps `/run/mzd/guest-warmed` before any
/// deferred 3D vehicle shader/mesh prewarm runs. On DRM/KMS CarPlay (`is_drm_kms &&
/// screen == Screen::CarPlay`), `step_idle_vehicle_3d_prewarm()` owns 3D prewarm strictly during
/// parked demand-idle gaps so active CarPlay video flips never drop VSyncs.
#[inline]
const fn post_warm_frames_allow_vehicle_3d_prewarm(
    post_warm_frames: u8,
    warmed_step: bool,
    rev_hw: bool,
    is_drm_kms: bool,
    screen: Screen,
) -> bool {
    post_warm_frames >= 2
        && !warmed_step
        && !rev_hw
        && !(is_drm_kms && matches!(screen, Screen::CarPlay))
}

/// Host display / CarPlay queue activity checked before stepping idle background 3D prewarm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdlePrewarmHostActivity {
    Quiet,
    Busy,
}

impl IdlePrewarmHostActivity {
    #[inline]
    const fn from_host(rev_hw: bool, flip_pending: bool, has_pending_dmabuf: bool) -> Self {
        if rev_hw || flip_pending || has_pending_dmabuf {
            Self::Busy
        } else {
            Self::Quiet
        }
    }
}

/// Pure gate for demand-idle CarPlay 3D prewarm ticks: requires `guest-warmed` already emitted,
/// zero active Reverse, zero pending/in-flight CarPlay flips, and settled fullscreen CarPlay.
#[inline]
const fn idle_vehicle_3d_prewarm_allowed(
    guest_warmed_emitted: bool,
    post_warm_ready: bool,
    settled_direct_cp: bool,
    activity: IdlePrewarmHostActivity,
) -> bool {
    guest_warmed_emitted
        && post_warm_ready
        && settled_direct_cp
        && matches!(activity, IdlePrewarmHostActivity::Quiet)
}

#[cfg(test)]
mod tests {
    use super::{
        IdlePrewarmHostActivity, idle_vehicle_3d_prewarm_allowed, is_settled_direct_carplay,
        post_warm_frames_allow_vehicle_3d_prewarm, should_flush_carplay_deferred_evicts,
    };
    use greenlight_kodo::state::{
        BootVeilPhase, KodoFrameState, ReverseCameraReadiness, ReverseExitPhase, Screen,
    };

    #[test]
    fn vehicle_3d_prewarm_waits_until_after_guest_warmed_frame() {
        assert!(!post_warm_frames_allow_vehicle_3d_prewarm(
            0,
            false,
            false,
            true,
            Screen::Home
        ));
        assert!(!post_warm_frames_allow_vehicle_3d_prewarm(
            1,
            false,
            false,
            true,
            Screen::Home
        ));
        // Native screens (Home / StealthDark) allow sync-swap 3D prewarm once post-warmed
        assert!(post_warm_frames_allow_vehicle_3d_prewarm(
            2,
            false,
            false,
            true,
            Screen::Home
        ));
        assert!(!post_warm_frames_allow_vehicle_3d_prewarm(
            2,
            true,
            false,
            true,
            Screen::Home
        ));
        assert!(!post_warm_frames_allow_vehicle_3d_prewarm(
            2,
            false,
            true,
            true,
            Screen::Home
        ));
        // Linux DRM/KMS CarPlay defers 3D prewarm strictly to `step_idle_vehicle_3d_prewarm()`
        // during parked demand-idle gaps so active CarPlay flips never drop VSyncs.
        assert!(!post_warm_frames_allow_vehicle_3d_prewarm(
            2,
            false,
            false,
            true,
            Screen::CarPlay
        ));
        // Non-DRM hosts (desktop sim / headless SHM) still allow 3D prewarm on CarPlay.
        assert!(post_warm_frames_allow_vehicle_3d_prewarm(
            2,
            false,
            false,
            false,
            Screen::CarPlay
        ));
    }

    #[test]
    fn idle_direct_overlay_vehicle_3d_prewarm_gate_enforces_safety_and_boot_veil() {
        let mut f = KodoFrameState {
            screen: Screen::CarPlay,
            ..KodoFrameState::default()
        };
        f.carplay.w = 1.0;
        f.carplay.unblur = 1.0;
        f.carplay.enter_from = None;
        f.boot_veil.phase = BootVeilPhase::Inactive;
        assert!(is_settled_direct_carplay(&f, true, 4));
        assert!(!is_settled_direct_carplay(&f, false, 4));
        assert!(!is_settled_direct_carplay(&f, true, 3));

        // Boot Veil visible, CarPlay entry, or Reverse exit strictly blocks settled DirectOverlay
        f.boot_veil.phase = BootVeilPhase::ExitingToCarPlay;
        assert!(!is_settled_direct_carplay(&f, true, 8));
        f.boot_veil.phase = BootVeilPhase::Inactive;
        f.carplay.enter_from = Some(Screen::Home);
        assert!(!is_settled_direct_carplay(&f, true, 8));
        f.carplay.enter_from = None;
        f.reverse.exit_phase = ReverseExitPhase::HoldingCarPlay;
        assert!(!is_settled_direct_carplay(&f, true, 8));
        f.reverse.exit_phase = ReverseExitPhase::UnblurringCarPlay;
        assert!(!is_settled_direct_carplay(&f, true, 8));
        f.reverse.exit_phase = ReverseExitPhase::Idle;
        assert!(is_settled_direct_carplay(&f, true, 8));

        // Idle prewarm requires guest-warmed, post-warm ready, settled CarPlay, and quiet host
        let quiet = IdlePrewarmHostActivity::from_host(false, false, false);
        assert_eq!(quiet, IdlePrewarmHostActivity::Quiet);
        assert_eq!(
            IdlePrewarmHostActivity::from_host(true, false, false),
            IdlePrewarmHostActivity::Busy
        );
        assert_eq!(
            IdlePrewarmHostActivity::from_host(false, true, false),
            IdlePrewarmHostActivity::Busy
        );
        assert_eq!(
            IdlePrewarmHostActivity::from_host(false, false, true),
            IdlePrewarmHostActivity::Busy
        );

        assert!(idle_vehicle_3d_prewarm_allowed(true, true, true, quiet));
        assert!(!idle_vehicle_3d_prewarm_allowed(false, true, true, quiet));
        assert!(!idle_vehicle_3d_prewarm_allowed(true, false, true, quiet));
        assert!(!idle_vehicle_3d_prewarm_allowed(true, true, false, quiet));
        assert!(!idle_vehicle_3d_prewarm_allowed(
            true,
            true,
            true,
            IdlePrewarmHostActivity::Busy
        ));
    }

    #[test]
    fn should_flush_carplay_deferred_evicts_flushes_in_settled_reverse_and_off_carplay() {
        let mut f = KodoFrameState::default();
        assert!(should_flush_carplay_deferred_evicts(&f));

        // Active CarPlay must NOT flush deferred evictions mid-use
        f.screen = Screen::CarPlay;
        f.carplay.w = 1.0;
        f.carplay.unblur = 1.0;
        assert!(!should_flush_carplay_deferred_evicts(&f));

        // Entering Reverse from CarPlay (`carplay.w == 1.0` preserved behind Reverse):
        // WarmingUp / mid-fade Reverse still references CarPlay -> do NOT flush yet
        f.screen = Screen::Reverse;
        f.reverse.w = 1.0;
        f.reverse.camera = ReverseCameraReadiness::WarmingUp { hold_black: false };
        f.reverse.video_alpha = 0.0;
        assert!(!should_flush_carplay_deferred_evicts(&f));

        f.reverse.camera = ReverseCameraReadiness::Live;
        f.reverse.video_alpha = 0.5;
        assert!(!should_flush_carplay_deferred_evicts(&f));

        // Settled live Reverse (`video_alpha >= 0.999`) -> safe to flush `screen=borrow:acc` evicts
        f.reverse.video_alpha = 1.0;
        assert!(should_flush_carplay_deferred_evicts(&f));

        // Settled unavailable Reverse -> also safe to flush
        f.reverse.camera = ReverseCameraReadiness::Unavailable;
        f.reverse.video_alpha = 0.0;
        assert!(should_flush_carplay_deferred_evicts(&f));

        // Exiting Reverse -> CarPlay must NOT flush while Reverse exit is active
        f.reverse.camera = ReverseCameraReadiness::Live;
        f.reverse.video_alpha = 1.0;
        f.reverse.exit_phase = ReverseExitPhase::HoldingCarPlay;
        assert!(!should_flush_carplay_deferred_evicts(&f));
    }
}
