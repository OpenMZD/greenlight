// SPDX-License-Identifier: GPL-3.0-or-later
//! Environment-driven configuration with secret-redacting Debug output.

use std::env;
use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

pub const DEFAULT_LISTEN_ADDR: &str = "0.0.0.0:8080";
pub const DEFAULT_DATA_DIR: &str = "/data";
pub const DEFAULT_MAX_UPLOAD_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_MAX_STORAGE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const DEFAULT_RETENTION_DAYS: u64 = 30;
pub const MAX_RETENTION_DAYS: u64 = 3_650;
pub const DEFAULT_RATE_LIMIT_PER_HOUR: u32 = 10;
pub const DEFAULT_RATE_LIMIT_PER_DAY: u32 = 30;
pub const DEFAULT_UPLOAD_BODY_TIMEOUT_SECS: u64 = 30;

/// Runtime configuration parsed strictly from environment variables.
#[derive(Clone)]
pub struct Config {
    pub listen_addr: SocketAddr,
    pub data_dir: PathBuf,
    pub max_upload_bytes: usize,
    pub max_storage_bytes: u64,
    pub retention_days: u64,
    pub rate_limit_per_hour: u32,
    pub rate_limit_per_day: u32,
    pub upload_body_timeout: Duration,
    pub read_token: Option<String>,
    pub ingest_token: Option<String>,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("listen_addr", &self.listen_addr)
            .field("data_dir", &self.data_dir)
            .field("max_upload_bytes", &self.max_upload_bytes)
            .field("max_storage_bytes", &self.max_storage_bytes)
            .field("retention_days", &self.retention_days)
            .field("rate_limit_per_hour", &self.rate_limit_per_hour)
            .field("rate_limit_per_day", &self.rate_limit_per_day)
            .field("upload_body_timeout", &self.upload_body_timeout)
            .field(
                "read_token",
                &self.read_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "ingest_token",
                &self.ingest_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

fn parse_env_u64(key: &str, default: u64, min: u64) -> Result<u64, String> {
    match env::var(key) {
        Ok(raw) if !raw.trim().is_empty() => {
            let val = raw
                .trim()
                .parse::<u64>()
                .map_err(|e| format!("{key}={raw:?}: {e}"))?;
            if val < min {
                return Err(format!("{key} must be >= {min}, got {val}"));
            }
            Ok(val)
        }
        _ => Ok(default),
    }
}

fn parse_env_optional_token(key: &str) -> Option<String> {
    env::var(key).ok().and_then(|v| {
        let trimmed = v.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

impl Config {
    /// Parse configuration from process environment variables.
    pub fn from_env() -> Result<Self, String> {
        let listen_raw = env::var("LISTEN_ADDR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_LISTEN_ADDR.to_string());
        let listen_addr = listen_raw
            .trim()
            .parse::<SocketAddr>()
            .map_err(|e| format!("LISTEN_ADDR={listen_raw:?}: {e}"))?;

        let data_dir = env::var("DATA_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map_or_else(|| PathBuf::from(DEFAULT_DATA_DIR), PathBuf::from);

        let max_upload_u64 = parse_env_u64("MAX_UPLOAD_BYTES", DEFAULT_MAX_UPLOAD_BYTES as u64, 1)?;
        let max_upload_bytes = usize::try_from(max_upload_u64)
            .map_err(|_| format!("MAX_UPLOAD_BYTES={max_upload_u64} exceeds usize"))?;
        let max_storage_bytes = parse_env_u64("MAX_STORAGE_BYTES", DEFAULT_MAX_STORAGE_BYTES, 1)?;
        let retention_days = parse_env_u64("RETENTION_DAYS", DEFAULT_RETENTION_DAYS, 1)?;
        if retention_days > MAX_RETENTION_DAYS {
            return Err(format!(
                "RETENTION_DAYS must be <= {MAX_RETENTION_DAYS}, got {retention_days}"
            ));
        }
        let rate_hour_u64 = parse_env_u64(
            "RATE_LIMIT_PER_HOUR",
            u64::from(DEFAULT_RATE_LIMIT_PER_HOUR),
            1,
        )?;
        let rate_day_u64 = parse_env_u64(
            "RATE_LIMIT_PER_DAY",
            u64::from(DEFAULT_RATE_LIMIT_PER_DAY),
            1,
        )?;
        let rate_limit_per_hour = u32::try_from(rate_hour_u64)
            .map_err(|_| format!("RATE_LIMIT_PER_HOUR={rate_hour_u64} exceeds u32"))?;
        let rate_limit_per_day = u32::try_from(rate_day_u64)
            .map_err(|_| format!("RATE_LIMIT_PER_DAY={rate_day_u64} exceeds u32"))?;

        Ok(Self {
            listen_addr,
            data_dir,
            max_upload_bytes,
            max_storage_bytes,
            retention_days,
            rate_limit_per_hour,
            rate_limit_per_day,
            upload_body_timeout: Duration::from_secs(DEFAULT_UPLOAD_BODY_TIMEOUT_SECS),
            read_token: parse_env_optional_token("READ_TOKEN"),
            ingest_token: parse_env_optional_token("INGEST_TOKEN"),
        })
    }
}
