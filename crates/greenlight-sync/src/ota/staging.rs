//! RAM-first streaming OTA staging (`O_NOFOLLOW | O_EXCL | 0600`) and atomic A/B `CMUBOOT` commit.

use super::manifest::{
    BootSlot, MAX_MANIFEST_ENVELOPE_BYTES, OtaAssetKind, OtaError, OtaManifest, OtaVerifyPolicy,
    SignedOtaEnvelope, TrustedKeyring, validate_https_url, validate_no_control_chars,
    validate_safe_rel_path, verify_signed_envelope,
};
use super::transport::OtaTransport;
use crate::crypto::{Sha256, Sha256Digest};
use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Streaming I/O chunk size (64 KiB) to avoid doubling peak RAM during staging/commit.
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

/// RAII cleanup guard that deletes `ram_stage_dir` on any early return or panic unless disarmed.
struct StageDirGuard<'a> {
    dir: &'a Path,
    armed: bool,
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

fn create_secure_stage_dir(dir: &Path) -> Result<(), OtaError> {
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

/// Summary of an atomic A/B commit onto the FAT32 `CMUBOOT` partition (`docs/boot-spec.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbCommitResult {
    pub target_slot: BootSlot,
    pub manifest_path: PathBuf,
    pub release_id: String,
    pub version_code: u64,
}

/// Phase 2: Commit a RAM-staged verified boot release onto the **inactive A/B slot** of
/// `cmuboot_dir` and atomically switch `cmu-boot.toml` (`schema = 1`, `max_unsettled_boots = 2`).
///
/// Only called while the removable `CMUBOOT` SD partition is powered and writable (ACC ON
/// in driveway, driver return before sleep, or B+-powered bench). Never writes to internal flash!
///
/// ## Scope of Committed Assets
/// This function commits strictly the 4 A/B chainload boot payloads (`KexecModule`, `Kernel`,
/// `Dtb`, `Initramfs`) into `CMUBOOT/boot-a/` or `CMUBOOT/boot-b/`, writes `cmu-boot.toml`
/// atomically, and resets `cmu-boot.state` so `greenlight-boot` begins with a fresh
/// `max_unsettled_boots` budget. Non-boot data assets (`OtaAssetKind::FmStationDb` and
/// `OtaAssetKind::OsmTiles`) remain verified inside `staged.stage_dir` and are **not**
/// committed onto `CMUBOOT` by this function (they are persisted separately onto data
/// partition `p4` via `greenlight-persist`).
pub fn commit_staged_release_to_cmuboot(
    staged: &StagedRelease,
    cmuboot_dir: &Path,
    active_slot: BootSlot,
) -> Result<AbCommitResult, OtaError> {
    // Re-validate manifest text fields against control-char / TOML injection (defense in depth).
    validate_no_control_chars("release_id", &staged.manifest.release_id, true)?;
    validate_no_control_chars("board", &staged.manifest.board, true)?;
    if let Some(ref cmd) = staged.manifest.cmdline {
        validate_no_control_chars("cmdline", cmd, false)?;
    }

    let kexec = find_unique_boot_asset(staged, OtaAssetKind::KexecModule)?;
    let kernel = find_unique_boot_asset(staged, OtaAssetKind::Kernel)?;
    let dtb = find_unique_boot_asset(staged, OtaAssetKind::Dtb)?;
    let initramfs = find_unique_boot_asset(staged, OtaAssetKind::Initramfs)?;

    // Reject colliding boot payload basenames before writing to the flat slot directory.
    let mut boot_basenames = BTreeSet::new();
    for asset in [kexec, kernel, dtb, initramfs] {
        let fname = Path::new(&asset.rel_path)
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| OtaError::UnsafePath(asset.rel_path.clone()))?;
        if !boot_basenames.insert(fname) {
            return Err(OtaError::DuplicateAsset(format!(
                "colliding boot payload basename {fname:?}"
            )));
        }
    }

    let target_slot = active_slot.other();
    let expected_root = format!("root={}", target_slot.root_device());
    let cmdline = match staged.manifest.cmdline {
        Some(ref custom) => {
            for token in custom.split_ascii_whitespace() {
                if let Some(root_val) = token.strip_prefix("root=")
                    && root_val != target_slot.root_device()
                {
                    return Err(OtaError::InvalidManifestField {
                        field: "cmdline".to_string(),
                        reason: format!(
                            "conflicting `root={root_val}` does not match target inactive slot `{expected_root}`"
                        ),
                    });
                }
            }
            custom.clone()
        }
        None => format!(
            "console=ttymxc1,115200 cma=128M loglevel=3 clk_ignore_unused {} ro rdinit=/init",
            expected_root
        ),
    };

    let subdir = target_slot.boot_subdir();
    let slot_dir = cmuboot_dir.join(subdir);
    fs::create_dir_all(&slot_dir).map_err(|e| OtaError::Io(e.to_string()))?;
    fsync_dir(cmuboot_dir).map_err(|e| OtaError::Io(e.to_string()))?;

    let kexec_rel = stream_copy_and_verify_payload(kexec, cmuboot_dir, subdir)?;
    let kernel_rel = stream_copy_and_verify_payload(kernel, cmuboot_dir, subdir)?;
    let dtb_rel = stream_copy_and_verify_payload(dtb, cmuboot_dir, subdir)?;
    let initramfs_rel = stream_copy_and_verify_payload(initramfs, cmuboot_dir, subdir)?;

    let safe_release = escape_toml(&staged.manifest.release_id);
    let safe_board = escape_toml(&staged.manifest.board);
    let safe_cmdline = escape_toml(&cmdline);

    // Emit schema-v1 `cmu-boot.toml` matching `docs/boot-spec.md` & `greenlight-boot`!
    let toml = format!(
        "\
# Greenlight OS OTA A/B Chainload Descriptor (greenlight-boot v1)
# Release: {} (version_code={}, slot={:?})
schema = 1
name = \"{}\"
board = \"{}\"

kexec_module = \"{}\"
kernel = \"{}\"
dtb = \"{}\"
initramfs = \"{}\"
cmdline = \"{}\"

[sha256]
kexec_module = \"{}\"
kernel = \"{}\"
dtb = \"{}\"
initramfs = \"{}\"

[safety]
max_unsettled_boots = 2
defer_on_reverse = true
escape_hatch = \"hold-back\"
",
        safe_release,
        staged.manifest.version_code,
        target_slot,
        safe_release,
        safe_board,
        kexec_rel,
        kernel_rel,
        dtb_rel,
        initramfs_rel,
        safe_cmdline,
        kexec.sha256.to_hex(),
        kernel.sha256.to_hex(),
        dtb.sha256.to_hex(),
        initramfs.sha256.to_hex(),
    );

    atomic_write_sync(cmuboot_dir, "cmu-boot.toml", toml.as_bytes())?;

    // Reset `cmu-boot.state` so `greenlight-boot` gives the newly committed A/B slot a
    // clean fresh `max_unsettled_boots` attempt budget (and clears any stale/exhausted state).
    let state_path = cmuboot_dir.join("cmu-boot.state");
    match fs::remove_file(&state_path) {
        Ok(()) => {
            fsync_dir(cmuboot_dir).map_err(|e| OtaError::Io(e.to_string()))?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(OtaError::Io(e.to_string())),
    }

    Ok(AbCommitResult {
        target_slot,
        manifest_path: cmuboot_dir.join("cmu-boot.toml"),
        release_id: staged.manifest.release_id.clone(),
        version_code: staged.manifest.version_code,
    })
}

