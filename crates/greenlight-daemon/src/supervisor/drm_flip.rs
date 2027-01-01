// SPDX-License-Identifier: GPL-3.0-or-later
//! Demand-driven non-blocking CarPlay DRM page-flip state machine, zero-GPU `DP-FG` overlay
//! eligibility, VSync miss classification, and unified `poll()` wait.

use crate::kodo_host::linux_gles::{KodoSwapMetrics, PendingKodoFlip};
use greenlight_kodo::state::{
    BootVeilPhase, KodoFrameState, LifecycleOpState, ReverseExitPhase, Screen, VolHudPhase,
};
use std::os::unix::io::RawFd;
use std::thread;
use std::time::{Duration, Instant};

pub(super) const DEMAND_CARPLAY_POLL_TIMEOUT_MS: i32 = 16;
pub(super) const DEMAND_FLIP_WATCHDOG_TIMEOUT: Duration = Duration::from_millis(100);
/// Upper bound on single-flip `gpu_wait_us` after an intentional VFR idle park before flagging
/// a genuine stall/missed VSync (> 2 VBlanks at 60 Hz).
pub(super) const DEMAND_IDLE_GPU_WAIT_MISS_US: u64 = 35_000;
/// Single 60 Hz VSync period budget for CPU render submission on a demand-driven flip.
pub(super) const DEMAND_RENDER_MISS_US: u64 = 16_667;
/// Minimum `CLOCK_MONOTONIC` video quiescence (`250 ms` > 30 fps `33.3 ms` + 2.4 GHz Wi-Fi
/// jitter) before stepping synchronous 3D vehicle prewarm on settled CarPlay, and minimum
/// inter-step cooldown after each executed prewarm step.
pub(super) const DEMAND_IDLE_PREWARM_QUIESCE: Duration = Duration::from_millis(250);

/// True when `ef` is actively animating ANY screen transition (`CarPlay <-> Native`,
/// `Home <-> Settings / FM / Maps / Standby`, Reverse exit) or Home/Settings scroll.
pub(super) fn frame_in_transition(ef: &KodoFrameState, prev_set_scroll: (f32, f32, f32)) -> bool {
    let cp_or_rev = (ef.carplay.w > 0.001 && ef.carplay.w < 0.999)
        || (ef.carplay.unblur > 0.001 && ef.carplay.unblur < 0.999)
        || (ef.screen_curtain > 0.001 && ef.screen_curtain < 0.999)
        || ef.carplay.enter_from.is_some()
        || ef.reverse.exit_phase != ReverseExitPhase::Idle
        || matches!(
            ef.boot_veil.phase,
            BootVeilPhase::ExitingToCarPlay | BootVeilPhase::ExitingToHome
        );
    let native_screen = ef.screen != Screen::CarPlay
        && (ef.cam_vel.abs() > 0.01
            || ef.screen_w.iter().any(|&w| w > 0.005 && w < 0.995)
            || (ef.maps_w > 0.005 && ef.maps_w < 0.995)
            || (ef.standby_w > 0.005 && ef.standby_w < 0.995));
    let home_scroll = ef.screen == Screen::Home
        && ((ef.home_scroll - ef.home_scroll.round()).abs() > 0.005
            || ef.home_scroll_vel.abs() > 0.05);
    let settings_scroll = ef.screen == Screen::Settings
        && ((ef.set_scroll_y - prev_set_scroll.0).abs() > 0.05
            || (ef.cat_x - prev_set_scroll.1).abs() > 0.05
            || (ef.row_screen_y - prev_set_scroll.2).abs() > 0.05);
    cp_or_rev || native_screen || home_scroll || settings_scroll
}

/// Host/transport preconditions for Tier-1 demand-driven CarPlay presentation.
#[derive(Debug, Clone, Copy)]
pub(super) struct DemandHostReadiness {
    pub(super) host_ready: bool,
    pub(super) video_ipc_connected: bool,
    pub(super) guest_warmed_emitted: bool,
}

/// Per-frame scene preconditions for Tier-1 demand-driven CarPlay presentation.
#[derive(Debug, Clone, Copy)]
pub(super) struct DemandSceneState {
    pub(super) rev_hw: bool,
    pub(super) in_live_carplay: bool,
    pub(super) in_transition: bool,
}

