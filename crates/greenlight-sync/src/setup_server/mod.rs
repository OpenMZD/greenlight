// SPDX-License-Identifier: GPL-3.0-or-later
//! Parked-only Quiet Kodo Obsidian Mobile Companion micro-HTTP server (`httparse` + bounded
//! `TcpListener` worker pool).
//!
//! Binds strictly to `192.168.100.1:80` by default (configurable `SocketAddr` for tests/sim) on
//! the isolated WPA2-PSK CarPlay SoftAP, serves `GET /` directly (`200 OK`) with zero rotating
//! tokens or session cookies so iPhone bookmarks and Safari reloads always work cleanly, enforces
//! strict same-origin `Host` / `Origin` / `Sec-Fetch-Site` checks plus `Content-Type: application/json`
//! on all mutating routes, and stays open while parked until cancelled on the dash, unparked,
//! Reverse, or sleep/ACC-OFF.

mod api;
mod api_networks;
mod api_update;
mod http;
mod mdns;
mod payload;
mod routes;
mod wifi_scan;
mod wifi_scan_linux;
mod wifi_scan_parse;

pub use api::{CompanionEvent, CompanionStatusSnapshot, format_companion_sync_age};
pub use api_update::ApplyStagedUpdateError;
pub use mdns::{
    COMPANION_MDNS_HOSTNAME, COMPANION_MDNS_URL, MDNS_A_RESPONSE_LEN,
    MDNS_LEGACY_UNICAST_RESPONSE_LEN, MDNS_LEGACY_UNICAST_TTL_SECS, MDNS_MULTICAST_V4, MDNS_PORT,
    MDNS_RECORD_TTL_SECS, MDNS_STARTUP_ANNOUNCE_COUNT, MDNS_STARTUP_ANNOUNCE_INTERVAL,
    MdnsQueryMatch, MdnsResponderHandle, build_mdns_a_response,
    build_mdns_legacy_unicast_a_response, choose_mdns_reply_target, parse_mdns_query,
};
pub use wifi_scan::{
    CONCURRENT_24GHZ_SCAN_FREQS_MHZ, CONCURRENT_CHANNEL_SCAN_TIMEOUT, CONCURRENT_SCAN_PASSES,
    CONCURRENT_SCAN_TIMEOUT, DEDICATED_SCAN_TIMEOUT, DEFAULT_CONCURRENT_SCAN_VIF, IW_EXIT_EBUSY,
    IW_EXIT_ENOENT, SCAN_ABORT_TIMEOUT, ScannedWifiNetwork, WifiScanBackend, WifiScanMode,
    WifiScanOutcome, WifiScanSecurity, build_iw_scan_abort_args, build_iw_scan_args,
    classify_iw_scan_abort_exit, parse_iw_scan_networks, parse_iw_scan_networks_excluding,
    parse_iw_scan_ssids, scan_nearby_networks, scan_nearby_networks_with_backend,
    scan_nearby_networks_with_backend_timeout, scan_nearby_ssids, scan_nearby_ssids_cancelable,
    unescape_iw_ssid,
};

use crate::config::{CARPLAY_AP_IP, DevSyncConfig, UploadUrlPolicy};
use crate::logs::LogBundleSources;
use crate::ota::StagedBundleReceipt;
use http::{graceful_close_client, write_response};
use routes::handle_client;
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Default bind port on the isolated CarPlay AP (`192.168.100.1:80`).
pub const DEFAULT_SETUP_SERVER_PORT: u16 = 80;

const PER_REQUEST_DEADLINE: Duration = Duration::from_secs(5);
const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_millis(250);
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(25);
const MAX_CONCURRENT_CLIENTS: usize = 8;

/// Pluggable nearby Wi-Fi scanner callback (defaults to `iw dev <iface> scan` on Linux).
pub type WifiScannerFn = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// Live gate evaluated before accepting or applying a `.zip` system update.
pub type UpdateInstallGateFn = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// Synchronous supervisor trigger invoked after staging a `.zip` bundle into `p4`.
/// Returns `Ok(())` strictly after Layer-1 `mzdd` verifies and accepts the update.
pub type ApplyStagedUpdateFn =
    Arc<dyn Fn(&StagedBundleReceipt) -> Result<(), ApplyStagedUpdateError> + Send + Sync>;

