// SPDX-License-Identifier: GPL-3.0-or-later
//! Safe Two-Stage `p4` `.zip` update extraction (using the standard `zip` crate) and Stage 2
//! `last-boot-error.txt` reader/clearer.
//!
//! Single-verifier architecture: this module enforces archive safety (no symlinks, no path
//! traversal, zip-bomb caps, `O_NOFOLLOW` staging, cancelability, and atomic swap into
//! `<persist_root>/staged-update/`). Authoritative `cmu-boot.toml` and SHA-256 verification
//! lives exclusively in Layer-1 `mzdd` -> `/bin/mzd-boot verify-bundle`.

use super::manifest::{OtaError, validate_safe_rel_path};
use super::staging::{
    STREAM_CHUNK_BYTES, StageDirGuard, create_secure_stage_dir, fsync_dir, fsync_file,
};
use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use zip::ZipArchive;

/// Canonical Layer-1 `p4` persistent mount root inside Greenlight OS.
pub const DEFAULT_MZD_PERSIST_DIR: &str = "/var/lib/mzd";

/// Subdirectory under `<persist_root>` where Two-Stage update bundles are staged for `mzdd`.
pub const STAGED_UPDATE_DIRNAME: &str = "staged-update";

/// Stage 2 boot/update failure report written by `mzd-boot` on `p4`.
pub const LAST_BOOT_ERROR_FILENAME: &str = "last-boot-error.txt";

/// Hard read cap matching Stage 2 `mzd-boot`'s 4 KiB report ceiling.
pub const MAX_LAST_BOOT_ERROR_BYTES: usize = 4096;

/// Maximum accepted compressed `.zip` upload size (64 MiB).
pub const MAX_STAGED_UPDATE_ZIP_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum total decompressed bytes across all entries in an update `.zip` (128 MiB zip-bomb cap).
pub const MAX_STAGED_UNCOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;

/// Maximum total entries allowed in a staged update `.zip`.
pub const MAX_STAGED_ZIP_ENTRIES: usize = 64;

/// Minimum required free space on `persist_root` before staging an update (64 MiB).
pub const MIN_STAGED_UPDATE_FREE_BYTES: u64 = 64 * 1024 * 1024;

const STAGED_TMP_DIRNAME: &str = "staged-update.tmp";
const STAGED_PREV_DIRNAME: &str = "staged-update.prev";
const UNIX_S_IFMT: u32 = 0o170_000;
const UNIX_S_IFREG: u32 = 0o100_000;
const UNIX_S_IFDIR: u32 = 0o040_000;

/// Receipt returned after safely extracting and atomically swapping a `.zip` update into
/// `<persist_root>/staged-update/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedBundleReceipt {
    pub staged_dir: PathBuf,
    pub file_count: usize,
    pub total_bytes: u64,
}

/// Extract and atomically swap a `.zip` update archive into `<persist_root>/staged-update/`,
/// enforcing `>= 64 MiB` free space on `persist_root`.
pub fn stage_zip_update_to_p4(
    zip_path: &Path,
    persist_root: &Path,
) -> Result<StagedBundleReceipt, OtaError> {
    stage_zip_update_to_p4_with_min_free_cancelable(
        zip_path,
        persist_root,
        MIN_STAGED_UPDATE_FREE_BYTES,
        None,
    )
}

/// Cancel-aware variant of [`stage_zip_update_to_p4`].
pub fn stage_zip_update_to_p4_cancelable(
    zip_path: &Path,
    persist_root: &Path,
    cancel: &AtomicBool,
) -> Result<StagedBundleReceipt, OtaError> {
    stage_zip_update_to_p4_with_min_free_cancelable(
        zip_path,
        persist_root,
        MIN_STAGED_UPDATE_FREE_BYTES,
        Some(cancel),
    )
}

/// Configurable free-space floor variant of [`stage_zip_update_to_p4`] for tests.
pub fn stage_zip_update_to_p4_with_min_free(
    zip_path: &Path,
    persist_root: &Path,
    min_free_bytes: u64,
) -> Result<StagedBundleReceipt, OtaError> {
    stage_zip_update_to_p4_with_min_free_cancelable(zip_path, persist_root, min_free_bytes, None)
}

