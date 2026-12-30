// SPDX-License-Identifier: GPL-3.0-or-later
//! Server-side ADB-style SSH authorization broker listening on a `0600` Unix domain socket
//! (`/run/greenlight/ssh-auth.sock`), enforcing a bounded 60 s Authorize Window and max 1
//! in-flight prompt.

use super::helper::{DEFAULT_HELPER_READ_TIMEOUT_SECS, find_saved_authorized_line};
use super::persist::{build_allow_line, persist_ca_and_build_reply, persist_key_and_build_reply};
use super::{
    BrokerRequest, BrokerResponse, MAX_IPC_LINE_BYTES, SshAuthDecision, SshAuthError,
    SshAuthPrompt, validate_and_build_prompt,
};
use crate::config::DevSyncConfig;
use crate::wifi::ensure_secure_dir;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Default `0600` Unix socket path bridging `sshd` `AuthorizedKeysCommand` to `greenlight-daemon`.
pub const DEFAULT_SSH_AUTH_SOCK_PATH: &str = "/run/greenlight/ssh-auth.sock";

/// Default bounded ADB-style SSH Authorize Window duration (60 s).
pub const DEFAULT_AUTHORIZE_WINDOW_SECS: u64 = 60;

/// Default single-use grace TTL (10 s) bridging OpenSSH's 2-phase `AuthorizedKeysCommand` calls
/// (public-key probe followed ~50-200 ms later by the signed auth request) after one `AllowOnce`.
pub const DEFAULT_ALLOW_ONCE_GRACE_SECS: u64 = 10;

const ACCEPT_POLL_MS: u64 = 25;
const CLIENT_IO_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_CONCURRENT_CLIENTS: usize = 8;

/// Configuration for [`SshAuthBroker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshAuthBrokerConfig {
    pub sock_path: PathBuf,
    /// Persistent directory storing `dev-sync.json`, or `None` for RAM-only Live-USB Try mode
    /// (zero disk writes on `AlwaysAllow` / `TrustCa`).
    pub state_dir: Option<PathBuf>,
    pub default_window: Duration,
    pub max_wait_per_request: Duration,
    /// Single-use grace TTL allowing OpenSSH's signed-auth second `AuthorizedKeysCommand` call to
    /// complete without popping a duplicate modal after `AllowOnce` approves the initial probe.
    pub allow_once_grace: Duration,
    /// Optional pre-seeded in-memory SSH keys/CAs for ephemeral (`state_dir == None`) restarts.
    pub initial_ephemeral_cfg: Option<DevSyncConfig>,
}

impl SshAuthBrokerConfig {
    pub fn new(sock_path: impl Into<PathBuf>, state_dir: impl Into<PathBuf>) -> Self {
        Self {
            sock_path: sock_path.into(),
            state_dir: Some(state_dir.into()),
            default_window: Duration::from_secs(DEFAULT_AUTHORIZE_WINDOW_SECS),
            max_wait_per_request: Duration::from_secs(DEFAULT_HELPER_READ_TIMEOUT_SECS),
            allow_once_grace: Duration::from_secs(DEFAULT_ALLOW_ONCE_GRACE_SECS),
            initial_ephemeral_cfg: None,
        }
    }

    /// Ephemeral RAM-only broker configuration for Live-USB Try sessions (zero disk writes).
    pub fn ephemeral(sock_path: impl Into<PathBuf>) -> Self {
        Self {
            sock_path: sock_path.into(),
            state_dir: None,
            default_window: Duration::from_secs(DEFAULT_AUTHORIZE_WINDOW_SECS),
            max_wait_per_request: Duration::from_secs(DEFAULT_HELPER_READ_TIMEOUT_SECS),
            allow_once_grace: Duration::from_secs(DEFAULT_ALLOW_ONCE_GRACE_SECS),
            initial_ephemeral_cfg: None,
        }
    }