/// Default bind socket address (`192.168.100.1:80`).
pub fn default_setup_bind_addr() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(CARPLAY_AP_IP), DEFAULT_SETUP_SERVER_PORT)
}

/// Errors returned when starting the parked companion micro-HTTP server.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SetupServerError {
    #[error("setup server bind failed: {0}")]
    BindFailed(String),
    #[error("setup server invalid config: {0}")]
    InvalidConfig(String),
}

/// Configuration for [`SetupServerHandle::start`].
#[derive(Clone)]
pub struct SetupServerConfig {
    pub bind_addr: SocketAddr,
    /// Optional auto-shutdown timeout. `None` (default) keeps the parked server running until
    /// cancelled by the dash, driving/Reverse interlock, or sleep/ACC-OFF.
    pub timeout: Option<Duration>,
    pub initial_config: DevSyncConfig,
    /// Optional `<state_dir>` for atomic `0600` persistence of `dev-sync.json` and 802.1X certs.
    pub state_dir: Option<PathBuf>,
    /// Optional Layer-1 `p4` persist root (`/var/lib/mzd`) for `last-boot-error.txt` and `staged-update/`.
    pub mzd_persist_dir: Option<PathBuf>,
    /// Optional RAM log bundle sources for `GET /api/logs/latest`.
    pub log_sources: Option<LogBundleSources>,
    /// Live status summary displayed on the Companion `About` section.
    pub status: CompanionStatusSnapshot,
    /// Optional custom nearby Wi-Fi SSID scanner for `GET /api/wifi/scan`.
    pub wifi_scanner: Option<WifiScannerFn>,
    /// Optional injectable backend for [`WifiScanMode`] (defaults to Linux `iw`/`ip`).
    pub wifi_scan_backend: Option<Arc<dyn WifiScanBackend>>,
    /// Optional live gate evaluated on `/api/state` and `/api/update` (e.g. HAL connectivity).
    pub update_install_gate: Option<UpdateInstallGateFn>,
    /// Synchronous supervisor handoff invoked after staging a `.zip` bundle to `p4`.
    pub on_apply_staged_update: Option<ApplyStagedUpdateFn>,
    /// Optional override for minimum free-space headroom on `mzd_persist_dir` (defaults to 64 MiB).
    pub min_update_free_bytes: Option<u64>,
    /// Upload URL validation policy used for diagnostics relay metadata & Companion CSP.
    pub upload_url_policy: UploadUrlPolicy,
}

impl Default for SetupServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: default_setup_bind_addr(),
            timeout: None,
            initial_config: DevSyncConfig::default(),
            state_dir: None,
            mzd_persist_dir: None,
            log_sources: None,
            status: CompanionStatusSnapshot::default(),
            wifi_scanner: None,
            wifi_scan_backend: None,
            update_install_gate: None,
            on_apply_staged_update: None,
            min_update_free_bytes: None,
            upload_url_policy: UploadUrlPolicy::Strict,
        }
    }
}

impl fmt::Debug for SetupServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetupServerConfig")
            .field("bind_addr", &self.bind_addr)
            .field("timeout", &self.timeout)
            .field("initial_config", &self.initial_config)
            .field("state_dir", &self.state_dir)
            .field("status", &self.status)
            .finish()
    }
}

/// Handle to a running parked Kodo Companion micro-HTTP server.
///
/// Automatically cancels and joins the listener and optional mDNS responder threads on [`Drop`].
pub struct SetupServerHandle {
    bind_addr: SocketAddr,
    cancel: Arc<AtomicBool>,
    rx: Receiver<DevSyncConfig>,
    event_rx: Receiver<CompanionEvent>,
    thread: Option<JoinHandle<()>>,
    mdns: Option<MdnsResponderHandle>,
}

