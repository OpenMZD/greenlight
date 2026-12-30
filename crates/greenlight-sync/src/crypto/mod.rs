//! Pure-Rust, zero-external-dependency cryptographic primitives for signed OTA
//! verification (with minimal `unsafe` confined solely to volatile secret zeroization):
//! - FIPS 180-4 SHA-256 (streaming file verification & manifest hashing)
//! - FIPS 180-4 SHA-512 (RFC 8032 Ed25519 digest engine)
//! - RFC 8032 Ed25519 strict canonical signature verification & signing
//!
//! Verified against official NIST FIPS 180-4 and RFC 8032 §7.1 test vectors
//! (and cross-checked against OpenSSL `ED25519` keys).

mod ed25519;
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

use ed25519::{ed25519_public_from_seed, ed25519_sign, ed25519_verify};
use std::fmt;
use std::sync::atomic::{Ordering, compiler_fence};

/// Overwrite a sensitive byte slice with zeros using volatile writes + a `SeqCst`
/// compiler fence so the optimizer cannot elide secret scrubbing.
pub fn zeroize_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: `b` is a valid, uniquely borrowed `&mut u8` inside `buf`.
        unsafe {
            std::ptr::write_volatile(b, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

/// Overwrite a sensitive `String`'s backing bytes with zeros before clearing it.
pub fn zeroize_string(s: &mut String) {
    // SAFETY: writing ASCII NUL (`0x00`) bytes preserves valid UTF-8 before `clear()`.
    unsafe {
        zeroize_bytes(s.as_bytes_mut());
    }
    s.clear();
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
        ed25519_verify(&self.0, message, &sig.0)
    }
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

/// Ed25519 signing seed (32-byte private key seed per RFC 8032 §5.1.5).
///
/// The secret seed is zeroized on drop and redacted in [`fmt::Debug`].
#[derive(Clone)]
pub struct Ed25519SigningKey {
    seed: [u8; 32],
    public: Ed25519PublicKey,
}

impl Drop for Ed25519SigningKey {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.seed);
    }
}

impl fmt::Debug for Ed25519SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ed25519SigningKey")
            .field("seed", &"<redacted>")
            .field("public", &self.public)
            .finish()
    }
}

impl Ed25519SigningKey {
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let public = Ed25519PublicKey(ed25519_public_from_seed(&seed));
        Self { seed, public }
    }

    pub fn from_seed_hex(s: &str) -> Result<Self, CryptoError> {
        let seed = decode_hex_array::<32>(s)?;
        Ok(Self::from_seed(seed))
    }

    pub fn public_key(&self) -> Ed25519PublicKey {
        self.public
    }

    pub fn sign(&self, message: &[u8]) -> Ed25519Signature {
        Ed25519Signature(ed25519_sign(&self.seed, &self.public.0, message))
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

impl std::error::Error for CryptoError {}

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
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
