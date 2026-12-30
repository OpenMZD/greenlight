// SPDX-License-Identifier: GPL-3.0-or-later
//! Interface-agnostic standing OpenSSH `sshd` (`0.0.0.0:<port>`) + ADB-style `SshAuthBroker`
//! supervisor for Developer Mode.
//!
//! Decoupled from Home Wi-Fi STA so pre-approved SSH keys and User CAs work immediately across
//! `eth0`, CarPlay AP (`192.168.100.1`), Home STA, and `wlan1` whenever Developer Mode is on,
//! while interactive 60 s Authorize Windows remain strictly parked & awake only.

use super::env::DevSyncEnv;
use super::net_ifaces::Eth0DhcpSupervisor;
use greenlight_kodo::state::{KodoInput, StackStr};
use greenlight_sync::{
    DEFAULT_HELPER_READ_TIMEOUT_SECS, DevSyncConfig, SshAuthBroker, SshAuthBrokerConfig,
    SshAuthDecision, SshAuthLookupMode, SshAuthPrompt, SshDebugConfig, SshDebugManager,
};
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const STANDING_POLL_SLICE_MS: u64 = 25;

/// Commands routed from the 60 Hz supervisor into the standing SSH supervisor thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StandingSshCmd {
    OpenAuthWindow(Duration),
    CloseAuthWindow,
    Respond {
        request_id: u64,
        decision: SshAuthDecision,
    },
    Stop,
}

/// Lifecycle & interactive approval events emitted by `gl-standing-ssh` back to `DevSyncController`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum StandingSshEvent {
    Ready,
    AuthWindowChanged(u16),
    AuthPrompt(SshAuthPrompt),
    AuthPromptDismissed { request_id: u64 },
    ConfigUpdated(DevSyncConfig),
    Failed(String),
    Stopped,
}

/// Launch inputs for [`StandingSshHandle`].
pub(super) struct StandingSshSpec {
    pub(super) env: DevSyncEnv,
    pub(super) state_dir: PathBuf,
    pub(super) live_usb: bool,
    pub(super) initial_auth_window: Option<Duration>,
    /// Pre-seeded RAM-only session keys/CAs on Live-USB Try restarts (`live_usb == true`).
    pub(super) ephemeral_seed: Option<DevSyncConfig>,
}

/// Non-blocking handle to the background `gl-standing-ssh` supervisor thread.
pub(super) struct StandingSshHandle {
    cancel: Arc<AtomicBool>,
    cmd_tx: Sender<StandingSshCmd>,
    evt_rx: Receiver<StandingSshEvent>,
    thread: Option<JoinHandle<()>>,
}

impl StandingSshHandle {
    pub(super) fn spawn(spec: StandingSshSpec) -> Result<Self, String> {
        let cancel = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (evt_tx, evt_rx) = mpsc::channel();
        let cancel_bg = Arc::clone(&cancel);
        let thread = thread::Builder::new()
            .name("gl-standing-ssh".to_string())
            .spawn(move || run_standing_ssh(spec, cancel_bg, cmd_rx, &evt_tx))
            .map_err(|e| format!("spawn standing ssh worker: {e}"))?;
        Ok(Self {
            cancel,
            cmd_tx,
            evt_rx,
            thread: Some(thread),
        })
    }

