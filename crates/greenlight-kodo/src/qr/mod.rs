// SPDX-License-Identifier: GPL-3.0-or-later
//! ISO/IEC 18004 QR Code Model 2 encoder backed by the standard `qrcode` crate.
//!
//! Supports:
//! - Compact Alphanumeric mode (`0-9 A-Z $%*+-./:`):
//!   - Version 2-Q (`25x25`, 25% ECC, max `29` chars, e.g. `HTTP://GREENLIGHT.LOCAL` or
//!     `HTTP://192.168.100.1`; intentionally pinned at V2-Q rather than V1-Q so the 32% center
//!     Flying-M crest retains >= 2 spare RS codewords)
//!   - Version 3-H (`29x29`, 30% max ECC, max `35` chars)
//! - Byte-mode fallback (Versions 1..=4, EC-M, up to `62` bytes).
//!
//! Encodes once when a setup URL arrives into a fixed stack-allocated `[u8; 172]` bitset
//! (zero per-frame heap allocations during 60 FPS rendering).

use qrcode::bits::Bits;
use qrcode::{Color, EcLevel, QrCode, Version};

/// Fixed byte capacity for the QR module bitset (`ceil(33 * 33 / 8) = 137 <= 172` bytes).
pub const QR_BITS_BYTES: usize = 172;
/// Maximum byte-mode payload length supported by Version 4 EC-M (`62` bytes).
pub const QR_MAX_PAYLOAD_BYTES: usize = 62;
/// Maximum Alphanumeric characters supported by Version 2-Q (`25x25`, 25% ECC).
pub const QR_V2_Q_MAX_ALNUM_CHARS: usize = 29;
/// Maximum Alphanumeric characters supported by Version 3-H (`29x29`, 30% max ECC).
pub const QR_V3_H_MAX_ALNUM_CHARS: usize = 35;
/// Maximum QR matrix side length supported (Version 4 = `33` modules).
pub const QR_MAX_DIM: usize = 33;

const BYTE_M_VERSION_CAPS: [(i16, usize); 4] = [(1, 14), (2, 26), (3, 42), (4, 62)];

/// ISO/IEC 18004 Error Correction Level supported by Greenlight QR matrices.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum QrEcLevel {
    /// Level M (~15% recovery, format indicator `0b00`, used by byte-mode fallback).
    #[default]
    M,
    /// Level Q (~25% recovery, format indicator `0b11`, default for compact V2-Q setup URLs).
    Q,
    /// Level H (~30% max recovery, format indicator `0b10`, used by V3-H Alphanumeric URLs).
    H,
}

impl QrEcLevel {
    /// 2-bit ISO/IEC 18004 Table 12 format-information EC level indicator.
    #[inline]
    pub const fn format_bits(self) -> u16 {
        match self {
            Self::M => 0b00,
            Self::Q => 0b11,
            Self::H => 0b10,
        }
    }

    const fn to_crate(self) -> EcLevel {
        match self {
            Self::M => EcLevel::M,
            Self::Q => EcLevel::Q,
            Self::H => EcLevel::H,
        }
    }
}

/// Compact, zero-allocation stack QR matrix (`dim` is `0` when empty, else `21 | 25 | 29 | 33`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QrMatrix {
    pub dim: u8,
    pub ec_level: QrEcLevel,
    pub bits: [u8; QR_BITS_BYTES],
}

impl Default for QrMatrix {
    fn default() -> Self {
        Self::empty()
    }
}

impl QrMatrix {
    /// Empty (unset) QR matrix (`dim == 0`).
    pub const fn empty() -> Self {
        Self {
            dim: 0,
            ec_level: QrEcLevel::M,
            bits: [0u8; QR_BITS_BYTES],
        }
    }

    /// True if module `(row, col)` is dark (`false` when out-of-bounds or empty).
    #[inline]
    pub const fn module(&self, row: usize, col: usize) -> bool {
        let d = self.dim as usize;
        if d == 0 || row >= d || col >= d {
            return false;
        }
        let idx = row * d + col;
        (self.bits[idx >> 3] & (1u8 << (idx & 7))) != 0
    }

    fn from_qr_code(code: QrCode, ec_level: QrEcLevel) -> Option<Self> {
        let dim = code.width();
        if dim == 0 || dim > QR_MAX_DIM {
            return None;
        }
        let mut bits = [0u8; QR_BITS_BYTES];
        for (idx, color) in code.into_colors().into_iter().enumerate() {
            if color == Color::Dark {
                bits[idx >> 3] |= 1u8 << (idx & 7);
            }
        }
        Some(Self {
            dim: dim as u8,
            ec_level,
            bits,
        })
    }
}

