//! Zero-dependency, zero-allocation ISO/IEC 18004 QR Code Model 2 encoder (Versions 1..=4, EC-M).
//!
//! Encodes byte-mode payloads up to 62 bytes (e.g. `http://192.168.100.1:8790/?t=<token>`,
//! 41-42 bytes -> Version 3 `29x29` modules) into a fixed stack-allocated `[u8; 172]` bitset.
//! Designed for one-shot invocation when a setup token arrives (zero per-frame allocations).

/// Fixed byte capacity for the QR module bitset (`ceil(33 * 33 / 8) = 137 <= 172` bytes).
pub const QR_BITS_BYTES: usize = 172;
/// Maximum byte-mode payload length supported by Version 4 EC-M (`62` bytes).
pub const QR_MAX_PAYLOAD_BYTES: usize = 62;
/// Maximum QR matrix side length supported (Version 4 = `33` modules).
pub const QR_MAX_DIM: usize = 33;

/// Compact, zero-allocation stack QR matrix (`dim` is `0` when empty, else `21 | 25 | 29 | 33`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QrMatrix {
    pub dim: u8,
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
    fn set(&mut self, row: usize, col: usize, dark: bool) {
        let idx = row * (self.dim as usize) + col;
        let mask = 1u8 << (idx & 7);
        if dark {
            self.bits[idx >> 3] |= mask;
        } else {
            self.bits[idx >> 3] &= !mask;
        }
    }
}

/// ISO/IEC 18004 Table 9 parameters for Versions 1..=4 at Error Correction Level M.
#[derive(Clone, Copy)]
struct VersionSpec {
    version: u8,
    dim: usize,
    max_bytes: usize,
    data_cw: usize,
    ec_cw_per_block: usize,
    blocks: usize,
    align_center: usize, // 0 for Version 1 (no alignment pattern)
}

const SPECS_M: [VersionSpec; 4] = [
    VersionSpec {
        version: 1,
        dim: 21,
        max_bytes: 14,
        data_cw: 16,
        ec_cw_per_block: 10,
        blocks: 1,
        align_center: 0,
    },
    VersionSpec {
        version: 2,
        dim: 25,
        max_bytes: 26,
        data_cw: 28,
        ec_cw_per_block: 16,
        blocks: 1,
        align_center: 18,
    },
    VersionSpec {
        version: 3,
        dim: 29,
        max_bytes: 42,
        data_cw: 44,
        ec_cw_per_block: 26,
        blocks: 1,
        align_center: 22,
    },
    VersionSpec {
        version: 4,
        dim: 33,
        max_bytes: 62,
        data_cw: 64,
        ec_cw_per_block: 18,
        blocks: 2,
        align_center: 26,
    },
];

/// Encode `payload` in ISO/IEC 18004 Byte Mode at Error Correction Level M (Versions 1..=4).
///
/// Returns `None` if `payload` is empty or exceeds [`QR_MAX_PAYLOAD_BYTES`] (`62` bytes).
pub fn encode_ec_m(payload: &[u8]) -> Option<QrMatrix> {
    if payload.is_empty() || payload.len() > QR_MAX_PAYLOAD_BYTES {
        return None;
    }
    let spec = SPECS_M
        .iter()
        .copied()
        .find(|s| payload.len() <= s.max_bytes)?;

    let mut data_buf = [0u8; 64];
    build_byte_mode_codewords(payload, spec.data_cw, &mut data_buf);

    let mut final_cw = [0u8; 100];
    let total_cw = build_interleaved_codewords(&spec, &data_buf[..spec.data_cw], &mut final_cw);

    let mut base = QrMatrix {
        dim: spec.dim as u8,
        bits: [0u8; QR_BITS_BYTES],
    };
    let mut func = QrMatrix {
        dim: spec.dim as u8,
        bits: [0u8; QR_BITS_BYTES],
    };
    place_function_patterns(&spec, &mut base, &mut func);
    place_data_bits(&spec, &final_cw[..total_cw], &func, &mut base);

    let mut best = base;
    let mut best_penalty = u32::MAX;
    for mask_id in 0u8..8u8 {
        let mut cand = base;
        apply_mask(spec.dim, mask_id, &func, &mut cand);
        write_format_info(spec.dim, mask_id, &mut cand);
        let pen = evaluate_penalty(&cand);
        if pen < best_penalty {
            best_penalty = pen;
            best = cand;
        }
    }
    Some(best)
}

/// Encode UTF-8 text (typically a setup URL) into a Version 1..=4 EC-M QR matrix.
pub fn encode_url_ec_m(url: &str) -> Option<QrMatrix> {
    encode_ec_m(url.as_bytes())
}

