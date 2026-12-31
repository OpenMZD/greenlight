// SPDX-License-Identifier: GPL-3.0-or-later
//! Native OpenSSH `authorized_keys` file management (`<state_dir>/authorized_keys`), one-time
//! legacy `dev-sync.json` SSH key migration, and strict wire-blob validation for modal-appended
//! public keys and `cert-authority[,principals="..."]` User CA lines.

use super::{
    ConfigError, DevSyncConfig, MAX_DEV_SYNC_CONFIG_BYTES, config_path, write_atomic_0600,
};
use crate::crypto::base64_decode_strict;
use crate::wifi::ensure_secure_dir;
use serde::Deserialize;
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Native OpenSSH authorized keys filename stored inside `<state_dir>` (and `<runtime_dir>` on Live-USB Try).
pub const AUTHORIZED_KEYS_FILENAME: &str = "authorized_keys";

/// Maximum byte length of a single modal-appended OpenSSH public key or CA key line.
pub const MAX_SSH_KEY_LINE_BYTES: usize = 4_096;

/// Hard upper bound on `authorized_keys` file size read into RAM (64 KiB).
pub const MAX_AUTHORIZED_KEYS_FILE_BYTES: u64 = 64 * 1024;

static AUTH_KEYS_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

const SUPPORTED_SSH_KEY_TYPES: &[&str] = &[
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "ssh-rsa",
    "sk-ssh-ed25519@openssh.com",
    "sk-ecdsa-sha2-nistp256@openssh.com",
];

const SUPPORTED_SSH_CA_TYPES: &[&str] = &[
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "ssh-rsa",
];

/// Return the canonical native OpenSSH `<state_dir>/authorized_keys` path.
pub fn authorized_keys_path(state_dir: &Path) -> PathBuf {
    state_dir.join(AUTHORIZED_KEYS_FILENAME)
}

/// Count valid non-empty, non-comment (`#`) OpenSSH entries in an `authorized_keys` string.
///
/// Accepts arbitrary native OpenSSH syntax (including `cert-authority,principals="..."`, custom
/// options, and trailing comments) so manually edited `authorized_keys` files are counted accurately.
pub fn count_authorized_keys_str(content: &str) -> usize {
    content
        .lines()
        .filter(|raw| {
            let trimmed = raw.trim();
            !trimmed.is_empty()
                && !trimmed.starts_with('#')
                && trimmed.split_whitespace().count() >= 2
        })
        .count()
}

/// Count valid non-empty, non-comment (`#`) entries in `path` via `O_NOFOLLOW | O_CLOEXEC`.
/// Returns `0` when missing, non-regular, symlink, oversized, or invalid UTF-8.
pub fn count_authorized_keys_file(path: &Path) -> usize {
    match read_authorized_keys_bounded(path) {
        Ok(Some((content, _))) => count_authorized_keys_str(&content),
        Ok(None) | Err(_) => 0,
    }
}

/// Count valid non-empty, non-comment (`#`) entries in `<state_dir>/authorized_keys`.
pub fn count_authorized_keys_in_dir(state_dir: &Path) -> usize {
    count_authorized_keys_file(&authorized_keys_path(state_dir))
}

/// Validate and atomically append a deduplicated OpenSSH key or `cert-authority` line to `path`
/// (`0600`, `O_NOFOLLOW`, `fsync(file)`, `rename`, `fsync(parent_dir)`), preserving all existing
/// comments, options, and manual entries verbatim. Returns the updated entry count.
pub fn append_authorized_key_file(path: &Path, line: &str) -> Result<usize, ConfigError> {
    validate_ssh_authorized_key_line(line)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            ConfigError::Io(format!("invalid authorized_keys path {}", path.display()))
        })?;
    ensure_secure_dir(parent)
        .map_err(|e| ConfigError::Io(format!("secure authorized_keys dir: {e}")))?;

    let (existing, existing_mode) = match read_authorized_keys_bounded(path)? {
        Some((s, m)) => (s, Some(m)),
        None => (String::new(), None),
    };
    let already_present = existing
        .lines()
        .any(|l| l.strip_suffix('\r').unwrap_or(l).trim() == line);
    if already_present && existing_mode.is_some_and(|m| (m & 0o777) == 0o600) {
        return Ok(count_authorized_keys_str(&existing));
    }

    let mut next = existing;
    if !already_present {
        if !next.is_empty() && !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(line);
        next.push('\n');
    }
    if next.len() as u64 > MAX_AUTHORIZED_KEYS_FILE_BYTES {
        return Err(ConfigError::Io(format!(
            "{} would exceed {MAX_AUTHORIZED_KEYS_FILE_BYTES} byte limit",
            path.display()
        )));
    }

    let seq = AUTH_KEYS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(AUTHORIZED_KEYS_FILENAME);
    let tmp_path = parent.join(format!(".{fname}.tmp.{}.{seq}", std::process::id()));
    write_atomic_0600(&tmp_path, path, parent, next.as_bytes())?;
    Ok(count_authorized_keys_str(&next))
}

