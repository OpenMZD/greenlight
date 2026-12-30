// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded away-from-home `p4` diagnostic upload queue (`/var/lib/mzd/diag-queue/`),
//! strictly sibling to `/var/lib/mzd/guest/` (NEVER inside `<state_dir>`), gated on
//! `p4_rw_ready && !live_usb`, with `0700` `O_NOFOLLOW`, atomic write, 64 MiB free floor,
//! and FIFO oldest eviction (max 5 bundles / 4 MiB total).

use super::LogBundleError;
use crate::wifi::ensure_secure_dir;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

/// Canonical `p4` away-from-home diagnostic queue directory (sibling to `/var/lib/mzd/guest/`).
pub const DEFAULT_DIAG_QUEUE_DIR: &str = "/var/lib/mzd/diag-queue";

/// Maximum number of queued bundles retained on `p4` when away from home.
pub const DEFAULT_MAX_QUEUED_BUNDLES: usize = 5;

/// Maximum combined bytes retained across all queued bundles on `p4` (4 MiB).
pub const DEFAULT_MAX_QUEUE_TOTAL_BYTES: u64 = 4 * 1024 * 1024;

/// Minimum free space that must remain on the backing filesystem after queueing (64 MiB).
pub const DEFAULT_MIN_QUEUE_FREE_BYTES: u64 = 64 * 1024 * 1024;

static QUEUE_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Runtime write gate protecting `p4` eMMC and Live-USB Try mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiagQueueGate {
    pub p4_rw_ready: bool,
    pub live_usb: bool,
}

impl DiagQueueGate {
    pub fn is_writable(self) -> bool {
        self.p4_rw_ready && !self.live_usb
    }
}

/// Configuration for [`DiagQueue`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagQueueConfig {
    pub queue_dir: PathBuf,
    pub max_bundles: usize,
    pub max_total_bytes: u64,
    pub min_free_bytes: u64,
}

impl Default for DiagQueueConfig {
    fn default() -> Self {
        Self {
            queue_dir: PathBuf::from(DEFAULT_DIAG_QUEUE_DIR),
            max_bundles: DEFAULT_MAX_QUEUED_BUNDLES,
            max_total_bytes: DEFAULT_MAX_QUEUE_TOTAL_BYTES,
            min_free_bytes: DEFAULT_MIN_QUEUE_FREE_BYTES,
        }
    }
}

/// Metadata for a single queued `.tar.gz` bundle waiting on `p4`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedBundle {
    pub filename: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub mtime_secs: u64,
}

/// Outcome of an away-from-home enqueue operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueEnqueueResult {
    pub path: PathBuf,
    pub evicted_files: Vec<String>,
}

/// Bounded FIFO away-from-home diagnostic bundle queue on `p4`.
#[derive(Debug, Clone)]
pub struct DiagQueue {
    config: DiagQueueConfig,
}

impl Default for DiagQueue {
    fn default() -> Self {
        Self::new(DiagQueueConfig::default())
    }
}