/// Pure eligibility check for Tier-1 demand-driven non-blocking CarPlay presentation.
pub(super) fn is_demand_carplay_eligible(
    host: DemandHostReadiness,
    scene: DemandSceneState,
    ef: &KodoFrameState,
) -> bool {
    if !host.host_ready
        || scene.rev_hw
        || !scene.in_live_carplay
        || !host.video_ipc_connected
        || !host.guest_warmed_emitted
        || scene.in_transition
    {
        return false;
    }
    let vol_visible = ef.volume.phase != VolHudPhase::Hidden || ef.volume.alpha > 0.015;
    let modal_active = ef.confirm.active.is_some()
        || ef.confirm.visual.is_some()
        || ef.confirm.w > 0.005
        || !matches!(ef.lifecycle_op_visible, LifecycleOpState::Idle);
    ef.screen == Screen::CarPlay
        && ef.awake
        && ef.wake >= 0.999
        && ef.screen_curtain <= 0.001
        && ef.carplay.w >= 0.999
        && ef.carplay.unblur >= 0.999
        && ef.carplay.enter_from.is_none()
        && !ef.boot_veil_visible()
        && ef.reverse.exit_phase == ReverseExitPhase::Idle
        && ef.reverse.w <= 0.001
        && !vol_visible
        && !modal_active
}

/// Pure eligibility check for zero-GPU hardware `DP-FG` atomic `NV12` overlay scanout on settled
/// fullscreen CarPlay.
#[inline]
pub(super) fn is_direct_overlay_carplay_eligible(
    demand_eligible: bool,
    host_direct_overlay_ready: bool,
    ef: &KodoFrameState,
) -> bool {
    demand_eligible && host_direct_overlay_ready && ef.night_scrim_alpha <= 0.001
}

/// Evaluate whether a completed demand-driven CarPlay flip represents a genuine VSync miss / GPU
/// stall (as opposed to an intentional VFR idle gap between incoming CarPlay frames).
pub(super) const fn is_demand_flip_missed_vsync(
    render_us: u64,
    gpu_wait_us: u64,
    telem_missed_vsync: bool,
    was_idle_parked: bool,
) -> bool {
    if was_idle_parked {
        render_us > DEMAND_RENDER_MISS_US || gpu_wait_us > DEMAND_IDLE_GPU_WAIT_MISS_US
    } else {
        telem_missed_vsync
    }
}

/// Flip pacing regime used to distinguish genuine VSync misses from intentional VFR idle parks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FlipPacing {
    Sync,
    DemandActive,
    PostIdlePark,
}

impl FlipPacing {
    pub(super) const fn from_flags(demand_driven: bool, was_idle_parked: bool) -> Self {
        if was_idle_parked {
            Self::PostIdlePark
        } else if demand_driven {
            Self::DemandActive
        } else {
            Self::Sync
        }
    }
}

/// Classify whether a completed GLES frame genuinely missed VSync.
pub(super) fn classify_gles_missed_vsync(
    is_drm_kms: bool,
    render_us: u64,
    gpu_wait_us: u64,
    raw_missed_vsync: bool,
    pacing: FlipPacing,
) -> bool {
    if !is_drm_kms {
        false
    } else {
        match pacing {
            FlipPacing::Sync => raw_missed_vsync,
            FlipPacing::DemandActive => {
                is_demand_flip_missed_vsync(render_us, gpu_wait_us, raw_missed_vsync, false)
            }
            FlipPacing::PostIdlePark => {
                is_demand_flip_missed_vsync(render_us, gpu_wait_us, raw_missed_vsync, true)
            }
        }
    }
}

/// Zero-allocation unified `poll()` across DRM VSync, `video.sock`, `camera.sock`, `hal.sock`,
/// `input.sock` / `gl-input-rt` wake pipe, and `cprxd` `control.sock`.
pub(super) fn wait_for_demand_events(fds: &[RawFd], timeout_ms: i32) {
    let mut pfds = [libc::pollfd {
        fd: -1,
        events: libc::POLLIN,
        revents: 0,
    }; 8];
    let mut count = 0usize;
    for &fd in fds {
        if fd >= 0 && count < pfds.len() {
            pfds[count].fd = fd;
            count += 1;
        }
    }
    if count == 0 {
        if timeout_ms > 0 {
            thread::sleep(Duration::from_millis(timeout_ms as u64));
        }
        return;
    }
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(0) as u64);
    loop {
        let rem_ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(timeout_ms.max(0) as u128) as i32;
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), count as libc::nfds_t, rem_ms) };
        if rc >= 0 {
            return;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EINTR) {
            return;
        }
        if Instant::now() >= deadline {
            return;
        }
    }
}

