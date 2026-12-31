// SPDX-License-Identifier: GPL-3.0-or-later
//! Parked Quiet Kodo Companion QR server lifecycle (`StartDevWifiSetup`, `StopDevWifiSetup`,
//! `CompanionEvent` dispatch, and legacy `POST /save` handling) owned exclusively by
//! [`Wlan0RadioState::ApCompanion`].

use super::env::{
    format_host_port, format_upload_age, push_qr_failed, read_live_ap_ssid, short_err,
};
use super::radio_fsm::{PostDriveHoldState, QrSetupTrack, Wlan0RadioState};
use super::{DevSyncController, DevSyncOutputs, DevSyncVehicleCtx};
use greenlight_kodo::state::{
    DevQrPhase, DevUploadState, DevUploadStatusUi, DevWifiSetupUi, KodoInput, StackStr,
};
use greenlight_sync::{
    ApplyStagedUpdateError, ApplyStagedUpdateFn, CompanionEvent, CompanionStatusSnapshot,
    SetupServerConfig, SetupServerHandle, StagedBundleReceipt, UpdateInstallGateFn,
    format_companion_sync_age, select_sta_iface,
};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const APPLY_STAGED_REPLY_POLL: Duration = Duration::from_millis(25);
/// Strictly exceeds Layer-1 `mzdd`'s worst-case `mzb1 read` (5 s) + `verify-bundle` (20 s) +
/// `syncfs` / `mzb1 set-next-action` / `flush_hw_prefs_blocking` commit budget.
const APPLY_STAGED_REPLY_TIMEOUT: Duration = Duration::from_secs(40);

/// Synchronous oneshot reply channel returning Layer-1 verification outcome to Companion HTTP.
pub(in crate::supervisor) type ApplyStagedReplyTx =
    mpsc::SyncSender<Result<(), ApplyStagedUpdateError>>;

/// Pending staged-update apply handoff from Companion HTTP to `SupervisorCtx` / `HalBridge`.
/// Fails closed on [`Drop`] if unresolved so Companion HTTP never stalls until timeout.
pub(in crate::supervisor) struct ApplyStagedUpdateRequest {
    reply_tx: Option<ApplyStagedReplyTx>,
}

impl fmt::Debug for ApplyStagedUpdateRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApplyStagedUpdateRequest")
            .field("has_reply_tx", &self.reply_tx.is_some())
            .finish()
    }
}

impl ApplyStagedUpdateRequest {
    pub(in crate::supervisor) fn new(reply_tx: Option<ApplyStagedReplyTx>) -> Self {
        Self { reply_tx }
    }

    pub(in crate::supervisor) fn resolve(mut self, result: Result<(), ApplyStagedUpdateError>) {
        if let Some(tx) = self.reply_tx.take() {
            let _ = tx.try_send(result);
        }
    }
}

impl Drop for ApplyStagedUpdateRequest {
    fn drop(&mut self) {
        if let Some(tx) = self.reply_tx.take() {
            let _ = tx.try_send(Err(ApplyStagedUpdateError::Unavailable(
                "System update request was cancelled before Layer-1 confirmed.".to_string(),
            )));
        }
    }
}

