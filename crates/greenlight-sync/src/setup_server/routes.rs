// SPDX-License-Identifier: GPL-3.0-or-later
//! Direct bookmarkable HTTP router for the parked Kodo Companion server.
//!
//! Enforces strict same-origin `Host`, `Origin`, and `Sec-Fetch-Site` validation plus
//! `Content-Type: application/json` on all mutating routes, with zero rotating tokens,
//! session cookies, or CSRF headers so iPhone bookmarks and reloads always work cleanly.

use super::ServerState;
use super::api::{
    handle_api_get_state, handle_api_logs_latest, handle_api_logs_relay_complete,
    handle_api_logs_relay_meta, handle_api_post_settings, handle_api_wifi_scan, send_json_error,
};
use super::api_networks::{handle_api_delete_network, handle_api_post_network};
use super::api_update::{handle_api_clear_boot_error, handle_api_post_update};
use super::http::{
    HttpRequestHead, ReadReqError, accepts_gzip, build_companion_csp, read_buffered_body,
    read_http_head, write_companion_html_response, write_response,
};
use super::payload::handle_legacy_save_post;
use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpStream};
use std::time::Instant;

const COMPANION_UI_HTML: &str = include_str!("companion_ui.html");

pub(super) fn handle_client(stream: &mut TcpStream, state: &ServerState, req_deadline: Instant) {
    let head = match read_http_head(stream, &state.cancel, &state.saved, req_deadline) {
        Ok(h) => h,
        Err(ReadReqError::Cancelled) => return,
        Err(ReadReqError::StorageFull) => {
            send_json_error(stream, 507, "Not enough free storage on car");
            return;
        }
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

    let is_api = head.path.starts_with("/api/") || head.path == "/save";
    let is_mutating = matches!(head.method.as_str(), "POST" | "DELETE" | "PUT" | "PATCH");
    if let Err(reason) = check_same_origin(&head, state.bind_addr, is_api || is_mutating) {
        if is_api {
            send_json_error(stream, 403, reason);
        } else {
            let _ = write_response(
                stream,
                403,
                "text/plain; charset=utf-8",
                &format!("{reason}\n"),
            );
        }
        return;
    }

    if head.method == "POST" && head.path == "/api/update" {
        handle_api_post_update(stream, head, state);
        return;
    }

    let req = match read_buffered_body(stream, head, &state.cancel, &state.saved, req_deadline) {
        Ok(r) => r,
        Err(ReadReqError::Cancelled) => return,
        Err(ReadReqError::StorageFull) => {
            send_json_error(stream, 507, "Not enough free storage on car");
            return;
        }
        Err(ReadReqError::HttpStatus(status)) => {
            if is_api {
                send_json_error(stream, status, "Request Rejected");
            } else {
                let _ = write_response(
                    stream,
                    status,
                    "text/plain; charset=utf-8",
                    "Request Rejected\n",
                );
            }
            return;
        }
    };

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") => {
            state.mark_client_connected();
            let csp = {
                let cfg = state.config.lock().unwrap_or_else(|e| e.into_inner());
                build_companion_csp(&cfg, state.upload_url_policy)
            };
            let _ = write_companion_html_response(
                stream,
                COMPANION_UI_HTML,
                &csp,
                accepts_gzip(&req.headers),
                &state.cancel,
                &state.saved,
            );
        }
        ("GET", "/api/state") => {
            state.mark_client_connected();
            handle_api_get_state(stream, state);
        }
        ("GET", "/api/wifi/scan") => {
            state.mark_client_connected();
            handle_api_wifi_scan(stream, state);
        }
        ("GET", "/api/logs/latest") => {
            state.mark_client_connected();
            handle_api_logs_latest(stream, state);
        }
        ("POST", "/api/networks") => {
            if !require_json_content_type(stream, &req.headers) {
                return;
            }
            state.mark_client_connected();
            handle_api_post_network(stream, &req, state);
        }
        ("POST", "/api/settings") => {
            if !require_json_content_type(stream, &req.headers) {
                return;
            }
            state.mark_client_connected();
            handle_api_post_settings(stream, &req, state);
        }
        ("POST", "/api/logs/relay-meta") => {
            if !require_json_content_type(stream, &req.headers) {
                return;
            }
            state.mark_client_connected();
            handle_api_logs_relay_meta(stream, state);
        }
        ("POST", "/api/logs/relay-complete") => {
            if !require_json_content_type(stream, &req.headers) {
                return;
            }
            state.mark_client_connected();
            handle_api_logs_relay_complete(stream, state);
        }
        ("POST", "/api/clear-boot-error") => {
            if !require_json_content_type(stream, &req.headers) {
                return;
            }
            state.mark_client_connected();
            handle_api_clear_boot_error(stream, state);
        }
        ("DELETE", p) if p.starts_with("/api/networks/") => {
            if !require_json_content_type(stream, &req.headers) {
                return;
            }
            state.mark_client_connected();
            let slot_id = &p["/api/networks/".len()..];
            handle_api_delete_network(stream, slot_id, state);
        }
        ("POST", "/save") => {
            if !require_json_content_type(stream, &req.headers) {
                return;
            }
            handle_legacy_save_post(stream, &req, state);
        }
        _ => {
            let _ = write_response(stream, 404, "text/plain; charset=utf-8", "Not Found\n");
        }
    }
}

