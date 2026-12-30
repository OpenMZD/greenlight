// SPDX-License-Identifier: GPL-3.0-or-later
//! Validated `<= 64 KiB` atomic `0600` certificate and key storage for 802.1X EAP-TLS / PEAP
//! Wi-Fi profiles inside `<state_dir>/wifi-certs/`.

use super::ConfigError;
use crate::crypto::{encode_hex, fill_os_random};
use crate::wifi::{ensure_secure_dir, remove_wpa_config_secure};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Hard cap on any uploaded 802.1X CA, client certificate, private key, or PKCS#12 file (64 KiB).
pub const MAX_WIFI_CERT_BYTES: usize = 64 * 1024;

/// Subdirectory under `<state_dir>` storing per-slot `0600` 802.1X certificate and key files.
pub const DEFAULT_WIFI_CERTS_SUBDIR: &str = "wifi-certs";

static CERT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Kind of 802.1X credential artifact persisted for a saved Wi-Fi slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiCertKind {
    CaPem,
    ClientCertPem,
    PrivateKeyPem,
    ClientPkcs12,
}

impl WifiCertKind {
    fn file_suffix(self) -> &'static str {
        match self {
            Self::CaPem => "ca.pem",
            Self::ClientCertPem => "client.pem",
            Self::PrivateKeyPem => "key.pem",
            Self::ClientPkcs12 => "client.p12",
        }
    }
}

/// Return `<state_dir>/wifi-certs`.
pub fn wifi_certs_dir(state_dir: &Path) -> PathBuf {
    state_dir.join(DEFAULT_WIFI_CERTS_SUBDIR)
}

/// Return the canonical file path `<state_dir>/wifi-certs/slot_<slot_id>_<kind>` for a slot cert.
pub fn slot_cert_path(state_dir: &Path, slot_id: &str, kind: WifiCertKind) -> PathBuf {
    wifi_certs_dir(state_dir).join(format!("slot_{slot_id}_{}", kind.file_suffix()))
}

/// Allocate a non-destructive target path for storing a certificate/key belonging to `slot_id`.
///
/// Uses the canonical `slot_<slot_id>_<kind>` name when absent; if that file already exists on
/// disk, allocates a fresh generation-suffixed `slot_<slot_id>.g<8-hex>.<kind>` path so live
/// working credentials are NEVER overwritten before `dev-sync.json` commits atomically.
pub fn next_slot_cert_path(
    state_dir: &Path,
    slot_id: &str,
    kind: WifiCertKind,
) -> Result<PathBuf, ConfigError> {
    validate_slot_id(slot_id)?;
    let base = slot_cert_path(state_dir, slot_id, kind);
    if fs::symlink_metadata(&base).is_err() {
        return Ok(base);
    }
    let dir = wifi_certs_dir(state_dir);
    for _ in 0..8 {
        let mut rnd = [0u8; 4];
        fill_os_random(&mut rnd)
            .map_err(|e| ConfigError::Io(format!("cert generation RNG: {e}")))?;
        let tag = encode_hex(&rnd);
        let cand = dir.join(format!("slot_{slot_id}.g{tag}.{}", kind.file_suffix()));
        if fs::symlink_metadata(&cand).is_err() {
            return Ok(cand);
        }
    }
    Err(ConfigError::Io(
        "failed allocating unique certificate generation path".to_string(),
    ))
}

/// Validate a saved Wi-Fi slot identifier (`1..=32` ASCII `[a-zA-Z0-9_-]`).
pub fn validate_slot_id(slot_id: &str) -> Result<(), ConfigError> {
    if slot_id.is_empty()
        || slot_id.len() > 32
        || !slot_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ConfigError::InvalidWifi(format!(
            "invalid network slot id {slot_id:?} (must be 1..=32 ASCII [A-Za-z0-9_-])"
        )));
    }
    Ok(())
}