/// True when every byte in `payload` belongs to the ISO/IEC 18004 Alphanumeric character set.
#[inline]
pub fn is_alphanumeric(payload: &[u8]) -> bool {
    !payload.is_empty()
        && payload.iter().all(|&b| {
            matches!(
                b,
                b'0'..=b'9'
                    | b'A'..=b'Z'
                    | b' '
                    | b'$'
                    | b'%'
                    | b'*'
                    | b'+'
                    | b'-'
                    | b'.'
                    | b'/'
                    | b':'
            )
        })
}

/// Encode `text` in ISO/IEC 18004 Alphanumeric Mode at Version 2-Q (`25x25`, 25% ECC, max 29 chars).
pub fn encode_alphanumeric_v2q(text: &str) -> Option<QrMatrix> {
    encode_alphanumeric(text.as_bytes(), 2, QrEcLevel::Q, QR_V2_Q_MAX_ALNUM_CHARS)
}

/// Encode `text` in ISO/IEC 18004 Alphanumeric Mode at Version 3-H (`29x29`, 30% max ECC, max 35 chars).
pub fn encode_alphanumeric_v3h(text: &str) -> Option<QrMatrix> {
    encode_alphanumeric(text.as_bytes(), 3, QrEcLevel::H, QR_V3_H_MAX_ALNUM_CHARS)
}

/// Encode a companion setup URL using the most compact high-ECC representation:
/// - ISO Alphanumeric Version 2-Q (`25x25`, 25% ECC) when `<= 29` Alphanumeric chars (normalizing
///   case-insensitive `"http://"` scheme prefix to `"HTTP://"` per RFC 3986);
/// - ISO Alphanumeric Version 3-H (`29x29`, 30% max ECC) when `30..=35` Alphanumeric chars;
/// - Byte-mode Version 1..=4 EC-M fallback (up to `62` bytes) for arbitrary URLs.
pub fn encode_setup_url(url: &str) -> Option<QrMatrix> {
    let bytes = url.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    if bytes.len() <= QR_V3_H_MAX_ALNUM_CHARS {
        let mut normalized = [0u8; QR_V3_H_MAX_ALNUM_CHARS];
        normalized[..bytes.len()].copy_from_slice(bytes);
        if bytes
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"http://"))
        {
            normalized[..4].copy_from_slice(b"HTTP");
        }
        let slice = &normalized[..bytes.len()];
        if is_alphanumeric(slice) {
            return if slice.len() <= QR_V2_Q_MAX_ALNUM_CHARS {
                encode_alphanumeric(slice, 2, QrEcLevel::Q, QR_V2_Q_MAX_ALNUM_CHARS)
            } else {
                encode_alphanumeric(slice, 3, QrEcLevel::H, QR_V3_H_MAX_ALNUM_CHARS)
            };
        }
    }
    encode_ec_m(bytes)
}

/// Encode `payload` in ISO/IEC 18004 Byte Mode at Error Correction Level M (Versions 1..=4).
///
/// Returns `None` if `payload` is empty or exceeds [`QR_MAX_PAYLOAD_BYTES`] (`62` bytes).
pub fn encode_ec_m(payload: &[u8]) -> Option<QrMatrix> {
    if payload.is_empty() || payload.len() > QR_MAX_PAYLOAD_BYTES {
        return None;
    }
    let version = BYTE_M_VERSION_CAPS
        .iter()
        .find_map(|&(v, cap)| (payload.len() <= cap).then_some(v))?;
    let mut bits = Bits::new(Version::Normal(version));
    bits.push_byte_data(payload).ok()?;
    bits.push_terminator(EcLevel::M).ok()?;
    let code = QrCode::with_bits(bits, EcLevel::M).ok()?;
    QrMatrix::from_qr_code(code, QrEcLevel::M)
}

/// Encode UTF-8 text (typically a setup URL) into a Version 1..=4 EC-M QR matrix.
pub fn encode_url_ec_m(url: &str) -> Option<QrMatrix> {
    encode_ec_m(url.as_bytes())
}

fn encode_alphanumeric(
    payload: &[u8],
    version: i16,
    ec_level: QrEcLevel,
    max_len: usize,
) -> Option<QrMatrix> {
    if payload.is_empty() || payload.len() > max_len || !is_alphanumeric(payload) {
        return None;
    }
    let crate_ec = ec_level.to_crate();
    let mut bits = Bits::new(Version::Normal(version));
    bits.push_alphanumeric_data(payload).ok()?;
    bits.push_terminator(crate_ec).ok()?;
    let code = QrCode::with_bits(bits, crate_ec).ok()?;
    QrMatrix::from_qr_code(code, ec_level)
}

#[cfg(test)]
mod tests;
