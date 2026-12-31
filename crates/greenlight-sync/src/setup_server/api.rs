// SPDX-License-Identifier: GPL-3.0-or-later
//! Same-origin JSON & binary API handlers for the quiet Kodo Obsidian Mobile Companion server
//! (`/api/state`, `/api/wifi/scan`, `/api/settings`, `/api/logs/latest`,
//! `/api/logs/relay-meta`, `/api/logs/relay-complete`).

use super::ServerState;
use super::http::{HttpRequest, json_quote, write_binary_download_response, write_response};
use super::wifi_scan::{
    ScannedWifiNetwork, WifiScanMode, WifiScanOutcome, WifiScanSecurity, scan_nearby_networks,
    scan_nearby_networks_with_backend,
};
use crate::config::{
    DEFAULT_TELEMETRY_UPLOAD_URL, DevSyncConfig, MAX_SAVED_WIFI_NETWORKS, SavedWifiNetwork,
    WifiAuth, WifiConnectMode, is_default_telemetry_url, validate_bearer_token,
    validate_upload_url_with_policy,
};
use crate::crypto::zeroize_string;
use crate::logs::{
    LogBundleError, LogBundleSources, build_ram_log_bundle_cancelable, build_s3_object_url,
    format_s3_bundle_filename,
};
use crate::ota::read_last_boot_error;
use serde::{Deserialize, Serialize};
use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Live status metadata surfaced on the Companion page `About` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompanionStatusSnapshot {
    pub queued_logs_count: usize,
    pub queued_logs_bytes: u64,
    pub last_sync_label: String,
    pub os_version: String,
    pub vip_link_label: String,
    pub wifi_scan_iface: Option<String>,
    /// Explicit scan strategy (dedicated non-AP `wlan1` or WL1285Q Multi-Role `scan0`).
    pub wifi_scan_mode: Option<WifiScanMode>,
    /// Whether a dedicated secondary Wi-Fi STA interface (e.g. USB `wlan1`) is attached.
    pub has_dedicated_sta_wifi: bool,
    /// Active CarPlay SoftAP SSID excluded from nearby scan results.
    pub ap_ssid: Option<String>,
    /// Whether this boot supports staging & installing `.zip` system updates.
    pub can_install_update: bool,
    /// Optional human-readable reason when `can_install_update` is false.
    pub install_update_reason: Option<String>,
}

impl Default for CompanionStatusSnapshot {
    fn default() -> Self {
        Self {
            queued_logs_count: 0,
            queued_logs_bytes: 0,
            last_sync_label: "Never".to_string(),
            os_version: env!("CARGO_PKG_VERSION").to_string(),
            vip_link_label: "Online".to_string(),
            wifi_scan_iface: None,
            wifi_scan_mode: None,
            has_dedicated_sta_wifi: false,
            ap_ssid: None,
            can_install_update: false,
            install_update_reason: None,
        }
    }
}

/// Live events emitted by the parked Companion server to `greenlight-daemon`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompanionEvent {
    /// An iPhone opened the Companion page or called the Companion API on the CarPlay SoftAP.
    ClientConnected,
    /// User added/edited/removed a Wi-Fi slot or toggled updates/diagnostics/custom server.
    ConfigUpdated(DevSyncConfig),
    /// Phone browser completed direct cellular/internet relay upload of a diagnostics bundle.
    DiagnosticsRelayed,
}

#[derive(Serialize)]
struct CertPresence {
    has_ca_cert: bool,
    has_client_cert: bool,
    has_private_key: bool,
}

#[derive(Serialize)]
struct SecretPresence {
    has_key_passphrase: bool,
    has_password: bool,
}

#[derive(Serialize)]
struct NetworkView {
    id: String,
    ssid: String,
    mode: WifiConnectMode,
    auth_type: &'static str,
    security_label: &'static str,
    identity: Option<String>,
    domain_suffix_match: Option<String>,
    #[serde(flatten)]
    certs: CertPresence,
    #[serde(flatten)]
    secrets: SecretPresence,
}

