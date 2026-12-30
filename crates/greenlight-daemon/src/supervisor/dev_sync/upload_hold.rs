// SPDX-License-Identifier: GPL-3.0-or-later
//! Manual parked `Upload Diagnostics Now` orchestration, Layer-1 `CmdPowerHold` /
//! `PowerPhase::PowerHold` post-drive upload state machine (with Reverse `InhibitedByReverse`
//! deferral), and async ACC-ON CarPlay AP recovery via [`Wlan0RadioState::RestoringAp`].

use super::env::{format_upload_age, push_upload_failed};
use super::radio_fsm::{
    AuxWlan1Job, InteractiveStaKind, PostDriveHoldState, StaLeaseCheck, Wlan0RadioState,
    check_interactive_sta_lease,
};
use super::sta_helpers::ApRestoreHandle;
use super::upload_worker::{
    UploadDisposition, UploadFinishReport, UploadJobSpec, UploadTrigger, UploadWorkerEvent,
    UploadWorkerHandle,
};
use super::{
    DevSyncController, DevSyncOutputs, DevSyncVehicleCtx, POWER_HOLD_DRAIN_TIMEOUT,
    VehicleInterlock,
};
use greenlight_kodo::state::{DevUploadState, DevUploadStatusUi, KodoInput, StackStr};
use greenlight_sync::select_sta_iface;
use mzd_protocol::{HalCommand, PowerPhase};
use std::sync::mpsc::TryRecvError;
use std::time::Instant;

enum ActiveUploadSlot {
    Wlan0Manual,
    Wlan0PowerHold,
    AuxWlan1Manual,
}

impl DevSyncController {
    fn active_upload(&self) -> Option<(ActiveUploadSlot, &UploadWorkerHandle)> {
        match (&self.wlan0, &self.aux_wlan1) {
            (Wlan0RadioState::StaManualUpload(up), _) => Some((ActiveUploadSlot::Wlan0Manual, up)),
            (Wlan0RadioState::StaPowerHoldUpload(up), _) => {
                Some((ActiveUploadSlot::Wlan0PowerHold, up))
            }
            (_, AuxWlan1Job::ManualUpload(up)) => Some((ActiveUploadSlot::AuxWlan1Manual, up)),
            _ => None,
        }
    }