/// Presentation path taken by a completed or in-flight GLES/overlay frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FlipMode {
    SyncSwap,
    DemandGles,
    DirectOverlay,
}

impl FlipMode {
    #[inline]
    pub(super) const fn is_demand(self) -> bool {
        !matches!(self, Self::SyncSwap)
    }

    #[inline]
    pub(super) const fn is_direct_overlay(self) -> bool {
        matches!(self, Self::DirectOverlay)
    }
}

/// UI scene snapshot captured at flip submission time for accurate post-VSync telemetry.
#[derive(Debug, Clone, Copy)]
pub(super) struct FrameSceneSnapshot {
    pub(super) screen: Screen,
    pub(super) in_live_carplay: bool,
    pub(super) rev_hw: bool,
    pub(super) in_transition: bool,
}

/// Metadata retained while a demand-driven non-blocking DRM page flip is awaiting kernel VSync.
#[derive(Debug, Clone, Copy)]
pub(super) struct InFlightDemandFlip {
    pub(super) pending: PendingKodoFlip,
    pub(super) bound_dmabuf_idx: Option<u32>,
    pub(super) present_rx_us: Option<u64>,
    pub(super) submit_done_us: u64,
    pub(super) flip_mode: FlipMode,
    pub(super) scene: FrameSceneSnapshot,
    pub(super) was_idle_parked: bool,
    pub(super) timeout_logged: bool,
}

impl InFlightDemandFlip {
    pub(super) fn into_completed_meta(
        self,
        metrics: KodoSwapMetrics,
    ) -> super::video::telemetry::CompletedGlesFrameMeta {
        super::video::telemetry::CompletedGlesFrameMeta {
            flip_t0: self.pending.submit_t0,
            frame_us: metrics.render_us.saturating_add(metrics.swap_us),
            scene: self.scene,
            bound_dmabuf_idx: self.bound_dmabuf_idx,
            flip_mode: self.flip_mode,
            was_idle_parked: self.was_idle_parked,
            present_rx_us: self.present_rx_us,
            submit_done_us: Some(self.submit_done_us),
        }
    }
}

/// Fixed slot table size for zero-allocation O(1) `DmabufPresent` RX timestamp correlation
/// (covers all CODA960 8-slot and max 16-slot DMABUF pools with headroom).
const PRESENT_RX_SLOT_CAP: usize = 32;

/// Encapsulates all demand-driven non-blocking CarPlay flip state inside `SupervisorCtx` so
/// reset & exit invariants cannot drift across call sites.
#[derive(Debug)]
pub(super) struct DemandFlipState {
    pub(super) in_flight: Option<InFlightDemandFlip>,
    settled_rendered: bool,
    parked_since_last_flip: bool,
    idle_prewarm_since: Option<Instant>,
    last_rendered_night_scrim_alpha: f32,
    present_rx_by_slot: [Option<u64>; PRESENT_RX_SLOT_CAP],
}

impl DemandFlipState {
    pub(super) fn new(initial_night_scrim_alpha: f32) -> Self {
        Self {
            in_flight: None,
            settled_rendered: false,
            parked_since_last_flip: false,
            idle_prewarm_since: None,
            last_rendered_night_scrim_alpha: initial_night_scrim_alpha,
            present_rx_by_slot: [None; PRESENT_RX_SLOT_CAP],
        }
    }

    #[inline]
    pub(super) fn is_in_flight(&self) -> bool {
        self.in_flight.is_some()
    }

    #[inline]
    pub(super) fn is_settled_rendered(&self) -> bool {
        self.settled_rendered
    }