/// Configurable free-space floor + cooperative `cancel` variant of [`stage_zip_update_to_p4`].
pub fn stage_zip_update_to_p4_with_min_free_cancelable(
    zip_path: &Path,
    persist_root: &Path,
    min_free_bytes: u64,
    cancel: Option<&AtomicBool>,
) -> Result<StagedBundleReceipt, OtaError> {
    check_not_cancelled(cancel)?;
    cleanup_stale_staged_dirs(persist_root)?;
    check_staged_update_free_space(persist_root, min_free_bytes)?;

    let mut archive = open_bounded_zip(zip_path)?;
    let plan = plan_zip_extraction(&archive)?;

    let tmp_dir = persist_root.join(STAGED_TMP_DIRNAME);
    create_secure_stage_dir(&tmp_dir)?;
    let mut tmp_guard = StageDirGuard {
        dir: &tmp_dir,
        armed: true,
    };

    let total_bytes = extract_planned_files(&mut archive, &plan, &tmp_dir, cancel)?;
    check_not_cancelled(cancel)?;
    fsync_dir(&tmp_dir).map_err(|e| OtaError::Io(format!("fsync {}: {e}", tmp_dir.display())))?;
    check_not_cancelled(cancel)?;

    let staged_dir = swap_staged_update_dir(persist_root, &tmp_dir)?;
    tmp_guard.armed = false;

    Ok(StagedBundleReceipt {
        staged_dir,
        file_count: plan.len(),
        total_bytes,
    })
}

/// Validate `persist_root` is a real non-symlink directory and reclaim any stale non-symlink
/// `staged-update.tmp` or `staged-update.prev` directories left by an interrupted power cut.
pub(crate) fn cleanup_stale_staged_dirs(persist_root: &Path) -> Result<(), OtaError> {
    check_real_dir_nofollow(persist_root, false)?;
    remove_dir_if_real_nofollow(&persist_root.join(STAGED_TMP_DIRNAME))?;
    remove_dir_if_real_nofollow(&persist_root.join(STAGED_PREV_DIRNAME))?;
    Ok(())
}

/// Validate `persist_root` is a real non-symlink directory and safely remove any non-symlink
/// `<persist_root>/staged-update` directory (refusing symlinks fail-closed).
pub(crate) fn remove_staged_update_dir(persist_root: &Path) -> Result<(), OtaError> {
    check_real_dir_nofollow(persist_root, false)?;
    remove_dir_if_real_nofollow(&persist_root.join(STAGED_UPDATE_DIRNAME))?;
    Ok(())
}

/// Verify that `dir` (a real non-symlink directory) has at least `required_bytes` available.
pub(crate) fn check_staged_update_free_space(
    dir: &Path,
    required_bytes: u64,
) -> Result<(), OtaError> {
    if required_bytes == 0 {
        return Ok(());
    }
    let avail = available_fs_bytes(dir)?;
    if avail < required_bytes {
        return Err(OtaError::InsufficientSpace {
            available_bytes: avail,
            required_bytes,
        });
    }
    Ok(())
}

/// Read `<persist_root>/last-boot-error.txt` (`O_NOFOLLOW`, bounded `<= 4 KiB`, UTF-8 lossy
/// trimmed). Returns `Ok(None)` when absent or blank, and fails closed on symlinks or directories.
pub fn read_last_boot_error(persist_root: &Path) -> Result<Option<String>, OtaError> {
    if !check_real_dir_nofollow(persist_root, true)? {
        return Ok(None);
    }

    let path = persist_root.join(LAST_BOOT_ERROR_FILENAME);
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(OtaError::UnsafePath(format!(
                "refusing symlink {}",
                path.display()
            )));
        }
        Err(e) => return Err(OtaError::Io(format!("open {}: {e}", path.display()))),
    };
    let meta = file
        .metadata()
        .map_err(|e| OtaError::Io(format!("stat {}: {e}", path.display())))?;
    if !meta.file_type().is_file() {
        return Err(OtaError::UnsafePath(format!(
            "refusing non-regular file {}",
            path.display()
        )));
    }

    let mut buf = Vec::with_capacity(MAX_LAST_BOOT_ERROR_BYTES.min(meta.len() as usize));
    file.take(MAX_LAST_BOOT_ERROR_BYTES as u64)
        .read_to_end(&mut buf)
        .map_err(|e| OtaError::Io(format!("read {}: {e}", path.display())))?;
    let trimmed = String::from_utf8_lossy(&buf).trim().to_string();
    Ok((!trimmed.is_empty()).then_some(trimmed))
}