    pub(super) fn send_cmd(&self, cmd: StandingSshCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub(super) fn stop_async(&self) {
        self.cancel.store(true, Ordering::Release);
        let _ = self.cmd_tx.send(StandingSshCmd::Stop);
    }

    pub(super) fn try_recv(&self) -> Result<StandingSshEvent, TryRecvError> {
        self.evt_rx.try_recv()
    }

    pub(super) fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub(super) fn into_join_handle(mut self) -> Option<JoinHandle<()>> {
        self.thread.take()
    }

    pub(super) fn join_and_drain(mut self) -> Vec<StandingSshEvent> {
        self.stop_async();
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        let mut late = Vec::new();
        while let Ok(ev) = self.evt_rx.try_recv() {
            late.push(ev);
        }
        late
    }

    pub(super) fn join_blocking(mut self) {
        self.stop_async();
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

/// Active standing SSH supervisor track owned inside [`StandingSshState`].
pub(super) struct StandingSshTrack {
    pub(super) handle: StandingSshHandle,
    pub(super) state_dir: PathBuf,
    pub(super) live_usb: bool,
    pub(super) ready: bool,
    pub(super) auth_window_s: u16,
    pub(super) pending_prompt: Option<(u64, bool)>,
}

/// Cohesive standing SSH, reachable-IP, and `eth0` DHCP state owned by [`super::DevSyncController`].
pub(super) struct StandingSshState {
    pub(super) active: Option<StandingSshTrack>,
    pub(super) draining: Option<JoinHandle<()>>,
    pub(super) pending_auth_window_secs: Option<u16>,
    pub(super) allow_once_hold_until: Option<Instant>,
    /// Session-only RAM store of ADB-approved keys/CAs on Live-USB Try so standing SSH restarts
    /// (Dev Mode Off -> On, cancelled shutdown wake, crash recovery) re-seed cleanly with 0 disk I/O.
    pub(super) ephemeral_ssh_keys: Vec<String>,
    pub(super) ephemeral_ssh_cas: Vec<String>,
    pub(super) last_live_usb: bool,
    pub(super) shutdown_inhibited: bool,
    pub(super) last_start_failure_at: Option<Instant>,
    pub(super) last_error: Option<String>,
    pub(super) last_sta_error: Option<String>,
    pub(super) last_auth_error: Option<String>,
    pub(super) last_reachable_ips: String,
    pub(super) last_ip_poll_at: Option<Instant>,
    pub(super) eth0_dhcp: Eth0DhcpSupervisor,
}

impl StandingSshState {
    pub(super) fn new() -> Self {
        Self {
            active: None,
            draining: None,
            pending_auth_window_secs: None,
            allow_once_hold_until: None,
            ephemeral_ssh_keys: Vec::new(),
            ephemeral_ssh_cas: Vec::new(),
            last_live_usb: false,
            shutdown_inhibited: false,
            last_start_failure_at: None,
            last_error: None,
            last_sta_error: None,
            last_auth_error: None,
            last_reachable_ips: String::new(),
            last_ip_poll_at: None,
            eth0_dhcp: Eth0DhcpSupervisor::new(),
        }
    }

    pub(super) fn ephemeral_trusted_count(&self) -> u16 {
        self.ephemeral_ssh_keys
            .len()
            .saturating_add(self.ephemeral_ssh_cas.len())
            .min(u16::MAX as usize) as u16
    }

    pub(super) fn ephemeral_seed_config(&self) -> Option<DevSyncConfig> {
        if self.ephemeral_ssh_keys.is_empty() && self.ephemeral_ssh_cas.is_empty() {
            return None;
        }
        let mut cfg = DevSyncConfig::default();
        cfg.ssh_authorized_keys = self.ephemeral_ssh_keys.clone();
        cfg.ssh_trusted_user_ca_keys = self.ephemeral_ssh_cas.clone();
        Some(cfg)
    }

    pub(super) fn clear_ephemeral_trust(&mut self) {
        self.ephemeral_ssh_keys.clear();
        self.ephemeral_ssh_cas.clear();
    }

    pub(super) fn reap_draining(&mut self) {
        if self.draining.as_ref().is_some_and(JoinHandle::is_finished)
            && let Some(h) = self.draining.take()
        {
            let _ = h.join();
        }
        self.eth0_dhcp.reap_if_finished();
    }

    pub(super) fn is_draining(&self) -> bool {
        self.draining.is_some() || self.eth0_dhcp.is_running()
    }

    pub(super) fn shutdown_blocking(&mut self) {
        if let Some(track) = self.active.take() {
            track.handle.join_blocking();
        }
        if let Some(h) = self.draining.take() {
            let _ = h.join();
        }
        self.eth0_dhcp.shutdown_blocking();
    }
}

fn run_standing_ssh(
    spec: StandingSshSpec,
    cancel: Arc<AtomicBool>,
    cmd_rx: Receiver<StandingSshCmd>,
    evt_tx: &Sender<StandingSshEvent>,
) {
    let broker_cfg = if spec.live_usb {
        let cfg = SshAuthBrokerConfig::ephemeral(&spec.env.ssh_auth_sock_path);
        match spec.ephemeral_seed {
            Some(seed) => cfg.with_initial_ephemeral_cfg(seed),
            None => cfg,
        }
    } else {
        SshAuthBrokerConfig::new(&spec.env.ssh_auth_sock_path, &spec.state_dir)
    };
    let broker = match SshAuthBroker::start(broker_cfg) {
        Ok(b) => b,
        Err(e) => {
            let _ = evt_tx.send(StandingSshEvent::Failed(format!("SSH auth broker: {e}")));
            return;
        }
    };

    let mut last_window_s = 0u16;
    if let Some(dur) = spec.initial_auth_window {
        broker.open_authorize_window(Some(dur));
        last_window_s = dur.as_secs().min(u16::MAX as u64) as u16;
        let _ = evt_tx.send(StandingSshEvent::AuthWindowChanged(last_window_s));
    }

    let (host_key_path, auth_lookup) = if spec.live_usb {
        (
            spec.env.ssh_runtime_dir.join("ssh_host_ed25519_key"),
            SshAuthLookupMode::EphemeralNoDisk,
        )
    } else {
        (
            spec.state_dir.join("ssh_host_ed25519_key"),
            SshAuthLookupMode::StateDir(spec.state_dir.clone()),
        )
    };
    let mut ssh_mgr = SshDebugManager::new(SshDebugConfig {
        runtime_dir: spec.env.ssh_runtime_dir.clone(),
        host_key_path,
        sshd_bin: spec.env.sshd_bin.clone(),
        auth_command_bin: spec.env.auth_command_bin.clone(),
        auth_lookup,
        auth_sock_path: Some(spec.env.ssh_auth_sock_path.clone()),
        allow_interactive_auth: true,
        port: spec.env.ssh_port,
    });

    // AuthorizedKeysCommand (`greenlightd ssh-auth`) is the single authoritative key/CA source,
    // so static authorized_keys stays empty 0600 and key additions/deletions take effect at 0 ms
    // with zero sshd restarts.
    if let Err(e) = ssh_mgr.start_standing(Ipv4Addr::UNSPECIFIED, &[], &[]) {
        drop(broker);
        let _ = evt_tx.send(StandingSshEvent::Failed(format!("SSH start: {e}")));
        return;
    }

    gl_log!(
        "DEV_SYNC_STANDING_SSH_ACTIVE: bind=0.0.0.0:{} live_usb={}",
        spec.env.ssh_port,
        spec.live_usb
    );
    let _ = evt_tx.send(StandingSshEvent::Ready);

    let failed_reason = supervise_standing_loop(
        &broker,
        &mut ssh_mgr,
        &cancel,
        &cmd_rx,
        evt_tx,
        &mut last_window_s,
    );

    broker.close_authorize_window();
    drop(broker);
    ssh_mgr.stop_standing();
    match failed_reason {
        Some(msg) => {
            let _ = evt_tx.send(StandingSshEvent::Failed(msg));
        }
        None => {
            let _ = evt_tx.send(StandingSshEvent::Stopped);
        }
    }
}

fn supervise_standing_loop(
    broker: &SshAuthBroker,
    ssh_mgr: &mut SshDebugManager,
    cancel: &AtomicBool,
    cmd_rx: &Receiver<StandingSshCmd>,
    evt_tx: &Sender<StandingSshEvent>,
    last_window_s: &mut u16,
) -> Option<String> {
    let mut active_prompt: Option<(u64, Instant)> = None;
    let req_timeout = Duration::from_secs(DEFAULT_HELPER_READ_TIMEOUT_SECS);

    while !cancel.load(Ordering::Acquire) {
        if !drain_standing_cmds(broker, cmd_rx, evt_tx, &mut active_prompt, last_window_s) {
            break;
        }
        while let Ok(prompt) = broker.try_recv_prompt() {
            active_prompt = Some((prompt.request_id, Instant::now()));
            let _ = evt_tx.send(StandingSshEvent::AuthPrompt(prompt));
        }

        let rem_s = broker
            .authorize_window_remaining()
            .map(|d| {
                d.as_secs()
                    .saturating_add(u64::from(d.subsec_nanos() > 0))
                    .min(u16::MAX as u64) as u16
            })
            .unwrap_or(0);
        if rem_s != *last_window_s {
            *last_window_s = rem_s;
            let _ = evt_tx.send(StandingSshEvent::AuthWindowChanged(rem_s));
        }
        if let Some((req_id, arrived_at)) = active_prompt
            && (rem_s == 0 || arrived_at.elapsed() >= req_timeout)
        {
            active_prompt = None;
            let _ = evt_tx.send(StandingSshEvent::AuthPromptDismissed { request_id: req_id });
        }

        if !ssh_mgr.is_running() {
            if let Some((req_id, _)) = active_prompt.take() {
                let _ = evt_tx.send(StandingSshEvent::AuthPromptDismissed { request_id: req_id });
            }
            return Some("OpenSSH sshd exited".to_string());
        }
        thread::sleep(Duration::from_millis(STANDING_POLL_SLICE_MS));
    }

    if let Some((req_id, _)) = active_prompt.take() {
        let _ = evt_tx.send(StandingSshEvent::AuthPromptDismissed { request_id: req_id });
    }
    None
}

fn drain_standing_cmds(
    broker: &SshAuthBroker,
    cmd_rx: &Receiver<StandingSshCmd>,
    evt_tx: &Sender<StandingSshEvent>,
    active_prompt: &mut Option<(u64, Instant)>,
    last_window_s: &mut u16,
) -> bool {
    loop {
        match cmd_rx.try_recv() {
            Ok(StandingSshCmd::OpenAuthWindow(dur)) => {
                broker.open_authorize_window(Some(dur));
                let rem_s = dur.as_secs().min(u16::MAX as u64) as u16;
                *last_window_s = rem_s;
                let _ = evt_tx.send(StandingSshEvent::AuthWindowChanged(rem_s));
            }
            Ok(StandingSshCmd::CloseAuthWindow) => {
                broker.close_authorize_window();
                if let Some((req_id, _)) = active_prompt.take() {
                    let _ =
                        evt_tx.send(StandingSshEvent::AuthPromptDismissed { request_id: req_id });
                }
                if *last_window_s != 0 {
                    *last_window_s = 0;
                    let _ = evt_tx.send(StandingSshEvent::AuthWindowChanged(0));
                }
            }
            Ok(StandingSshCmd::Respond {
                request_id,
                decision,
            }) => {
                if active_prompt.is_some_and(|(id, _)| id == request_id) {
                    *active_prompt = None;
                }
                match broker.respond(request_id, decision) {
                    Ok(Some(updated_cfg)) => {
                        *last_window_s = 0;
                        let _ = evt_tx.send(StandingSshEvent::ConfigUpdated(updated_cfg));
                        let _ = evt_tx.send(StandingSshEvent::AuthWindowChanged(0));
                    }
                    Ok(None) => {}
                    Err(e) => {
                        gl_warn!("DEV_SYNC_SSH_RESPOND_ERR: req={request_id} err={e}");
                    }
                }
            }
            Ok(StandingSshCmd::Stop) | Err(TryRecvError::Disconnected) => return false,
            Err(TryRecvError::Empty) => return true,
        }
    }
}

pub(super) fn ssh_prompt_to_kodo_input(prompt: &SshAuthPrompt) -> KodoInput {
    let display_fp = if prompt.is_certificate {
        prompt
            .ca_fingerprint
            .as_deref()
            .unwrap_or(&prompt.fingerprint)
    } else {
        prompt.fingerprint.as_str()
    };
    let principal_hint = if prompt.is_certificate {
        let key_id = prompt.cert_key_id.as_deref().unwrap_or("").trim();
        let principals = prompt.cert_principals.join(",");
        match (key_id.is_empty(), principals.is_empty()) {
            (false, false) => format!("{key_id} ({principals})"),
            (false, true) => key_id.to_string(),
            (true, false) => principals,
            (true, true) => prompt.user.clone(),
        }
    } else {
        prompt.user.clone()
    };
    KodoInput::DevSshAuthPrompt {
        request_id: prompt.request_id,
        is_ca_cert: prompt.is_certificate,
        key_type: StackStr::from_str_trunc(&prompt.key_type),
        fingerprint: StackStr::from_str_trunc(display_fp),
        principal_hint: StackStr::from_str_trunc(&principal_hint),
    }
}
