// SPDX-License-Identifier: GPL-3.0-or-later
//! OpenSSH v01 certificate wire parser (`PROTOCOL.certkeys`) backed by the standard `ssh-key`
//! crate, plus SHA-256 fingerprint formatting (`SHA256:<unpadded-base64>`).

use super::{CryptoError, Sha256, base64_decode_strict, base64_encode};
use ssh_key::{Certificate, HashAlg, PublicKey, certificate::CertType};
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MAX_HOST_CERT_FILE_BYTES: u64 = 16 * 1024;

const SUPPORTED_USER_CERT_TYPES: &[&str] = &[
    "ssh-ed25519-cert-v01@openssh.com",
    "ecdsa-sha2-nistp256-cert-v01@openssh.com",
    "ecdsa-sha2-nistp384-cert-v01@openssh.com",
    "ecdsa-sha2-nistp521-cert-v01@openssh.com",
    "ssh-rsa-cert-v01@openssh.com",
    "sk-ssh-ed25519-cert-v01@openssh.com",
    "sk-ecdsa-sha2-nistp256-cert-v01@openssh.com",
];

const SUPPORTED_HOST_CERT_TYPES: &[&str] = &[
    "ssh-ed25519-cert-v01@openssh.com",
    "ecdsa-sha2-nistp256-cert-v01@openssh.com",
    "ecdsa-sha2-nistp384-cert-v01@openssh.com",
    "ecdsa-sha2-nistp521-cert-v01@openssh.com",
    "ssh-rsa-cert-v01@openssh.com",
];

const SUPPORTED_CA_KEY_TYPES: &[&str] = &[
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "ssh-rsa",
];

/// Parsed OpenSSH v01 user/host certificate metadata and signing CA key details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSshCertificate {
    pub cert_type: String,
    pub serial: u64,
    pub key_id: String,
    pub valid_principals: Vec<String>,
    pub valid_after: u64,
    pub valid_before: u64,
    pub ca_key_type: String,
    pub ca_pubkey_raw: Vec<u8>,
    pub ca_pubkey_b64: String,
    pub ca_fingerprint: String,
    pub cert_fingerprint: String,
}

/// True if `key_type` names an OpenSSH v01 certificate type (`*-cert-v01@openssh.com`).
pub fn is_openssh_cert_type(key_type: &str) -> bool {
    key_type.ends_with("-cert-v01@openssh.com")
}

/// Compute OpenSSH's canonical `SHA256:<unpadded-base64>` fingerprint over a raw SSH wire blob.
pub fn format_ssh_sha256_fingerprint(wire_blob: &[u8]) -> String {
    let digest = Sha256::hash_bytes(wire_blob);
    let b64 = base64_encode(&digest.0);
    format!("SHA256:{}", b64.trim_end_matches('='))
}

/// Parse an OpenSSH v01 user certificate wire blob strictly fail-closed.
///
/// Rejects unsupported cert types, host certificates (`type != User`), malformed inner fields,
/// unsupported signing CA key types, and trailing garbage bytes.
pub fn parse_openssh_user_cert(
    expected_cert_type: &str,
    cert_blob: &[u8],
) -> Result<ParsedSshCertificate, CryptoError> {
    if !SUPPORTED_USER_CERT_TYPES.contains(&expected_cert_type) {
        return Err(CryptoError::InvalidPublicKey);
    }
    parse_openssh_cert_with_kind(expected_cert_type, cert_blob, CertType::User)
}

/// Parse an OpenSSH v01 host certificate wire blob strictly fail-closed.
///
/// Rejects unsupported cert types, user certificates (`type != Host`), malformed inner fields,
/// unsupported signing CA key types, and trailing garbage bytes.
pub fn parse_openssh_host_cert(
    expected_cert_type: &str,
    cert_blob: &[u8],
) -> Result<ParsedSshCertificate, CryptoError> {
    if !SUPPORTED_HOST_CERT_TYPES.contains(&expected_cert_type) {
        return Err(CryptoError::InvalidPublicKey);
    }
    parse_openssh_cert_with_kind(expected_cert_type, cert_blob, CertType::Host)
}

/// Derive the OpenSSH companion host certificate path (`<host_key_path>-cert.pub`).
pub fn host_certificate_path(host_key_path: &Path) -> PathBuf {
    let mut os = host_key_path.as_os_str().to_os_string();
    os.push("-cert.pub");
    PathBuf::from(os)
}

