// SPDX-License-Identifier: GPL-3.0-or-later
//! JSON request payload parsing, secret zeroization, and config merging for legacy `POST /save`.

use super::ServerState;
use super::http::{json_quote, respond_text};
use crate::config::{ConfigError, DevSyncConfig};
use crate::crypto::zeroize_string;
use serde::Deserialize;
use std::sync::atomic::Ordering;
use tiny_http::Request;

#[derive(Default, Deserialize)]
pub(super) struct SavePayload {
    #[serde(default)]
    pub(super) developer_mode_enabled: Option<bool>,
    #[serde(default)]
    pub(super) auto_upload_on_park: Option<bool>,
    #[serde(default)]
    pub(super) wifi_ssid: Option<String>,
    #[serde(default)]
    pub(super) wifi_psk: Option<String>,
    #[serde(default)]
    pub(super) upload_url: Option<String>,
    #[serde(default)]
    pub(super) upload_bearer_token: Option<String>,
}

impl Drop for SavePayload {
    fn drop(&mut self) {
        if let Some(ref mut s) = self.wifi_psk {
            zeroize_string(s);
        }
        if let Some(ref mut s) = self.upload_bearer_token {
            zeroize_string(s);
        }
    }
}

pub(super) fn build_config_from_payload(p: &SavePayload, initial: &DevSyncConfig) -> DevSyncConfig {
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
    DevSyncConfig {
        developer_mode_enabled: p
            .developer_mode_enabled
            .unwrap_or(initial.developer_mode_enabled),
        auto_upload_on_park: p.auto_upload_on_park.unwrap_or(initial.auto_upload_on_park),
        auto_download_updates: initial.auto_download_updates,
        share_diagnostics: initial.share_diagnostics,
        upload_privacy_mode: initial.upload_privacy_mode,
        device_id: initial.device_id.clone(),
        saved_networks: initial.saved_networks.clone(),
        wifi_ssid,
        wifi_psk,
        upload_url,
        upload_bearer_token,
    }
}

pub(super) fn format_safe_validation_error(err: &ConfigError) -> String {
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

fn clean_opt(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// Backward-compatible handler for single-shot JSON `POST /save` setup submissions.
pub(super) fn handle_legacy_save_post(req: Request, body: &[u8], state: &ServerState) {
    let payload: SavePayload = match serde_json::from_slice(body) {
        Ok(p) => p,
        Err(_) => {
            respond_text(
                req,
                400,
                "application/json; charset=utf-8",
                "{\"ok\":false,\"error\":\"Invalid JSON payload\"}\n",
            );
            return;
        }
    };

    let initial = state
        .config
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let cfg = build_config_from_payload(&payload, &initial);
    if let Err(err) = cfg.validate() {
        let msg = format_safe_validation_error(&err);
        let err_body = format!("{{\"ok\":false,\"error\":{}}}\n", json_quote(&msg));
        respond_text(req, 400, "application/json; charset=utf-8", &err_body);
        return;
    }

    let tx_opt = state.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(tx) = tx_opt else {
        respond_text(
            req,
            409,
            "application/json; charset=utf-8",
            "{\"ok\":false,\"error\":\"Configuration already saved\"}\n",
        );
        return;
    };
    *state.config.lock().unwrap_or_else(|e| e.into_inner()) = cfg.clone();
    let _ = tx.send(cfg);
    state.saved.store(true, Ordering::Release);
    respond_text(
        req,
        200,
        "application/json; charset=utf-8",
        "{\"ok\":true,\"message\":\"Configuration saved\"}\n",
    );
    state.unblock_server();
}
