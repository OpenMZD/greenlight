// SPDX-License-Identifier: GPL-3.0-or-later
//! Owning Layer-1 `/run/mzd/hal.sock` & `/run/mzd/state.shm` bridge for `SupervisorCtx`.
//!
//! Encapsulates `MzdGuestClient`, bounded ACK command-label tracking, lifecycle command IDs,
//! reconnect disconnect-edge detection, and vehicle-warning log deduplication behind a single
//! `send_hal()` entrypoint so callers never thread raw `(mzd, ack_tracker)` pairs.

use super::dev_sync::ApplyStagedUpdateRequest;
use super::settings_maint::{enter_boot_menu_ack_error_notice, reboot_stock_ack_error_notice};
use super::vehicle_echo::{PendingHalAckTracker, send_hal_cmd_tracked, signal_guest_ready_tracked};
use crate::guest_storage::GuestStorage;
use crate::mzd_adapter::MzdGuestClient;
use greenlight_kodo::state::{ConfirmKind, KodoEngine};
use greenlight_sync::ApplyStagedUpdateError;
use mzd_protocol::{
    AckStatus, HalAck, HalCommand, HalFrame, InputClient, StateSnapshot, UsbUpdateMode,
};
use std::os::unix::io::RawFd;
use std::path::Path;
use std::time::Duration;

/// Owning controller for Layer-1 `/run/mzd/*` HAL transport & ACK/lifecycle state.
pub(super) struct HalBridge {
    mzd: MzdGuestClient,
    ack_tracker: PendingHalAckTracker,
    was_connected: bool,
    pending_usb_update_cmd_id: Option<u32>,
    pending_apply_staged: Option<(u32, ApplyStagedUpdateRequest)>,
    pending_boot_menu_cmd_id: Option<u32>,
    pending_reboot_stock_cmd_id: Option<u32>,
    last_warnings_log_sig: (u64, bool),
}

impl Drop for HalBridge {
    fn drop(&mut self) {
        self.fail_pending_apply_staged("Greenlight supervisor shutting down.");
    }
}

impl HalBridge {
    /// Connect to Layer-1 `/run/mzd/*` on cold boot and claim DRM master if failover is active.
    pub(super) fn connect_initial() -> Self {
        let mut mzd = MzdGuestClient::new_default();
        if !mzd.connect_with_wait(Duration::from_millis(1_500)) {
            gl_warn!(
                "MZD_INITIAL_CONNECT_TIMEOUT: run_dir={} — continuing with 150 ms reconnect",
                mzd.run_dir().display()
            );
        }
        if mzd.claim_drm_master_if_failover(Duration::from_millis(250)) {
            gl_log!("MZD_DRM_FAILOVER_CLAIMED_BY_GUEST");
        }
        let was_connected = mzd.is_connected();
        Self {
            mzd,
            ack_tracker: PendingHalAckTracker::default(),
            was_connected,
            pending_usb_update_cmd_id: None,
            pending_apply_staged: None,
            pending_boot_menu_cmd_id: None,
            pending_reboot_stock_cmd_id: None,
            last_warnings_log_sig: (0, false),
        }
    }

    #[cfg(test)]
    pub(super) fn from_client_for_test(mzd: MzdGuestClient) -> Self {
        let was_connected = mzd.is_connected();
        Self {
            mzd,
            ack_tracker: PendingHalAckTracker::default(),
            was_connected,
            pending_usb_update_cmd_id: None,
            pending_apply_staged: None,
            pending_boot_menu_cmd_id: None,
            pending_reboot_stock_cmd_id: None,
            last_warnings_log_sig: (0, false),
        }
    }

    pub(super) fn run_dir(&self) -> &Path {
        self.mzd.run_dir()
    }

    pub(super) fn is_connected(&self) -> bool {
        self.mzd.is_connected()
    }

    pub(super) fn has_tuner(&self) -> Option<bool> {
        self.mzd.hello().map(|hello| hello.has_tuner)
    }

    pub(super) fn board_id(&self) -> Option<&str> {
        self.mzd.hello().map(|hello| hello.board_id.as_str())
    }

    pub(super) fn is_guest_ready_sent(&self) -> bool {
        self.mzd.is_guest_ready_sent()
    }

    pub(super) fn camera_ready(&self) -> bool {
        self.is_connected()
            && self.is_guest_ready_sent()
            && self
                .mzd
                .hello()
                .is_some_and(|hello| hello.has_backup_camera)
    }

    pub(super) fn hal_raw_fd(&self) -> Option<RawFd> {
        self.mzd.hal_raw_fd()
    }

