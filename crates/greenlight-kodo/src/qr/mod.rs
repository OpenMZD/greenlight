//! Zero-dependency, zero-allocation ISO/IEC 18004 QR Code Model 2 encoder.
//!
//! Supports:
//! - Compact Alphanumeric mode (`0-9 A-Z $%*+-./:`):
//!   - Version 2-Q (`25x25`, 25% ECC, max `29` chars, e.g. `HTTP://GREENLIGHT.LOCAL` or
//!     `HTTP://192.168.100.1`; intentionally kept at V2-Q rather than V1-Q so the 32% center
//!     Flying-M crest retains >= 2 spare RS codewords)
//!   - Version 3-H (`29x29`, 30% max ECC, max `35` chars)
//! - Byte-mode fallback (Versions 1..=4, EC-M, up to `62` bytes).
//!
//! Encodes once when a setup URL arrives into a fixed stack-allocated `[u8; 172]` bitset
//! (zero per-frame heap allocations).

mod matrix;

#[cfg(test)]
pub(crate) use matrix::format_info_bits;
use matrix::{
    apply_mask, evaluate_penalty, place_data_bits, place_function_patterns, write_format_info,
};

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

    #[inline]
    pub(super) fn set(&mut self, row: usize, col: usize, dark: bool) {
        let idx = row * (self.dim as usize) + col;
        let mask = 1u8 << (idx & 7);
        if dark {
            self.bits[idx >> 3] |= mask;
        } else {
            self.bits[idx >> 3] &= !mask;
        }
    }
}

/// ISO/IEC 18004 Table 9 parameters for a QR version + error-correction level.
#[derive(Clone, Copy)]
pub(super) struct VersionSpec {
    pub(super) version: u8,
    pub(super) dim: usize,
    pub(super) ec_level: QrEcLevel,
    pub(super) max_len: usize,
    pub(super) data_cw: usize,
    pub(super) ec_cw_per_block: usize,
    pub(super) blocks: usize,
    pub(super) align_center: usize, // 0 for Version 1 (no alignment pattern)
}

const SPEC_V2_Q_ALNUM: VersionSpec = VersionSpec {
    version: 2,
    dim: 25,
    ec_level: QrEcLevel::Q,
    max_len: QR_V2_Q_MAX_ALNUM_CHARS,
    data_cw: 22,
    ec_cw_per_block: 22,
    blocks: 1,
    align_center: 18,
};

const SPEC_V3_H_ALNUM: VersionSpec = VersionSpec {
    version: 3,
    dim: 29,
    ec_level: QrEcLevel::H,
    max_len: QR_V3_H_MAX_ALNUM_CHARS,
    data_cw: 26,
    ec_cw_per_block: 22,
    blocks: 2,
    align_center: 22,
};

const SPECS_M_BYTE: [VersionSpec; 4] = [
    VersionSpec {
        version: 1,
        dim: 21,
        ec_level: QrEcLevel::M,
        max_len: 14,
        data_cw: 16,
        ec_cw_per_block: 10,
        blocks: 1,
        align_center: 0,
    },
    VersionSpec {
        version: 2,
        dim: 25,
        ec_level: QrEcLevel::M,
        max_len: 26,
        data_cw: 28,
        ec_cw_per_block: 16,
        blocks: 1,
        align_center: 18,
    },
    VersionSpec {
        version: 3,
        dim: 29,
        ec_level: QrEcLevel::M,
        max_len: 42,
        data_cw: 44,
        ec_cw_per_block: 26,
        blocks: 1,
        align_center: 22,
    },
    VersionSpec {
        version: 4,
        dim: 33,
        ec_level: QrEcLevel::M,
        max_len: 62,
        data_cw: 64,
        ec_cw_per_block: 18,
        blocks: 2,
        align_center: 26,
    },
];

/// Map a byte to its ISO/IEC 18004 Table 5 Alphanumeric value (`0..=44`), or `None`.
#[inline]
const fn alnum_value(b: u8) -> Option<u32> {
    match b {
        b'0'..=b'9' => Some((b - b'0') as u32),
        b'A'..=b'Z' => Some((b - b'A' + 10) as u32),
        b' ' => Some(36),
        b'$' => Some(37),
        b'%' => Some(38),
        b'*' => Some(39),
        b'+' => Some(40),
        b'-' => Some(41),
        b'.' => Some(42),
        b'/' => Some(43),
        b':' => Some(44),
        _ => None,
    }
}