impl DiagQueue {
    pub fn new(config: DiagQueueConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &DiagQueueConfig {
        &self.config
    }

    /// Enforce that `queue_dir` is strictly outside `guest_state_dir` (sibling invariant).
    pub fn assert_outside_guest_dir(&self, guest_state_dir: &Path) -> Result<(), LogBundleError> {
        if self.config.queue_dir == guest_state_dir
            || self.config.queue_dir.starts_with(guest_state_dir)
        {
            return Err(LogBundleError::QueuePolicy(format!(
                "diag queue dir {} must be a sibling outside guest state dir {}",
                self.config.queue_dir.display(),
                guest_state_dir.display()
            )));
        }
        Ok(())
    }

    /// Enqueue a compressed `.tar.gz` bundle onto `p4` after an away-from-home upload miss.
    ///
    /// Enforces `p4_rw_ready && !live_usb`, `0700` non-symlink directory, FIFO oldest eviction
    /// (`max_bundles` & `max_total_bytes`), `>= min_free_bytes` free floor via `statvfs`, and
    /// atomic `.tmp -> fsync -> rename -> fsync(dir)`.
    pub fn enqueue(
        &self,
        gate: DiagQueueGate,
        filename: &str,
        gz_bytes: &[u8],
    ) -> Result<QueueEnqueueResult, LogBundleError> {
        if !gate.is_writable() {
            return Err(LogBundleError::QueueBlocked(format!(
                "diag queue writes blocked (p4_rw_ready={}, live_usb={})",
                gate.p4_rw_ready, gate.live_usb
            )));
        }
        validate_bundle_filename(filename)?;
        let incoming_len = gz_bytes.len() as u64;
        if incoming_len == 0 || incoming_len > self.config.max_total_bytes {
            return Err(LogBundleError::QueuePolicy(format!(
                "bundle size {incoming_len} outside 1..={} byte queue limit",
                self.config.max_total_bytes
            )));
        }
        if self.config.max_bundles == 0 {
            return Err(LogBundleError::QueuePolicy(
                "max_bundles must be >= 1".to_string(),
            ));
        }

        ensure_secure_dir(&self.config.queue_dir)
            .map_err(|e| LogBundleError::Io(format!("secure queue dir: {e}")))?;

        let existing = self.list_queued()?;
        let total_bytes: u64 = existing.iter().map(|b| b.size_bytes).sum();

        // Plan FIFO oldest eviction BEFORE unlinking anything, and verify free-space feasibility
        // so older drive bundles are NEVER destroyed when the filesystem cannot meet the free floor.
        let mut keep_count = existing.len();
        let mut keep_bytes = total_bytes;
        let mut evict_count = 0usize;
        let mut planned_freed_bytes = 0u64;
        while evict_count < existing.len()
            && (keep_count >= self.config.max_bundles
                || keep_bytes.saturating_add(incoming_len) > self.config.max_total_bytes)
        {
            let sz = existing[evict_count].size_bytes;
            keep_count -= 1;
            keep_bytes = keep_bytes.saturating_sub(sz);
            planned_freed_bytes = planned_freed_bytes.saturating_add(sz);
            evict_count += 1;
        }

        let avail_before = available_fs_bytes(&self.config.queue_dir)?;
        let required = self.config.min_free_bytes.saturating_add(incoming_len);
        if avail_before.saturating_add(planned_freed_bytes) < required {
            return Err(LogBundleError::InsufficientFreeSpace {
                available_bytes: avail_before,
                required_bytes: required,
            });
        }

        let mut evicted_files = Vec::new();
        for oldest in existing.into_iter().take(evict_count) {
            if fs::remove_file(&oldest.path).is_ok() {
                evicted_files.push(oldest.filename);
            } else {
                break;
            }
        }

        // Re-verify live available space after planned eviction before allocating the new bundle.
        let avail = available_fs_bytes(&self.config.queue_dir)?;
        if avail < required {
            return Err(LogBundleError::InsufficientFreeSpace {
                available_bytes: avail,
                required_bytes: required,
            });
        }

        let seq = QUEUE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = self
            .config
            .queue_dir
            .join(format!(".{filename}.tmp.{}.{seq}", std::process::id()));
        let dst_path = self.config.queue_dir.join(filename);
        write_atomic_0600(&tmp_path, &dst_path, &self.config.queue_dir, gz_bytes)?;

        Ok(QueueEnqueueResult {
            path: dst_path,
            evicted_files,
        })
    }

    /// Enumerate queued `.tar.gz` bundles oldest-first (zero disk writes).
    pub fn list_queued(&self) -> Result<Vec<QueuedBundle>, LogBundleError> {
        let meta = match fs::symlink_metadata(&self.config.queue_dir) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(LogBundleError::Io(format!(
                    "stat {}: {e}",
                    self.config.queue_dir.display()
                )));
            }
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(LogBundleError::QueuePolicy(format!(
                "{} is not a real non-symlink directory",
                self.config.queue_dir.display()
            )));
        }

        let rd = fs::read_dir(&self.config.queue_dir).map_err(|e| {
            LogBundleError::Io(format!("readdir {}: {e}", self.config.queue_dir.display()))
        })?;
        let mut out = Vec::new();
        for ent in rd.flatten() {
            let Some(name) = ent.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if validate_bundle_filename(&name).is_err() {
                continue;
            }
            let path = ent.path();
            let Ok(fmeta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if fmeta.file_type().is_symlink() || !fmeta.file_type().is_file() {
                continue;
            }
            let mtime_secs = fmeta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            out.push(QueuedBundle {
                filename: name,
                path,
                size_bytes: fmeta.len(),
                mtime_secs,
            });
        }
        out.sort_by(|a, b| {
            a.mtime_secs
                .cmp(&b.mtime_secs)
                .then_with(|| a.filename.cmp(&b.filename))
        });
        Ok(out)
    }