impl DevSyncController {
    pub(super) fn start_qr_setup(
        &mut self,
        vctx: DevSyncVehicleCtx,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) {
        let ap_ssid = read_live_ap_ssid(&self.env.hostapd_conf_path);
        if !vctx.is_parked_awake() {
            push_qr_failed(out, &ap_ssid, "Shift to Park to set up Internet Wi-Fi");
            return;
        }
        let ssh_configured = self.effective_trusted_ssh_count(vctx) > 0;
        match &mut self.wlan0 {
            Wlan0RadioState::ApIdle => {}
            Wlan0RadioState::ApCompanion(old) => {
                if !old.handle.is_finished() {
                    if old.deferred_stop {
                        old.deferred_stop = false;
                        let url = old.handle.setup_url();
                        out.kodo_inputs
                            .push(KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
                                phase: DevQrPhase::Waiting,
                                ap_ssid: StackStr::from_str_trunc(&old.ap_ssid),
                                url: StackStr::from_str_trunc(&url),
                                host_port: StackStr::from_str_trunc(&old.host_port),
                                saved_ssid: StackStr::new(),
                                ssh_configured,
                                error: StackStr::new(),
                            }));
                    }
                    return;
                }
                if let Wlan0RadioState::ApCompanion(done) =
                    std::mem::replace(&mut self.wlan0, Wlan0RadioState::ApIdle)
                {
                    done.handle.shutdown();
                }
            }
            Wlan0RadioState::StaPowerHoldUpload(_) => {
                push_qr_failed(out, &ap_ssid, "Diagnostics upload in progress");
                return;
            }
            Wlan0RadioState::StaLiveSsh(_) => {
                push_qr_failed(out, &ap_ssid, "Disable Live SSH first");
                return;
            }
            Wlan0RadioState::Draining(_)
            | Wlan0RadioState::PausedForSleep
            | Wlan0RadioState::RestoringAp(_) => {
                push_qr_failed(out, &ap_ssid, "Wi-Fi restoring, try again");
                return;
            }
        }
        if !self.draining_qr.is_empty() {
            push_qr_failed(out, &ap_ssid, "Previous setup closing, try again");
            return;
        }

        let ifaces = self.env.available_wlan_ifaces();
        let has_dedicated_sta_wifi =
            select_sta_iface(&self.env.ap_iface, &ifaces, false) != self.env.ap_iface;
        let (queued_count, queued_bytes) = self.queued_stats();
        let last_sync = self
            .last_upload_at
            .map(|t| format_companion_sync_age(now.saturating_duration_since(t)))
            .unwrap_or_else(|| "Never".to_string());
        let hal_live = Arc::new(AtomicBool::new(vctx.hal_connected));
        let qr_cancel = Arc::new(AtomicBool::new(false));
        let apply_in_flight = Arc::new(AtomicBool::new(false));
        let (apply_tx, apply_rx) = mpsc::channel::<ApplyStagedReplyTx>();
        let (can_install_update, install_update_reason) = self.update_install_policy(vctx);
        let update_install_gate: Option<UpdateInstallGateFn> = if can_install_update {
            let hal_flag = Arc::clone(&hal_live);
            Some(Arc::new(move || {
                if hal_flag.load(Ordering::Acquire) {
                    Ok(())
                } else {
                    Err("Mazda HAL is offline; cannot install system update.".to_string())
                }
            }))
        } else {
            None
        };
        let on_apply_staged_update: Option<ApplyStagedUpdateFn> = if can_install_update {
            Some(build_synchronous_apply_trigger(
                Arc::clone(&hal_live),
                Arc::clone(&qr_cancel),
                Arc::clone(&apply_in_flight),
                apply_tx,
            ))
        } else {
            None
        };
        let srv_cfg = SetupServerConfig {
            bind_addr: self.env.setup_bind_addr,
            timeout: None,
            initial_config: self.config.clone(),
            state_dir: (!vctx.is_live_usb()).then(|| self.state_dir.clone()),
            mzd_persist_dir: Some(self.env.mzd_persist_dir.clone()),
            log_sources: self.env.log_sources_override.clone(),
            status: CompanionStatusSnapshot {
                queued_logs_count: queued_count,
                queued_logs_bytes: queued_bytes,
                last_sync_label: last_sync,
                os_version: self.env.os_version.clone(),
                vip_link_label: if vctx.hal_connected {
                    "Online".to_string()
                } else {
                    "Offline".to_string()
                },
                has_dedicated_sta_wifi,
                can_install_update,
                install_update_reason,
            },
            update_install_gate,
            on_apply_staged_update,
            min_update_free_bytes: None,
            upload_url_policy: self.env.upload_url_policy,
        };

        match SetupServerHandle::start(srv_cfg, Some(qr_cancel)) {
            Ok(handle) => {
                let url = handle.setup_url();
                let mdns_active = handle.mdns_active();
                let host_port = format_host_port(handle.bind_addr(), mdns_active);
                gl_log!(
                    "DEV_SYNC_QR_STARTED: bind={} mdns={mdns_active} ap_ssid={ap_ssid}",
                    handle.bind_addr()
                );
                out.kodo_inputs
                    .push(KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
                        phase: DevQrPhase::Waiting,
                        ap_ssid: StackStr::from_str_trunc(&ap_ssid),
                        url: StackStr::from_str_trunc(&url),
                        host_port: StackStr::from_str_trunc(&host_port),
                        saved_ssid: StackStr::new(),
                        ssh_configured: self.effective_trusted_ssh_count(vctx) > 0,
                        error: StackStr::new(),
                    }));
                self.wlan0 = Wlan0RadioState::ApCompanion(QrSetupTrack {
                    handle,
                    host_port,
                    ap_ssid,
                    hal_live,
                    apply_in_flight,
                    deferred_stop: false,
                    apply_staged_rx: apply_rx,
                });
            }
            Err(e) => {
                gl_warn!("DEV_SYNC_QR_START_ERR: {e}");
                push_qr_failed(out, &ap_ssid, &short_err(&e.to_string()));
            }
        }
    }

    /// Cancel any active `ApCompanion` server non-blockingly and collect it together with any
    /// already-draining Companion handles so a preempting `wlan0` STA worker thread joins them
    /// cleanly strictly before touching `iw` or `mzd-wifi-ap`, without blocking the 60 Hz loop.
    pub(super) fn take_qr_handles_for_wlan0_sta(
        &mut self,
        notify_kodo: bool,
        out: &mut DevSyncOutputs,
    ) -> Vec<SetupServerHandle> {
        let mut handles = std::mem::take(&mut self.draining_qr);
        if matches!(self.wlan0, Wlan0RadioState::ApCompanion(_))
            && let Wlan0RadioState::ApCompanion(qr) =
                std::mem::replace(&mut self.wlan0, Wlan0RadioState::ApIdle)
        {
            qr.handle.cancel();
            gl_log!("DEV_SYNC_QR_STOP_REQUESTED");
            if notify_kodo {
                out.kodo_inputs
                    .push(KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
                        phase: DevQrPhase::Inactive,
                        ap_ssid: StackStr::from_str_trunc(&qr.ap_ssid),
                        ..DevWifiSetupUi::default()
                    }));
            }
            handles.push(qr.handle);
        }
        handles
    }

    /// Handle parked dash dismissal (`StopDevWifiSetup`). If Layer-1 `ApplyStaged` verification is
    /// already in flight while parked and awake, defer Companion teardown until `HalAck` resolves
    /// (or a real safety interlock / shutdown interrupts immediately) so the phone never sees a
    /// false `409 cancelled` error while `mzdd` continues verifying and rebooting.
    pub(super) fn stop_qr_setup_from_ui(
        &mut self,
        vctx: DevSyncVehicleCtx,
        out: &mut DevSyncOutputs,
    ) {
        if vctx.is_parked_awake()
            && let Wlan0RadioState::ApCompanion(ref mut qr) = self.wlan0
            && qr.apply_in_flight.load(Ordering::Acquire)
        {
            qr.deferred_stop = true;
            gl_log!("DEV_SYNC_QR_STOP_DEFERRED_FOR_APPLY_STAGED");
            return;
        }
        self.stop_qr_setup(false, out);
    }

    pub(super) fn stop_qr_setup(&mut self, notify_kodo: bool, out: &mut DevSyncOutputs) {
        if !matches!(self.wlan0, Wlan0RadioState::ApCompanion(_)) {
            return;
        }
        if let Wlan0RadioState::ApCompanion(qr) =
            std::mem::replace(&mut self.wlan0, Wlan0RadioState::ApIdle)
        {
            // Non-blocking cancel: move into `draining_qr` so an active `/api/logs/latest` or
            // slow HTTP write never stalls the 60 Hz FMVSS-111 loop.
            qr.handle.cancel();
            self.draining_qr.push(qr.handle);
            gl_log!("DEV_SYNC_QR_STOP_REQUESTED");
            if notify_kodo {
                out.kodo_inputs
                    .push(KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
                        phase: DevQrPhase::Inactive,
                        ap_ssid: StackStr::from_str_trunc(&qr.ap_ssid),
                        ..DevWifiSetupUi::default()
                    }));
            }
        }
    }

    pub(super) fn notify_qr_hal_disconnected(&self) {
        if let Wlan0RadioState::ApCompanion(ref qr) = self.wlan0 {
            qr.hal_live.store(false, Ordering::Release);
        }
    }

    pub(super) fn poll_qr_setup(
        &mut self,
        vctx: DevSyncVehicleCtx,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) {
        let mut events = Vec::new();
        let mut apply_replies = Vec::new();
        let mut legacy_saved = None;
        let mut finished = false;
        let mut deferred_stop_ready = false;
        let mut meta = None;

        if let Wlan0RadioState::ApCompanion(ref qr) = self.wlan0 {
            qr.hal_live.store(vctx.hal_connected, Ordering::Release);
            while let Ok(ev) = qr.handle.try_recv_event() {
                events.push(ev);
            }
            while let Ok(reply_tx) = qr.apply_staged_rx.try_recv() {
                apply_replies.push(reply_tx);
            }
            match qr.handle.try_recv_config() {
                Ok(cfg) => legacy_saved = Some(cfg),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => {}
            }
            finished = qr.handle.is_finished();
            deferred_stop_ready = qr.deferred_stop && !qr.apply_in_flight.load(Ordering::Acquire);
            meta = Some((qr.ap_ssid.clone(), qr.host_port.clone()));
        }

        for ev in events {
            match ev {
                CompanionEvent::ClientConnected => {
                    if let Some((ref ap_ssid, ref host_port)) = meta {
                        out.kodo_inputs
                            .push(KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
                                phase: DevQrPhase::PageOpened,
                                ap_ssid: StackStr::from_str_trunc(ap_ssid),
                                url: StackStr::new(),
                                host_port: StackStr::from_str_trunc(host_port),
                                saved_ssid: StackStr::new(),
                                ssh_configured: self.effective_trusted_ssh_count(vctx) > 0,
                                error: StackStr::new(),
                            }));
                    }
                }
                CompanionEvent::ConfigUpdated(new_cfg) => {
                    // Merge strictly Companion-owned Wi-Fi/settings fields so concurrent ADB SSH
                    // approvals or Developer Mode toggles in RAM are never clobbered.
                    self.config.auto_upload_on_park = new_cfg.auto_upload_on_park;
                    self.config.auto_download_updates = new_cfg.auto_download_updates;
                    self.config.share_diagnostics = new_cfg.share_diagnostics;
                    self.config.upload_privacy_mode = new_cfg.upload_privacy_mode;
                    self.config.device_id = new_cfg.device_id.clone();
                    self.config.saved_networks = new_cfg.saved_networks.clone();
                    self.config.wifi_ssid = new_cfg.wifi_ssid.clone();
                    self.config.wifi_psk = new_cfg.wifi_psk.clone();
                    self.config.upload_url = new_cfg.upload_url.clone();
                    self.config.upload_bearer_token = new_cfg.upload_bearer_token.clone();
                    if !vctx.is_live_usb() {
                        self.sync_disk_auth_keys_after_config_save();
                    }
                    self.sync_diag_marker_now(vctx);
                    if self.hold_state == PostDriveHoldState::Idle {
                        self.sync_power_hold_arming(vctx.hal_connected, vctx.is_reverse(), out);
                    }
                    out.kodo_inputs
                        .push(KodoInput::DevSyncConfigSnapshot(self.config_snapshot()));
                }
                CompanionEvent::DiagnosticsRelayed => {
                    self.last_upload_at = Some(now);
                    let age = format_upload_age(self.last_upload_at, now);
                    gl_log!("DEV_SYNC_COMPANION_DIAG_RELAYED");
                    out.kodo_inputs
                        .push(KodoInput::DevUploadStatusUpdate(DevUploadStatusUi {
                            state: DevUploadState::Uploaded,
                            queued_drives: self.queued_drives_count(),
                            last_upload_age: StackStr::from_str_trunc(&age),
                            detail: StackStr::from_str_trunc("Sent via Companion"),
                        }));
                }
            }
        }

        if let Some(saved_cfg) = legacy_saved {
            self.config = saved_cfg;
            self.persist_config_and_sync_markers(vctx, out);
            let snap = self.config_snapshot();
            let ap_ssid = meta.as_ref().map(|m| m.0.as_str()).unwrap_or("");
            out.kodo_inputs
                .push(KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
                    phase: DevQrPhase::Saved,
                    ap_ssid: StackStr::from_str_trunc(ap_ssid),
                    saved_ssid: snap.configured_ssid,
                    ssh_configured: snap.ssh_configured,
                    ..DevWifiSetupUi::default()
                }));
            self.stop_qr_setup(false, out);
        } else if (finished || (deferred_stop_ready && apply_replies.is_empty()))
            && matches!(self.wlan0, Wlan0RadioState::ApCompanion(_))
        {
            self.stop_qr_setup(finished && !deferred_stop_ready, out);
        }

        for reply_tx in apply_replies {
            self.enqueue_apply_staged_request(reply_tx, vctx, out);
        }
    }

    fn update_install_policy(&self, vctx: DevSyncVehicleCtx) -> (bool, Option<String>) {
        if vctx.is_live_usb() {
            return (
                false,
                Some("System updates cannot be installed in Live-USB Try mode.".to_string()),
            );
        }
        if !vctx.hal_connected {
            return (
                false,
                Some("Mazda HAL is offline; cannot install system update.".to_string()),
            );
        }
        (true, None)
    }

    fn enqueue_apply_staged_request(
        &self,
        reply_tx: ApplyStagedReplyTx,
        vctx: DevSyncVehicleCtx,
        out: &mut DevSyncOutputs,
    ) {
        let req = ApplyStagedUpdateRequest::new(Some(reply_tx));
        if vctx.is_live_usb() {
            req.resolve(Err(ApplyStagedUpdateError::Unavailable(
                "System updates cannot be installed in Live-USB Try mode.".to_string(),
            )));
            return;
        }
        if !vctx.is_parked_awake() {
            req.resolve(Err(ApplyStagedUpdateError::Unavailable(
                "Shift to Park to install a system update.".to_string(),
            )));
            return;
        }
        if !vctx.hal_connected {
            req.resolve(Err(ApplyStagedUpdateError::Unavailable(
                "Mazda HAL is offline; cannot trigger system update.".to_string(),
            )));
            return;
        }
        if out.apply_staged_update.is_some() {
            req.resolve(Err(ApplyStagedUpdateError::Unavailable(
                "Another system update request is already pending.".to_string(),
            )));
            return;
        }
        out.apply_staged_update = Some(req);
    }
}

