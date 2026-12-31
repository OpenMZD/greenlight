// SPDX-License-Identifier: GPL-3.0-or-later
//! Strict RFC 4648 Base64 codec (`base64`) and OpenSSH Ed25519 private/public key formatter
//! (`ssh-key`) with OS CSPRNG key generation and RAM zeroization.

use super::{CryptoError, Ed25519PublicKey, zeroize_bytes};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ssh_key::{
    LineEnding, PrivateKey, PublicKey,
    private::{Ed25519Keypair, KeypairData},
    public::{Ed25519PublicKey as SshEd25519PublicKey, KeyData},
};
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;

/// Encode `input` as standard RFC 4648 Base64 with `=` padding.
pub fn base64_encode(input: &[u8]) -> String {
    STANDARD.encode(input)
}

/// Strictly decode standard RFC 4648 Base64 (no whitespace, canonical zero trailing pad bits).
pub fn base64_decode_strict(input: &str) -> Result<Vec<u8>, CryptoError> {
    if input.is_empty() {
        return Err(CryptoError::InvalidHex(
            "invalid base64 length (must be non-empty)".to_string(),
        ));
    }
    STANDARD
        .decode(input.as_bytes())
        .map_err(|e| CryptoError::InvalidHex(format!("invalid base64: {e}")))
}

/// Read `buf.len()` cryptographically secure random bytes from `/dev/urandom` (`O_NOFOLLOW`).
pub fn fill_os_random(buf: &mut [u8]) -> io::Result<()> {
    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/dev/urandom")?;
    f.read_exact(buf)
}

/// Format an OpenSSH public key line (`ssh-ed25519 <base64> <comment>`).
pub fn format_openssh_ed25519_public(pk: &Ed25519PublicKey, comment: &str) -> String {
    let key = PublicKey::new(KeyData::Ed25519(SshEd25519PublicKey(pk.0)), comment);
    key.to_openssh()
        .expect("Ed25519 OpenSSH public key formatting is infallible")
}

/// Generate a fresh Ed25519 host keypair from OS CSPRNG (`/dev/urandom`) and format its
/// unencrypted OpenSSH v1 private key PEM (`-----BEGIN OPENSSH PRIVATE KEY-----`) along with
/// its public key line. All intermediate key bytes are scrubbed from RAM before returning.
pub fn generate_openssh_ed25519_keypair(comment: &str) -> io::Result<(String, String)> {
    let mut seed = [0u8; 32];
    fill_os_random(&mut seed)?;
    let keypair = Ed25519Keypair::from_seed(&seed);
    zeroize_bytes(&mut seed);
    let priv_key = PrivateKey::new(KeypairData::from(keypair), comment)
        .map_err(|e| io::Error::other(format!("construct Ed25519 OpenSSH private key: {e}")))?;
    let pem = priv_key
        .to_openssh(LineEnding::LF)
        .map_err(|e| io::Error::other(format!("encode Ed25519 OpenSSH private key: {e}")))?
        .to_string();
    let pub_line = priv_key
        .public_key()
        .to_openssh()
        .map_err(|e| io::Error::other(format!("encode Ed25519 OpenSSH public key: {e}")))?;
    Ok((pem, pub_line))
}

/// Deterministically encode an Ed25519 32-byte seed into an OpenSSH v1 private key PEM
/// (`PROTOCOL.key` format, cipher `"none"`, kdf `"none"`, 8-byte block padding).
pub fn format_openssh_ed25519_private_pem(
    seed: &[u8; 32],
    _check_int: u32,
    comment: &str,
) -> String {
    let keypair = Ed25519Keypair::from_seed(seed);
    let priv_key = PrivateKey::new(KeypairData::from(keypair), comment)
        .expect("Ed25519 OpenSSH private key construction is infallible");
    priv_key
        .to_openssh(LineEnding::LF)
        .expect("Ed25519 OpenSSH private key formatting is infallible")
        .to_string()
}
