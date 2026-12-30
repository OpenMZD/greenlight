// SPDX-License-Identifier: GPL-3.0-or-later
//! Parked Quiet Kodo Companion QR server lifecycle (`StartDevWifiSetup`, `StopDevWifiSetup`,
//! `CompanionEvent` dispatch, legacy `POST /save` handling, and 300 s auto-timeout cleanup).

use super::env::{
    format_host_port, format_upload_age, push_qr_failed, read_live_ap_ssid, short_err,
};
use super::{
    DevSyncController, DevSyncOutputs, DevSyncVehicleCtx, PostDriveHoldState, QrSetupTrack,
};
use greenlight_kodo::state::{DevQrPhase, DevWifiSetupUi, KodoInput, StackStr};
use greenlight_sync::{
    CompanionEvent, CompanionStatusSnapshot, DEFAULT_SETUP_SERVER_TIMEOUT_SECS, SetupServerConfig,
    SetupServerHandle, select_sta_iface,
};
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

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
        if self
            .upload
            .as_ref()
            .is_some_and(|u| u.uses_ap_iface(&self.env.ap_iface))
        {
            push_qr_failed(out, &ap_ssid, "Diagnostics upload in progress");
            return;
        }
        if self
            .live_ssh
            .as_ref()
            .is_some_and(|s| s.handle.uses_ap_iface(&self.env.ap_iface))
        {
            push_qr_failed(out, &ap_ssid, "Disable Live SSH first");
            return;
        }
        if self.is_sta_draining() {
            push_qr_failed(out, &ap_ssid, "Wi-Fi restoring, try again");
            return;
        }
        if let Some(ref old) = self.qr_setup {
            if !old.handle.is_finished() {
                return;
            }
            if let Some(done) = self.qr_setup.take() {
                done.handle.shutdown();
            }
        }
        if self.draining.has_qr() {
            push_qr_failed(out, &ap_ssid, "Previous setup closing, try again");
            return;
        }

        let ifaces = self.env.available_wlan_ifaces();
        let scan_iface = select_sta_iface(&self.env.ap_iface, &ifaces, false);
        let (queued_count, queued_bytes) = self.queued_stats();
        let last_sync = if self.last_upload_at.is_some() {
            format_upload_age(self.last_upload_at, now)
        } else {
            "Never".to_string()
        };
        let srv_cfg = SetupServerConfig {
            bind_addr: self.env.setup_bind_addr,
            timeout: Duration::from_secs(DEFAULT_SETUP_SERVER_TIMEOUT_SECS),
            initial_config: self.config.clone(),
            require_pin: false,
            state_dir: (!vctx.is_live_usb()).then(|| self.state_dir.clone()),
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
                wifi_scan_iface: Some(scan_iface),
            },
            wifi_scanner: self.env.wifi_scanner.clone(),
        };

        match SetupServerHandle::start(srv_cfg, None) {
            Ok(handle) => {
                let url = handle.setup_url();
                let host_port = format_host_port(handle.bind_addr());
                let short_code = handle.token().to_string();
                gl_log!(
                    "DEV_SYNC_QR_STARTED: bind={} ap_ssid={ap_ssid}",
                    handle.bind_addr()
                );
                out.kodo_inputs
                    .push(KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
                        phase: DevQrPhase::Waiting,
                        ap_ssid: StackStr::from_str_trunc(&ap_ssid),
                        url: StackStr::from_str_trunc(&url),
                        host_port: StackStr::from_str_trunc(&host_port),
                        short_code: StackStr::from_str_trunc(&short_code),
                        saved_ssid: StackStr::new(),
                        ssh_configured: self.config.has_ssh_credentials(),
                        error: StackStr::new(),
                        remaining_s: Some(DEFAULT_SETUP_SERVER_TIMEOUT_SECS as u16),
                    }));
                self.qr_setup = Some(QrSetupTrack {
                    handle,
                    started_at: now,
                    host_port,
                    short_code,
                    ap_ssid,
                });
            }
            Err(e) => {
                gl_warn!("DEV_SYNC_QR_START_ERR: {e}");
                push_qr_failed(out, &ap_ssid, &short_err(&e.to_string()));
            }
        }
    }

    pub(super) fn stop_qr_setup(&mut self, notify_kodo: bool, out: &mut DevSyncOutputs) {
        if let Some(qr) = self.qr_setup.take() {
            // Non-blocking cancel: move into `draining_qr` so an active `/api/logs/latest` or
            // slow HTTP write never stalls the 60 Hz FMVSS-111 Reverse / compositor loop.
            qr.handle.cancel();
            self.draining.push_qr(qr.handle);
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

    pub(super) fn poll_qr_setup(
        &mut self,
        vctx: DevSyncVehicleCtx,
        now: Instant,
        out: &mut DevSyncOutputs,
    ) {
        let mut events = Vec::new();
        let mut legacy_saved = None;
        let mut finished = false;
        let mut meta = None;

        if let Some(ref qr) = self.qr_setup {
            while let Ok(ev) = qr.handle.try_recv_event() {
                events.push(ev);
            }
            match qr.handle.try_recv_config() {
                Ok(cfg) => legacy_saved = Some(cfg),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => {}
            }
            finished = qr.handle.is_finished();
            let elapsed = now.saturating_duration_since(qr.started_at).as_secs();
            let rem_s = DEFAULT_SETUP_SERVER_TIMEOUT_SECS
                .saturating_sub(elapsed)
                .min(u16::MAX as u64) as u16;
            meta = Some((
                qr.ap_ssid.clone(),
                qr.host_port.clone(),
                qr.short_code.clone(),
                rem_s,
            ));
        }

        let mut upload_requested = false;
        for ev in events {
            match ev {
                CompanionEvent::ClientConnected => {
                    if let Some((ref ap_ssid, ref host_port, ref short_code, rem_s)) = meta {
                        out.kodo_inputs
                            .push(KodoInput::DevWifiSetupUpdate(DevWifiSetupUi {
                                phase: DevQrPhase::PageOpened,
                                ap_ssid: StackStr::from_str_trunc(ap_ssid),
                                url: StackStr::new(),
                                host_port: StackStr::from_str_trunc(host_port),
                                short_code: StackStr::from_str_trunc(short_code),
                                saved_ssid: StackStr::new(),
                                ssh_configured: self.config.has_ssh_credentials(),
                                error: StackStr::new(),
                                remaining_s: Some(rem_s),
                            }));
                    }
                }
                CompanionEvent::ConfigUpdated(new_cfg) => {
                    self.config = new_cfg;
                    self.sync_diag_marker_now(vctx);
                    if self.hold_state == PostDriveHoldState::Idle {
                        self.sync_power_hold_arming(vctx.hal_connected, vctx.is_reverse(), out);
                    }
                    out.kodo_inputs
                        .push(KodoInput::DevSyncConfigSnapshot(self.config_snapshot()));
                }
                CompanionEvent::UploadNowRequested => {
                    upload_requested = true;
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
        } else if finished && self.qr_setup.is_some() {
            self.stop_qr_setup(true, out);
        }

        if upload_requested && vctx.is_parked_awake() {
            let ifaces = self.env.available_wlan_ifaces();
            let target_iface = select_sta_iface(&self.env.ap_iface, &ifaces, false);
            if target_iface == self.env.ap_iface {
                self.stop_qr_setup(true, out);
            }
            self.start_manual_upload(vctx, out);
        }
    }
}
