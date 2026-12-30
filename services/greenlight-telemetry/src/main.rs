// SPDX-License-Identifier: GPL-3.0-or-later
//! Binary entrypoint for `greenlight-telemetry`.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use greenlight_telemetry::build_app;
use greenlight_telemetry::config::{Config, DEFAULT_LISTEN_ADDR};
use tokio::net::TcpListener;

const REAPER_INTERVAL_SECS: u64 = 3600;
const HEALTHCHECK_TIMEOUT_SECS: u64 = 2;

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn resolve_healthcheck_addr() -> Result<SocketAddr, String> {
    let raw = std::env::var("LISTEN_ADDR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_LISTEN_ADDR.to_string());
    let listen_addr = raw
        .trim()
        .parse::<SocketAddr>()
        .map_err(|e| format!("LISTEN_ADDR={raw:?}: {e}"))?;
    Ok(match listen_addr {
        SocketAddr::V4(v4) if v4.ip().is_unspecified() => {
            SocketAddr::from(([127, 0, 0, 1], v4.port()))
        }
        SocketAddr::V6(v6) if v6.ip().is_unspecified() => {
            SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], v6.port()))
        }
        other => other,
    })
}

fn run_healthcheck() -> Result<(), String> {
    let target = resolve_healthcheck_addr()?;
    let timeout = Duration::from_secs(HEALTHCHECK_TIMEOUT_SECS);
    let mut stream = TcpStream::connect_timeout(&target, timeout)
        .map_err(|e| format!("connect {target} failed: {e}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("set_read_timeout: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("set_write_timeout: {e}"))?;
    stream
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .map_err(|e| format!("write request failed: {e}"))?;

    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 512];
    let mut filled = 0usize;
    while filled < buf.len() {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let _ = stream.set_read_timeout(Some(rem));
        match stream.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => {
                filled += n;
                if buf[..filled].contains(&b'\n') {
                    break;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => {
                if filled == 0 {
                    return Err(format!("read response failed: {err}"));
                }
                break;
            }
        }
    }

    let first_line = std::str::from_utf8(&buf[..filled])
        .ok()
        .and_then(|s| s.lines().next())
        .unwrap_or("");
    let ok = first_line
        .strip_prefix("HTTP/1.1 ")
        .or_else(|| first_line.strip_prefix("HTTP/1.0 "))
        .is_some_and(|rest| rest == "200" || rest.starts_with("200 "));
    if ok {
        Ok(())
    } else {
        Err(format!("unexpected healthz response: {first_line:?}"))
    }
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

async fn run_server() {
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

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [] => {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    eprintln!("greenlight-telemetry: failed to start runtime: {err}");
                    std::process::exit(1);
                }
            };
            rt.block_on(run_server());
        }
        [flag] if flag == "--healthcheck" => {
            if let Err(err) = run_healthcheck() {
                eprintln!("greenlight-telemetry: healthcheck failed: {err}");
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!("usage: greenlight-telemetry [--healthcheck]");
            std::process::exit(2);
        }
    }
}