    pub(super) fn start_manual_upload(
        &mut self,
        vctx: DevSyncVehicleCtx,
        out: &mut DevSyncOutputs,
    ) {
        let queued = self.queued_drives_count();
        if !vctx.is_parked_awake() {
            push_upload_failed(out, queued, "Shift to Park to upload diagnostics");
            return;
        }
        let ifaces = self.env.available_wlan_ifaces();
        let target_iface = select_sta_iface(&self.env.ap_iface, &ifaces, false);
        let on_wlan0 = target_iface == self.env.ap_iface;

        match check_interactive_sta_lease(
            &self.wlan0,
            &self.aux_wlan1,
            on_wlan0,
            InteractiveStaKind::ManualUpload,
        ) {
            StaLeaseCheck::Ready => {}
            StaLeaseCheck::AlreadyActive => return,
            StaLeaseCheck::Blocked(msg) => {
                push_upload_failed(out, queued, msg);
                return;
            }
        }

        if self.config.networks_for_on_demand().is_empty() {
            push_upload_failed(out, queued, "Set up Internet Wi-Fi first");
            return;
        }

        self.ensure_persisted_device_id(vctx);
        let pre_sta_qr_drain = if on_wlan0 {
            self.take_qr_handles_for_wlan0_sta(true, out)
        } else {
            Vec::new()
        };

        match UploadWorkerHandle::spawn(UploadJobSpec {
            trigger: UploadTrigger::ManualOnDemand,
            sta_iface: target_iface,
            env: self.env.clone(),
            config: self.config.clone(),
            live_usb: vctx.is_live_usb(),
            initial_ap_paused: false,
            pre_sta_qr_drain,
        }) {
            Ok(handle) => {
                if on_wlan0 {
                    self.wlan0 = Wlan0RadioState::StaManualUpload(handle);
                } else {
                    self.aux_wlan1 = AuxWlan1Job::ManualUpload(handle);
                }
                out.kodo_inputs
                    .push(KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
                        state: DevUploadState::Connecting,
                        queued_drives: queued,
                        last_upload_age: StackStr::new(),
                        detail: StackStr::new(),
                    }));
            }
            Err((e, leftover_qr)) => {
                self.draining_qr.extend(leftover_qr);
                gl_warn!("DEV_SYNC_UPLOAD_SPAWN_ERR: {e}");
                push_upload_failed(out, queued, "Unable to start upload");
            }
        }
    }

    pub(super) fn cancel_active_upload(&mut self, restore_ap: bool, out: &mut DevSyncOutputs) {
        if matches!(
            self.wlan0,
            Wlan0RadioState::StaManualUpload(_) | Wlan0RadioState::StaPowerHoldUpload(_)
        ) {
            let (up, was_manual) = match std::mem::replace(&mut self.wlan0, Wlan0RadioState::ApIdle)
            {
                Wlan0RadioState::StaManualUpload(up) => (up, true),
                Wlan0RadioState::StaPowerHoldUpload(up) => (up, false),
                other => {
                    self.wlan0 = other;
                    return;
                }
            };
            up.cancel(restore_ap);
            let (handle, ap_paused) = up.into_draining_parts();
            self.wlan0 = Wlan0RadioState::from_draining_worker(handle, Some(ap_paused), false);
            if was_manual {
                out.kodo_inputs
                    .push(KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
                        state: DevUploadState::Idle,
                        queued_drives: self.queued_drives_count(),
                        last_upload_age: StackStr::new(),
                        detail: StackStr::new(),
                    }));
            }
            return;
        }
        if matches!(self.aux_wlan1, AuxWlan1Job::ManualUpload(_))
            && let AuxWlan1Job::ManualUpload(up) =
                std::mem::replace(&mut self.aux_wlan1, AuxWlan1Job::Idle)
        {
            up.cancel(false);
            let (handle, _) = up.into_draining_parts();
            self.aux_wlan1 = AuxWlan1Job::from_draining(handle);
            out.kodo_inputs
                .push(KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
                    state: DevUploadState::Idle,
                    queued_drives: self.queued_drives_count(),
                    last_upload_age: StackStr::new(),
                    detail: StackStr::new(),
                }));
        }
    }

    pub(super) fn poll_upload(
        &mut self,
        vctx: DevSyncVehicleCtx,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) {
        let mut events = Vec::new();
        let mut finished_without_report = false;
        let slot = if let Some((slot, up)) = self.active_upload() {
            while let Ok(ev) = up.try_recv() {
                events.push(ev);
            }
            finished_without_report = up.is_finished();
            Some(slot)
        } else {
            None
        };
        let Some(slot) = slot else {
            return;
        };

        let is_manual = matches!(
            slot,
            ActiveUploadSlot::Wlan0Manual | ActiveUploadSlot::AuxWlan1Manual
        );
        let mut terminal: Option<UploadFinishReport> = None;
        for ev in events {
            match ev {
                UploadWorkerEvent::Connecting if is_manual => {
                    out.kodo_inputs
                        .push(KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
                            state: DevUploadState::Connecting,
                            queued_drives: self.queued_drives_count(),
                            last_upload_age: StackStr::new(),
                            detail: StackStr::new(),
                        }));
                }
                UploadWorkerEvent::Uploading if is_manual => {
                    out.kodo_inputs
                        .push(KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
                            state: DevUploadState::Uploading,
                            queued_drives: self.queued_drives_count(),
                            last_upload_age: StackStr::new(),
                            detail: StackStr::new(),
                        }));
                }
                UploadWorkerEvent::Finished(report) => {
                    terminal = Some(report);
                }
                UploadWorkerEvent::Connecting | UploadWorkerEvent::Uploading => {}
            }
        }

        if terminal.is_none() && !finished_without_report {
            return;
        }

        let (up, was_wlan0, was_hold) = match slot {
            ActiveUploadSlot::Wlan0Manual => {
                match std::mem::replace(&mut self.wlan0, Wlan0RadioState::ApIdle) {
                    Wlan0RadioState::StaManualUpload(up) => (up, true, false),
                    other => {
                        self.wlan0 = other;
                        return;
                    }
                }
            }
            ActiveUploadSlot::Wlan0PowerHold => {
                match std::mem::replace(&mut self.wlan0, Wlan0RadioState::ApIdle) {
                    Wlan0RadioState::StaPowerHoldUpload(up) => (up, true, true),
                    other => {
                        self.wlan0 = other;
                        return;
                    }
                }
            }
            ActiveUploadSlot::AuxWlan1Manual => {
                match std::mem::replace(&mut self.aux_wlan1, AuxWlan1Job::Idle) {
                    AuxWlan1Job::ManualUpload(up) => (up, false, false),
                    other => {
                        self.aux_wlan1 = other;
                        return;
                    }
                }
            }
        };

        if let Some(report) = terminal {
            up.join_blocking();
            self.apply_upload_finish(report, was_wlan0, vctx, now, out);
        } else if let Some(report) = up.join_and_drain_final() {
            self.apply_upload_finish(report, was_wlan0, vctx, now, out);
        } else {
            // Abnormal worker exit without a final report: conservatively treat `wlan0` as
            // needing AP restore on wake and release any active PowerHold or manual UI spinner.
            if was_wlan0 {
                self.wlan0 = Wlan0RadioState::PausedForSleep;
            }
            if was_hold {
                if self.hold_state == PostDriveHoldState::Active {
                    self.release_power_hold(vctx, out);
                }
            } else {
                push_upload_failed(
                    out,
                    self.queued_drives_count(),
                    "Diagnostics upload stopped unexpectedly",
                );
            }
        }
    }

    fn apply_upload_finish(
        &mut self,
        report: UploadFinishReport,
        was_wlan0: bool,
        vctx: DevSyncVehicleCtx,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) {
        gl_log!(
            "DEV_SYNC_UPLOAD_DONE: trigger={:?} disp={:?} flushed={} rem={} ap_paused={} err={:?}",
            report.trigger,
            report.disposition,
            report.queued_flushed,
            report.remaining_queued,
            report.ap_left_paused,
            report.error
        );
        if was_wlan0 && report.ap_left_paused {
            self.wlan0 = Wlan0RadioState::PausedForSleep;
        }
        if report.disposition == UploadDisposition::Uploaded {
            self.last_upload_at = Some(now);
        }
        if report.trigger == UploadTrigger::PostDrivePowerHold {
            if self.hold_state == PostDriveHoldState::Active {
                self.release_power_hold(vctx, out);
            }
            out.kodo_inputs
                .push(KodoInput::DevSyncConfigSnapshot(self.config_snapshot()));
            return;
        }
        match report.disposition {
            UploadDisposition::Cancelled => {
                out.kodo_inputs
                    .push(KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
                        state: DevUploadState::Idle,
                        queued_drives: report.remaining_queued,
                        last_upload_age: StackStr::new(),
                        detail: StackStr::new(),
                    }));
            }
            UploadDisposition::Uploaded => {
                let age = format_upload_age(self.last_upload_at, now);
                out.kodo_inputs
                    .push(KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
                        state: DevUploadState::Uploaded,
                        queued_drives: report.remaining_queued,
                        last_upload_age: StackStr::from_str_trunc(&age),
                        detail: StackStr::from_str_trunc(&report.detail),
                    }));
            }
            UploadDisposition::QueuedOffline | UploadDisposition::Failed => {
                let err = report
                    .error
                    .unwrap_or_else(|| "Diagnostics upload failed".to_string());
                push_upload_failed(out, report.remaining_queued, &err);
            }
        }
    }

    pub(super) fn poll_wlan0_ap_restore(&mut self) {
        let ready = if let Wlan0RadioState::RestoringAp(ref handle) = self.wlan0 {
            match handle.try_recv() {
                Ok(res) => Some(Some(res)),
                Err(TryRecvError::Disconnected) => Some(None),
                Err(TryRecvError::Empty) if handle.is_finished() => Some(None),
                Err(TryRecvError::Empty) => None,
            }
        } else {
            None
        };
        if let Some(first_res) = ready
            && let Wlan0RadioState::RestoringAp(handle) =
                std::mem::replace(&mut self.wlan0, Wlan0RadioState::ApIdle)
        {
            let late_res = handle.join_and_recv();
            match first_res.or(late_res) {
                Some(Ok(())) => {
                    gl_log!("DEV_SYNC_WAKE_AP_RESTORED: iface={}", self.env.ap_iface);
                }
                Some(Err(e)) => {
                    gl_warn!("DEV_SYNC_WAKE_AP_RESTORE_ERR: {e}");
                }
                None => {}
            }
        }
    }

    pub(super) fn step_power_hold(
        &mut self,
        vctx: DevSyncVehicleCtx,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) {
        match vctx.power_phase {
            PowerPhase::PowerHold => self.handle_power_hold_phase(vctx, now, out),
            PowerPhase::Running => {
                if matches!(self.wlan0, Wlan0RadioState::StaPowerHoldUpload(_)) {
                    gl_log!("DEV_SYNC_POWER_HOLD_CANCEL_ACC_ON: restoring CarPlay AP");
                    self.cancel_active_upload(true, out);
                }
                if self.hold_state != PostDriveHoldState::Idle {
                    self.hold_state = PostDriveHoldState::Idle;
                    self.last_sent_power_hold = None;
                }
                if matches!(self.wlan0, Wlan0RadioState::PausedForSleep) {
                    self.spawn_wlan0_ap_restore();
                }
                self.sync_power_hold_arming(vctx.hal_connected, vctx.is_reverse(), out);
            }
            PowerPhase::PreWake | PowerPhase::AccOffDebounce => {
                if self.hold_state == PostDriveHoldState::Idle {
                    self.sync_power_hold_arming(vctx.hal_connected, vctx.is_reverse(), out);
                }
            }
            PowerPhase::Quiescing | PowerPhase::PoweringDown => {
                self.preempt_radios_for_sleep(out);
                if matches!(
                    self.hold_state,
                    PostDriveHoldState::Active | PostDriveHoldState::WaitingDrain { .. }
                ) {
                    self.hold_state = PostDriveHoldState::ReleasedAwaitingShutdown;
                } else if self.hold_state == PostDriveHoldState::PendingReleaseAfterReverse
                    && !vctx.is_reverse()
                {
                    self.release_power_hold(vctx, out);
                }
            }
        }
    }

    fn spawn_wlan0_ap_restore(&mut self) {
        match ApRestoreHandle::spawn(self.env.clone()) {
            Ok(h) => {
                gl_log!(
                    "DEV_SYNC_WAKE_AP_RESTORE_START: iface={}",
                    self.env.ap_iface
                );
                self.wlan0 = Wlan0RadioState::RestoringAp(h);
            }
            Err(e) => {
                gl_warn!("DEV_SYNC_WAKE_AP_RESTORE_SPAWN_ERR: {e}");
                self.wlan0 = Wlan0RadioState::ApIdle;
            }
        }
    }

    fn is_ready_for_power_hold_launch(&self) -> bool {
        self.wlan0.is_ready_for_power_hold()
            && matches!(self.aux_wlan1, AuxWlan1Job::Idle)
            && self.draining_qr.is_empty()
    }

    fn handle_power_hold_phase(
        &mut self,
        vctx: DevSyncVehicleCtx,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) {
        match self.hold_state {
            PostDriveHoldState::Idle => {
                if vctx.interlock == VehicleInterlock::Reverse || !self.is_power_hold_eligible() {
                    self.release_power_hold(vctx, out);
                    return;
                }
                self.preempt_radios_for_sleep(out);
                self.reap_draining();
                if self.is_ready_for_power_hold_launch() {
                    self.launch_power_hold_upload(vctx, out);
                } else {
                    // Non-blocking drain: yield back to the 60 Hz loop so FMVSS-111 Reverse /
                    // ACC-ON wake never stalls while Companion `scan0`, Live SSH, or a prior
                    // upload finishes teardown.
                    self.hold_state = PostDriveHoldState::WaitingDrain { started_at: now };
                    gl_log!("DEV_SYNC_POWER_HOLD_WAIT_DRAIN");
                }
            }
            PostDriveHoldState::WaitingDrain { started_at } => {
                if vctx.interlock == VehicleInterlock::Reverse || !self.is_power_hold_eligible() {
                    self.release_power_hold(vctx, out);
                    return;
                }
                if self.is_ready_for_power_hold_launch() {
                    self.launch_power_hold_upload(vctx, out);
                    return;
                }
                if now.saturating_duration_since(started_at) >= POWER_HOLD_DRAIN_TIMEOUT {
                    gl_warn!("DEV_SYNC_POWER_HOLD_SKIP: prior STA teardown timed out");
                    self.release_power_hold(vctx, out);
                }
            }
            PostDriveHoldState::Active => {
                if vctx.interlock == VehicleInterlock::Reverse {
                    gl_log!("DEV_SYNC_POWER_HOLD_CANCEL_REVERSE");
                    // ACC is OFF during PowerHold: tear down for sleep (not hostapd restart) and
                    // defer CmdPowerHold(false) until Reverse clears to avoid InhibitedByReverse.
                    self.cancel_active_upload(false, out);
                    self.release_power_hold(vctx, out);
                }
            }
            PostDriveHoldState::PendingReleaseAfterReverse => {
                if !vctx.is_reverse() {
                    self.release_power_hold(vctx, out);
                }
            }
            PostDriveHoldState::ReleasedAwaitingShutdown => {}
        }
    }

    fn launch_power_hold_upload(&mut self, vctx: DevSyncVehicleCtx, out: &mut DevSyncOutputs) {
        self.ensure_persisted_device_id(vctx);
        out.disconnect_carplay = true;
        // ACC-OFF PowerHold ALWAYS uses internal `ap_iface` (`wlan0`) because USB hub cuts at 0.41 s.
        let sta_iface = self.env.ap_iface.clone();
        let initial_ap_paused = matches!(self.wlan0, Wlan0RadioState::PausedForSleep);
        match UploadWorkerHandle::spawn(UploadJobSpec {
            trigger: UploadTrigger::PostDrivePowerHold,
            sta_iface,
            env: self.env.clone(),
            config: self.config.clone(),
            live_usb: vctx.is_live_usb(),
            initial_ap_paused,
            pre_sta_qr_drain: Vec::new(),
        }) {
            Ok(handle) => {
                gl_log!("DEV_SYNC_POWER_HOLD_UPLOAD_START");
                self.wlan0 = Wlan0RadioState::StaPowerHoldUpload(handle);
                self.hold_state = PostDriveHoldState::Active;
            }
            Err((e, leftover_qr)) => {
                self.draining_qr.extend(leftover_qr);
                gl_warn!("DEV_SYNC_POWER_HOLD_SPAWN_ERR: {e}");
                self.release_power_hold(vctx, out);
            }
        }
    }

    pub(super) fn release_power_hold(&mut self, vctx: DevSyncVehicleCtx, out: &mut DevSyncOutputs) {
        if vctx.is_reverse() {
            // Layer-1 `mzdd` rejects `CmdPowerHold(false)` with `InhibitedByReverse` without
            // clearing `client_hold_requested`; defer release cleanly until Reverse disengages.
            if self.hold_state != PostDriveHoldState::PendingReleaseAfterReverse {
                self.hold_state = PostDriveHoldState::PendingReleaseAfterReverse;
                gl_log!("DEV_SYNC_POWER_HOLD_RELEASE_DEFERRED_REVERSE");
            }
            return;
        }
        self.hold_state = PostDriveHoldState::ReleasedAwaitingShutdown;
        if vctx.hal_connected {
            self.last_sent_power_hold = Some(false);
            out.hal_cmds.push(HalCommand::PowerHold { hold: false });
            gl_log!("DEV_SYNC_POWER_HOLD_RELEASED");
        } else {
            self.last_sent_power_hold = None;
        }
    }

    /// True when Layer-1 `CmdPowerHold(true)` should be pre-armed so ACC-OFF transitions through
    /// `PowerPhase::PowerHold` for bounded post-drive diagnostics sync.
    pub(super) fn is_power_hold_eligible(&self) -> bool {
        self.config.share_diagnostics && !self.config.networks_for_park_auto().is_empty()
    }

    /// Emit initial `CmdPowerHold { hold: true }` on cold boot (only when eligible) and record
    /// `last_sent_power_hold` so Tick 1 sends zero redundant HAL frames.
    pub(in crate::supervisor) fn take_initial_power_hold_cmd(&mut self) -> Option<HalCommand> {
        let desired = self.is_power_hold_eligible();
        self.last_sent_power_hold = Some(desired);
        desired.then_some(HalCommand::PowerHold { hold: true })
    }

    pub(super) fn sync_power_hold_arming(
        &mut self,
        hal_connected: bool,
        reverse_active: bool,
        out: &mut DevSyncOutputs,
    ) {
        if !hal_connected {
            return;
        }
        let desired = self.is_power_hold_eligible();
        if !desired && reverse_active {
            // Avoid Layer-1 `AckStatus::InhibitedByReverse`; disarm cleanly once Reverse clears.
            return;
        }
        if self.last_sent_power_hold != Some(desired) {
            self.last_sent_power_hold = Some(desired);
            out.hal_cmds.push(HalCommand::PowerHold { hold: desired });
            gl_log!("DEV_SYNC_POWER_HOLD_ARM: hold={desired}");
        }
    }
}