/// Strictly validate raw 802.1X certificate/key payload bytes (`1..=65536` bytes) by kind.
pub fn validate_wifi_cert_bytes(kind: WifiCertKind, bytes: &[u8]) -> Result<(), ConfigError> {
    if bytes.is_empty() || bytes.len() > MAX_WIFI_CERT_BYTES {
        return Err(ConfigError::InvalidWifi(format!(
            "802.1X credential size {} outside 1..={MAX_WIFI_CERT_BYTES} byte limit",
            bytes.len()
        )));
    }
    match kind {
        WifiCertKind::CaPem => {
            let text = std::str::from_utf8(bytes)
                .map_err(|_| ConfigError::InvalidWifi("CA certificate must be UTF-8 PEM".into()))?;
            if !text.contains("-----BEGIN CERTIFICATE-----")
                || !text.contains("-----END CERTIFICATE-----")
                || text.contains("PRIVATE KEY-----")
            {
                return Err(ConfigError::InvalidWifi(
                    "CA file must contain a PEM CERTIFICATE block without private keys".into(),
                ));
            }
        }
        WifiCertKind::ClientCertPem => {
            let text = std::str::from_utf8(bytes).map_err(|_| {
                ConfigError::InvalidWifi("client certificate must be UTF-8 PEM".into())
            })?;
            if !text.contains("-----BEGIN CERTIFICATE-----")
                || !text.contains("-----END CERTIFICATE-----")
            {
                return Err(ConfigError::InvalidWifi(
                    "client certificate must contain a PEM CERTIFICATE block".into(),
                ));
            }
        }
        WifiCertKind::PrivateKeyPem => {
            let text = std::str::from_utf8(bytes)
                .map_err(|_| ConfigError::InvalidWifi("private key must be UTF-8 PEM".into()))?;
            if !text.contains("-----BEGIN ")
                || !text.contains("PRIVATE KEY-----")
                || !text.contains("-----END ")
            {
                return Err(ConfigError::InvalidWifi(
                    "private key must contain a PEM PRIVATE KEY block".into(),
                ));
            }
        }
        WifiCertKind::ClientPkcs12 => {
            if !is_valid_der_sequence_envelope(bytes) {
                return Err(ConfigError::InvalidWifi(
                    "PKCS#12 bundle must be a valid DER ASN.1 SEQUENCE (.p12/.pfx)".into(),
                ));
            }
        }
    }
    Ok(())
}

/// Validate and atomically write an 802.1X certificate/key file (`0600`, `O_NOFOLLOW`) inside
/// `<state_dir>/wifi-certs/slot_<slot_id>_<kind>`.
pub fn store_wifi_cert(
    state_dir: &Path,
    slot_id: &str,
    kind: WifiCertKind,
    bytes: &[u8],
) -> Result<PathBuf, ConfigError> {
    validate_slot_id(slot_id)?;
    let dst = slot_cert_path(state_dir, slot_id, kind);
    store_wifi_cert_at_path(state_dir, &dst, kind, bytes)
}

/// Validate and atomically write an 802.1X certificate/key file (`0600`, `O_NOFOLLOW`) to a
/// specific target path inside `<state_dir>/wifi-certs/`.
pub fn store_wifi_cert_at_path(
    state_dir: &Path,
    dst: &Path,
    kind: WifiCertKind,
    bytes: &[u8],
) -> Result<PathBuf, ConfigError> {
    validate_wifi_cert_bytes(kind, bytes)?;

    let dir = wifi_certs_dir(state_dir);
    let Some(filename) = dst.file_name().and_then(|n| n.to_str()) else {
        return Err(ConfigError::InvalidWifi(
            "invalid certificate destination filename".to_string(),
        ));
    };
    if dst.parent() != Some(dir.as_path())
        || !filename.starts_with("slot_")
        || filename.contains("..")
        || filename.contains('/')
    {
        return Err(ConfigError::InvalidWifi(format!(
            "certificate destination {} outside wifi-certs dir",
            dst.display()
        )));
    }
    ensure_secure_dir(state_dir).map_err(|e| ConfigError::Io(format!("secure state dir: {e}")))?;
    ensure_secure_dir(&dir).map_err(|e| ConfigError::Io(format!("secure wifi-certs dir: {e}")))?;

    let seq = CERT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{filename}.tmp.{}.{seq}", std::process::id()));

    write_atomic_0600(&tmp, dst, &dir, bytes)?;
    Ok(dst.to_path_buf())
}

/// Securely zeroize and remove all certificate/key files belonging to `slot_id`.
pub fn remove_slot_certs(state_dir: &Path, slot_id: &str) -> Result<usize, ConfigError> {
    prune_unused_slot_certs(state_dir, slot_id, &[])
}

