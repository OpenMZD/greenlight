// SPDX-License-Identifier: GPL-3.0-or-later
//! Standalone hardened HTTP telemetry bundle collector for Greenlight OS.

pub mod auth;
pub mod config;
pub mod routes;
pub mod storage;
pub mod validate;

use std::sync::Arc;

use axum::Router;
use tokio::sync::Semaphore;

use crate::auth::RateLimiter;
use crate::config::Config;
use crate::routes::{AppState, MAX_CONCURRENT_UPLOADS};
use crate::storage::Storage;

/// Build the configured Axum HTTP router and shared application state.
pub fn build_app(config: Config) -> (Router, Arc<AppState>) {
    let storage = Storage::new(
        config.data_dir.clone(),
        config.max_storage_bytes,
        config.retention_days,
    );
    let rate_limiter = RateLimiter::new(config.rate_limit_per_hour, config.rate_limit_per_day);
    let state = Arc::new(AppState {
        config,
        storage,
        rate_limiter,
        upload_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_UPLOADS)),
    });
    let router = routes::build_router(Arc::clone(&state));
    (router, state)
}