/// Validate and atomically append a deduplicated OpenSSH key or `cert-authority` line into
/// `<state_dir>/authorized_keys`, returning the updated entry count.
pub fn append_authorized_key_in_dir(state_dir: &Path, line: &str) -> Result<usize, ConfigError> {
    append_authorized_key_file(&authorized_keys_path(state_dir), line)
}

#[derive(Default, Deserialize)]
struct LegacySshJson {
    #[serde(default)]
    ssh_authorized_keys: Vec<String>,
    #[serde(default)]
    ssh_trusted_user_ca_keys: Vec<String>,
}

/// Read-only check returning `true` when `<state_dir>/dev-sync.json` still contains legacy
/// `ssh_authorized_keys` or `ssh_trusted_user_ca_keys` entries pending one-time migration.
pub fn has_legacy_ssh_keys_in_dir(state_dir: &Path) -> bool {
    read_legacy_ssh_json(state_dir).is_ok_and(|opt| {
        opt.is_some_and(|l| {
            !l.ssh_authorized_keys.is_empty() || !l.ssh_trusted_user_ca_keys.is_empty()
        })
    })
}

/// One-time transparent migration from legacy `dev-sync.json` `ssh_authorized_keys` and
/// `ssh_trusted_user_ca_keys` arrays into native `<state_dir>/authorized_keys` (`0600`), then
/// rewriting `dev-sync.json` without the legacy arrays so deleted keys are never resurrected.
///
/// Performs zero filesystem writes when no legacy SSH fields are present.
pub fn migrate_legacy_ssh_keys_in_dir(state_dir: &Path) -> Result<usize, ConfigError> {
    let (had_legacy, migrated) = migrate_legacy_ssh_keys_to_file_only(state_dir)?;
    if !had_legacy {
        return Ok(0);
    }

    // Strip migrated legacy fields from `dev-sync.json` strictly AFTER `authorized_keys` is synced
    // so migration runs once and user deletions from `authorized_keys` stay deleted.
    if let Some(cfg) = DevSyncConfig::load_from_dir(state_dir)? {
        cfg.save_to_dir_inner(state_dir)?;
    }
    Ok(migrated)
}

/// Migrate any legacy `ssh_authorized_keys` / `ssh_trusted_user_ca_keys` arrays from existing
/// `<state_dir>/dev-sync.json` into `<state_dir>/authorized_keys` (`0600`, atomic, deduplicated)
/// without rewriting `dev-sync.json`. Returns `(had_legacy_fields, migrated_entry_count)`.
///
/// Performs zero filesystem writes when no legacy SSH fields exist.
pub(super) fn migrate_legacy_ssh_keys_to_file_only(
    state_dir: &Path,
) -> Result<(bool, usize), ConfigError> {
    let Some(legacy) = read_legacy_ssh_json(state_dir)? else {
        return Ok((false, 0));
    };
    if legacy.ssh_authorized_keys.is_empty() && legacy.ssh_trusted_user_ca_keys.is_empty() {
        return Ok((false, 0));
    }

    let mut migrated = 0usize;
    for raw in &legacy.ssh_authorized_keys {
        let trimmed = raw.trim();
        if validate_ssh_authorized_key_line(trimmed).is_ok() {
            append_authorized_key_in_dir(state_dir, trimmed)?;
            migrated += 1;
        }
    }
    for raw in &legacy.ssh_trusted_user_ca_keys {
        let trimmed = raw.trim();
        if let Some(ca_line) = legacy_ca_to_authorized_line(trimmed) {
            append_authorized_key_in_dir(state_dir, &ca_line)?;
            migrated += 1;
        }
    }
    Ok((true, migrated))
}

fn legacy_ca_to_authorized_line(trimmed: &str) -> Option<String> {
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("cert-authority") && validate_ssh_authorized_key_line(trimmed).is_ok() {
        return Some(trimmed.to_string());
    }
    let mut parts = trimmed.split_whitespace();
    let kt = parts.next()?;
    let blob = parts.next()?;
    let line = format!("cert-authority,principals=\"root\" {kt} {blob}");
    validate_ssh_authorized_key_line(&line).ok()?;
    Some(line)
}

