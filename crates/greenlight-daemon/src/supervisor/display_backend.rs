// SPDX-License-Identifier: GPL-3.0-or-later
//! Display backend abstraction (`KodoGles` / `CpuDrm`) and cooperative DRM-master yield/reclaim
//! state machine.

use crate::display::{CpuDrmDisplay, CpuPresentArgs};
use crate::kodo_host::PacedDmabufClient;
use crate::kodo_host::linux_gles::KodoGlesHost;
use greenlight_kodo::state::KodoEngine;
use mzd_protocol::{
    DrmYieldReason, GUEST_CAP_BOOT_UI, GUEST_CAP_EXTENDED_TELEMETRY, GUEST_CAP_REVERSE_RENDER,
    StateSnapshot,
};
use std::time::{Duration, Instant};

pub(super) const DRM_YIELD_ACK_FALLBACK_TIMEOUT: Duration = Duration::from_millis(500);
pub(super) const DRM_RECOVERY_SETTLE_GRACE: Duration = Duration::from_millis(250);

pub(super) const fn guest_ready_caps_for_display(has_display: bool) -> u32 {
    if has_display {
        GUEST_CAP_REVERSE_RENDER | GUEST_CAP_BOOT_UI | GUEST_CAP_EXTENDED_TELEMETRY
    } else {
        0
    }
}

/// Explicit cooperative DRM-master yield/reclaim state machine (`EvtYieldDrmMaster` ->
/// `CmdDrmYielded` -> wait for `Ack`/failover lifecycle -> `CmdClaimDrmMaster` -> `CmdGuestReady`).
///
/// Prevents the 16 ms immediate-reclaim race where `state.shm` still has `DRM_FAILOVER == 0`
/// right after the Guest drops DRM master and before `mzdd` processes `CmdDrmYielded`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum DrmYieldTracker {
    #[default]
    Owned,
    AwaitingYieldAck {
        reason: DrmYieldReason,
        cmd_id: Option<u32>,
        yielded_at: Instant,
    },
    YieldedToLayer1 {
        reason: DrmYieldReason,
        saw_failover: bool,
        acked_at: Instant,
    },
}

impl DrmYieldTracker {
    pub(super) fn begin_yield(
        &mut self,
        reason: DrmYieldReason,
        cmd_id: Option<u32>,
        now: Instant,
    ) {
        *self = Self::AwaitingYieldAck {
            reason,
            cmd_id,
            yielded_at: now,
        };
    }

    pub(super) fn on_hal_ack(&mut self, id: u32, snap: &StateSnapshot, now: Instant) {
        if let Self::AwaitingYieldAck {
            reason,
            cmd_id: Some(expected),
            ..
        } = *self
            && id == expected
        {
            *self = Self::YieldedToLayer1 {
                reason,
                saw_failover: snap.is_drm_failover(),
                acked_at: now,
            };
        }
    }

    pub(super) fn poll_ready_to_reclaim(&mut self, snap: &StateSnapshot, now: Instant) -> bool {
        match *self {
            Self::Owned => false,
            Self::AwaitingYieldAck {
                reason,
                cmd_id,
                yielded_at,
            } => {
                if snap.is_drm_failover() {
                    *self = Self::YieldedToLayer1 {
                        reason,
                        saw_failover: true,
                        acked_at: now,
                    };
                    return false;
                }
                if cmd_id.is_none()
                    || now.saturating_duration_since(yielded_at) >= DRM_YIELD_ACK_FALLBACK_TIMEOUT
                {
                    *self = Self::YieldedToLayer1 {
                        reason,
                        saw_failover: false,
                        acked_at: now,
                    };
                    return self.poll_ready_to_reclaim(snap, now);
                }
                false
            }
            Self::YieldedToLayer1 {
                reason,
                ref mut saw_failover,
                acked_at,
            } => {
                if snap.is_drm_failover() {
                    *saw_failover = true;
                    return false;
                }
                if reason == DrmYieldReason::Reverse && snap.is_reverse() {
                    return false;
                }
                if reason == DrmYieldReason::Recovery
                    && !*saw_failover
                    && now.saturating_duration_since(acked_at) < DRM_RECOVERY_SETTLE_GRACE
                {
                    return false;
                }
                true
            }
        }
    }

    pub(super) fn mark_reclaimed(&mut self) {
        *self = Self::Owned;
    }
}

