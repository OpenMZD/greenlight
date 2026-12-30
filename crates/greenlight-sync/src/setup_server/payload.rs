// SPDX-License-Identifier: GPL-3.0-or-later
//! Request payload parsing, secret zeroization, and config merging for `POST /save`.

use super::ServerState;
use super::http::{
    HttpRequest, json_quote, parse_form_urlencoded, render_saved_html, render_setup_html,
    write_response,
};
use crate::config::{ConfigError, DevSyncConfig};
use crate::crypto::{ct_eq_bytes, zeroize_string};
use serde::Deserialize;
use std::net::TcpStream;
use std::sync::atomic::Ordering;

#[derive(Default, Deserialize)]
pub(super) struct SavePayload {
    #[serde(default)]
    pub(super) token: Option<String>,
    #[serde(default)]
    pub(super) pin: Option<String>,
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
    #[serde(default)]
    pub(super) ssh_authorized_keys: Option<String>,
    #[serde(default)]
    pub(super) ssh_trusted_user_ca_keys: Option<String>,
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

pub(super) fn parse_save_payload(body: &[u8], is_json: bool) -> Result<SavePayload, String> {
    if is_json {
        serde_json::from_slice(body).map_err(|_| "Invalid JSON payload\n".to_string())
    } else {
        let text = std::str::from_utf8(body)
            .map_err(|_| "Request body must be valid UTF-8\n".to_string())?;
        let map = parse_form_urlencoded(text)
            .map_err(|_| "Malformed percent-encoding in form payload\n".to_string())?;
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
    let ssh_authorized_keys = split_nonempty_lines(p.ssh_authorized_keys.as_deref());
    let ssh_trusted_user_ca_keys = split_nonempty_lines(p.ssh_trusted_user_ca_keys.as_deref());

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
        ssh_authorized_keys,
        ssh_trusted_user_ca_keys,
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

/// Backward-compatible handler for legacy single-shot `POST /save` setup submissions.
pub(super) fn handle_legacy_save_post(
    stream: &mut TcpStream,
    req: &HttpRequest,
    state: &ServerState,
) {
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
    if let Err(code) = state.verify_token_with_lockout(provided_tok) {
        let _ = write_response(
            stream,
            code,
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
            let code = state.record_failed_auth_attempt();
            let _ = write_response(
                stream,
                code,
                "text/plain; charset=utf-8",
                "Forbidden: invalid setup PIN\n",
            );
            return;
        }
    }

    let initial = state
        .config
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let cfg = build_config_from_payload(&payload, &initial);
    if let Err(err) = cfg.validate() {
        let msg = format_safe_validation_error(&err);
        if is_json {
            let body = format!("{{\"ok\":false,\"error\":{}}}\n", json_quote(&msg));
            let _ = write_response(stream, 400, "application/json; charset=utf-8", &body);
        } else {
            let page = render_setup_html(&initial, &state.token, state.require_pin, Some(&msg));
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
    *state.config.lock().unwrap_or_else(|e| e.into_inner()) = cfg.clone();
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
