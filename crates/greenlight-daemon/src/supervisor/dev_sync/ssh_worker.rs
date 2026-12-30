// SPDX-License-Identifier: GPL-3.0-or-later
//! Background parked-only Live SSH Debug worker connecting `AutoOnPark` Home Wi-Fi STA
//! (preferring USB `wlan1`, else pausing `wlan0` AP via `mzd-wifi-ap`), launching standard
//! OpenSSH `sshd` bound strictly to `<sta_ip>:22`, and supervising the ADB-style `SshAuthBroker`.

use super::env::DevSyncEnv;
use super::platform::BoxedWifiPlatform;
use super::sta_helpers::select_sta_candidates;
use greenlight_sync::{
    DEFAULT_HELPER_READ_TIMEOUT_SECS, DevSyncConfig, SavedWifiNetwork, SshAuthBroker,
    SshAuthBrokerConfig, SshAuthDecision, SshAuthLookupMode, SshAuthPrompt, SshDebugConfig,
    SshDebugManager, StaFirewallPolicy, WifiStaController, select_sta_iface,
};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const SSH_POLL_SLICE_MS: u64 = 25;

/// Commands sent from the 60 Hz supervisor into the live SSH debug worker thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SshWorkerCmd {
    OpenAuthWindow(Duration),
    Respond {
        request_id: u64,
        decision: SshAuthDecision,
    },
    Stop,
}

/// Lifecycle and interactive ADB-style SSH approval events emitted back to the 60 Hz supervisor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SshWorkerEvent {
    Active {
        ip_addr: String,
        trusted_ssh_count: u16,
    },
    AuthWindowChanged(u16),
    AuthPrompt(SshAuthPrompt),
    AuthPromptDismissed {
        request_id: u64,
    },
    ConfigUpdated(DevSyncConfig),
    Failed(String),
    Stopped,
}

/// Inputs required to start one parked-only [`LiveSshHandle`].
pub(super) struct LiveSshSpec {
    pub(super) env: DevSyncEnv,
    pub(super) state_dir: PathBuf,
    pub(super) config: DevSyncConfig,
    pub(super) live_usb: bool,
}

/// Non-blocking handle to an active or connecting parked Live SSH Debug session.
pub(super) struct LiveSshHandle {
    sta_iface: String,
    cancel: Arc<AtomicBool>,
    restore_ap: Arc<AtomicBool>,
    ap_left_paused: Arc<AtomicBool>,
    cmd_tx: Sender<SshWorkerCmd>,
    evt_rx: Receiver<SshWorkerEvent>,
    thread: Option<JoinHandle<()>>,
}

impl LiveSshHandle {
    /// Spawn the background `gl-live-ssh` thread for parked `AutoOnPark` Home Wi-Fi SSH debug.
    pub(super) fn spawn(spec: LiveSshSpec) -> Result<Self, String> {
        let ifaces = spec.env.available_wlan_ifaces();
        let sta_iface = select_sta_iface(&spec.env.ap_iface, &ifaces, false);
        let cancel = Arc::new(AtomicBool::new(false));
        let restore_ap = Arc::new(AtomicBool::new(true));
        let ap_left_paused = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (evt_tx, evt_rx) = mpsc::channel();

        let cancel_bg = Arc::clone(&cancel);
        let restore_bg = Arc::clone(&restore_ap);
        let paused_bg = Arc::clone(&ap_left_paused);
        let iface_bg = sta_iface.clone();
        let thread = thread::Builder::new()
            .name("gl-live-ssh".to_string())
            .spawn(move || {
                run_ssh_worker(
                    spec, iface_bg, cancel_bg, restore_bg, paused_bg, cmd_rx, &evt_tx,
                );
            })
            .map_err(|e| format!("spawn live ssh worker: {e}"))?;

        Ok(Self {
            sta_iface,
            cancel,
            restore_ap,
            ap_left_paused,
            cmd_tx,
            evt_rx,
            thread: Some(thread),
        })
    }

    pub(super) fn uses_ap_iface(&self, ap_iface: &str) -> bool {
        self.sta_iface == ap_iface
    }