pub(super) enum DisplayBackend {
    KodoGles(Box<KodoGlesHost>),
    CpuDrm(Box<CpuDrmDisplay>),
}

impl DisplayBackend {
    pub(super) fn open(engine: &mut KodoEngine, init_rev: bool, paint_home_frame1: bool) -> Self {
        match KodoGlesHost::try_open() {
            Ok(mut host) => {
                if init_rev {
                    host.warm_reverse_path();
                    if let Err(e) = host.render_and_swap_with_camera(engine, true, None, None, None)
                    {
                        gl_warn!("GREENLIGHT_INIT_SWAP_ERR: phase=init_rev err={e}");
                    }
                } else if paint_home_frame1 && engine.is_boot_veil_active() {
                    host.warm_boot_veil_fast_path();
                    engine.step(1.0 / 60.0, 0.016);
                    if let Err(e) =
                        host.render_and_swap_with_camera(engine, false, None, None, None)
                    {
                        gl_warn!("GREENLIGHT_INIT_SWAP_ERR: phase=boot_veil_frame1 err={e}");
                    }
                } else if paint_home_frame1 {
                    if let Err(e) =
                        host.render_and_swap_with_camera(engine, false, None, None, None)
                    {
                        gl_warn!("GREENLIGHT_INIT_SWAP_ERR: phase=home_frame0 err={e}");
                    }
                    host.warm_home_fast_path();
                    if engine.is_cold_boot_reveal_armed() {
                        engine.begin_cold_boot_reveal();
                    }
                    engine.step(1.0 / 60.0, 0.016);
                    if let Err(e) =
                        host.render_and_swap_with_camera(engine, false, None, None, None)
                    {
                        gl_warn!("GREENLIGHT_INIT_SWAP_ERR: phase=home_frame1 err={e}");
                    }
                } else if let Err(e) =
                    host.render_and_swap_with_camera(engine, false, None, None, None)
                {
                    gl_warn!("GREENLIGHT_INIT_SWAP_ERR: phase=dark_frame0 err={e}");
                }
                gl_log!("GREENLIGHT_DISPLAY_BACKEND: kodo_gles2");
                Self::KodoGles(Box::new(host))
            }
            Err(e) => {
                gl_warn!("GREENLIGHT_KODO_GLES_FALLBACK: {e} (using CPU DRM)");
                let mut cpu = CpuDrmDisplay::open();
                let _ = cpu.present_frame(CpuPresentArgs {
                    engine,
                    rev_hw: init_rev,
                    now_live_cp: false,
                    shm_carplay_live: false,
                    proj_frame_updated: false,
                    proj_buf: &[],
                    cam_live: false,
                    cam_buf: &[],
                    frame_start: Instant::now(),
                });
                Self::CpuDrm(Box::new(cpu))
            }
        }
    }

    pub(super) fn is_kodo_gles(&self) -> bool {
        matches!(self, Self::KodoGles(_))
    }

    pub(super) fn has_display(&self) -> bool {
        match self {
            Self::KodoGles(_) => true,
            Self::CpuDrm(c) => c.has_display(),
        }
    }

    pub(super) fn drop_master(&mut self) -> Result<(), String> {
        match self {
            Self::KodoGles(h) => h.drop_master(),
            Self::CpuDrm(c) => c.drop_master(),
        }
    }

    pub(super) fn reclaim_master(&mut self) -> Result<(), String> {
        match self {
            Self::KodoGles(h) => h.reclaim_master(),
            Self::CpuDrm(c) => c.reclaim_master(),
        }
    }

    pub(super) fn guest_ready_caps(&self) -> u32 {
        guest_ready_caps_for_display(self.has_display())
    }

    pub(super) fn dmabuf_stream_live(&self) -> bool {
        match self {
            Self::KodoGles(h) => h.dmabuf_stream_live(),
            Self::CpuDrm(_) => false,
        }
    }

    pub(super) fn camera_dmabuf_stream_live(&self) -> bool {
        match self {
            Self::KodoGles(h) => h.camera_dmabuf_stream_live(),
            Self::CpuDrm(_) => false,
        }
    }

    pub(super) fn reset_carplay_to_black(&mut self) {
        if let Self::KodoGles(h) = self {
            h.reset_carplay_to_black();
        }
    }

    pub(super) fn clear_carplay_video(&mut self, video_ipc: Option<&PacedDmabufClient>) {
        if let Self::KodoGles(h) = self {
            let _ = h.clear_dmabufs(video_ipc);
        }
    }
}
