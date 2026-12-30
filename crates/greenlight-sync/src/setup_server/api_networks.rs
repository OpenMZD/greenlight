// SPDX-License-Identifier: GPL-3.0-or-later
//! Network slot mutation handlers (`POST /api/networks`, `DELETE /api/networks/<id>`) supporting
//! JSON + base64 AND `multipart/form-data` `<= 64 KiB` 802.1X certificate/key uploads.

use super::ServerState;
use super::api::{CompanionEvent, clean_opt, send_json_error, send_state_json};
use super::http::HttpRequest;
use super::multipart::{ZeroizingMultipart, parse_multipart_form_data};
use crate::config::{
    ConfigError, DevSyncConfig, MAX_SAVED_WIFI_NETWORKS, SavedWifiNetwork, WifiAuth, WifiCertKind,
    WifiConnectMode, next_slot_cert_path, prune_unused_slot_certs, store_wifi_cert_at_path,
    validate_slot_id, validate_ssid_utf8, validate_wifi_cert_bytes,
};
use crate::crypto::{base64_decode_strict, zeroize_bytes, zeroize_string};
use crate::wifi::remove_wpa_config_secure;
use serde::Deserialize;
use std::net::TcpStream;
use std::path::{Path, PathBuf};

#[derive(Default, Deserialize)]
struct NetworkInput {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    ssid: String,
    #[serde(default)]
    mode: WifiConnectMode,
    #[serde(default)]
    auth_type: String,
    #[serde(default)]
    psk: Option<String>,
    #[serde(default)]
    identity: Option<String>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    key_passphrase: Option<String>,
    #[serde(default)]
    domain_suffix_match: Option<String>,
    #[serde(default)]
    ca_cert_b64: Option<String>,
    #[serde(default)]
    client_cert_b64: Option<String>,
    #[serde(default)]
    private_key_b64: Option<String>,
    #[serde(default)]
    client_pkcs12_b64: Option<String>,
    #[serde(skip)]
    ca_cert_raw: Option<Vec<u8>>,
    #[serde(skip)]
    client_cert_raw: Option<Vec<u8>>,
    #[serde(skip)]
    private_key_raw: Option<Vec<u8>>,
    #[serde(skip)]
    client_pkcs12_raw: Option<Vec<u8>>,
}

impl Drop for NetworkInput {
    fn drop(&mut self) {
        if let Some(ref mut s) = self.psk {
            zeroize_string(s);
        }
        if let Some(ref mut s) = self.password {
            zeroize_string(s);
        }
        if let Some(ref mut s) = self.key_passphrase {
            zeroize_string(s);
        }
        if let Some(ref mut s) = self.private_key_b64 {
            zeroize_string(s);
        }
        if let Some(ref mut s) = self.client_pkcs12_b64 {
            zeroize_string(s);
        }
        if let Some(ref mut b) = self.private_key_raw {
            zeroize_bytes(b);
        }
        if let Some(ref mut b) = self.client_pkcs12_raw {
            zeroize_bytes(b);
        }
    }
}

struct StagedCerts {
    items: Vec<(WifiCertKind, PathBuf, Vec<u8>)>,
}

impl StagedCerts {
    fn new() -> Self {
        Self { items: Vec::new() }
    }

    fn stage_optional(
        &mut self,
        state_dir: Option<&Path>,
        slot_id: &str,
        kind: WifiCertKind,
        raw: Option<&[u8]>,
        b64: Option<&str>,
    ) -> Result<Option<PathBuf>, String> {
        let mut bytes: Option<Vec<u8>> = if let Some(raw_bytes) = raw {
            Some(raw_bytes.to_vec())
        } else if let Some(b64_str) = clean_opt(b64) {
            let compact: String = b64_str.chars().filter(|c| !c.is_whitespace()).collect();
            let decoded = base64_decode_strict(&compact)
                .map_err(|_| "Invalid base64 certificate upload".to_string())?;
            Some(decoded)
        } else {
            None
        };

        let Some(buf) = bytes.take() else {
            return Ok(None);
        };
        let dir = state_dir
            .ok_or_else(|| "Certificate storage directory is not configured".to_string())?;
        if let Err(e) = validate_wifi_cert_bytes(kind, &buf) {
            let mut drop_buf = buf;
            zeroize_bytes(&mut drop_buf);
            return Err(e.to_string());
        }
        // Allocate a non-existent destination path (canonical when absent, generation-suffixed
        // when a live cert already exists) so live certs are NEVER overwritten before config save.
        let target_path = match next_slot_cert_path(dir, slot_id, kind) {
            Ok(p) => p,
            Err(e) => {
                let mut drop_buf = buf;
                zeroize_bytes(&mut drop_buf);
                return Err(e.to_string());
            }
        };
        self.items.push((kind, target_path.clone(), buf));
        Ok(Some(target_path))
    }