#[derive(Serialize)]
struct CompanionToggles {
    auto_download_updates: bool,
    share_diagnostics: bool,
    scrub_public_uploads: bool,
    auto_upload_on_park: bool,
}

#[derive(Serialize)]
struct UpdateCapability {
    can_install_update: bool,
    install_update_reason: Option<String>,
}

#[derive(Serialize)]
struct WifiCapability {
    can_scan_wifi: bool,
    has_dedicated_sta_wifi: bool,
}

#[derive(Serialize)]
struct StateResponse<'a> {
    #[serde(flatten)]
    wifi: WifiCapability,
    max_networks: usize,
    networks: Vec<NetworkView>,
    #[serde(flatten)]
    toggles: CompanionToggles,
    #[serde(flatten)]
    update: UpdateCapability,
    last_boot_error: Option<String>,
    developer_mode_enabled: bool,
    upload_url: String,
    default_upload_url: &'static str,
    is_custom_upload_url: bool,
    has_bearer_token: bool,
    device_id: Option<String>,
    queued_logs_count: usize,
    queued_logs_bytes: u64,
    last_sync_label: &'a str,
    os_version: &'a str,
    vip_link_label: &'a str,
}

#[derive(Default, Deserialize)]
struct SettingsInput {
    #[serde(default)]
    auto_download_updates: Option<bool>,
    #[serde(default)]
    share_diagnostics: Option<bool>,
    #[serde(default)]
    scrub_public_uploads: Option<bool>,
    #[serde(default)]
    auto_upload_on_park: Option<bool>,
    #[serde(default)]
    upload_url: Option<String>,
    #[serde(default)]
    upload_bearer_token: Option<String>,
    #[serde(default)]
    clear_bearer_token: bool,
    #[serde(default)]
    reset_device_id: bool,
}

impl Drop for SettingsInput {
    fn drop(&mut self) {
        if let Some(ref mut s) = self.upload_bearer_token {
            zeroize_string(s);
        }
    }
}

/// Reload daemon-owned `developer_mode_enabled` and adopt any daemon-assigned `device_id`
/// from the latest on-disk `dev-sync.json` so concurrent Kodo Developer Mode toggles or `wlan1`
/// uploads are never clobbered when Companion saves settings or prepares a diagnostics relay.
pub(super) fn refresh_non_companion_fields_from_disk(
    state_dir: Option<&Path>,
    cfg: &mut DevSyncConfig,
) {
    let Some(dir) = state_dir else {
        return;
    };
    if let Ok(Some(disk)) = DevSyncConfig::load_from_dir(dir) {
        cfg.developer_mode_enabled = disk.developer_mode_enabled;
        if cfg.device_id.is_none() && disk.device_id.is_some() {
            cfg.device_id = disk.device_id.clone();
        }
    }
}

/// Format elapsed duration since a confirmed Companion diagnostics relay (`"Just now"`,
/// `"5m ago"`, `"2h ago"`).
pub fn format_companion_sync_age(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs < 60 {
        "Just now".to_string()
    } else if secs < 3_600 {
        format!("{}m ago", secs / 60)
    } else {
        format!("{}h ago", secs / 3_600)
    }
}

pub(super) fn handle_api_get_state(stream: &mut TcpStream, state: &ServerState) {
    let mut cfg = state
        .config
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    refresh_non_companion_fields_from_disk(state.state_dir.as_deref(), &mut cfg);
    send_state_json(stream, &cfg, state);
}

#[derive(Serialize)]
struct ScannedNetworkView {
    ssid: String,
    rssi_dbm: i32,
    security: WifiScanSecurity,
    security_label: &'static str,
    auth_type: &'static str,
}

