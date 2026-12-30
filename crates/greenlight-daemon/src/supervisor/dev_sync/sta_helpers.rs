// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared STA candidate selection, `DiagQueue` drain/enqueue helpers, and non-blocking
//! `ApRestoreHandle` (ACC-ON `wlan0` AP recovery after sleep teardown).

use super::env::DevSyncEnv;
use greenlight_sync::{
    DEFAULT_SNTP_TOTAL_TIMEOUT, DevSyncConfig, DiagQueue, DiagQueueGate,
    MAX_UPLOAD_TOTAL_TIMEOUT_SECS, SavedWifiNetwork, SetupServerHandle, SntpSyncOutcome,
    sync_clock_if_unsynced,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const CANCEL_SLEEP_SLICE_MS: u64 = 20;

/// Non-blocking worker restoring `ap_iface` (`mzd-wifi-ap resume`) when ACC turns back ON after
/// a sleep teardown (`teardown_for_sleep()`) left `wlan0` down and `wifi-ap-sta-paused` present.
pub(super) struct ApRestoreHandle {
    cancel: Arc<AtomicBool>,
    rx: Receiver<Result<(), String>>,
    thread: Option<JoinHandle<()>>,
}

impl ApRestoreHandle {
    pub(super) fn spawn(env: DevSyncEnv) -> Result<Self, String> {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("gl-ap-restore".to_string())
            .spawn(move || {
                let mut plat = (env.wifi_platform_factory)(cancel_bg);
                let res = plat
                    .restore_ap_mode(&env.ap_iface)
                    .map_err(|e| e.to_string());
                let _ = tx.send(res);
            })
            .map_err(|e| format!("spawn ap restore worker: {e}"))?;
        Ok(Self {
            cancel,
            rx,
            thread: Some(thread),
        })
    }

    pub(super) fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub(super) fn try_recv(&self) -> Result<Result<(), String>, TryRecvError> {
        self.rx.try_recv()
    }

    pub(super) fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub(super) fn into_join_handle(mut self) -> Option<JoinHandle<()>> {
        self.thread.take()
    }

    pub(super) fn join_and_recv(mut self) -> Option<Result<(), String>> {
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        self.rx.try_recv().ok()
    }

    pub(super) fn join_blocking(mut self) {
        self.cancel();
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

/// Wait on a background STA worker thread for any preempted or draining `wlan0` Companion
/// `SetupServerHandle`s to finish cancelling any in-flight transient `scan0` VIF and exit
/// strictly before touching `iw` or `mzd-wifi-ap`.
pub(super) fn drain_pre_sta_qr(handles: Vec<SetupServerHandle>) {
    for handle in handles {
        handle.shutdown();
    }
}

/// Cold-boot 1970 RTC fallback: strictly when wall clock `< 2025-01-01`, attempt a bounded
/// `<= 2 s` UDP SNTP sync over the active STA link before TLS verification; non-fatal on error.
pub(super) fn maybe_sync_unsynced_clock(deadline: Instant, cancel: &AtomicBool) {
    let rem = deadline.saturating_duration_since(Instant::now());
    // Preserve at least 3 s for bundle + TLS upload so SNTP never starves the hold budget.
    let available = rem.saturating_sub(Duration::from_secs(3));
    if available < Duration::from_millis(500) {
        return;
    }
    let budget = DEFAULT_SNTP_TOTAL_TIMEOUT.min(available);
    match sync_clock_if_unsynced(budget, cancel) {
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

pub(super) fn select_sta_candidates(
    cfg: &DevSyncConfig,
    env: &DevSyncEnv,
    eligible: Vec<SavedWifiNetwork>,
    sta_iface: &str,
    acc_off_or_auto_only: bool,
    cancel: &AtomicBool,
) -> Vec<SavedWifiNetwork> {
    if cancel.load(Ordering::Acquire) {
        return Vec::new();
    }
    let visible = if let Some(ref scanner) = env.sta_wifi_scanner {
        scanner(sta_iface, cancel)
    } else if let Some(ref scanner) = env.wifi_scanner {
        scanner()
    } else {
        return eligible;
    };
    if cancel.load(Ordering::Acquire) {
        return Vec::new();
    }
    if visible.is_empty() {
        return eligible;
    }
    cfg.match_visible_networks(&visible, acc_off_or_auto_only)
}

pub(super) fn drain_diag_queue(
    queue: &DiagQueue,
    gate: DiagQueueGate,
    cfg: &DevSyncConfig,
    env: &DevSyncEnv,
    deadline: Instant,
    cancel: &Arc<AtomicBool>,
) -> usize {
    let Ok(items) = queue.list_queued() else {
        return 0;
    };
    let base_url = cfg.effective_upload_url();
    let token = cfg.upload_bearer_token.as_deref();
    let mut flushed = 0usize;
    for item in items {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem < Duration::from_secs(2) {
            break;
        }
        let Ok(bytes) = queue.read_bundle(&item.filename) else {
            continue;
        };
        let bundle_timeout = rem.clamp(
            Duration::from_secs(2),
            Duration::from_secs(MAX_UPLOAD_TOTAL_TIMEOUT_SECS),
        );
        let mut uploader = (env.uploader_factory)(cfg, env, bundle_timeout, Arc::clone(cancel));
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

pub(super) fn enqueue_bundle_logged(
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

pub(super) fn sleep_cancelable(dur: Duration, cancel: &AtomicBool) -> bool {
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

pub(super) fn count_queued(queue: &DiagQueue) -> u8 {
    queue
        .list_queued()
        .map(|v| v.len().min(u8::MAX as usize) as u8)
        .unwrap_or(0)
}

pub(super) fn short_wifi_error(raw: &str) -> String {
    if raw.contains("association") || raw.contains("Association") {
        "Wi-Fi association failed".to_string()
    } else if raw.contains("DHCP") {
        "Wi-Fi DHCP failed".to_string()
    } else {
        raw.chars().take(48).collect()
    }
}

pub(super) fn short_upload_error(raw: &str) -> String {
    if raw.contains("TLS") || raw.contains("cert") {
        "TLS certificate error".to_string()
    } else if raw.contains("timeout") || raw.contains("timed out") {
        "Upload timed out".to_string()
    } else {
        raw.chars().take(48).collect()
    }
}
