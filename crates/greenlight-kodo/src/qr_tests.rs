//! Independent ISO/IEC 18004 QR matrix verification and full round-trip decoder tests (V1..=V4 EC-M).

use super::{QR_MAX_PAYLOAD_BYTES, QrMatrix, encode_ec_m, encode_url_ec_m, format_info_bits_ec_m};

#[derive(Clone, Copy)]
struct DecodeSpec {
    version: usize,
    dim: usize,
    data_cw: usize,
    ec_len: usize,
    blocks: usize,
    align_ctr: usize,
}

fn spec_for_dim(dim: usize) -> DecodeSpec {
    match dim {
        21 => DecodeSpec {
            version: 1,
            dim,
            data_cw: 16,
            ec_len: 10,
            blocks: 1,
            align_ctr: 0,
        },
        25 => DecodeSpec {
            version: 2,
            dim,
            data_cw: 28,
            ec_len: 16,
            blocks: 1,
            align_ctr: 18,
        },
        29 => DecodeSpec {
            version: 3,
            dim,
            data_cw: 44,
            ec_len: 26,
            blocks: 1,
            align_ctr: 22,
        },
        33 => DecodeSpec {
            version: 4,
            dim,
            data_cw: 64,
            ec_len: 18,
            blocks: 2,
            align_ctr: 26,
        },
        other => panic!("unexpected QR dimension {other}"),
    }
}

fn gf_mul_ref(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        let carry = (a & 0x80) != 0;
        a <<= 1;
        if carry {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    p
}

fn gf_pow_ref(base: u8, exp: usize) -> u8 {
    let mut r = 1u8;
    for _ in 0..exp {
        r = gf_mul_ref(r, base);
    }
    r
}

fn poly_eval(cw: &[u8], x: u8) -> u8 {
    let mut acc = 0u8;
    for &c in cw {
        acc = gf_mul_ref(acc, x) ^ c;
    }
    acc
}

fn verify_finder_at(mat: &QrMatrix, top: usize, left: usize) {
    for r in 0..7 {
        for c in 0..7 {
            let expected = r == 0
                || r == 6
                || c == 0
                || c == 6
                || ((2..=4).contains(&r) && (2..=4).contains(&c));
            assert_eq!(
                mat.module(top + r, left + c),
                expected,
                "finder mismatch at ({}, {})",
                top + r,
                left + c
            );
        }
    }
}

fn verify_function_patterns(mat: &QrMatrix, spec: DecodeSpec) {
    let d = spec.dim;
    verify_finder_at(mat, 0, 0);
    verify_finder_at(mat, 0, d - 7);
    verify_finder_at(mat, d - 7, 0);
    for i in 0..8 {
        assert!(!mat.module(7, i) && !mat.module(i, 7));
        assert!(!mat.module(7, d - 1 - i) && !mat.module(i, d - 8));
        assert!(!mat.module(d - 8, i) && !mat.module(d - 1 - i, 7));
    }
    for i in 8..(d - 8) {
        assert_eq!(mat.module(6, i), i.is_multiple_of(2));
        assert_eq!(mat.module(i, 6), i.is_multiple_of(2));
    }
    assert!(
        mat.module(4 * spec.version + 9, 8),
        "dark module must be dark"
    );
    if spec.align_ctr > 0 {
        for dr in 0..5 {
            for dc in 0..5 {
                let dark = dr == 0 || dr == 4 || dc == 0 || dc == 4 || (dr == 2 && dc == 2);
                assert_eq!(
                    mat.module(spec.align_ctr - 2 + dr, spec.align_ctr - 2 + dc),
                    dark
                );
            }
        }
    }
}

fn read_and_verify_format_mask(mat: &QrMatrix, d: usize) -> u8 {
    const TL: [(usize, usize); 15] = [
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
    let mut fmt1 = 0u16;
    for &(r, c) in &TL {
        fmt1 = (fmt1 << 1) | u16::from(mat.module(r, c));
    }
    let mut fmt2 = 0u16;
    for i in 0..7 {
        fmt2 = (fmt2 << 1) | u16::from(mat.module(d - 1 - i, 8));
    }
    for i in 0..8 {
        fmt2 = (fmt2 << 1) | u16::from(mat.module(8, d - 8 + i));
    }
    assert_eq!(fmt1, fmt2, "format info copies must match identically");

    let unmasked = fmt1 ^ 0x5412u16;
    let mut bch_rem = unmasked;
    for shift in (0..5).rev() {
        if ((bch_rem >> (shift + 10)) & 1) != 0 {
            bch_rem ^= 0x0537u16 << shift;
        }
    }
    assert_eq!(bch_rem, 0, "format info BCH(15,5) syndrome must be 0");
    assert_eq!((unmasked >> 13) & 0b11, 0b00, "EC level must be M (0b00)");
    ((unmasked >> 10) & 0b111) as u8
}

fn is_function_module(spec: DecodeSpec, r: usize, c: usize) -> bool {
    let d = spec.dim;
    if (r < 9 && c < 9) || (r < 9 && c >= d - 8) || (r >= d - 8 && c < 9) {
        return true;
    }
    if r == 6 || c == 6 {
        return true;
    }
    spec.align_ctr > 0
        && (spec.align_ctr - 2..=spec.align_ctr + 2).contains(&r)
        && (spec.align_ctr - 2..=spec.align_ctr + 2).contains(&c)
}

fn ref_mask_bit(mask_id: u8, r: usize, c: usize) -> bool {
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

fn extract_unmasked_codewords(mat: &QrMatrix, spec: DecodeSpec, mask_id: u8) -> Vec<u8> {
    let d = spec.dim;
    let mut bits = Vec::new();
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
                if !is_function_module(spec, row, c) {
                    bits.push(mat.module(row, c) ^ ref_mask_bit(mask_id, row, c));
                }
            }
        }
        upward = !upward;
        col -= 2;
    }
    let total_cw = spec.data_cw + spec.ec_len * spec.blocks;
    assert!(bits.len() >= total_cw * 8);
    (0..total_cw)
        .map(|i| (0..8).fold(0u8, |acc, b| (acc << 1) | u8::from(bits[i * 8 + b])))
        .collect()
}

