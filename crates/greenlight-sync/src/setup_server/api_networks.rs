// SPDX-License-Identifier: GPL-3.0-or-later
//! Network slot mutation handlers (`POST /api/networks`, `DELETE /api/networks/<id>`) accepting
//! strict JSON payloads for 2.4 GHz WPA2-PSK passphrase networks.

use super::ServerState;
use super::api::{
    CompanionEvent, clean_opt, refresh_non_companion_fields_from_disk, send_json_error,
    send_state_json,
};
use super::http::HttpRequest;
use crate::config::{
    ConfigError, DevSyncConfig, MAX_SAVED_WIFI_NETWORKS, SavedWifiNetwork, WifiAuth,
    WifiConnectMode, validate_slot_id, validate_ssid_utf8,
};
use crate::crypto::zeroize_string;
use serde::Deserialize;
use std::net::TcpStream;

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
}

impl Drop for NetworkInput {
    fn drop(&mut self) {
        if let Some(ref mut s) = self.psk {
            zeroize_string(s);
        }
    }
}

pub(super) fn handle_api_post_network(
    stream: &mut TcpStream,
    req: &HttpRequest,
    state: &ServerState,
) {
    let input: NetworkInput = match serde_json::from_slice(&req.body) {
        Ok(inp) => inp,
        Err(_) => {
            send_json_error(stream, 400, "Invalid network JSON payload");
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

    let auth = match build_wifi_auth(&input, existing.as_ref()) {
        Ok(a) => a,
        Err(msg) => {
            send_json_error(stream, 400, &msg);
            return;
        }
    };

    let net = SavedWifiNetwork {
        id: slot_id,
        ssid: input.ssid.clone(),
        mode: input.mode,
        auth,
    };
    refresh_non_companion_fields_from_disk(state.state_dir.as_deref(), &mut next_cfg);
    if let Err(e) = next_cfg.upsert_network(net) {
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

pub(super) fn handle_api_delete_network(
    stream: &mut TcpStream,
    slot_id: &str,
    state: &ServerState,
) {
    if let Err(e) = validate_slot_id(slot_id) {
        send_json_error(stream, 400, &e.to_string());
        return;
    }

    let mut guard = state.config.lock().unwrap_or_else(|e| e.into_inner());
    let mut next_cfg = guard.clone();
    refresh_non_companion_fields_from_disk(state.state_dir.as_deref(), &mut next_cfg);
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
    send_state_json(stream, &next_cfg, state);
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
) -> Result<WifiAuth, String> {
    match input.auth_type.as_str() {
        "" | "wpa_psk" => {
            let psk = match clean_opt(input.psk.as_deref()) {
                Some(p) => p,
                None => match existing.map(|n| &n.auth) {
                    Some(WifiAuth::WpaPsk { psk }) => psk.clone(),
                    None => return Err("Wi-Fi passphrase is required".to_string()),
                },
            };
            Ok(WifiAuth::WpaPsk { psk })
        }
        other => Err(format!(
            "Unsupported auth_type {other:?}; only 2.4 GHz WPA2-PSK is supported"
        )),
    }
}
