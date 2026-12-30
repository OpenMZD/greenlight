// SPDX-License-Identifier: GPL-3.0-or-later
//! Background Wi-Fi STA diagnostics uploader for BOTH parked manual `Upload Diagnostics Now`
//! (all saved slots including `OnDemandOnly` hotspots, dual-radio `wlan1` preferred) and
//! ACC-OFF `PowerHold` post-drive upload (`AutoOnPark` slots strictly on `wlan0`, bounded
//! `<= 40 s`, zero eMMC writes when at home, bounded away-from-home `DiagQueue` fallback).

use super::env::DevSyncEnv;
use super::platform::BoxedWifiPlatform;
use super::sta_helpers::{
    count_queued, drain_diag_queue, enqueue_bundle_logged, select_sta_candidates,
    short_upload_error, short_wifi_error, sleep_cancelable,
};
use greenlight_sync::{
    DEFAULT_SNTP_TOTAL_TIMEOUT, DevSyncConfig, DiagQueue, DiagQueueGate, LogBundleError,
    MAX_UPLOAD_TOTAL_TIMEOUT_SECS, SavedWifiNetwork, SntpSyncOutcome, StaFirewallPolicy,
    WifiStaController, build_ram_log_bundle_cancelable, cleanup_shutdown_tail_after_upload,
    sync_clock_if_unsynced,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const MANUAL_UPLOAD_BUDGET_SECS: u64 = 90;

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

/// Terminal disposition of one upload worker pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UploadDisposition {
    Uploaded,
    QueuedOffline,
    Cancelled,
    Failed,
}

/// Terminal outcome of one upload worker pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct UploadFinishReport {
    pub(super) trigger: UploadTrigger,
    pub(super) disposition: UploadDisposition,
    pub(super) queued_flushed: usize,
    pub(super) remaining_queued: u8,
    pub(super) detail: String,
    pub(super) error: Option<String>,
    /// True when this worker paused `ap_iface` and finished with `teardown_for_sleep()`,
    /// leaving `wlan0` down / `wifi-ap-sta-paused` active until ACC-ON AP recovery runs.
    pub(super) ap_left_paused: bool,
}

/// Inputs required to launch one non-blocking [`UploadWorkerHandle`].
pub(super) struct UploadJobSpec {
    pub(super) trigger: UploadTrigger,
    pub(super) sta_iface: String,
    pub(super) env: DevSyncEnv,
    pub(super) config: DevSyncConfig,
    pub(super) live_usb: bool,
    /// True if `wlan0` entered this job already in `PausedForSleep` (preserved if STA never runs).
    pub(super) initial_ap_paused: bool,
}

/// Non-blocking handle to an in-flight diagnostics upload thread.
pub(super) struct UploadWorkerHandle {
    cancel: Arc<AtomicBool>,
    restore_ap_on_cancel: Arc<AtomicBool>,
    ap_left_paused: Arc<AtomicBool>,
    rx: Receiver<UploadWorkerEvent>,
    thread: Option<JoinHandle<()>>,
}

impl UploadWorkerHandle {
    pub(super) fn spawn(spec: UploadJobSpec) -> Result<Self, String> {
        let acc_off = spec.trigger == UploadTrigger::PostDrivePowerHold;
        let sta_iface = spec.sta_iface.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let restore_ap_on_cancel = Arc::new(AtomicBool::new(!acc_off));
        let ap_left_paused = Arc::new(AtomicBool::new(spec.initial_ap_paused));
        let (tx, rx) = mpsc::channel();

        let ctx = UploadRunCtx {
            spec,
            sta_iface,
            cancel: Arc::clone(&cancel),
            restore_ap: Arc::clone(&restore_ap_on_cancel),
            ap_left_paused: Arc::clone(&ap_left_paused),
            tx,
        };
        let thread = thread::Builder::new()
            .name("gl-dev-upload".to_string())
            .spawn(move || ctx.run())
            .map_err(|e| format!("spawn upload worker: {e}"))?;

        Ok(Self {
            cancel,
            restore_ap_on_cancel,
            ap_left_paused,
            rx,
            thread: Some(thread),
        })
    }

