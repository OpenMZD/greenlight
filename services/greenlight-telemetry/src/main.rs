// SPDX-License-Identifier: GPL-3.0-or-later
//! Binary entrypoint for `greenlight-telemetry`.

use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use greenlight_telemetry::build_app;
use greenlight_telemetry::config::Config;
use tokio::net::TcpListener;

const REAPER_INTERVAL_SECS: u64 = 3600;

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            let _ = sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}

#[tokio::main]
async fn main() {
    let config = match Config::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("greenlight-telemetry: configuration error: {err}");
            std::process::exit(2);
        }
    };

    if let Err(err) = std::fs::create_dir_all(&config.data_dir) {
        eprintln!(
            "greenlight-telemetry: failed to prepare DATA_DIR {}: {err}",
            config.data_dir.display()
        );
        std::process::exit(1);
    }

    let listen_addr = config.listen_addr;
    eprintln!(
        "greenlight-telemetry: starting on {listen_addr} (data_dir={}, max_upload_bytes={}, max_storage_bytes={}, retention_days={}, rate_hour={}, rate_day={}, read_auth={}, ingest_auth={})",
        config.data_dir.display(),
        config.max_upload_bytes,
        config.max_storage_bytes,
        config.retention_days,
        config.rate_limit_per_hour,
        config.rate_limit_per_day,
        if config.read_token.is_some() {
            "enabled"
        } else {
            "disabled"
        },
        if config.ingest_token.is_some() {
            "enabled"
        } else {
            "open"
        },
    );

    let (router, state) = build_app(config);

    // Startup retention sweep before serving requests.
    match state.storage.reap_expired(now_unix_secs()).await {
        Ok(removed) if removed > 0 => {
            eprintln!(
                "greenlight-telemetry: startup reaper pruned {removed} expired day folder(s)"
            );
        }
        Ok(_) => {}
        Err(err) => {
            eprintln!("greenlight-telemetry: startup reaper warning: {err}");
        }
    }

    // Hourly background TTL reaper.
    let reaper_state = std::sync::Arc::clone(&state);
    let reaper_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(REAPER_INTERVAL_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await; // skip immediate tick (already ran at startup)
        loop {
            interval.tick().await;
            match reaper_state.storage.reap_expired(now_unix_secs()).await {
                Ok(removed) if removed > 0 => {
                    eprintln!(
                        "greenlight-telemetry: reaper pruned {removed} expired day folder(s)"
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    eprintln!("greenlight-telemetry: reaper warning: {err}");
                }
            }
        }
    });

    let listener = match TcpListener::bind(listen_addr).await {
        Ok(l) => l,
        Err(err) => {
            eprintln!("greenlight-telemetry: bind {listen_addr} failed: {err}");
            std::process::exit(1);
        }
    };

    let serve_res = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await;

    reaper_handle.abort();
    if let Err(err) = serve_res {
        eprintln!("greenlight-telemetry: server error: {err}");
        std::process::exit(1);
    }
}