    pub(super) fn take_input_client(&mut self) -> Option<InputClient> {
        self.mzd.take_input_client()
    }

    pub(super) fn read_state(&mut self) -> StateSnapshot {
        self.mzd.read_state()
    }

    pub(super) fn maybe_reconnect_and_heartbeat(&mut self) {
        self.mzd.maybe_reconnect();
        self.mzd.tick_heartbeat();
    }

    pub(super) fn claim_drm_master(&mut self, max_wait: Duration) -> bool {
        self.mzd.claim_drm_master(max_wait)
    }

    pub(super) fn wait_readable_with_extra(&self, timeout_ms: i32, extra_fd: Option<RawFd>) {
        self.mzd.wait_readable_with_extra(timeout_ms, extra_fd);
    }

    /// Drain pending binary HAL frames into `out`. Returns `true` iff this drain observed a
    /// `connected -> disconnected` edge (caller should clear stale telemetry AFTER dispatching
    /// any pre-EOF frames in `out`).
    pub(super) fn drain_hal(&mut self, out: &mut Vec<HalFrame>) -> bool {
        self.mzd.drain_hal(out);
        let connected_now = self.mzd.is_connected();
        let disconnected_edge = self.was_connected && !connected_now;
        self.was_connected = connected_now;
        disconnected_edge
    }

    /// Dispatch a state-changing or user-triggered `HalCommand` with `want_ack: true` and track
    /// its ID for fail-loud NACK diagnostics.
    #[must_use]
    pub(super) fn send_hal(&mut self, cmd: HalCommand) -> Option<u32> {
        send_hal_cmd_tracked(&mut self.mzd, &mut self.ack_tracker, cmd)
    }

    /// Announce `CmdGuestReady { caps }` with ACK tracking (idempotent per `hal.sock` connection).
    #[must_use]
    pub(super) fn signal_guest_ready(&mut self, caps: u32) -> bool {
        signal_guest_ready_tracked(&mut self.mzd, &mut self.ack_tracker, caps)
    }

    pub(super) fn clear_ack_tracker(&mut self) {
        self.ack_tracker.clear();
        self.pending_usb_update_cmd_id = None;
        self.fail_pending_apply_staged("Mazda HAL connection reset while verifying system update.");
        self.pending_boot_menu_cmd_id = None;
        self.pending_reboot_stock_cmd_id = None;
    }

    pub(super) fn fail_pending_apply_staged(&mut self, msg: &str) {
        if let Some((_, req)) = self.pending_apply_staged.take() {
            req.resolve(Err(ApplyStagedUpdateError::Unavailable(msg.to_string())));
        }
    }