    /// Pre-seed the broker's in-memory session store (`state_dir == None`) across standing SSH
    /// restarts without writing to disk.
    pub fn with_initial_ephemeral_cfg(mut self, cfg: DevSyncConfig) -> Self {
        self.initial_ephemeral_cfg = Some(cfg);
        self
    }
}

struct PendingApproval {
    prompt: SshAuthPrompt,
    reply_tx: SyncSender<BrokerResponse>,
}

struct AllowOnceGrace {
    user: String,
    key_type: String,
    key_blob_b64: String,
    authorized_line: String,
    expires_at: Instant,
}

struct BrokerInner {
    window_deadline: Option<Instant>,
    pending: Option<PendingApproval>,
    /// In-memory session store for ephemeral Live-USB Try approvals (`state_dir == None`) so
    /// subsequent `ssh`/`scp` logins in the same session succeed immediately after the window closes.
    ephemeral_cfg: DevSyncConfig,
    /// Single-use, short-lived grace entry for OpenSSH's 2-phase probe -> signed auth sequence
    /// after `SshAuthDecision::AllowOnce` (zero disk writes; consumed on first exact match).
    allow_once_grace: Option<AllowOnceGrace>,
}

/// Reusable daemon-side ADB-style SSH authorization broker listening on a `0600` Unix socket.
pub struct SshAuthBroker {
    sock_path: PathBuf,
    state_dir: Option<PathBuf>,
    default_window: Duration,
    allow_once_grace: Duration,
    inner: Arc<Mutex<BrokerInner>>,
    cancel: Arc<AtomicBool>,
    prompt_rx: Receiver<SshAuthPrompt>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for SshAuthBroker {
    fn drop(&mut self) {
        self.close_authorize_window();
        self.cancel.store(true, Ordering::Release);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.sock_path);
    }
}

impl SshAuthBroker {
    /// Bind a `0600` Unix socket at `config.sock_path` and launch the broker accept thread.
    pub fn start(config: SshAuthBrokerConfig) -> Result<Self, SshAuthError> {
        if let Some(parent) = config.sock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            ensure_secure_dir(parent)
                .map_err(|e| SshAuthError::Io(format!("secure sock dir: {e}")))?;
        }
        let _ = fs::remove_file(&config.sock_path);

        let listener = UnixListener::bind(&config.sock_path)
            .map_err(|e| SshAuthError::Io(format!("bind {}: {e}", config.sock_path.display())))?;
        fs::set_permissions(&config.sock_path, fs::Permissions::from_mode(0o600)).map_err(|e| {
            SshAuthError::Io(format!("chmod 0600 {}: {e}", config.sock_path.display()))
        })?;
        listener
            .set_nonblocking(true)
            .map_err(|e| SshAuthError::Io(format!("set_nonblocking: {e}")))?;