    pub(super) fn send_cmd(&self, cmd: SshWorkerCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub(super) fn stop_async(&self, restore_ap: bool) {
        self.restore_ap.store(restore_ap, Ordering::Release);
        self.cancel.store(true, Ordering::Release);
        let _ = self.cmd_tx.send(SshWorkerCmd::Stop);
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

fn run_ssh_worker(
    spec: LiveSshSpec,
    sta_iface: String,
    cancel: Arc<AtomicBool>,
    restore_ap: Arc<AtomicBool>,
    ap_left_paused: Arc<AtomicBool>,
    cmd_rx: Receiver<SshWorkerCmd>,
    evt_tx: &Sender<SshWorkerEvent>,
) {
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

    run_ssh_daemon_session(
        SshDaemonCtx {
            spec: &spec,
            sta_iface: &sta_iface,
            sta_ip,
            uses_ap,
            cancel: &cancel,
            restore_ap: &restore_ap,
            ap_left_paused: &ap_left_paused,
            cmd_rx: &cmd_rx,
            evt_tx,
        },
        &mut controller,
    );
}

struct SshDaemonCtx<'a> {
    spec: &'a LiveSshSpec,
    sta_iface: &'a str,
    sta_ip: Ipv4Addr,
    uses_ap: bool,
    cancel: &'a AtomicBool,
    restore_ap: &'a AtomicBool,
    ap_left_paused: &'a AtomicBool,
    cmd_rx: &'a Receiver<SshWorkerCmd>,
    evt_tx: &'a Sender<SshWorkerEvent>,
}

fn run_ssh_daemon_session(
    ctx: SshDaemonCtx<'_>,
    controller: &mut WifiStaController<BoxedWifiPlatform>,
) {
    let broker_cfg = if ctx.spec.live_usb {
        SshAuthBrokerConfig::ephemeral(&ctx.spec.env.ssh_auth_sock_path)
    } else {
        SshAuthBrokerConfig::new(&ctx.spec.env.ssh_auth_sock_path, &ctx.spec.state_dir)
    };
    let broker = match SshAuthBroker::start(broker_cfg) {
        Ok(b) => b,
        Err(e) => {
            finish_ssh_teardown(
                controller,
                ctx.restore_ap.load(Ordering::Acquire),
                ctx.uses_ap,
                ctx.ap_left_paused,
            );
            let _ = ctx
                .evt_tx
                .send(SshWorkerEvent::Failed(format!("SSH auth broker: {e}")));
            return;
        }
    };

    let (host_key_path, auth_lookup) = if ctx.spec.live_usb {
        (
            ctx.spec.env.ssh_runtime_dir.join("ssh_host_ed25519_key"),
            SshAuthLookupMode::EphemeralNoDisk,
        )
    } else {
        (
            ctx.spec.state_dir.join("ssh_host_ed25519_key"),
            SshAuthLookupMode::StateDir(ctx.spec.state_dir.clone()),
        )
    };
    let mut ssh_mgr = SshDebugManager::new(SshDebugConfig {
        runtime_dir: ctx.spec.env.ssh_runtime_dir.clone(),
        host_key_path,
        sshd_bin: ctx.spec.env.sshd_bin.clone(),
        auth_command_bin: ctx.spec.env.auth_command_bin.clone(),
        auth_lookup,
        auth_sock_path: Some(ctx.spec.env.ssh_auth_sock_path.clone()),
        allow_interactive_auth: true,
        port: ctx.spec.env.ssh_port,
    });

    if let Err(e) = ssh_mgr.start(
        ctx.sta_iface,
        ctx.sta_ip,
        &ctx.spec.config.ssh_authorized_keys,
        &ctx.spec.config.ssh_trusted_user_ca_keys,
        controller.platform_mut(),
    ) {
        drop(broker);
        finish_ssh_teardown(
            controller,
            ctx.restore_ap.load(Ordering::Acquire),
            ctx.uses_ap,
            ctx.ap_left_paused,
        );
        let _ = ctx
            .evt_tx
            .send(SshWorkerEvent::Failed(format!("SSH start: {e}")));
        return;
    }

    let trusted_ssh_count = ctx
        .spec
        .config
        .ssh_authorized_keys
        .len()
        .saturating_add(ctx.spec.config.ssh_trusted_user_ca_keys.len())
        .min(u16::MAX as usize) as u16;
    let _ = ctx.evt_tx.send(SshWorkerEvent::Active {
        ip_addr: ctx.sta_ip.to_string(),
        trusted_ssh_count,
    });
    gl_log!(
        "DEV_SYNC_LIVE_SSH_ACTIVE: iface={} ip={} port={} trusted={trusted_ssh_count}",
        ctx.sta_iface,
        ctx.sta_ip,
        ctx.spec.env.ssh_port
    );

    let failed_reason =
        supervise_ssh_loop(&broker, &mut ssh_mgr, ctx.cancel, ctx.cmd_rx, ctx.evt_tx);

    broker.close_authorize_window();
    drop(broker);
    if let Err(e) = ssh_mgr.stop(controller.platform_mut()) {
        gl_warn!("DEV_SYNC_LIVE_SSH_STOP_ERR: {e}");
    }
    finish_ssh_teardown(
        controller,
        ctx.restore_ap.load(Ordering::Acquire),
        ctx.uses_ap,
        ctx.ap_left_paused,
    );
    match failed_reason {
        Some(msg) => {
            let _ = ctx.evt_tx.send(SshWorkerEvent::Failed(msg));
        }
        None => {
            let _ = ctx.evt_tx.send(SshWorkerEvent::Stopped);
        }
    }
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

fn supervise_ssh_loop(
    broker: &SshAuthBroker,
    ssh_mgr: &mut SshDebugManager,
    cancel: &AtomicBool,
    cmd_rx: &Receiver<SshWorkerCmd>,
    evt_tx: &Sender<SshWorkerEvent>,
) -> Option<String> {
    let mut last_window_s = 0u16;
    let mut active_prompt: Option<(u64, Instant)> = None;
    let req_timeout = Duration::from_secs(DEFAULT_HELPER_READ_TIMEOUT_SECS);

    while !cancel.load(Ordering::Acquire) {
        if !drain_ssh_cmds(
            broker,
            cmd_rx,
            evt_tx,
            &mut active_prompt,
            &mut last_window_s,
        ) {
            break;
        }
        while let Ok(prompt) = broker.try_recv_prompt() {
            active_prompt = Some((prompt.request_id, Instant::now()));
            let _ = evt_tx.send(SshWorkerEvent::AuthPrompt(prompt));
        }

        let rem_s = broker
            .authorize_window_remaining()
            .map(|d| {
                d.as_secs()
                    .saturating_add(u64::from(d.subsec_nanos() > 0))
                    .min(u16::MAX as u64) as u16
            })
            .unwrap_or(0);
        if rem_s != last_window_s {
            last_window_s = rem_s;
            let _ = evt_tx.send(SshWorkerEvent::AuthWindowChanged(rem_s));
        }
        if let Some((req_id, arrived_at)) = active_prompt
            && (rem_s == 0 || arrived_at.elapsed() >= req_timeout)
        {
            active_prompt = None;
            let _ = evt_tx.send(SshWorkerEvent::AuthPromptDismissed { request_id: req_id });
        }

        if !ssh_mgr.is_running() {
            if let Some((req_id, _)) = active_prompt.take() {
                let _ = evt_tx.send(SshWorkerEvent::AuthPromptDismissed { request_id: req_id });
            }
            return Some("OpenSSH sshd exited".to_string());
        }
        thread::sleep(Duration::from_millis(SSH_POLL_SLICE_MS));
    }

    if let Some((req_id, _)) = active_prompt.take() {
        let _ = evt_tx.send(SshWorkerEvent::AuthPromptDismissed { request_id: req_id });
    }
    None
}

fn drain_ssh_cmds(
    broker: &SshAuthBroker,
    cmd_rx: &Receiver<SshWorkerCmd>,
    evt_tx: &Sender<SshWorkerEvent>,
    active_prompt: &mut Option<(u64, Instant)>,
    last_window_s: &mut u16,
) -> bool {
    loop {
        match cmd_rx.try_recv() {
            Ok(SshWorkerCmd::OpenAuthWindow(dur)) => {
                broker.open_authorize_window(Some(dur));
                let rem_s = dur.as_secs().min(u16::MAX as u64) as u16;
                *last_window_s = rem_s;
                let _ = evt_tx.send(SshWorkerEvent::AuthWindowChanged(rem_s));
            }
            Ok(SshWorkerCmd::Respond {
                request_id,
                decision,
            }) => {
                if active_prompt.is_some_and(|(id, _)| id == request_id) {
                    *active_prompt = None;
                }
                match broker.respond(request_id, decision) {
                    Ok(Some(updated_cfg)) => {
                        *last_window_s = 0;
                        let _ = evt_tx.send(SshWorkerEvent::ConfigUpdated(updated_cfg));
                        let _ = evt_tx.send(SshWorkerEvent::AuthWindowChanged(0));
                    }
                    Ok(None) => {}
                    Err(e) => {
                        gl_warn!("DEV_SYNC_SSH_RESPOND_ERR: req={request_id} err={e}");
                    }
                }
            }
            Ok(SshWorkerCmd::Stop) | Err(TryRecvError::Disconnected) => return false,
            Err(TryRecvError::Empty) => return true,
        }
    }
}
