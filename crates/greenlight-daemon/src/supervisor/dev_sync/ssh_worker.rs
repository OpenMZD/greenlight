// SPDX-License-Identifier: GPL-3.0-or-later
//! Background parked-only Home Wi-Fi STA worker for Developer SSH Debug: connects an `AutoOnPark`
//! Home Wi-Fi slot (preferring USB `wlan1`, else pausing `wlan0` AP via `mzd-wifi-ap`) and opens
//! TCP `<ssh_port>` in `GREENLIGHT_STA_IN` so the standing all-interface `sshd` (`0.0.0.0:<port>`)
//! is reachable over Home LAN without spawning a duplicate `sshd` or `SshAuthBroker`.

use super::env::DevSyncEnv;
use super::platform::BoxedWifiPlatform;
use super::sta_helpers::{drain_pre_sta_qr, select_sta_candidates};
use greenlight_sync::{
    DevSyncConfig, SavedWifiNetwork, SetupServerHandle, StaFirewallPolicy, WifiStaController,
};
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const SSH_STA_POLL_SLICE_MS: u64 = 25;

/// Lifecycle events emitted by `gl-live-ssh-sta` back to the 60 Hz supervisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SshWorkerEvent {
    Active { ip_addr: String },
    Failed(String),
    Stopped,
}

/// Inputs required to launch one parked Home Wi-Fi STA SSH Debug connection.
pub(super) struct LiveSshSpec {
    pub(super) sta_iface: String,
    pub(super) env: DevSyncEnv,
    pub(super) config: DevSyncConfig,
    /// Preempted/draining `wlan0` Companion handles joined off-thread before STA touches `iw`.
    pub(super) pre_sta_qr_drain: Vec<SetupServerHandle>,
}

/// Non-blocking handle to an active or connecting parked Home Wi-Fi STA lease.
pub(super) struct LiveSshHandle {
    cancel: Arc<AtomicBool>,
    restore_ap: Arc<AtomicBool>,
    ap_left_paused: Arc<AtomicBool>,
    evt_rx: Receiver<SshWorkerEvent>,
    thread: Option<JoinHandle<()>>,
}

impl LiveSshHandle {
    /// Spawn the background `gl-live-ssh-sta` thread for parked `AutoOnPark` Home Wi-Fi STA join.
    pub(super) fn spawn(mut spec: LiveSshSpec) -> Result<Self, (String, Vec<SetupServerHandle>)> {
        let sta_iface = spec.sta_iface.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let restore_ap = Arc::new(AtomicBool::new(true));
        let ap_left_paused = Arc::new(AtomicBool::new(false));
        let qr_slot = Arc::new(Mutex::new(std::mem::take(&mut spec.pre_sta_qr_drain)));
        let qr_slot_bg = Arc::clone(&qr_slot);
        let (evt_tx, evt_rx) = mpsc::channel();

        let cancel_bg = Arc::clone(&cancel);
        let restore_bg = Arc::clone(&restore_ap);
        let paused_bg = Arc::clone(&ap_left_paused);
        let thread = match thread::Builder::new()
            .name("gl-live-ssh-sta".to_string())
            .spawn(move || {
                let qr = std::mem::take(&mut *qr_slot_bg.lock().unwrap_or_else(|e| e.into_inner()));
                run_ssh_sta_worker(
                    spec, qr, sta_iface, cancel_bg, restore_bg, paused_bg, &evt_tx,
                );
            }) {
            Ok(t) => t,
            Err(e) => {
                let leftover =
                    std::mem::take(&mut *qr_slot.lock().unwrap_or_else(|e| e.into_inner()));
                return Err((format!("spawn live ssh sta worker: {e}"), leftover));
            }
        };

        Ok(Self {
            cancel,
            restore_ap,
            ap_left_paused,
            evt_rx,
            thread: Some(thread),
        })
    }

    pub(super) fn stop_async(&self, restore_ap: bool) {
        self.restore_ap.store(restore_ap, Ordering::Release);
        self.cancel.store(true, Ordering::Release);
    }

    pub(super) fn try_recv(&self) -> Result<SshWorkerEvent, TryRecvError> {
        self.evt_rx.try_recv()
    }

    pub(super) fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub(super) fn into_draining_parts(mut self) -> (Option<JoinHandle<()>>, Arc<AtomicBool>) {
        (self.thread.take(), self.ap_left_paused)
    }

    pub(super) fn join_and_drain(mut self, restore_ap: bool) -> (Vec<SshWorkerEvent>, bool) {
        self.stop_async(restore_ap);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        let mut late = Vec::new();
        while let Ok(ev) = self.evt_rx.try_recv() {
            late.push(ev);
        }
        (late, self.ap_left_paused.load(Ordering::Acquire))
    }