struct ApplyInFlightGuard(Arc<AtomicBool>);

impl Drop for ApplyInFlightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn build_synchronous_apply_trigger(
    hal_live: Arc<AtomicBool>,
    qr_cancel: Arc<AtomicBool>,
    apply_in_flight: Arc<AtomicBool>,
    apply_tx: mpsc::Sender<ApplyStagedReplyTx>,
) -> ApplyStagedUpdateFn {
    let req_tx = Arc::new(Mutex::new(apply_tx));
    Arc::new(move |_receipt: &StagedBundleReceipt| {
        apply_in_flight.store(true, Ordering::Release);
        let _in_flight_guard = ApplyInFlightGuard(Arc::clone(&apply_in_flight));
        if qr_cancel.load(Ordering::Acquire) {
            return Err(ApplyStagedUpdateError::Unavailable(
                "System update cancelled before Layer-1 confirmed.".to_string(),
            ));
        }
        if !hal_live.load(Ordering::Acquire) {
            return Err(ApplyStagedUpdateError::Unavailable(
                "Mazda HAL is offline; cannot trigger system update.".to_string(),
            ));
        }
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        req_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(reply_tx)
            .map_err(|_| {
                ApplyStagedUpdateError::Unavailable(
                    "Companion session closed before update could start.".to_string(),
                )
            })?;
        let deadline = Instant::now() + APPLY_STAGED_REPLY_TIMEOUT;
        loop {
            // Drain any already-delivered Layer-1 verdict BEFORE checking `qr_cancel` so a
            // concurrent reboot/shutdown cancel edge never discards an honest `HalFrame::Ack(Ok)`.
            match reply_rx.try_recv() {
                Ok(res) => return res,
                Err(TryRecvError::Disconnected) => {
                    return Err(ApplyStagedUpdateError::Unavailable(
                        "Companion session closed before Layer-1 confirmed.".to_string(),
                    ));
                }
                Err(TryRecvError::Empty) => {}
            }
            if qr_cancel.load(Ordering::Acquire) {
                if let Ok(res) = reply_rx.try_recv() {
                    return res;
                }
                return Err(ApplyStagedUpdateError::Unavailable(
                    "System update cancelled before Layer-1 confirmed.".to_string(),
                ));
            }
            match reply_rx.recv_timeout(APPLY_STAGED_REPLY_POLL) {
                Ok(res) => return res,
                Err(RecvTimeoutError::Timeout) => {
                    if Instant::now() >= deadline {
                        if let Ok(res) = reply_rx.try_recv() {
                            return res;
                        }
                        return Err(ApplyStagedUpdateError::Internal(
                            "Timed out waiting for Layer-1 verification of staged update."
                                .to_string(),
                        ));
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(ApplyStagedUpdateError::Unavailable(
                        "Companion session closed before Layer-1 confirmed.".to_string(),
                    ));
                }
            }
        }
    })
}