        let inner = Arc::new(Mutex::new(BrokerInner {
            window_deadline: None,
            pending: None,
            ephemeral_cfg: config.initial_ephemeral_cfg.unwrap_or_default(),
            allow_once_grace: None,
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let (prompt_tx, prompt_rx) = mpsc::channel();
        let next_req_id = Arc::new(AtomicU64::new(1));

        let inner_bg = Arc::clone(&inner);
        let cancel_bg = Arc::clone(&cancel);
        let max_wait = config.max_wait_per_request;

        let thread = thread::Builder::new()
            .name("gl-ssh-auth".to_string())
            .spawn(move || {
                run_broker_loop(
                    listener,
                    inner_bg,
                    cancel_bg,
                    prompt_tx,
                    next_req_id,
                    max_wait,
                );
            })
            .map_err(|e| SshAuthError::Io(format!("spawn broker thread: {e}")))?;

        Ok(Self {
            sock_path: config.sock_path,
            state_dir: config.state_dir,
            default_window: config.default_window,
            allow_once_grace: config.allow_once_grace,
            inner,
            cancel,
            prompt_rx,
            thread: Some(thread),
        })
    }

    pub fn sock_path(&self) -> &Path {
        &self.sock_path
    }

    /// Open (or renew) the bounded Authorize Window (defaults to 60 s).
    pub fn open_authorize_window(&self, duration: Option<Duration>) {
        let dur = duration.unwrap_or(self.default_window);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.window_deadline = Some(Instant::now() + dur);
    }

    /// Immediately close the Authorize Window and reject any pending interactive approval
    /// (call on Reverse entry, unpark, timer expiry, or user cancel).
    pub fn close_authorize_window(&self) {
        let pending = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.window_deadline = None;
            guard.allow_once_grace = None;
            guard.pending.take()
        };
        if let Some(p) = pending {
            let _ = p.reply_tx.try_send(BrokerResponse::Deny);
        }
    }

    /// Remaining duration of the active Authorize Window (`None` if closed or expired).
    pub fn authorize_window_remaining(&self) -> Option<Duration> {
        let now = Instant::now();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match guard.window_deadline {
            Some(dl) if dl > now => Some(dl.saturating_duration_since(now)),
            Some(_) => {
                guard.window_deadline = None;
                if let Some(p) = guard.pending.take() {
                    let _ = p.reply_tx.try_send(BrokerResponse::Deny);
                }
                None
            }
            None => None,
        }
    }

    /// Non-blocking poll for a newly arrived on-screen SSH approval prompt.
    pub fn try_recv_prompt(&self) -> Result<SshAuthPrompt, TryRecvError> {
        self.prompt_rx.try_recv()
    }

    /// Blocking poll with timeout (handy for integration tests and daemon event loops).
    pub fn recv_prompt_timeout(
        &self,
        timeout: Duration,
    ) -> Result<SshAuthPrompt, RecvTimeoutError> {
        self.prompt_rx.recv_timeout(timeout)
    }

    /// Respond to the currently pending interactive SSH approval request.
    ///
    /// Returns `Ok(Some(updated_cfg))` when `AlwaysAllow` or `TrustCa` atomically persisted the
    /// credential to `0600` `<state_dir>/dev-sync.json` (and closed the Authorize Window).
    pub fn respond(
        &self,
        request_id: u64,
        decision: SshAuthDecision,
    ) -> Result<Option<DevSyncConfig>, SshAuthError> {
        let pending = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(ref p) = guard.pending else {
                return Err(SshAuthError::NoPendingRequest);
            };
            if p.prompt.request_id != request_id {
                return Err(SshAuthError::RequestMismatch {
                    expected: p.prompt.request_id,
                    got: request_id,
                });
            }
            guard.pending.take().expect("checked Some above")
        };

        let (resp, persisted_cfg, new_grace) = match decision {
            SshAuthDecision::Deny => (BrokerResponse::Deny, None, None),
            SshAuthDecision::AllowOnce => match build_allow_line(&pending.prompt) {
                Ok(line) => {
                    let grace = (!self.allow_once_grace.is_zero()).then(|| AllowOnceGrace {
                        user: pending.prompt.user.clone(),
                        key_type: pending.prompt.key_type.clone(),
                        key_blob_b64: pending.prompt.key_blob_b64.clone(),
                        authorized_line: line.clone(),
                        expires_at: Instant::now() + self.allow_once_grace,
                    });
                    (
                        BrokerResponse::Allow {
                            authorized_line: line,
                        },
                        None,
                        grace,
                    )
                }
                Err(_) => (BrokerResponse::Deny, None, None),
            },
            SshAuthDecision::AlwaysAllow => {
                if pending.prompt.is_certificate {
                    let _ = pending.reply_tx.try_send(BrokerResponse::Deny);
                    return Err(SshAuthError::InvalidRequest(
                        "use AllowOnce or TrustCa for OpenSSH certificates".to_string(),
                    ));
                }
                let (r, cfg) =
                    persist_key_and_build_reply(self.state_dir.as_deref(), &pending.prompt)?;
                (r, cfg, None)
            }
            SshAuthDecision::TrustCa => {
                if !pending.prompt.is_certificate {
                    let _ = pending.reply_tx.try_send(BrokerResponse::Deny);
                    return Err(SshAuthError::InvalidRequest(
                        "TrustCa is only valid for OpenSSH certificate requests".to_string(),
                    ));
                }
                let (r, cfg) =
                    persist_ca_and_build_reply(self.state_dir.as_deref(), &pending.prompt)?;
                (r, cfg, None)
            }
        };

        // Update in-memory authorization state BEFORE waking `reply_tx` so OpenSSH's immediate
        // follow-up signed-auth invocation sees the updated state with zero race.
        let returned_cfg = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.allow_once_grace = new_grace;
            if let Some(updated) = persisted_cfg {
                guard.window_deadline = None;
                if self.state_dir.is_none() {
                    for key in &updated.ssh_authorized_keys {
                        if !guard.ephemeral_cfg.ssh_authorized_keys.contains(key) {
                            guard.ephemeral_cfg.ssh_authorized_keys.push(key.clone());
                        }
                    }
                    for ca in &updated.ssh_trusted_user_ca_keys {
                        if !guard.ephemeral_cfg.ssh_trusted_user_ca_keys.contains(ca) {
                            guard
                                .ephemeral_cfg
                                .ssh_trusted_user_ca_keys
                                .push(ca.clone());
                        }
                    }
                    Some(guard.ephemeral_cfg.clone())
                } else {
                    Some(updated)
                }
            } else {
                None
            }
        };
        let _ = pending.reply_tx.try_send(resp);
        Ok(returned_cfg)
    }
}