    pub(super) fn join_blocking(mut self, restore_ap: bool) {
        self.stop_async(restore_ap);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

fn run_ssh_sta_worker(
    spec: LiveSshSpec,
    pre_sta_qr_drain: Vec<SetupServerHandle>,
    sta_iface: String,
    cancel: Arc<AtomicBool>,
    restore_ap: Arc<AtomicBool>,
    ap_left_paused: Arc<AtomicBool>,
    evt_tx: &Sender<SshWorkerEvent>,
) {
    drain_pre_sta_qr(pre_sta_qr_drain);
    if cancel.load(Ordering::Acquire) {
        let _ = evt_tx.send(SshWorkerEvent::Stopped);
        return;
    }
    let eligible = spec.config.networks_for_park_auto();
    if eligible.is_empty() {
        let _ = evt_tx.send(SshWorkerEvent::Failed(
            "Add an Auto on Park Wi-Fi slot first".to_string(),
        ));
        return;
    }
    let candidates =
        select_sta_candidates(&spec.config, &spec.env, eligible, &sta_iface, true, &cancel);
    if cancel.load(Ordering::Acquire) {
        let _ = evt_tx.send(SshWorkerEvent::Stopped);
        return;
    }
    if candidates.is_empty() {
        let _ = evt_tx.send(SshWorkerEvent::Failed(
            "Auto Wi-Fi not in range".to_string(),
        ));
        return;
    }

    let mut controller =
        WifiStaController::new(BoxedWifiPlatform((spec.env.wifi_platform_factory)(
            Arc::clone(&cancel),
        )))
        .with_ap_iface(&spec.env.ap_iface)
        .with_wpa_conf_path(&spec.env.wpa_conf_path);
    let uses_ap = sta_iface == spec.env.ap_iface;

    let (lease_res, attempted_sta) =
        connect_ssh_sta(&mut controller, &candidates, &sta_iface, &spec.env, &cancel);
    let lease = match lease_res {
        Ok(Some(lease)) => lease,
        Ok(None) => {
            if attempted_sta {
                finish_ssh_teardown(
                    &mut controller,
                    restore_ap.load(Ordering::Acquire),
                    uses_ap,
                    &ap_left_paused,
                );
            }
            let _ = evt_tx.send(SshWorkerEvent::Stopped);
            return;
        }
        Err(msg) => {
            if attempted_sta {
                finish_ssh_teardown(
                    &mut controller,
                    restore_ap.load(Ordering::Acquire),
                    uses_ap,
                    &ap_left_paused,
                );
            }
            let _ = evt_tx.send(SshWorkerEvent::Failed(msg));
            return;
        }
    };

    let Ok(sta_ip) = lease.ipv4_addr.parse::<Ipv4Addr>() else {
        finish_ssh_teardown(
            &mut controller,
            restore_ap.load(Ordering::Acquire),
            uses_ap,
            &ap_left_paused,
        );
        let _ = evt_tx.send(SshWorkerEvent::Failed(format!(
            "Invalid STA IPv4 {}",
            lease.ipv4_addr
        )));
        return;
    };

    if let Err(e) = controller.set_ssh_inbound(Some(spec.env.ssh_port)) {
        finish_ssh_teardown(
            &mut controller,
            restore_ap.load(Ordering::Acquire),
            uses_ap,
            &ap_left_paused,
        );
        let _ = evt_tx.send(SshWorkerEvent::Failed(format!("SSH firewall: {e}")));
        return;
    }

    gl_log!(
        "DEV_SYNC_LIVE_SSH_STA_ACTIVE: iface={sta_iface} ip={sta_ip} port={}",
        spec.env.ssh_port
    );
    let _ = evt_tx.send(SshWorkerEvent::Active {
        ip_addr: sta_ip.to_string(),
    });

    while !cancel.load(Ordering::Acquire) {
        thread::sleep(Duration::from_millis(SSH_STA_POLL_SLICE_MS));
    }

    if let Err(e) = controller.set_ssh_inbound(None) {
        gl_warn!("DEV_SYNC_LIVE_SSH_FW_CLOSE_ERR: {e}");
    }
    finish_ssh_teardown(
        &mut controller,
        restore_ap.load(Ordering::Acquire),
        uses_ap,
        &ap_left_paused,
    );
    let _ = evt_tx.send(SshWorkerEvent::Stopped);
}

fn finish_ssh_teardown(
    controller: &mut WifiStaController<BoxedWifiPlatform>,
    restore_ap: bool,
    uses_ap: bool,
    ap_left_paused: &AtomicBool,
) {
    let res = if restore_ap {
        controller.teardown_and_restore_ap()
    } else {
        controller.teardown_for_sleep()
    };
    if let Err(e) = res {
        gl_warn!("DEV_SYNC_LIVE_SSH_TEARDOWN_ERR: restore_ap={restore_ap} err={e}");
    }
    if uses_ap && !restore_ap {
        ap_left_paused.store(true, Ordering::Release);
    }
}

fn connect_ssh_sta(
    controller: &mut WifiStaController<BoxedWifiPlatform>,
    candidates: &[SavedWifiNetwork],
    sta_iface: &str,
    env: &DevSyncEnv,
    cancel: &AtomicBool,
) -> (Result<Option<greenlight_sync::StaLease>, String>, bool) {
    let mut last_err = None;
    let mut attempted_sta = false;
    for net in candidates {
        if cancel.load(Ordering::Acquire) {
            return (Ok(None), attempted_sta);
        }
        attempted_sta = true;
        match controller.connect_saved_network(
            net,
            sta_iface,
            "US",
            StaFirewallPolicy::default(),
            env.assoc_timeout,
            env.dhcp_timeout,
        ) {
            Ok(lease) => return (Ok(Some(lease)), true),
            Err(e) => {
                gl_warn!(
                    "DEV_SYNC_SSH_STA_MISS: slot={} ssid={} err={e}",
                    net.id,
                    net.ssid
                );
                last_err = Some(e.to_string());
            }
        }
    }
    if cancel.load(Ordering::Acquire) {
        return (Ok(None), attempted_sta);
    }
    (
        Err(last_err
            .map(|s| s.chars().take(48).collect())
            .unwrap_or_else(|| "Wi-Fi connection failed".to_string())),
        attempted_sta,
    )
}
