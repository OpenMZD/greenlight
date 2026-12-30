// SPDX-License-Identifier: GPL-3.0-or-later
//! Atomic `O_NOFOLLOW` bundle storage, FIFO quota enforcement, bounded listing, and TTL reaper.

mod fs_ops;
mod scan;

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use self::fs_ops::{is_symlink_or_non_dir, read_regular_nofollow, write_atomic_nofollow};
use self::scan::{evict_for_quota, list_bundles_blocking, reap_expired_blocking};
use crate::validate::unix_secs_to_day_string;

/// Metadata stored alongside each accepted `.tar.gz` bundle in `<id>.meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BundleMeta {
    pub id: String,
    pub day: String,
    pub device_id: String,
    pub received_unix_s: u64,
    pub bytes: u64,
    pub sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<serde_json::Value>,
}

/// Result returned when committing a new telemetry bundle.
#[derive(Debug, Clone)]
pub struct StoredBundle {
    pub id: String,
    pub day: String,
    pub bytes: u64,
}

/// Storage error mapped to clean HTTP status codes by `routes`.
#[derive(Debug)]
pub enum StorageError {
    /// Single bundle exceeds total `MAX_STORAGE_BYTES` capacity.
    ExceedsQuota,
    /// Requested file does not exist or is not a regular file.
    NotFound,
    /// Underlying filesystem error.
    Io(io::Error),
}

impl From<io::Error> for StorageError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ExceedsQuota => write!(f, "bundle exceeds MAX_STORAGE_BYTES"),
            Self::NotFound => write!(f, "not found"),
            Self::Io(e) => write!(f, "io error: {e}"),
        }
    }
}

/// Thread-safe on-disk bundle store under `DATA_DIR/<YYYY-MM-DD>/<device_id>/`.
pub struct Storage {
    data_dir: PathBuf,
    max_storage_bytes: u64,
    retention_days: u64,
    write_lock: Mutex<()>,
}

impl Storage {
    pub fn new(data_dir: PathBuf, max_storage_bytes: u64, retention_days: u64) -> Self {
        Self {
            data_dir,
            max_storage_bytes,
            retention_days,
            write_lock: Mutex::new(()),
        }
    }

    /// Atomically commit `<id>.tar.gz` and `<id>.meta.json` under hard `MAX_STORAGE_BYTES` quota,
    /// offloading all blocking filesystem I/O and `fsync` off the Tokio async worker threads.
    pub async fn commit_bundle(
        &self,
        device_id: &str,
        received_unix_s: u64,
        sha256_hex: &str,
        version: Option<String>,
        summary: Option<serde_json::Value>,
        payload: Vec<u8>,
    ) -> Result<StoredBundle, StorageError> {
        let day = unix_secs_to_day_string(received_unix_s);
        let id = format!("{received_unix_s}-{}", &sha256_hex[..12]);
        let payload_len = payload.len() as u64;
        let meta = BundleMeta {
            id: id.clone(),
            day: day.clone(),
            device_id: device_id.to_string(),
            received_unix_s,
            bytes: payload_len,
            sha256: sha256_hex.to_string(),
            version,
            summary,
        };
        let meta_bytes = serde_json::to_vec(&meta)
            .map_err(|e| StorageError::Io(io::Error::other(e.to_string())))?;
        let needed = payload_len.saturating_add(meta_bytes.len() as u64);
        if needed > self.max_storage_bytes {
            return Err(StorageError::ExceedsQuota);
        }

        let _guard = self.write_lock.lock().await;
        let data_dir = self.data_dir.clone();
        let max_storage_bytes = self.max_storage_bytes;
        let device_owned = device_id.to_string();
        let day_owned = day.clone();
        let id_owned = id.clone();

        tokio::task::spawn_blocking(move || {
            commit_bundle_blocking(
                &data_dir,
                max_storage_bytes,
                &day_owned,
                &device_owned,
                &id_owned,
                &payload,
                &meta_bytes,
            )
        })
        .await
        .map_err(|e| StorageError::Io(io::Error::other(e.to_string())))??;

        Ok(StoredBundle {
            id,
            day,
            bytes: payload_len,
        })
    }

