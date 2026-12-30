// SPDX-License-Identifier: GPL-3.0-or-later
//! Directory scanning, bounded descending bundle listing, FIFO quota eviction, and TTL reaper.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::fs_ops::{
    is_symlink_or_non_dir, prune_empty_device_dirs, read_regular_nofollow,
    remove_file_ignoring_not_found,
};
use super::{BundleMeta, StorageError};
use crate::validate::{day_to_epoch_days, is_valid_bundle_file, is_valid_day, is_valid_uuid_v4};

struct StoredPair {
    day: String,
    ts: u64,
    id: String,
    gz_path: PathBuf,
    meta_path: PathBuf,
    total_bytes: u64,
}

fn sort_and_truncate_bundles(out: &mut Vec<BundleMeta>, limit: usize) {
    out.sort_by(|a, b| {
        b.received_unix_s
            .cmp(&a.received_unix_s)
            .then_with(|| b.id.cmp(&a.id))
    });
    out.truncate(limit);
}

fn scan_day_dir(
    day_path: &Path,
    since: Option<u64>,
    device_id: Option<&str>,
    limit: usize,
    trim_threshold: usize,
    out: &mut Vec<BundleMeta>,
) {
    let Ok(devs) = fs::read_dir(day_path) else {
        return;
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
                if out.len() >= trim_threshold {
                    sort_and_truncate_bundles(out, limit);
                }
            }
        }
    }
}

pub(super) fn list_bundles_blocking(
    data_dir: &Path,
    since: Option<u64>,
    device_id: Option<&str>,
    limit: usize,
) -> Result<Vec<BundleMeta>, StorageError> {
    let mut out = Vec::new();
    if limit == 0 {
        return Ok(out);
    }
    let Ok(days_rd) = fs::read_dir(data_dir) else {
        return Ok(out);
    };
    let min_day = since.map(|s| i64::try_from(s / 86_400).unwrap_or(i64::MAX));
    let mut day_dirs: Vec<(i64, PathBuf)> = Vec::new();
    for day_ent in days_rd.flatten() {
        let day_name = day_ent.file_name();
        let Some(day_str) = day_name.to_str() else {
            continue;
        };
        let Some(epoch_days) = day_to_epoch_days(day_str) else {
            continue;
        };
        if let Some(min_d) = min_day
            && epoch_days < min_d
        {
            continue;
        }
        let day_path = day_ent.path();
        if !is_symlink_or_non_dir(&day_path) {
            day_dirs.push((epoch_days, day_path));
        }
    }
    // Walk newest day directories first so we stop early once `limit` entries are collected.
    day_dirs.sort_by_key(|a| std::cmp::Reverse(a.0));

    let trim_threshold = limit.saturating_mul(2).max(32);
    for (_epoch_days, day_path) in day_dirs {
        scan_day_dir(&day_path, since, device_id, limit, trim_threshold, &mut out);
        sort_and_truncate_bundles(&mut out, limit);
        if out.len() >= limit {
            break;
        }
    }
    Ok(out)
}

pub(super) fn reap_expired_blocking(
    data_dir: &Path,
    retention_days: u64,
    now_unix_s: u64,
) -> Result<usize, StorageError> {
    let today_days = i64::try_from(now_unix_s / 86_400).unwrap_or(i64::MAX);
    let keep_days = i64::try_from(retention_days).unwrap_or(i64::MAX);
    let cutoff_days = today_days.saturating_sub(keep_days);
    let mut pruned_days = 0usize;

    let Ok(days) = fs::read_dir(data_dir) else {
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
            fs::remove_dir_all(&day_path)?;
            pruned_days += 1;
        } else {
            prune_empty_device_dirs(&day_path);
        }
    }
    Ok(pruned_days)
}

fn collect_stored_pairs(data_dir: &Path) -> Vec<StoredPair> {
    let mut pairs = Vec::new();
    let Ok(days) = fs::read_dir(data_dir) else {
        return pairs;
    };
    for day_ent in days.flatten() {
        let day_name = day_ent.file_name();
        let Some(day_str) = day_name.to_str() else {
            continue;
        };
        if !is_valid_day(day_str) || is_symlink_or_non_dir(&day_ent.path()) {
            continue;
        }
        let Ok(devs) = fs::read_dir(day_ent.path()) else {
            continue;
        };
        for dev_ent in devs.flatten() {
            let dev_name = dev_ent.file_name();
            let Some(dev_str) = dev_name.to_str() else {
                continue;
            };
            if !is_valid_uuid_v4(dev_str) || is_symlink_or_non_dir(&dev_ent.path()) {
                continue;
            }
            let dev_path = dev_ent.path();
            let Ok(files) = fs::read_dir(&dev_path) else {
                continue;
            };
            for file_ent in files.flatten() {
                let fname = file_ent.file_name();
                let Some(fname_str) = fname.to_str() else {
                    continue;
                };
                if !is_valid_bundle_file(fname_str) {
                    continue;
                }
                let Some(id) = fname_str.strip_suffix(".tar.gz") else {
                    continue;
                };
                let gz_path = file_ent.path();
                let meta_path = dev_path.join(format!("{id}.meta.json"));
                let gz_len = fs::symlink_metadata(&gz_path).map_or(0, |m| m.len());
                let meta_len = fs::symlink_metadata(&meta_path).map_or(0, |m| m.len());
                let ts = id
                    .split_once('-')
                    .and_then(|(t, _)| t.parse::<u64>().ok())
                    .unwrap_or(0);
                pairs.push(StoredPair {
                    day: day_str.to_string(),
                    ts,
                    id: id.to_string(),
                    gz_path,
                    meta_path,
                    total_bytes: gz_len.saturating_add(meta_len),
                });
            }
        }
    }
    pairs
}

pub(super) fn evict_for_quota(
    data_dir: &Path,
    max_storage_bytes: u64,
    needed_bytes: u64,
) -> io::Result<()> {
    let mut records = collect_stored_pairs(data_dir);
    let mut total: u64 = records.iter().map(|r| r.total_bytes).sum();
    if total.saturating_add(needed_bytes) <= max_storage_bytes {
        return Ok(());
    }
    records.sort_by(|a, b| {
        a.day
            .cmp(&b.day)
            .then_with(|| a.ts.cmp(&b.ts))
            .then_with(|| a.id.cmp(&b.id))
    });
    for rec in records {
        if total.saturating_add(needed_bytes) <= max_storage_bytes {
            break;
        }
        remove_file_ignoring_not_found(&rec.gz_path)?;
        remove_file_ignoring_not_found(&rec.meta_path)?;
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
