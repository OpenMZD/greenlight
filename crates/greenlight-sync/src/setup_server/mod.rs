// SPDX-License-Identifier: GPL-3.0-or-later
//! Parked-only iPhone Safari QR setup micro-HTTP server (`std::net::TcpListener`).
//!
//! Binds strictly to `192.168.100.1:8790` by default (configurable `SocketAddr` for tests/sim),
//! authenticates GET and POST in constant time via a 128-bit CSPRNG token (plus optional 6-digit
//! PIN), validates submitted [`DevSyncConfig`] fail-closed, sends it over an `mpsc::Receiver`,
//! and shuts down immediately.

mod http;
mod payload;

use crate::config::{CARPLAY_AP_IP, DevSyncConfig};
use crate::crypto::{ct_eq_bytes, encode_hex, fill_os_random, zeroize_bytes, zeroize_string};
use http::{
    HttpRequest, ReadReqError, json_quote, parse_form_urlencoded, read_http_request,
    render_saved_html, render_setup_html, write_response,
};
use payload::{build_config_from_payload, format_safe_validation_error, parse_save_payload};
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Default bind port on the isolated CarPlay AP (`192.168.100.1:8790`).
pub const DEFAULT_SETUP_SERVER_PORT: u16 = 8790;

/// Default auto-shutdown timeout for the parked setup server (300 s).
pub const DEFAULT_SETUP_SERVER_TIMEOUT_SECS: u64 = 300;

/// Overall per-request wall-clock deadline defending against Slowloris trickles.
const PER_REQUEST_DEADLINE: Duration = Duration::from_secs(5);

/// Bounded response write timeout so a half-closed client cannot block shutdown.
const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_millis(500);

/// Poll interval for checking `cancel`, `saved`, and overall `timeout`.
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Maximum concurrent client sockets served simultaneously (handles Safari speculative preconnect).
const MAX_CONCURRENT_CLIENTS: usize = 8;

/// Default bind socket address (`192.168.100.1:8790`).
pub fn default_setup_bind_addr() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(CARPLAY_AP_IP), DEFAULT_SETUP_SERVER_PORT)
}

/// Errors returned when starting the parked setup micro-HTTP server.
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
    /// When `true`, `POST /save` requires BOTH the 128-bit URL token and the 6-digit PIN.
    pub require_pin: bool,
}

impl Default for SetupServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: default_setup_bind_addr(),
            timeout: Duration::from_secs(DEFAULT_SETUP_SERVER_TIMEOUT_SECS),
            initial_config: DevSyncConfig::default(),
            require_pin: false,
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
            .finish()
    }
}

/// Handle to a running parked setup micro-HTTP server.
///
/// Automatically cancels and joins the listener thread on [`Drop`] and zeroizes secrets.
pub struct SetupServerHandle {
    bind_addr: SocketAddr,
    token: String,
    pin: String,
    cancel: Arc<AtomicBool>,
    rx: Receiver<DevSyncConfig>,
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
    /// Start the parked iPhone Safari QR setup server on `config.bind_addr`.
    pub fn start(
        config: SetupServerConfig,
        external_cancel: Option<Arc<AtomicBool>>,
    ) -> Result<Self, SetupServerError> {
        let mut tok_bytes = [0u8; 16];
        fill_os_random(&mut tok_bytes)
            .map_err(|e| SetupServerError::RngFailed(format!("token RNG: {e}")))?;
        let token = encode_hex(&tok_bytes);
        zeroize_bytes(&mut tok_bytes);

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

        let state = Arc::new(ServerState {
            token: token.clone(),
            pin: pin.clone(),
            require_pin: config.require_pin,
            initial: config.initial_config,
            timeout: config.timeout,
            cancel: Arc::clone(&cancel),
            saved: AtomicBool::new(false),
            tx: Mutex::new(Some(tx)),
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
            thread: Some(thread),
        })
    }

    pub fn bind_addr(&self) -> SocketAddr {
        self.bind_addr
    }

