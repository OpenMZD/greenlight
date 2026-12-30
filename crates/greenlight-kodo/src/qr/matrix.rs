//! ISO/IEC 18004 QR matrix layout: function patterns, zigzag bit placement, 8-mask evaluation,
//! BCH(15, 5) format information, and penalty scoring.

use super::{QrEcLevel, QrMatrix, VersionSpec};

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

pub(super) fn place_function_patterns(spec: &VersionSpec, mat: &mut QrMatrix, func: &mut QrMatrix) {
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

pub(super) fn place_data_bits(spec: &VersionSpec, cw: &[u8], func: &QrMatrix, mat: &mut QrMatrix) {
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

pub(super) fn apply_mask(dim: usize, mask_id: u8, func: &QrMatrix, mat: &mut QrMatrix) {
    for r in 0..dim {
        for c in 0..dim {
            if !func.module(r, c) && mask_bit(mask_id, r, c) {
                mat.set(r, c, !mat.module(r, c));
            }
        }
    }
}

/// Compute 15-bit ISO/IEC 18004 format info for `ec_level` + `mask_id` (`0..8`).
pub(crate) fn format_info_bits(ec_level: QrEcLevel, mask_id: u8) -> u16 {
    let data = (ec_level.format_bits() << 3) | u16::from(mask_id & 7);
    let mut rem = data << 10;
    for shift in (0..5).rev() {
        if ((rem >> (shift + 10)) & 1) != 0 {
            rem ^= 0x0537u16 << shift;
        }
    }
    ((data << 10) | rem) ^ 0x5412u16
}

pub(super) fn write_format_info(dim: usize, ec_level: QrEcLevel, mask_id: u8, mat: &mut QrMatrix) {
    let bits = format_info_bits(ec_level, mask_id);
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

pub(super) fn evaluate_penalty(mat: &QrMatrix) -> u32 {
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
