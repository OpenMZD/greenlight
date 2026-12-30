// SPDX-License-Identifier: GPL-3.0-or-later
//! Parked-only iPhone Safari QR setup micro-HTTP server (`std::net::TcpListener`).
//!
//! Binds strictly to `192.168.100.1:8790` by default (configurable `SocketAddr` for tests/sim),
//! authenticates GET and POST in constant time via a 128-bit CSPRNG token (plus optional 6-digit
//! PIN), validates submitted [`DevSyncConfig`] fail-closed, sends it over an `mpsc::Receiver`,
//! and shuts down immediately.

mod http;

use crate::config::{CARPLAY_AP_IP, ConfigError, DevSyncConfig};
use crate::crypto::{ct_eq_bytes, encode_hex, fill_os_random, zeroize_bytes, zeroize_string};
use http::{
    HttpRequest, json_quote, parse_form_urlencoded, read_http_request, render_saved_html,
    render_setup_html, write_response,
};
use serde::Deserialize;
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Default bind port on the isolated CarPlay AP (`192.168.100.1:8790`).
pub const DEFAULT_SETUP_SERVER_PORT: u16 = 8790;

/// Default auto-shutdown timeout for the parked setup server (300 s).
pub const DEFAULT_SETUP_SERVER_TIMEOUT_SECS: u64 = 300;

/// Per-socket read/write timeout so a stalled client cannot wedge shutdown.
const CLIENT_IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Poll interval for checking `cancel` and overall `timeout`.
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(50);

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

        let state = ServerState {
            token: token.clone(),
            pin: pin.clone(),
            require_pin: config.require_pin,
            initial: config.initial_config,
            timeout: config.timeout,
            cancel: Arc::clone(&cancel),
            tx,
        };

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
    tx: mpsc::Sender<DevSyncConfig>,
}

impl Drop for ServerState {
    fn drop(&mut self) {
        zeroize_string(&mut self.token);
        zeroize_string(&mut self.pin);
    }
}

fn run_server_loop(listener: TcpListener, state: ServerState) {
    let start = Instant::now();
    loop {
        if state.cancel.load(Ordering::Acquire) || start.elapsed() >= state.timeout {
            break;
        }
        match listener.accept() {
            Ok((mut stream, _peer)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(CLIENT_IO_TIMEOUT));
                let _ = stream.set_write_timeout(Some(CLIENT_IO_TIMEOUT));
                if handle_client(&mut stream, &state) {
                    break;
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
}

fn handle_client(stream: &mut TcpStream, state: &ServerState) -> bool {
    let req = match read_http_request(stream) {
        Ok(r) => r,
        Err(status) => {
            let _ = write_response(stream, status, "text/plain; charset=utf-8", "Bad Request\n");
            return false;
        }
    };

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") => {
            let q = parse_form_urlencoded(&req.query);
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
                return false;
            }
            let page = render_setup_html(&state.initial, &state.token, state.require_pin, None);
            let _ = write_response(stream, 200, "text/html; charset=utf-8", &page);
            false
        }
        ("POST", "/save") => handle_save_post(stream, &req, state),
        _ => {
            let _ = write_response(stream, 404, "text/plain; charset=utf-8", "Not Found\n");
            false
        }
    }
}

#[derive(Default, Deserialize)]
struct SavePayload {
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    pin: Option<String>,
    #[serde(default)]
    developer_mode_enabled: Option<bool>,
    #[serde(default)]
    auto_upload_on_park: Option<bool>,
    #[serde(default)]
    wifi_ssid: Option<String>,
    #[serde(default)]
    wifi_psk: Option<String>,
    #[serde(default)]
    upload_url: Option<String>,
    #[serde(default)]
    upload_bearer_token: Option<String>,
    #[serde(default)]
    ssh_authorized_keys: Option<String>,
    #[serde(default)]
    ssh_trusted_user_ca_keys: Option<String>,
}

impl Drop for SavePayload {
    fn drop(&mut self) {
        if let Some(ref mut s) = self.token {
            zeroize_string(s);
        }
        if let Some(ref mut s) = self.pin {
            zeroize_string(s);
        }
        if let Some(ref mut s) = self.wifi_psk {
            zeroize_string(s);
        }
        if let Some(ref mut s) = self.upload_bearer_token {
            zeroize_string(s);
        }
    }
}

