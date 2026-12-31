// SPDX-License-Identifier: GPL-3.0-or-later
//! Vivante GC2000 GLES2 display open/warm helpers and cooperative DRM-master yield/reclaim
//! state machine.

use crate::kodo_host::linux_gles::KodoGlesHost;
use greenlight_kodo::state::KodoEngine;
use mzd_protocol::{
    DrmYieldReason, GUEST_CAP_BOOT_UI, GUEST_CAP_BT_PAIRING_EVENTS, GUEST_CAP_CAMERA_MODE,
    GUEST_CAP_EXTENDED_TELEMETRY, GUEST_CAP_REVERSE_RENDER, StateSnapshot,
};
use std::time::{Duration, Instant};

pub(super) const DRM_YIELD_ACK_FALLBACK_TIMEOUT: Duration = Duration::from_millis(500);
pub(super) const DRM_RECOVERY_SETTLE_GRACE: Duration = Duration::from_millis(250);

pub(super) const fn guest_ready_caps_for_display(has_display: bool) -> u32 {
    if has_display {
        GUEST_CAP_REVERSE_RENDER
            | GUEST_CAP_BOOT_UI
            | GUEST_CAP_EXTENDED_TELEMETRY
            | GUEST_CAP_BT_PAIRING_EVENTS
            | mzd_protocol::GUEST_CAP_TUNER_STATE
            | GUEST_CAP_CAMERA_MODE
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

/// Open Kodo's Vivante GC2000 GLES2/GL host and paint the initial cold-boot frame.
///
/// Fails loudly (`Err(...)`) if GLES2 initialization fails so `greenlightd` exits cleanly and
/// hands DRM ownership immediately to Layer-1 `mzdd`'s FMVSS 111 failover controller instead of
/// holding DRM master with a blank CPU framebuffer.
pub(super) fn open_kodo_gles_host(
    engine: &mut KodoEngine,
    init_rev: bool,
    paint_home_frame1: bool,
) -> Result<Box<KodoGlesHost>, String> {
    let mut host = KodoGlesHost::try_open()?;
    engine.set_has_depth_buffer(host.has_depth_buffer());
    if init_rev {
        host.warm_reverse_path();
        if let Err(e) = host.render_and_swap_with_camera(engine, None, None, None) {
            gl_warn!("GREENLIGHT_INIT_SWAP_ERR: phase=init_rev err={e}");
        }
    } else if paint_home_frame1 && engine.is_boot_veil_active() {
        host.warm_boot_veil_fast_path();
        engine.step(1.0 / 60.0, 0.016);
        if let Err(e) = host.render_and_swap_with_camera(engine, None, None, None) {
            gl_warn!("GREENLIGHT_INIT_SWAP_ERR: phase=boot_veil_frame1 err={e}");
        }
    } else if paint_home_frame1 {
        if let Err(e) = host.render_and_swap_with_camera(engine, None, None, None) {
            gl_warn!("GREENLIGHT_INIT_SWAP_ERR: phase=home_frame0 err={e}");
        }
        host.warm_home_fast_path();
        if engine.is_cold_boot_reveal_armed() {
            engine.begin_cold_boot_reveal();
        }
        engine.step(1.0 / 60.0, 0.016);
        if let Err(e) = host.render_and_swap_with_camera(engine, None, None, None) {
            gl_warn!("GREENLIGHT_INIT_SWAP_ERR: phase=home_frame1 err={e}");
        }
    } else if let Err(e) = host.render_and_swap_with_camera(engine, None, None, None) {
        gl_warn!("GREENLIGHT_INIT_SWAP_ERR: phase=dark_frame0 err={e}");
    }
    gl_log!("GREENLIGHT_DISPLAY_BACKEND: kodo_gles2");
    Ok(Box::new(host))
}

/// Reclaim DRM master in place on `slot` or drop any prior host strictly BEFORE opening a
/// replacement via [`reopen_with_retries`].
///
/// Dropping `slot` before calling `open_fn` guarantees the old EGL/CGL/DRM `Drop` impl can NEVER
/// execute against the newly bound replacement GL context (avoiding colliding GL object ID
/// deletions and `eglMakeCurrent(..., EGL_NO_CONTEXT)` unbinding).
///
/// Returns `Ok(true)` if reclaimed in place, `Ok(false)` if reopened, or `Err` if retries failed.
pub(super) fn reclaim_or_reopen_host_slot<T>(
    slot: &mut Option<T>,
    attempts: usize,
    retry_delay: Duration,
    reclaim_ok: impl FnOnce(&mut T) -> bool,
    open_fn: impl FnMut() -> Result<T, String>,
) -> Result<bool, String> {
    if let Some(host) = slot.as_mut()
        && reclaim_ok(host)
    {
        return Ok(true);
    }
    *slot = None;
    let reopened = reopen_with_retries(attempts, retry_delay, open_fn)?;
    *slot = Some(reopened);
    Ok(false)
}

/// Drop and reconnect DMABUF IPC clients after a post-yield GLES2 reopen (`!reclaimed_in_place`).
///
/// Drops each prior client FD strictly BEFORE opening its replacement so single-client Layer-1
/// producers (`mzd-vpu`, `mzd-cam`) observe peer EOF (`peer_is_dead() == true`) rather than
/// `reject_busy`, reclaim buffers, accept the replacement, and immediately re-send
/// `DMABUF_CMD_REGISTER` (`SCM_RIGHTS`) onto the fresh `KodoGlesHost`.
///
/// `video_slot` is only reconnected when already `Some(...)` so cold-boot yields prior to
/// `start_deferred_ipc()` never prematurely connect `/run/mzd/video.sock`.
pub(super) fn reconnect_dmabuf_ipc_slots_after_reopen<V, C>(
    video_slot: &mut Option<V>,
    camera_slot: &mut Option<C>,
    connect_video: impl FnOnce() -> V,
    connect_camera: impl FnOnce() -> C,
) {
    if let Some(old_video) = video_slot.take() {
        drop(old_video);
        *video_slot = Some(connect_video());
    }
    drop(camera_slot.take());
    *camera_slot = Some(connect_camera());
}

/// Bounded retry loop for reopening GLES2 after a cooperative Layer-1 DRM master yield so
/// transient post-yield KMS/`etnaviv` release races recover cleanly while permanent GPU/DRM
/// failure propagates `Err` for clean non-zero exit and `mzdd` supervisor restart.
pub(super) fn reopen_with_retries<T>(
    attempts: usize,
    retry_delay: Duration,
    mut open_fn: impl FnMut() -> Result<T, String>,
) -> Result<T, String> {
    let total = attempts.max(1);
    let mut last_err = String::new();
    for attempt in 1..=total {
        match open_fn() {
            Ok(host) => return Ok(host),
            Err(e) => {
                last_err = e;
                if attempt < total {
                    gl_warn!("MZD_DRM_REOPEN_GLES_RETRY: attempt={attempt}/{total} err={last_err}");
                    if !retry_delay.is_zero() {
                        std::thread::sleep(retry_delay);
                    }
                }
            }
        }
    }
    Err(format!(
        "post-yield GLES2 reopen failed after {total} attempts: {last_err}"
    ))
}