impl From<ScannedWifiNetwork> for ScannedNetworkView {
    fn from(n: ScannedWifiNetwork) -> Self {
        Self {
            ssid: n.ssid,
            rssi_dbm: n.rssi_dbm,
            security: n.security,
            security_label: n.security.label(),
            auth_type: n.security.auth_type_hint(),
        }
    }
}

pub(super) fn handle_api_wifi_scan(stream: &mut TcpStream, state: &ServerState) {
    let supported = state.can_scan_wifi();
    if !supported {
        let body = serde_json::json!({
            "supported": false,
            "busy": false,
            "ssids": Vec::<String>::new(),
            "networks": Vec::<ScannedNetworkView>::new(),
        })
        .to_string();
        let _ = write_response(stream, 200, "application/json; charset=utf-8", &body);
        return;
    }

    let outcome = if let Some(ref scanner) = state.wifi_scanner {
        let ap_excl = state.status.ap_ssid.as_deref();
        let nets = scanner()
            .into_iter()
            .filter(|s| s != "MZD-AP" && ap_excl.is_none_or(|ap| ap != s))
            .map(|ssid| ScannedWifiNetwork {
                ssid,
                rssi_dbm: -60,
                security: WifiScanSecurity::Wpa2,
            })
            .collect();
        WifiScanOutcome::Ok(nets)
    } else if let Some(mode) = state.effective_scan_mode() {
        let mut exclude: Vec<&str> = Vec::new();
        if let Some(ref ap) = state.status.ap_ssid
            && !ap.is_empty()
        {
            exclude.push(ap.as_str());
        }
        if let Some(ref backend) = state.wifi_scan_backend {
            scan_nearby_networks_with_backend(
                backend.as_ref(),
                &mode,
                &exclude,
                &state.cancel,
                &state.scan_lock,
            )
        } else {
            scan_nearby_networks(&mode, &exclude, &state.cancel)
        }
    } else {
        WifiScanOutcome::Ok(Vec::new())
    };

    let body = match outcome {
        WifiScanOutcome::Ok(nets) => {
            let ssids: Vec<String> = nets.iter().map(|n| n.ssid.clone()).collect();
            let views: Vec<ScannedNetworkView> =
                nets.into_iter().map(ScannedNetworkView::from).collect();
            serde_json::json!({
                "supported": true,
                "busy": false,
                "ssids": ssids,
                "networks": views,
            })
            .to_string()
        }
        WifiScanOutcome::Busy => serde_json::json!({
            "supported": true,
            "busy": true,
            "ssids": Vec::<String>::new(),
            "networks": Vec::<ScannedNetworkView>::new(),
            "error": "Scan already in progress",
        })
        .to_string(),
        WifiScanOutcome::Cancelled => return,
        WifiScanOutcome::Failed(msg) => serde_json::json!({
            "supported": true,
            "busy": false,
            "ssids": Vec::<String>::new(),
            "networks": Vec::<ScannedNetworkView>::new(),
            "error": msg,
        })
        .to_string(),
    };
    let _ = write_response(stream, 200, "application/json; charset=utf-8", &body);
}