    /// Dispatch `HalCommand::UsbUpdate { mode: UsbUpdateMode::ApplyStaged }` and track its
    /// deferred honest `HalFrame::Ack` (resolved strictly inside [`Self::handle_lifecycle_ack`] or
    /// failed closed on HAL disconnect/reset).
    pub(super) fn request_apply_staged_update(
        &mut self,
        req: ApplyStagedUpdateRequest,
    ) -> Result<u32, &'static str> {
        if self.pending_apply_staged.is_some() {
            req.resolve(Err(ApplyStagedUpdateError::Unavailable(
                "Another system update is already verifying.".to_string(),
            )));
            return Err("System update already in progress");
        }
        let Some(id) = self.send_hal(HalCommand::UsbUpdate {
            mode: UsbUpdateMode::ApplyStaged,
        }) else {
            req.resolve(Err(ApplyStagedUpdateError::Unavailable(
                "Mazda HAL unavailable; could not start staged update.".to_string(),
            )));
            return Err("Mazda HAL unavailable");
        };
        self.pending_apply_staged = Some((id, req));
        Ok(id)
    }

    pub(super) fn take_ack_label(&mut self, id: u32) -> Option<&'static str> {
        self.ack_tracker.take(id)
    }

    pub(super) fn send_usb_update(&mut self, mode: UsbUpdateMode) -> Option<u32> {
        let id = self.send_hal(HalCommand::UsbUpdate { mode });
        self.pending_usb_update_cmd_id = id;
        id
    }

    pub(super) fn send_boot_menu(&mut self) -> Option<u32> {
        let id = self.send_hal(HalCommand::EnterBootMenu);
        self.pending_boot_menu_cmd_id = id;
        id
    }

    pub(super) fn send_reboot_stock(&mut self) -> Option<u32> {
        let id = self.send_hal(HalCommand::RebootStock);
        self.pending_reboot_stock_cmd_id = id;
        id
    }

    pub(super) fn handle_lifecycle_ack(
        &mut self,
        id: u32,
        ack: &HalAck,
        rev_hw: bool,
        engine: &mut KodoEngine,
    ) {
        if self.pending_usb_update_cmd_id == Some(id) {
            self.pending_usb_update_cmd_id = None;
            gl_log!(
                "MZD_USB_UPDATE_ACK: id={id} status={:?} detail={}",
                ack.status,
                ack.detail
            );
            if ack.status != AckStatus::Ok && !rev_hw {
                let msg = if ack.status == AckStatus::BlockedByInterlock {
                    "Shift to Park to Update"
                } else if !ack.detail.is_empty() {
                    ack.detail.as_str()
                } else {
                    "USB action unavailable"
                };
                engine.set_status_notice_for(msg, 3.0);
            }
        }
        if self
            .pending_apply_staged
            .as_ref()
            .is_some_and(|(cid, _)| *cid == id)
            && let Some((_, req)) = self.pending_apply_staged.take()
        {
            gl_log!(
                "MZD_APPLY_STAGED_ACK: id={id} status={:?} detail={}",
                ack.status,
                ack.detail
            );
            if ack.status == AckStatus::Ok {
                req.resolve(Ok(()));
            } else {
                let detail = ack.detail.trim();
                let (notice, msg) = match ack.status {
                    AckStatus::InhibitedByReverse => (
                        "Shift to Park to Update",
                        if detail.is_empty() {
                            "Shift to Park to install a system update.".to_string()
                        } else {
                            detail.to_string()
                        },
                    ),
                    AckStatus::BlockedByInterlock => {
                        let generic =
                            detail.is_empty() || detail.eq_ignore_ascii_case("usb_update blocked");
                        if generic {
                            (
                                "Park with engine on (>11V)",
                                "Car must be parked with sufficient battery (>11V) to install a system update.".to_string(),
                            )
                        } else {
                            ("Shift to Park to Update", detail.to_string())
                        }
                    }
                    _ => (
                        if detail.is_empty() {
                            "System update rejected"
                        } else {
                            detail
                        },
                        if detail.is_empty() {
                            format!("Layer-1 rejected system update ({:?}).", ack.status)
                        } else {
                            detail.to_string()
                        },
                    ),
                };
                if !rev_hw {
                    engine.set_status_notice_for(notice, 4.0);
                }
                req.resolve(Err(ApplyStagedUpdateError::Unavailable(msg)));
            }
        }
        if self.pending_boot_menu_cmd_id == Some(id) {
            self.pending_boot_menu_cmd_id = None;
            gl_log!(
                "MZD_ENTER_BOOT_MENU_ACK: id={id} status={:?} detail={}",
                ack.status,
                ack.detail
            );
            if let Some(msg) = enter_boot_menu_ack_error_notice(ack.status, &ack.detail)
                && !rev_hw
            {
                engine.set_status_notice_for(msg, 3.0);
            }
        }
        if self.pending_reboot_stock_cmd_id == Some(id) {
            self.pending_reboot_stock_cmd_id = None;
            gl_log!(
                "MZD_REBOOT_STOCK_ACK: id={id} status={:?} detail={}",
                ack.status,
                ack.detail
            );
            if let Some(msg) = reboot_stock_ack_error_notice(
                ack.status,
                &ack.detail,
                engine.system_lifecycle().live_usb_try,
            ) && !rev_hw
            {
                engine.set_status_notice_for(msg, 3.0);
            }
        }
    }

    pub(super) fn log_warnings_if_changed(&mut self, engine: &KodoEngine) {
        let warn_sig = (
            engine.frame().warnings.active_mask,
            matches!(
                engine.frame().confirm.active,
                Some(ConfirmKind::CriticalWarning { .. })
            ),
        );
        if warn_sig != self.last_warnings_log_sig {
            self.last_warnings_log_sig = warn_sig;
            gl_log!(
                "MZD_VEHICLE_WARNINGS: active={} mask=0x{:x} critical_modal={}",
                engine.frame().warnings.count(),
                warn_sig.0,
                warn_sig.1,
            );
        }
    }

    pub(super) fn handle_shutdown_quiesce(&mut self, storage: &mut GuestStorage) {
        self.mzd.handle_shutdown_quiesce(storage);
    }

    /// Borrow raw `MzdGuestClient` & `PendingHalAckTracker` for legacy helper functions tested
    /// directly in unit tests (`handle_hal_hello_guest_ready`, `maybe_sync_maint_cluster_plan`,
    /// `push_display_prefs_to_mzdd`).
    pub(super) fn parts_mut(&mut self) -> (&mut MzdGuestClient, &mut PendingHalAckTracker) {
        (&mut self.mzd, &mut self.ack_tracker)
    }
}
