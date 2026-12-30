// SPDX-License-Identifier: GPL-3.0-or-later
//! Background Wi-Fi STA diagnostics uploader for BOTH parked manual `Upload Diagnostics Now`
//! (all saved slots including `OnDemandOnly` hotspots, dual-radio `wlan1` preferred) and
//! ACC-OFF `PowerHold` post-drive upload (`AutoOnPark` slots strictly on `wlan0`, bounded
//! `<= 40 s`, zero eMMC writes when at home, bounded away-from-home `DiagQueue` fallback).

use super::env::DevSyncEnv;
use super::platform::BoxedWifiPlatform;
use greenlight_sync::{
    DevSyncConfig, DiagQueue, DiagQueueGate, LogBundleError, LogUploader,
    MAX_UPLOAD_TOTAL_TIMEOUT_SECS, SavedWifiNetwork, StaFirewallPolicy, WifiStaController,
    build_ram_log_bundle, cleanup_shutdown_tail_after_upload, select_sta_iface,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const MANUAL_UPLOAD_BUDGET_SECS: u64 = 90;
const CANCEL_SLEEP_SLICE_MS: u64 = 20;

/// Distinguishes user-triggered parked uploads from ACC-OFF `PowerHold` post-drive sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UploadTrigger {
    ManualOnDemand,
    PostDrivePowerHold,
}

/// Progress and completion messages streamed from `gl-dev-upload` back to the 60 Hz supervisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum UploadWorkerEvent {
    Connecting,
    Uploading,
    Finished(UploadFinishReport),
}

/// Terminal outcome of one upload worker pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct UploadFinishReport {
    pub(super) trigger: UploadTrigger,
    pub(super) live_uploaded: bool,
    pub(super) queued_offline: bool,
    pub(super) queued_flushed: usize,
    pub(super) remaining_queued: u8,
    pub(super) detail: String,
    pub(super) error: Option<String>,
    pub(super) cancelled: bool,
}

/// Inputs required to launch one non-blocking [`UploadWorkerHandle`].
pub(super) struct UploadJobSpec {
    pub(super) trigger: UploadTrigger,
    pub(super) env: DevSyncEnv,
    pub(super) config: DevSyncConfig,
    pub(super) live_usb: bool,
}

/// Non-blocking handle to an in-flight diagnostics upload thread.
pub(super) struct UploadWorkerHandle {
    trigger: UploadTrigger,
    sta_iface: String,
    cancel: Arc<AtomicBool>,
    restore_ap_on_cancel: Arc<AtomicBool>,
    rx: Receiver<UploadWorkerEvent>,
    thread: Option<JoinHandle<()>>,
}

impl UploadWorkerHandle {
    pub(super) fn spawn(spec: UploadJobSpec) -> Result<Self, String> {
        let acc_off = spec.trigger == UploadTrigger::PostDrivePowerHold;
        let ifaces = spec.env.available_wlan_ifaces();
        let sta_iface = select_sta_iface(&spec.env.ap_iface, &ifaces, acc_off);
        let cancel = Arc::new(AtomicBool::new(false));
        let restore_ap_on_cancel = Arc::new(AtomicBool::new(!acc_off));
        let (tx, rx) = mpsc::channel();

        let ctx = UploadRunCtx {
            spec,
            sta_iface: sta_iface.clone(),
            cancel: Arc::clone(&cancel),
            restore_ap: Arc::clone(&restore_ap_on_cancel),
            tx,
        };
        let trigger = ctx.spec.trigger;
        let thread = thread::Builder::new()
            .name("gl-dev-upload".to_string())
            .spawn(move || ctx.run())
            .map_err(|e| format!("spawn upload worker: {e}"))?;

        Ok(Self {
            trigger,
            sta_iface,
            cancel,
            restore_ap_on_cancel,
            rx,
            thread: Some(thread),
        })
    }

    pub(super) fn trigger(&self) -> UploadTrigger {
        self.trigger
    }

    pub(super) fn uses_ap_iface(&self, ap_iface: &str) -> bool {
        self.sta_iface == ap_iface
    }

    pub(super) fn cancel(&self, restore_ap: bool) {
        if restore_ap {
            self.restore_ap_on_cancel.store(true, Ordering::Release);
        } else if self.trigger == UploadTrigger::PostDrivePowerHold {
            self.restore_ap_on_cancel.store(false, Ordering::Release);
        }
        self.cancel.store(true, Ordering::Release);
    }

