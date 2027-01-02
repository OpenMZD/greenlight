// SPDX-License-Identifier: GPL-3.0-or-later
//! Atomic single-file `.mzd` Two-Stage update staging onto `p4` (`/var/lib/mzd/staged-update.mzd`,
//! i.e. `p4:/mzd-boot/persist/mzd/staged-update.mzd`) and Stage 2 `last-boot-error.txt` helpers.
//!
//! Single-verifier architecture: this module enforces `O_NOFOLLOW` hygiene, upfront `p4`
//! free-space math for tight EU `512 MiB` partitions, bounded size (`<= 64 MiB`), ZIP local-file
//! magic (`PK\x03\x04`), durable `fsync`, and single-`rename(2)` atomic placement. Authoritative
//! `manifest.toml` schema v2 and SHA-256 verification live exclusively in Layer-1 `mzdd` ->
//! `/bin/mzd-boot verify-bundle --bundle <file.mzd> --json`.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Canonical Layer-1 `p4:/mzd-boot/persist/mzd` bind-mount root inside Greenlight OS.
pub const DEFAULT_MZD_PERSIST_DIR: &str = "/var/lib/mzd";

/// Single-file `.mzd` bundle filename staged under `<persist_root>` for Layer-1 `mzdd`
/// (`p4:/mzd-boot/persist/mzd/staged-update.mzd`).
pub const STAGED_UPDATE_FILENAME: &str = "staged-update.mzd";

/// Prefix for in-flight temporary `.mzd` staging files on `<persist_root>`.
pub const STAGED_UPDATE_TMP_PREFIX: &str = ".staged-update.mzd.tmp.";

/// Stage 2 boot/update failure report written by `mzd-boot` on `p4`.
pub const LAST_BOOT_ERROR_FILENAME: &str = "last-boot-error.txt";

/// Hard read cap matching Stage 2 `mzd-boot`'s 4 KiB report ceiling.
pub const MAX_LAST_BOOT_ERROR_BYTES: usize = 4096;

/// Maximum accepted single-file `.mzd` update upload size (64 MiB).
pub const MAX_STAGED_UPDATE_MZD_BYTES: u64 = 64 * 1024 * 1024;

/// ZIP local file header magic (`PK\x03\x04`) required at offset 0 of every `.mzd` bundle.
pub const MZD_ZIP_MAGIC: [u8; 4] = [0x50, 0x4b, 0x03, 0x04];

/// Conservative expansion ratio from a Zstd-19 compressed `.mzd` bundle to its uncompressed
/// `p4:/mzd-boot/os.next/` tree (rootfs + kernel + DTB + early-init).
pub const ESTIMATED_UNCOMPRESSED_OS_RATIO: u64 = 3;

/// Extra `p4` ext4/journal headroom required above `staged.mzd + estimated_uncompressed_os` (32 MiB).
pub const STAGED_UPDATE_SPACE_MARGIN_BYTES: u64 = 32 * 1024 * 1024;

const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const MIB: u64 = 1024 * 1024;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Errors produced while staging a single-file `.mzd` update or reading/clearing `last-boot-error.txt`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OtaError {
    #[error("unsafe update path: {0}")]
    UnsafePath(String),
    #[error("update bundle ({total_bytes} bytes) exceeds {limit} byte limit")]
    BudgetExceeded { total_bytes: u64, limit: u64 },
    #[error("invalid .mzd update bundle: {0}")]
    InvalidBundle(String),
    #[error(
        "Not enough free space on car storage ({} MB available, {} MB needed for update and safe rollback). Free space by uploading or clearing diagnostics, or install via a USB drive instead.",
        available_bytes / MIB,
        required_bytes.div_ceil(MIB)
    )]
    InsufficientSpace {
        available_bytes: u64,
        required_bytes: u64,
    },
    #[error("update operation cancelled")]
    Cancelled,
    #[error("update I/O error: {0}")]
    Io(String),
}