fn find_unique_boot_asset(
    staged: &StagedRelease,
    kind: OtaAssetKind,
) -> Result<&StagedAsset, OtaError> {
    let mut matches = staged.assets.iter().filter(|a| a.kind == kind);
    let Some(first) = matches.next() else {
        return Err(OtaError::IncompleteBootBundle(format!(
            "missing required {kind:?} asset"
        )));
    };
    if matches.next().is_some() {
        return Err(OtaError::DuplicateAsset(format!(
            "multiple {kind:?} boot payload assets present"
        )));
    }
    Ok(first)
}

fn unique_tmp_path(dir: &Path, filename: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("{filename}.tmp.{}.{seq}", std::process::id()))
}

/// Stream a RAM-staged payload to the target `CMUBOOT` slot directory in 64 KiB chunks while
/// computing SHA-256 on the exact bytes written; atomically renames ONLY after size & digest match.
fn stream_copy_and_verify_payload(
    asset: &StagedAsset,
    cmuboot_dir: &Path,
    subdir: &str,
) -> Result<String, OtaError> {
    let fname = Path::new(&asset.rel_path)
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| OtaError::UnsafePath(asset.rel_path.clone()))?;
    let rel_out = format!("{subdir}/{fname}");
    validate_safe_rel_path(&rel_out)?;

    let src_file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&asset.staged_path)
        .map_err(|e| OtaError::Io(e.to_string()))?;
    let meta = src_file
        .metadata()
        .map_err(|e| OtaError::Io(e.to_string()))?;
    if !meta.file_type().is_file() {
        return Err(OtaError::Io(format!(
            "staged asset {} is not a regular file",
            asset.staged_path.display()
        )));
    }

    let slot_dir = cmuboot_dir.join(subdir);
    let tmp_path = unique_tmp_path(&slot_dir, fname);
    let dst_path = slot_dir.join(fname);
    let mut tmp_guard = TempFileGuard {
        path: tmp_path.clone(),
        armed: true,
    };

    {
        let mut tmp_file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&tmp_path)
            .map_err(|e| OtaError::Io(e.to_string()))?;

        let mut reader = src_file.take(asset.size_bytes.saturating_add(1));
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
        let mut total = 0u64;

        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| OtaError::Io(e.to_string()))?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            if total > asset.size_bytes {
                return Err(OtaError::SizeMismatch {
                    rel_path: asset.rel_path.clone(),
                    expected: asset.size_bytes,
                    actual: total,
                });
            }
            hasher.update(&buf[..n]);
            tmp_file
                .write_all(&buf[..n])
                .map_err(|e| OtaError::Io(e.to_string()))?;
        }

        if total != asset.size_bytes {
            return Err(OtaError::SizeMismatch {
                rel_path: asset.rel_path.clone(),
                expected: asset.size_bytes,
                actual: total,
            });
        }
        let actual = hasher.finalize();
        if !actual.ct_eq(&asset.sha256) {
            return Err(OtaError::HashMismatch {
                rel_path: asset.rel_path.clone(),
                expected: asset.sha256.to_hex(),
                actual: actual.to_hex(),
            });
        }

        tmp_file.flush().map_err(|e| OtaError::Io(e.to_string()))?;
        fsync_file(&tmp_file).map_err(|e| OtaError::Io(e.to_string()))?;
    }

    fs::rename(&tmp_path, &dst_path).map_err(|e| OtaError::Io(e.to_string()))?;
    tmp_guard.armed = false;
    fsync_dir(&slot_dir).map_err(|e| OtaError::Io(e.to_string()))?;
    Ok(rel_out)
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

fn escape_toml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\x7f' => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}
