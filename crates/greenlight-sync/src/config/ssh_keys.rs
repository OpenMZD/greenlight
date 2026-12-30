// SPDX-License-Identifier: GPL-3.0-or-later
//! Strict OpenSSH `authorized_keys` (including `cert-authority[,principals="..."]`) and
//! `TrustedUserCAKeys` wire-blob validation, rejecting shell metacharacters and unknown options.

use super::ConfigError;
use crate::crypto::base64_decode_strict;

/// Maximum number of validated OpenSSH `authorized_keys` entries.
pub const MAX_SSH_AUTHORIZED_KEYS: usize = 16;

/// Maximum number of validated OpenSSH `TrustedUserCAKeys` entries.
pub const MAX_SSH_TRUSTED_CA_KEYS: usize = 8;

/// Maximum byte length of a single OpenSSH public key or CA key line.
pub const MAX_SSH_KEY_LINE_BYTES: usize = 4_096;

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

/// Validate one OpenSSH `authorized_keys` line (standard public key OR `cert-authority` User CA).
pub fn validate_ssh_authorized_key_line(line: &str) -> Result<(), ConfigError> {
    check_ssh_line_chars(line)?;
    let (rest, had_options) = split_ssh_options(line)?;
    if had_options {
        validate_ssh_key_body(rest, SUPPORTED_SSH_CA_TYPES)
    } else {
        validate_ssh_key_body(rest, SUPPORTED_SSH_KEY_TYPES)
    }
}

/// Validate one OpenSSH `TrustedUserCAKeys` line (no option prefix permitted).
pub fn validate_ssh_trusted_ca_key_line(line: &str) -> Result<(), ConfigError> {
    check_ssh_line_chars(line)?;
    validate_ssh_key_body(line, SUPPORTED_SSH_CA_TYPES)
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