    /// Read a queued `.tar.gz` bundle with `O_NOFOLLOW | O_CLOEXEC` and strict size bound.
    pub fn read_bundle(&self, filename: &str) -> Result<Vec<u8>, LogBundleError> {
        validate_bundle_filename(filename)?;
        let path = self.config.queue_dir.join(filename);
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
            .map_err(|e| LogBundleError::Io(format!("open {}: {e}", path.display())))?;
        let meta = f
            .metadata()
            .map_err(|e| LogBundleError::Io(format!("stat {}: {e}", path.display())))?;
        if !meta.file_type().is_file() {
            return Err(LogBundleError::QueuePolicy(format!(
                "{} is not a regular file",
                path.display()
            )));
        }
        let limit = self.config.max_total_bytes;
        let mut buf = Vec::new();
        f.take(limit.saturating_add(1))
            .read_to_end(&mut buf)
            .map_err(|e| LogBundleError::Io(format!("read {}: {e}", path.display())))?;
        if buf.len() as u64 > limit {
            return Err(LogBundleError::QueuePolicy(format!(
                "{} exceeds {limit} byte limit",
                path.display()
            )));
        }
        Ok(buf)
    }

    /// Delete a queued bundle strictly AFTER confirmed HTTP 2xx upload.
    pub fn remove_confirmed(
        &self,
        gate: DiagQueueGate,
        filename: &str,
    ) -> Result<bool, LogBundleError> {
        if !gate.is_writable() {
            return Ok(false);
        }
        validate_bundle_filename(filename)?;
        let path = self.config.queue_dir.join(filename);
        match fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_file() && !m.file_type().is_symlink() => {
                fs::remove_file(&path)
                    .map_err(|e| LogBundleError::Io(format!("unlink {}: {e}", path.display())))?;
                sync_dir_best_effort(&self.config.queue_dir);
                Ok(true)
            }
            Ok(_) => Err(LogBundleError::QueuePolicy(format!(
                "refusing to unlink non-regular entry {}",
                path.display()
            ))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(LogBundleError::Io(format!("stat {}: {e}", path.display()))),
        }
    }
}

/// Validate a safe single-component `.tar.gz` filename.
pub fn validate_bundle_filename(name: &str) -> Result<(), LogBundleError> {
    if name.is_empty()
        || name.len() > 128
        || name.starts_with('.')
        || !name.ends_with(".tar.gz")
        || name.contains("..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(LogBundleError::QueuePolicy(format!(
            "invalid bundle filename {name:?}"
        )));
    }
    Ok(())
}

fn available_fs_bytes(dir: &Path) -> Result<u64, LogBundleError> {
    let c_path = CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| LogBundleError::Io("queue path contains NUL".to_string()))?;
    // SAFETY: `statvfs` writes into a zeroed `libc::statvfs` struct for a valid NUL-terminated path.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return Err(LogBundleError::Io(format!(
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

fn write_atomic_0600(
    tmp_path: &Path,
    dst_path: &Path,
    parent_dir: &Path,
    bytes: &[u8],
) -> Result<(), LogBundleError> {
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(tmp_path)
        .map_err(|e| LogBundleError::Io(format!("create {}: {e}", tmp_path.display())))?;

    let write_step = (|| -> io::Result<()> {
        f.set_permissions(fs::Permissions::from_mode(0o600))?;
        f.write_all(bytes)?;
        f.flush()?;
        sync_file_strict(&f)?;
        Ok(())
    })();
    if let Err(e) = write_step {
        drop(f);
        let _ = fs::remove_file(tmp_path);
        return Err(LogBundleError::Io(format!(
            "write {}: {e}",
            tmp_path.display()
        )));
    }
    drop(f);

    if let Err(e) = fs::rename(tmp_path, dst_path) {
        let _ = fs::remove_file(tmp_path);
        return Err(LogBundleError::Io(format!(
            "rename {} -> {}: {e}",
            tmp_path.display(),
            dst_path.display()
        )));
    }
    sync_dir_best_effort(parent_dir);
    Ok(())
}

fn sync_dir_best_effort(dir: &Path) {
    if let Ok(dir_fd) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(dir)
    {
        let _ = sync_file_strict(&dir_fd);
    }
}

fn sync_file_strict(file: &File) -> io::Result<()> {
    match file.sync_all() {
        Ok(()) => Ok(()),
        Err(e) if is_fullfsync_unsupported(&e) => loop {
            // SAFETY: `file.as_raw_fd()` is a valid open descriptor owned by `file`.
            let rc = unsafe { libc::fsync(file.as_raw_fd()) };
            if rc == 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        },
        Err(e) => Err(e),
    }
}

#[allow(unreachable_patterns)]
fn is_fullfsync_unsupported(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::EINVAL) | Some(libc::ENOTSUP) | Some(libc::EOPNOTSUPP)
    )
}