fn push_bits(buf: &mut [u8], bit_pos: &mut usize, val: u32, count: usize) {
    for shift in (0..count).rev() {
        if ((val >> shift) & 1) != 0 {
            buf[*bit_pos >> 3] |= 0x80u8 >> (*bit_pos & 7);
        }
        *bit_pos += 1;
    }
}

fn build_byte_mode_codewords(payload: &[u8], data_cw: usize, out: &mut [u8; 64]) {
    let mut bit_pos = 0usize;
    push_bits(out, &mut bit_pos, 0b0100, 4); // Byte mode
    push_bits(out, &mut bit_pos, payload.len() as u32, 8); // V1..V9 char count = 8 bits
    for &b in payload {
        push_bits(out, &mut bit_pos, u32::from(b), 8);
    }
    let cap_bits = data_cw * 8;
    let term = (cap_bits - bit_pos).min(4);
    bit_pos += term;
    if !bit_pos.is_multiple_of(8) {
        bit_pos += 8 - (bit_pos % 8);
    }
    let mut byte_idx = bit_pos / 8;
    let mut pad_toggle = false;
    while byte_idx < data_cw {
        out[byte_idx] = if pad_toggle { 0x11 } else { 0xEC };
        pad_toggle = !pad_toggle;
        byte_idx += 1;
    }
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

fn set_func(mat: &mut QrMatrix, func: &mut QrMatrix, row: usize, col: usize, dark: bool) {
    mat.set(row, col, dark);
    func.set(row, col, true);
}

fn place_finder(dim: usize, top: isize, left: isize, mat: &mut QrMatrix, func: &mut QrMatrix) {
    for dr in -1isize..=7isize {
        for dc in -1isize..=7isize {
            let r = top + dr;
            let c = left + dc;
            if r < 0 || c < 0 || r >= dim as isize || c >= dim as isize {
                continue;
            }
            let in_outer = (0..=6).contains(&dr) && (0..=6).contains(&dc);
            let on_border = dr == 0 || dr == 6 || dc == 0 || dc == 6;
            let in_core = (2..=4).contains(&dr) && (2..=4).contains(&dc);
            let dark = in_outer && (on_border || in_core);
            set_func(mat, func, r as usize, c as usize, dark);
        }
    }
}

fn place_function_patterns(spec: &VersionSpec, mat: &mut QrMatrix, func: &mut QrMatrix) {
    let d = spec.dim;
    let d_i = d as isize;
    place_finder(d, 0, 0, mat, func);
    place_finder(d, 0, d_i - 7, mat, func);
    place_finder(d, d_i - 7, 0, mat, func);

    if spec.align_center > 0 {
        let ctr = spec.align_center;
        for dr in 0..5usize {
            for dc in 0..5usize {
                let dark = dr == 0 || dr == 4 || dc == 0 || dc == 4 || (dr == 2 && dc == 2);
                set_func(mat, func, ctr - 2 + dr, ctr - 2 + dc, dark);
            }
        }
    }
    for i in 8..(d - 8) {
        let dark = i.is_multiple_of(2);
        set_func(mat, func, 6, i, dark);
        set_func(mat, func, i, 6, dark);
    }
    // Always-dark module at (4 * version + 9, 8) = (dim - 8, 8).
    set_func(mat, func, usize::from(spec.version) * 4 + 9, 8, true);

    // Reserve format information cells (populated per mask in `write_format_info`).
    for i in 0..9usize {
        if i != 6 {
            func.set(8, i, true);
            func.set(i, 8, true);
        }
    }
    for i in 0..8usize {
        func.set(8, d - 1 - i, true);
        if i < 7 {
            func.set(d - 1 - i, 8, true);
        }
    }
}

fn place_data_bits(spec: &VersionSpec, cw: &[u8], func: &QrMatrix, mat: &mut QrMatrix) {
    let d = spec.dim;
    let total_bits = cw.len() * 8;
    let mut bit_idx = 0usize;
    let mut col = d as isize - 1;
    let mut upward = true;
    while col > 0 {
        if col == 6 {
            col -= 1;
        }
        for step in 0..d {
            let row = if upward { d - 1 - step } else { step };
            for dx in 0..2isize {
                let c = (col - dx) as usize;
                if func.module(row, c) {
                    continue;
                }
                let dark = if bit_idx < total_bits {
                    ((cw[bit_idx >> 3] >> (7 - (bit_idx & 7))) & 1) != 0
                } else {
                    false
                };
                mat.set(row, c, dark);
                bit_idx += 1;
            }
        }
        upward = !upward;
        col -= 2;
    }
}

#[inline]
fn mask_bit(mask_id: u8, r: usize, c: usize) -> bool {
    match mask_id {
        0 => (r + c).is_multiple_of(2),
        1 => r.is_multiple_of(2),
        2 => c.is_multiple_of(3),
        3 => (r + c).is_multiple_of(3),
        4 => ((r / 2) + (c / 3)).is_multiple_of(2),
        5 => ((r * c) % 2) + ((r * c) % 3) == 0,
        6 => (((r * c) % 2) + ((r * c) % 3)).is_multiple_of(2),
        _ => (((r + c) % 2) + ((r * c) % 3)).is_multiple_of(2),
    }
}

fn apply_mask(dim: usize, mask_id: u8, func: &QrMatrix, mat: &mut QrMatrix) {
    for r in 0..dim {
        for c in 0..dim {
            if !func.module(r, c) && mask_bit(mask_id, r, c) {
                mat.set(r, c, !mat.module(r, c));
            }
        }
    }
}

/// Compute 15-bit ISO/IEC 18004 format info for EC Level M (`0b00`) + `mask_id` (`0..8`).
pub(crate) fn format_info_bits_ec_m(mask_id: u8) -> u16 {
    let data = u16::from(mask_id & 7); // EC-M prefix is `0b00`
    let mut rem = data << 10;
    for shift in (0..5).rev() {
        if ((rem >> (shift + 10)) & 1) != 0 {
            rem ^= 0x0537u16 << shift;
        }
    }
    ((data << 10) | rem) ^ 0x5412u16
}

fn write_format_info(dim: usize, mask_id: u8, mat: &mut QrMatrix) {
    let bits = format_info_bits_ec_m(mask_id);
    // Copy 1: around top-left finder (bit 14 at (8, 0) .. bit 0 at (0, 8)).
    const TOP_LEFT_COORDS: [(usize, usize); 15] = [
        (8, 0),
        (8, 1),
        (8, 2),
        (8, 3),
        (8, 4),
        (8, 5),
        (8, 7),
        (8, 8),
        (7, 8),
        (5, 8),
        (4, 8),
        (3, 8),
        (2, 8),
        (1, 8),
        (0, 8),
    ];
    for (i, &(r, c)) in TOP_LEFT_COORDS.iter().enumerate() {
        let dark = ((bits >> (14 - i)) & 1) != 0;
        mat.set(r, c, dark);
    }
    // Copy 2: bottom-left vertical (bits 14..=8) + top-right horizontal (bits 7..=0).
    for i in 0..7usize {
        let dark = ((bits >> (14 - i)) & 1) != 0;
        mat.set(dim - 1 - i, 8, dark);
    }
    for i in 0..8usize {
        let dark = ((bits >> (7 - i)) & 1) != 0;
        mat.set(8, dim - 8 + i, dark);
    }
}

fn penalty_runs_and_finder(mat: &QrMatrix, horiz: bool) -> u32 {
    let d = mat.dim as usize;
    let mut pen = 0u32;
    for a in 0..d {
        let mut run_color = false;
        let mut run_len = 0u32;
        let mut window = 0u16;
        for b in 0..d {
            let dark = if horiz {
                mat.module(a, b)
            } else {
                mat.module(b, a)
            };
            if b == 0 || dark != run_color {
                if run_len >= 5 {
                    pen += 3 + (run_len - 5);
                }
                run_color = dark;
                run_len = 1;
            } else {
                run_len += 1;
            }
            window = ((window << 1) | u16::from(dark)) & 0x07FF;
            if b >= 10 && (window == 0b10111010000 || window == 0b00001011101) {
                pen += 40;
            }
        }
        if run_len >= 5 {
            pen += 3 + (run_len - 5);
        }
    }
    pen
}

fn evaluate_penalty(mat: &QrMatrix) -> u32 {
    let d = mat.dim as usize;
    let mut pen = penalty_runs_and_finder(mat, true) + penalty_runs_and_finder(mat, false);
    let mut dark_count = 0usize;
    for r in 0..d {
        for c in 0..d {
            let m00 = mat.module(r, c);
            if m00 {
                dark_count += 1;
            }
            if r + 1 < d
                && c + 1 < d
                && m00 == mat.module(r, c + 1)
                && m00 == mat.module(r + 1, c)
                && m00 == mat.module(r + 1, c + 1)
            {
                pen += 3;
            }
        }
    }
    let total = d * d;
    let pct_diff = (dark_count * 200).abs_diff(total * 100);
    let k = (pct_diff / (total * 10)) as u32;
    pen + k * 10
}

#[cfg(test)]
#[path = "qr_tests.rs"]
mod tests;
