// SPDX-License-Identifier: GPL-3.0-or-later
//! Compile-time exclusive radio lease state machines for internal `wlan0` (`Wlan0RadioState`),
//! optional secondary USB Wi-Fi dongle (`AuxWlan1Job`), and ACC-OFF `PowerHold` (`PostDriveHoldState`).
//!
//! Making radio ownership an explicit sum type guarantees at compile time that:
//! - Companion QR (`ApCompanion`) can never coexist with a `wlan0` STA worker, `PausedForSleep`,
//!   `Draining`, or `RestoringAp`.
//! - `RestoringAp` can never overlap an active or draining `wlan0` STA worker.
//! - `PausedForSleep` carries no separate boolean flag to drift out of sync with `wlan0` state.
//! - Optional secondary `wlan1` (`AuxWlan1Job`) work can never pause or restore `wlan0` CarPlay AP.

use super::ssh_worker::LiveSshHandle;
use super::sta_helpers::ApRestoreHandle;
use super::upload_worker::UploadWorkerHandle;
use greenlight_sync::SetupServerHandle;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Instant;

/// Active Companion QR HTTP server metadata owned exclusively by [`Wlan0RadioState::ApCompanion`].
pub(super) struct QrSetupTrack {
    pub(super) handle: SetupServerHandle,
    pub(super) started_at: Instant,
    pub(super) host_port: String,
    pub(super) short_code: String,
    pub(super) ap_ssid: String,
}

/// Active parked Live SSH Debug session state owned by either [`Wlan0RadioState::StaLiveSsh`]
/// or [`AuxWlan1Job::LiveSsh`].
pub(super) struct LiveSshTrack {
    pub(super) handle: LiveSshHandle,
    pub(super) active_ip: Option<String>,
    pub(super) auth_window_s: u16,
    pub(super) pending_prompt: Option<(u64, bool)>,
}

/// Cancelled `wlan0` STA worker or interrupted `ApRestoreHandle` finishing teardown in the background.
pub(super) struct Wlan0DrainingWorker {
    pub(super) handle: JoinHandle<()>,
    pub(super) ap_left_paused: Option<Arc<AtomicBool>>,
    pub(super) was_interrupted_restore: bool,
}

/// Discriminant tag for [`Wlan0RadioState`] used in FSM invariant tests.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::supervisor) enum Wlan0RadioTag {
    ApIdle,
    ApCompanion,
    StaManualUpload,
    StaLiveSsh,
    StaPowerHoldUpload,
    Draining,
    PausedForSleep,
    RestoringAp,
}

/// Exclusive compile-time lease over the internal `ap_iface` (`wlan0`, WL1285Q) radio.
pub(super) enum Wlan0RadioState {
    /// CarPlay SoftAP (`192.168.100.1`) is running normally and idle.
    ApIdle,
    /// CarPlay SoftAP is running and serving the parked Quiet Kodo Companion QR HTTP server.
    ApCompanion(QrSetupTrack),
    /// `wlan0` is leased for a parked manual `Upload Diagnostics Now` STA session.
    StaManualUpload(UploadWorkerHandle),
    /// `wlan0` is leased for a parked `AutoOnPark` Live SSH Debug STA session.
    StaLiveSsh(Box<LiveSshTrack>),
    /// `wlan0` is leased for an ACC-OFF `PowerPhase::PowerHold` post-drive upload.
    StaPowerHoldUpload(UploadWorkerHandle),
    /// Cancelled `wlan0` STA worker or interrupted `ApRestoreHandle` draining in the background.
    Draining(Wlan0DrainingWorker),
    /// `wlan0` AP was paused and torn down for sleep (`teardown_for_sleep()`), leaving
    /// `/run/mzd-init/wifi-ap-sta-paused` present until `RestoringAp` runs on `PowerPhase::Running`
    /// or a new `PowerHold` upload re-leases `wlan0`.
    PausedForSleep,
    /// `gl-ap-restore` is actively running `mzd-wifi-ap resume` to recover `wlan0` CarPlay AP.
    RestoringAp(ApRestoreHandle),
}

