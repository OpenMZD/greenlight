// SPDX-License-Identifier: GPL-3.0-or-later
//! Parked-only Quiet Kodo Obsidian Mobile Companion micro-HTTP server (`std::net::TcpListener`).
//!
//! Binds strictly to `192.168.100.1:80` by default (configurable `SocketAddr` for tests/sim),
//! generates a short 8-char uppercase Alphanumeric path token (`HTTP://192.168.100.1/<TOKEN>` =
//! 29 chars, fitting a 25x25 V2-Q QR), exchanges `GET /<TOKEN>` in constant time (with a 10-attempt
//! brute-force lockout) into an `HttpOnly; SameSite=Strict` session cookie + CSRF token + `302 /`,
//! and serves the quiet Kodo Obsidian Mobile UI and JSON/binary API (`/api/state`, `/api/wifi/scan`,
//! `/api/networks`, `/api/settings`, `/api/upload-now`, `/api/logs/latest`).

mod api;
mod api_networks;
mod http;
mod multipart;
mod payload;
mod routes;
mod wifi_scan;

pub use api::{CompanionEvent, CompanionStatusSnapshot};
pub use wifi_scan::{
    parse_iw_scan_ssids, scan_nearby_ssids, scan_nearby_ssids_cancelable, unescape_iw_ssid,
};

use crate::config::{CARPLAY_AP_IP, DevSyncConfig};
use crate::crypto::{ct_eq_bytes, encode_hex, fill_os_random, zeroize_bytes, zeroize_string};
use crate::logs::LogBundleSources;
use http::{HttpRequest, extract_cookie, write_response};
use routes::handle_client;
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Default bind port on the isolated CarPlay AP (`192.168.100.1:80`).
pub const DEFAULT_SETUP_SERVER_PORT: u16 = 80;

/// Default auto-shutdown timeout for the parked companion server (300 s).
pub const DEFAULT_SETUP_SERVER_TIMEOUT_SECS: u64 = 300;

/// Hard cap on failed path/query token guesses before locking out further token exchanges.
pub const MAX_FAILED_TOKEN_ATTEMPTS: usize = 10;

/// Length of the uppercase ISO 18004 Alphanumeric path token (`HTTP://192.168.100.1/<8-CHAR>`).
pub const SHORT_TOKEN_LEN: usize = 8;

/// 32-symbol unambiguous uppercase ISO 18004 Alphanumeric alphabet (5 bits/char, zero bias).
const ALNUM_TOKEN_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

const PER_REQUEST_DEADLINE: Duration = Duration::from_secs(5);
const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_millis(500);
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(25);
const MAX_CONCURRENT_CLIENTS: usize = 8;
const MAX_ACTIVE_SESSIONS: usize = 4;

/// Pluggable nearby Wi-Fi scanner callback (defaults to `iw dev <iface> scan` on Linux).
pub type WifiScannerFn = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// Default bind socket address (`192.168.100.1:80`).
pub fn default_setup_bind_addr() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(CARPLAY_AP_IP), DEFAULT_SETUP_SERVER_PORT)
}

/// Errors returned when starting the parked companion micro-HTTP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupServerError {
    BindFailed(String),
    RngFailed(String),
    InvalidConfig(String),
}

impl fmt::Display for SetupServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BindFailed(s) => write!(f, "setup server bind failed: {s}"),
            Self::RngFailed(s) => write!(f, "setup server RNG failed: {s}"),
            Self::InvalidConfig(s) => write!(f, "setup server invalid config: {s}"),
        }
    }
}

impl std::error::Error for SetupServerError {}

