// SPDX-License-Identifier: GPL-3.0-or-later
//! Direct bookmarkable HTTP router for the parked Kodo Companion server.
//!
//! Enforces strict same-origin `Host`, `Origin`, and `Sec-Fetch-Site` validation plus
//! `Content-Type: application/json` on all mutating routes, with zero rotating tokens,
//! session cookies, or CSRF headers so iPhone bookmarks and reloads always work cleanly.

use super::ServerState;
use super::api::{
    handle_api_get_state, handle_api_logs_latest, handle_api_post_settings, handle_api_upload_now,
    handle_api_wifi_scan, send_json_error,
};
use super::api_networks::{handle_api_delete_network, handle_api_post_network};
use super::api_update::{handle_api_clear_boot_error, handle_api_post_update};
use super::http::{
    MAX_HTTP_HEADER_BYTES, ReadReqError, accepts_gzip, header_bytes_total, header_count,
    header_value, read_buffered_body, respond_companion_html, respond_text,
};
use super::payload::handle_legacy_save_post;
use std::net::SocketAddr;
use std::time::Instant;
use tiny_http::{Header, Method, Request};

const COMPANION_UI_HTML: &str = include_str!("companion_ui.html");

pub(super) fn handle_request(mut req: Request, state: &ServerState, req_deadline: Instant) {
    if let Err(status) = validate_request_hygiene(&req) {
        respond_text(
            req,
            status,
            "text/plain; charset=utf-8",
            "Request Rejected\n",
        );
        return;
    }

    let path = req
        .url()
        .split_once('?')
        .map_or(req.url(), |(p, _)| p)
        .to_string();
    let is_api = path.starts_with("/api/") || path == "/save";
    let is_mutating = matches!(
        req.method(),
        Method::Post | Method::Delete | Method::Put | Method::Patch
    );
    if let Err(reason) = check_same_origin(req.headers(), state.bind_addr, is_api || is_mutating) {
        if is_api {
            send_json_error(req, 403, reason);
        } else {
            respond_text(
                req,
                403,
                "text/plain; charset=utf-8",
                &format!("{reason}\n"),
            );
        }
        return;
    }

    if *req.method() == Method::Post && path == "/api/update" {
        handle_api_post_update(req, state);
        return;
    }

    let body = match read_buffered_body(&mut req, &state.cancel, &state.saved, req_deadline) {
        Ok(b) => b,
        Err(ReadReqError::Cancelled) => {
            respond_text(
                req,
                503,
                "text/plain; charset=utf-8",
                "Service Unavailable\n",
            );
            return;
        }
        Err(ReadReqError::StorageFull) => {
            send_json_error(req, 507, "Not enough free storage on car");
            return;
        }
        Err(ReadReqError::HttpStatus(status)) => {
            if is_api {
                send_json_error(req, status, "Request Rejected");
            } else {
                respond_text(
                    req,
                    status,
                    "text/plain; charset=utf-8",
                    "Request Rejected\n",
                );
            }
            return;
        }
    };

    dispatch_route(req, &path, &body.0, state);
}

fn dispatch_route(req: Request, path: &str, body: &[u8], state: &ServerState) {
    match (req.method().clone(), path) {
        (Method::Get, "/") => {
            state.mark_client_connected();
            let use_gzip = accepts_gzip(req.headers());
            respond_companion_html(req, COMPANION_UI_HTML, use_gzip);
        }
        (Method::Get, "/api/state") => {
            state.mark_client_connected();
            handle_api_get_state(req, state);
        }
        (Method::Get, "/api/wifi/scan") => {
            state.mark_client_connected();
            handle_api_wifi_scan(req, state);
        }
        (Method::Get, "/api/logs/latest") => {
            state.mark_client_connected();
            handle_api_logs_latest(req, state);
        }
        (Method::Post, "/api/networks") => {
            if !has_json_content_type(req.headers()) {
                send_json_error(req, 415, "Content-Type must be application/json");
                return;
            }
            state.mark_client_connected();
            handle_api_post_network(req, body, state);
        }
        (Method::Post, "/api/settings") => {
            if !has_json_content_type(req.headers()) {
                send_json_error(req, 415, "Content-Type must be application/json");
                return;
            }
            state.mark_client_connected();
            handle_api_post_settings(req, body, state);
        }
        (Method::Post, "/api/upload-now") => {
            if !has_json_content_type(req.headers()) {
                send_json_error(req, 415, "Content-Type must be application/json");
                return;
            }
            state.mark_client_connected();
            handle_api_upload_now(req, state);
        }
        (Method::Post, "/api/clear-boot-error") => {
            if !has_json_content_type(req.headers()) {
                send_json_error(req, 415, "Content-Type must be application/json");
                return;
            }
            state.mark_client_connected();
            handle_api_clear_boot_error(req, state);
        }
        (Method::Delete, p) if p.starts_with("/api/networks/") => {
            if !has_json_content_type(req.headers()) {
                send_json_error(req, 415, "Content-Type must be application/json");
                return;
            }
            state.mark_client_connected();
            let slot_id = &p["/api/networks/".len()..];
            handle_api_delete_network(req, slot_id, state);
        }
        (Method::Post, "/save") => {
            if !has_json_content_type(req.headers()) {
                send_json_error(req, 415, "Content-Type must be application/json");
                return;
            }
            handle_legacy_save_post(req, body, state);
        }
        _ => {
            respond_text(req, 404, "text/plain; charset=utf-8", "Not Found\n");
        }
    }
}

fn validate_request_hygiene(req: &Request) -> Result<(), u16> {
    if header_bytes_total(req) > MAX_HTTP_HEADER_BYTES {
        return Err(431);
    }
    let headers = req.headers();
    if header_count(headers, "Transfer-Encoding") > 0 {
        return Err(501);
    }
    for singleton in [
        "Host",
        "Origin",
        "Sec-Fetch-Site",
        "Content-Type",
        "Content-Length",
    ] {
        if header_count(headers, singleton) > 1 {
            return Err(400);
        }
    }
    let url = req.url();
    if !url.starts_with('/') || url.bytes().any(|b| !(0x21..=0x7e).contains(&b)) {
        return Err(400);
    }
    Ok(())
}

fn has_json_content_type(headers: &[Header]) -> bool {
    let Some(ct) = header_value(headers, "Content-Type") else {
        return false;
    };
    let media_type = ct.split(';').next().unwrap_or("").trim();
    media_type.eq_ignore_ascii_case("application/json")
}

/// Enforce DNS-rebinding (`Host`) and cross-origin browser tab (`Origin` / `Sec-Fetch-Site`)
/// isolation without rotating cookies or tokens.
fn check_same_origin(
    headers: &[Header],
    bind_addr: SocketAddr,
    enforce_fetch_site: bool,
) -> Result<(), &'static str> {
    let Some(host_hdr) = header_value(headers, "Host") else {
        return Err("Forbidden: Host header required");
    };
    if !is_allowed_authority(host_hdr, bind_addr, false) {
        return Err("Forbidden: invalid Host header");
    }
    if let Some(origin_hdr) = header_value(headers, "Origin")
        && !is_allowed_origin(origin_hdr, bind_addr)
    {
        return Err("Forbidden: cross-origin request rejected");
    }
    if enforce_fetch_site && let Some(sfs) = header_value(headers, "Sec-Fetch-Site") {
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
