// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure-Rust zero-dependency OpenSSH v01 certificate wire parser (`PROTOCOL.certkeys`)
//! and SHA-256 fingerprint formatter (`SHA256:<unpadded-base64>`).

use super::{CryptoError, Sha256, base64_encode};

const SSH_CERT_TYPE_USER: u32 = 1;

const SUPPORTED_USER_CERT_TYPES: &[&str] = &[
    "ssh-ed25519-cert-v01@openssh.com",
    "ecdsa-sha2-nistp256-cert-v01@openssh.com",
    "ecdsa-sha2-nistp384-cert-v01@openssh.com",
    "ecdsa-sha2-nistp521-cert-v01@openssh.com",
    "ssh-rsa-cert-v01@openssh.com",
    "sk-ssh-ed25519-cert-v01@openssh.com",
    "sk-ecdsa-sha2-nistp256-cert-v01@openssh.com",
];

const SUPPORTED_CA_KEY_TYPES: &[&str] = &[
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "ssh-rsa",
];

/// Parsed OpenSSH v01 user certificate metadata and signing CA key details.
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
/// Rejects unsupported cert types, host certificates (`type != 1`), malformed inner fields,
/// unsupported signing CA key types, and trailing garbage bytes.
pub fn parse_openssh_user_cert(
    expected_cert_type: &str,
    cert_blob: &[u8],
) -> Result<ParsedSshCertificate, CryptoError> {
    if !SUPPORTED_USER_CERT_TYPES.contains(&expected_cert_type) {
        return Err(CryptoError::InvalidPublicKey);
    }

    let mut cur = WireCursor::new(cert_blob);
    let cert_type_bytes = cur.read_string()?;
    if cert_type_bytes != expected_cert_type.as_bytes() {
        return Err(CryptoError::InvalidPublicKey);
    }

    // Nonce (typically 32 random bytes; must be non-empty)
    let nonce = cur.read_string()?;
    if nonce.is_empty() {
        return Err(CryptoError::InvalidPublicKey);
    }

    // Key-type-specific certified public key fields per PROTOCOL.certkeys; also reconstruct the
    // plain subject public key wire blob so `cert_fingerprint` matches OpenSSH `sshd` `%f` and
    // `ssh-keygen -lf` (`sshkey_fingerprint_raw(..., force_plain=1)`).
    let subject_plain_blob = extract_cert_subject_plain_pubkey(&mut cur, expected_cert_type)?;

    let serial = cur.read_u64()?;
    let cert_kind = cur.read_u32()?;
    if cert_kind != SSH_CERT_TYPE_USER {
        return Err(CryptoError::InvalidPublicKey);
    }

    let key_id_bytes = cur.read_string()?;
    let key_id = sanitize_display_string(key_id_bytes, 128)?;

    let principals_buf = cur.read_string()?;
    let valid_principals = parse_principals(principals_buf)?;

    let valid_after = cur.read_u64()?;
    let valid_before = cur.read_u64()?;
    let _critical_options = cur.read_string()?;
    let _extensions = cur.read_string()?;
    let _reserved = cur.read_string()?;

    let sig_key_raw = cur.read_string()?;
    let _signature = cur.read_string()?;
    if !cur.is_eof() {
        return Err(CryptoError::InvalidPublicKey);
    }

    let ca_key_type = extract_ca_key_type(sig_key_raw)?;
    let ca_pubkey_b64 = base64_encode(sig_key_raw);
    let ca_fingerprint = format_ssh_sha256_fingerprint(sig_key_raw);
    let cert_fingerprint = format_ssh_sha256_fingerprint(&subject_plain_blob);

    Ok(ParsedSshCertificate {
        cert_type: expected_cert_type.to_string(),
        serial,
        key_id,
        valid_principals,
        valid_after,
        valid_before,
        ca_key_type,
        ca_pubkey_raw: sig_key_raw.to_vec(),
        ca_pubkey_b64,
        ca_fingerprint,
        cert_fingerprint,
    })
}

fn push_ssh_string(dst: &mut Vec<u8>, data: &[u8]) {
    dst.extend_from_slice(&(data.len() as u32).to_be_bytes());
    dst.extend_from_slice(data);
}

