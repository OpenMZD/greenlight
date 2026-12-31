// SPDX-License-Identifier: GPL-3.0-or-later
//! Owning GLES2 / DMABUF / Reverse-camera presentation pipeline for `SupervisorCtx`.
//!
//! Encapsulates `KodoGlesHost`, CODA960 `video.sock` + IPU2 `camera.sock` DMABUF clients,
//! read-only `/run/mzd/camera.shm`, cooperative DRM yield/reclaim, demand-driven flip pacing,
//! and per-frame telemetry behind private fields so callers cannot bypass VSync settling or
//! leave stale DMABUF/SHM state behind.

pub(super) mod camera;
pub(super) mod carplay;
mod present;
pub(super) mod telemetry;

use super::boot_waterfall::BootWaterfall;
use super::display_backend::{
    DrmYieldTracker, guest_ready_caps_for_display, open_kodo_gles_host,
    reclaim_or_reopen_host_slot, reconnect_dmabuf_ipc_slots_after_reopen,
};
use super::drm_flip::{
    DemandFlipState, DemandHostReadiness, DemandSceneState, frame_in_transition,
    is_demand_carplay_eligible,
};
use super::resolve_camera_shm_path;
use crate::camera_shm::CameraShmReader;
use crate::kodo_host::PacedDmabufClient;
use crate::kodo_host::linux_gles::KodoGlesHost;
use camera::{CameraVideoState, EdgeLumaState};
use carplay::CarPlayVideoState;
use greenlight_kodo::state::{KodoEngine, Screen};
use greenlight_recorder::FlightEmitter;
use mzd_dmabuf_egl::{resolve_camera_sock_path, resolve_video_sock_path};
use mzd_protocol::{DrmYieldReason, StateSnapshot};
use std::path::Path;
use std::time::{Duration, Instant};
use telemetry::FrameTelemetryState;

const POST_YIELD_REOPEN_ATTEMPTS: usize = 3;
const POST_YIELD_REOPEN_RETRY_DELAY: Duration = Duration::from_millis(50);

/// External non-pipeline references needed during DRM flip settlement and telemetry emission.
#[derive(Clone, Copy)]
pub(super) struct VideoExternalRefs<'a> {
    pub(super) engine: &'a KodoEngine,
    pub(super) run_dir: &'a Path,
    pub(super) waterfall: &'a BootWaterfall,
    pub(super) ui_rec: &'a FlightEmitter,
}

/// Initial Reverse camera signal lock state observed on cold boot.
#[derive(Clone, Copy)]
pub(super) struct InitialReverseSignal {
    pub(super) locked: bool,
    pub(super) warming: bool,
}

/// Cold-boot initialization configuration for [`VideoPresentationPipeline`].
#[derive(Clone, Copy)]
pub(super) struct ColdBootVideoConfig {
    pub(super) initial_reverse: Option<InitialReverseSignal>,
    pub(super) paint_home_frame1: bool,
    pub(super) profile_stutters: bool,
    pub(super) boot_t: Instant,
}

/// Zero-allocation display mode summary paired with active camera capture logs.
#[derive(Debug, Clone, Copy)]
pub(in crate::supervisor) struct DisplayModeLog {
    backend: Option<mzd_display::DisplayBackendKind>,
    width: u32,
    height: u32,
}

impl std::fmt::Display for DisplayModeLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.backend {
            Some(mzd_display::DisplayBackendKind::DrmKms) => {
                write!(f, "{}x{}@60Hz", self.width, self.height)
            }
            Some(mzd_display::DisplayBackendKind::SimShm) => {
                write!(f, "sim:{}x{}@60Hz", self.width, self.height)
            }
            None => f.write_str("none"),
        }
    }
}

/// Mutable external references needed while draining video/camera DMABUFs and syncing CarPlay/camera state.
pub(super) struct VideoDrainRefs<'a> {
    pub(super) last_night: bool,
    pub(super) power_awake: bool,
    pub(super) camera_interlaced: bool,
    pub(super) camera_capture_mode: &'static str,
    pub(super) bt_devices: &'a [mzd_protocol::BluetoothDevice],
    pub(super) active_connect_mac: Option<&'a str>,
    pub(super) engine: &'a mut KodoEngine,
    pub(super) subsys: &'a mut crate::subsystems::GuestSubsystems,
    pub(super) storage: &'a mut crate::guest_storage::GuestStorage,
    pub(super) run_dir: &'a Path,
    pub(super) waterfall: &'a BootWaterfall,
    pub(super) ui_rec: &'a FlightEmitter,
}

impl VideoDrainRefs<'_> {
    pub(super) fn as_external(&self) -> VideoExternalRefs<'_> {
        VideoExternalRefs {
            engine: self.engine,
            run_dir: self.run_dir,
            waterfall: self.waterfall,
            ui_rec: self.ui_rec,
        }
    }
}