    fn commit(&self, state_dir: &Path) -> Result<Vec<PathBuf>, String> {
        let mut written = Vec::with_capacity(self.items.len());
        for (kind, dst_path, bytes) in &self.items {
            match store_wifi_cert_at_path(state_dir, dst_path, *kind, bytes) {
                Ok(p) => written.push(p),
                Err(e) => {
                    for p in &written {
                        let _ = remove_wpa_config_secure(p);
                    }
                    return Err(format!("failed storing 802.1X credential: {e}"));
                }
            }
        }
        Ok(written)
    }
}

impl Drop for StagedCerts {
    fn drop(&mut self) {
        for (_, _, buf) in &mut self.items {
            zeroize_bytes(buf);
        }
    }
}

pub(super) fn handle_api_post_network(
    stream: &mut TcpStream,
    req: &HttpRequest,
    state: &ServerState,
    csrf_token: &str,
) {
    let input = match parse_network_input(req) {
        Ok(inp) => inp,
        Err(msg) => {
            send_json_error(stream, 400, &msg);
            return;
        }
    };
    if let Err(e) = validate_ssid_utf8(&input.ssid) {
        send_json_error(stream, 400, &e.to_string());
        return;
    }

    let mut guard = state.config.lock().unwrap_or_else(|e| e.into_inner());
    let mut next_cfg = guard.clone();
    next_cfg.migrate_legacy_wifi();

    let slot_id = match resolve_slot_id(&input.id, &next_cfg) {
        Ok(id) => id,
        Err(msg) => {
            send_json_error(stream, 400, &msg);
            return;
        }
    };
    let existing = next_cfg
        .saved_networks
        .iter()
        .find(|n| n.id == slot_id)
        .cloned();
    if existing.is_none() && next_cfg.saved_networks.len() >= MAX_SAVED_WIFI_NETWORKS {
        send_json_error(stream, 400, "Maximum of 5 saved Wi-Fi networks reached");
        return;
    }

    let mut staged = StagedCerts::new();
    let auth = match build_wifi_auth(
        &input,
        existing.as_ref(),
        &slot_id,
        state.state_dir.as_deref(),
        &mut staged,
    ) {
        Ok(a) => a,
        Err(msg) => {
            send_json_error(stream, 400, &msg);
            return;
        }
    };

    let net = SavedWifiNetwork {
        id: slot_id.clone(),
        ssid: input.ssid.clone(),
        mode: input.mode,
        auth: auth.clone(),
    };
    if let Err(e) = next_cfg.upsert_network(net) {
        send_json_error(stream, 400, &e.to_string());
        return;
    }
    if let Some(ref dir) = state.state_dir {
        let written = match staged.commit(dir) {
            Ok(paths) => paths,
            Err(msg) => {
                send_json_error(stream, 500, &msg);
                return;
            }
        };
        if let Err(e) = next_cfg.save_to_dir(dir) {
            // Every path in `written` was newly allocated (never overwriting live certs), so
            // unconditional rollback is lossless for both new slots and updates.
            for p in &written {
                let _ = remove_wpa_config_secure(p);
            }
            send_json_error(stream, 500, &format!("failed saving config: {e}"));
            return;
        }
        let keep = auth.cert_paths();
        let _ = prune_unused_slot_certs(dir, &slot_id, &keep);
    }

    *guard = next_cfg.clone();
    drop(guard);
    state.emit_event(CompanionEvent::ConfigUpdated(next_cfg.clone()));
    send_state_json(stream, &next_cfg, &state.status, csrf_token);
}

pub(super) fn handle_api_delete_network(
    stream: &mut TcpStream,
    slot_id: &str,
    state: &ServerState,
    csrf_token: &str,
) {
    if let Err(e) = validate_slot_id(slot_id) {
        send_json_error(stream, 400, &e.to_string());
        return;
    }

    let mut guard = state.config.lock().unwrap_or_else(|e| e.into_inner());
    let mut next_cfg = guard.clone();
    // `remove_network_in_dir` persists `dev-sync.json` atomically FIRST, and only removes
    // `<state_dir>/wifi-certs/` files after save succeeds.
    match next_cfg.remove_network_in_dir(slot_id, state.state_dir.as_deref()) {
        Ok(false) => {
            send_json_error(stream, 404, "Network slot not found");
            return;
        }
        Err(ConfigError::Io(e)) => {
            send_json_error(stream, 500, &format!("failed saving config: {e}"));
            return;
        }
        Err(e) => {
            send_json_error(stream, 400, &e.to_string());
            return;
        }
        Ok(true) => {}
    }

    *guard = next_cfg.clone();
    drop(guard);
    state.emit_event(CompanionEvent::ConfigUpdated(next_cfg.clone()));
    send_state_json(stream, &next_cfg, &state.status, csrf_token);
}

