// SPDX-License-Identifier: GPL-3.0-or-later
//! Manual parked `Upload Diagnostics Now` orchestration and Layer-1 `CmdPowerHold` /
//! `PowerPhase::PowerHold` post-drive upload state machine.

use super::env::format_upload_age;
use super::upload_worker::{
    UploadFinishReport, UploadJobSpec, UploadTrigger, UploadWorkerEvent, UploadWorkerHandle,
};
use super::{
    DevSyncController, DevSyncOutputs, DevSyncVehicleCtx, HOLD_DRAIN_WAIT_BUDGET,
    PostDriveHoldState, VehicleInterlock, push_upload_failed,
};
use greenlight_kodo::state::{DevUploadState, DevUploadStatusUi, KodoInput, StackStr};
use greenlight_sync::select_sta_iface;
use mzd_protocol::{HalCommand, PowerPhase};
use std::time::Instant;

impl DevSyncController {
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
        if self.upload.is_some() {
            return;
        }
        if self.live_ssh.is_some() {
            push_upload_failed(out, queued, "Disable Live SSH before uploading");
            return;
        }
        if !self.draining_threads.is_empty() {
            push_upload_failed(out, queued, "Wi-Fi restoring, try again");
            return;
        }
        if self.config.networks_for_on_demand().is_empty() {
            push_upload_failed(out, queued, "Set up Internet Wi-Fi first");
            return;
        }

        self.ensure_persisted_device_id(vctx);
        let ifaces = self.env.available_wlan_ifaces();
        let target_iface = select_sta_iface(&self.env.ap_iface, &ifaces, false);
        if target_iface == self.env.ap_iface && self.qr_setup.is_some() {
            self.stop_qr_setup(true, out);
        }