/// Configuration for [`SetupServerHandle::start`].
#[derive(Clone)]
pub struct SetupServerConfig {
    pub bind_addr: SocketAddr,
    pub timeout: Duration,
    pub initial_config: DevSyncConfig,
    /// When `true`, legacy `POST /save` requires BOTH the URL token and the 6-digit PIN.
    pub require_pin: bool,
    /// Optional `<state_dir>` for atomic `0600` persistence of `dev-sync.json` and 802.1X certs.
    pub state_dir: Option<PathBuf>,
    /// Optional RAM log bundle sources for `GET /api/logs/latest`.
    pub log_sources: Option<LogBundleSources>,
    /// Live status summary displayed on the Companion `System` tab.
    pub status: CompanionStatusSnapshot,
    /// Optional custom nearby Wi-Fi SSID scanner for `GET /api/wifi/scan`.
    pub wifi_scanner: Option<WifiScannerFn>,
}

impl Default for SetupServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: default_setup_bind_addr(),
            timeout: Duration::from_secs(DEFAULT_SETUP_SERVER_TIMEOUT_SECS),
            initial_config: DevSyncConfig::default(),
            require_pin: false,
            state_dir: None,
            log_sources: None,
            status: CompanionStatusSnapshot::default(),
            wifi_scanner: None,
        }
    }
}

impl fmt::Debug for SetupServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetupServerConfig")
            .field("bind_addr", &self.bind_addr)
            .field("timeout", &self.timeout)
            .field("initial_config", &self.initial_config)
            .field("require_pin", &self.require_pin)
            .field("state_dir", &self.state_dir)
            .field("status", &self.status)
            .finish()
    }
}

/// Handle to a running parked Kodo Companion micro-HTTP server.
///
/// Automatically cancels and joins the listener thread on [`Drop`] and zeroizes secrets.
pub struct SetupServerHandle {
    bind_addr: SocketAddr,
    token: String,
    pin: String,
    cancel: Arc<AtomicBool>,
    rx: Receiver<DevSyncConfig>,
    event_rx: Receiver<CompanionEvent>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for SetupServerHandle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        zeroize_string(&mut self.token);
        zeroize_string(&mut self.pin);
    }
}

impl fmt::Debug for SetupServerHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetupServerHandle")
            .field("bind_addr", &self.bind_addr)
            .field("token", &"<redacted>")
            .field("pin", &"<redacted>")
            .field("cancelled", &self.cancel.load(Ordering::Acquire))
            .finish()
    }
}

impl SetupServerHandle {
    /// Start the parked iPhone Safari Kodo Companion server on `config.bind_addr`.
    pub fn start(
        config: SetupServerConfig,
        external_cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Self, SetupServerError> {
        let token = generate_alnum_token_8()?;

        let mut pin_bytes = [0u8; 4];
        fill_os_random(&mut pin_bytes)
            .map_err(|e| SetupServerError::RngFailed(format!("PIN RNG: {e}")))?;
        let pin_num = u32::from_be_bytes(pin_bytes) % 1_000_000;
        zeroize_bytes(&mut pin_bytes);
        let pin = format!("{pin_num:06}");

        let listener = TcpListener::bind(config.bind_addr)
            .map_err(|e| SetupServerError::BindFailed(format!("bind {}: {e}", config.bind_addr)))?;
        let bound_addr = listener
            .local_addr()
            .map_err(|e| SetupServerError::BindFailed(format!("local_addr: {e}")))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| SetupServerError::BindFailed(format!("set_nonblocking: {e}")))?;

        let cancel = external_cancel.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let (tx, rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();

        let state = Arc::new(ServerState {
            token: token.clone(),
            pin: pin.clone(),
            require_pin: config.require_pin,
            config: Mutex::new(config.initial_config),
            state_dir: config.state_dir,
            log_sources: config.log_sources,
            status: config.status,
            wifi_scanner: config.wifi_scanner,
            timeout: config.timeout,
            cancel: Arc::clone(&cancel),
            saved: AtomicBool::new(false),
            failed_token_attempts: AtomicUsize::new(0),
            sessions: Mutex::new(Vec::new()),
            tx: Mutex::new(Some(tx)),
            event_tx: Mutex::new(event_tx),
        });

        let thread = thread::Builder::new()
            .name("gl-setup-http".to_string())
            .spawn(move || run_server_loop(listener, state))
            .map_err(|e| SetupServerError::BindFailed(format!("spawn server thread: {e}")))?;

        Ok(Self {
            bind_addr: bound_addr,
            token,
            pin,
            cancel,
            rx,
            event_rx,
            thread: Some(thread),
        })
    }

    pub fn bind_addr(&self) -> SocketAddr {
        self.bind_addr
    }

    /// Short uppercase ISO 18004 Alphanumeric URL encoded inside the dash QR code:
    /// `HTTP://192.168.100.1/<8-CHAR>` (29 chars -> fits 25x25 V2-Q QR) when on port 80,
    /// or `HTTP://<ip>:<port>/<8-CHAR>` on non-80 test/simulator ports.
    pub fn setup_url(&self) -> String {
        if self.bind_addr.port() == 80 {
            format!("HTTP://{}/{}", self.bind_addr.ip(), self.token)
        } else {
            format!("HTTP://{}/{}", self.bind_addr, self.token)
        }
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn pin(&self) -> &str {
        &self.pin
    }

    pub fn try_recv_config(&self) -> Result<DevSyncConfig, TryRecvError> {
        self.rx.try_recv()
    }

    pub fn recv_config_timeout(
        &self,
        timeout: Duration,
    ) -> Result<DevSyncConfig, RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }

    pub fn try_recv_event(&self) -> Result<CompanionEvent, TryRecvError> {
        self.event_rx.try_recv()
    }

    pub fn recv_event_timeout(
        &self,
        timeout: Duration,
    ) -> Result<CompanionEvent, RecvTimeoutError> {
        self.event_rx.recv_timeout(timeout)
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|h| h.is_finished())
    }