fn require_json_content_type(stream: &mut TcpStream, headers: &BTreeMap<String, String>) -> bool {
    if has_json_content_type(headers) {
        return true;
    }
    send_json_error(stream, 415, "Content-Type must be application/json");
    false
}

fn has_json_content_type(headers: &BTreeMap<String, String>) -> bool {
    let Some(ct) = headers.get("content-type") else {
        return false;
    };
    let media_type = ct.split(';').next().unwrap_or("").trim();
    media_type.eq_ignore_ascii_case("application/json")
}

/// Enforce DNS-rebinding (`Host`) and cross-origin browser tab (`Origin` / `Sec-Fetch-Site`)
/// isolation without rotating cookies or tokens.
fn check_same_origin(
    req: &HttpRequestHead,
    bind_addr: SocketAddr,
    enforce_fetch_site: bool,
) -> Result<(), &'static str> {
    let Some(host_hdr) = req.headers.get("host") else {
        return Err("Forbidden: Host header required");
    };
    if !is_allowed_authority(host_hdr, bind_addr, false) {
        return Err("Forbidden: invalid Host header");
    }
    if let Some(origin_hdr) = req.headers.get("origin")
        && !is_allowed_origin(origin_hdr, bind_addr)
    {
        return Err("Forbidden: cross-origin request rejected");
    }
    if enforce_fetch_site && let Some(sfs) = req.headers.get("sec-fetch-site") {
        let v = sfs.trim();
        if !v.eq_ignore_ascii_case("same-origin") && !v.eq_ignore_ascii_case("none") {
            return Err("Forbidden: cross-site request rejected");
        }
    }
    Ok(())
}

fn is_allowed_origin(raw: &str, bind_addr: SocketAddr) -> bool {
    let trimmed = raw.trim();
    let Some(rest) = trimmed
        .as_bytes()
        .get(..7)
        .filter(|p| p.eq_ignore_ascii_case(b"http://"))
        .map(|_| &trimmed[7..])
    else {
        return false;
    };
    is_allowed_authority(rest, bind_addr, true)
}

fn is_allowed_authority(raw: &str, bind_addr: SocketAddr, strict_default_port: bool) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f)
        || trimmed.contains(['/', '?', '#', '@'])
    {
        return false;
    }
    let (host, port_opt) = if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((ip_part, after)) = rest.split_once(']') else {
            return false;
        };
        let port = if after.is_empty() {
            None
        } else if let Some(p_str) = after.strip_prefix(':') {
            let Ok(p) = p_str.parse::<u16>() else {
                return false;
            };
            Some(p)
        } else {
            return false;
        };
        (ip_part, port)
    } else if let Some((h, p_str)) = trimmed.rsplit_once(':') {
        if h.contains(':') {
            return false;
        }
        let Ok(p) = p_str.parse::<u16>() else {
            return false;
        };
        (h, Some(p))
    } else {
        (trimmed, None)
    };

    if strict_default_port {
        if port_opt.unwrap_or(80) != bind_addr.port() {
            return false;
        }
    } else if let Some(p) = port_opt
        && p != bind_addr.port()
    {
        return false;
    }

    let bound_ip = bind_addr.ip().to_string();
    host.eq_ignore_ascii_case(&bound_ip)
        || host.eq_ignore_ascii_case("192.168.100.1")
        || host.eq_ignore_ascii_case("127.0.0.1")
        || host.eq_ignore_ascii_case("localhost")
        || host.eq_ignore_ascii_case("greenlight.local")
        || host.eq_ignore_ascii_case("greenlight.local.")
}