fn verify_rs_and_decode_bytes(cw: &[u8], spec: DecodeSpec) -> Vec<u8> {
    let block_data_len = spec.data_cw / spec.blocks;
    let mut raw_data = Vec::with_capacity(spec.data_cw);
    for b in 0..spec.blocks {
        let mut block = Vec::with_capacity(block_data_len + spec.ec_len);
        for i in 0..block_data_len {
            let byte = cw[i * spec.blocks + b];
            block.push(byte);
            raw_data.push(byte);
        }
        for i in 0..spec.ec_len {
            block.push(cw[spec.data_cw + i * spec.blocks + b]);
        }
        for j in 0..spec.ec_len {
            assert_eq!(
                poly_eval(&block, gf_pow_ref(2, j)),
                0,
                "RS syndrome S_{j} non-zero in V{} block {b}",
                spec.version
            );
        }
    }
    let read_bits = |offset: usize, count: usize| -> u32 {
        (0..count).fold(0u32, |acc, k| {
            let bit_i = offset + k;
            let bit = (raw_data[bit_i >> 3] >> (7 - (bit_i & 7))) & 1;
            (acc << 1) | u32::from(bit)
        })
    };
    assert_eq!(
        read_bits(0, 4),
        0b0100,
        "mode indicator must be Byte (0b0100)"
    );
    let len = read_bits(4, 8) as usize;
    (0..len).map(|i| read_bits(12 + i * 8, 8) as u8).collect()
}

fn decode_and_verify_ec_m(mat: &QrMatrix) -> Vec<u8> {
    let spec = spec_for_dim(mat.dim as usize);
    verify_function_patterns(mat, spec);
    let mask_id = read_and_verify_format_mask(mat, spec.dim);
    let cw = extract_unmasked_codewords(mat, spec, mask_id);
    verify_rs_and_decode_bytes(&cw, spec)
}

#[test]
fn qr_format_info_matches_iso_18004_table_c1_for_ec_m() {
    const EXPECTED_M: [u16; 8] = [
        0b101010000010010, // M, mask 0 (0x5412)
        0b101000100100101, // M, mask 1 (0x5125)
        0b101111001111100, // M, mask 2 (0x5E7C)
        0b101101101001011, // M, mask 3 (0x5B4B)
        0b100010111111001, // M, mask 4 (0x45F9)
        0b100000011001110, // M, mask 5 (0x40CE)
        0b100111110010111, // M, mask 6 (0x4F97)
        0b100101010100000, // M, mask 7 (0x4AA0)
    ];
    for (mask, &expected) in EXPECTED_M.iter().enumerate() {
        assert_eq!(
            format_info_bits_ec_m(mask as u8),
            expected,
            "format info mismatch for EC-M mask {mask}"
        );
    }
}

#[test]
fn qr_round_trip_v1_through_v4_ec_m_and_real_setup_url() {
    let setup_url = "http://192.168.100.1:8790/?t=A7K9M2P4X3Q8";
    let mat_url = encode_url_ec_m(setup_url).expect("setup URL must encode cleanly");
    assert_eq!(mat_url.dim, 29, "41-byte URL must select Version 3 (29x29)");
    assert_eq!(decode_and_verify_ec_m(&mat_url), setup_url.as_bytes());

    let cases: [(&str, u8); 6] = [
        ("A", 21),                                           // V1 min
        ("12345678901234", 21),                              // V1 max (14 B)
        ("http://192.168.100.1:8790/", 25),                  // V2 max (26 B)
        ("http://192.168.100.1:8790/?t=A7K9M2P4X3Q8Z", 29),  // V3 max (42 B)
        ("http://192.168.100.1:8790/?t=A7K9M2P4X3Q8Z9", 33), // V4 (43 B, 2 RS blocks)
        (
            "http://192.168.100.1:8790/?t=0123456789ABCDEF0123456789ABCDEF0",
            33,
        ), // V4 max (62 B)
    ];
    for (payload, expected_dim) in cases {
        let mat = encode_url_ec_m(payload).expect("valid payload must encode");
        assert_eq!(
            mat.dim,
            expected_dim,
            "version mismatch for len={}",
            payload.len()
        );
        assert_eq!(
            decode_and_verify_ec_m(&mat),
            payload.as_bytes(),
            "round-trip mismatch for '{payload}'"
        );
    }

    assert!(encode_ec_m(b"").is_none());
    assert!(encode_ec_m(&[b'x'; QR_MAX_PAYLOAD_BYTES + 1]).is_none());
}
