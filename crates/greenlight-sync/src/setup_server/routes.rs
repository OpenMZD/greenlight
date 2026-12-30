// SPDX-License-Identifier: GPL-3.0-or-later
//! HTTP request router for the parked Kodo Companion server (short path-token exchange,
//! session cookie + CSRF enforcement, quiet Kodo UI delivery, and legacy fallback routes).

use super::ServerState;
use super::api::{
    CompanionEvent, handle_api_get_state, handle_api_logs_latest, handle_api_post_settings,
    handle_api_upload_now, handle_api_wifi_scan,
};
use super::api_networks::{handle_api_delete_network, handle_api_post_network};
use super::http::{
    HttpRequest, ReadReqError, accepts_gzip, json_quote, parse_form_urlencoded, read_http_request,
    render_setup_html, write_companion_html_response, write_redirect_with_cookie, write_response,
};
use super::payload::handle_legacy_save_post;
use std::net::TcpStream;
use std::time::Instant;

const COMPANION_UI_HTML: &str = include_str!("companion_ui.html");

pub(super) fn handle_client(stream: &mut TcpStream, state: &ServerState, req_deadline: Instant) {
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
        ("GET", "/") => handle_get_root(stream, &req, state),
        ("POST", "/save") => handle_legacy_save_post(stream, &req, state),
        ("GET", "/api/state") => match state.authenticate_cookie(&req) {
            Some(csrf) => handle_api_get_state(stream, state, &csrf),
            None => reject_auth(stream, 403, "Forbidden: session required"),
        },
        ("GET", "/api/wifi/scan") => match state.authenticate_cookie(&req) {
            Some(_) => handle_api_wifi_scan(stream, state),
            None => reject_auth(stream, 403, "Forbidden: session required"),
        },
        ("GET", "/api/logs/latest") => match state.authenticate_cookie(&req) {
            Some(_) => handle_api_logs_latest(stream, state),
            None => reject_auth(stream, 403, "Forbidden: session required"),
        },
        ("POST", "/api/networks") => match state.authenticate_csrf(&req) {
            Some(csrf) => handle_api_post_network(stream, &req, state, &csrf),
            None => reject_auth(stream, 403, "Forbidden: invalid session or CSRF token"),
        },
        ("POST", "/api/settings") => match state.authenticate_csrf(&req) {
            Some(csrf) => handle_api_post_settings(stream, &req, state, &csrf),
            None => reject_auth(stream, 403, "Forbidden: invalid session or CSRF token"),
        },
        ("POST", "/api/upload-now") => match state.authenticate_csrf(&req) {
            Some(_) => handle_api_upload_now(stream, state),
            None => reject_auth(stream, 403, "Forbidden: invalid session or CSRF token"),
        },
        ("DELETE", p) if p.starts_with("/api/networks/") => {
            let slot_id = &p["/api/networks/".len()..];
            match state.authenticate_csrf(&req) {
                Some(csrf) => handle_api_delete_network(stream, slot_id, state, &csrf),
                None => reject_auth(stream, 403, "Forbidden: invalid session or CSRF token"),
            }
        }
        ("GET", p) if is_single_segment_token_path(p) => {
            handle_path_token_exchange(stream, &p[1..], state);
        }
        _ => {
            let _ = write_response(stream, 404, "text/plain; charset=utf-8", "Not Found\n");
        }
    }
}

fn is_single_segment_token_path(path: &str) -> bool {
    let seg = path.strip_prefix('/').unwrap_or("");
    // Ignore dotted browser auto-probes (favicon.ico, apple-touch-icon*.png, robots.txt)
    // so iOS Safari never burns failed-token lockout attempts on asset probes.
    !seg.is_empty() && !seg.contains('/') && !seg.contains('.') && seg != "save" && seg != "api"
}

fn handle_path_token_exchange(stream: &mut TcpStream, candidate: &str, state: &ServerState) {
    let normalized = candidate.to_ascii_uppercase();
    if let Err(code) = state.verify_token_with_lockout(&normalized) {
        let msg = if code == 429 {
            "Too many failed attempts; restart Wi-Fi setup on dash\n"
        } else {
            "Forbidden: invalid setup token\n"
        };
        let _ = write_response(stream, code, "text/plain; charset=utf-8", msg);
        return;
    }
    let Ok(session_id) = state.issue_session() else {
        let _ = write_response(
            stream,
            500,
            "text/plain; charset=utf-8",
            "Session initialization error\n",
        );
        return;
    };
    state.emit_event(CompanionEvent::ClientConnected);
    let _ = write_redirect_with_cookie(stream, "/", &session_id);
}

fn handle_get_root(stream: &mut TcpStream, req: &HttpRequest, state: &ServerState) {
    if state.authenticate_cookie(req).is_some() {
        let _ =
            write_companion_html_response(stream, COMPANION_UI_HTML, accepts_gzip(&req.headers));
        return;
    }

    let Ok(q) = parse_form_urlencoded(&req.query) else {
        let _ = write_response(stream, 400, "text/plain; charset=utf-8", "Bad Query\n");
        return;
    };
    let provided = q
        .get("token")
        .map(String::as_str)
        .or_else(|| req.headers.get("x-setup-token").map(String::as_str))
        .unwrap_or("");
    if provided.is_empty() {
        let _ = write_response(
            stream,
            403,
            "text/plain; charset=utf-8",
            "Forbidden: scan the QR code on the dash\n",
        );
        return;
    }
    if let Err(code) = state.verify_token_with_lockout(provided) {
        let _ = write_response(
            stream,
            code,
            "text/plain; charset=utf-8",
            "Forbidden: invalid setup token\n",
        );
        return;
    }
    let snapshot = state
        .config
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let page = render_setup_html(&snapshot, &state.token, state.require_pin, None);
    let _ = write_response(stream, 200, "text/html; charset=utf-8", &page);
}

fn reject_auth(stream: &mut TcpStream, status: u16, msg: &str) {
    let body = format!("{{\"error\":{}}}\n", json_quote(msg));
    let _ = write_response(stream, status, "application/json; charset=utf-8", &body);
}