/// Receipt returned after atomically staging a single-file `.mzd` update at
/// `<persist_root>/staged-update.mzd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedBundleReceipt {
    pub staged_path: PathBuf,
    pub total_bytes: u64,
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Compute the free bytes required on `p4` BEFORE accepting an `.mzd` upload of `mzd_bytes`:
/// `staged.mzd + estimated uncompressed OS (3x) + 32 MiB` margin.
///
/// Because `statvfs(persist_root)` already accounts for live `p4:/mzd-boot/os/` and
/// `p4:/mzd-boot/persist/`, enforcing this floor upfront ensures `os/` + `os.next/` +
/// `staged-update.mzd` + `persist/` fit simultaneously on tight EU `512 MiB` `p4` partitions
/// instead of failing mid-Stage-2 with `ENOSPC`.
pub const fn required_p4_free_bytes_for_mzd(mzd_bytes: u64) -> u64 {
    mzd_bytes
        .saturating_add(mzd_bytes.saturating_mul(ESTIMATED_UNCOMPRESSED_OS_RATIO))
        .saturating_add(STAGED_UPDATE_SPACE_MARGIN_BYTES)
}

/// Atomically copy and stage a downloaded single-file `.mzd` bundle into
/// `<persist_root>/staged-update.mzd`, enforcing the full upfront `p4` free-space budget.
pub fn stage_mzd_update_to_p4(
    mzd_path: &Path,
    persist_root: &Path,
) -> Result<StagedBundleReceipt, OtaError> {
    stage_mzd_update_to_p4_with_options(mzd_path, persist_root, None, None)
}

/// Configurable free-space floor + cooperative `cancel` variant of [`stage_mzd_update_to_p4`].
pub fn stage_mzd_update_to_p4_with_options(
    mzd_path: &Path,
    persist_root: &Path,
    min_free_override: Option<u64>,
    cancel: Option<&AtomicBool>,
) -> Result<StagedBundleReceipt, OtaError> {
    check_not_cancelled(cancel)?;
    reclaim_stale_staged_updates(persist_root)?;

    let mut src_file = open_regular_ro_nofollow(mzd_path)?;
    let src_len = validate_mzd_len_and_magic(&mut src_file, mzd_path)?;
    let required_free =
        min_free_override.unwrap_or_else(|| required_p4_free_bytes_for_mzd(src_len));
    check_staged_update_free_space(persist_root, required_free)?;

    let (tmp_path, mut tmp_file) = create_staged_mzd_temp_file(persist_root)?;
    let mut tmp_guard = TempFileGuard {
        path: tmp_path.clone(),
        armed: true,
    };

    src_file
        .seek(SeekFrom::Start(0))
        .map_err(|e| OtaError::Io(format!("seek {}: {e}", mzd_path.display())))?;
    let mut written = 0u64;
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    loop {
        check_not_cancelled(cancel)?;
        let n = src_file
            .read(&mut buf)
            .map_err(|e| OtaError::Io(format!("read {}: {e}", mzd_path.display())))?;
        if n == 0 {
            break;
        }
        written = written.saturating_add(n as u64);
        if written > MAX_STAGED_UPDATE_MZD_BYTES {
            return Err(OtaError::BudgetExceeded {
                total_bytes: written,
                limit: MAX_STAGED_UPDATE_MZD_BYTES,
            });
        }
        tmp_file
            .write_all(&buf[..n])
            .map_err(|e| map_write_err(persist_root, "write", required_free, e))?;
    }

    let receipt = commit_staged_mzd_temp_file(&tmp_path, tmp_file, persist_root, cancel)?;
    tmp_guard.armed = false;
    Ok(receipt)
}