pub(super) use present::{ExternalPollFds, PresentFrameInputs};

/// Complete owning controller for Vivante GC2000 GLES2 presentation, DMABUF video/camera streams,
/// and cooperative Layer-1 DRM yield/reclaim.
pub(super) struct VideoPresentationPipeline {
    host: Option<Box<KodoGlesHost>>,
    video_ipc: Option<PacedDmabufClient>,
    camera_ipc: Option<PacedDmabufClient>,
    cam_reader: Option<CameraShmReader>,
    cam_buf: Vec<u32>,
    drm_yield: DrmYieldTracker,
    demand_flip: DemandFlipState,
    telemetry: FrameTelemetryState,
    cp_video: CarPlayVideoState,
    cam_video: CameraVideoState,
    edge_luma: EdgeLumaState,
    prev_set_scroll_sample: (f32, f32, f32),
}

impl VideoPresentationPipeline {
    /// Open the Vivante GC2000 GLES2 host and paint the initial cold-boot frame.
    /// Fails loudly (`Err`) if GLES2 is unavailable so Layer-1 `mzdd` takes over cleanly.
    pub(super) fn open_cold_boot(
        engine: &mut KodoEngine,
        cfg: ColdBootVideoConfig,
    ) -> Result<Self, String> {
        let init_rev = cfg.initial_reverse.is_some();
        let host = open_kodo_gles_host(engine, init_rev, cfg.paint_home_frame1)?;
        let camera_shm_path = resolve_camera_shm_path();
        let camera_ipc = init_rev.then(|| PacedDmabufClient::new(resolve_camera_sock_path()));
        let cam_reader = init_rev
            .then(|| CameraShmReader::open_readonly(&camera_shm_path).ok())
            .flatten();
        let demand_flip = DemandFlipState::new(engine.frame().night_scrim_alpha);
        Ok(Self {
            host: Some(host),
            video_ipc: None,
            camera_ipc,
            cam_reader,
            cam_buf: Vec::new(),
            drm_yield: DrmYieldTracker::default(),
            demand_flip,
            telemetry: FrameTelemetryState::new(cfg.profile_stutters, "kodo_gles2", cfg.boot_t),
            cp_video: CarPlayVideoState::default(),
            cam_video: CameraVideoState::new(
                camera_shm_path,
                cfg.initial_reverse.map(|s| (s.locked, s.warming)),
            ),
            edge_luma: EdgeLumaState::default(),
            prev_set_scroll_sample: (0.0, 0.0, 0.0),
        })
    }

    pub(super) fn start_deferred_ipc(&mut self) {
        self.video_ipc = Some(PacedDmabufClient::new(resolve_video_sock_path()));
        if self.camera_ipc.is_none() {
            self.camera_ipc = Some(PacedDmabufClient::new(resolve_camera_sock_path()));
        }
        if self.cam_reader.is_none() {
            self.cam_reader = CameraShmReader::open_readonly(&self.cam_video.shm_path).ok();
        }
    }

    pub(super) fn reconnect_ipc(&mut self) {
        if let Some(ref mut vipc) = self.video_ipc {
            vipc.maybe_reconnect();
        }
        if let Some(ref mut cipc) = self.camera_ipc {
            cipc.maybe_reconnect();
        }
    }

    pub(super) fn guest_ready_caps(&self) -> u32 {
        guest_ready_caps_for_display(self.host.is_some())
    }

    pub(super) fn display_backend(&self) -> Option<mzd_display::DisplayBackendKind> {
        self.host.as_ref().map(|host| host.display_backend())
    }

    pub(super) fn display_mode_log(&self) -> DisplayModeLog {
        match self.host.as_ref() {
            Some(host) => DisplayModeLog {
                backend: Some(host.display_backend()),
                width: host.display_width(),
                height: host.display_height(),
            },
            None => DisplayModeLog {
                backend: None,
                width: 0,
                height: 0,
            },
        }
    }

    pub(super) fn is_carplay_live(&self) -> bool {
        self.cp_video.last_carplay_live
    }

    pub(super) fn is_carplay_video_ready(&self) -> bool {
        self.cp_video.last_cp_video_ready
    }

    pub(super) fn dmabuf_stream_live(&self) -> bool {
        self.host.as_ref().is_some_and(|h| h.dmabuf_stream_live())
    }

    pub(super) fn on_hal_ack(&mut self, id: u32, snap: &StateSnapshot, now: Instant) {
        self.drm_yield.on_hal_ack(id, snap, now);
    }

    pub(super) fn poll_ready_to_reclaim(&mut self, snap: &StateSnapshot, now: Instant) -> bool {
        self.drm_yield.poll_ready_to_reclaim(snap, now)
    }