fn run_broker_loop(
    listener: UnixListener,
    inner: Arc<Mutex<BrokerInner>>,
    cancel: Arc<AtomicBool>,
    prompt_tx: mpsc::Sender<SshAuthPrompt>,
    next_req_id: Arc<AtomicU64>,
    max_wait: Duration,
) {
    let active_clients = Arc::new(AtomicUsize::new(0));
    loop {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        {
            let now = Instant::now();
            let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(dl) = guard.window_deadline
                && now >= dl
            {
                guard.window_deadline = None;
                if let Some(p) = guard.pending.take() {
                    let _ = p.reply_tx.try_send(BrokerResponse::Deny);
                }
            }
            if guard
                .allow_once_grace
                .as_ref()
                .is_some_and(|g| now >= g.expires_at)
            {
                guard.allow_once_grace = None;
            }
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let prev = active_clients.fetch_add(1, Ordering::AcqRel);
                if prev >= MAX_CONCURRENT_CLIENTS {
                    active_clients.fetch_sub(1, Ordering::AcqRel);
                    let _ = stream.set_write_timeout(Some(CLIENT_IO_TIMEOUT));
                    send_broker_response(&mut stream, &BrokerResponse::Deny);
                    continue;
                }
                let inner_c = Arc::clone(&inner);
                let prompt_tx_c = prompt_tx.clone();
                let next_id_c = Arc::clone(&next_req_id);
                let active_c = Arc::clone(&active_clients);
                if thread::Builder::new()
                    .name("gl-ssh-auth-req".to_string())
                    .spawn(move || {
                        let _guard = ActiveClientGuard(active_c);
                        handle_broker_client(stream, inner_c, prompt_tx_c, next_id_c, max_wait);
                    })
                    .is_err()
                {
                    active_clients.fetch_sub(1, Ordering::AcqRel);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(ACCEPT_POLL_MS));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(ACCEPT_POLL_MS));
            }
        }
    }
}

struct ActiveClientGuard(Arc<AtomicUsize>);

