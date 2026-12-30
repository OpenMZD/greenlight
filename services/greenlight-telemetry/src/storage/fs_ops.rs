// SPDX-License-Identifier: GPL-3.0-or-later
//! Low-level `O_NOFOLLOW` filesystem helpers, atomic file writes, and directory scanning.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::StorageError;
use crate::validate::{is_valid_bundle_file, is_valid_day, is_valid_uuid_v4};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) struct StoredPair {
    pub(super) day: String,
    pub(super) ts: u64,
    pub(super) id: String,
    pub(super) gz_path: PathBuf,
    pub(super) meta_path: PathBuf,
    pub(super) total_bytes: u64,
}

pub(super) fn collect_stored_pairs(data_dir: &Path) -> Vec<StoredPair> {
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

pub(super) fn prune_empty_device_dirs(day_path: &Path) {
    if let Ok(devs) = fs::read_dir(day_path) {
        for dev_ent in devs.flatten() {
            let p = dev_ent.path();
            if !is_symlink_or_non_dir(&p) {
                if let Ok(files) = fs::read_dir(&p) {
                    for f in files.flatten() {
                        if f.file_name()
                            .to_str()
                            .is_some_and(|n| n.starts_with(".tmp."))
                        {
                            let _ = fs::remove_file(f.path());
                        }
                    }
                }
                let _ = fs::remove_dir(&p);
            }
        }
    }
    let _ = fs::remove_dir(day_path);
}

pub(super) fn is_symlink_or_non_dir(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_symlink() || !meta.is_dir(),
        Err(_) => true,
    }
}

pub(super) fn write_atomic_nofollow(dir: &Path, target_name: &str, bytes: &[u8]) -> io::Result<()> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".tmp.{}.{seq}", std::process::id());
    let tmp_path = dir.join(tmp_name);
    let dst_path = dir.join(target_name);

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp_path)?;

    if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    drop(file);

    if let Err(err) = fs::rename(&tmp_path, &dst_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Ok(dir_fd) = File::open(dir) {
        let _ = dir_fd.sync_all();
    }
    Ok(())
}

pub(super) fn read_regular_nofollow(
    path: &Path,
    max_bytes: usize,
) -> Result<Vec<u8>, StorageError> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => StorageError::NotFound,
            _ => match e.raw_os_error() {
                Some(libc::ELOOP) => StorageError::NotFound,
                _ => StorageError::Io(e),
            },
        })?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(StorageError::NotFound);
    }
    let len = usize::try_from(meta.len()).unwrap_or(usize::MAX);
    if len > max_bytes {
        return Err(StorageError::Io(io::Error::other("file exceeds read cap")));
    }
    let mut buf = Vec::with_capacity(len);
    file.read_to_end(&mut buf)?;
    Ok(buf)
}