fn read_legacy_ssh_json(state_dir: &Path) -> Result<Option<LegacySshJson>, ConfigError> {
    let path = config_path(state_dir);
    let f = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ConfigError::Io(format!("open {}: {e}", path.display()))),
    };
    let meta = f
        .metadata()
        .map_err(|e| ConfigError::Io(format!("stat {}: {e}", path.display())))?;
    if !meta.file_type().is_file() {
        return Ok(None);
    }
    let mut raw = Vec::new();
    f.take(MAX_DEV_SYNC_CONFIG_BYTES.saturating_add(1))
        .read_to_end(&mut raw)
        .map_err(|e| ConfigError::Io(format!("read {}: {e}", path.display())))?;
    if raw.len() as u64 > MAX_DEV_SYNC_CONFIG_BYTES {
        return Ok(None);
    }
    let parsed: LegacySshJson = serde_json::from_slice(&raw).unwrap_or_default();
    Ok(Some(parsed))
}

fn read_authorized_keys_bounded(path: &Path) -> Result<Option<(String, u32)>, ConfigError> {
    let f = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ConfigError::Io(format!("open {}: {e}", path.display()))),
    };
    let meta = f
        .metadata()
        .map_err(|e| ConfigError::Io(format!("stat {}: {e}", path.display())))?;
    if !meta.file_type().is_file() {
        return Err(ConfigError::Io(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let mut raw = Vec::new();
    f.take(MAX_AUTHORIZED_KEYS_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut raw)
        .map_err(|e| ConfigError::Io(format!("read {}: {e}", path.display())))?;
    if raw.len() as u64 > MAX_AUTHORIZED_KEYS_FILE_BYTES {
        return Err(ConfigError::Io(format!(
            "{} exceeds {MAX_AUTHORIZED_KEYS_FILE_BYTES} byte limit",
            path.display()
        )));
    }
    let content = String::from_utf8(raw)
        .map_err(|e| ConfigError::Io(format!("{} invalid UTF-8: {e}", path.display())))?;
    Ok(Some((content, meta.mode())))
}

/// Validate one modal-appended OpenSSH `authorized_keys` line (standard public key OR `cert-authority` User CA).
pub fn validate_ssh_authorized_key_line(line: &str) -> Result<(), ConfigError> {
    check_ssh_line_chars(line)?;
    let (rest, had_options) = split_ssh_options(line)?;
    if had_options {
        validate_ssh_key_body(rest, SUPPORTED_SSH_CA_TYPES)
    } else {
        validate_ssh_key_body(rest, SUPPORTED_SSH_KEY_TYPES)
    }
}

fn check_ssh_line_chars(line: &str) -> Result<(), ConfigError> {
    if line.is_empty() || line.len() > MAX_SSH_KEY_LINE_BYTES {
        return Err(ConfigError::InvalidSshKey(
            "SSH key line must be 1..=4096 bytes".to_string(),
        ));
    }
    if line.starts_with(' ') || line.ends_with(' ') {
        return Err(ConfigError::InvalidSshKey(
            "SSH key line must not have leading or trailing spaces".to_string(),
        ));
    }
    for b in line.bytes() {
        if !(0x20..=0x7e).contains(&b)
            || matches!(b, b'`' | b'$' | b';' | b'|' | b'&' | b'>' | b'<' | b'\\')
        {
            return Err(ConfigError::InvalidSshKey(
                "SSH key line contains control chars or forbidden shell metacharacters".to_string(),
            ));
        }
    }
    Ok(())
}

fn split_ssh_options(line: &str) -> Result<(&str, bool), ConfigError> {
    let Some((first, tail)) = line.split_once(' ') else {
        return Err(ConfigError::InvalidSshKey(
            "SSH key line missing key data".to_string(),
        ));
    };
    if SUPPORTED_SSH_KEY_TYPES.contains(&first) {
        return Ok((line, false));
    }
    if !first.contains("cert-authority") {
        return Err(ConfigError::InvalidSshKey(format!(
            "unsupported SSH key type or disallowed option {first:?}"
        )));
    }
    validate_cert_authority_options(first)?;
    let trimmed_tail = tail.trim_start_matches(' ');
    if trimmed_tail.is_empty() {
        return Err(ConfigError::InvalidSshKey(
            "cert-authority line missing key type and blob".to_string(),
        ));
    }
    Ok((trimmed_tail, true))
}

fn validate_cert_authority_options(opts: &str) -> Result<(), ConfigError> {
    let mut seen_ca = false;
    let mut seen_principals = false;
    let mut rest = opts;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("cert-authority") {
            if seen_ca {
                return Err(ConfigError::InvalidSshKey(
                    "duplicate cert-authority option".to_string(),
                ));
            }
            seen_ca = true;
            rest = consume_opt_comma(after)?;
        } else if let Some(after) = rest.strip_prefix("principals=\"") {
            if seen_principals {
                return Err(ConfigError::InvalidSshKey(
                    "duplicate principals option".to_string(),
                ));
            }
            seen_principals = true;
            let Some((val, tail)) = after.split_once('"') else {
                return Err(ConfigError::InvalidSshKey(
                    "unterminated principals=\"...\" option".to_string(),
                ));
            };
            validate_principals_list(val)?;
            rest = consume_opt_comma(tail)?;
        } else {
            return Err(ConfigError::InvalidSshKey(format!(
                "disallowed authorized_keys option near {rest:?}"
            )));
        }
    }
    if !seen_ca {
        return Err(ConfigError::InvalidSshKey(
            "principals option requires cert-authority".to_string(),
        ));
    }
    Ok(())
}

fn consume_opt_comma(after: &str) -> Result<&str, ConfigError> {
    if after.is_empty() {
        Ok("")
    } else if let Some(next) = after.strip_prefix(',') {
        if next.is_empty() {
            return Err(ConfigError::InvalidSshKey(
                "trailing comma in SSH key options".to_string(),
            ));
        }
        Ok(next)
    } else {
        Err(ConfigError::InvalidSshKey(format!(
            "unexpected delimiter in SSH key options near {after:?}"
        )))
    }
}

fn validate_principals_list(val: &str) -> Result<(), ConfigError> {
    if val.is_empty() {
        return Err(ConfigError::InvalidSshKey(
            "principals list must not be empty".to_string(),
        ));
    }
    for principal in val.split(',') {
        if principal.is_empty()
            || principal.len() > 64
            || !principal
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@'))
        {
            return Err(ConfigError::InvalidSshKey(format!(
                "invalid SSH CA principal {principal:?}"
            )));
        }
    }
    Ok(())
}

fn validate_ssh_key_body(body: &str, allowed_types: &[&str]) -> Result<(), ConfigError> {
    let mut parts = body.splitn(3, ' ');
    let key_type = parts.next().unwrap_or("");
    if !allowed_types.contains(&key_type) {
        return Err(ConfigError::InvalidSshKey(format!(
            "unsupported SSH key type {key_type:?}"
        )));
    }
    let blob_part = parts.next().unwrap_or("").trim_start_matches(' ');
    let (blob_b64, comment) = match blob_part.split_once(' ') {
        Some((b, c)) => (b, Some(c.trim_start_matches(' '))),
        None => (blob_part, parts.next().map(|c| c.trim_start_matches(' '))),
    };
    if blob_b64.is_empty() {
        return Err(ConfigError::InvalidSshKey(
            "missing base64 SSH key blob".to_string(),
        ));
    }
    let decoded = base64_decode_strict(blob_b64)
        .map_err(|e| ConfigError::InvalidSshKey(format!("invalid SSH key base64: {e}")))?;
    validate_ssh_wire_blob(key_type, &decoded)?;

    if let Some(c) = comment
        && c.bytes().any(|b| b == b'"' || b == b'\'')
    {
        return Err(ConfigError::InvalidSshKey(
            "SSH key comment must not contain quotes".to_string(),
        ));
    }
    Ok(())
}

fn validate_ssh_wire_blob(expected_type: &str, blob: &[u8]) -> Result<(), ConfigError> {
    if blob.len() < 4 {
        return Err(ConfigError::InvalidSshKey(
            "truncated SSH key wire blob".to_string(),
        ));
    }
    let type_len = u32::from_be_bytes([blob[0], blob[1], blob[2], blob[3]]) as usize;
    let end = 4usize.checked_add(type_len).ok_or_else(|| {
        ConfigError::InvalidSshKey("overflow in SSH key wire type length".to_string())
    })?;
    if end > blob.len() || &blob[4..end] != expected_type.as_bytes() {
        return Err(ConfigError::InvalidSshKey(
            "SSH key wire blob type header does not match key type".to_string(),
        ));
    }
    if expected_type == "ssh-ed25519" {
        if blob.len() != 51 {
            return Err(ConfigError::InvalidSshKey(format!(
                "invalid ssh-ed25519 blob length {} (expected 51)",
                blob.len()
            )));
        }
        let pk_len = u32::from_be_bytes([blob[15], blob[16], blob[17], blob[18]]);
        if pk_len != 32 {
            return Err(ConfigError::InvalidSshKey(format!(
                "invalid ssh-ed25519 key length {pk_len} (expected 32)"
            )));
        }
    } else if blob.len() <= end + 4 {
        return Err(ConfigError::InvalidSshKey(
            "SSH key wire blob missing public key material".to_string(),
        ));
    }
    Ok(())
}