    pub(super) fn try_recv(&self) -> Result<UploadWorkerEvent, TryRecvError> {
        self.rx.try_recv()
    }

    pub(super) fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub(super) fn into_join_handle(mut self) -> Option<JoinHandle<()>> {
        self.thread.take()
    }

    pub(super) fn join_blocking(mut self) {
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

struct UploadRunCtx {
    spec: UploadJobSpec,
    sta_iface: String,
    cancel: Arc<AtomicBool>,
    restore_ap: Arc<AtomicBool>,
    tx: Sender<UploadWorkerEvent>,
}

impl UploadRunCtx {
    fn acc_off(&self) -> bool {
        self.spec.trigger == UploadTrigger::PostDrivePowerHold
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    fn run(self) {
        let budget = if self.acc_off() {
            self.spec.env.post_drive_budget
        } else {
            Duration::from_secs(MANUAL_UPLOAD_BUDGET_SECS)
        };
        let deadline = Instant::now() + budget;
        let queue = self.spec.env.diag_queue();
        let gate = DiagQueueGate {
            p4_rw_ready: !self.spec.live_usb && self.spec.env.is_p4_diag_writable(),
            live_usb: self.spec.live_usb,
        };

        if self.acc_off() && !sleep_cancelable(self.spec.env.pre_pause_ap_delay, &self.cancel) {
            self.emit_cancelled(&queue);
            return;
        }

        let eligible = if self.acc_off() {
            self.spec.config.networks_for_park_auto()
        } else {
            self.spec.config.networks_for_on_demand()
        };
        if eligible.is_empty() {
            let msg = if self.acc_off() {
                "No Auto on Park Wi-Fi slot"
            } else {
                "No saved Wi-Fi networks"
            };
            self.emit_failed(&queue, msg);
            return;
        }

        let candidates =
            select_candidates(&self.spec.config, &self.spec.env, eligible, self.acc_off());
        if candidates.is_empty() {
            self.handle_away_from_home(&queue, gate, "Saved Wi-Fi not in range");
            return;
        }

        let lan_target = match self.spec.config.lan_upload_firewall_target() {
            Ok(t) => t,
            Err(e) => {
                self.emit_failed(&queue, &e.to_string());
                return;
            }
        };
        let fw_policy = StaFirewallPolicy {
            lan_upload_target: lan_target,
            ssh_inbound_port: None,
        };

        let mut controller =
            WifiStaController::new(BoxedWifiPlatform((self.spec.env.wifi_platform_factory)()))
                .with_ap_iface(&self.spec.env.ap_iface)
                .with_wpa_conf_path(&self.spec.env.wpa_conf_path);

        let _ = self.tx.send(UploadWorkerEvent::Connecting);
        let (connected, connect_err) =
            self.connect_first_candidate(&mut controller, &candidates, &fw_policy, deadline);

        if self.is_cancelled() {
            self.finish_teardown(&mut controller);
            self.emit_cancelled(&queue);
            return;
        }

        if !connected {
            self.finish_teardown(&mut controller);
            let reason = connect_err.unwrap_or_else(|| "Wi-Fi connection failed".to_string());
            self.handle_away_from_home(&queue, gate, &reason);
            return;
        }

        let _ = self.tx.send(UploadWorkerEvent::Uploading);
        let report = self.upload_and_drain(&queue, gate, deadline, &mut controller);
        let _ = self.tx.send(UploadWorkerEvent::Finished(report));
    }

    fn connect_first_candidate(
        &self,
        controller: &mut WifiStaController<BoxedWifiPlatform>,
        candidates: &[SavedWifiNetwork],
        fw_policy: &StaFirewallPolicy,
        deadline: Instant,
    ) -> (bool, Option<String>) {
        let mut last_err = None;
        for net in candidates {
            if self.is_cancelled() {
                return (false, None);
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem < Duration::from_secs(2) {
                last_err = Some("Upload hold budget elapsed".to_string());
                break;
            }
            let assoc_t = self.spec.env.assoc_timeout.min(rem);
            let dhcp_t = self.spec.env.dhcp_timeout.min(rem);
            match controller.connect_saved_network(
                net,
                &self.sta_iface,
                "US",
                fw_policy.clone(),
                assoc_t,
                dhcp_t,
            ) {
                Ok(_lease) => return (true, None),
                Err(e) => {
                    gl_warn!(
                        "DEV_SYNC_STA_CONNECT_MISS: slot={} ssid={} err={e}",
                        net.id,
                        net.ssid
                    );
                    last_err = Some(short_wifi_error(&e.to_string()));
                }
            }
        }
        (false, last_err)
    }

    fn upload_and_drain(
        &self,
        queue: &DiagQueue,
        gate: DiagQueueGate,
        deadline: Instant,
        controller: &mut WifiStaController<BoxedWifiPlatform>,
    ) -> UploadFinishReport {
        let sources = self.spec.env.log_sources_for(&self.spec.config);
        let bundle = match build_ram_log_bundle(&sources) {
            Ok(b) => b,
            Err(e) => {
                self.finish_teardown(controller);
                return failed_report(self.spec.trigger, queue, format!("Bundle failed: {e}"));
            }
        };
        if self.is_cancelled() {
            self.finish_teardown(controller);
            return cancelled_report(self.spec.trigger, queue);
        }

        let rem = deadline.saturating_duration_since(Instant::now());
        let up_timeout = rem.clamp(
            Duration::from_secs(2),
            Duration::from_secs(MAX_UPLOAD_TOTAL_TIMEOUT_SECS),
        );
        let mut uploader = (self.spec.env.uploader_factory)(
            &self.spec.config,
            &self.spec.env,
            up_timeout,
            Arc::clone(&self.cancel),
        );
        let base_url = self.spec.config.effective_upload_url();
        let token = self.spec.config.upload_bearer_token.as_deref();

        match uploader.upload_bundle(base_url, &bundle.filename, &bundle.gz_bytes, token) {
            Ok(_receipt) => {
                let _ = cleanup_shutdown_tail_after_upload(
                    &sources.shutdown_tail_dir,
                    &bundle.included_shutdown_tail,
                    gate.live_usb,
                );
                let flushed = drain_diag_queue(
                    queue,
                    gate,
                    uploader.as_mut(),
                    base_url,
                    token,
                    deadline,
                    &self.cancel,
                );
                self.finish_teardown(controller);
                UploadFinishReport {
                    trigger: self.spec.trigger,
                    live_uploaded: true,
                    queued_offline: false,
                    queued_flushed: flushed,
                    remaining_queued: count_queued(queue),
                    detail: if flushed > 0 {
                        format!("Uploaded live + {flushed} queued")
                    } else {
                        String::new()
                    },
                    error: None,
                    cancelled: false,
                }
            }
            Err(LogBundleError::Cancelled) => {
                self.finish_teardown(controller);
                cancelled_report(self.spec.trigger, queue)
            }
            Err(e) => {
                self.finish_teardown(controller);
                let queued_offline = if self.acc_off() && !self.is_cancelled() {
                    enqueue_bundle_logged(queue, gate, &bundle.filename, &bundle.gz_bytes)
                } else {
                    false
                };
                UploadFinishReport {
                    trigger: self.spec.trigger,
                    live_uploaded: false,
                    queued_offline,
                    queued_flushed: 0,
                    remaining_queued: count_queued(queue),
                    detail: String::new(),
                    error: Some(short_upload_error(&e.to_string())),
                    cancelled: false,
                }
            }
        }
    }

    fn handle_away_from_home(&self, queue: &DiagQueue, gate: DiagQueueGate, reason: &str) {
        if self.is_cancelled() {
            self.emit_cancelled(queue);
            return;
        }
        let queued_offline = if self.acc_off() {
            let sources = self.spec.env.log_sources_for(&self.spec.config);
            match build_ram_log_bundle(&sources) {
                Ok(b) => enqueue_bundle_logged(queue, gate, &b.filename, &b.gz_bytes),
                Err(e) => {
                    gl_warn!("DEV_SYNC_AWAY_BUNDLE_ERR: {e}");
                    false
                }
            }
        } else {
            false
        };
        let _ = self
            .tx
            .send(UploadWorkerEvent::Finished(UploadFinishReport {
                trigger: self.spec.trigger,
                live_uploaded: false,
                queued_offline,
                queued_flushed: 0,
                remaining_queued: count_queued(queue),
                detail: if queued_offline {
                    "Queued drive logs for next home park".to_string()
                } else {
                    String::new()
                },
                error: (!queued_offline).then(|| reason.to_string()),
                cancelled: false,
            }));
    }

    fn finish_teardown(&self, controller: &mut WifiStaController<BoxedWifiPlatform>) {
        let restore_ap = self.restore_ap.load(Ordering::Acquire);
        let res = if restore_ap {
            controller.teardown_and_restore_ap()
        } else {
            controller.teardown_for_sleep()
        };
        if let Err(e) = res {
            gl_warn!("DEV_SYNC_STA_TEARDOWN_ERR: restore_ap={restore_ap} err={e}");
        }
    }

    fn emit_cancelled(&self, queue: &DiagQueue) {
        let _ = self.tx.send(UploadWorkerEvent::Finished(cancelled_report(
            self.spec.trigger,
            queue,
        )));
    }

    fn emit_failed(&self, queue: &DiagQueue, reason: &str) {
        let _ = self.tx.send(UploadWorkerEvent::Finished(failed_report(
            self.spec.trigger,
            queue,
            reason.to_string(),
        )));
    }
}

fn select_candidates(
    cfg: &DevSyncConfig,
    env: &DevSyncEnv,
    eligible: Vec<SavedWifiNetwork>,
    acc_off: bool,
) -> Vec<SavedWifiNetwork> {
    let Some(ref scanner) = env.wifi_scanner else {
        return eligible;
    };
    let visible = scanner();
    if visible.is_empty() {
        return eligible;
    }
    cfg.match_visible_networks(&visible, acc_off)
}

fn drain_diag_queue(
    queue: &DiagQueue,
    gate: DiagQueueGate,
    uploader: &mut dyn LogUploader,
    base_url: &str,
    token: Option<&str>,
    deadline: Instant,
    cancel: &AtomicBool,
) -> usize {
    let Ok(items) = queue.list_queued() else {
        return 0;
    };
    let mut flushed = 0usize;
    for item in items {
        if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
            break;
        }
        let Ok(bytes) = queue.read_bundle(&item.filename) else {
            continue;
        };
        if uploader
            .upload_bundle(base_url, &item.filename, &bytes, token)
            .is_ok()
        {
            if queue.remove_confirmed(gate, &item.filename).is_ok() {
                flushed += 1;
            }
        } else {
            break;
        }
    }
    flushed
}

fn enqueue_bundle_logged(
    queue: &DiagQueue,
    gate: DiagQueueGate,
    filename: &str,
    gz_bytes: &[u8],
) -> bool {
    match queue.enqueue(gate, filename, gz_bytes) {
        Ok(res) => {
            gl_log!(
                "DEV_SYNC_DIAG_QUEUED: file={filename} bytes={} path={} evicted={}",
                gz_bytes.len(),
                res.path.display(),
                res.evicted_files.len()
            );
            true
        }
        Err(e) => {
            gl_warn!("DEV_SYNC_DIAG_QUEUE_SKIP: file={filename} reason={e}");
            false
        }
    }
}

fn sleep_cancelable(dur: Duration, cancel: &AtomicBool) -> bool {
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline {
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        thread::sleep(rem.min(Duration::from_millis(CANCEL_SLEEP_SLICE_MS)));
    }
    !cancel.load(Ordering::Acquire)
}

fn count_queued(queue: &DiagQueue) -> u8 {
    queue
        .list_queued()
        .map(|v| v.len().min(u8::MAX as usize) as u8)
        .unwrap_or(0)
}

fn cancelled_report(trigger: UploadTrigger, queue: &DiagQueue) -> UploadFinishReport {
    UploadFinishReport {
        trigger,
        live_uploaded: false,
        queued_offline: false,
        queued_flushed: 0,
        remaining_queued: count_queued(queue),
        detail: String::new(),
        error: None,
        cancelled: true,
    }
}

fn failed_report(trigger: UploadTrigger, queue: &DiagQueue, msg: String) -> UploadFinishReport {
    UploadFinishReport {
        trigger,
        live_uploaded: false,
        queued_offline: false,
        queued_flushed: 0,
        remaining_queued: count_queued(queue),
        detail: String::new(),
        error: Some(msg),
        cancelled: false,
    }
}

fn short_wifi_error(raw: &str) -> String {
    if raw.contains("association") || raw.contains("Association") {
        "Wi-Fi association failed".to_string()
    } else if raw.contains("DHCP") {
        "Wi-Fi DHCP failed".to_string()
    } else {
        raw.chars().take(48).collect()
    }
}

fn short_upload_error(raw: &str) -> String {
    if raw.contains("TLS") || raw.contains("cert") {
        "TLS certificate error".to_string()
    } else if raw.contains("timeout") || raw.contains("timed out") {
        "Upload timed out".to_string()
    } else {
        raw.chars().take(48).collect()
    }
}