fn handle_save_post(stream: &mut TcpStream, req: &HttpRequest, state: &ServerState) -> bool {
    let is_json = req
        .headers
        .get("content-type")
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("application/json"));

    let payload = match parse_save_payload(&req.body, is_json) {
        Ok(p) => p,
        Err(msg) => {
            let _ = write_response(stream, 400, "text/plain; charset=utf-8", &msg);
            return false;
        }
    };

    let q = parse_form_urlencoded(&req.query);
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
        return false;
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
            return false;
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
        return false;
    }

    let _ = state.tx.send(cfg);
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
    true
}

fn parse_save_payload(body: &[u8], is_json: bool) -> Result<SavePayload, String> {
    if is_json {
        serde_json::from_slice(body).map_err(|_| "Invalid JSON payload\n".to_string())
    } else {
        let text = std::str::from_utf8(body)
            .map_err(|_| "Request body must be valid UTF-8\n".to_string())?;
        let map = parse_form_urlencoded(text);
        Ok(SavePayload {
            token: map.get("token").cloned(),
            pin: map.get("pin").cloned(),
            developer_mode_enabled: Some(
                map.get("developer_mode_enabled")
                    .is_some_and(|v| is_truthy(v)),
            ),
            auto_upload_on_park: Some(map.get("auto_upload_on_park").is_some_and(|v| is_truthy(v))),
            wifi_ssid: map.get("wifi_ssid").cloned(),
            wifi_psk: map.get("wifi_psk").cloned(),
            upload_url: map.get("upload_url").cloned(),
            upload_bearer_token: map.get("upload_bearer_token").cloned(),
            ssh_authorized_keys: map.get("ssh_authorized_keys").cloned(),
            ssh_trusted_user_ca_keys: map.get("ssh_trusted_user_ca_keys").cloned(),
        })
    }
}

fn build_config_from_payload(p: &SavePayload, initial: &DevSyncConfig) -> DevSyncConfig {
    let wifi_ssid = clean_opt(p.wifi_ssid.as_deref());
    let wifi_psk = match clean_opt(p.wifi_psk.as_deref()) {
        Some(new_psk) => Some(new_psk),
        None if wifi_ssid.is_some() && wifi_ssid == initial.wifi_ssid => initial.wifi_psk.clone(),
        None => None,
    };
    let upload_url = clean_opt(p.upload_url.as_deref());
    let upload_bearer_token = match clean_opt(p.upload_bearer_token.as_deref()) {
        Some(new_tok) => Some(new_tok),
        None if upload_url.is_some() && upload_url == initial.upload_url => {
            initial.upload_bearer_token.clone()
        }
        None => None,
    };
    let ssh_authorized_keys = split_nonempty_lines(p.ssh_authorized_keys.as_deref());
    let ssh_trusted_user_ca_keys = split_nonempty_lines(p.ssh_trusted_user_ca_keys.as_deref());

    DevSyncConfig {
        developer_mode_enabled: p
            .developer_mode_enabled
            .unwrap_or(initial.developer_mode_enabled),
        auto_upload_on_park: p.auto_upload_on_park.unwrap_or(initial.auto_upload_on_park),
        wifi_ssid,
        wifi_psk,
        upload_url,
        upload_bearer_token,
        ssh_authorized_keys,
        ssh_trusted_user_ca_keys,
    }
}

fn clean_opt(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

fn split_nonempty_lines(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or("")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

fn is_truthy(v: &str) -> bool {
    matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes")
}

fn format_safe_validation_error(err: &ConfigError) -> String {
    match err {
        ConfigError::InvalidWifi(_) => {
            "Invalid Home Wi-Fi SSID or WPA2 passphrase (8 to 63 ASCII chars or 64-hex PMK)."
                .to_string()
        }
        ConfigError::InvalidBearerToken(_) => {
            "Invalid Bearer token (printable ASCII without spaces or control chars).".to_string()
        }
        other => other.to_string(),
    }
}
