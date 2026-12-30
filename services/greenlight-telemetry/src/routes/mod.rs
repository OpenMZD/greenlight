// SPDX-License-Identifier: GPL-3.0-or-later
//! HTTP v1 endpoints for Greenlight telemetry bundle ingestion and authenticated retrieval.

mod upload;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::auth::{RateLimiter, extract_client_ip, verify_bearer_token};
use crate::config::Config;
use crate::storage::{Storage, StorageError};
use crate::validate::{is_valid_bundle_file, is_valid_day, is_valid_uuid_v4};

pub use self::upload::MAX_CONCURRENT_UPLOADS;

const DEFAULT_LIST_LIMIT: usize = 100;
const MAX_LIST_LIMIT: usize = 500;

/// Shared application state injected into every HTTP handler.
pub struct AppState {
    pub config: Config,
    pub storage: Storage,
    pub rate_limiter: RateLimiter,
    pub upload_sem: Arc<Semaphore>,
}

/// Construct the full Axum v1 router.
pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/upload", post(upload::upload_bundle))
        .route("/v1/upload/", post(upload::upload_bundle))
        .route("/v1/upload/{filename}", put(upload::upload_bundle_named))
        .route(
            "/v1/upload/{device_id}/{filename}",
            put(upload::upload_bundle_device_named),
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
struct ErrorResponse {
    ok: bool,
    error: &'static str,
}

pub(super) fn json_error(status: StatusCode, error: &'static str) -> Response {
    (status, Json(ErrorResponse { ok: false, error })).into_response()
}

async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, Json(HealthResponse { ok: true }))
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
            let hdrs = resp.headers_mut();
            hdrs.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            hdrs.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            if let Ok(disp) = HeaderValue::from_str(&format!("attachment; filename=\"{file}\"")) {
                hdrs.insert(header::CONTENT_DISPOSITION, disp);
            }
            resp
        }
        Err(StorageError::NotFound) => json_error(StatusCode::NOT_FOUND, "not found"),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "storage error"),
    }
}