    pub(super) fn prepare_and_drop_drm_master(&mut self, ext: VideoExternalRefs<'_>) {
        self.settle_for_drm_yield(ext);
        if let Some(ref mut host) = self.host
            && let Err(e) = host.drop_master()
        {
            gl_warn!("MZD_DROP_MASTER_FALLBACK_CLOSE: {e}");
            let _ = host.clear_dmabufs(self.video_ipc.as_ref());
            let _ = host.clear_camera_dmabufs(self.camera_ipc.as_ref());
            self.host = None;
        }
    }

    pub(super) fn begin_drm_yield(
        &mut self,
        reason: DrmYieldReason,
        yield_cmd_id: Option<u32>,
        now: Instant,
    ) {
        self.drm_yield.begin_yield(reason, yield_cmd_id, now);
    }

    /// Snap `KodoEngine` straight into Reverse with live camera signal lock state strictly BEFORE
    /// `sync_reverse_state` and post-yield GLES2 reclaim/reopen when Reverse is engaged.
    pub(super) fn prepare_reverse_for_reclaim(
        &mut self,
        engine: &mut KodoEngine,
        post_snap: &StateSnapshot,
    ) {
        let locked_now = post_snap.camera_sig_state == 2
            || self.cam_video.last_cam_ipc_sig == Some(2)
            || self.cam_video.last_cam_signal.is_some_and(|(l, _)| l);
        let warming_now = !locked_now;
        engine.enter_cold_reverse_boot(locked_now, warming_now);
        self.cam_video.last_cam_signal = Some((locked_now, warming_now));
    }

    /// Reclaim DRM master in place or reopen GLES2 after a cooperative Layer-1 yield.
    ///
    /// Fails loudly (`Err`) if both in-place reclaim and bounded GLES2 reopen fail so `greenlightd`
    /// exits non-zero (dropping `/run/mzd/healthy` and letting `mzdd` respawn cleanly) instead of
    /// staying alive as a headless black-screen zombie.
    pub(super) fn reclaim_or_reopen_drm(
        &mut self,
        engine: &mut KodoEngine,
        rev_after: bool,
    ) -> Result<(bool, u32), String> {
        let video_ipc_ref = self.video_ipc.as_ref();
        let camera_ipc_ref = self.camera_ipc.as_ref();
        let reclaimed_in_place = match reclaim_or_reopen_host_slot(
            &mut self.host,
            POST_YIELD_REOPEN_ATTEMPTS,
            POST_YIELD_REOPEN_RETRY_DELAY,
            |h| {
                if h.reclaim_master().is_ok() {
                    true
                } else {
                    let _ = h.clear_dmabufs(video_ipc_ref);
                    let _ = h.clear_camera_dmabufs(camera_ipc_ref);
                    false
                }
            },
            || open_kodo_gles_host(engine, rev_after, false),
        ) {
            Ok(in_place) => in_place,
            Err(e) => {
                gl_warn!("MZD_DRM_REOPEN_GLES_FATAL: {e}");
                return Err(e);
            }
        };
        if !reclaimed_in_place {
            reconnect_dmabuf_ipc_slots_after_reopen(
                &mut self.video_ipc,
                &mut self.camera_ipc,
                || PacedDmabufClient::new(resolve_video_sock_path()),
                || PacedDmabufClient::new(resolve_camera_sock_path()),
            );
            self.cam_video.last_cam_ipc_sig = None;
            self.demand_flip.on_video_reset();
        }
        self.drm_yield.mark_reclaimed();
        Ok((reclaimed_in_place, self.guest_ready_caps()))
    }

    /// Single shared eligibility check for Tier-1 demand-driven CarPlay flips.
    fn is_demand_eligible(
        &self,
        engine: &KodoEngine,
        in_live_carplay: bool,
        in_transition: bool,
    ) -> bool {
        let Some(ref host) = self.host else {
            return false;
        };
        is_demand_carplay_eligible(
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
                rev_hw: engine.hw_reverse_engaged(),
                in_live_carplay,
                in_transition,
            },
            engine.frame(),
        )
    }

    /// Single shared pending CarPlay DMABUF binder returning `(slot_idx, present_rx_us)`.
    fn bind_pending_carplay_dmabuf(&mut self, screen: Screen) -> (Option<u32>, Option<u64>) {
        let Some(ref mut host) = self.host else {
            return (None, None);
        };
        let force_bind = screen == Screen::CarPlay;
        let bound_idx = host.bind_pending_dmabuf(self.video_ipc.as_ref(), force_bind);
        let rx_us = bound_idx.and_then(|idx| self.demand_flip.take_present_rx_for_slot(idx));
        (bound_idx, rx_us)
    }

    fn current_in_transition(&self, engine: &KodoEngine) -> bool {
        frame_in_transition(engine.frame(), self.prev_set_scroll_sample)
    }
}