impl Drop for SetupServerHandle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        if let Some(m) = self.mdns.take() {
            m.shutdown();
        }
    }
}

impl fmt::Debug for SetupServerHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetupServerHandle")
            .field("bind_addr", &self.bind_addr)
            .field("mdns_active", &self.mdns.is_some())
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
            bind_addr: bound_addr,
            config: Mutex::new(config.initial_config),
            state_dir: config.state_dir,
            mzd_persist_dir: config.mzd_persist_dir,
            log_sources: config.log_sources,
            status: config.status,
            wifi_scanner: config.wifi_scanner,
            wifi_scan_backend: config.wifi_scan_backend,
            update_install_gate: config.update_install_gate,
            on_apply_staged_update: config.on_apply_staged_update,
            min_update_free_bytes: config.min_update_free_bytes,
            upload_url_policy: config.upload_url_policy,
            scan_lock: Mutex::new(()),
            update_lock: Mutex::new(()),
            timeout: config.timeout,
            cancel: Arc::clone(&cancel),
            saved: AtomicBool::new(false),
            client_connected: AtomicBool::new(false),
            last_relayed_at: Mutex::new(None),
            tx: Mutex::new(Some(tx)),
            event_tx: Mutex::new(event_tx),
        });

        let thread = thread::Builder::new()
            .name("gl-setup-http".to_string())
            .spawn(move || run_server_loop(listener, state))
            .map_err(|e| SetupServerError::BindFailed(format!("spawn server thread: {e}")))?;

        // Start RFC 6762 `greenlight.local` mDNS responder strictly when bound to production
        // port 80 on a non-loopback IPv4 (such as `192.168.100.1` on the CarPlay AP). Fail open
        // cleanly if UDP 5353 cannot bind so Companion HTTP setup remains reachable via IP.
        let mdns = if bound_addr.port() == DEFAULT_SETUP_SERVER_PORT
            && let IpAddr::V4(v4) = bound_addr.ip()
            && !v4.is_loopback()
            && !v4.is_unspecified()
        {
            match MdnsResponderHandle::start(v4, Arc::clone(&cancel)) {
                Ok(h) => Some(h),
                Err(e) => {
                    eprintln!(
                        "COMPANION_MDNS_BIND_WARN: UDP 5353 bind for {v4} failed ({e}); falling back to IP URL"
                    );
                    None
                }
            }
        } else {
            None
        };

        Ok(Self {
            bind_addr: bound_addr,
            cancel,
            rx,
            event_rx,
            thread: Some(thread),
            mdns,
        })
    }

    pub fn bind_addr(&self) -> SocketAddr {
        self.bind_addr
    }

    /// True when the co-resident RFC 6762 `greenlight.local` mDNS responder is active.
    pub fn mdns_active(&self) -> bool {
        self.mdns.is_some()
    }

    /// Bookmarkable uppercase ISO 18004 Alphanumeric URL encoded inside the dash QR code:
    /// `HTTP://GREENLIGHT.LOCAL` (23 chars, V2-Q 25x25 with safe center-crest RS margin) when
    /// bound to `192.168.100.1:80` with mDNS active, `HTTP://<ip>` on port 80 fallback, or
    /// `HTTP://<ip>:<port>` on non-80 test/simulator ports.
    pub fn setup_url(&self) -> String {
        format_companion_setup_url(self.bind_addr, self.mdns.is_some())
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
            && self.mdns.as_ref().is_none_or(|m| m.is_finished())
    }

    pub fn shutdown(mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        if let Some(m) = self.mdns.take() {
            m.shutdown();
        }
    }
}

