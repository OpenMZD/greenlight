// SPDX-License-Identifier: GPL-3.0-or-later
//! Low-level `O_NOFOLLOW` filesystem helpers and atomic file writes.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use super::StorageError;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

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

pub(super) fn remove_file_ignoring_not_found(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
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
    let file = OpenOptions::new()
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
    let pre_len = usize::try_from(meta.len()).unwrap_or(usize::MAX);
    if pre_len > max_bytes {
        return Err(StorageError::Io(io::Error::other("file exceeds read cap")));
    }
    let mut buf = Vec::with_capacity(pre_len.min(64 * 1024));
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(StorageError::Io(io::Error::other("file exceeds read cap")));
    }
    Ok(buf)
}