pub(super) fn handle_api_post_settings(
    stream: &mut TcpStream,
    req: &HttpRequest,
    state: &ServerState,
) {
    let input: SettingsInput = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(_) => {
            send_json_error(stream, 400, "Invalid settings JSON payload");
            return;
        }
    };

    let mut guard = state.config.lock().unwrap_or_else(|e| e.into_inner());
    let mut next_cfg = guard.clone();
    let prev_origin =
        validate_upload_url_with_policy(next_cfg.effective_upload_url(), state.upload_url_policy)
            .ok()
            .map(|u| u.origin_string());

    if let Some(v) = input.auto_download_updates {
        next_cfg.auto_download_updates = v;
    }
    if let Some(v) = input.share_diagnostics {
        next_cfg.share_diagnostics = v;
    }
    if let Some(v) = input.scrub_public_uploads {
        next_cfg.set_scrub_public_uploads(v);
    }
    if let Some(v) = input.auto_upload_on_park {
        next_cfg.auto_upload_on_park = v;
    }
    if let Some(ref raw_url) = input.upload_url {
        let trimmed = raw_url.trim();
        if is_default_telemetry_url(trimmed) {
            next_cfg.upload_url = None;
        } else {
            next_cfg.upload_url = Some(trimmed.to_string());
        }
    }
    let next_origin =
        validate_upload_url_with_policy(next_cfg.effective_upload_url(), state.upload_url_policy)
            .ok()
            .map(|u| u.origin_string());
    let origin_changed = input.upload_url.is_some() && next_origin != prev_origin;
    let is_custom = next_cfg.is_custom_upload_url();
    let new_token = input
        .upload_bearer_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // Never retain a previous custom server's Bearer token when resetting to the open-ingest
    // default endpoint or switching to a different origin without explicitly supplying a new token.
    if input.clear_bearer_token || !is_custom {
        next_cfg.upload_bearer_token = None;
    } else if let Some(tok) = new_token {
        next_cfg.upload_bearer_token = Some(tok.to_string());
    } else if origin_changed {
        next_cfg.upload_bearer_token = None;
    }
    if input.reset_device_id
        && let Err(e) = next_cfg.reset_device_id()
    {
        send_json_error(stream, 500, &e.to_string());
        return;
    }

    refresh_non_companion_fields_from_disk(state.state_dir.as_deref(), &mut next_cfg);
    if let Err(e) = next_cfg.validate() {
        send_json_error(stream, 400, &e.to_string());
        return;
    }
    if let Some(ref dir) = state.state_dir
        && let Err(e) = next_cfg.save_to_dir(dir)
    {
        send_json_error(stream, 500, &format!("failed saving config: {e}"));
        return;
    }

    *guard = next_cfg.clone();
    drop(guard);
    state.emit_event(CompanionEvent::ConfigUpdated(next_cfg.clone()));
    send_state_json(stream, &next_cfg, state);
}

#[derive(Serialize)]
struct RelayMetaResponse {
    target_url: String,
    filename: String,
    device_id: String,
    os_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    bearer_token: Option<String>,
}

impl Drop for RelayMetaResponse {
    fn drop(&mut self) {
        if let Some(ref mut tok) = self.bearer_token {
            zeroize_string(tok);
        }
    }
}

fn sanitize_relay_version(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
        .take(32)
        .collect();
    if clean.is_empty() {
        "0.0.0".to_string()
    } else {
        clean
    }
}