    pub fn shutdown(mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

struct ActiveSession {
    session_id: String,
    csrf_token: String,
}

impl Drop for ActiveSession {
    fn drop(&mut self) {
        zeroize_string(&mut self.session_id);
        zeroize_string(&mut self.csrf_token);
    }
}

struct ServerState {
    token: String,
    pin: String,
    require_pin: bool,
    config: Mutex<DevSyncConfig>,
    state_dir: Option<PathBuf>,
    log_sources: Option<LogBundleSources>,
    status: CompanionStatusSnapshot,
    wifi_scanner: Option<WifiScannerFn>,
    timeout: Duration,
    cancel: Arc<AtomicBool>,
    saved: AtomicBool,
    failed_token_attempts: AtomicUsize,
    sessions: Mutex<Vec<ActiveSession>>,
    tx: Mutex<Option<mpsc::Sender<DevSyncConfig>>>,
    event_tx: Mutex<mpsc::Sender<CompanionEvent>>,
}

impl Drop for ServerState {
    fn drop(&mut self) {
        zeroize_string(&mut self.token);
        zeroize_string(&mut self.pin);
    }
}

impl ServerState {
    fn emit_event(&self, evt: CompanionEvent) {
        let tx = self.event_tx.lock().unwrap_or_else(|e| e.into_inner());
        let _ = tx.send(evt);
    }

    fn verify_token_with_lockout(&self, candidate: &str) -> Result<(), u16> {
        if self.failed_token_attempts.load(Ordering::Acquire) >= MAX_FAILED_TOKEN_ATTEMPTS {
            return Err(429);
        }
        if ct_eq_bytes(candidate.as_bytes(), self.token.as_bytes()) {
            return Ok(());
        }
        Err(self.record_failed_auth_attempt())
    }

    fn record_failed_auth_attempt(&self) -> u16 {
        let fails = self.failed_token_attempts.fetch_add(1, Ordering::AcqRel) + 1;
        if fails >= MAX_FAILED_TOKEN_ATTEMPTS {
            429
        } else {
            403
        }
    }

    fn issue_session(&self) -> Result<String, SetupServerError> {
        let mut s_raw = [0u8; 16];
        let mut c_raw = [0u8; 16];
        fill_os_random(&mut s_raw)
            .map_err(|e| SetupServerError::RngFailed(format!("session RNG: {e}")))?;
        fill_os_random(&mut c_raw)
            .map_err(|e| SetupServerError::RngFailed(format!("csrf RNG: {e}")))?;
        let session_id = encode_hex(&s_raw);
        let csrf_token = encode_hex(&c_raw);
        zeroize_bytes(&mut s_raw);
        zeroize_bytes(&mut c_raw);

        let mut guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_ACTIVE_SESSIONS {
            guard.remove(0);
        }
        guard.push(ActiveSession {
            session_id: session_id.clone(),
            csrf_token,
        });
        Ok(session_id)
    }

    fn authenticate_cookie(&self, req: &HttpRequest) -> Option<String> {
        let cookie_val = extract_cookie(&req.headers, "gl_session")?;
        let guard = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        for s in guard.iter() {
            if ct_eq_bytes(cookie_val.as_bytes(), s.session_id.as_bytes()) {
                return Some(s.csrf_token.clone());
            }
        }
        None
    }

    fn authenticate_csrf(&self, req: &HttpRequest) -> Option<String> {
        let expected_csrf = self.authenticate_cookie(req)?;
        let provided = req.headers.get("x-csrf-token").map(String::as_str)?;
        ct_eq_bytes(provided.as_bytes(), expected_csrf.as_bytes()).then_some(expected_csrf)
    }
}

fn generate_alnum_token_8() -> Result<String, SetupServerError> {
    let mut raw = [0u8; SHORT_TOKEN_LEN];
    fill_os_random(&mut raw).map_err(|e| SetupServerError::RngFailed(format!("token RNG: {e}")))?;
    let mut out = String::with_capacity(SHORT_TOKEN_LEN);
    for &b in &raw {
        out.push(ALNUM_TOKEN_ALPHABET[(b & 0x1f) as usize] as char);
    }
    zeroize_bytes(&mut raw);
    Ok(out)
}

struct ActiveWorkerGuard(Arc<AtomicUsize>);

impl Drop for ActiveWorkerGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn reap_finished_workers(workers: &mut Vec<JoinHandle<()>>) {
    let mut i = 0;
    while i < workers.len() {
        if workers[i].is_finished() {
            let _ = workers.swap_remove(i).join();
        } else {
            i += 1;
        }
    }
}

fn run_server_loop(listener: TcpListener, state: Arc<ServerState>) {
    let start = Instant::now();
    let active = Arc::new(AtomicUsize::new(0));
    let mut workers: Vec<JoinHandle<()>> = Vec::new();

    loop {
        reap_finished_workers(&mut workers);
        if state.cancel.load(Ordering::Acquire)
            || state.saved.load(Ordering::Acquire)
            || start.elapsed() >= state.timeout
        {
            break;
        }
        match listener.accept() {
            Ok((mut stream, _peer)) => {
                let prev = active.fetch_add(1, Ordering::AcqRel);
                if prev >= MAX_CONCURRENT_CLIENTS {
                    active.fetch_sub(1, Ordering::AcqRel);
                    let _ = stream.set_write_timeout(Some(CLIENT_WRITE_TIMEOUT));
                    let _ = write_response(
                        &mut stream,
                        503,
                        "text/plain; charset=utf-8",
                        "Service Busy\n",
                    );
                    continue;
                }
                let state_c = Arc::clone(&state);
                let active_c = Arc::clone(&active);
                let req_deadline = Instant::now() + PER_REQUEST_DEADLINE;
                match thread::Builder::new()
                    .name("gl-setup-conn".to_string())
                    .spawn(move || {
                        let _guard = ActiveWorkerGuard(active_c);
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_write_timeout(Some(CLIENT_WRITE_TIMEOUT));
                        handle_client(&mut stream, &state_c, req_deadline);
                    }) {
                    Ok(h) => workers.push(h),
                    Err(_) => {
                        active.fetch_sub(1, Ordering::AcqRel);
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL_INTERVAL);
            }
            Err(_) => {
                thread::sleep(ACCEPT_POLL_INTERVAL);
            }
        }
    }

    state.cancel.store(true, Ordering::Release);
    for h in workers {
        let _ = h.join();
    }
}