/// Verify that `cert_path` is a non-symlink regular file (`<= 16 KiB`, not group/world writable)
/// containing a single valid OpenSSH v01 host certificate (`CertType::Host`).
pub(crate) fn validate_openssh_host_cert_file(cert_path: &Path) -> bool {
    let Ok(f) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(cert_path)
    else {
        return false;
    };
    let Ok(meta) = f.metadata() else {
        return false;
    };
    if !meta.file_type().is_file()
        || meta.len() == 0
        || meta.len() > MAX_HOST_CERT_FILE_BYTES
        || (meta.mode() & 0o022) != 0
    {
        return false;
    }
    let mut raw = Vec::new();
    if f.take(MAX_HOST_CERT_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut raw)
        .is_err()
        || raw.len() as u64 > MAX_HOST_CERT_FILE_BYTES
    {
        return false;
    }
    let Ok(text) = std::str::from_utf8(&raw) else {
        return false;
    };
    let mut cert_lines = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'));
    let Some(line) = cert_lines.next() else {
        return false;
    };
    if cert_lines.next().is_some() {
        return false;
    }
    let mut parts = line.split_whitespace();
    let (Some(cert_type), Some(blob_b64)) = (parts.next(), parts.next()) else {
        return false;
    };
    let Ok(blob) = base64_decode_strict(blob_b64) else {
        return false;
    };
    parse_openssh_host_cert(cert_type, &blob).is_ok()
}

fn parse_openssh_cert_with_kind(
    expected_cert_type: &str,
    cert_blob: &[u8],
    expected_kind: CertType,
) -> Result<ParsedSshCertificate, CryptoError> {
    let cert = Certificate::from_bytes(cert_blob).map_err(|_| CryptoError::InvalidPublicKey)?;
    if cert.algorithm().to_certificate_type() != expected_cert_type
        || cert.nonce().is_empty()
        || cert.cert_type() != expected_kind
    {
        return Err(CryptoError::InvalidPublicKey);
    }

    let is_host = expected_kind == CertType::Host;
    let key_id = sanitize_display_string(cert.key_id(), if is_host { 256 } else { 128 })?;
    let valid_principals = validate_principals(cert.valid_principals(), is_host)?;

    let ca_alg = cert.signature_key().algorithm();
    let ca_key_type = ca_alg.as_str();
    if !SUPPORTED_CA_KEY_TYPES.contains(&ca_key_type) {
        return Err(CryptoError::InvalidPublicKey);
    }
    let ca_pubkey_raw = PublicKey::from(cert.signature_key().clone())
        .to_bytes()
        .map_err(|_| CryptoError::InvalidPublicKey)?;
    let ca_pubkey_b64 = base64_encode(&ca_pubkey_raw);
    let ca_fingerprint = cert
        .signature_key()
        .fingerprint(HashAlg::Sha256)
        .to_string();
    // Plain subject public key fingerprint matches OpenSSH `sshd` `%f` and `ssh-keygen -lf`.
    let cert_fingerprint = cert.public_key().fingerprint(HashAlg::Sha256).to_string();

    Ok(ParsedSshCertificate {
        cert_type: expected_cert_type.to_string(),
        serial: cert.serial(),
        key_id,
        valid_principals,
        valid_after: cert.valid_after(),
        valid_before: cert.valid_before(),
        ca_key_type: ca_key_type.to_string(),
        ca_pubkey_raw,
        ca_pubkey_b64,
        ca_fingerprint,
        cert_fingerprint,
    })
}

fn validate_principals(raw: &[String], is_host: bool) -> Result<Vec<String>, CryptoError> {
    let (max_count, max_len) = if is_host { (64, 255) } else { (16, 64) };
    if raw.len() > max_count {
        return Err(CryptoError::InvalidPublicKey);
    }
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        let name = sanitize_display_string(entry, max_len)?;
        let valid_chars = if is_host {
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'*'))
        } else {
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@'))
        };
        if name.is_empty() || !valid_chars {
            return Err(CryptoError::InvalidPublicKey);
        }
        out.push(name);
    }
    Ok(out)
}

fn sanitize_display_string(s: &str, max_len: usize) -> Result<String, CryptoError> {
    if s.len() > max_len
        || s.bytes().any(|b| {
            !(0x20..=0x7e).contains(&b) || matches!(b, b'`' | b'$' | b';' | b'|' | b'&' | b'\\')
        })
    {
        return Err(CryptoError::InvalidPublicKey);
    }
    Ok(s.to_string())
}