fn extract_cert_subject_plain_pubkey(
    cur: &mut WireCursor<'_>,
    cert_type: &str,
) -> Result<Vec<u8>, CryptoError> {
    let mut plain = Vec::with_capacity(64);
    match cert_type {
        "ssh-ed25519-cert-v01@openssh.com" => {
            let pk = cur.read_string()?;
            if pk.len() != 32 {
                return Err(CryptoError::InvalidPublicKey);
            }
            push_ssh_string(&mut plain, b"ssh-ed25519");
            push_ssh_string(&mut plain, pk);
        }
        "sk-ssh-ed25519-cert-v01@openssh.com" => {
            let pk = cur.read_string()?;
            let app = cur.read_string()?;
            if pk.len() != 32 || app.is_empty() {
                return Err(CryptoError::InvalidPublicKey);
            }
            push_ssh_string(&mut plain, b"sk-ssh-ed25519@openssh.com");
            push_ssh_string(&mut plain, pk);
            push_ssh_string(&mut plain, app);
        }
        "ecdsa-sha2-nistp256-cert-v01@openssh.com"
        | "ecdsa-sha2-nistp384-cert-v01@openssh.com"
        | "ecdsa-sha2-nistp521-cert-v01@openssh.com" => {
            let (plain_type, expected_curve): (&[u8], &[u8]) = if cert_type.contains("nistp256") {
                (b"ecdsa-sha2-nistp256", b"nistp256")
            } else if cert_type.contains("nistp384") {
                (b"ecdsa-sha2-nistp384", b"nistp384")
            } else {
                (b"ecdsa-sha2-nistp521", b"nistp521")
            };
            let curve = cur.read_string()?;
            let q = cur.read_string()?;
            if curve != expected_curve || q.is_empty() {
                return Err(CryptoError::InvalidPublicKey);
            }
            push_ssh_string(&mut plain, plain_type);
            push_ssh_string(&mut plain, curve);
            push_ssh_string(&mut plain, q);
        }
        "sk-ecdsa-sha2-nistp256-cert-v01@openssh.com" => {
            let curve = cur.read_string()?;
            let q = cur.read_string()?;
            let app = cur.read_string()?;
            if curve != b"nistp256" || q.is_empty() || app.is_empty() {
                return Err(CryptoError::InvalidPublicKey);
            }
            push_ssh_string(&mut plain, b"sk-ecdsa-sha2-nistp256@openssh.com");
            push_ssh_string(&mut plain, curve);
            push_ssh_string(&mut plain, q);
            push_ssh_string(&mut plain, app);
        }
        "ssh-rsa-cert-v01@openssh.com" => {
            let e = cur.read_string()?;
            let n = cur.read_string()?;
            if e.is_empty() || n.is_empty() {
                return Err(CryptoError::InvalidPublicKey);
            }
            push_ssh_string(&mut plain, b"ssh-rsa");
            push_ssh_string(&mut plain, e);
            push_ssh_string(&mut plain, n);
        }
        _ => return Err(CryptoError::InvalidPublicKey),
    }
    Ok(plain)
}

fn parse_principals(buf: &[u8]) -> Result<Vec<String>, CryptoError> {
    let mut cur = WireCursor::new(buf);
    let mut out = Vec::new();
    while !cur.is_eof() {
        if out.len() >= 16 {
            return Err(CryptoError::InvalidPublicKey);
        }
        let raw = cur.read_string()?;
        let name = sanitize_display_string(raw, 64)?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@'))
        {
            return Err(CryptoError::InvalidPublicKey);
        }
        out.push(name);
    }
    Ok(out)
}

fn extract_ca_key_type(sig_key_raw: &[u8]) -> Result<String, CryptoError> {
    let mut cur = WireCursor::new(sig_key_raw);
    let type_bytes = cur.read_string()?;
    let key_type = std::str::from_utf8(type_bytes).map_err(|_| CryptoError::InvalidPublicKey)?;
    if !SUPPORTED_CA_KEY_TYPES.contains(&key_type) {
        return Err(CryptoError::InvalidPublicKey);
    }
    if key_type == "ssh-ed25519" {
        let pk = cur.read_string()?;
        if pk.len() != 32 || !cur.is_eof() {
            return Err(CryptoError::InvalidPublicKey);
        }
    } else if cur.is_eof() {
        return Err(CryptoError::InvalidPublicKey);
    }
    Ok(key_type.to_string())
}

fn sanitize_display_string(raw: &[u8], max_len: usize) -> Result<String, CryptoError> {
    if raw.len() > max_len {
        return Err(CryptoError::InvalidPublicKey);
    }
    let s = std::str::from_utf8(raw).map_err(|_| CryptoError::InvalidPublicKey)?;
    if s.bytes().any(|b| {
        !(0x20..=0x7e).contains(&b) || matches!(b, b'`' | b'$' | b';' | b'|' | b'&' | b'\\')
    }) {
        return Err(CryptoError::InvalidPublicKey);
    }
    Ok(s.to_string())
}

struct WireCursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> WireCursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos == self.buf.len()
    }

    fn read_u32(&mut self) -> Result<u32, CryptoError> {
        let end = self
            .pos
            .checked_add(4)
            .ok_or(CryptoError::InvalidPublicKey)?;
        if end > self.buf.len() {
            return Err(CryptoError::InvalidPublicKey);
        }
        let val = u32::from_be_bytes(self.buf[self.pos..end].try_into().unwrap());
        self.pos = end;
        Ok(val)
    }

    fn read_u64(&mut self) -> Result<u64, CryptoError> {
        let end = self
            .pos
            .checked_add(8)
            .ok_or(CryptoError::InvalidPublicKey)?;
        if end > self.buf.len() {
            return Err(CryptoError::InvalidPublicKey);
        }
        let val = u64::from_be_bytes(self.buf[self.pos..end].try_into().unwrap());
        self.pos = end;
        Ok(val)
    }

    fn read_string(&mut self) -> Result<&'a [u8], CryptoError> {
        let len = self.read_u32()? as usize;
        let end = self
            .pos
            .checked_add(len)
            .ok_or(CryptoError::InvalidPublicKey)?;
        if end > self.buf.len() {
            return Err(CryptoError::InvalidPublicKey);
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }
}