/// Securely zeroize and remove any stored certificate/key files (canonical or generation-suffixed)
/// belonging to `slot_id` that are NOT present in `keep_paths`.
pub fn prune_unused_slot_certs(
    state_dir: &Path,
    slot_id: &str,
    keep_paths: &[&Path],
) -> Result<usize, ConfigError> {
    validate_slot_id(slot_id)?;
    let dir = wifi_certs_dir(state_dir);
    if !is_real_dir(&dir) {
        return Ok(0);
    }
    let rd = fs::read_dir(&dir)
        .map_err(|e| ConfigError::Io(format!("readdir {}: {e}", dir.display())))?;
    let mut removed = 0usize;
    for ent in rd.flatten() {
        let p = ent.path();
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_cert_file_for_slot(name, slot_id) || keep_paths.contains(&p.as_path()) {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(&p)
            && !meta.file_type().is_symlink()
            && meta.file_type().is_file()
        {
            remove_wpa_config_secure(&p)
                .map_err(|e| ConfigError::Io(format!("remove cert {}: {e}", p.display())))?;
            removed += 1;
        }
    }
    Ok(removed)
}

fn is_cert_file_for_slot(filename: &str, slot_id: &str) -> bool {
    const SUFFIXES: &[&str] = &["ca.pem", "client.pem", "key.pem", "client.p12"];
    for &suf in SUFFIXES {
        if filename == format!("slot_{slot_id}_{suf}") {
            return true;
        }
    }
    let gen_prefix = format!("slot_{slot_id}.g");
    if let Some(rest) = filename.strip_prefix(&gen_prefix)
        && rest.len() > 9
        && rest.as_bytes()[..8].iter().all(|b| b.is_ascii_hexdigit())
        && rest.as_bytes()[8] == b'.'
        && SUFFIXES.contains(&&rest[9..])
    {
        return true;
    }
    false
}

/// Securely zeroize and remove all stored 802.1X certificates inside `<state_dir>/wifi-certs/`.
pub fn remove_all_wifi_certs(state_dir: &Path) -> Result<usize, ConfigError> {
    let dir = wifi_certs_dir(state_dir);
    if !is_real_dir(&dir) {
        return Ok(0);
    }
    let rd = fs::read_dir(&dir)
        .map_err(|e| ConfigError::Io(format!("readdir {}: {e}", dir.display())))?;
    let mut removed = 0usize;
    for ent in rd.flatten() {
        let p = ent.path();
        if let Ok(meta) = fs::symlink_metadata(&p)
            && !meta.file_type().is_symlink()
            && meta.file_type().is_file()
        {
            remove_wpa_config_secure(&p)
                .map_err(|e| ConfigError::Io(format!("remove cert {}: {e}", p.display())))?;
            removed += 1;
        }
    }
    let _ = fs::remove_dir(&dir);
    Ok(removed)
}

fn is_valid_der_sequence_envelope(bytes: &[u8]) -> bool {
    if bytes.len() < 16 || bytes[0] != 0x30 {
        return false;
    }
    let len_byte = bytes[1];
    if len_byte == 0x80 {
        // Indefinite-length BER PFX envelope (common from OpenSSL `pkcs12 -export`):
        // must terminate with EOC `0x00 0x00`.
        return bytes.ends_with(&[0x00, 0x00]);
    }
    if (len_byte & 0x80) == 0 {
        return 2 + (len_byte as usize) == bytes.len();
    }
    let count = (len_byte & 0x7f) as usize;
    if count == 0 || count > 3 || 2 + count > bytes.len() {
        return false;
    }
    let mut body_len = 0usize;
    for &b in &bytes[2..2 + count] {
        body_len = (body_len << 8) | (b as usize);
    }
    2 + count + body_len == bytes.len()
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.file_type().is_dir() && !m.file_type().is_symlink())
        .unwrap_or(false)
}

pub(super) fn write_atomic_0600(
    tmp_path: &Path,
    dst_path: &Path,
    parent_dir: &Path,
    bytes: &[u8],
) -> Result<(), ConfigError> {
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(tmp_path)
        .map_err(|e| ConfigError::Io(format!("create {}: {e}", tmp_path.display())))?;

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
        return Err(ConfigError::Io(format!(
            "write {}: {e}",
            tmp_path.display()
        )));
    }
    drop(f);

    if let Err(e) = fs::rename(tmp_path, dst_path) {
        let _ = fs::remove_file(tmp_path);
        return Err(ConfigError::Io(format!(
            "rename {} -> {}: {e}",
            tmp_path.display(),
            dst_path.display()
        )));
    }
    if let Ok(dir_fd) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(parent_dir)
    {
        let _ = sync_file_strict(&dir_fd);
    }
    Ok(())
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