/// Remove `<persist_root>/last-boot-error.txt` safely after verifying neither `persist_root` nor
/// `last-boot-error.txt` is a symlink. Returns `Ok(true)` if removed or `Ok(false)` if absent.
pub fn clear_last_boot_error(persist_root: &Path) -> Result<bool, OtaError> {
    if !check_real_dir_nofollow(persist_root, true)? {
        return Ok(false);
    }

    let path = persist_root.join(LAST_BOOT_ERROR_FILENAME);
    match fs::symlink_metadata(&path) {
        Ok(m) => {
            if m.file_type().is_symlink() || !m.file_type().is_file() {
                return Err(OtaError::UnsafePath(format!(
                    "refusing symlink or non-regular file {}",
                    path.display()
                )));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(OtaError::Io(format!("lstat {}: {e}", path.display()))),
    }

    fs::remove_file(&path).map_err(|e| OtaError::Io(format!("remove {}: {e}", path.display())))?;
    fsync_dir(persist_root)
        .map_err(|e| OtaError::Io(format!("fsync {}: {e}", persist_root.display())))?;
    Ok(true)
}

fn check_not_cancelled(cancel: Option<&AtomicBool>) -> Result<(), OtaError> {
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(OtaError::Cancelled);
    }
    Ok(())
}

fn open_bounded_zip(zip_path: &Path) -> Result<ZipArchive<File>, OtaError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(zip_path)
        .map_err(|e| {
            if e.raw_os_error() == Some(libc::ELOOP) {
                OtaError::UnsafePath(format!("refusing symlink {}", zip_path.display()))
            } else {
                OtaError::Io(format!("open {}: {e}", zip_path.display()))
            }
        })?;
    let meta = file
        .metadata()
        .map_err(|e| OtaError::Io(format!("stat {}: {e}", zip_path.display())))?;
    if !meta.file_type().is_file() {
        return Err(OtaError::UnsafePath(format!(
            "refusing non-regular file {}",
            zip_path.display()
        )));
    }
    if meta.len() > MAX_STAGED_UPDATE_ZIP_BYTES {
        return Err(OtaError::BudgetExceeded {
            total_bytes: meta.len(),
            limit: MAX_STAGED_UPDATE_ZIP_BYTES,
        });
    }
    ZipArchive::new(file).map_err(|e| OtaError::InvalidZip(e.to_string()))
}

fn plan_zip_extraction(archive: &ZipArchive<File>) -> Result<Vec<(usize, String)>, OtaError> {
    let count = archive.len();
    if count == 0 {
        return Err(OtaError::InvalidZip("ZIP archive is empty".to_string()));
    }
    if count > MAX_STAGED_ZIP_ENTRIES {
        return Err(OtaError::InvalidZip(format!(
            "ZIP archive has {count} entries (max {MAX_STAGED_ZIP_ENTRIES})"
        )));
    }

    let mut raw_entries: Vec<(usize, String, bool)> = Vec::with_capacity(count);
    let mut declared_total = 0u64;

    for idx in 0..count {
        let entry = archive
            .by_index_data(idx)
            .map_err(|e| OtaError::InvalidZip(e.to_string()))?;
        if entry.encrypted() {
            return Err(OtaError::InvalidZip(
                "encrypted ZIP entries are unsupported".to_string(),
            ));
        }
        if entry.is_symlink() {
            return Err(OtaError::UnsafePath(
                "refusing symlink entry in update ZIP".to_string(),
            ));
        }
        let is_dir = entry.is_dir();
        if let Some(mode) = entry.unix_mode() {
            let ft = mode & UNIX_S_IFMT;
            let allowed =
                ft == 0 || (is_dir && ft == UNIX_S_IFDIR) || (!is_dir && ft == UNIX_S_IFREG);
            if !allowed {
                return Err(OtaError::UnsafePath(format!(
                    "refusing non-regular ZIP entry mode 0{mode:o}"
                )));
            }
        }
        let name = entry
            .name()
            .map_err(|e| OtaError::InvalidZip(format!("invalid entry filename: {e}")))?
            .into_owned();
        let trimmed = if is_dir {
            name.trim_end_matches('/')
        } else {
            name.as_str()
        };
        validate_safe_rel_path(trimmed)?;
        if !is_dir {
            declared_total = declared_total.saturating_add(entry.size());
            if declared_total > MAX_STAGED_UNCOMPRESSED_BYTES {
                return Err(OtaError::BudgetExceeded {
                    total_bytes: declared_total,
                    limit: MAX_STAGED_UNCOMPRESSED_BYTES,
                });
            }
        }
        raw_entries.push((idx, trimmed.to_string(), is_dir));
    }

    let wrapper = detect_single_wrapper_dir(&raw_entries);
    let mut planned = Vec::with_capacity(raw_entries.len());
    let mut seen_paths = BTreeSet::new();
    let mut has_manifest = false;

    for (idx, path, is_dir) in raw_entries {
        if is_dir {
            continue;
        }
        let rel = match wrapper.as_deref() {
            Some(prefix) => path
                .strip_prefix(prefix)
                .and_then(|s| s.strip_prefix('/'))
                .ok_or_else(|| OtaError::UnsafePath(path.clone()))?
                .to_string(),
            None => path,
        };
        validate_safe_rel_path(&rel)?;
        if !seen_paths.insert(rel.clone()) {
            return Err(OtaError::DuplicateAsset(format!(
                "duplicate ZIP entry {rel:?}"
            )));
        }
        if rel == "cmu-boot.toml" || rel == "boot/cmu-boot.toml" {
            has_manifest = true;
        }
        planned.push((idx, rel));
    }

    if planned.is_empty() {
        return Err(OtaError::InvalidZip(
            "ZIP archive contains zero files".to_string(),
        ));
    }
    if !has_manifest {
        return Err(OtaError::IncompleteBootBundle(
            "missing cmu-boot.toml (or boot/cmu-boot.toml) in archive".to_string(),
        ));
    }
    Ok(planned)
}