/// Prepare metadata for direct phone LTE/5G diagnostics relay (`POST /api/logs/relay-meta`).
///
/// Security boundary: guarded by the parked-only QR session gate, isolated WPA2-PSK CarPlay SoftAP
/// (`192.168.100.1:80`), strict same-origin (`Host`/`Origin`/`Sec-Fetch-Site`), `POST` JSON
/// `Content-Type`, `Cache-Control: no-store`, and RAM zeroization. An optional custom ingest
/// `bearer_token` is emitted strictly when `is_custom_upload_url()` is true and NEVER for the
/// open-ingest default Greenlight telemetry endpoint.
pub(super) fn handle_api_logs_relay_meta(stream: &mut TcpStream, state: &ServerState) {
    let mut guard = state.config.lock().unwrap_or_else(|e| e.into_inner());
    let had_device_id = guard.device_id.is_some();
    let mut next_cfg = guard.clone();
    refresh_non_companion_fields_from_disk(state.state_dir.as_deref(), &mut next_cfg);

    let parsed_url = match validate_upload_url_with_policy(
        next_cfg.effective_upload_url(),
        state.upload_url_policy,
    ) {
        Ok(u) => u,
        Err(e) => {
            send_json_error(stream, 400, &e.to_string());
            return;
        }
    };
    let custom_bearer_token = if next_cfg.is_custom_upload_url() {
        if let Some(ref tok) = next_cfg.upload_bearer_token
            && let Err(e) = validate_bearer_token(tok)
        {
            send_json_error(stream, 400, &e.to_string());
            return;
        }
        next_cfg.upload_bearer_token.clone()
    } else {
        None
    };

    let mut device_id_created = false;
    if next_cfg.device_id.is_none() {
        if let Err(e) = next_cfg.ensure_device_id() {
            send_json_error(stream, 500, &format!("failed assigning device_id: {e}"));
            return;
        }
        if let Some(ref dir) = state.state_dir
            && let Err(e) = next_cfg.save_to_dir(dir)
        {
            send_json_error(stream, 500, &format!("failed saving device_id: {e}"));
            return;
        }
        *guard = next_cfg.clone();
        device_id_created = true;
    } else if !had_device_id {
        // Adopted daemon-assigned device_id from disk; mirror into RAM so /api/logs/latest matches.
        *guard = next_cfg.clone();
    }
    drop(guard);

    if device_id_created {
        state.emit_event(CompanionEvent::ConfigUpdated(next_cfg.clone()));
    }

    let Some(device_id) = next_cfg.device_id.clone() else {
        send_json_error(stream, 500, "device_id unavailable");
        return;
    };

    let os_version = sanitize_relay_version(&state.status.os_version);
    let now_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let filename = format_s3_bundle_filename(now_epoch, &os_version);
    let target_url = match build_s3_object_url(&parsed_url.to_url_string(), &device_id, &filename) {
        Ok(url) => url,
        Err(e) => {
            send_json_error(stream, 500, &e.to_string());
            return;
        }
    };

    let payload = RelayMetaResponse {
        target_url,
        filename,
        device_id,
        os_version,
        bearer_token: custom_bearer_token,
    };
    match serde_json::to_string(&payload) {
        Ok(mut json) => {
            let _ = write_response(stream, 200, "application/json; charset=utf-8", &json);
            zeroize_string(&mut json);
        }
        Err(_) => send_json_error(stream, 500, "Failed serializing relay metadata"),
    }
}

pub(super) fn handle_api_logs_relay_complete(stream: &mut TcpStream, state: &ServerState) {
    *state
        .last_relayed_at
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    state.emit_event(CompanionEvent::DiagnosticsRelayed);
    let _ = write_response(
        stream,
        200,
        "application/json; charset=utf-8",
        "{\"ok\":true}\n",
    );
}

pub(super) fn handle_api_logs_latest(stream: &mut TcpStream, state: &ServerState) {
    let mut cfg = state
        .config
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    refresh_non_companion_fields_from_disk(state.state_dir.as_deref(), &mut cfg);
    let sources = if let Some(ref custom) = state.log_sources {
        let mut src = custom.clone();
        if src.device_id.is_none() {
            src.device_id = cfg.device_id.clone();
        }
        src
    } else {
        let mut src = LogBundleSources::from_dev_sync_config(&cfg, true);
        src.os_version = state.status.os_version.clone();
        src
    };
    match build_ram_log_bundle_cancelable(&sources, &state.cancel) {
        Ok(bundle) => {
            let _ = write_binary_download_response(
                stream,
                "application/gzip",
                &bundle.filename,
                &bundle.gz_bytes,
                &state.cancel,
                &state.saved,
            );
        }
        Err(LogBundleError::Cancelled) => {}
        Err(e) => {
            send_json_error(stream, 500, &format!("failed building log bundle: {e}"));
        }
    }
}