/// True when every byte in `payload` belongs to the ISO/IEC 18004 Alphanumeric character set.
#[inline]
pub fn is_alphanumeric(payload: &[u8]) -> bool {
    !payload.is_empty() && payload.iter().all(|&b| alnum_value(b).is_some())
}

/// Encode `text` in ISO/IEC 18004 Alphanumeric Mode at Version 2-Q (`25x25`, 25% ECC, max 29 chars).
pub fn encode_alphanumeric_v2q(text: &str) -> Option<QrMatrix> {
    encode_alphanumeric_with_spec(text.as_bytes(), &SPEC_V2_Q_ALNUM)
}

/// Encode `text` in ISO/IEC 18004 Alphanumeric Mode at Version 3-H (`29x29`, 30% max ECC, max 35 chars).
pub fn encode_alphanumeric_v3h(text: &str) -> Option<QrMatrix> {
    encode_alphanumeric_with_spec(text.as_bytes(), &SPEC_V3_H_ALNUM)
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
            let spec = if slice.len() <= QR_V2_Q_MAX_ALNUM_CHARS {
                &SPEC_V2_Q_ALNUM
            } else {
                &SPEC_V3_H_ALNUM
            };
            return encode_alphanumeric_with_spec(slice, spec);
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
    let spec = SPECS_M_BYTE
        .iter()
        .copied()
        .find(|s| payload.len() <= s.max_len)?;

    let mut data_buf = [0u8; 64];
    build_byte_mode_codewords(payload, spec.data_cw, &mut data_buf);
    Some(finish_qr_matrix(&spec, &data_buf[..spec.data_cw]))
}

/// Encode UTF-8 text (typically a setup URL) into a Version 1..=4 EC-M QR matrix.
pub fn encode_url_ec_m(url: &str) -> Option<QrMatrix> {
    encode_ec_m(url.as_bytes())
}

fn encode_alphanumeric_with_spec(payload: &[u8], spec: &VersionSpec) -> Option<QrMatrix> {
    if payload.is_empty() || payload.len() > spec.max_len || !is_alphanumeric(payload) {
        return None;
    }
    let mut data_buf = [0u8; 64];
    build_alphanumeric_codewords(payload, spec.data_cw, &mut data_buf);
    Some(finish_qr_matrix(spec, &data_buf[..spec.data_cw]))
}

fn finish_qr_matrix(spec: &VersionSpec, data_cw: &[u8]) -> QrMatrix {
    let mut final_cw = [0u8; 100];
    let total_cw = build_interleaved_codewords(spec, data_cw, &mut final_cw);

    let mut base = QrMatrix {
        dim: spec.dim as u8,
        ec_level: spec.ec_level,
        bits: [0u8; QR_BITS_BYTES],
    };
    let mut func = QrMatrix {
        dim: spec.dim as u8,
        ec_level: spec.ec_level,
        bits: [0u8; QR_BITS_BYTES],
    };
    place_function_patterns(spec, &mut base, &mut func);
    place_data_bits(spec, &final_cw[..total_cw], &func, &mut base);

    let mut best = base;
    let mut best_penalty = u32::MAX;
    for mask_id in 0u8..8u8 {
        let mut cand = base;
        apply_mask(spec.dim, mask_id, &func, &mut cand);
        write_format_info(spec.dim, spec.ec_level, mask_id, &mut cand);
        let pen = evaluate_penalty(&cand);
        if pen < best_penalty {
            best_penalty = pen;
            best = cand;
        }
    }
    best
}

fn push_bits(buf: &mut [u8], bit_pos: &mut usize, val: u32, count: usize) {
    for shift in (0..count).rev() {
        if ((val >> shift) & 1) != 0 {
            buf[*bit_pos >> 3] |= 0x80u8 >> (*bit_pos & 7);
        }
        *bit_pos += 1;
    }
}