fn detect_single_wrapper_dir(entries: &[(usize, String, bool)]) -> Option<String> {
    let mut common_top: Option<&str> = None;
    let mut any_nested_file = false;
    for (_, path, is_dir) in entries {
        let (top, rest) = match path.split_once('/') {
            Some((t, r)) => (t, Some(r)),
            None => (path.as_str(), None),
        };
        if !*is_dir && rest.is_none() {
            // A file lives directly at the archive root: no wrapper directory to strip.
            return None;
        }
        if !*is_dir && rest.is_some() {
            any_nested_file = true;
        }
        match common_top {
            None => common_top = Some(top),
            Some(prev) if prev != top => return None,
            Some(_) => {}
        }
    }
    // Never strip a top-level `boot/` directory so flat `boot/cmu-boot.toml` archives stay intact.
    if any_nested_file && common_top != Some("boot") {
        common_top.map(str::to_string)
    } else {
        None
    }
}

fn extract_planned_files(
    archive: &mut ZipArchive<File>,
    plan: &[(usize, String)],
    tmp_dir: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<u64, OtaError> {
    let mut total_written = 0u64;
    let mut touched_dirs = BTreeSet::new();
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];

    for (idx, rel_path) in plan {
        check_not_cancelled(cancel)?;
        let dst = tmp_dir.join(rel_path);
        ensure_parent_dirs_nofollow(tmp_dir, rel_path, &mut touched_dirs)?;

        let mut out_file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&dst)
            .map_err(|e| OtaError::Io(format!("create `{rel_path}`: {e}")))?;
        out_file
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| OtaError::Io(format!("fchmod 0600 `{rel_path}`: {e}")))?;

        let mut entry = archive
            .by_index(*idx)
            .map_err(|e| OtaError::InvalidZip(format!("read `{rel_path}`: {e}")))?;
        loop {
            check_not_cancelled(cancel)?;
            let n = entry.read(&mut buf).map_err(|e| {
                if e.kind() == io::ErrorKind::InvalidData {
                    OtaError::InvalidZip(format!("corrupt ZIP entry `{rel_path}`: {e}"))
                } else {
                    OtaError::Io(format!("decompress `{rel_path}`: {e}"))
                }
            })?;
            if n == 0 {
                break;
            }
            total_written = total_written.saturating_add(n as u64);
            if total_written > MAX_STAGED_UNCOMPRESSED_BYTES {
                return Err(OtaError::BudgetExceeded {
                    total_bytes: total_written,
                    limit: MAX_STAGED_UNCOMPRESSED_BYTES,
                });
            }
            out_file
                .write_all(&buf[..n])
                .map_err(|e| map_extract_write_err(tmp_dir, rel_path, "write", total_written, e))?;
        }
        check_not_cancelled(cancel)?;
        out_file
            .flush()
            .map_err(|e| map_extract_write_err(tmp_dir, rel_path, "flush", total_written, e))?;
        fsync_file(&out_file)
            .map_err(|e| map_extract_write_err(tmp_dir, rel_path, "fsync", total_written, e))?;
    }

    for dir in touched_dirs {
        check_not_cancelled(cancel)?;
        fsync_dir(&dir).map_err(|e| OtaError::Io(format!("fsync {}: {e}", dir.display())))?;
    }
    Ok(total_written)
}

