// SPDX-License-Identifier: GPL-3.0-or-later
//! Atomic `O_NOFOLLOW` bundle storage, FIFO quota enforcement, listing, and TTL reaper.

mod fs_ops;

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use self::fs_ops::{
    collect_stored_pairs, is_symlink_or_non_dir, prune_empty_device_dirs, read_regular_nofollow,
    write_atomic_nofollow,
};
use crate::validate::{
    day_to_epoch_days, is_valid_bundle_file, is_valid_day, is_valid_uuid_v4,
    unix_secs_to_day_string,
};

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

/// Storage error mapped to clean HTTP status codes by `routes.rs`.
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
    /// evicting oldest bundles FIFO first if necessary.
    pub async fn commit_bundle(
        &self,
        device_id: &str,
        received_unix_s: u64,
        sha256_hex: &str,
        version: Option<String>,
        summary: Option<serde_json::Value>,
        payload: &[u8],
    ) -> Result<StoredBundle, StorageError> {
        let day = unix_secs_to_day_string(received_unix_s);
        let id = format!("{received_unix_s}-{}", &sha256_hex[..12]);
        let meta = BundleMeta {
            id: id.clone(),
            day: day.clone(),
            device_id: device_id.to_string(),
            received_unix_s,
            bytes: payload.len() as u64,
            sha256: sha256_hex.to_string(),
            version,
            summary,
        };
        let meta_bytes = serde_json::to_vec(&meta)
            .map_err(|e| StorageError::Io(io::Error::other(e.to_string())))?;
        let needed = (payload.len() as u64).saturating_add(meta_bytes.len() as u64);
        if needed > self.max_storage_bytes {
            return Err(StorageError::ExceedsQuota);
        }

        let _guard = self.write_lock.lock().await;
        self.evict_for_quota(needed)?;

        let day_dir = self.data_dir.join(&day);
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
        let _ = fs::set_permissions(&dev_dir, fs::Permissions::from_mode(0o700));

        let gz_name = format!("{id}.tar.gz");
        let meta_name = format!("{id}.meta.json");
        write_atomic_nofollow(&dev_dir, &gz_name, payload)?;
        if let Err(err) = write_atomic_nofollow(&dev_dir, &meta_name, &meta_bytes) {
            let _ = fs::remove_file(dev_dir.join(&gz_name));
            return Err(StorageError::Io(err));
        }

        Ok(StoredBundle {
            id,
            day,
            bytes: payload.len() as u64,
        })
    }

    /// List bundle metadata sorted newest-first, optionally filtered by `since` and `device_id`.
    pub async fn list_bundles(
        &self,
        since: Option<u64>,
        device_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<BundleMeta>, StorageError> {
        let mut out = Vec::new();
        let Ok(days) = fs::read_dir(&self.data_dir) else {
            return Ok(out);
        };
        for day_ent in days.flatten() {
            let day_name = day_ent.file_name();
            let Some(day_str) = day_name.to_str() else {
                continue;
            };
            if !is_valid_day(day_str) {
                continue;
            }
            let day_path = day_ent.path();
            if is_symlink_or_non_dir(&day_path) {
                continue;
            }
            let Ok(devs) = fs::read_dir(&day_path) else {
                continue;
            };
            for dev_ent in devs.flatten() {
                let dev_name = dev_ent.file_name();
                let Some(dev_str) = dev_name.to_str() else {
                    continue;
                };
                if !is_valid_uuid_v4(dev_str) {
                    continue;
                }
                if let Some(filter_dev) = device_id
                    && dev_str != filter_dev
                {
                    continue;
                }
                let dev_path = dev_ent.path();
                if is_symlink_or_non_dir(&dev_path) {
                    continue;
                }
                let Ok(files) = fs::read_dir(&dev_path) else {
                    continue;
                };
                for file_ent in files.flatten() {
                    let fname = file_ent.file_name();
                    let Some(fname_str) = fname.to_str() else {
                        continue;
                    };
                    if !fname_str.ends_with(".meta.json") || !is_valid_bundle_file(fname_str) {
                        continue;
                    }
                    if let Ok(bytes) = read_regular_nofollow(&file_ent.path(), 64 * 1024)
                        && let Ok(meta) = serde_json::from_slice::<BundleMeta>(&bytes)
                    {
                        if let Some(min_ts) = since
                            && meta.received_unix_s < min_ts
                        {
                            continue;
                        }
                        out.push(meta);
                    }
                }
            }
        }
        out.sort_by(|a, b| {
            b.received_unix_s
                .cmp(&a.received_unix_s)
                .then_with(|| b.id.cmp(&a.id))
        });
        out.truncate(limit);
        Ok(out)
    }

    /// Read a validated bundle file (`.tar.gz` or `.meta.json`) with `O_NOFOLLOW` regular-file checks.
    pub async fn read_bundle_file(
        &self,
        day: &str,
        device_id: &str,
        file: &str,
        max_bytes: usize,
    ) -> Result<(Vec<u8>, &'static str), StorageError> {
        let day_path = self.data_dir.join(day);
        if is_symlink_or_non_dir(&day_path) {
            return Err(StorageError::NotFound);
        }
        let dev_path = day_path.join(device_id);
        if is_symlink_or_non_dir(&dev_path) {
            return Err(StorageError::NotFound);
        }
        let file_path = dev_path.join(file);
        let content_type = if file.ends_with(".tar.gz") {
            "application/gzip"
        } else {
            "application/json"
        };
        let bytes = read_regular_nofollow(&file_path, max_bytes)?;
        Ok((bytes, content_type))
    }

    /// Prune day folders strictly older than `retention_days` and clean empty directories.
    pub async fn reap_expired(&self, now_unix_s: u64) -> Result<usize, StorageError> {
        let _guard = self.write_lock.lock().await;
        let today_days = (now_unix_s / 86_400) as i64;
        let cutoff_days = today_days.saturating_sub(self.retention_days as i64);
        let mut pruned_days = 0usize;

        let Ok(days) = fs::read_dir(&self.data_dir) else {
            return Ok(0);
        };
        for day_ent in days.flatten() {
            let day_name = day_ent.file_name();
            let Some(day_str) = day_name.to_str() else {
                continue;
            };
            let Some(epoch_days) = day_to_epoch_days(day_str) else {
                continue;
            };
            let day_path = day_ent.path();
            if is_symlink_or_non_dir(&day_path) {
                continue;
            }
            if epoch_days < cutoff_days {
                let _ = fs::remove_dir_all(&day_path);
                pruned_days += 1;
            } else {
                prune_empty_device_dirs(&day_path);
            }
        }
        Ok(pruned_days)
    }

    fn evict_for_quota(&self, needed_bytes: u64) -> io::Result<()> {
        let mut records = collect_stored_pairs(&self.data_dir);
        let mut total: u64 = records.iter().map(|r| r.total_bytes).sum();
        if total.saturating_add(needed_bytes) <= self.max_storage_bytes {
            return Ok(());
        }
        records.sort_by(|a, b| {
            a.day
                .cmp(&b.day)
                .then_with(|| a.ts.cmp(&b.ts))
                .then_with(|| a.id.cmp(&b.id))
        });
        for rec in records {
            if total.saturating_add(needed_bytes) <= self.max_storage_bytes {
                break;
            }
            let _ = fs::remove_file(&rec.gz_path);
            let _ = fs::remove_file(&rec.meta_path);
            total = total.saturating_sub(rec.total_bytes);
            if let Some(dev_dir) = rec.gz_path.parent() {
                let _ = fs::remove_dir(dev_dir);
                if let Some(day_dir) = dev_dir.parent() {
                    let _ = fs::remove_dir(day_dir);
                }
            }
        }
        Ok(())
    }
}
