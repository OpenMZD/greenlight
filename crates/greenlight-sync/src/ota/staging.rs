//! RAM-first streaming OTA staging (`O_NOFOLLOW | O_EXCL | 0600`) and atomic file/dir sync helpers.

use super::manifest::{
    MAX_MANIFEST_ENVELOPE_BYTES, OtaAssetKind, OtaError, OtaManifest, OtaVerifyPolicy,
    SignedOtaEnvelope, TrustedKeyring, validate_https_url, verify_signed_envelope,
};
use super::transport::OtaTransport;
use crate::crypto::{Sha256, Sha256Digest};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Streaming I/O chunk size (64 KiB) to keep peak RAM tiny on 1 GiB DDR3 CMU.
pub(super) const STREAM_CHUNK_BYTES: usize = 64 * 1024;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// A single asset downloaded and SHA-256-verified inside the RAM staging directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedAsset {
    pub kind: OtaAssetKind,
    pub rel_path: String,
    pub staged_path: PathBuf,
    pub size_bytes: u64,
    pub sha256: Sha256Digest,
}

/// Complete Ed25519 + SHA-256 verified release staged in RAM (`/dev/shm/greenlight-ota-stage`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedRelease {
    pub manifest: OtaManifest,
    pub stage_dir: PathBuf,
    pub assets: Vec<StagedAsset>,
    pub total_bytes: u64,
}

/// RAII cleanup guard that deletes `dir` on any early return or panic unless disarmed.
pub(super) struct StageDirGuard<'a> {
    pub(super) dir: &'a Path,
    pub(super) armed: bool,
}

impl Drop for StageDirGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(self.dir);
        }
    }
}

/// RAII cleanup guard that unlinks a unique temporary file on error unless disarmed after rename.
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

/// Streaming writer that hashes every byte via SHA-256 and enforces a strict byte cap while writing.
struct BoundedHashingWriter<W: Write> {
    inner: W,
    hasher: Sha256,
    written: u64,
    max_bytes: u64,
    overflowed: bool,
}

impl<W: Write> BoundedHashingWriter<W> {
    fn new(inner: W, max_bytes: u64) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
            written: 0,
            max_bytes,
            overflowed: false,
        }
    }

    fn finish(mut self) -> io::Result<(W, Sha256Digest, u64)> {
        self.inner.flush()?;
        Ok((self.inner, self.hasher.finalize(), self.written))
    }
}

impl<W: Write> Write for BoundedHashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let next = self.written.saturating_add(buf.len() as u64);
        if next > self.max_bytes {
            self.overflowed = true;
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                format!("stream exceeded max_bytes ({})", self.max_bytes),
            ));
        }
        self.inner.write_all(buf)?;
        self.hasher.update(buf);
        self.written = next;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub(super) fn create_secure_stage_dir(dir: &Path) -> Result<(), OtaError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| OtaError::Io(format!("mkdir {}: {e}", dir.display())))?;
    let fd = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(dir)
        .map_err(|e| OtaError::Io(format!("open dir {}: {e}", dir.display())))?;
    fd.set_permissions(fs::Permissions::from_mode(0o700))
        .map_err(|e| OtaError::Io(format!("chmod 0700 {}: {e}", dir.display())))?;
    Ok(())
}