    /// List bundle metadata sorted newest-first using a descending day scan and bounded `O(limit)`
    /// memory window, running blocking filesystem reads off the Tokio async reactor.
    pub async fn list_bundles(
        &self,
        since: Option<u64>,
        device_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<BundleMeta>, StorageError> {
        let data_dir = self.data_dir.clone();
        let device_filter = device_id.map(str::to_string);
        tokio::task::spawn_blocking(move || {
            list_bundles_blocking(&data_dir, since, device_filter.as_deref(), limit)
        })
        .await
        .map_err(|e| StorageError::Io(io::Error::other(e.to_string())))?
    }

    /// Read a validated bundle file (`.tar.gz` or `.meta.json`) with `O_NOFOLLOW` regular-file
    /// checks off the Tokio async reactor.
    pub async fn read_bundle_file(
        &self,
        day: &str,
        device_id: &str,
        file: &str,
        max_bytes: usize,
    ) -> Result<(Vec<u8>, &'static str), StorageError> {
        let data_dir = self.data_dir.clone();
        let day_owned = day.to_string();
        let dev_owned = device_id.to_string();
        let file_owned = file.to_string();
        tokio::task::spawn_blocking(move || {
            let day_path = data_dir.join(&day_owned);
            if is_symlink_or_non_dir(&day_path) {
                return Err(StorageError::NotFound);
            }
            let dev_path = day_path.join(&dev_owned);
            if is_symlink_or_non_dir(&dev_path) {
                return Err(StorageError::NotFound);
            }
            let file_path = dev_path.join(&file_owned);
            let content_type = if file_owned.ends_with(".tar.gz") {
                "application/gzip"
            } else {
                "application/json"
            };
            let bytes = read_regular_nofollow(&file_path, max_bytes)?;
            Ok((bytes, content_type))
        })
        .await
        .map_err(|e| StorageError::Io(io::Error::other(e.to_string())))?
    }

    /// Prune day folders strictly older than `retention_days` and clean empty directories.
    pub async fn reap_expired(&self, now_unix_s: u64) -> Result<usize, StorageError> {
        let _guard = self.write_lock.lock().await;
        let data_dir = self.data_dir.clone();
        let retention_days = self.retention_days;
        tokio::task::spawn_blocking(move || {
            reap_expired_blocking(&data_dir, retention_days, now_unix_s)
        })
        .await
        .map_err(|e| StorageError::Io(io::Error::other(e.to_string())))?
    }
}

fn commit_bundle_blocking(
    data_dir: &Path,
    max_storage_bytes: u64,
    day: &str,
    device_id: &str,
    id: &str,
    payload: &[u8],
    meta_bytes: &[u8],
) -> Result<(), StorageError> {
    let needed = (payload.len() as u64).saturating_add(meta_bytes.len() as u64);
    evict_for_quota(data_dir, max_storage_bytes, needed)?;

    let day_dir = data_dir.join(day);
    if fs::symlink_metadata(&day_dir)
        .map(|m| m.file_type().is_symlink() || !m.is_dir())
        .unwrap_or(false)
    {
        return Err(StorageError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "day path is not a regular directory",
        )));
    }
    let dev_dir = day_dir.join(device_id);
    if fs::symlink_metadata(&dev_dir)
        .map(|m| m.file_type().is_symlink() || !m.is_dir())
        .unwrap_or(false)
    {
        return Err(StorageError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "device path is not a regular directory",
        )));
    }
    fs::create_dir_all(&dev_dir)?;
    if is_symlink_or_non_dir(&day_dir) || is_symlink_or_non_dir(&dev_dir) {
        return Err(StorageError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target path became symlink",
        )));
    }
    let _ = fs::set_permissions(&day_dir, fs::Permissions::from_mode(0o700));
    let _ = fs::set_permissions(&dev_dir, fs::Permissions::from_mode(0o700));

    let gz_name = format!("{id}.tar.gz");
    let meta_name = format!("{id}.meta.json");
    write_atomic_nofollow(&dev_dir, &gz_name, payload)?;
    if let Err(err) = write_atomic_nofollow(&dev_dir, &meta_name, meta_bytes) {
        let _ = fs::remove_file(dev_dir.join(&gz_name));
        return Err(StorageError::Io(err));
    }
    Ok(())
}
