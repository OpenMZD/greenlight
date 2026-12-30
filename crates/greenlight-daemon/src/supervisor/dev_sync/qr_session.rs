// SPDX-License-Identifier: GPL-3.0-or-later
//! Parked Quiet Kodo Companion QR server lifecycle (`StartDevWifiSetup`, `StopDevWifiSetup`,
//! `CompanionEvent` dispatch, and legacy `POST /save` handling) owned exclusively by
//! [`Wlan0RadioState::ApCompanion`].

use super::env::{
    format_host_port, format_upload_age, push_qr_failed, read_live_ap_ssid, short_err,
};
use super::radio_fsm::{PostDriveHoldState, QrSetupTrack, Wlan0RadioState};
use super::{DevSyncController, DevSyncOutputs, DevSyncVehicleCtx};
use greenlight_kodo::state::{DevQrPhase, DevWifiSetupUi, KodoInput, StackStr};
use greenlight_sync::{
    CompanionEvent, CompanionStatusSnapshot, DEFAULT_CONCURRENT_SCAN_VIF, SetupServerConfig,
    SetupServerHandle, WifiScanMode, select_sta_iface,
};
use std::sync::mpsc::TryRecvError;
use std::time::Instant;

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
        match &self.wlan0 {
            Wlan0RadioState::ApIdle => {}
            Wlan0RadioState::ApCompanion(old) => {
                if !old.handle.is_finished() {
                    return;
                }
                if let Wlan0RadioState::ApCompanion(done) =
                    std::mem::replace(&mut self.wlan0, Wlan0RadioState::ApIdle)
                {
                    done.handle.shutdown();
                }
            }
            Wlan0RadioState::StaManualUpload(_) | Wlan0RadioState::StaPowerHoldUpload(_) => {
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
        let scan_iface = select_sta_iface(&self.env.ap_iface, &ifaces, false);
        let (wifi_scan_iface, wifi_scan_mode) = if scan_iface != self.env.ap_iface {
            // Dedicated non-AP STA radio (e.g. USB wlan1): scan directly without touching AP.
            (
                Some(scan_iface.clone()),
                Some(WifiScanMode::DedicatedStaIface(scan_iface)),
            )
        } else if (self.env.wl128x_mr_detector)() {
            // Verified WL1285Q Multi-Role (`prefer_mr=Y/1` + `wl128x-fw-5-mr.bin`): concurrent
            // transient `scan0` managed VIF while CarPlay SoftAP stays up on `ap_iface`.
            (
                None,
                Some(WifiScanMode::ConcurrentMultiRoleVif {
                    ap_iface: self.env.ap_iface.clone(),
                    scan_vif: DEFAULT_CONCURRENT_SCAN_VIF.to_string(),
                }),
            )
        } else {
            // Older single-role `mzd-kit <= 0.4.5` or non-Linux host: fail closed so we never
            // add a secondary VIF onto single-role `wlcore`.
            (None, None)
        };
        let (queued_count, queued_bytes) = self.queued_stats();
        let last_sync = if self.last_upload_at.is_some() {
            format_upload_age(self.last_upload_at, now)
        } else {
            "Never".to_string()
        };
        let srv_cfg = SetupServerConfig {
            bind_addr: self.env.setup_bind_addr,
            timeout: None,
            initial_config: self.config.clone(),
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
                wifi_scan_iface,
                wifi_scan_mode,
                ap_ssid: Some(ap_ssid.clone()),
            },
            wifi_scanner: self.env.wifi_scanner.clone(),
            wifi_scan_backend: self.env.wifi_scan_backend.clone(),
        };

        match SetupServerHandle::start(srv_cfg, None) {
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
    /// (completing any in-flight `scan0` VIF teardown) strictly before touching `iw` or
    /// `mzd-wifi-ap`, without blocking the 60 Hz supervisor loop.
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

    pub(super) fn stop_qr_setup(&mut self, notify_kodo: bool, out: &mut DevSyncOutputs) {
        if !matches!(self.wlan0, Wlan0RadioState::ApCompanion(_)) {
            return;
        }
        if let Wlan0RadioState::ApCompanion(qr) =
            std::mem::replace(&mut self.wlan0, Wlan0RadioState::ApIdle)
        {
            // Non-blocking cancel: move into `draining_qr` so an active `/api/wifi/scan`,
            // `/api/logs/latest`, or slow HTTP write never stalls the 60 Hz FMVSS-111 loop.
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

    pub(super) fn poll_qr_setup(&mut self, vctx: DevSyncVehicleCtx, out: &mut DevSyncOutputs) {
        let mut events = Vec::new();
        let mut legacy_saved = None;
        let mut finished = false;
        let mut meta = None;

        if let Wlan0RadioState::ApCompanion(ref qr) = self.wlan0 {
            while let Ok(ev) = qr.handle.try_recv_event() {
                events.push(ev);
            }
            match qr.handle.try_recv_config() {
                Ok(cfg) => legacy_saved = Some(cfg),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => {}
            }
            finished = qr.handle.is_finished();
            meta = Some((qr.ap_ssid.clone(), qr.host_port.clone()));
        }

        let mut upload_requested = false;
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
        } else if finished && matches!(self.wlan0, Wlan0RadioState::ApCompanion(_)) {
            self.stop_qr_setup(true, out);
        }

        if upload_requested && vctx.is_parked_awake() {
            // Reap any immediately-finished QR server before handing off to `start_manual_upload`,
            // which drains `ApCompanion` off-thread on `wlan0` while leaving it up on `wlan1`.
            self.reap_draining();
            self.start_manual_upload(vctx, out);
        }
    }
}
