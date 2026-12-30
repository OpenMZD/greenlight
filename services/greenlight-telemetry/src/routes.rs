// SPDX-License-Identifier: GPL-3.0-or-later
//! HTTP v1 endpoints for Greenlight telemetry bundle ingestion and authenticated retrieval.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use http_body_util::BodyExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::auth::{RateLimiter, extract_client_ip, verify_bearer_token};
use crate::config::Config;
use crate::storage::{Storage, StorageError};
use crate::validate::{
    GzipCheckError, is_valid_bundle_file, is_valid_day, is_valid_upload_filename, is_valid_uuid_v4,
    sanitize_version, validate_gzip_and_scan_summary,
};

const DEFAULT_LIST_LIMIT: usize = 100;
const MAX_LIST_LIMIT: usize = 500;

/// Shared application state injected into every HTTP handler.
pub struct AppState {
    pub config: Config,
    pub storage: Storage,
    pub rate_limiter: RateLimiter,
}

/// Construct the full Axum v1 router.
pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/upload", post(upload_bundle))
        .route("/v1/upload/{filename}", put(upload_bundle_named))
        .route(
            "/v1/upload/{device_id}/{filename}",
            put(upload_bundle_device_named),
        )
        .route("/v1/bundles", get(list_bundles))
        .route("/v1/bundles/{day}/{device_id}/{file}", get(get_bundle_file))
        .with_state(state)
}

#[derive(Serialize)]
struct HealthResponse {
    ok: bool,
}

#[derive(Serialize)]
struct UploadResponse {
    ok: bool,
    id: String,
    day: String,
    bytes: u64,
}

#[derive(Serialize)]
struct ErrorResponse {
    ok: bool,
    error: &'static str,
}

fn json_error(status: StatusCode, error: &'static str) -> Response {
    (status, Json(ErrorResponse { ok: false, error })).into_response()
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, Json(HealthResponse { ok: true }))
}

async fn upload_bundle_device_named(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((device_id, filename)): Path<(String, String)>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    handle_upload(state, peer, headers, body, Some(device_id), Some(filename)).await
}

async fn upload_bundle_named(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(filename): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    handle_upload(state, peer, headers, body, None, Some(filename)).await
}

async fn upload_bundle(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    handle_upload(state, peer, headers, body, None, None).await
}

async fn handle_upload(
    state: Arc<AppState>,
    peer: SocketAddr,
    headers: HeaderMap,
    body: Body,
    path_device_id: Option<String>,
    path_filename: Option<String>,
) -> Response {
    let client_ip = extract_client_ip(&headers, peer.ip());

    // 1. Optional ingest Bearer token (constant-time + per-IP failure throttling).
    if let Some(ref ingest_tok) = state.config.ingest_token {
        if state.rate_limiter.is_auth_limited(client_ip) {
            return json_error(StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded");
        }
        if !verify_bearer_token(&headers, ingest_tok) {
            state.rate_limiter.record_auth_failure(client_ip);
            return json_error(StatusCode::UNAUTHORIZED, "unauthorized");
        }
    }

    // 2. Validate optional upload filename segment and strict lowercase UUIDv4 device_id
    //    (from X-Greenlight-Device-Id header or PUT /v1/upload/{device_id}/{filename} path).
    if let Some(ref fname) = path_filename
        && !is_valid_upload_filename(fname)
    {
        state.rate_limiter.record_bad_upload(client_ip);
        return json_error(StatusCode::BAD_REQUEST, "invalid upload filename");
    }
    let header_dev = headers
        .get("x-greenlight-device-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim);
    let device_id = match (header_dev, path_device_id.as_deref()) {
        (Some(h), Some(p)) if is_valid_uuid_v4(h) && h == p => h.to_string(),
        (Some(h), None) if is_valid_uuid_v4(h) => h.to_string(),
        (None, Some(p)) if is_valid_uuid_v4(p) => p.to_string(),
        _ => {
            state.rate_limiter.record_bad_upload(client_ip);
            return json_error(StatusCode::BAD_REQUEST, "invalid device_id");
        }
    };

    // 3. Pre-body read-only rate-limit check so throttled clients cannot force body reads.
    if state.rate_limiter.is_upload_limited(client_ip, &device_id) {
        return json_error(StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded");
    }

    // 4. Reject declared oversized Content-Length before streaming any bytes.
    if let Some(cl) = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        && cl > state.config.max_upload_bytes as u64
    {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "payload too large");
    }

    // 5. Stream body with hard MAX_UPLOAD_BYTES cap (never buffers unbounded).
    let payload = match read_body_capped(body, state.config.max_upload_bytes).await {
        Ok(bytes) => bytes,
        Err(BodyReadError::TooLarge) => {
            return json_error(StatusCode::PAYLOAD_TOO_LARGE, "payload too large");
        }
        Err(BodyReadError::Transport) => {
            return json_error(StatusCode::BAD_REQUEST, "failed to read request body");
        }
    };

    // 6. Verify GZIP magic (415) and bounded gunzip integrity + optional summary.json (400)
    // off the async reactor thread so 4 MiB decompressions never stall `/healthz`.
    let (payload, summary_res) = match tokio::task::spawn_blocking(move || {
        let res = validate_gzip_and_scan_summary(&payload);
        (payload, res)
    })
    .await
    {
        Ok(pair) => pair,
        Err(_) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, "validation worker error"),
    };
    let summary = match summary_res {
        Ok(s) => s,
        Err(GzipCheckError::NotGzip) => {
            state.rate_limiter.record_bad_upload(client_ip);
            return json_error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "expected gzip payload");
        }
        Err(GzipCheckError::CorruptGzip(_)) => {
            state.rate_limiter.record_bad_upload(client_ip);
            return json_error(StatusCode::BAD_REQUEST, "corrupt gzip payload");
        }
    };

    // 7. Atomically enforce and charge upload rate limit.
    if !state
        .rate_limiter
        .check_and_record_upload(client_ip, &device_id)
    {
        return json_error(StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded");
    }

    let version = sanitize_version(
        headers
            .get("x-greenlight-version")
            .and_then(|v| v.to_str().ok()),
    );
    let digest = Sha256::digest(&payload);
    let sha256_hex = hex_lower(&digest);
    let ts = now_unix_secs();

    match state
        .storage
        .commit_bundle(&device_id, ts, &sha256_hex, version, summary, &payload)
        .await
    {
        Ok(stored) => {
            let mut resp = (
                StatusCode::CREATED,
                Json(UploadResponse {
                    ok: true,
                    id: stored.id,
                    day: stored.day,
                    bytes: stored.bytes,
                }),
            )
                .into_response();
            if let Ok(etag) = HeaderValue::from_str(&format!("\"{sha256_hex}\"")) {
                resp.headers_mut().insert(header::ETAG, etag);
            }
            resp
        }
        Err(StorageError::ExceedsQuota) => json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "bundle exceeds storage quota",
        ),
        Err(err) => {
            eprintln!("greenlight-telemetry: storage commit error: {err}");
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "storage error")
        }
    }
}