impl Drop for ActiveClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn handle_broker_client(
    mut stream: UnixStream,
    inner: Arc<Mutex<BrokerInner>>,
    prompt_tx: mpsc::Sender<SshAuthPrompt>,
    next_req_id: Arc<AtomicU64>,
    max_wait: Duration,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(CLIENT_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CLIENT_IO_TIMEOUT));

    let Ok(req) = read_broker_request(&stream) else {
        send_broker_response(&mut stream, &BrokerResponse::Deny);
        return;
    };

    let req_id = next_req_id.fetch_add(1, Ordering::Relaxed);
    let Ok(prompt) = validate_and_build_prompt(req_id, &req) else {
        send_broker_response(&mut stream, &BrokerResponse::Deny);
        return;
    };

    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    let wait_budget = {
        let now = Instant::now();
        let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(saved_line) = find_saved_authorized_line(&guard.ephemeral_cfg, &prompt) {
            drop(guard);
            send_broker_response(
                &mut stream,
                &BrokerResponse::Allow {
                    authorized_line: saved_line,
                },
            );
            return;
        }
        if let Some(grace_line) =
            take_matching_allow_once_grace(&mut guard.allow_once_grace, &prompt, now)
        {
            drop(guard);
            send_broker_response(
                &mut stream,
                &BrokerResponse::Allow {
                    authorized_line: grace_line,
                },
            );
            return;
        }
        let Some(dl) = guard.window_deadline else {
            send_broker_response(&mut stream, &BrokerResponse::Deny);
            return;
        };
        if now >= dl {
            guard.window_deadline = None;
            send_broker_response(&mut stream, &BrokerResponse::Deny);
            return;
        }
        if guard.pending.is_some() {
            send_broker_response(&mut stream, &BrokerResponse::Deny);
            return;
        }
        guard.pending = Some(PendingApproval {
            prompt: prompt.clone(),
            reply_tx,
        });
        dl.saturating_duration_since(now).min(max_wait)
    };

    if prompt_tx.send(prompt).is_err() {
        clear_pending_if_matching(&inner, req_id);
        send_broker_response(&mut stream, &BrokerResponse::Deny);
        return;
    }

    let resp = match reply_rx.recv_timeout(wait_budget) {
        Ok(r) => r,
        Err(_) => {
            clear_pending_if_matching(&inner, req_id);
            BrokerResponse::Deny
        }
    };
    send_broker_response(&mut stream, &resp);
}

fn take_matching_allow_once_grace(
    slot: &mut Option<AllowOnceGrace>,
    prompt: &SshAuthPrompt,
    now: Instant,
) -> Option<String> {
    if slot.as_ref().is_some_and(|g| now >= g.expires_at) {
        *slot = None;
        return None;
    }
    let matches = slot.as_ref().is_some_and(|g| {
        g.user == prompt.user
            && g.key_type == prompt.key_type
            && g.key_blob_b64 == prompt.key_blob_b64
    });
    if matches {
        slot.take().map(|g| g.authorized_line)
    } else {
        None
    }
}

fn clear_pending_if_matching(inner: &Mutex<BrokerInner>, req_id: u64) {
    let mut guard = inner.lock().unwrap_or_else(|e| e.into_inner());
    if guard
        .pending
        .as_ref()
        .is_some_and(|p| p.prompt.request_id == req_id)
    {
        guard.pending = None;
    }
}

fn read_broker_request(stream: &UnixStream) -> Result<BrokerRequest, SshAuthError> {
    let mut line = String::new();
    let mut reader = BufReader::new(stream.take(MAX_IPC_LINE_BYTES));
    reader
        .read_line(&mut line)
        .map_err(|e| SshAuthError::Io(e.to_string()))?;
    serde_json::from_str(line.trim()).map_err(|e| SshAuthError::InvalidRequest(e.to_string()))
}

fn send_broker_response(stream: &mut UnixStream, resp: &BrokerResponse) {
    if let Ok(mut json) = serde_json::to_string(resp) {
        json.push('\n');
        let _ = stream.write_all(json.as_bytes());
        let _ = stream.flush();
    }
}
