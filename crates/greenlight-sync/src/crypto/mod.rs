// SPDX-License-Identifier: GPL-3.0-or-later
//! Cryptographic primitives for signed OTA verification and OpenSSH key/certificate handling,
//! backed by standard audited RustCrypto crates (`sha2`, `ed25519-dalek`, `ssh-key`, `base64`,
//! `subtle`, `zeroize`):
//! - FIPS 180-4 SHA-256 and SHA-512
//! - RFC 8032 Ed25519 strict canonical signature verification and signing
//! - OpenSSH v1 Ed25519 key generation and v01 certificate parsing

mod openssh_cert;
mod openssh_key;
mod sha;

pub(crate) use openssh_cert::validate_openssh_host_cert_file;
pub use openssh_cert::{
    ParsedSshCertificate, format_ssh_sha256_fingerprint, host_certificate_path,
    is_openssh_cert_type, parse_openssh_host_cert, parse_openssh_user_cert,
};
pub use openssh_key::{
    base64_decode_strict, base64_encode, fill_os_random, format_openssh_ed25519_private_pem,
    format_openssh_ed25519_public, generate_openssh_ed25519_keypair,
};
pub use sha::{Sha256, Sha512};

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use std::error::Error as StdError;
use std::fmt;
use subtle::ConstantTimeEq;
use zeroize::Zeroize;

/// Overwrite a sensitive byte slice with zeros using volatile writes so the optimizer
/// cannot elide secret scrubbing.
pub fn zeroize_bytes(buf: &mut [u8]) {
    buf.zeroize();
}

/// Overwrite a sensitive `String`'s backing bytes with zeros before clearing it.
pub fn zeroize_string(s: &mut String) {
    s.zeroize();
}

// ── Hex & Digest Types ───────────────────────────────────────────────────────

#[derive(Copy, Clone, PartialEq, Eq, Hash)]
pub struct Sha256Digest(pub [u8; 32]);

impl Sha256Digest {
    pub fn from_hex(s: &str) -> Result<Self, CryptoError> {
        Ok(Self(decode_hex_array::<32>(s)?))
    }

    pub fn to_hex(&self) -> String {
        encode_hex(&self.0)
    }

    pub fn ct_eq(&self, other: &Self) -> bool {
        ct_eq_bytes(&self.0, &other.0)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sha256Digest({})", self.to_hex())
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Hash)]
pub struct Ed25519PublicKey(pub [u8; 32]);

impl Ed25519PublicKey {
    pub fn from_hex(s: &str) -> Result<Self, CryptoError> {
        Ok(Self(decode_hex_array::<32>(s)?))
    }

    pub fn to_hex(&self) -> String {
        encode_hex(&self.0)
    }

    pub fn verify(&self, message: &[u8], sig: &Ed25519Signature) -> Result<(), CryptoError> {
        if !is_canonical_ed25519_y(&self.0) {
            return Err(CryptoError::InvalidPublicKey);
        }
        let vk = VerifyingKey::from_bytes(&self.0).map_err(|_| CryptoError::InvalidPublicKey)?;
        if vk.is_weak() {
            return Err(CryptoError::InvalidPublicKey);
        }

        let r_bytes: [u8; 32] = sig.0[..32].try_into().expect("32-byte R");
        if !is_canonical_ed25519_y(&r_bytes) {
            return Err(CryptoError::InvalidSignatureEncoding);
        }
        let r_vk = VerifyingKey::from_bytes(&r_bytes)
            .map_err(|_| CryptoError::InvalidSignatureEncoding)?;
        if r_vk.is_weak() {
            return Err(CryptoError::InvalidSignatureEncoding);
        }

        let dalek_sig = Signature::from_bytes(&sig.0);
        vk.verify_strict(message, &dalek_sig).map_err(|err| {
            if err
                .source()
                .is_some_and(|src| src.to_string().contains("scalar"))
            {
                CryptoError::NonCanonicalScalar
            } else {
                CryptoError::SignatureMismatch
            }
        })
    }
}

/// True when the 255-bit little-endian Edwards y-coordinate is strictly less than `p = 2^255 - 19`.
fn is_canonical_ed25519_y(bytes: &[u8; 32]) -> bool {
    !((bytes[31] & 0x7f) == 0x7f && bytes[1..31].iter().all(|&b| b == 0xff) && bytes[0] >= 0xed)
}

impl fmt::Display for Ed25519PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for Ed25519PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Ed25519PublicKey({})", self.to_hex())
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub struct Ed25519Signature(pub [u8; 64]);

impl Ed25519Signature {
    pub fn from_hex(s: &str) -> Result<Self, CryptoError> {
        Ok(Self(decode_hex_array::<64>(s)?))
    }

    pub fn to_hex(&self) -> String {
        encode_hex(&self.0)
    }
}

impl fmt::Debug for Ed25519Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Ed25519Signature({})", self.to_hex())
    }
}

/// Ed25519 signing seed (32-byte private key seed per RFC 8032 section 5.1.5).
///
/// The secret key is zeroized on drop via `ed25519-dalek` and redacted in [`fmt::Debug`].
#[derive(Clone)]
pub struct Ed25519SigningKey {
    inner: SigningKey,
}

impl fmt::Debug for Ed25519SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ed25519SigningKey")
            .field("seed", &"<redacted>")
            .field("public", &self.public_key())
            .finish()
    }
}

impl Ed25519SigningKey {
    pub fn from_seed(mut seed: [u8; 32]) -> Self {
        let inner = SigningKey::from_bytes(&seed);
        seed.zeroize();
        Self { inner }
    }

    pub fn from_seed_hex(s: &str) -> Result<Self, CryptoError> {
        let seed = decode_hex_array::<32>(s)?;
        Ok(Self::from_seed(seed))
    }

    pub fn public_key(&self) -> Ed25519PublicKey {
        Ed25519PublicKey(self.inner.verifying_key().to_bytes())
    }

    pub fn sign(&self, message: &[u8]) -> Ed25519Signature {
        Ed25519Signature(self.inner.sign(message).to_bytes())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CryptoError {
    InvalidHex(String),
    InvalidPublicKey,
    InvalidSignatureEncoding,
    NonCanonicalScalar,
    SignatureMismatch,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHex(s) => write!(f, "invalid hex encoding: {s}"),
            Self::InvalidPublicKey => write!(f, "invalid or non-canonical Ed25519 public key"),
            Self::InvalidSignatureEncoding => {
                write!(f, "invalid or non-canonical Ed25519 signature point")
            }
            Self::NonCanonicalScalar => write!(f, "non-canonical Ed25519 scalar S >= L"),
            Self::SignatureMismatch => write!(f, "Ed25519 signature verification failed"),
        }
    }
}

impl StdError for CryptoError {}

pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn decode_hex_array<const N: usize>(s: &str) -> Result<[u8; N], CryptoError> {
    let bytes = s.as_bytes();
    if bytes.len() != N * 2 {
        return Err(CryptoError::InvalidHex(format!(
            "expected {} hex chars, got {}",
            N * 2,
            bytes.len()
        )));
    }
    let mut out = [0u8; N];
    for (i, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, CryptoError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(CryptoError::InvalidHex(format!("non-hex byte 0x{b:02x}"))),
    }
}

pub fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    bool::from(a.ct_eq(b))
}