/// Format the uppercase ISO 18004 Alphanumeric Companion setup URL for `bind_addr`:
/// - `HTTP://GREENLIGHT.LOCAL` (23 chars, V2-Q) on `192.168.100.1:80` when `mdns_active` is true;
/// - `HTTP://<ip>` on port 80 otherwise (preserving `192.168.100.1` fail-open fallback);
/// - `HTTP://<ip>:<port>` on non-80 test/simulator ports.
pub fn format_companion_setup_url(bind_addr: SocketAddr, mdns_active: bool) -> String {
    if bind_addr.port() == DEFAULT_SETUP_SERVER_PORT {
        if mdns_active && bind_addr.ip() == IpAddr::V4(CARPLAY_AP_IP) {
            COMPANION_MDNS_URL.to_string()
        } else {
            format!("HTTP://{}", bind_addr.ip())
        }
    } else {
        format!("HTTP://{bind_addr}")
    }
}

struct ServerState {
    bind_addr: SocketAddr,
    config: Mutex<DevSyncConfig>,
    state_dir: Option<PathBuf>,
    mzd_persist_dir: Option<PathBuf>,
    log_sources: Option<LogBundleSources>,
    status: CompanionStatusSnapshot,
    wifi_scanner: Option<WifiScannerFn>,
    wifi_scan_backend: Option<Arc<dyn WifiScanBackend>>,
    update_install_gate: Option<UpdateInstallGateFn>,
    on_apply_staged_update: Option<ApplyStagedUpdateFn>,
    min_update_free_bytes: Option<u64>,
    upload_url_policy: UploadUrlPolicy,
    scan_lock: Mutex<()>,
    update_lock: Mutex<()>,
    timeout: Option<Duration>,
    cancel: Arc<AtomicBool>,
    saved: AtomicBool,
    client_connected: AtomicBool,
    last_relayed_at: Mutex<Option<Instant>>,
    tx: Mutex<Option<mpsc::Sender<DevSyncConfig>>>,
    event_tx: Mutex<mpsc::Sender<CompanionEvent>>,
}

impl ServerState {
    fn emit_event(&self, evt: CompanionEvent) {
        let tx = self.event_tx.lock().unwrap_or_else(|e| e.into_inner());
        let _ = tx.send(evt);
    }

    fn mark_client_connected(&self) {
        if !self.client_connected.swap(true, Ordering::AcqRel) {
            self.emit_event(CompanionEvent::ClientConnected);
        }
    }

    pub(super) fn check_can_install_update(&self) -> Result<&Path, String> {
        if !self.status.can_install_update {
            return Err(self
                .status
                .install_update_reason
                .clone()
                .unwrap_or_else(|| "System update installation is unavailable.".to_string()));
        }
        let Some(dir) = self.mzd_persist_dir.as_deref() else {
            return Err("Persistent storage is unavailable for system updates.".to_string());
        };
        if self.on_apply_staged_update.is_none() {
            return Err("System update trigger is unavailable.".to_string());
        }
        if let Some(ref gate) = self.update_install_gate {
            gate()?;
        }
        Ok(dir)
    }

    pub(super) fn effective_scan_mode(&self) -> Option<WifiScanMode> {
        if let Some(ref mode) = self.status.wifi_scan_mode {
            return Some(mode.clone());
        }
        self.status
            .wifi_scan_iface
            .clone()
            .map(WifiScanMode::DedicatedStaIface)
    }

    /// True only when a live nearby Wi-Fi scan can actually run (custom scanner, injected
    /// backend + scan mode, dedicated non-AP Linux interface, or Linux WL1285Q Multi-Role `scan0`).
    pub(super) fn can_scan_wifi(&self) -> bool {
        if self.wifi_scanner.is_some() {
            return true;
        }
        let has_mode = self.effective_scan_mode().is_some();
        has_mode && (cfg!(target_os = "linux") || self.wifi_scan_backend.is_some())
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
            || state.timeout.is_some_and(|t| start.elapsed() >= t)
        {
            break;
        }
        match listener.accept() {
            Ok((mut stream, _peer)) => {
                let prev = active.fetch_add(1, Ordering::AcqRel);
                if prev >= MAX_CONCURRENT_CLIENTS {
                    active.fetch_sub(1, Ordering::AcqRel);
                    let _ = stream.set_nonblocking(false);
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
                        graceful_close_client(&mut stream, &state_c.cancel);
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