fn parse_network_input(req: &HttpRequest) -> Result<NetworkInput, String> {
    let ct = req
        .headers
        .get("content-type")
        .map(String::as_str)
        .unwrap_or("");
    if ct.to_ascii_lowercase().starts_with("multipart/form-data") {
        let parts = parse_multipart_form_data(ct, &req.body)
            .map_err(|_| "Malformed multipart/form-data payload".to_string())?;
        return build_input_from_multipart(parts);
    }
    serde_json::from_slice(&req.body).map_err(|_| "Invalid network JSON payload".to_string())
}

fn build_input_from_multipart(mut parts: ZeroizingMultipart) -> Result<NetworkInput, String> {
    let take_str = |map: &mut ZeroizingMultipart, k: &str| -> Result<Option<String>, String> {
        let Some(raw) = map.remove(k) else {
            return Ok(None);
        };
        let s = match String::from_utf8(raw) {
            Ok(s) => s,
            Err(e) => {
                let mut bad = e.into_bytes();
                zeroize_bytes(&mut bad);
                return Err(format!("field {k:?} must be valid UTF-8"));
            }
        };
        Ok((!s.is_empty()).then_some(s))
    };
    let mode = match take_str(&mut parts, "mode")?.as_deref() {
        Some("on_demand_only") => WifiConnectMode::OnDemandOnly,
        _ => WifiConnectMode::AutoOnPark,
    };
    Ok(NetworkInput {
        id: take_str(&mut parts, "id")?,
        ssid: take_str(&mut parts, "ssid")?.unwrap_or_default(),
        mode,
        auth_type: take_str(&mut parts, "auth_type")?.unwrap_or_else(|| "wpa_psk".to_string()),
        psk: take_str(&mut parts, "psk")?,
        identity: take_str(&mut parts, "identity")?,
        password: take_str(&mut parts, "password")?,
        key_passphrase: take_str(&mut parts, "key_passphrase")?,
        domain_suffix_match: take_str(&mut parts, "domain_suffix_match")?,
        ca_cert_b64: take_str(&mut parts, "ca_cert_b64")?,
        client_cert_b64: take_str(&mut parts, "client_cert_b64")?,
        private_key_b64: take_str(&mut parts, "private_key_b64")?,
        client_pkcs12_b64: take_str(&mut parts, "client_pkcs12_b64")?,
        ca_cert_raw: parts.remove("ca_cert").filter(|b| !b.is_empty()),
        client_cert_raw: parts.remove("client_cert").filter(|b| !b.is_empty()),
        private_key_raw: parts.remove("private_key").filter(|b| !b.is_empty()),
        client_pkcs12_raw: parts.remove("client_pkcs12").filter(|b| !b.is_empty()),
    })
}

fn resolve_slot_id(raw_id: &Option<String>, cfg: &DevSyncConfig) -> Result<String, String> {
    if let Some(id) = raw_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        validate_slot_id(id).map_err(|e| e.to_string())?;
        return Ok(id.to_string());
    }
    for idx in 1..=MAX_SAVED_WIFI_NETWORKS + 4 {
        let cand = format!("slot-{idx}");
        if !cfg.saved_networks.iter().any(|n| n.id == cand) {
            return Ok(cand);
        }
    }
    Err("No free slot ID available".to_string())
}

fn build_wifi_auth(
    input: &NetworkInput,
    existing: Option<&SavedWifiNetwork>,
    slot_id: &str,
    state_dir: Option<&Path>,
    staged: &mut StagedCerts,
) -> Result<WifiAuth, String> {
    match input.auth_type.as_str() {
        "" | "wpa_psk" => {
            let psk = match clean_opt(input.psk.as_deref()) {
                Some(p) => p,
                None => match existing.map(|n| &n.auth) {
                    Some(WifiAuth::WpaPsk { psk }) => psk.clone(),
                    _ => return Err("Wi-Fi passphrase is required".to_string()),
                },
            };
            Ok(WifiAuth::WpaPsk { psk })
        }
        "eap_tls" => build_eap_tls_auth(input, existing, slot_id, state_dir, staged),
        "eap_peap" => build_eap_peap_auth(input, existing, slot_id, state_dir, staged),
        other => Err(format!("Unsupported auth_type {other:?}")),
    }
}

