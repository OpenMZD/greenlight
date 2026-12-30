//! Independent ISO/IEC 18004 QR matrix verification and full round-trip decoder tests
//! (Alphanumeric V2-Q & V3-H, Byte-mode V1..=V4 EC-M, and center-crest RS codeword bounds).

use super::{
    QR_MAX_PAYLOAD_BYTES, QR_V2_Q_MAX_ALNUM_CHARS, QR_V3_H_MAX_ALNUM_CHARS, QrEcLevel, QrMatrix,
    encode_alphanumeric_v2q, encode_alphanumeric_v3h, encode_ec_m, encode_setup_url,
    encode_url_ec_m, format_info_bits,
};

const ALNUM_CHARS: &[u8; 45] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";

#[derive(Clone, Copy)]
struct DecodeSpec {
    version: usize,
    dim: usize,
    ec_level: QrEcLevel,
    data_cw: usize,
    ec_len: usize,
    blocks: usize,
    align_ctr: usize,
}

fn spec_for_matrix(dim: usize, ec_level: QrEcLevel) -> DecodeSpec {
    match (dim, ec_level) {
        (21, QrEcLevel::M) => DecodeSpec {
            version: 1,
            dim,
            ec_level,
            data_cw: 16,
            ec_len: 10,
            blocks: 1,
            align_ctr: 0,
        },
        (25, QrEcLevel::M) => DecodeSpec {
            version: 2,
            dim,
            ec_level,
            data_cw: 28,
            ec_len: 16,
            blocks: 1,
            align_ctr: 18,
        },
        (25, QrEcLevel::Q) => DecodeSpec {
            version: 2,
            dim,
            ec_level,
            data_cw: 22,
            ec_len: 22,
            blocks: 1,
            align_ctr: 18,
        },
        (29, QrEcLevel::M) => DecodeSpec {
            version: 3,
            dim,
            ec_level,
            data_cw: 44,
            ec_len: 26,
            blocks: 1,
            align_ctr: 22,
        },
        (29, QrEcLevel::H) => DecodeSpec {
            version: 3,
            dim,
            ec_level,
            data_cw: 26,
            ec_len: 22,
            blocks: 2,
            align_ctr: 22,
        },
        (33, QrEcLevel::M) => DecodeSpec {
            version: 4,
            dim,
            ec_level,
            data_cw: 64,
            ec_len: 18,
            blocks: 2,
            align_ctr: 26,
        },
        other => panic!("unexpected QR spec {other:?}"),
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

fn read_and_verify_format(mat: &QrMatrix, d: usize) -> (QrEcLevel, u8) {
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
    let ec_level = match (unmasked >> 13) & 0b11 {
        0b00 => QrEcLevel::M,
        0b11 => QrEcLevel::Q,
        0b10 => QrEcLevel::H,
        other => panic!("unexpected EC level bits {other:#04b}"),
    };
    assert_eq!(
        ec_level, mat.ec_level,
        "matrix ec_level must match format info"
    );
    (ec_level, ((unmasked >> 10) & 0b111) as u8)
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

fn verify_rs_and_decode(cw: &[u8], spec: DecodeSpec) -> Vec<u8> {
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
                "RS syndrome S_{j} non-zero in V{} {:?} block {b}",
                spec.version,
                spec.ec_level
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
    match read_bits(0, 4) {
        0b0100 => {
            let len = read_bits(4, 8) as usize;
            (0..len).map(|i| read_bits(12 + i * 8, 8) as u8).collect()
        }
        0b0010 => {
            let len = read_bits(4, 9) as usize;
            let mut out = Vec::with_capacity(len);
            let mut bit = 13usize;
            let mut rem = len;
            while rem >= 2 {
                let pair = read_bits(bit, 11) as usize;
                out.push(ALNUM_CHARS[pair / 45]);
                out.push(ALNUM_CHARS[pair % 45]);
                bit += 11;
                rem -= 2;
            }
            if rem == 1 {
                let single = read_bits(bit, 6) as usize;
                out.push(ALNUM_CHARS[single]);
            }
            out
        }
        mode => panic!("unexpected QR mode indicator {mode:#06b}"),
    }
}

fn decode_and_verify(mat: &QrMatrix) -> Vec<u8> {
    let (ec_level, mask_id) = read_and_verify_format(mat, mat.dim as usize);
    let spec = spec_for_matrix(mat.dim as usize, ec_level);
    verify_function_patterns(mat, spec);
    let cw = extract_unmasked_codewords(mat, spec, mask_id);
    verify_rs_and_decode(&cw, spec)
}

#[test]
fn qr_format_info_matches_iso_18004_table_c1_for_ec_m_q_and_h() {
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
    const EXPECTED_Q: [u16; 8] = [
        0b011010101011111, // Q, mask 0 (0x355F)
        0b011000001101000, // Q, mask 1 (0x3068)
        0b011111100110001, // Q, mask 2 (0x3F31)
        0b011101000000110, // Q, mask 3 (0x3A06)
        0b010010010110100, // Q, mask 4 (0x24B4)
        0b010000110000011, // Q, mask 5 (0x2183)
        0b010111011011010, // Q, mask 6 (0x2EDA)
        0b010101111101101, // Q, mask 7 (0x2BED)
    ];
    const EXPECTED_H: [u16; 8] = [
        0b001011010001001, // H, mask 0 (0x1689)
        0b001001110111110, // H, mask 1 (0x13BE)
        0b001110011100111, // H, mask 2 (0x1CE7)
        0b001100111010000, // H, mask 3 (0x19D0)
        0b000011101100010, // H, mask 4 (0x0762)
        0b000001001010101, // H, mask 5 (0x0255)
        0b000110100001100, // H, mask 6 (0x0D0C)
        0b000100000111011, // H, mask 7 (0x083B)
    ];
    for mask in 0..8usize {
        assert_eq!(format_info_bits(QrEcLevel::M, mask as u8), EXPECTED_M[mask]);
        assert_eq!(format_info_bits(QrEcLevel::Q, mask as u8), EXPECTED_Q[mask]);
        assert_eq!(format_info_bits(QrEcLevel::H, mask as u8), EXPECTED_H[mask]);
    }
}

#[test]
fn qr_round_trip_greenlight_local_mdns_v2q() {
    // Bookmarkable mDNS port-80 URL (23 chars) -> Version 2-Q (25x25, 25% ECC, >= 2 spare RS cw with 32% crest)
    let mdns_port80 = "HTTP://GREENLIGHT.LOCAL";
    assert_eq!(mdns_port80.len(), 23);
    let mat_mdns = encode_setup_url(mdns_port80).expect("mDNS port-80 URL must encode");
    assert_eq!(mat_mdns.dim, 25);
    assert_eq!(mat_mdns.ec_level, QrEcLevel::Q);
    assert_eq!(decode_and_verify(&mat_mdns), mdns_port80.as_bytes());
}

#[test]
fn qr_round_trip_alphanumeric_v2q_and_v3h_and_setup_url_selection() {
    // Bookmarkable direct port-80 IP fallback URL (20 chars) -> Version 2-Q (25x25, 25% ECC)
    let direct_port80 = "HTTP://192.168.100.1";
    let mat_direct = encode_setup_url(direct_port80).expect("direct port-80 URL must encode");
    assert_eq!(mat_direct.dim, 25);
    assert_eq!(mat_direct.ec_level, QrEcLevel::Q);
    assert_eq!(decode_and_verify(&mat_direct), direct_port80.as_bytes());

    let mat_direct_lower =
        encode_setup_url("http://192.168.100.1").expect("lowercase direct URL must normalize");
    assert_eq!(mat_direct_lower.dim, 25);
    assert_eq!(mat_direct_lower.ec_level, QrEcLevel::Q);
    assert_eq!(
        decode_and_verify(&mat_direct_lower),
        direct_port80.as_bytes()
    );

    // Max-capacity 29-char Alphanumeric URL -> Version 2-Q (25x25, 25% ECC)
    let port80 = "HTTP://192.168.100.1/A7K9M2P4";
    assert_eq!(port80.len(), QR_V2_Q_MAX_ALNUM_CHARS);
    let mat_v2q = encode_alphanumeric_v2q(port80).expect("V2-Q must encode 29-char Alnum URL");
    assert_eq!(mat_v2q.dim, 25);
    assert_eq!(mat_v2q.ec_level, QrEcLevel::Q);
    assert_eq!(decode_and_verify(&mat_v2q), port80.as_bytes());

    // Lowercase http:// scheme normalizes cleanly to compact V2-Q Alphanumeric
    let lower_port80 = "http://192.168.100.1/A7K9M2P4";
    let mat_auto = encode_setup_url(lower_port80).expect("setup URL must encode");
    assert_eq!(mat_auto.dim, 25);
    assert_eq!(mat_auto.ec_level, QrEcLevel::Q);
    assert_eq!(decode_and_verify(&mat_auto), port80.as_bytes());

    // Version 3-H (29x29, 30% max ECC, 2 RS blocks): 29..=35 Alphanumeric chars
    let v3h_29 = encode_alphanumeric_v3h(port80).expect("V3-H encodes 29-char URL");
    assert_eq!(v3h_29.dim, 29);
    assert_eq!(v3h_29.ec_level, QrEcLevel::H);
    assert_eq!(decode_and_verify(&v3h_29), port80.as_bytes());

    let v3h_max = "HTTP://192.168.100.1/A7K9M2P4X3Q8Z9";
    assert_eq!(v3h_max.len(), QR_V3_H_MAX_ALNUM_CHARS);
    let mat_v3h = encode_setup_url(v3h_max).expect("setup URL must select V3-H for 35 Alnum chars");
    assert_eq!(mat_v3h.dim, 29);
    assert_eq!(mat_v3h.ec_level, QrEcLevel::H);
    assert_eq!(decode_and_verify(&mat_v3h), v3h_max.as_bytes());

    // Non-Alphanumeric legacy URL ('?' / '=') falls back cleanly to byte-mode EC-M
    let legacy_url = "http://192.168.100.1:8790/?t=A7K9M2P4X3Q8";
    let mat_legacy = encode_setup_url(legacy_url).expect("legacy URL must fall back to EC-M");
    assert_eq!(mat_legacy.dim, 29);
    assert_eq!(mat_legacy.ec_level, QrEcLevel::M);
    assert_eq!(decode_and_verify(&mat_legacy), legacy_url.as_bytes());

    // Boundary rejections
    assert!(encode_alphanumeric_v2q("").is_none());
    assert!(encode_alphanumeric_v2q("http://192.168.100.1/A7K9M2P4").is_none());
    assert!(encode_alphanumeric_v2q("HTTP://192.168.100.1/A7K9M2P4X").is_none());
    assert!(encode_alphanumeric_v3h("HTTP://192.168.100.1/A7K9M2P4X3Q8Z90").is_none());
}

#[test]
fn qr_center_mazda_crest_cutout_respects_rs_codeword_and_alignment_bounds() {
    // Deterministic codeword-touch verification matching kodo-companion-spec.md Section 4:
    // V2-Q @ 32% oval (rx = 4.00 m, ry = rx / 1.24): <= 9/11 RS cw touched (>= 2 spare), 0 alignment overlap.
    // V3-H @ 34% oval (rx = 4.93 m, ry = rx / 1.24): <= 7/11 RS cw per block (>= 4 spare), 0 alignment overlap.
    for (dim, ec_level, oval_frac, max_cw_per_block) in [
        (25usize, QrEcLevel::Q, 0.32f32, 9usize),
        (29usize, QrEcLevel::H, 0.34f32, 7usize),
    ] {
        let spec = spec_for_matrix(dim, ec_level);
        let rx = (dim as f32 * oval_frac) * 0.5;
        let ry = rx / 1.24;
        let mid = (dim as f32 - 1.0) * 0.5;
        let in_crest = |r: usize, c: usize| -> bool {
            let dx = (c as f32 - mid) / rx;
            let dy = (r as f32 - mid) / ry;
            dx * dx + dy * dy <= 1.0
        };

        // Zero overlap with the bottom-right alignment pattern
        for dr in 0..5 {
            for dc in 0..5 {
                let r = spec.align_ctr - 2 + dr;
                let c = spec.align_ctr - 2 + dc;
                assert!(
                    !in_crest(r, c),
                    "crest cutout must never overlap alignment pattern at ({r}, {c}) on V{}",
                    spec.version
                );
            }
        }

        // Count unique RS codewords touched per block across the entire zig-zag placement
        let total_cw = spec.data_cw + spec.ec_len * spec.blocks;
        let mut cw_touched = vec![false; total_cw];
        let mut bit_idx = 0usize;
        let mut col = dim as isize - 1;
        let mut upward = true;
        while col > 0 {
            if col == 6 {
                col -= 1;
            }
            for step in 0..dim {
                let row = if upward { dim - 1 - step } else { step };
                for dx in 0..2isize {
                    let c = (col - dx) as usize;
                    if is_function_module(spec, row, c) {
                        continue;
                    }
                    let cw_i = bit_idx / 8;
                    if cw_i < total_cw && in_crest(row, c) {
                        cw_touched[cw_i] = true;
                    }
                    bit_idx += 1;
                }
            }
            upward = !upward;
            col -= 2;
        }
        let max_correctable = spec.ec_len / 2;
        for b in 0..spec.blocks {
            let mut touched_in_block = 0usize;
            for i in 0..(spec.data_cw / spec.blocks) {
                if cw_touched[i * spec.blocks + b] {
                    touched_in_block += 1;
                }
            }
            for i in 0..spec.ec_len {
                if cw_touched[spec.data_cw + i * spec.blocks + b] {
                    touched_in_block += 1;
                }
            }
            assert!(
                touched_in_block <= max_cw_per_block && touched_in_block <= max_correctable - 2,
                "V{} {:?} block {b} touched {touched_in_block} codewords (max allowed {max_cw_per_block}, RS cap {max_correctable})",
                spec.version,
                spec.ec_level
            );
        }
    }
}

#[test]
fn qr_round_trip_v1_through_v4_ec_m_and_real_setup_url() {
    let setup_url = "http://192.168.100.1:8790/?t=A7K9M2P4X3Q8";
    let mat_url = encode_url_ec_m(setup_url).expect("setup URL must encode cleanly");
    assert_eq!(mat_url.dim, 29, "41-byte URL must select Version 3 (29x29)");
    assert_eq!(decode_and_verify(&mat_url), setup_url.as_bytes());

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
            decode_and_verify(&mat),
            payload.as_bytes(),
            "round-trip mismatch for '{payload}'"
        );
    }

    assert!(encode_ec_m(b"").is_none());
    assert!(encode_ec_m(&[b'x'; QR_MAX_PAYLOAD_BYTES + 1]).is_none());
}

#[test]
fn encode_setup_url_normalizes_mixed_case_http_scheme_to_v2q_and_v3h() {
    for mixed_v2 in [
        "Http://192.168.100.1/A7K9M2P4",
        "hTtP://192.168.100.1/A7K9M2P4",
        "http://192.168.100.1/A7K9M2P4",
        "HTTP://192.168.100.1/A7K9M2P4",
    ] {
        let mat = encode_setup_url(mixed_v2).expect("mixed-case V2-Q URL must encode");
        assert_eq!(mat.dim, 25, "mixed-case '{mixed_v2}' must stay V2-Q 25x25");
        assert_eq!(mat.ec_level, QrEcLevel::Q);
        assert_eq!(decode_and_verify(&mat), b"HTTP://192.168.100.1/A7K9M2P4");
    }

    for mixed_v3 in [
        "Http://192.168.100.1:8790/A7K9M2P4",
        "hTtP://192.168.100.1:8790/A7K9M2P4",
    ] {
        let mat = encode_setup_url(mixed_v3).expect("mixed-case V3-H URL must encode");
        assert_eq!(mat.dim, 29, "mixed-case '{mixed_v3}' must stay V3-H 29x29");
        assert_eq!(mat.ec_level, QrEcLevel::H);
        assert_eq!(
            decode_and_verify(&mat),
            b"HTTP://192.168.100.1:8790/A7K9M2P4"
        );
    }
}