impl Wlan0RadioState {
    /// Transition cleanly into `Draining` when a worker handle is still live, or immediately into
    /// `PausedForSleep` / `ApIdle` when no thread handle remains.
    pub(super) fn from_draining_worker(
        handle: Option<JoinHandle<()>>,
        ap_left_paused: Option<Arc<AtomicBool>>,
        was_interrupted_restore: bool,
    ) -> Self {
        if let Some(h) = handle {
            Self::Draining(Wlan0DrainingWorker {
                handle: h,
                ap_left_paused,
                was_interrupted_restore,
            })
        } else if was_interrupted_restore
            || ap_left_paused
                .as_ref()
                .is_some_and(|f| f.load(Ordering::Acquire))
        {
            Self::PausedForSleep
        } else {
            Self::ApIdle
        }
    }

    /// Reap a finished `Draining` worker non-blockingly, advancing strictly to `PausedForSleep`
    /// (when sleep teardown paused `wlan0` AP or an AP restore was interrupted) or `ApIdle`.
    pub(super) fn reap_if_finished(&mut self) {
        let finished = matches!(self, Self::Draining(w) if w.handle.is_finished());
        if !finished {
            return;
        }
        if let Self::Draining(w) = std::mem::replace(self, Self::ApIdle) {
            let _ = w.handle.join();
            let left_paused = w.was_interrupted_restore
                || w.ap_left_paused
                    .as_ref()
                    .is_some_and(|f| f.load(Ordering::Acquire));
            if left_paused {
                *self = Self::PausedForSleep;
            }
        }
    }

    /// Blocking teardown invoked strictly on daemon exit (`DevSyncController::shutdown_all`).
    pub(super) fn shutdown_blocking(&mut self) {
        match std::mem::replace(self, Self::ApIdle) {
            Self::ApIdle | Self::PausedForSleep => {}
            Self::ApCompanion(qr) => qr.handle.shutdown(),
            Self::StaManualUpload(up) => {
                up.cancel(true);
                up.join_blocking();
            }
            Self::StaPowerHoldUpload(up) => {
                up.cancel(false);
                up.join_blocking();
            }
            Self::StaLiveSsh(ssh) => ssh.handle.join_blocking(true),
            Self::RestoringAp(ap_r) => ap_r.join_blocking(),
            Self::Draining(w) => {
                let _ = w.handle.join();
            }
        }
    }

    #[inline]
    pub(super) fn is_draining(&self) -> bool {
        matches!(self, Self::Draining(_))
    }

    #[inline]
    pub(super) fn is_ready_for_power_hold(&self) -> bool {
        matches!(self, Self::ApIdle | Self::PausedForSleep)
    }

    #[cfg(test)]
    pub(super) fn tag(&self) -> Wlan0RadioTag {
        match self {
            Self::ApIdle => Wlan0RadioTag::ApIdle,
            Self::ApCompanion(_) => Wlan0RadioTag::ApCompanion,
            Self::StaManualUpload(_) => Wlan0RadioTag::StaManualUpload,
            Self::StaLiveSsh(_) => Wlan0RadioTag::StaLiveSsh,
            Self::StaPowerHoldUpload(_) => Wlan0RadioTag::StaPowerHoldUpload,
            Self::Draining(_) => Wlan0RadioTag::Draining,
            Self::PausedForSleep => Wlan0RadioTag::PausedForSleep,
            Self::RestoringAp(_) => Wlan0RadioTag::RestoringAp,
        }
    }
}

/// Discriminant tag for [`AuxWlan1Job`] used in FSM invariant tests.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::supervisor) enum AuxWlan1Tag {
    Idle,
    ManualUpload,
    LiveSsh,
    Draining,
}

/// Independent lifecycle for an optional secondary USB Wi-Fi STA dongle (`wlan1`).
///
/// Structurally separated from [`Wlan0RadioState`] so secondary STA jobs never pause, restore,
/// or contend with the `wlan0` CarPlay SoftAP or Companion QR server.
pub(super) enum AuxWlan1Job {
    Idle,
    ManualUpload(UploadWorkerHandle),
    LiveSsh(Box<LiveSshTrack>),
    Draining(JoinHandle<()>),
}

impl AuxWlan1Job {
    pub(super) fn from_draining(handle: Option<JoinHandle<()>>) -> Self {
        match handle {
            Some(h) => Self::Draining(h),
            None => Self::Idle,
        }
    }

    pub(super) fn reap_if_finished(&mut self) {
        let finished = matches!(self, Self::Draining(h) if h.is_finished());
        if !finished {
            return;
        }
        if let Self::Draining(h) = std::mem::replace(self, Self::Idle) {
            let _ = h.join();
        }
    }