fn build_eap_tls_auth(
    input: &NetworkInput,
    existing: Option<&SavedWifiNetwork>,
    slot_id: &str,
    state_dir: Option<&Path>,
    staged: &mut StagedCerts,
) -> Result<WifiAuth, String> {
    let prev = match existing.map(|n| &n.auth) {
        Some(WifiAuth::EapTls {
            identity,
            ca_cert_path,
            client_cert_path,
            private_key_path,
            key_passphrase,
            ..
        }) => Some((
            identity,
            ca_cert_path,
            client_cert_path,
            private_key_path,
            key_passphrase,
        )),
        _ => None,
    };
    let identity = clean_opt(input.identity.as_deref())
        .or_else(|| prev.map(|p| p.0.clone()))
        .ok_or_else(|| "802.1X TLS identity is required".to_string())?;
    let ca_cert_path = match staged.stage_optional(
        state_dir,
        slot_id,
        WifiCertKind::CaPem,
        input.ca_cert_raw.as_deref(),
        input.ca_cert_b64.as_deref(),
    )? {
        Some(p) => Some(p),
        None => prev.and_then(|p| p.1.clone()),
    };
    let uploaded_p12 = input.client_pkcs12_raw.is_some()
        || clean_opt(input.client_pkcs12_b64.as_deref()).is_some();
    let uploaded_private_key =
        input.private_key_raw.is_some() || clean_opt(input.private_key_b64.as_deref()).is_some();
    let (client_cert_path, private_key_path) = if uploaded_p12 {
        let p12 = staged
            .stage_optional(
                state_dir,
                slot_id,
                WifiCertKind::ClientPkcs12,
                input.client_pkcs12_raw.as_deref(),
                input.client_pkcs12_b64.as_deref(),
            )?
            .ok_or_else(|| "missing PKCS#12 payload".to_string())?;
        (p12, None)
    } else {
        let cli = match staged.stage_optional(
            state_dir,
            slot_id,
            WifiCertKind::ClientCertPem,
            input.client_cert_raw.as_deref(),
            input.client_cert_b64.as_deref(),
        )? {
            Some(p) => p,
            None => prev.map(|p| p.2.clone()).ok_or_else(|| {
                "802.1X TLS client certificate (.p12 or .pem) is required".to_string()
            })?,
        };
        let key = match staged.stage_optional(
            state_dir,
            slot_id,
            WifiCertKind::PrivateKeyPem,
            input.private_key_raw.as_deref(),
            input.private_key_b64.as_deref(),
        )? {
            Some(p) => Some(p),
            None => prev.and_then(|p| p.3.clone()),
        };
        (cli, key)
    };
    // When uploading a brand-new .p12 or PEM private key, a blank passphrase intentionally clears
    // any previous key_passphrase so users can rotate to unencrypted credentials.
    let key_passphrase = if uploaded_p12 || uploaded_private_key {
        clean_opt(input.key_passphrase.as_deref())
    } else {
        clean_opt(input.key_passphrase.as_deref()).or_else(|| prev.and_then(|p| p.4.clone()))
    };
    let domain_suffix_match = clean_opt(input.domain_suffix_match.as_deref());
    Ok(WifiAuth::EapTls {
        identity,
        ca_cert_path,
        client_cert_path,
        private_key_path,
        key_passphrase,
        domain_suffix_match,
    })
}

fn build_eap_peap_auth(
    input: &NetworkInput,
    existing: Option<&SavedWifiNetwork>,
    slot_id: &str,
    state_dir: Option<&Path>,
    staged: &mut StagedCerts,
) -> Result<WifiAuth, String> {
    let prev = match existing.map(|n| &n.auth) {
        Some(WifiAuth::EapPeap {
            identity,
            password,
            ca_cert_path,
            ..
        }) => Some((identity, password, ca_cert_path)),
        _ => None,
    };
    let identity = clean_opt(input.identity.as_deref())
        .or_else(|| prev.map(|p| p.0.clone()))
        .ok_or_else(|| "802.1X PEAP username is required".to_string())?;
    let password = clean_opt(input.password.as_deref())
        .or_else(|| prev.map(|p| p.1.clone()))
        .ok_or_else(|| "802.1X PEAP password is required".to_string())?;
    let ca_cert_path = match staged.stage_optional(
        state_dir,
        slot_id,
        WifiCertKind::CaPem,
        input.ca_cert_raw.as_deref(),
        input.ca_cert_b64.as_deref(),
    )? {
        Some(p) => Some(p),
        None => prev.and_then(|p| p.2.clone()),
    };
    let domain_suffix_match = clean_opt(input.domain_suffix_match.as_deref());
    Ok(WifiAuth::EapPeap {
        identity,
        password,
        ca_cert_path,
        domain_suffix_match,
    })
}