/// Phase 1: Fetch, Ed25519-verify, stream-download, and SHA-256-verify an OTA release into RAM staging.
///
/// Safe to execute during post-drive VIP power hold AFTER external SD/USB loses power at 0.41 s.
/// Creates `ram_stage_dir` with `0700` permissions, stages assets via `O_NOFOLLOW | O_EXCL | 0600`
/// using streaming 64 KiB hashing, and cleans up `ram_stage_dir` via an RAII drop-guard on ANY failure.
pub fn stage_verified_release_in_ram(
    manifest_url: &str,
    ram_stage_dir: &Path,
    keyring: &TrustedKeyring,
    policy: &OtaVerifyPolicy,
    transport: &mut dyn OtaTransport,
) -> Result<StagedRelease, OtaError> {
    validate_https_url(manifest_url)?;

    let raw_env = transport.fetch_bytes(manifest_url, MAX_MANIFEST_ENVELOPE_BYTES)?;
    if raw_env.len() as u64 > MAX_MANIFEST_ENVELOPE_BYTES {
        return Err(OtaError::BudgetExceeded {
            total_bytes: raw_env.len() as u64,
            limit: MAX_MANIFEST_ENVELOPE_BYTES,
        });
    }
    let envelope: SignedOtaEnvelope =
        serde_json::from_slice(&raw_env).map_err(|e| OtaError::Json(e.to_string()))?;
    let manifest = verify_signed_envelope(&envelope, keyring, policy)?;

    let _ = fs::remove_dir_all(ram_stage_dir);
    create_secure_stage_dir(ram_stage_dir)?;
    let mut stage_guard = StageDirGuard {
        dir: ram_stage_dir,
        armed: true,
    };

    let mut staged = Vec::with_capacity(manifest.assets.len());
    let mut total_bytes = 0u64;

    for asset in &manifest.assets {
        let expected_digest = Sha256Digest::from_hex(&asset.sha256)?;
        let dst = ram_stage_dir.join(&asset.rel_path);
        if let Some(parent) = dst.parent()
            && parent != ram_stage_dir
        {
            create_secure_stage_dir(parent)?;
        }

        let dst_file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&dst)
            .map_err(|e| OtaError::Io(format!("create staged {}: {e}", dst.display())))?;
        dst_file
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| OtaError::Io(format!("fchmod 0600 {}: {e}", dst.display())))?;

        let mut writer = BoundedHashingWriter::new(dst_file, asset.size_bytes);
        if let Err(e) = transport.fetch_to_writer(&asset.url, asset.size_bytes, &mut writer) {
            if writer.overflowed {
                return Err(OtaError::BudgetExceeded {
                    total_bytes: asset.size_bytes.saturating_add(1),
                    limit: asset.size_bytes,
                });
            }
            return Err(e);
        }

        let (_file, actual_digest, actual_len) = writer
            .finish()
            .map_err(|e| OtaError::Io(format!("flush staged {}: {e}", dst.display())))?;
        if actual_len != asset.size_bytes {
            return Err(OtaError::SizeMismatch {
                rel_path: asset.rel_path.clone(),
                expected: asset.size_bytes,
                actual: actual_len,
            });
        }
        if !actual_digest.ct_eq(&expected_digest) {
            return Err(OtaError::HashMismatch {
                rel_path: asset.rel_path.clone(),
                expected: expected_digest.to_hex(),
                actual: actual_digest.to_hex(),
            });
        }

        total_bytes = total_bytes.saturating_add(asset.size_bytes);
        staged.push(StagedAsset {
            kind: asset.kind,
            rel_path: asset.rel_path.clone(),
            staged_path: dst,
            size_bytes: asset.size_bytes,
            sha256: actual_digest,
        });
    }

    stage_guard.armed = false;
    Ok(StagedRelease {
        manifest,
        stage_dir: ram_stage_dir.to_path_buf(),
        assets: staged,
        total_bytes,
    })
}

fn unique_tmp_path(dir: &Path, filename: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("{filename}.tmp.{}.{seq}", std::process::id()))
}

pub fn atomic_write_sync(dir: &Path, filename: &str, bytes: &[u8]) -> Result<(), OtaError> {
    let tmp = unique_tmp_path(dir, filename);
    let dst = dir.join(filename);
    let mut tmp_guard = TempFileGuard {
        path: tmp.clone(),
        armed: true,
    };

    {
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&tmp)
            .map_err(|e| OtaError::Io(e.to_string()))?;
        f.write_all(bytes)
            .map_err(|e| OtaError::Io(e.to_string()))?;
        f.flush().map_err(|e| OtaError::Io(e.to_string()))?;
        fsync_file(&f).map_err(|e| OtaError::Io(e.to_string()))?;
    }

    fs::rename(&tmp, &dst).map_err(|e| OtaError::Io(e.to_string()))?;
    tmp_guard.armed = false;
    fsync_dir(dir).map_err(|e| OtaError::Io(e.to_string()))?;
    Ok(())
}

pub(super) fn fsync_file(file: &File) -> io::Result<()> {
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

pub(super) fn fsync_dir(dir: &Path) -> io::Result<()> {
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