/// Create a fresh `0600` `O_NOFOLLOW | O_EXCL` read+write temporary `.mzd` staging file inside
/// `persist_root`.
pub(crate) fn create_staged_mzd_temp_file(
    persist_root: &Path,
) -> Result<(PathBuf, File), OtaError> {
    check_real_dir_nofollow(persist_root, false)?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = persist_root.join(format!(
        "{STAGED_UPDATE_TMP_PREFIX}{}.{seq}",
        std::process::id()
    ));
    let file = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .map_err(|e| OtaError::Io(format!("create temporary update file: {e}")))?;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|e| OtaError::Io(format!("fchmod temporary update file: {e}")))?;
    Ok((path, file))
}

/// Validate a completed open temporary `.mzd` file (`4..=64 MiB`, `PK\x03\x04` magic), flush and
/// `fsync` the writable descriptor, and atomically `rename(2)` it into
/// `<persist_root>/staged-update.mzd` + `fsync_dir`.
pub(crate) fn commit_staged_mzd_temp_file(
    tmp_path: &Path,
    mut tmp_file: File,
    persist_root: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<StagedBundleReceipt, OtaError> {
    check_not_cancelled(cancel)?;
    check_real_dir_nofollow(persist_root, false)?;

    tmp_file
        .flush()
        .map_err(|e| map_write_err(persist_root, "flush", STAGED_UPDATE_SPACE_MARGIN_BYTES, e))?;
    let total_bytes = validate_mzd_len_and_magic(&mut tmp_file, tmp_path)?;
    fsync_file(&tmp_file).map_err(|e| {
        map_write_err(
            persist_root,
            "fsync",
            required_p4_free_bytes_for_mzd(total_bytes),
            e,
        )
    })?;
    drop(tmp_file);

    check_not_cancelled(cancel)?;
    let dst_path = persist_root.join(STAGED_UPDATE_FILENAME);
    if let Ok(dst_meta) = fs::symlink_metadata(&dst_path)
        && (dst_meta.file_type().is_symlink() || !dst_meta.file_type().is_file())
    {
        return Err(OtaError::UnsafePath(format!(
            "refusing symlink or non-regular staged target {}",
            dst_path.display()
        )));
    }

    fs::rename(tmp_path, &dst_path).map_err(|e| {
        OtaError::Io(format!(
            "atomic rename {} -> {}: {e}",
            tmp_path.display(),
            dst_path.display()
        ))
    })?;
    fsync_dir(persist_root)
        .map_err(|e| OtaError::Io(format!("fsync {}: {e}", persist_root.display())))?;

    Ok(StagedBundleReceipt {
        staged_path: dst_path,
        total_bytes,
    })
}

/// Validate `persist_root` is a real non-symlink directory and reclaim any stale in-flight
/// `.staged-update.mzd.tmp.*` files and any leftover `staged-update.mzd` strictly before
/// measuring `statvfs` free space.
pub(crate) fn reclaim_stale_staged_updates(persist_root: &Path) -> Result<(), OtaError> {
    check_real_dir_nofollow(persist_root, false)?;
    remove_staged_update_file(persist_root)?;

    let rd = fs::read_dir(persist_root)
        .map_err(|e| OtaError::Io(format!("read_dir {}: {e}", persist_root.display())))?;
    for entry in rd {
        let entry = entry.map_err(|e| OtaError::Io(format!("scan persist dir: {e}")))?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with(STAGED_UPDATE_TMP_PREFIX) {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| OtaError::Io(format!("lstat {}: {e}", path.display())))?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(OtaError::UnsafePath(format!(
                "refusing symlink or non-regular temp file {}",
                path.display()
            )));
        }
        fs::remove_file(&path)
            .map_err(|e| OtaError::Io(format!("remove {}: {e}", path.display())))?;
    }
    Ok(())
}