fn finalize_data_codewords(out: &mut [u8; 64], bit_pos: &mut usize, data_cw: usize) {
    let cap_bits = data_cw * 8;
    let term = (cap_bits - *bit_pos).min(4);
    *bit_pos += term;
    if !(*bit_pos).is_multiple_of(8) {
        *bit_pos += 8 - (*bit_pos % 8);
    }
    let mut byte_idx = *bit_pos / 8;
    let mut pad_toggle = false;
    while byte_idx < data_cw {
        out[byte_idx] = if pad_toggle { 0x11 } else { 0xEC };
        pad_toggle = !pad_toggle;
        byte_idx += 1;
    }
}

fn build_alphanumeric_codewords(payload: &[u8], data_cw: usize, out: &mut [u8; 64]) {
    let mut bit_pos = 0usize;
    push_bits(out, &mut bit_pos, 0b0010, 4); // Alphanumeric mode
    push_bits(out, &mut bit_pos, payload.len() as u32, 9); // V1..V9 char count = 9 bits
    let mut i = 0usize;
    while i + 1 < payload.len() {
        let v0 = alnum_value(payload[i]).unwrap_or(0);
        let v1 = alnum_value(payload[i + 1]).unwrap_or(0);
        push_bits(out, &mut bit_pos, v0 * 45 + v1, 11);
        i += 2;
    }
    if i < payload.len() {
        let v = alnum_value(payload[i]).unwrap_or(0);
        push_bits(out, &mut bit_pos, v, 6);
    }
    finalize_data_codewords(out, &mut bit_pos, data_cw);
}

fn build_byte_mode_codewords(payload: &[u8], data_cw: usize, out: &mut [u8; 64]) {
    let mut bit_pos = 0usize;
    push_bits(out, &mut bit_pos, 0b0100, 4); // Byte mode
    push_bits(out, &mut bit_pos, payload.len() as u32, 8); // V1..V9 char count = 8 bits
    for &b in payload {
        push_bits(out, &mut bit_pos, u32::from(b), 8);
    }
    finalize_data_codewords(out, &mut bit_pos, data_cw);
}

#[inline]
fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut prod = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            prod ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1D; // GF(2^8) primitive polynomial x^8 + x^4 + x^3 + x^2 + 1 (0x11D)
        }
        b >>= 1;
    }
    prod
}

fn rs_remainder(data: &[u8], ec_len: usize, out: &mut [u8]) {
    let mut poly = [0u8; 32];
    poly[ec_len - 1] = 1;
    let mut root = 1u8;
    for _ in 0..ec_len {
        for j in 0..ec_len {
            let cur = gf_mul(poly[j], root);
            poly[j] = if j + 1 < ec_len {
                cur ^ poly[j + 1]
            } else {
                cur
            };
        }
        root = gf_mul(root, 2);
    }
    out[..ec_len].fill(0);
    for &b in data {
        let factor = b ^ out[0];
        for j in 0..(ec_len - 1) {
            out[j] = out[j + 1] ^ gf_mul(poly[j], factor);
        }
        out[ec_len - 1] = gf_mul(poly[ec_len - 1], factor);
    }
}

fn build_interleaved_codewords(spec: &VersionSpec, data: &[u8], out: &mut [u8; 100]) -> usize {
    let block_data_len = spec.data_cw / spec.blocks;
    let ec_len = spec.ec_cw_per_block;
    let mut ec_blocks = [[0u8; 32]; 2];
    for (bi, ec_slot) in ec_blocks.iter_mut().enumerate().take(spec.blocks) {
        let start = bi * block_data_len;
        rs_remainder(&data[start..start + block_data_len], ec_len, ec_slot);
    }
    let mut pos = 0usize;
    for i in 0..block_data_len {
        for b in 0..spec.blocks {
            out[pos] = data[b * block_data_len + i];
            pos += 1;
        }
    }
    for i in 0..ec_len {
        for ec_slot in ec_blocks.iter().take(spec.blocks) {
            out[pos] = ec_slot[i];
            pos += 1;
        }
    }
    pos
}

#[cfg(test)]
mod tests;