pub(super) fn send_state_json(stream: &mut TcpStream, cfg: &DevSyncConfig, state: &ServerState) {
    let status = &state.status;
    let networks = cfg
        .effective_networks()
        .into_iter()
        .map(network_to_view)
        .collect();
    let (can_install_update, install_update_reason) = match state.check_can_install_update() {
        Ok(_) => (true, None),
        Err(reason) => (false, Some(reason)),
    };
    let last_boot_error = state
        .mzd_persist_dir
        .as_deref()
        .and_then(|dir| read_last_boot_error(dir).ok().flatten());
    let dynamic_sync_label = state
        .last_relayed_at
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map(|t| format_companion_sync_age(t.elapsed()));
    let last_sync_label = dynamic_sync_label
        .as_deref()
        .unwrap_or(status.last_sync_label.as_str());
    let has_dedicated_sta_wifi = status.has_dedicated_sta_wifi
        || matches!(
            state.effective_scan_mode(),
            Some(WifiScanMode::DedicatedStaIface(_))
        );
    let payload = StateResponse {
        wifi: WifiCapability {
            can_scan_wifi: state.can_scan_wifi(),
            has_dedicated_sta_wifi,
        },
        max_networks: MAX_SAVED_WIFI_NETWORKS,
        networks,
        toggles: CompanionToggles {
            auto_download_updates: cfg.auto_download_updates,
            share_diagnostics: cfg.share_diagnostics,
            scrub_public_uploads: cfg.scrub_public_uploads(),
            auto_upload_on_park: cfg.auto_upload_on_park,
        },
        update: UpdateCapability {
            can_install_update,
            install_update_reason,
        },
        last_boot_error,
        developer_mode_enabled: cfg.developer_mode_enabled,
        upload_url: cfg.upload_url.clone().unwrap_or_default(),
        default_upload_url: DEFAULT_TELEMETRY_UPLOAD_URL,
        is_custom_upload_url: cfg.is_custom_upload_url(),
        has_bearer_token: cfg.is_custom_upload_url() && cfg.upload_bearer_token.is_some(),
        device_id: cfg.device_id.clone(),
        queued_logs_count: status.queued_logs_count,
        queued_logs_bytes: status.queued_logs_bytes,
        last_sync_label,
        os_version: &status.os_version,
        vip_link_label: &status.vip_link_label,
    };
    if let Ok(json) = serde_json::to_string(&payload) {
        let _ = write_response(stream, 200, "application/json; charset=utf-8", &json);
    } else {
        send_json_error(stream, 500, "Failed serializing state");
    }
}

fn network_to_view(net: SavedWifiNetwork) -> NetworkView {
    let auth_type = net.auth.kind_tag();
    let security_label = net.auth.security_label();
    let (
        identity,
        domain_suffix_match,
        has_ca_cert,
        has_client_cert,
        has_private_key,
        has_key_passphrase,
        has_password,
    ) = match &net.auth {
        WifiAuth::WpaPsk { .. } => (None, None, false, false, false, false, true),
        WifiAuth::EapTls {
            identity,
            ca_cert_path,
            private_key_path,
            key_passphrase,
            domain_suffix_match,
            ..
        } => (
            Some(identity.clone()),
            domain_suffix_match.clone(),
            ca_cert_path.is_some(),
            true,
            private_key_path.is_some(),
            key_passphrase.as_ref().is_some_and(|p| !p.is_empty()),
            false,
        ),
        WifiAuth::EapPeap {
            identity,
            ca_cert_path,
            domain_suffix_match,
            ..
        } => (
            Some(identity.clone()),
            domain_suffix_match.clone(),
            ca_cert_path.is_some(),
            false,
            false,
            false,
            true,
        ),
    };
    NetworkView {
        id: net.id,
        ssid: net.ssid,
        mode: net.mode,
        auth_type,
        security_label,
        identity,
        domain_suffix_match,
        certs: CertPresence {
            has_ca_cert,
            has_client_cert,
            has_private_key,
        },
        secrets: SecretPresence {
            has_key_passphrase,
            has_password,
        },
    }
}

pub(super) fn send_json_error(stream: &mut TcpStream, status: u16, msg: &str) {
    let body = format!("{{\"error\":{}}}\n", json_quote(msg));
    let _ = write_response(stream, status, "application/json; charset=utf-8", &body);
}

pub(super) fn clean_opt(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    (!s.is_empty()).then(|| s.to_string())
}
