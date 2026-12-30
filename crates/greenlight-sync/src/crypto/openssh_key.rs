// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure-Rust strict RFC 4648 Base64 codec and OpenSSH Ed25519 private/public key wire formatter
//! (`openssh-key-v1`), backed by [`super::Ed25519SigningKey`] with volatile RAM zeroization.

use super::{CryptoError, Ed25519PublicKey, Ed25519SigningKey, zeroize_bytes};
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encode `input` as standard RFC 4648 Base64 with `=` padding.
pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, rem) = input.as_chunks::<3>();
    for c in chunks {
        let n = (u32::from(c[0]) << 16) | (u32::from(c[1]) << 8) | u32::from(c[2]);
        out.push(B64_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(B64_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        out.push(B64_ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        out.push(B64_ALPHABET[(n & 0x3f) as usize] as char);
    }
    match rem.len() {
        1 => {
            let n = u32::from(rem[0]) << 16;
            out.push(B64_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
            out.push(B64_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = (u32::from(rem[0]) << 16) | (u32::from(rem[1]) << 8);
            out.push(B64_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
            out.push(B64_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
            out.push(B64_ALPHABET[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// Strictly decode standard RFC 4648 Base64 (no whitespace, canonical zero trailing pad bits).
pub fn base64_decode_strict(input: &str) -> Result<Vec<u8>, CryptoError> {
    let bytes = input.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return Err(CryptoError::InvalidHex(
            "invalid base64 length (must be non-empty multiple of 4)".to_string(),
        ));
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let total_quads = bytes.len() / 4;
    for (qi, quad) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let is_last = qi + 1 == total_quads;
        let a = b64_val(quad[0])?;
        let b = b64_val(quad[1])?;
        if quad[2] == b'=' {
            if !is_last || quad[3] != b'=' {
                return Err(CryptoError::InvalidHex(
                    "invalid base64 padding position".to_string(),
                ));
            }
            if (b & 0x0f) != 0 {
                return Err(CryptoError::InvalidHex(
                    "non-canonical base64 trailing bits".to_string(),
                ));
            }
            out.push((a << 2) | (b >> 4));
        } else if quad[3] == b'=' {
            if !is_last {
                return Err(CryptoError::InvalidHex(
                    "invalid base64 padding before final block".to_string(),
                ));
            }
            let c = b64_val(quad[2])?;
            if (c & 0x03) != 0 {
                return Err(CryptoError::InvalidHex(
                    "non-canonical base64 trailing bits".to_string(),
                ));
            }
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
        } else {
            let c = b64_val(quad[2])?;
            let d = b64_val(quad[3])?;
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
            out.push((c << 6) | d);
        }
    }
    Ok(out)
}

fn b64_val(b: u8) -> Result<u8, CryptoError> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(CryptoError::InvalidHex(format!(
            "invalid base64 byte 0x{b:02x}"
        ))),
    }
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
    let mut blob = Vec::with_capacity(51);
    push_ssh_string(&mut blob, b"ssh-ed25519");
    push_ssh_string(&mut blob, &pk.0);
    let b64 = base64_encode(&blob);
    if comment.is_empty() {
        format!("ssh-ed25519 {b64}")
    } else {
        format!("ssh-ed25519 {b64} {comment}")
    }
}

/// Generate a fresh Ed25519 host keypair from OS CSPRNG (`/dev/urandom`) and format its
/// unencrypted OpenSSH v1 private key PEM (`-----BEGIN OPENSSH PRIVATE KEY-----`) along with
/// its public key line. All intermediate key bytes are scrubbed from RAM before returning.
pub fn generate_openssh_ed25519_keypair(comment: &str) -> io::Result<(String, String)> {
    let mut seed = [0u8; 32];
    let mut check_bytes = [0u8; 4];
    fill_os_random(&mut seed)?;
    if let Err(e) = fill_os_random(&mut check_bytes) {
        zeroize_bytes(&mut seed);
        return Err(e);
    }
    let check_int = u32::from_be_bytes(check_bytes);
    zeroize_bytes(&mut check_bytes);

    let pem = format_openssh_ed25519_private_pem(&seed, check_int, comment);
    let sk = Ed25519SigningKey::from_seed(seed);
    let pub_line = format_openssh_ed25519_public(&sk.public_key(), comment);
    zeroize_bytes(&mut seed);
    Ok((pem, pub_line))
}

/// Deterministically encode an Ed25519 32-byte seed into an OpenSSH v1 private key PEM
/// (`PROTOCOL.key` format, cipher `"none"`, kdf `"none"`, 8-byte block padding).
pub fn format_openssh_ed25519_private_pem(
    seed: &[u8; 32],
    check_int: u32,
    comment: &str,
) -> String {
    let sk = Ed25519SigningKey::from_seed(*seed);
    let pk = sk.public_key().0;

    let mut pub_blob = Vec::with_capacity(51);
    push_ssh_string(&mut pub_blob, b"ssh-ed25519");
    push_ssh_string(&mut pub_blob, &pk);

    let mut priv_secret = [0u8; 64];
    priv_secret[..32].copy_from_slice(seed);
    priv_secret[32..].copy_from_slice(&pk);

    let mut priv_block = Vec::with_capacity(160);
    priv_block.extend_from_slice(&check_int.to_be_bytes());
    priv_block.extend_from_slice(&check_int.to_be_bytes());
    push_ssh_string(&mut priv_block, b"ssh-ed25519");
    push_ssh_string(&mut priv_block, &pk);
    push_ssh_string(&mut priv_block, &priv_secret);
    push_ssh_string(&mut priv_block, comment.as_bytes());

    let mut pad = 1u8;
    while !priv_block.len().is_multiple_of(8) {
        priv_block.push(pad);
        pad = pad.wrapping_add(1);
    }

    let mut key_blob = Vec::with_capacity(256);
    key_blob.extend_from_slice(b"openssh-key-v1\0");
    push_ssh_string(&mut key_blob, b"none");
    push_ssh_string(&mut key_blob, b"none");
    push_ssh_string(&mut key_blob, b"");
    key_blob.extend_from_slice(&1u32.to_be_bytes());
    push_ssh_string(&mut key_blob, &pub_blob);
    push_ssh_string(&mut key_blob, &priv_block);

    let b64 = base64_encode(&key_blob);
    zeroize_bytes(&mut priv_secret);
    zeroize_bytes(&mut priv_block);
    zeroize_bytes(&mut key_blob);

    let mut pem = String::with_capacity(b64.len() + 96);
    pem.push_str("-----BEGIN OPENSSH PRIVATE KEY-----\n");
    for chunk in b64.as_bytes().chunks(70) {
        pem.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
        pem.push('\n');
    }
    pem.push_str("-----END OPENSSH PRIVATE KEY-----\n");
    pem
}

fn push_ssh_string(dst: &mut Vec<u8>, data: &[u8]) {
    dst.extend_from_slice(&(data.len() as u32).to_be_bytes());
    dst.extend_from_slice(data);
}