#[derive(Deserialize)]
struct ListBundlesQuery {
    since: Option<u64>,
    device_id: Option<String>,
    limit: Option<usize>,
}

fn check_read_auth(
    state: &AppState,
    headers: &HeaderMap,
    peer: SocketAddr,
) -> Result<(), Response> {
    let Some(ref read_tok) = state.config.read_token else {
        // Fail closed with 404 when READ_TOKEN is unset.
        return Err(json_error(StatusCode::NOT_FOUND, "not found"));
    };
    let client_ip = extract_client_ip(headers, peer.ip());
    if state.rate_limiter.is_auth_limited(client_ip) {
        return Err(json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate limit exceeded",
        ));
    }
    if !verify_bearer_token(headers, read_tok) {
        state.rate_limiter.record_auth_failure(client_ip);
        return Err(json_error(StatusCode::UNAUTHORIZED, "unauthorized"));
    }
    Ok(())
}

async fn list_bundles(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<ListBundlesQuery>,
) -> Response {
    if let Err(resp) = check_read_auth(&state, &headers, peer) {
        return resp;
    }
    if let Some(ref dev) = query.device_id
        && !is_valid_uuid_v4(dev)
    {
        return json_error(StatusCode::BAD_REQUEST, "invalid device_id");
    }
    let limit = match query.limit {
        None => DEFAULT_LIST_LIMIT,
        Some(n) if (1..=MAX_LIST_LIMIT).contains(&n) => n,
        Some(_) => return json_error(StatusCode::BAD_REQUEST, "limit must be 1..=500"),
    };

    match state
        .storage
        .list_bundles(query.since, query.device_id.as_deref(), limit)
        .await
    {
        Ok(entries) => (StatusCode::OK, Json(entries)).into_response(),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "storage error"),
    }
}

async fn get_bundle_file(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path((day, device_id, file)): Path<(String, String, String)>,
) -> Response {
    if let Err(resp) = check_read_auth(&state, &headers, peer) {
        return resp;
    }
    if !is_valid_day(&day) || !is_valid_uuid_v4(&device_id) || !is_valid_bundle_file(&file) {
        return json_error(StatusCode::BAD_REQUEST, "invalid bundle path");
    }
    // Cap file reads to max_upload_bytes (plus small overhead for meta.json).
    let read_cap = state.config.max_upload_bytes.max(64 * 1024);
    match state
        .storage
        .read_bundle_file(&day, &device_id, &file, read_cap)
        .await
    {
        Ok((bytes, content_type)) => {
            let mut resp = Response::new(Body::from(bytes));
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            resp
        }
        Err(StorageError::NotFound) => json_error(StatusCode::NOT_FOUND, "not found"),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "storage error"),
    }
}

enum BodyReadError {
    TooLarge,
    Transport,
}

async fn read_body_capped(mut body: Body, max_bytes: usize) -> Result<Vec<u8>, BodyReadError> {
    let mut out = Vec::new();
    while let Some(frame_res) = body.frame().await {
        let frame = frame_res.map_err(|_| BodyReadError::Transport)?;
        if let Ok(chunk) = frame.into_data() {
            if out.len().saturating_add(chunk.len()) > max_bytes {
                return Err(BodyReadError::TooLarge);
            }
            out.extend_from_slice(&chunk);
        }
    }
    Ok(out)
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