    /// Blocking teardown invoked strictly on daemon exit (`DevSyncController::shutdown_all`).
    pub(super) fn shutdown_blocking(&mut self) {
        match std::mem::replace(self, Self::Idle) {
            Self::Idle => {}
            Self::ManualUpload(up) => {
                up.cancel(false);
                up.join_blocking();
            }
            Self::LiveSsh(ssh) => ssh.handle.join_blocking(false),
            Self::Draining(h) => {
                let _ = h.join();
            }
        }
    }

    #[inline]
    pub(super) fn is_draining(&self) -> bool {
        matches!(self, Self::Draining(_))
    }

    #[cfg(test)]
    pub(super) fn tag(&self) -> AuxWlan1Tag {
        match self {
            Self::Idle => AuxWlan1Tag::Idle,
            Self::ManualUpload(_) => AuxWlan1Tag::ManualUpload,
            Self::LiveSsh(_) => AuxWlan1Tag::LiveSsh,
            Self::Draining(_) => AuxWlan1Tag::Draining,
        }
    }
}

/// Interactive STA job kind requesting admission onto `wlan0` or `aux_wlan1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InteractiveStaKind {
    ManualUpload,
    LiveSsh,
}

/// Exhaustive admission check outcome before spawning a parked STA job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StaLeaseCheck {
    Ready,
    AlreadyActive,
    Blocked(&'static str),
}

/// Single authoritative admission guard over `(wlan0, aux_wlan1)` enforcing both radio exclusivity
/// and shared `wpa_conf_path` / `GREENLIGHT_STA_*` firewall-chain safety.
pub(super) fn check_interactive_sta_lease(
    wlan0: &Wlan0RadioState,
    aux_wlan1: &AuxWlan1Job,
    on_wlan0: bool,
    kind: InteractiveStaKind,
) -> StaLeaseCheck {
    let same_upload = kind == InteractiveStaKind::ManualUpload;
    let other_busy = if same_upload {
        "Disable Live SSH before uploading"
    } else {
        "Upload in progress"
    };

    let aux_ok = match aux_wlan1 {
        AuxWlan1Job::Idle => StaLeaseCheck::Ready,
        AuxWlan1Job::ManualUpload(_) if same_upload => StaLeaseCheck::AlreadyActive,
        AuxWlan1Job::LiveSsh(_) if !same_upload => StaLeaseCheck::AlreadyActive,
        AuxWlan1Job::ManualUpload(_) | AuxWlan1Job::LiveSsh(_) => {
            StaLeaseCheck::Blocked(other_busy)
        }
        AuxWlan1Job::Draining(_) => StaLeaseCheck::Blocked("Wi-Fi restoring, try again"),
    };
    if aux_ok != StaLeaseCheck::Ready {
        return aux_ok;
    }

    match wlan0 {
        Wlan0RadioState::ApIdle | Wlan0RadioState::ApCompanion(_) => StaLeaseCheck::Ready,
        Wlan0RadioState::PausedForSleep | Wlan0RadioState::RestoringAp(_) if !on_wlan0 => {
            StaLeaseCheck::Ready
        }
        Wlan0RadioState::PausedForSleep
        | Wlan0RadioState::RestoringAp(_)
        | Wlan0RadioState::Draining(_) => StaLeaseCheck::Blocked("Wi-Fi restoring, try again"),
        Wlan0RadioState::StaManualUpload(_) | Wlan0RadioState::StaPowerHoldUpload(_)
            if same_upload =>
        {
            StaLeaseCheck::AlreadyActive
        }
        Wlan0RadioState::StaLiveSsh(_) if !same_upload => StaLeaseCheck::AlreadyActive,
        Wlan0RadioState::StaManualUpload(_)
        | Wlan0RadioState::StaPowerHoldUpload(_)
        | Wlan0RadioState::StaLiveSsh(_) => StaLeaseCheck::Blocked(other_busy),
    }
}

/// ACC-OFF `PowerPhase::PowerHold` orchestration state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::supervisor) enum PostDriveHoldState {
    Idle,
    WaitingDrain { started_at: Instant },
    Active,
    PendingReleaseAfterReverse,
    ReleasedAwaitingShutdown,
}