fn map_extract_write_err(
    tmp_dir: &Path,
    rel_path: &str,
    op: &str,
    required_bytes: u64,
    err: io::Error,
) -> OtaError {
    if err.raw_os_error() == Some(libc::ENOSPC) {
        OtaError::InsufficientSpace {
            available_bytes: available_fs_bytes(tmp_dir).unwrap_or(0),
            required_bytes,
        }
    } else {
        OtaError::Io(format!("{op} `{rel_path}`: {err}"))
    }
}

fn ensure_parent_dirs_nofollow(
    root: &Path,
    rel_path: &str,
    touched: &mut BTreeSet<PathBuf>,
) -> Result<(), OtaError> {
    let parts: Vec<&str> = rel_path.split('/').collect();
    let mut cur = root.to_path_buf();
    for seg in &parts[..parts.len().saturating_sub(1)] {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(m) => {
                if m.file_type().is_symlink() || !m.file_type().is_dir() {
                    return Err(OtaError::UnsafePath(format!(
                        "refusing symlink or non-directory {}",
                        cur.display()
                    )));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                create_secure_stage_dir(&cur)?;
            }
            Err(e) => return Err(OtaError::Io(format!("lstat {}: {e}", cur.display()))),
        }
        touched.insert(cur.clone());
    }
    Ok(())
}

fn check_real_dir_nofollow(dir: &Path, allow_missing: bool) -> Result<bool, OtaError> {
    match fs::symlink_metadata(dir) {
        Ok(m) if !m.file_type().is_symlink() && m.file_type().is_dir() => Ok(true),
        Ok(_) => Err(OtaError::UnsafePath(format!(
            "refusing symlink or non-directory {}",
            dir.display()
        ))),
        Err(e) if allow_missing && e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(OtaError::Io(format!("lstat {}: {e}", dir.display()))),
    }
}

fn available_fs_bytes(dir: &Path) -> Result<u64, OtaError> {
    let c_path = CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| OtaError::Io("persist path contains NUL".to_string()))?;
    // SAFETY: `statvfs` populates a zeroed `libc::statvfs` for a valid NUL-terminated path.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return Err(OtaError::Io(format!(
            "statvfs {}: {}",
            dir.display(),
            io::Error::last_os_error()
        )));
    }
    let frsize = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    Ok((stat.f_bavail as u64).saturating_mul(frsize))
}

fn remove_dir_if_real_nofollow(path: &Path) -> Result<(), OtaError> {
    if check_real_dir_nofollow(path, true)? {
        fs::remove_dir_all(path)
            .map_err(|e| OtaError::Io(format!("remove {}: {e}", path.display())))?;
    }
    Ok(())
}

fn swap_staged_update_dir(persist_root: &Path, tmp_dir: &Path) -> Result<PathBuf, OtaError> {
    let dst_dir = persist_root.join(STAGED_UPDATE_DIRNAME);
    let prev_dir = persist_root.join(STAGED_PREV_DIRNAME);

    remove_dir_if_real_nofollow(&prev_dir)?;

    let moved_prev = if check_real_dir_nofollow(&dst_dir, true)? {
        fs::rename(&dst_dir, &prev_dir).map_err(|e| {
            OtaError::Io(format!(
                "backup rename {} -> {}: {e}",
                dst_dir.display(),
                prev_dir.display()
            ))
        })?;
        true
    } else {
        false
    };

    if let Err(e) = fs::rename(tmp_dir, &dst_dir) {
        if moved_prev {
            let _ = fs::rename(&prev_dir, &dst_dir);
        }
        return Err(OtaError::Io(format!(
            "atomic swap {} -> {}: {e}",
            tmp_dir.display(),
            dst_dir.display()
        )));
    }

    fsync_dir(persist_root)
        .map_err(|e| OtaError::Io(format!("fsync {}: {e}", persist_root.display())))?;
    if moved_prev {
        let _ = fs::remove_dir_all(&prev_dir);
        let _ = fsync_dir(persist_root);
    }
    Ok(dst_dir)
}