    pub(super) fn cancel(&self, restore_ap: bool) {
        self.restore_ap_on_cancel
            .store(restore_ap, Ordering::Release);
        self.cancel.store(true, Ordering::Release);
    }

    pub(super) fn try_recv(&self) -> Result<UploadWorkerEvent, TryRecvError> {
        self.rx.try_recv()
    }

    pub(super) fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub(super) fn into_draining_parts(mut self) -> (Option<JoinHandle<()>>, Arc<AtomicBool>) {
        (self.thread.take(), self.ap_left_paused)
    }

    pub(super) fn join_and_drain_final(mut self) -> Option<UploadFinishReport> {
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        let mut final_report = None;
        while let Ok(ev) = self.rx.try_recv() {
            if let UploadWorkerEvent::Finished(rep) = ev {
                final_report = Some(rep);
            }
        }
        final_report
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
    ap_left_paused: Arc<AtomicBool>,
    tx: Sender<UploadWorkerEvent>,
}

impl UploadRunCtx {
    fn acc_off(&self) -> bool {
        self.spec.trigger == UploadTrigger::PostDrivePowerHold
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    fn current_ap_paused(&self) -> bool {
        self.ap_left_paused.load(Ordering::Acquire)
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
            self.emit_cancelled(&queue, self.current_ap_paused());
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

        let candidates = select_sta_candidates(
            &self.spec.config,
            &self.spec.env,
            eligible,
            &self.sta_iface,
            self.acc_off(),
            &self.cancel,
        );
        if self.is_cancelled() {
            self.emit_cancelled(&queue, self.current_ap_paused());
            return;
        }
        if candidates.is_empty() {
            self.handle_away_from_home(
                &queue,
                gate,
                "Saved Wi-Fi not in range",
                self.current_ap_paused(),
            );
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
            WifiStaController::new(BoxedWifiPlatform((self.spec.env.wifi_platform_factory)(
                Arc::clone(&self.cancel),
            )))
            .with_ap_iface(&self.spec.env.ap_iface)
            .with_wpa_conf_path(&self.spec.env.wpa_conf_path);

        let _ = self.tx.send(UploadWorkerEvent::Connecting);
        let (connected, attempted_sta, connect_err) =
            self.connect_first_candidate(&mut controller, &candidates, &fw_policy, deadline);

        if self.is_cancelled() {
            let ap_left_paused = if attempted_sta {
                self.finish_teardown(&mut controller)
            } else {
                self.current_ap_paused()
            };
            self.emit_cancelled(&queue, ap_left_paused);
            return;
        }

        if !connected {
            let ap_left_paused = if attempted_sta {
                self.finish_teardown(&mut controller)
            } else {
                self.current_ap_paused()
            };
            let reason = connect_err.unwrap_or_else(|| "Wi-Fi connection failed".to_string());
            self.handle_away_from_home(&queue, gate, &reason, ap_left_paused);
            return;
        }

        self.maybe_sync_unsynced_clock(deadline);
        if self.is_cancelled() {
            let ap_left_paused = self.finish_teardown(&mut controller);
            self.emit_cancelled(&queue, ap_left_paused);
            return;
        }

        let _ = self.tx.send(UploadWorkerEvent::Uploading);
        let report = self.upload_and_drain(&queue, gate, deadline, &mut controller);
        let _ = self.tx.send(UploadWorkerEvent::Finished(report));
    }

    /// Cold-boot 1970 RTC fallback: strictly when wall clock `< 2025-01-01`, attempt a bounded
    /// `<= 2 s` UDP SNTP sync over the active STA link before TLS verification; non-fatal on error.
    fn maybe_sync_unsynced_clock(&self, deadline: Instant) {
        let rem = deadline.saturating_duration_since(Instant::now());
        // Preserve at least 3 s for bundle + TLS upload so SNTP never starves the hold budget.
        let available = rem.saturating_sub(Duration::from_secs(3));
        if available < Duration::from_millis(500) {
            return;
        }
        let budget = DEFAULT_SNTP_TOTAL_TIMEOUT.min(available);
        match sync_clock_if_unsynced(budget, &self.cancel) {
            Ok(SntpSyncOutcome::AlreadyValid) => {}
            Ok(SntpSyncOutcome::Stepped(t)) => {
                gl_log!(
                    "DEV_SYNC_SNTP_SYNCED: unix_secs={} stratum={}",
                    t.unix_secs,
                    t.stratum
                );
            }
            Err(e) => {
                gl_warn!("DEV_SYNC_SNTP_SKIP: {e}");
            }
        }
    }

    fn connect_first_candidate(
        &self,
        controller: &mut WifiStaController<BoxedWifiPlatform>,
        candidates: &[SavedWifiNetwork],
        fw_policy: &StaFirewallPolicy,
        deadline: Instant,
    ) -> (bool, bool, Option<String>) {
        let mut last_err = None;
        let mut attempted_sta = false;
        for net in candidates {
            if self.is_cancelled() {
                return (false, attempted_sta, None);
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem < Duration::from_secs(2) {
                last_err = Some("Upload hold budget elapsed".to_string());
                break;
            }
            let assoc_t = self.spec.env.assoc_timeout.min(rem);
            let dhcp_t = self.spec.env.dhcp_timeout.min(rem);
            attempted_sta = true;
            match controller.connect_saved_network(
                net,
                &self.sta_iface,
                "US",
                fw_policy.clone(),
                assoc_t,
                dhcp_t,
            ) {
                Ok(_lease) => return (true, true, None),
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
        (false, attempted_sta, last_err)
    }

    fn upload_and_drain(
        &self,
        queue: &DiagQueue,
        gate: DiagQueueGate,
        deadline: Instant,
        controller: &mut WifiStaController<BoxedWifiPlatform>,
    ) -> UploadFinishReport {
        let sources = self.spec.env.log_sources_for(&self.spec.config);
        let bundle = match build_ram_log_bundle_cancelable(&sources, &self.cancel) {
            Ok(b) => b,
            Err(LogBundleError::Cancelled) => {
                let ap_left_paused = self.finish_teardown(controller);
                return cancelled_report(self.spec.trigger, queue, ap_left_paused);
            }
            Err(e) => {
                let ap_left_paused = self.finish_teardown(controller);
                return failed_report(
                    self.spec.trigger,
                    queue,
                    format!("Bundle failed: {e}"),
                    ap_left_paused,
                );
            }
        };
        if self.is_cancelled() {
            let ap_left_paused = self.finish_teardown(controller);
            return cancelled_report(self.spec.trigger, queue, ap_left_paused);
        }

        let rem = deadline.saturating_duration_since(Instant::now());
        if rem < Duration::from_secs(2) {
            let ap_left_paused = self.finish_teardown(controller);
            let queued_offline = self.acc_off()
                && !self.is_cancelled()
                && enqueue_bundle_logged(queue, gate, &bundle.filename, &bundle.gz_bytes);
            return UploadFinishReport {
                trigger: self.spec.trigger,
                disposition: if queued_offline {
                    UploadDisposition::QueuedOffline
                } else {
                    UploadDisposition::Failed
                },
                queued_flushed: 0,
                remaining_queued: count_queued(queue),
                detail: String::new(),
                error: Some("Upload hold budget elapsed".to_string()),
                ap_left_paused,
            };
        }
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
                    &self.spec.config,
                    &self.spec.env,
                    deadline,
                    &self.cancel,
                );
                let ap_left_paused = self.finish_teardown(controller);
                UploadFinishReport {
                    trigger: self.spec.trigger,
                    disposition: UploadDisposition::Uploaded,
                    queued_flushed: flushed,
                    remaining_queued: count_queued(queue),
                    detail: if flushed > 0 {
                        format!("Uploaded live + {flushed} queued")
                    } else {
                        String::new()
                    },
                    error: None,
                    ap_left_paused,
                }
            }
            Err(LogBundleError::Cancelled) => {
                let ap_left_paused = self.finish_teardown(controller);
                cancelled_report(self.spec.trigger, queue, ap_left_paused)
            }
            Err(e) => {
                let ap_left_paused = self.finish_teardown(controller);
                let queued_offline = self.acc_off()
                    && !self.is_cancelled()
                    && enqueue_bundle_logged(queue, gate, &bundle.filename, &bundle.gz_bytes);
                UploadFinishReport {
                    trigger: self.spec.trigger,
                    disposition: if queued_offline {
                        UploadDisposition::QueuedOffline
                    } else {
                        UploadDisposition::Failed
                    },
                    queued_flushed: 0,
                    remaining_queued: count_queued(queue),
                    detail: String::new(),
                    error: Some(short_upload_error(&e.to_string())),
                    ap_left_paused,
                }
            }
        }
    }

    fn handle_away_from_home(
        &self,
        queue: &DiagQueue,
        gate: DiagQueueGate,
        reason: &str,
        ap_left_paused: bool,
    ) {
        if self.is_cancelled() {
            self.emit_cancelled(queue, ap_left_paused);
            return;
        }
        let queued_offline = if self.acc_off() {
            let sources = self.spec.env.log_sources_for(&self.spec.config);
            match build_ram_log_bundle_cancelable(&sources, &self.cancel) {
                Ok(b) => enqueue_bundle_logged(queue, gate, &b.filename, &b.gz_bytes),
                Err(LogBundleError::Cancelled) => {
                    self.emit_cancelled(queue, ap_left_paused);
                    return;
                }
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
                disposition: if queued_offline {
                    UploadDisposition::QueuedOffline
                } else {
                    UploadDisposition::Failed
                },
                queued_flushed: 0,
                remaining_queued: count_queued(queue),
                detail: if queued_offline {
                    "Queued drive logs for next home park".to_string()
                } else {
                    String::new()
                },
                error: (!queued_offline).then(|| reason.to_string()),
                ap_left_paused,
            }));
    }

    fn finish_teardown(&self, controller: &mut WifiStaController<BoxedWifiPlatform>) -> bool {
        let restore_ap = self.restore_ap.load(Ordering::Acquire);
        let uses_ap = self.sta_iface == self.spec.env.ap_iface;
        let res = if restore_ap {
            controller.teardown_and_restore_ap()
        } else {
            controller.teardown_for_sleep()
        };
        if let Err(e) = res {
            gl_warn!("DEV_SYNC_STA_TEARDOWN_ERR: restore_ap={restore_ap} err={e}");
        }
        let left_paused = uses_ap && !restore_ap;
        self.ap_left_paused.store(left_paused, Ordering::Release);
        left_paused
    }

    fn emit_cancelled(&self, queue: &DiagQueue, ap_left_paused: bool) {
        let _ = self.tx.send(UploadWorkerEvent::Finished(cancelled_report(
            self.spec.trigger,
            queue,
            ap_left_paused,
        )));
    }

    fn emit_failed(&self, queue: &DiagQueue, reason: &str) {
        let _ = self.tx.send(UploadWorkerEvent::Finished(failed_report(
            self.spec.trigger,
            queue,
            reason.to_string(),
            self.current_ap_paused(),
        )));
    }
}

fn cancelled_report(
    trigger: UploadTrigger,
    queue: &DiagQueue,
    ap_left_paused: bool,
) -> UploadFinishReport {
    UploadFinishReport {
        trigger,
        disposition: UploadDisposition::Cancelled,
        queued_flushed: 0,
        remaining_queued: count_queued(queue),
        detail: String::new(),
        error: None,
        ap_left_paused,
    }
}

fn failed_report(
    trigger: UploadTrigger,
    queue: &DiagQueue,
    msg: String,
    ap_left_paused: bool,
) -> UploadFinishReport {
    UploadFinishReport {
        trigger,
        disposition: UploadDisposition::Failed,
        queued_flushed: 0,
        remaining_queued: count_queued(queue),
        detail: String::new(),
        error: Some(msg),
        ap_left_paused,
    }
}
