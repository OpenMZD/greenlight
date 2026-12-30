// SPDX-License-Identifier: GPL-3.0-or-later
//! Streaming, bounded upload handlers for POST/PUT telemetry bundle ingestion.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{AppState, json_error};
use crate::auth::{extract_client_ip, verify_bearer_token};
use crate::storage::StorageError;
use crate::validate::{
    GzipCheckError, is_valid_upload_filename, is_valid_uuid_v4, sanitize_version,
    validate_gzip_and_scan_summary,
};

/// Maximum concurrent in-flight uploads so peak RAM stays <= ~16 MiB on a 128 MiB container.
pub const MAX_CONCURRENT_UPLOADS: usize = 4;

#[derive(Serialize)]
struct UploadResponse {
    ok: bool,
    id: String,
    day: String,
    bytes: u64,
}

struct ValidatedUploadMeta {
    client_ip: IpAddr,
    device_id: String,
    declared_len: Option<usize>,
}

enum BodyReadError {
    TooLarge,
    Timeout,
    Transport,
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(super) async fn upload_bundle_device_named(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((device_id, filename)): Path<(String, String)>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    handle_upload(state, peer, headers, body, Some(device_id), Some(filename)).await
}

pub(super) async fn upload_bundle_named(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(filename): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    handle_upload(state, peer, headers, body, None, Some(filename)).await
}

pub(super) async fn upload_bundle(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    handle_upload(state, peer, headers, body, None, None).await
}

fn validate_upload_headers(
    state: &AppState,
    peer: SocketAddr,
    headers: &HeaderMap,
    path_device_id: Option<&str>,
    path_filename: Option<&str>,
) -> Result<ValidatedUploadMeta, Response> {
    let client_ip = extract_client_ip(headers, peer.ip());

    // 1. Optional ingest Bearer token (constant-time + per-IP failure throttling).
    if let Some(ref ingest_tok) = state.config.ingest_token {
        if state.rate_limiter.is_auth_limited(client_ip) {
            return Err(json_error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate limit exceeded",
            ));
        }
        if !verify_bearer_token(headers, ingest_tok) {
            state.rate_limiter.record_auth_failure(client_ip);
            return Err(json_error(StatusCode::UNAUTHORIZED, "unauthorized"));
        }
    }

    // 2. Validate optional upload filename segment and strict lowercase UUIDv4 device_id
    //    (from X-Greenlight-Device-Id header or PUT /v1/upload/{device_id}/{filename} path).
    if let Some(fname) = path_filename
        && !is_valid_upload_filename(fname)
    {
        state.rate_limiter.record_bad_upload(client_ip);
        return Err(json_error(
            StatusCode::BAD_REQUEST,
            "invalid upload filename",
        ));
    }
    let header_dev = headers
        .get("x-greenlight-device-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim);
    let device_id = match (header_dev, path_device_id) {
        (Some(h), Some(p)) if is_valid_uuid_v4(h) && h == p => h.to_string(),
        (Some(h), None) if is_valid_uuid_v4(h) => h.to_string(),
        (None, Some(p)) if is_valid_uuid_v4(p) => p.to_string(),
        _ => {
            state.rate_limiter.record_bad_upload(client_ip);
            return Err(json_error(StatusCode::BAD_REQUEST, "invalid device_id"));
        }
    };

    // 3. Pre-body read-only rate-limit check so throttled clients cannot force body reads.
    if state.rate_limiter.is_upload_limited(client_ip, &device_id) {
        return Err(json_error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate limit exceeded",
        ));
    }

    // 4. Reject declared oversized Content-Length before acquiring upload slot or reading bytes.
    let declared_len = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    if let Some(cl) = declared_len
        && cl > state.config.max_upload_bytes as u64
    {
        state.rate_limiter.record_bad_upload(client_ip);
        return Err(json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload too large",
        ));
    }

    Ok(ValidatedUploadMeta {
        client_ip,
        device_id,
        declared_len: declared_len.and_then(|n| usize::try_from(n).ok()),
    })
}

async fn handle_upload(
    state: Arc<AppState>,
    peer: SocketAddr,
    headers: HeaderMap,
    body: Body,
    path_device_id: Option<String>,
    path_filename: Option<String>,
) -> Response {
    let meta = match validate_upload_headers(
        &state,
        peer,
        &headers,
        path_device_id.as_deref(),
        path_filename.as_deref(),
    ) {
        Ok(m) => m,
        Err(resp) => return resp,
    };

    // 5. Bound concurrent uploads (RAM + spawn_blocking gunzip cap) via non-blocking semaphore.
    let Ok(_upload_permit) = state.upload_sem.try_acquire() else {
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "too many concurrent uploads",
        );
    };

    // 6. Stream body with hard MAX_UPLOAD_BYTES cap and Slowloris timeout (never buffers > cap).
    let payload = match read_body_capped(
        body,
        state.config.max_upload_bytes,
        meta.declared_len,
        state.config.upload_body_timeout,
    )
    .await
    {
        Ok(bytes) => bytes,
        Err(BodyReadError::TooLarge) => {
            state.rate_limiter.record_bad_upload(meta.client_ip);
            return json_error(StatusCode::PAYLOAD_TOO_LARGE, "payload too large");
        }
        Err(BodyReadError::Timeout) => {
            state.rate_limiter.record_bad_upload(meta.client_ip);
            return json_error(StatusCode::REQUEST_TIMEOUT, "request body timeout");
        }
        Err(BodyReadError::Transport) => {
            state.rate_limiter.record_bad_upload(meta.client_ip);
            return json_error(StatusCode::BAD_REQUEST, "failed to read request body");
        }
    };

    // 7. Verify GZIP magic (415) and bounded gunzip integrity + optional summary.json (400)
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
            state.rate_limiter.record_bad_upload(meta.client_ip);
            return json_error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "expected gzip payload");
        }
        Err(GzipCheckError::CorruptGzip(_)) => {
            state.rate_limiter.record_bad_upload(meta.client_ip);
            return json_error(StatusCode::BAD_REQUEST, "corrupt gzip payload");
        }
    };

    // 8. Atomically enforce and charge upload rate limit.
    if !state
        .rate_limiter
        .check_and_record_upload(meta.client_ip, &meta.device_id)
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
        .commit_bundle(&meta.device_id, ts, &sha256_hex, version, summary, payload)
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

async fn read_body_capped(
    mut body: Body,
    max_bytes: usize,
    declared_len: Option<usize>,
    timeout: Duration,
) -> Result<Vec<u8>, BodyReadError> {
    let initial_cap = declared_len.unwrap_or(0).min(max_bytes).min(64 * 1024);
    let mut out = Vec::with_capacity(initial_cap);
    tokio::time::timeout(timeout, async {
        while let Some(frame_res) = body.frame().await {
            let frame = frame_res.map_err(|_| BodyReadError::Transport)?;
            if let Ok(chunk) = frame.into_data() {
                let needed = out.len().saturating_add(chunk.len());
                if needed > max_bytes {
                    return Err(BodyReadError::TooLarge);
                }
                if needed > out.capacity() {
                    let target = (out.capacity().max(8192).saturating_mul(2))
                        .min(max_bytes)
                        .max(needed);
                    out.reserve_exact(target - out.len());
                }
                out.extend_from_slice(&chunk);
            }
        }
        Ok(())
    })
    .await
    .map_err(|_| BodyReadError::Timeout)??;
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