    /// URL to encode inside the Kodo QR code for iPhone Safari.
    pub fn setup_url(&self) -> String {
        format!("http://{}/?token={}", self.bind_addr, self.token)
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

struct ServerState {
    token: String,
    pin: String,
    require_pin: bool,
    initial: DevSyncConfig,
    timeout: Duration,
    cancel: Arc<AtomicBool>,
    saved: AtomicBool,
    tx: Mutex<Option<mpsc::Sender<DevSyncConfig>>>,
}

impl Drop for ServerState {
    fn drop(&mut self) {
        zeroize_string(&mut self.token);
        zeroize_string(&mut self.pin);
    }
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

    // Signal any in-flight workers (e.g. Safari preconnect or Slowloris) to exit within <= 50 ms.
    state.cancel.store(true, Ordering::Release);
    for h in workers {
        let _ = h.join();
    }
}

fn handle_client(stream: &mut TcpStream, state: &ServerState, req_deadline: Instant) {
    let req = match read_http_request(stream, &state.cancel, &state.saved, req_deadline) {
        Ok(r) => r,
        Err(ReadReqError::Cancelled) => return,
        Err(ReadReqError::HttpStatus(status)) => {
            let _ = write_response(
                stream,
                status,
                "text/plain; charset=utf-8",
                "Request Rejected\n",
            );
            return;
        }
    };

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") => {
            let Ok(q) = parse_form_urlencoded(&req.query) else {
                let _ = write_response(stream, 400, "text/plain; charset=utf-8", "Bad Query\n");
                return;
            };
            let provided = q
                .get("token")
                .map(String::as_str)
                .or_else(|| req.headers.get("x-setup-token").map(String::as_str))
                .unwrap_or("");
            if !ct_eq_bytes(provided.as_bytes(), state.token.as_bytes()) {
                let _ = write_response(
                    stream,
                    403,
                    "text/plain; charset=utf-8",
                    "Forbidden: invalid setup token\n",
                );
                return;
            }
            let page = render_setup_html(&state.initial, &state.token, state.require_pin, None);
            let _ = write_response(stream, 200, "text/html; charset=utf-8", &page);
        }
        ("POST", "/save") => handle_save_post(stream, &req, state),
        _ => {
            let _ = write_response(stream, 404, "text/plain; charset=utf-8", "Not Found\n");
        }
    }
}

fn handle_save_post(stream: &mut TcpStream, req: &HttpRequest, state: &ServerState) {
    let is_json = req
        .headers
        .get("content-type")
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("application/json"));

    let payload = match parse_save_payload(&req.body, is_json) {
        Ok(p) => p,
        Err(msg) => {
            let _ = write_response(stream, 400, "text/plain; charset=utf-8", &msg);
            return;
        }
    };

    let Ok(q) = parse_form_urlencoded(&req.query) else {
        let _ = write_response(stream, 400, "text/plain; charset=utf-8", "Bad Query\n");
        return;
    };
    let provided_tok = payload
        .token
        .as_deref()
        .or_else(|| req.headers.get("x-setup-token").map(String::as_str))
        .or_else(|| q.get("token").map(String::as_str))
        .unwrap_or("");
    if !ct_eq_bytes(provided_tok.as_bytes(), state.token.as_bytes()) {
        let _ = write_response(
            stream,
            403,
            "text/plain; charset=utf-8",
            "Forbidden: invalid setup token\n",
        );
        return;
    }

    if state.require_pin {
        let provided_pin = payload
            .pin
            .as_deref()
            .or_else(|| req.headers.get("x-setup-pin").map(String::as_str))
            .unwrap_or("");
        if !ct_eq_bytes(provided_pin.as_bytes(), state.pin.as_bytes()) {
            let _ = write_response(
                stream,
                403,
                "text/plain; charset=utf-8",
                "Forbidden: invalid setup PIN\n",
            );
            return;
        }
    }

    let cfg = build_config_from_payload(&payload, &state.initial);
    if let Err(err) = cfg.validate() {
        let msg = format_safe_validation_error(&err);
        if is_json {
            let body = format!("{{\"ok\":false,\"error\":{}}}\n", json_quote(&msg));
            let _ = write_response(stream, 400, "application/json; charset=utf-8", &body);
        } else {
            let page =
                render_setup_html(&state.initial, &state.token, state.require_pin, Some(&msg));
            let _ = write_response(stream, 400, "text/html; charset=utf-8", &page);
        }
        return;
    }

    let tx_opt = state.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(tx) = tx_opt else {
        let _ = write_response(
            stream,
            409,
            "text/plain; charset=utf-8",
            "Configuration already saved\n",
        );
        return;
    };
    let _ = tx.send(cfg);
    state.saved.store(true, Ordering::Release);
    if is_json {
        let _ = write_response(
            stream,
            200,
            "application/json; charset=utf-8",
            "{\"ok\":true,\"message\":\"Configuration saved\"}\n",
        );
    } else {
        let ok_html = render_saved_html();
        let _ = write_response(stream, 200, "text/html; charset=utf-8", &ok_html);
    }
}