        match UploadWorkerHandle::spawn(UploadJobSpec {
            trigger: UploadTrigger::ManualOnDemand,
            env: self.env.clone(),
            config: self.config.clone(),
            live_usb: vctx.is_live_usb(),
        }) {
            Ok(handle) => {
                self.upload = Some(handle);
                out.kodo_inputs
                    .push(KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
                        state: DevUploadState::Connecting,
                        queued_drives: queued,
                        last_upload_age: StackStr::new(),
                        detail: StackStr::new(),
                    }));
            }
            Err(e) => {
                gl_warn!("DEV_SYNC_UPLOAD_SPAWN_ERR: {e}");
                push_upload_failed(out, queued, "Unable to start upload");
            }
        }
    }

    pub(super) fn cancel_active_upload(&mut self, restore_ap: bool, out: &mut DevSyncOutputs) {
        if let Some(up) = self.upload.take() {
            let was_manual = up.trigger() == UploadTrigger::ManualOnDemand;
            up.cancel(restore_ap);
            if let Some(h) = up.into_join_handle() {
                self.draining_threads.push(h);
            }
            if was_manual {
                out.kodo_inputs
                    .push(KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
                        state: DevUploadState::Idle,
                        queued_drives: self.queued_drives_count(),
                        last_upload_age: StackStr::new(),
                        detail: StackStr::new(),
                    }));
            }
        }
    }

    pub(super) fn poll_upload(&mut self, now: Instant, out: &mut DevSyncOutputs) {
        let mut events = Vec::new();
        let mut finished_without_report = false;
        if let Some(ref up) = self.upload {
            while let Ok(ev) = up.try_recv() {
                events.push(ev);
            }
            finished_without_report = up.is_finished();
        }

        let is_manual = self
            .upload
            .as_ref()
            .is_some_and(|u| u.trigger() == UploadTrigger::ManualOnDemand);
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

        if let Some(report) = terminal {
            if let Some(up) = self.upload.take() {
                up.join_blocking();
            }
            self.apply_upload_finish(report, now, out);
        } else if finished_without_report && let Some(up) = self.upload.take() {
            let was_hold = up.trigger() == UploadTrigger::PostDrivePowerHold;
            up.join_blocking();
            if was_hold && self.hold_state == PostDriveHoldState::Active {
                self.release_power_hold(out);
            }
        }
    }

    fn apply_upload_finish(
        &mut self,
        report: UploadFinishReport,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) {
        gl_log!(
            "DEV_SYNC_UPLOAD_DONE: trigger={:?} uploaded={} queued_offline={} flushed={} rem={} cancelled={} err={:?}",
            report.trigger,
            report.live_uploaded,
            report.queued_offline,
            report.queued_flushed,
            report.remaining_queued,
            report.cancelled,
            report.error
        );
        if report.live_uploaded {
            self.last_upload_at = Some(now);
        }
        if report.trigger == UploadTrigger::PostDrivePowerHold {
            if self.hold_state == PostDriveHoldState::Active {
                self.release_power_hold(out);
            }
            out.kodo_inputs
                .push(KodoInput::DevSyncConfigSnapshot(self.config_snapshot()));
            return;
        }
        if report.cancelled {
            out.kodo_inputs
                .push(KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
                    state: DevUploadState::Idle,
                    queued_drives: report.remaining_queued,
                    last_upload_age: StackStr::new(),
                    detail: StackStr::new(),
                }));
            return;
        }
        if report.live_uploaded {
            let age = format_upload_age(self.last_upload_at, now);
            out.kodo_inputs
                .push(KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
                    state: DevUploadState::Uploaded,
                    queued_drives: report.remaining_queued,
                    last_upload_age: StackStr::from_str_trunc(&age),
                    detail: StackStr::from_str_trunc(&report.detail),
                }));
        } else {
            let err = report
                .error
                .unwrap_or_else(|| "Diagnostics upload failed".to_string());
            push_upload_failed(out, report.remaining_queued, &err);
        }
    }

    pub(super) fn step_power_hold(&mut self, vctx: DevSyncVehicleCtx, out: &mut DevSyncOutputs) {
        match vctx.power_phase {
            PowerPhase::PowerHold => self.handle_power_hold_phase(vctx, out),
            PowerPhase::Running => {
                if self.hold_state == PostDriveHoldState::Active {
                    gl_log!("DEV_SYNC_POWER_HOLD_CANCEL_ACC_ON: restoring CarPlay AP");
                    self.cancel_active_upload(true, out);
                }
                if self.hold_state != PostDriveHoldState::Idle {
                    self.hold_state = PostDriveHoldState::Idle;
                    self.last_sent_power_hold = None;
                }
                self.sync_power_hold_arming(vctx.hal_connected, out);
            }
            PowerPhase::PreWake | PowerPhase::AccOffDebounce => {
                if self.hold_state == PostDriveHoldState::Idle {
                    self.sync_power_hold_arming(vctx.hal_connected, out);
                }
            }
            PowerPhase::Quiescing | PowerPhase::PoweringDown => {
                if self.hold_state == PostDriveHoldState::Active {
                    self.cancel_active_upload(false, out);
                    self.hold_state = PostDriveHoldState::ReleasedAwaitingShutdown;
                }
            }
        }
    }

    fn handle_power_hold_phase(&mut self, vctx: DevSyncVehicleCtx, out: &mut DevSyncOutputs) {
        match self.hold_state {
            PostDriveHoldState::Idle => {
                if vctx.interlock == VehicleInterlock::Reverse || !self.is_power_hold_eligible() {
                    self.release_power_hold(out);
                    return;
                }
                self.stop_qr_setup(true, out);
                self.stop_live_ssh_async(out);
                if self.upload.is_some() {
                    self.cancel_active_upload(false, out);
                }
                self.wait_draining_bounded(HOLD_DRAIN_WAIT_BUDGET);
                if !self.draining_threads.is_empty() {
                    gl_warn!("DEV_SYNC_POWER_HOLD_SKIP: prior STA teardown still active");
                    self.release_power_hold(out);
                    return;
                }

                self.ensure_persisted_device_id(vctx);
                out.disconnect_carplay = true;
                match UploadWorkerHandle::spawn(UploadJobSpec {
                    trigger: UploadTrigger::PostDrivePowerHold,
                    env: self.env.clone(),
                    config: self.config.clone(),
                    live_usb: vctx.is_live_usb(),
                }) {
                    Ok(handle) => {
                        gl_log!("DEV_SYNC_POWER_HOLD_UPLOAD_START");
                        self.upload = Some(handle);
                        self.hold_state = PostDriveHoldState::Active;
                    }
                    Err(e) => {
                        gl_warn!("DEV_SYNC_POWER_HOLD_SPAWN_ERR: {e}");
                        self.release_power_hold(out);
                    }
                }
            }
            PostDriveHoldState::Active => {
                if vctx.interlock == VehicleInterlock::Reverse {
                    gl_log!("DEV_SYNC_POWER_HOLD_CANCEL_REVERSE");
                    self.cancel_active_upload(true, out);
                    self.release_power_hold(out);
                }
            }
            PostDriveHoldState::ReleasedAwaitingShutdown => {}
        }
    }

    pub(super) fn release_power_hold(&mut self, out: &mut DevSyncOutputs) {
        self.hold_state = PostDriveHoldState::ReleasedAwaitingShutdown;
        self.last_sent_power_hold = Some(false);
        out.hal_cmds.push(HalCommand::PowerHold { hold: false });
        gl_log!("DEV_SYNC_POWER_HOLD_RELEASED");
    }
}