    /// Gate synchronous 3D vehicle prewarm on genuine `CLOCK_MONOTONIC` video quiescence
    /// (`>= DEMAND_IDLE_PREWARM_QUIESCE`), completely decoupled from the 1-VBlank
    /// `parked_since_last_flip` VSync-miss flag.
    ///
    /// First quiescent tick arms `idle_prewarm_since = Some(now)` and returns `false`; repeated
    /// non-video wakeups (HAL telemetry, touch) before the threshold elapses return `false`.
    /// Callers MUST call [`Self::on_idle_prewarm_stepped`] whenever a step actually executes.
    #[inline]
    pub(super) fn poll_idle_prewarm_ready(&mut self, now: Instant) -> bool {
        if !self.settled_rendered || self.in_flight.is_some() {
            self.idle_prewarm_since = None;
            return false;
        }
        match self.idle_prewarm_since {
            Some(since) => now.saturating_duration_since(since) >= DEMAND_IDLE_PREWARM_QUIESCE,
            None => {
                self.idle_prewarm_since = Some(now);
                false
            }
        }
    }

    /// Re-arm the monotonic cooldown after a 3D prewarm step executes (`== true`) so repeated
    /// non-video wakeups cannot burst multiple steps back-to-back.
    #[inline]
    pub(super) fn on_idle_prewarm_stepped(&mut self, now: Instant) {
        self.idle_prewarm_since = Some(now);
    }

    #[inline]
    pub(super) fn scrim_dirty(&self, night_scrim_alpha: f32) -> bool {
        (night_scrim_alpha - self.last_rendered_night_scrim_alpha).abs() > 0.001
    }

    #[inline]
    pub(super) fn note_present_rx(&mut self, slot_index: u32, rx_us: u64) {
        self.idle_prewarm_since = None;
        if let Some(slot) = self.present_rx_by_slot.get_mut(slot_index as usize) {
            *slot = Some(rx_us);
        }
    }

    #[inline]
    pub(super) fn take_present_rx_for_slot(&mut self, slot_index: u32) -> Option<u64> {
        self.present_rx_by_slot
            .get_mut(slot_index as usize)
            .and_then(Option::take)
    }

    #[inline]
    pub(super) fn clear_pending_present_rx(&mut self) {
        self.present_rx_by_slot = [None; PRESENT_RX_SLOT_CAP];
    }

    #[inline]
    pub(super) fn mark_parked_idle(&mut self) {
        self.parked_since_last_flip = true;
    }

    #[inline]
    pub(super) fn on_in_flight_completed(&mut self) {
        self.parked_since_last_flip = false;
        self.idle_prewarm_since = None;
    }

    #[inline]
    pub(super) fn on_demand_flip_completed(&mut self, rendered_scrim: f32) -> bool {
        let was_idle_parked = self.parked_since_last_flip;
        self.last_rendered_night_scrim_alpha = rendered_scrim;
        self.settled_rendered = true;
        self.parked_since_last_flip = false;
        self.idle_prewarm_since = None;
        was_idle_parked
    }

    #[inline]
    pub(super) fn on_demand_flip_pending(
        &mut self,
        rendered_scrim: f32,
        build: impl FnOnce(bool) -> InFlightDemandFlip,
    ) {
        let was_idle_parked = self.parked_since_last_flip;
        self.last_rendered_night_scrim_alpha = rendered_scrim;
        self.settled_rendered = true;
        self.parked_since_last_flip = false;
        self.idle_prewarm_since = None;
        self.in_flight = Some(build(was_idle_parked));
    }

    #[inline]
    pub(super) fn on_sync_swap_completed(&mut self, rendered_scrim: f32) -> bool {
        let was_idle_parked = self.parked_since_last_flip;
        self.settled_rendered = false;
        self.parked_since_last_flip = false;
        self.idle_prewarm_since = None;
        self.last_rendered_night_scrim_alpha = rendered_scrim;
        was_idle_parked
    }

    #[inline]
    pub(super) fn on_leave_demand_mode(&mut self) {
        self.settled_rendered = false;
        self.idle_prewarm_since = None;
    }

    #[inline]
    pub(super) fn on_video_reset(&mut self) {
        self.settled_rendered = false;
        self.idle_prewarm_since = None;
        self.clear_pending_present_rx();
    }

    #[inline]
    pub(super) fn on_drm_yield(&mut self) {
        self.settled_rendered = false;
        self.parked_since_last_flip = false;
        self.idle_prewarm_since = None;
    }
}