/// Safely remove `<persist_root>/staged-update.mzd` (refusing symlinks or directories fail-closed).
pub(crate) fn remove_staged_update_file(persist_root: &Path) -> Result<(), OtaError> {
    check_real_dir_nofollow(persist_root, false)?;
    let path = persist_root.join(STAGED_UPDATE_FILENAME);
    match fs::symlink_metadata(&path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(OtaError::UnsafePath(format!(
                    "refusing symlink or non-regular staged update {}",
                    path.display()
                )));
            }
            fs::remove_file(&path)
                .map_err(|e| OtaError::Io(format!("remove {}: {e}", path.display())))?;
            fsync_dir(persist_root)
                .map_err(|e| OtaError::Io(format!("fsync {}: {e}", persist_root.display())))?;
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(OtaError::Io(format!("lstat {}: {e}", path.display()))),
    }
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
    let file = match open_regular_ro_nofollow(&path) {
        Ok(f) => f,
        Err(OtaError::Io(_)) if matches!(fs::symlink_metadata(&path), Err(e) if e.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let meta = file
        .metadata()
        .map_err(|e| OtaError::Io(format!("stat {}: {e}", path.display())))?;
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

fn open_regular_ro_nofollow(path: &Path) -> Result<File, OtaError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| {
            if e.raw_os_error() == Some(libc::ELOOP) {
                OtaError::UnsafePath(format!("refusing symlink {}", path.display()))
            } else {
                OtaError::Io(format!("open {}: {e}", path.display()))
            }
        })?;
    let meta = file
        .metadata()
        .map_err(|e| OtaError::Io(format!("stat {}: {e}", path.display())))?;
    if !meta.file_type().is_file() {
        return Err(OtaError::UnsafePath(format!(
            "refusing non-regular file {}",
            path.display()
        )));
    }
    Ok(file)
}

fn validate_mzd_len_and_magic(file: &mut File, path: &Path) -> Result<u64, OtaError> {
    let meta = file
        .metadata()
        .map_err(|e| OtaError::Io(format!("stat {}: {e}", path.display())))?;
    if !meta.file_type().is_file() {
        return Err(OtaError::UnsafePath(format!(
            "refusing non-regular file {}",
            path.display()
        )));
    }
    let len = meta.len();
    if len > MAX_STAGED_UPDATE_MZD_BYTES {
        return Err(OtaError::BudgetExceeded {
            total_bytes: len,
            limit: MAX_STAGED_UPDATE_MZD_BYTES,
        });
    }
    if len < MZD_ZIP_MAGIC.len() as u64 {
        return Err(OtaError::InvalidBundle(
            "file is too small to be a valid .mzd bundle".to_string(),
        ));
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|e| OtaError::Io(format!("seek {}: {e}", path.display())))?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)
        .map_err(|e| OtaError::Io(format!("read header {}: {e}", path.display())))?;
    if magic != MZD_ZIP_MAGIC {
        return Err(OtaError::InvalidBundle(
            "file is not a valid .mzd bundle (bad header magic)".to_string(),
        ));
    }
    Ok(len)
}

fn map_write_err(dir: &Path, op: &str, required_bytes: u64, err: io::Error) -> OtaError {
    if err.raw_os_error() == Some(libc::ENOSPC) {
        OtaError::InsufficientSpace {
            available_bytes: available_fs_bytes(dir).unwrap_or(0),
            required_bytes,
        }
    } else {
        OtaError::Io(format!("{op} staged update: {err}"))
    }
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

fn fsync_file(file: &File) -> io::Result<()> {
    match file.sync_all() {
        Ok(()) => Ok(()),
        Err(e) if is_fullfsync_unsupported(&e) => {
            // SAFETY: `file.as_raw_fd()` is a valid open file descriptor owned by `file`.
            let rc = unsafe { libc::fsync(file.as_raw_fd()) };
            if rc == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }
        Err(e) => Err(e),
    }
}

fn fsync_dir(dir: &Path) -> io::Result<()> {
    let d = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(dir)?;
    // SAFETY: `d.as_raw_fd()` is a valid open directory fd opened with `O_NOFOLLOW | O_DIRECTORY`.
    let rc = unsafe { libc::fsync(d.as_raw_fd()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[allow(unreachable_patterns)]
fn is_fullfsync_unsupported(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::EINVAL) | Some(libc::ENOTSUP) | Some(libc::EOPNOTSUPP)
    )
}
